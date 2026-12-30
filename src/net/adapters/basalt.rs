//! Basalt / Basalt-Ada (id:6f548d): OpenAI `/models` with
//! `owned_by == "basalt"`, native `/slots`, and Prometheus 0.0.4 `basalt_*`
//! series (JSON `/metrics` fallback lives in `prom::parse_metrics_body`).
//! The classification law from id:6f548d stands: Basalt answers
//! `status.value == "loaded"` on a SINGLE server, so it must never be
//! mistaken for a router.

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};
use crate::net::prom;

pub struct Basalt;

impl EngineAdapter for Basalt {
    fn id(&self) -> &'static str {
        "basalt"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.models.as_ref().is_some_and(crate::net::is_basalt_models)
            || (p.has_metric_prefix("basalt_") && !p.has_metric_prefix("llamacpp:"))
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan::LLAMA
    }
    fn normalize(&self, m: &mut std::collections::HashMap<String, f64>, _raw: Option<&str>) {
        // Same add-only alias table the pre-adapter parse applied
        // (incl. the id:219bb8 uncached-prompt subtraction); idempotent.
        prom::normalize_basalt_metrics(m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn basalt_owned_by_detects_despite_status_field() {
        let p = EngineProbe {
            models: Some(json!({"data":[{
                "id":"Qwen4-35B-A3B","owned_by":"basalt","status":{"value":"loaded"}
            }]})),
            ..Default::default()
        };
        assert!(Basalt.detect(&p));
        let plain = EngineProbe {
            models: Some(json!({"data":[{"id":"m","owned_by":"llamacpp"}]})),
            ..Default::default()
        };
        assert!(!Basalt.detect(&plain));
    }

    #[test]
    fn basalt_metrics_detect_without_owned_by_unless_llamacpp_present() {
        let mut bm = std::collections::HashMap::new();
        bm.insert("basalt_decode_tokens_per_second".to_string(), 54.2);
        let p_json = EngineProbe {
            metrics: Some(bm),
            ..Default::default()
        };
        assert!(Basalt.detect(&p_json));

        // Negative control: genuine llama.cpp carrying basalt_* keys must not be claimed.
        let mut mixed = std::collections::HashMap::new();
        mixed.insert("llamacpp:prompt_tokens_total".to_string(), 42.0);
        mixed.insert("basalt_prompt_tokens_total".to_string(), 1000.0);
        let p_mixed = EngineProbe {
            metrics: Some(mixed),
            ..Default::default()
        };
        assert!(!Basalt.detect(&p_mixed));
    }
}
