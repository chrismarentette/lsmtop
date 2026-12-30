//! SGLang (`/v1/models` + `/get_model_info` + `/metrics` with `sglang:*`,
//! `--enable-metrics`). Every token counter ships as TWO series split on
//! `is_streaming` (verified against docs.sglang.ai Production Metrics
//! 2026-12) — last-value parsing alone silently halves the truth, so
//! aliases sum the raw family. No native `/slots`.

use std::collections::HashMap;

use serde_json::Value;

use crate::net::adapter::{
    alias_copy, alias_sum, kv_from_ratio, synth_slot, EngineAdapter, EngineProbe, ScrapePlan,
};

pub struct SgLang;

impl EngineAdapter for SgLang {
    fn id(&self) -> &'static str {
        "sglang"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        if p.has_metric_prefix("sglang:") {
            return true;
        }
        // /get_model_info is served with metrics disabled too.
        p.extra_at("/get_model_info")
            .and_then(|v| v.get("model_path"))
            .is_some()
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: true,
            extras: &[],
        }
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/get_model_info"]
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, raw: Option<&str>) {
        alias_sum(m, raw, "llamacpp:tokens_predicted_total", &["sglang:generation_tokens_total"]);
        alias_sum(m, raw, "llamacpp:prompt_tokens_total", &["sglang:prompt_tokens_total"]);
        alias_copy(m, "llamacpp:requests_processing", &["sglang:num_running_reqs"]);
        alias_copy(m, "llamacpp:requests_deferred", &["sglang:num_queue_reqs"]);
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        // Canonical keys first (sum across the is_streaming split).
        let gen = p
            .metric("llamacpp:tokens_predicted_total")
            .or_else(|| p.metric("sglang:generation_tokens_total"));
        let prompt = p
            .metric("llamacpp:prompt_tokens_total")
            .or_else(|| p.metric("sglang:prompt_tokens_total"));
        let running = p.metric("sglang:num_running_reqs").unwrap_or(0.0);
        let queue = p.metric("sglang:num_queue_reqs").unwrap_or(0.0);
        if gen.is_none() && prompt.is_none() && p.metric("sglang:num_running_reqs").is_none() {
            return None;
        }
        let kv = kv_from_ratio(p.metric("sglang:token_usage"));
        let busy = running + queue > 0.5;
        Some(vec![synth_slot(0, busy, gen, prompt, kv)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn streaming_label_split_counters_are_summed() {
        // Verbatim shape from the SGLang docs example (dual is_streaming).
        let txt = concat!(
            "sglang:prompt_tokens_total{engine_type=\"unified\",is_streaming=\"false\",model_name=\"qwen\"} 961.0\n",
            "sglang:prompt_tokens_total{engine_type=\"unified\",is_streaming=\"true\",model_name=\"qwen\"} 955.0\n",
            "sglang:generation_tokens_total{engine_type=\"unified\",is_streaming=\"false\",model_name=\"qwen\"} 2029.0\n",
            "sglang:generation_tokens_total{engine_type=\"unified\",is_streaming=\"true\",model_name=\"qwen\"} 1858.0\n",
            "sglang:token_usage{engine_type=\"unified\",model_name=\"qwen\",tp_rank=\"0\"} 0.31\n",
            "sglang:num_running_reqs{model_name=\"qwen\"} 2\n",
            "sglang:num_queue_reqs{model_name=\"qwen\"} 1\n",
        );
        let mut p = EngineProbe {
            metrics: Some(crate::net::prom::parse_prom(txt)),
            metrics_raw: Some(txt.to_string()),
            ..Default::default()
        };
        assert!(SgLang.detect(&p));
        let mut m = p.metrics.clone().unwrap();
        SgLang.normalize(&mut m, Some(txt));
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&1916.0));
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&3887.0));
        assert_eq!(m.get("llamacpp:requests_processing"), Some(&2.0));
        p.metrics = Some(m);
        let slots = SgLang.derive_slots(&p).unwrap();
        assert_eq!(slots[0]["is_processing"], json!(true));
        assert_eq!(slots[0]["n_prompt_tokens"], json!(31.0));
        assert_eq!(slots[0]["n_ctx"], json!(100.0));
    }

    #[test]
    fn model_info_marker_detects_without_metrics() {
        let mut extra = HashMap::new();
        extra.insert(
            "/get_model_info".to_string(),
            json!({"model_path":"Qwen/Qwen2.5-0.5B-Instruct","is_generation":true}),
        );
        let p = EngineProbe {
            extra,
            ..Default::default()
        };
        assert!(SgLang.detect(&p));
    }
}
