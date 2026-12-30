//! UnbiasedStrata (`/v1/models` + Prometheus `/metrics` with `strata:*`).
//! Registered BEFORE `Vllm` so upstream Strata (which may also expose
//! `vllm:*` compatibility metrics) is never misclassified as `vllm`.

use std::collections::HashMap;

use serde_json::Value;

use crate::net::adapter::{
    alias_copy, alias_sum, kv_from_ratio, synth_slot, EngineAdapter, EngineProbe, ScrapePlan,
};
use crate::net::prom;

pub struct Strata;

impl EngineAdapter for Strata {
    fn id(&self) -> &'static str {
        "strata"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.has_metric_prefix("strata:") || p.owned_by_is("unbiasedstrata")
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: true,
            prom: true,
            extras: &[],
        }
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, raw: Option<&str>) {
        alias_sum(
            m,
            raw,
            "llamacpp:tokens_predicted_total",
            &["strata:generation_tokens_total"],
        );
        if !m.contains_key("llamacpp:prompt_tokens_total") {
            let prompt = raw
                .and_then(|t| prom::sum_family(t, "strata:prompt_tokens_total"))
                .or_else(|| m.get("strata:prompt_tokens_total").copied());
            if let Some(total) = prompt {
                let hits = raw
                    .and_then(|t| prom::sum_family(t, "strata:prefix_cache_hits_total"))
                    .or_else(|| m.get("strata:prefix_cache_hits_total").copied())
                    .unwrap_or(0.0);
                m.insert(
                    "llamacpp:prompt_tokens_total".to_string(),
                    (total - hits).max(0.0),
                );
            }
        }
        alias_sum(
            m,
            raw,
            "llamacpp:tokens_predicted_seconds_total",
            &[
                "strata:request_decode_time_seconds_sum",
                "strata:decode_seconds_total",
            ],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:prompt_seconds_total",
            &[
                "strata:request_prefill_time_seconds_sum",
                "strata:prompt_seconds_total",
            ],
        );
        alias_copy(
            m,
            "llamacpp:requests_processing",
            &["strata:num_requests_running"],
        );
        alias_copy(
            m,
            "llamacpp:requests_deferred",
            &["strata:num_requests_waiting"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_draft_tokens_total",
            &["strata:spec_decode_num_draft_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_accepted_tokens_total",
            &["strata:spec_decode_num_accepted_tokens_total"],
        );
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let gen = p
            .metric("llamacpp:tokens_predicted_total")
            .or_else(|| p.metric("strata:generation_tokens_total"));
        let prompt = p
            .metric("llamacpp:prompt_tokens_total")
            .or_else(|| p.metric("strata:prompt_tokens_total"));
        let running = p
            .metric("strata:num_requests_running")
            .or_else(|| p.metric("llamacpp:requests_processing"))
            .unwrap_or(0.0);
        let waiting = p
            .metric("strata:num_requests_waiting")
            .or_else(|| p.metric("llamacpp:requests_deferred"))
            .unwrap_or(0.0);
        if gen.is_none()
            && prompt.is_none()
            && p.metric("strata:num_requests_running").is_none()
            && p.metric("llamacpp:requests_processing").is_none()
        {
            return None;
        }
        let kv = kv_from_ratio(
            p.metric("strata:kv_cache_usage_perc")
                .or_else(|| p.metric("llamacpp:kv_cache_usage_ratio")),
        );
        let busy = running + waiting > 0.5;
        Some(vec![synth_slot(0, busy, gen, prompt, kv)])
    }
}
