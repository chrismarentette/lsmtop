//! vLLM (`/v1/models` + Prometheus `/metrics` with `vllm:*`).
//! Metric names verified against docs.vllm.ai "Metrics" (design page,
//! 2026-12). Counters split across `model_name`/`lora` labels are summed
//! from the raw body. No native `/slots` — synthetic-slot contract.

use std::collections::HashMap;

use serde_json::Value;

use crate::net::adapter::{
    alias_copy, alias_sum, kv_from_ratio, synth_slot, EngineAdapter, EngineProbe, ScrapePlan,
};

pub struct Vllm;

impl EngineAdapter for Vllm {
    fn id(&self) -> &'static str {
        "vllm"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        if p.has_metric_prefix("strata:") || p.owned_by_is("unbiasedstrata") {
            return false;
        }
        p.has_metric_prefix("vllm:") || p.owned_by_contains("vllm")
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: true,
            extras: &[],
        }
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, raw: Option<&str>) {
        alias_sum(m, raw, "llamacpp:tokens_predicted_total", &["vllm:generation_tokens_total"]);
        if !m.contains_key("llamacpp:prompt_tokens_total") {
            let prompt = raw
                .and_then(|t| crate::net::prom::sum_family(t, "vllm:prompt_tokens_total"))
                .or_else(|| m.get("vllm:prompt_tokens_total").copied());
            if let Some(total) = prompt {
                let hits = raw
                    .and_then(|t| crate::net::prom::sum_family(t, "vllm:prefix_cache_hits_total"))
                    .or_else(|| m.get("vllm:prefix_cache_hits_total").copied())
                    .unwrap_or(0.0);
                m.insert(
                    "llamacpp:prompt_tokens_total".to_string(),
                    (total - hits).max(0.0),
                );
            }
        }
        // Cumulative request-level decode/prefill seconds — the honest
        // denominators for the *_seconds_total seeds (histogram _sum lines
        // move with every completed request; they never reset on scrape).
        alias_sum(
            m,
            raw,
            "llamacpp:tokens_predicted_seconds_total",
            &["vllm:request_decode_time_seconds_sum"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:prompt_seconds_total",
            &["vllm:request_prefill_time_seconds_sum"],
        );
        alias_copy(m, "llamacpp:requests_processing", &["vllm:num_requests_running"]);
        alias_copy(m, "llamacpp:requests_deferred", &["vllm:num_requests_waiting"]);
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_draft_tokens_total",
            &["vllm:spec_decode_num_draft_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_accepted_tokens_total",
            &["vllm:spec_decode_num_accepted_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_drafts_total",
            &["vllm:spec_decode_num_drafts_total"],
        );
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        // Canonical keys first: normalize() summed every label-split series,
        // the native parsed key only kept the LAST one.
        let gen = p
            .metric("llamacpp:tokens_predicted_total")
            .or_else(|| p.metric("vllm:generation_tokens_total"));
        let prompt = p
            .metric("llamacpp:prompt_tokens_total")
            .or_else(|| p.metric("vllm:prompt_tokens_total"));
        let running = p.metric("vllm:num_requests_running").unwrap_or(0.0);
        let waiting = p.metric("vllm:num_requests_waiting").unwrap_or(0.0);
        if gen.is_none() && prompt.is_none() && p.metric("vllm:num_requests_running").is_none() {
            return None;
        }
        // kv_cache_usage_perc is current; gpu_cache_usage_perc is the
        // pre-0.9 spelling — both are 0..1 gauges.
        let kv = kv_from_ratio(
            p.metric("vllm:kv_cache_usage_perc")
                .or_else(|| p.metric("vllm:gpu_cache_usage_perc")),
        );
        let busy = running + waiting > 0.5;
        Some(vec![synth_slot(0, busy, gen, prompt, kv)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(txt: &str) -> EngineProbe {
        let map = crate::net::prom::parse_prom(txt);
        EngineProbe {
            metrics: Some(map),
            metrics_raw: Some(txt.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn canonical_aliases_and_summed_counters() {
        // Two label-split series on every counter: the parsed map keeps one,
        // the raw sum must win.
        let txt = concat!(
            "vllm:generation_tokens_total{model_name=\"a\"} 1000\n",
            "vllm:generation_tokens_total{model_name=\"b\"} 500\n",
            "vllm:prompt_tokens_total{model_name=\"a\"} 4000\n",
            "vllm:prompt_tokens_total{model_name=\"b\"} 1000\n",
            "vllm:request_decode_time_seconds_sum{model_name=\"a\"} 60.5\n",
            "vllm:request_prefill_time_seconds_sum{model_name=\"a\"} 22.25\n",
            "vllm:num_requests_running{model_name=\"a\"} 2\n",
            "vllm:num_requests_waiting{model_name=\"a\"} 1\n",
            "vllm:kv_cache_usage_perc{model_name=\"a\"} 0.42\n",
            "vllm:spec_decode_num_draft_tokens_total{model_name=\"a\"} 77\n",
            "vllm:spec_decode_num_accepted_tokens_total{model_name=\"a\"} 51\n",
        );
        let mut p = probe(txt);
        let mut m = p.metrics.clone().unwrap();
        Vllm.normalize(&mut m, Some(txt));
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&1500.0));
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&5000.0));
        assert_eq!(m.get("llamacpp:tokens_predicted_seconds_total"), Some(&60.5));
        assert_eq!(m.get("llamacpp:prompt_seconds_total"), Some(&22.25));
        assert_eq!(m.get("llamacpp:requests_processing"), Some(&2.0));
        assert_eq!(m.get("llamacpp:requests_deferred"), Some(&1.0));
        assert_eq!(m.get("llamacpp:spec_decode_num_draft_tokens_total"), Some(&77.0));
        Vllm.normalize(&mut m, Some(txt)); // idempotent
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&1500.0));
        p.metrics = Some(m);
        let slots = Vllm.derive_slots(&p).unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0]["is_processing"], json!(true));
        assert_eq!(slots[0]["n_generated_tokens"], json!(1500.0));
        assert_eq!(slots[0]["n_prompt_tokens_processed"], json!(5000.0));
        // KV: usage 0.42 → pt=42, n_ctx=100 ⇒ KV = 42 % exactly.
        assert_eq!(slots[0]["n_prompt_tokens"], json!(42.0));
        assert_eq!(slots[0]["n_ctx"], json!(100.0));
    }

    #[test]
    fn idle_engine_is_not_processing_never_missing_slots() {
        let txt = "vllm:num_requests_running{model_name=\"a\"} 0\nvllm:num_requests_waiting 0\n";
        let p = probe(txt);
        let slots = Vllm.derive_slots(&p).unwrap();
        assert_eq!(slots[0]["is_processing"], json!(false));
        assert!(slots[0].get("n_generated_tokens").is_none());
    }

    #[test]
    fn no_vllm_signature_yields_no_slots_and_no_detection() {
        let p = EngineProbe::default();
        assert!(!Vllm.detect(&p));
        assert!(Vllm.derive_slots(&p).is_none());
    }

    #[test]
    fn live_dory2_vllm036_fixture_and_spec_decode_drafts() {
        // Real snapshot shape from host-a:8086 (Dory2.0-4B, vllm-frontend-rs, vLLM 0.36)
        let txt = concat!(
            "vllm:num_requests_running{model_name=\"Dory2.0-4B\",engine=\"0\"} 1\n",
            "vllm:num_requests_waiting{model_name=\"Dory2.0-4B\",engine=\"0\"} 0\n",
            "vllm:kv_cache_usage_perc{model_name=\"Dory2.0-4B\",engine=\"0\"} 0.125\n",
            "vllm:prefix_cache_queries_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 512\n",
            "vllm:prefix_cache_hits_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 128\n",
            "vllm:prompt_tokens_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 640\n",
            "vllm:generation_tokens_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 256\n",
            "vllm:request_prefill_time_seconds_sum{model_name=\"Dory2.0-4B\",engine=\"0\"} 1.2\n",
            "vllm:request_decode_time_seconds_sum{model_name=\"Dory2.0-4B\",engine=\"0\"} 4.8\n",
            "vllm:spec_decode_num_drafts_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 20\n",
            "vllm:spec_decode_num_draft_tokens_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 80\n",
            "vllm:spec_decode_num_accepted_tokens_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 60\n",
            "vllm:spec_decode_num_verified_tokens_total{model_name=\"Dory2.0-4B\",engine=\"0\"} 80\n",
        );
        let mut p = probe(txt);
        p.models = Some(json!({"data": [{"id": "Dory2.0-4B", "owned_by": "vllm-frontend-rs"}]}));
        assert!(Vllm.detect(&p));

        let mut m = p.metrics.clone().unwrap();
        Vllm.normalize(&mut m, Some(txt));
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&256.0));
        // prompt_tokens_total (640) - prefix_cache_hits_total (128) = 512
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&512.0));
        assert_eq!(m.get("llamacpp:spec_decode_num_drafts_total"), Some(&20.0));
        assert_eq!(
            m.get("llamacpp:spec_decode_num_draft_tokens_total"),
            Some(&80.0)
        );
        assert_eq!(
            m.get("llamacpp:spec_decode_num_accepted_tokens_total"),
            Some(&60.0)
        );
        assert_eq!(
            crate::sampling::spec_decode_metrics(Some(&m)),
            (Some(75.0), Some(3.0))
        );
        p.metrics = Some(m);

        let slots = Vllm.derive_slots(&p).unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0]["is_processing"], json!(true));
        assert_eq!(slots[0]["n_generated_tokens"], json!(256.0));
        assert_eq!(slots[0]["n_prompt_tokens_processed"], json!(512.0));
        assert_eq!(slots[0]["n_prompt_tokens"], json!(12.5));
        assert_eq!(slots[0]["n_ctx"], json!(100.0));
    }
}
