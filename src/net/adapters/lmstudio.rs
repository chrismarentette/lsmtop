//! LM Studio (`/v1/models` + `GET /api/v0/models`, LM Studio >= 0.3.6).
//! `/api/v0/models` carries per-model `state` ("loaded" | "loading" |
//! "not-loaded") and `max_context_length` but no throughput or occupancy —
//! lanes show loaded models and context capacity, phase stays Idle
//! (fabrication ban).

use serde_json::Value;

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};

pub struct LmStudio;

fn v0_data(p: &EngineProbe) -> Option<&Vec<Value>> {
    p.extra_at("/api/v0/models")?.get("data")?.as_array()
}

fn loaded(m: &Value) -> bool {
    matches!(
        m.get("state").and_then(|s| s.as_str()),
        Some("loaded") | Some("loading")
    )
}

impl EngineAdapter for LmStudio {
    fn id(&self) -> &'static str {
        "lmstudio"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        if p.owned_by_contains("lmstudio") {
            return true;
        }
        v0_data(p)
            .and_then(|d| d.first())
            .map(|m| m.get("state").is_some() && m.get("type").is_some())
            .unwrap_or(false)
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: false,
            extras: &["/api/v0/models"],
        }
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/api/v0/models"]
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let data = v0_data(p)?;
        let slots = data
            .iter()
            .filter(|m| loaded(m))
            .enumerate()
            .map(|(i, m)| {
                let ctx = m.get("max_context_length").and_then(|c| c.as_f64());
                crate::net::adapter::synth_slot(
                    i as u64,
                    false,
                    None,
                    None,
                    ctx.map(|c| (0.0, c)),
                )
            })
            .collect();
        Some(slots)
    }
    fn models_fallback(&self, p: &EngineProbe) -> Option<Value> {
        // Prefer loaded models for the banner; listing every downloaded
        // model would flood the lane table with things that are not serving.
        let data = v0_data(p)?;
        let mut ids: Vec<&str> = data
            .iter()
            .filter(|m| loaded(m))
            .filter_map(|m| m.get("id").and_then(|i| i.as_str()))
            .collect();
        if ids.is_empty() {
            ids = data
                .iter()
                .filter_map(|m| m.get("id").and_then(|i| i.as_str()))
                .take(1)
                .collect();
        }
        let arr: Vec<Value> = ids
            .iter()
            .map(|id| serde_json::json!({"id": id, "owned_by": "lmstudio"}))
            .collect();
        Some(serde_json::json!({"object": "list", "data": arr}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(v0: Value) -> EngineProbe {
        let mut extra = std::collections::HashMap::new();
        extra.insert("/api/v0/models".to_string(), v0);
        EngineProbe {
            extra,
            ..Default::default()
        }
    }

    #[test]
    fn v0_listing_detects_and_lists_only_loaded() {
        // Doc example plus one loaded model.
        let p = probe(json!({"object": "list", "data": [
            {"id": "qwen2-vl-7b-instruct", "type": "vlm", "state": "not-loaded",
             "max_context_length": 32768},
            {"id": "meta-llama-3.1-8b-instruct", "type": "llm", "state": "loaded",
             "max_context_length": 131072}
        ]}));
        assert!(LmStudio.detect(&p));
        let slots = LmStudio.derive_slots(&p).unwrap();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0]["n_ctx"], json!(131072.0));
        assert_eq!(slots[0]["is_processing"], json!(false));
        let m = LmStudio.models_fallback(&p).unwrap();
        assert_eq!(m["data"].as_array().unwrap().len(), 1);
        assert_eq!(m["data"][0]["id"], json!("meta-llama-3.1-8b-instruct"));
    }

    #[test]
    fn nothing_loaded_still_lists_one_for_the_banner() {
        let p = probe(json!({"data": [
            {"id": "a", "type": "llm", "state": "not-loaded"}
        ]}));
        let m = LmStudio.models_fallback(&p).unwrap();
        assert_eq!(m["data"][0]["id"], json!("a"));
        assert!(LmStudio.derive_slots(&p).unwrap().is_empty());
    }

    #[test]
    fn plain_openai_listing_is_not_lmstudio() {
        // NEGATIVE CONTROL: bare /v1/models without the LM Studio marker
        // stays llama.cpp territory.
        let p = EngineProbe {
            models: Some(json!({"data": [{"id": "m", "owned_by": "llamacpp"}]})),
            ..Default::default()
        };
        assert!(!LmStudio.detect(&p));
    }
}
