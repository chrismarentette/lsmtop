//! llama.cpp / UnbiasedHalo: the canonical surface (`/models` + `/slots` +
//! `llamacpp:*` metrics) AND the documented fallback — a plain OpenAI
//! single-server listing with no foreign signature stays here, exactly as
//! lsmtop scraped every target before adapters existed.

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};

pub struct LlamaCpp;

impl EngineAdapter for LlamaCpp {
    fn id(&self) -> &'static str {
        "llama.cpp"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.slots.is_some() || p.has_metric_prefix("llamacpp:") || p.models.is_some()
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan::LLAMA
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_surface_detects() {
        let p = EngineProbe {
            slots: Some(json!([])),
            ..Default::default()
        };
        assert!(LlamaCpp.detect(&p));
        let mut m = std::collections::HashMap::new();
        m.insert("llamacpp:requests_processing".to_string(), 1.0);
        let p = EngineProbe {
            metrics: Some(m),
            ..Default::default()
        };
        assert!(LlamaCpp.detect(&p));
        assert!(!LlamaCpp.detect(&EngineProbe::default()));
    }
}
