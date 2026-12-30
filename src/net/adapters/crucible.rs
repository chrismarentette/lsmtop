//! Crucible read-only adapter (card id:49324f).
//! Strictly GET read-only routes ONLY — NEVER calls `POST /v1/crucible/kv-pool/release`.

use serde_json::Value;

use crate::net::adapter::{kv_from_ratio, synth_slot, EngineAdapter, EngineProbe, ScrapePlan};

pub struct Crucible;

fn identity_is_crucible(v: &Value) -> bool {
    ["engine", "name", "server"].iter().any(|k| {
        v.get(*k)
            .and_then(|x| x.as_str())
            .is_some_and(|s| s.to_ascii_lowercase().contains("crucible"))
    })
}

fn kv_from_pool(pool: &Value) -> Option<(f64, f64)> {
    let pair = |used_k: &str, total_k: &str| -> Option<(f64, f64)> {
        let used = pool.get(used_k)?.as_f64()?;
        let total = pool.get(total_k)?.as_f64()?;
        (total > 0.0).then_some((used, total))
    };
    pair("used_bytes", "total_bytes")
        .or_else(|| pair("used_blocks", "total_blocks"))
        .or_else(|| {
            let ratio = pool
                .get("usage_ratio")
                .or_else(|| pool.get("utilization"))
                .and_then(|x| x.as_f64());
            kv_from_ratio(ratio)
        })
}

impl EngineAdapter for Crucible {
    fn id(&self) -> &'static str {
        "crucible"
    }

    fn detect(&self, p: &EngineProbe) -> bool {
        p.owned_by_is("crucible")
            || p.has_metric_prefix("crucible_")
            || p.has_metric_prefix("crucible:")
            || p.extra_at("/v1/identity")
                .is_some_and(identity_is_crucible)
            || p.extra_at("/v1/crucible/kv-pool").is_some()
    }

    fn detect_extras(&self) -> &'static [&'static str] {
        &["/v1/identity"]
    }

    fn plan(&self) -> ScrapePlan {
        ScrapePlan {
            slots: false,
            prom: true,
            extras: &["/v1/crucible/kv-pool"],
        }
    }

    fn derive_slots(&self, p: &EngineProbe) -> Option<Vec<Value>> {
        let pool = p.extra_at("/v1/crucible/kv-pool");
        let kv = pool.and_then(kv_from_pool).or_else(|| {
            kv_from_ratio(
                p.metric("llamacpp:kv_cache_usage_ratio")
                    .or_else(|| p.metric("crucible_kv_cache_usage_ratio")),
            )
        });
        let active_streams = pool
            .and_then(|v| {
                v.get("active_streams")
                    .or_else(|| v.get("active_requests"))
                    .and_then(|x| x.as_f64())
            })
            .or_else(|| p.metric("llamacpp:requests_processing"))
            .or_else(|| p.metric("crucible_requests_processing"));
        let gen = p
            .metric("llamacpp:tokens_predicted_total")
            .or_else(|| p.metric("crucible_generation_tokens_total"));
        let prompt = p
            .metric("llamacpp:prompt_tokens_total")
            .or_else(|| p.metric("crucible_prompt_tokens_total"));
        if kv.is_none() && active_streams.is_none() && gen.is_none() && prompt.is_none() {
            return None;
        }
        let busy = active_streams.unwrap_or(0.0) > 0.5;
        Some(vec![synth_slot(0, busy, gen, prompt, kv)])
    }
}
