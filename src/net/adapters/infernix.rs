//! Infernix (`/models` + native `/slots` + Prometheus `/metrics` with
//! `infernix_*`). Reuses native `/slots`; maps cumulative counters onto
//! canonical `llamacpp:*` keys.

use std::collections::HashMap;

use crate::net::adapter::{alias_sum, EngineAdapter, EngineProbe, ScrapePlan};

pub struct Infernix;

impl EngineAdapter for Infernix {
    fn id(&self) -> &'static str {
        "infernix"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.has_metric_prefix("infernix_")
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan::LLAMA
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, raw: Option<&str>) {
        alias_sum(
            m,
            raw,
            "llamacpp:prompt_tokens_total",
            &["infernix_prefill_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:tokens_predicted_total",
            &["infernix_generation_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_draft_tokens_total",
            &["infernix_spec_decode_draft_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:spec_decode_num_accepted_tokens_total",
            &["infernix_spec_decode_accepted_tokens_total"],
        );
        alias_sum(
            m,
            raw,
            "llamacpp:n_decode_total",
            &["infernix_decode_rounds_total"],
        );
    }
}
