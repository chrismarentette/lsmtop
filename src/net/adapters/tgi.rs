//! TGI — Text Generation Inference (`/info` + `/metrics` with `tgi_*`).
//! TGI has no cumulative token counters: `tgi_request_generated_tokens`
//! and `tgi_request_input_length` are per-request HISTOGRAMS, so their
//! `_sum` lines are monotone cumulative token totals that step at request
//! completion (coarse but organic — never reset, never fabricated).
//! `tgi_batch_current_size` / `tgi_queue_size` gauges carry the busy law.

use std::collections::HashMap;

use serde_json::Value;

use crate::net::adapter::{alias_copy, alias_sum, EngineAdapter, EngineProbe, ScrapePlan};

pub struct Tgi;

impl EngineAdapter for Tgi {
    fn id(&self) -> &'static str {
        "tgi"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.has_metric_prefix("tgi_")
            || p.extra_at("/info")
                .map(|v| {
                    v.get("model_id").is_some()
                        && (v.get("max_total_tokens").is_some()
                            || v.get("max_batch_total_tokens").is_some()
                            || v.get("max_input_length").is_some())
                })
                .unwrap_or(false)
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: true,
            extras: &["/info"],
        }
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/info"]
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, raw: Option<&str>) {
        alias_sum(m, raw, "llamacpp:tokens_predicted_total", &["tgi_request_generated_tokens_sum"]);
        alias_sum(m, raw, "llamacpp:prompt_tokens_total", &["tgi_request_input_length_sum"]);
        alias_copy(m, "llamacpp:requests_processing", &["tgi_batch_current_size"]);
        alias_copy(m, "llamacpp:requests_deferred", &["tgi_queue_size"]);
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let batch = p.metric("tgi_batch_current_size");
        let queue = p.metric("tgi_queue_size").unwrap_or(0.0);
        let gen = p
            .metric("llamacpp:tokens_predicted_total")
            .or_else(|| p.metric("tgi_request_generated_tokens_sum"));
        let prompt = p
            .metric("llamacpp:prompt_tokens_total")
            .or_else(|| p.metric("tgi_request_input_length_sum"));
        if batch.is_none() && gen.is_none() {
            return None;
        }
        // KV occupancy is not reported by TGI; no n_ctx is the honest answer.
        Some(vec![crate::net::adapter::synth_slot(
            0,
            batch.unwrap_or(0.0) + queue > 0.5,
            gen,
            prompt,
            None,
        )])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn histogram_sums_become_cumulative_counters() {
        let txt = concat!(
            "tgi_request_generated_tokens_count 12\n",
            "tgi_request_generated_tokens_sum 1450\n",
            "tgi_request_input_length_count 12\n",
            "tgi_request_input_length_sum 9800\n",
            "tgi_batch_current_size 1\n",
            "tgi_queue_size 2\n",
            "tgi_batch_forward_duration_bucket{le=\"0.1\",method=\"decode\"} 40\n",
        );
        let map = crate::net::prom::parse_prom(txt);
        let mut p = EngineProbe {
            metrics: Some(map.clone()),
            metrics_raw: Some(txt.to_string()),
            ..Default::default()
        };
        assert!(Tgi.detect(&p));
        let mut m = map;
        Tgi.normalize(&mut m, Some(txt));
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&1450.0));
        assert_eq!(m.get("llamacpp:prompt_tokens_total"), Some(&9800.0));
        assert_eq!(m.get("llamacpp:requests_processing"), Some(&1.0));
        assert_eq!(m.get("llamacpp:requests_deferred"), Some(&2.0));
        p.metrics = Some(m);
        let slots = Tgi.derive_slots(&p).unwrap();
        assert_eq!(slots[0]["is_processing"], json!(true));
        assert_eq!(slots[0]["n_generated_tokens"], json!(1450.0));
        assert!(slots[0].get("n_ctx").is_none()); // occupancy honestly absent
    }

    #[test]
    fn info_endpoint_marker_detects_without_metrics() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "/info".to_string(),
            json!({"model_id": "meta-llama/Llama-3.1-8B-Instruct",
                   "model_type": "llama", "max_input_length": 1024, "max_total_tokens": 2048}),
        );
        let p = EngineProbe {
            extra,
            ..Default::default()
        };
        assert!(Tgi.detect(&p));
    }
}
