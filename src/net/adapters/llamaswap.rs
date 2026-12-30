//! llama-swap router: `/models` entries marked `owned_by == "llama-swap"`
//! or `meta.llamaswap`, children passively discovered via `GET /running`
//! (never `/upstream/*` — that would trigger auto-loads). Children are
//! llama.cpp servers, so every child lane keeps the native plan. The
//! scraping law itself lives in `net::{is_llama_swap_router,
//! llama_swap_ready_lanes}` and the collector's Router strategy; this
//! adapter gives the router an identity inside the registry.

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};

pub struct LlamaSwap;

impl LlamaSwap {
    pub fn probe_running(p: &EngineProbe) -> bool {
        p.extra_at("/running")
            .and_then(|r| r.get("running"))
            .and_then(|r| r.as_array())
            .is_some()
    }
}

impl EngineAdapter for LlamaSwap {
    fn id(&self) -> &'static str {
        "llama-swap"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        p.models
            .as_ref()
            .is_some_and(crate::net::is_llama_swap_router)
            || Self::probe_running(p)
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan::LLAMA
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/running"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn router_markers_detect() {
        let p = EngineProbe {
            models: Some(json!({"data":[{
                "id":"m","owned_by":"llama-swap","meta":{"llamaswap":{"type":"model"}}
            }]})),
            ..Default::default()
        };
        assert!(LlamaSwap.detect(&p));
        let mut extra = std::collections::HashMap::new();
        extra.insert("/running".to_string(), json!({"running": []}));
        let p = EngineProbe {
            extra,
            ..Default::default()
        };
        assert!(LlamaSwap.detect(&p));
        assert!(!LlamaSwap.detect(&EngineProbe::default()));
    }
}
