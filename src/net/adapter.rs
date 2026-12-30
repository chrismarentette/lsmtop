//! EngineAdapter seam (card id:d0eff2): the single place where an engine's
//! HTTP surface and metric dialect become the canonical llama.cpp view the
//! sampler consumes. Engines never leak ad-hoc branches into the scraper —
//! they declare WHAT to fetch (`ScrapePlan`) and HOW to canonicalize
//! (`normalize` / `derive_slots` / `models_fallback`).
//!
//! Canonical view the sampler already consumes:
//!   * `models`  — OpenAI-ish `{"data":[{"id":...}]}` payload
//!   * `slots`   — array of llama.cpp-style slot objects
//!   * `metrics` — Prometheus map carrying canonical `llamacpp:*` keys
//!
//! Adapters ADD canonical aliases and never rewrite the engine's own
//! series (every alias is add-only and idempotent — a real llama.cpp
//! endpoint that also carries foreign series keeps its own truth).

use serde_json::Value;
use std::collections::HashMap;

use crate::net::prom;

/// Everything probed about one HTTP endpoint: the primary llama.cpp-shaped
/// routes plus the engine-specific JSON routes (`extra`, keyed by path).
#[derive(Debug, Clone, Default)]
pub struct EngineProbe {
    /// `/models` (llama.cpp shape) or `/v1/models` fallback (OpenAI shape).
    pub models: Option<Value>,
    /// Native llama.cpp-style `/slots` payload.
    pub slots: Option<Value>,
    /// Parsed `/metrics` (native engine keys + canonical `llamacpp:*`).
    pub metrics: Option<HashMap<String, f64>>,
    /// Raw `/metrics` body — needed to SUM counters that Prometheus splits
    /// across label sets (SGLang doubles every counter on `is_streaming`;
    /// last-value-wins parsing alone would drop a whole half).
    pub metrics_raw: Option<String>,
    /// Engine-specific JSON routes (`/api/ps`, `/v1/health`, ...).
    pub extra: HashMap<String, Value>,
}

impl EngineProbe {
    pub fn extra_at(&self, path: &str) -> Option<&Value> {
        self.extra.get(path)
    }

    pub fn metric(&self, name: &str) -> Option<f64> {
        self.metrics.as_ref().and_then(|m| m.get(name)).copied()
    }

    pub fn has_metric_prefix(&self, prefix: &str) -> bool {
        self.metrics
            .as_ref()
            .map(|m| m.keys().any(|k| k.starts_with(prefix)))
            .unwrap_or(false)
    }

    /// True when `/models`/`/v1/models` data[] carries an `owned_by` equal
    /// to `want` (case-insensitive).
    pub fn owned_by_is(&self, want: &str) -> bool {
        self.any_owned_by(|o| o.eq_ignore_ascii_case(want))
    }

    pub fn owned_by_contains(&self, want: &str) -> bool {
        self.any_owned_by(|o| o.to_ascii_lowercase().contains(want))
    }

    fn any_owned_by(&self, pred: impl Fn(&str) -> bool) -> bool {
        let Some(models) = &self.models else {
            return false;
        };
        let Some(arr) = models
            .get("data")
            .and_then(|d| d.as_array())
            .or_else(|| models.as_array())
        else {
            return false;
        };
        arr.iter().any(|m| {
            m.get("owned_by")
                .and_then(|o| o.as_str())
                .is_some_and(&pred)
        })
    }
}

/// What a resolved engine needs fetched EVERY tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrapePlan {
    /// Serves native llama.cpp-style `/slots`.
    pub slots: bool,
    /// Serves Prometheus `/metrics`.
    pub prom: bool,
    /// Engine-specific JSON routes fetched each tick (loopback-cheap).
    pub extras: &'static [&'static str],
}

impl ScrapePlan {
    /// The native surface — the pre-adapter default, byte-identical scraping.
    pub const LLAMA: ScrapePlan = ScrapePlan {
        slots: true,
        prom: true,
        extras: &[],
    };
}

pub trait EngineAdapter: Send + Sync {
    /// Stable short id (`"vllm"`, `"ollama"`, ...) for tests and journaling.
    fn id(&self) -> &'static str;
    /// Payload-driven detection — never a config label (the house law).
    fn detect(&self, p: &EngineProbe) -> bool;
    fn plan(&self) -> ScrapePlan;
    /// JSON routes fetched ONLY during engine resolution, deduped and probed
    /// only when the primary payload is not already decisive.
    fn detect_extras(&self) -> &'static [&'static str] {
        &[]
    }
    /// Map the engine's Prometheus series onto canonical `llamacpp:*` keys.
    /// Add-only, idempotent, order-safe.
    fn normalize(&self, _m: &mut HashMap<String, f64>, _raw: Option<&str>) {}
    /// Synthesize llama.cpp-style slots for engines without native `/slots`.
    fn derive_slots(&self, _p: &EngineProbe) -> Option<Vec<Value>> {
        None
    }
    /// OpenAI-ish model listing when neither `/models` nor `/v1/models`
    /// answers (e.g. pre-OpenAI Ollama with only `/api/tags`).
    fn models_fallback(&self, _p: &EngineProbe) -> Option<Value> {
        None
    }
}

