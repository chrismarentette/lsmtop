//! One adapter per engine (card id:d0eff2). The registry order IS the
//! detection priority: specific signatures first; `llama.cpp` is the
//! documented fallback and deliberately excluded from the registry so a
//! undecided primary payload still triggers the detect-extra probes.

pub mod basalt;
pub mod crucible;
pub mod infernix;
pub mod llamacpp;
pub mod llamaswap;
pub mod lmstudio;
pub mod ollama;
pub mod sglang;
pub mod strata;
pub mod tabby;
pub mod tgi;
pub mod vllm;

use super::{EngineAdapter, EngineProbe};

/// Engines with a positive signature (catch-all excluded on purpose).
pub fn registry() -> &'static [&'static dyn EngineAdapter] {
    &[
        &llamaswap::LlamaSwap,
        &basalt::Basalt,
        &crucible::Crucible,
        &infernix::Infernix,
        &ollama::Ollama,
        &lmstudio::LmStudio,
        &tabby::Tabby,
        &strata::Strata,
        &vllm::Vllm,
        &sglang::SgLang,
        &tgi::Tgi,
    ]
}

/// Pre-adapter default behaviour: anything unclaimed scrapes exactly like a
/// bare llama.cpp server (the historical single-strategy path).
pub const FALLBACK: &dyn EngineAdapter = &llamacpp::LlamaCpp;

pub fn detect(p: &EngineProbe) -> &'static dyn EngineAdapter {
    registry()
        .iter()
        .copied()
        .find(|a| a.detect(p))
        .unwrap_or(FALLBACK)
}

/// Detection routes still worth probing (deduped, registry order) — empty
/// only when the payload is already decisive: a specific engine matched,
/// or the NATIVE llama.cpp signature spoke (real `/slots` or `llamacpp:*`
/// metrics — Ollama/LM Studio serve neither). A bare OpenAI listing alone
/// stays ambiguous and still gets the one-time extra probes, so exotic
/// engines behind it are never missed.
pub fn pending_detect_extras(p: &EngineProbe) -> Vec<&'static str> {
    let decisive = registry().iter().any(|a| a.detect(p))
        || p.slots.is_some()
        || p.has_metric_prefix("llamacpp:");
    let mut out: Vec<&'static str> = Vec::new();
    if decisive {
        return out;
    }
    for a in registry() {
        for path in a.detect_extras() {
            if !out.contains(path) {
                out.push(path);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<&str> = registry().iter().map(|a| a.id()).collect();
        ids.push(FALLBACK.id());
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n, "adapter ids must be unique");
    }

    #[test]
    fn undecided_probe_lists_all_extra_routes_deduped() {
        let routes = pending_detect_extras(&EngineProbe::default());
        assert!(routes.contains(&"/api/ps"));
        assert!(routes.contains(&"/api/v0/models"));
        assert!(routes.contains(&"/get_model_info"));
        assert!(routes.contains(&"/v1/health"));
        assert!(routes.contains(&"/info"));
        assert!(routes.contains(&"/running"));
        assert!(routes.contains(&"/v1/identity"));
        let mut sorted = routes.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), routes.len(), "routes must be deduped");
    }

    #[test]
    fn decisive_primary_skips_all_extra_probing() {
        let p = EngineProbe {
            models: Some(json!({"data": [{"id": "m", "owned_by": "vllm"}]})),
            ..Default::default()
        };
        assert_eq!(detect(&p).id(), "vllm");
        assert!(pending_detect_extras(&p).is_empty());
        // Unclaimed listing is NOT decisive: extras still get their one
        // probe (an exotic engine may hide behind it), then llama.cpp.
        let bare = EngineProbe {
            models: Some(json!({"data": [{"id": "m", "owned_by": "llamacpp"}]})),
            ..Default::default()
        };
        assert_eq!(detect(&bare).id(), "llama.cpp");
        assert!(!pending_detect_extras(&bare).is_empty());
        // The native signature IS decisive — no extra HTTP at all.
        let native = EngineProbe {
            slots: Some(json!([])),
            ..Default::default()
        };
        assert!(pending_detect_extras(&native).is_empty());
    }
}
