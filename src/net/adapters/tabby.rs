//! TabbyAPI / ExLlamaV2-V3 (`/v1/health`, `/v1/model`, `/v1/lora`, optional
//! Prometheus `/metrics`).
//!
//! ExLlama metric names drift between TabbyAPI releases, so this adapter
//! aliases by NAME PATTERN over `exllama*`/`tabbyapi*` keys instead of
//! pinning exact spellings: any counter containing `tokens_generated` feeds
//! the canonical GEN total, any `*_context_length` pair feeds KV. What is
//! not exposed stays honestly absent — phase is never fabricated.

use std::collections::HashMap;

use serde_json::Value;

use crate::net::adapter::{EngineAdapter, EngineProbe, ScrapePlan};

pub struct Tabby;

fn is_tabby_series(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.starts_with("exllama") || l.starts_with("tabbyapi")
}

/// Deterministic pick: first matching key in sorted order (pattern aliases
/// must never depend on HashMap iteration order).
fn first_metric(m: &HashMap<String, f64>, pred: impl Fn(&str) -> bool) -> Option<f64> {
    let mut keys: Vec<&String> = m.keys().filter(|k| pred(k)).collect();
    keys.sort();
    keys.first().and_then(|k| m.get(*k)).copied()
}

impl EngineAdapter for Tabby {
    fn id(&self) -> &'static str {
        "tabbyapi"
    }
    fn detect(&self, p: &EngineProbe) -> bool {
        let health = p.extra_at("/v1/health");
        let health_hit = health
            .map(|v| v.get("model_name").is_some() || v.get("model_info").is_some())
            .unwrap_or(false);
        let lora_hit = p
            .extra_at("/v1/lora")
            .and_then(|v| v.get("loras"))
            .and_then(|l| l.as_array())
            .is_some();
        let series_hit = p
            .metrics
            .as_ref()
            .map(|m| m.keys().any(|k| is_tabby_series(k)))
            .unwrap_or(false);
        health_hit || lora_hit || series_hit
    }
    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: true,
            extras: &["/v1/health", "/v1/lora"],
        }
    }
    fn detect_extras(&self) -> &'static [&'static str] {
        &["/v1/health", "/v1/lora"]
    }
    fn normalize(&self, m: &mut HashMap<String, f64>, _raw: Option<&str>) {
        if !m.contains_key("llamacpp:tokens_predicted_total") {
            if let Some(v) = first_metric(m, |k| {
                is_tabby_series(k) && k.to_ascii_lowercase().contains("tokens_generated")
            }) {
                m.insert("llamacpp:tokens_predicted_total".to_string(), v);
            }
        }
        if !m.contains_key("llamacpp:prompt_tokens_total") {
            if let Some(v) = first_metric(m, |k| {
                let l = k.to_ascii_lowercase();
                is_tabby_series(k) && l.contains("prompt_tokens") && l.contains("total")
            }) {
                m.insert("llamacpp:prompt_tokens_total".to_string(), v);
            }
        }
    }
    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let m = p.metrics.as_ref()?;
        let gen = p.metric("llamacpp:tokens_predicted_total");
        let ctx_used = first_metric(m, |k| k.to_ascii_lowercase().ends_with("current_context_length"));
        let ctx_max = first_metric(m, |k| {
            k.to_ascii_lowercase().ends_with("max_context_length")
        });
        if gen.is_none() && ctx_used.is_none() {
            return None;
        }
        let kv = match (ctx_used, ctx_max) {
            (Some(u), Some(t)) if t > 0.0 => Some((u, t)),
            _ => None,
        };
        Some(vec![crate::net::adapter::synth_slot(
            0,
            false, // no busy gauge exists in the Tabby surface — Idle only
            gen,
            p.metric("llamacpp:prompt_tokens_total"),
            kv,
        )])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe(txt: &str) -> EngineProbe {
        let map = crate::net::prom::parse_prom(txt);
        EngineProbe {
            metrics: Some(map),
            metrics_raw: Some(txt.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn health_and_lora_markers_detect() {
        let mut extra = std::collections::HashMap::new();
        extra.insert(
            "/v1/health".to_string(),
            json!({"version": "0.13.0", "model_name": "MythoMax-L2-13B", "loaded_context": null}),
        );
        extra.insert("/v1/lora".to_string(), json!({"loras": ["loras/one.safetensors"]}));
        let p = EngineProbe {
            extra,
            ..Default::default()
        };
        assert!(Tabby.detect(&p));
    }

    #[test]
    fn pattern_aliases_context_and_generation_counters() {
        // Exemplar ExLlamaV3-flavoured names; the adapter keys on the
        // pattern, so release-specific spellings still land canonically.
        let p = probe(concat!(
            "exllamav3_tokens_generated_total 91234\n",
            "exllamav3_max_context_length 8192\n",
            "exllamav3_current_context_length 3010\n",
            "exllamav3_vram_free_bytes 1000\n",
        ));
        assert!(Tabby.detect(&p));
        let mut m = p.metrics.clone().unwrap();
        Tabby.normalize(&mut m, None);
        assert_eq!(m.get("llamacpp:tokens_predicted_total"), Some(&91234.0));
        let mut p2 = p.clone();
        p2.metrics = Some(m);
        let slots = Tabby.derive_slots(&p2).unwrap();
        assert_eq!(slots[0]["n_prompt_tokens"], json!(3010.0));
        assert_eq!(slots[0]["n_ctx"], json!(8192.0));
        assert_eq!(slots[0]["is_processing"], json!(false));
    }

    #[test]
    fn foreign_series_are_never_claimed() {
        // NEGATIVE CONTROL: vLLM keys stay vLLM's, not Tabby's.
        let p = probe("vllm:generation_tokens_total 5\n");
        assert!(!Tabby.detect(&p));
        assert!(Tabby.derive_slots(&p).is_none());
    }
}