/// Add-only counter alias preferring the SUM of every series of the family
/// across label splits (needs the raw body), falling back to the parsed
/// single value. First listed source wins.
pub fn alias_sum(m: &mut HashMap<String, f64>, raw: Option<&str>, dst: &str, srcs: &[&str]) {
    if m.contains_key(dst) {
        return;
    }
    for src in srcs {
        let v = raw
            .and_then(|t| prom::sum_family(t, src))
            .or_else(|| m.get(*src).copied());
        if let Some(v) = v {
            m.insert(dst.to_string(), v);
            return;
        }
    }
}

/// Add-only single-series alias (gauges; parsed map is the source).
pub fn alias_copy(m: &mut HashMap<String, f64>, dst: &str, srcs: &[&str]) {
    if m.contains_key(dst) {
        return;
    }
    for src in srcs {
        if let Some(&v) = m.get(*src) {
            m.insert(dst.to_string(), v);
            return;
        }
    }
}

/// The synthetic-slot contract for engines without `/slots`:
///   * `n_generated_tokens` — the engine's CUMULATIVE generation counter.
///     The sampler reads organic per-tick deltas from it, so the engine-truth
///     laws (organic GEN only, prefill vetoes decode) hold unchanged.
///   * `n_prompt_tokens_processed` — the engine's CUMULATIVE prompt counter:
///     advancing deltas ARE the prefill evidence.
///   * `kv` — `Some((used, total))` maps to `n_prompt_tokens` / `n_ctx` so
///     the existing `KV = pt / n_ctx` math lands exactly; the PCT form
///     passes `total = 100.0` with `used` = occupancy percent.
///   * `synthetic: true` marks the slot as adapter-derived.
///
/// `None` fields are OMITTED — never fabricated as zero.
pub fn synth_slot(
    id: u64,
    is_processing: bool,
    gen_total: Option<f64>,
    prompt_total: Option<f64>,
    kv: Option<(f64, f64)>,
) -> Value {
    let mut sl = serde_json::json!({
        "id": id,
        "is_processing": is_processing,
        "synthetic": true,
    });
    if let Some(v) = gen_total {
        sl["n_generated_tokens"] = v.into();
    }
    if let Some(v) = prompt_total {
        sl["n_prompt_tokens_processed"] = v.into();
    }
    if let Some((used, total)) = kv {
        sl["n_prompt_tokens"] = used.into();
        sl["n_ctx"] = total.into();
    }
    sl
}

/// KV pair from a 0..1 usage gauge (vLLM/SGLang report ratios).
pub fn kv_from_ratio(ratio: Option<f64>) -> Option<(f64, f64)> {
    ratio.map(|r| ((r * 100.0).clamp(0.0, 100.0), 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe_with_models(v: Value) -> EngineProbe {
        EngineProbe {
            models: Some(v),
            ..Default::default()
        }
    }

    #[test]
    fn owned_by_reads_both_payload_shapes() {
        assert!(probe_with_models(json!({"data":[{"id":"m","owned_by":"vLLM"}]})).owned_by_is("vllm"));
        assert!(probe_with_models(json!([{"id":"m","owned_by":"ollama"}])).owned_by_is("ollama"));
        assert!(probe_with_models(json!({"data":[{"id":"m","owned_by":"lmstudio-ai"}]}))
            .owned_by_contains("lmstudio"));
        assert!(!probe_with_models(json!({"data":[{"id":"m"}]})).owned_by_is("vllm"));
        assert!(!EngineProbe::default().owned_by_is("vllm"));
    }

    #[test]
    fn alias_sum_is_add_only_and_idempotent() {
        let raw = "fam_total{a=\"1\"} 5\nfam_total{a=\"2\"} 7\n";
        let mut m = HashMap::new();
        alias_sum(&mut m, Some(raw), "llamacpp:dst", &["fam_total"]);
        alias_sum(&mut m, Some(raw), "llamacpp:dst", &["fam_total"]);
        assert_eq!(m.get("llamacpp:dst"), Some(&12.0));
        // NEGATIVE CONTROL: an existing canonical key is never rewritten.
        let mut keep = HashMap::new();
        keep.insert("llamacpp:dst".to_string(), 1.0);
        alias_sum(&mut keep, Some(raw), "llamacpp:dst", &["fam_total"]);
        assert_eq!(keep.get("llamacpp:dst"), Some(&1.0));
    }

    #[test]
    fn synth_slot_omits_unknown_fields_never_fabricates() {
        let sl = synth_slot(0, false, None, None, None);
        assert!(sl.get("n_generated_tokens").is_none());
        assert!(sl.get("n_prompt_tokens").is_none());
        assert_eq!(sl["synthetic"], json!(true));
        let full = synth_slot(2, true, Some(9.0), Some(80.0), Some((12.0, 100.0)));
        assert_eq!(full["n_generated_tokens"], json!(9.0));
        assert_eq!(full["n_ctx"], json!(100.0));
    }

    #[test]
    fn kv_ratio_clamps() {
        assert_eq!(kv_from_ratio(Some(0.42)), Some((42.0, 100.0)));
        assert_eq!(kv_from_ratio(Some(1.7)), Some((100.0, 100.0)));
        assert_eq!(kv_from_ratio(None), None);
    }
}
