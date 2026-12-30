//! Ollama (`/api/ps` + `/api/tags` + `/v1/models`).
//! `/api/ps` reports loaded models with `size`, `size_vram`, `expires_at`
//! and `context_length` — but NO token counters and no busy signal, so
//! lanes show occupancy and context capacity while phase stays Idle.
//! The engine-truth law forbids fabricating GEN from presence alone.

use serde_json::Value;

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};

pub struct Ollama;

pub fn ps_models(p: &EngineProbe) -> Vec<&Value> {
    p.extra_at("/api/ps")
        .and_then(|v| v.get("models"))
        .and_then(|m| m.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

impl EngineAdapter for Ollama {
    fn id(&self) -> &'static str {
        "ollama"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        if p.owned_by_is("ollama") {
            return true;
        }
        // /api/ps and /api/tags share the {"models":[...]} envelope.
        let tags_is_ollama = p
            .extra_at("/api/tags")
            .and_then(|v| v.get("models"))
            .and_then(|m| m.as_array())
            .is_some();
        let ps_shape = p
            .extra_at("/api/ps")
            .and_then(|v| v.get("models"))
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter().all(|m| {
                    m.get("name").is_some() && (m.get("size_vram").is_some() || m.get("expires_at").is_some())
                })
            })
            .unwrap_or(false);
        tags_is_ollama || ps_shape
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            // Ollama serves Prometheus /metrics on Linux/service installs;
            // elsewhere it 404s and metrics stay honestly absent.
            prom: true,
            extras: &["/api/ps", "/api/tags"],
        }
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/api/ps", "/api/tags"]
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let models = ps_models(p);
        if models.is_empty() {
            return Some(Vec::new());
        }
        let slots = models
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let ctx = m.get("context_length").and_then(|c| c.as_f64());
                crate::net::adapter::synth_slot(
                    i as u64,
                    false, // no activity signal exists — never claim busy
                    None,
                    None,
                    ctx.map(|c| (0.0, c)), // capacity known, occupancy not
                )
            })
            .collect();
        Some(slots)
    }
    fn models_fallback(&self, p: &EngineProbe) -> Option<Value> {
        // Pre-OpenAI Ollama: only /api/tags answers.
        let models = p
            .extra_at("/api/tags")?
            .get("models")?
            .as_array()?
            .iter()
            .filter_map(|m| m.get("name").and_then(|n| n.as_str()))
            .map(|n| serde_json::json!({"id": n, "owned_by": "ollama"}))
            .collect::<Vec<_>>();
        Some(serde_json::json!({"object": "list", "data": models}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(ps: Value) -> EngineProbe {
        let mut extra = std::collections::HashMap::new();
        extra.insert("/api/ps".to_string(), ps);
        EngineProbe {
            extra,
            ..Default::default()
        }
    }

    #[test]
    fn ps_envelope_detects_and_derives_capacity_slots() {
        // Doc example shape: one resident model, 4096 ctx, 5.3 GiB VRAM.
        let p = probe(json!({"models": [{
            "name": "gemma4", "model": "gemma4", "size": 6591830464u64,
            "expires_at": "2025-10-17T16:47:07.93355-07:00",
            "size_vram": 5333539264u64, "context_length": 4096
        }]}));
        assert!(Ollama.detect(&p));
        let slots = Ollama.derive_slots(&p).unwrap();
        assert_eq!(slots[0]["is_processing"], json!(false));
        assert_eq!(slots[0]["n_ctx"], json!(4096.0));
        assert!(slots[0].get("n_generated_tokens").is_none());
    }

    #[test]
    fn empty_ps_is_an_empty_lane_set_not_none() {
        let p = probe(json!({"models": []}));
        assert_eq!(Ollama.derive_slots(&p), Some(Vec::new()));
    }

    #[test]
    fn tags_fallback_builds_openai_listing() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "/api/tags".to_string(),
            json!({"models": [{"name": "llama3:8b"}, {"name": "qwen2.5"}]}),
        );
        let p = EngineProbe {
            extra,
            ..Default::default()
        };
        assert!(Ollama.detect(&p));
        let m = Ollama.models_fallback(&p).unwrap();
        assert_eq!(m["data"][0]["id"], json!("llama3:8b"));
        assert_eq!(m["data"][1]["owned_by"], json!("ollama"));
    }
}
