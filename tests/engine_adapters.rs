//! id:d0eff2 — per-engine fixture contract tests: the detection matrix
//! (winner + every other adapter as negative control) and the canonical
//! metric tables, fully offline against `tests/fixtures/engines/<id>/`.

mod common;

use common::load_probe;
use lsmtop::net::adapter::{EngineAdapter, EngineProbe};
use lsmtop::net::adapters::{detect, registry, FALLBACK};
use serde_json::json;

const ENGINES: [(&str, &str); 12] = [
    ("strata", "strata"),
    ("infernix", "infernix"),
    ("vllm", "vllm"),
    ("sglang", "sglang"),
    ("tgi", "tgi"),
    ("ollama", "ollama"),
    ("lmstudio", "lmstudio"),
    ("tabby", "tabbyapi"),
    ("basalt", "basalt"),
    ("llamaswap", "llama-swap"),
    ("llamacpp", "llama.cpp"),
    ("unknown", "llama.cpp"), // documented fallback
];

#[test]
fn detection_matrix_one_winner_per_engine_and_no_cross_claims() {
    for (dir, expect) in ENGINES {
        let p = load_probe(dir);
        assert_eq!(detect(&p).id(), expect, "winner for fixture {dir}");
        if expect != FALLBACK.id() {
            for a in registry() {
                if a.id() != expect {
                    assert!(!a.detect(&p), "adapter {} must NOT claim fixture {dir}", a.id());
                }
            }
        }
    }
}

/// Resolve the engine, then run its normalization over the fixture probe —
/// exactly what a live scrape does per tick.
fn normalized(dir: &str) -> EngineProbe {
    let mut p = load_probe(dir);
    let ad = detect(&p);
    if let Some(m) = p.metrics.as_mut() {
        ad.normalize(m, p.metrics_raw.as_deref());
    }
    p
}

fn metric(p: &EngineProbe, k: &str) -> Option<f64> {
    p.metrics.as_ref().and_then(|m| m.get(k)).copied()
}

#[test]
fn vllm_fixture_becomes_canonical_llamacpp_view() {
    let p = normalized("vllm");
    // label-split generation counter: 15230 + 2770 (spec-decode runner)
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(18000.0));
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(98210.0));
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_seconds_total"), Some(214.5));
    assert_eq!(metric(&p, "llamacpp:prompt_seconds_total"), Some(12.25));
    assert_eq!(metric(&p, "llamacpp:requests_processing"), Some(1.0));
    assert_eq!(metric(&p, "llamacpp:requests_deferred"), Some(0.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_draft_tokens_total"), Some(4410.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_accepted_tokens_total"), Some(3010.0));
    // native series untouched
    assert_eq!(metric(&p, "vllm:generation_tokens_total"), Some(2770.0)); // last-wins parsed
    let slots = detect(&p).derive_slots(&p).expect("vllm derives a slot");
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert_eq!(slots[0]["n_generated_tokens"], json!(18000.0)); // SUMMED canonical
    assert_eq!(slots[0]["n_prompt_tokens"], json!(37.0)); // 0.37 × 100
    assert_eq!(slots[0]["n_ctx"], json!(100.0));
}

#[test]
fn sglang_streaming_split_counters_sum_to_truth() {
    let p = normalized("sglang");
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(1916.0)); // 961+955
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(3887.0)); // 2029+1858
    assert_eq!(metric(&p, "llamacpp:requests_processing"), Some(2.0));
    assert_eq!(metric(&p, "llamacpp:requests_deferred"), Some(1.0));
    let slots = detect(&p).derive_slots(&p).unwrap();
    // KV math keeps float64 artifacts (0.28 * 100); assert with tolerance.
    let kv = slots[0]["n_prompt_tokens"].as_f64().unwrap();
    assert!((kv - 28.0).abs() < 1e-9, "kv {kv}");
    assert_eq!(slots[0]["n_ctx"], json!(100.0));
    assert_eq!(slots[0]["n_generated_tokens"], json!(3887.0));
}

#[test]
fn tgi_histogram_sums_feed_cumulative_counters() {
    let p = normalized("tgi");
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(1450.0));
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(9800.0));
    assert_eq!(metric(&p, "llamacpp:requests_processing"), Some(1.0));
    assert_eq!(metric(&p, "llamacpp:requests_deferred"), Some(2.0));
    let slots = detect(&p).derive_slots(&p).unwrap();
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert!(slots[0].get("n_ctx").is_none(), "TGI KV occupancy honestly absent");
}

#[test]
fn ollama_ps_gives_capacity_slots_never_activity() {
    let p = load_probe("ollama");
    let ad = detect(&p);
    assert_eq!(ad.id(), "ollama");
    let slots = ad.derive_slots(&p).unwrap();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0]["is_processing"], json!(false)); // no busy signal exists
    assert_eq!(slots[0]["n_ctx"], json!(4096.0));
    assert!(slots[0].get("n_generated_tokens").is_none()); // never fabricated
    assert!(p.metrics.is_none()); // fixture serves no /metrics
}

#[test]
fn lmstudio_only_loaded_models_become_slots() {
    let p = load_probe("lmstudio");
    let ad = detect(&p);
    assert_eq!(ad.id(), "lmstudio");
    let slots = ad.derive_slots(&p).unwrap();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0]["n_ctx"], json!(131072.0));
}

#[test]
fn tabby_pattern_aliases_survive_metric_name_drift() {
    let p = normalized("tabby");
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(91234.0));
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(40210.0));
    let slots = detect(&p).derive_slots(&p).unwrap();
    assert_eq!(slots[0]["n_prompt_tokens"], json!(3010.0));
    assert_eq!(slots[0]["n_ctx"], json!(8192.0));
    assert_eq!(slots[0]["is_processing"], json!(false));
}

#[test]
fn basalt_canonicalizes_but_never_invents_slots() {
    let p = normalized("basalt");
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(1128410.0));
    // id:219bb8 law: prompt canonical key = uncached computed tokens
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(8587064.0));
    assert!(detect(&p).plan().slots, "basalt has native /slots");
    assert!(
        detect(&p).derive_slots(&p).is_none(),
        "native-slot engines must not derive — the scrape keeps the real slots"
    );
}

#[test]
fn llamacpp_surface_is_a_no_op_passthrough() {
    let raw = load_probe("llamacpp");
    let p = normalized("llamacpp");
    // NEGATIVE CONTROL: normalize must not touch a genuine llamacpp map.
    assert_eq!(p.metrics, raw.metrics);
    assert!(detect(&p).plan().slots);
    assert!(detect(&p).derive_slots(&p).is_none());
}

#[test]
fn llamaswap_router_resolves_to_its_identity() {
    let p = load_probe("llamaswap");
    assert_eq!(detect(&p).id(), "llama-swap");
}

#[test]
fn unknown_junk_falls_back_without_claiming_data() {
    let p = load_probe("unknown");
    let ad = detect(&p);
    assert_eq!(ad.id(), "llama.cpp");
    assert!(ad.plan().slots); // historical single-strategy scraping
}

#[test]
fn strata_fixture_becomes_canonical_llamacpp_view_and_vllm_rejects() {
    let p = normalized("strata");
    assert_eq!(detect(&p).id(), "strata");
    assert!(!lsmtop::net::adapters::vllm::Vllm.detect(&p));
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(4200.0));
    // 12000 prompt - 3000 prefix cache hits = 9000 uncached
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(9000.0));
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_seconds_total"), Some(60.0));
    assert_eq!(metric(&p, "llamacpp:prompt_seconds_total"), Some(10.0));
    assert_eq!(metric(&p, "llamacpp:requests_processing"), Some(1.0));
    assert_eq!(metric(&p, "llamacpp:requests_deferred"), Some(0.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_draft_tokens_total"), Some(800.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_accepted_tokens_total"), Some(600.0));
    let slots = detect(&p).derive_slots(&p).expect("strata derives a slot");
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert_eq!(slots[0]["n_generated_tokens"], json!(4200.0));
    assert_eq!(slots[0]["n_prompt_tokens_processed"], json!(9000.0));
    assert_eq!(slots[0]["n_prompt_tokens"], json!(25.0));
    assert_eq!(slots[0]["n_ctx"], json!(100.0));
    assert!(detect(&p).plan().slots, "strata must scrape real /slots when available");
}

#[test]
fn strata_nemochonk_keeps_real_slots_and_derives_with_llamacpp_fallback() {
    let mut metrics = std::collections::HashMap::new();
    metrics.insert("strata:conversation_cache_hits_total".to_string(), 12.0);
    metrics.insert("strata:conversation_spill_bytes".to_string(), 0.0);
    metrics.insert("llamacpp:tokens_predicted_total".to_string(), 500.0);
    metrics.insert("llamacpp:requests_processing".to_string(), 2.0);
    metrics.insert("llamacpp:kv_cache_usage_ratio".to_string(), 0.42);
    let p = EngineProbe {
        models: Some(json!({"data": [{"id": "Mistral-5-Nano"}]})),
        slots: Some(json!([
            {"id": 0, "is_processing": true},
            {"id": 1, "is_processing": true}
        ])),
        metrics: Some(metrics),
        metrics_raw: None,
        extra: std::collections::HashMap::new(),
    };
    let ad = detect(&p);
    assert_eq!(ad.id(), "strata");
    assert!(ad.plan().slots, "strata plan must enable /slots");
    let derived = ad.derive_slots(&p).expect("fallback derives slot from llamacpp metrics");
    assert_eq!(derived[0]["is_processing"], json!(true));
    assert_eq!(derived[0]["n_prompt_tokens"], json!(42.0));
}

#[test]
fn infernix_fixture_reuses_slots_and_maps_counters() {
    let p = normalized("infernix");
    assert_eq!(detect(&p).id(), "infernix");
    assert!(detect(&p).plan().slots, "infernix reuses native /slots");
    assert_eq!(metric(&p, "llamacpp:prompt_tokens_total"), Some(9000.0));
    assert_eq!(metric(&p, "llamacpp:tokens_predicted_total"), Some(1800.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_draft_tokens_total"), Some(500.0));
    assert_eq!(metric(&p, "llamacpp:spec_decode_num_accepted_tokens_total"), Some(375.0));
    assert_eq!(metric(&p, "llamacpp:n_decode_total"), Some(450.0));
}

#[test]
fn crucible_detects_via_identity_and_derives_kv_from_pool() {
    let mut extra = std::collections::HashMap::new();
    extra.insert(
        "/v1/identity".to_string(),
        json!({"engine": "Crucible", "version": "0.1.0"}),
    );
    extra.insert(
        "/v1/crucible/kv-pool".to_string(),
        json!({"used_bytes": 512.0, "total_bytes": 1024.0, "active_streams": 2}),
    );
    let p = EngineProbe {
        extra,
        ..Default::default()
    };
    let ad = detect(&p);
    assert_eq!(ad.id(), "crucible");
    assert_eq!(ad.detect_extras(), &["/v1/identity"]);
    assert_eq!(ad.plan().extras, &["/v1/crucible/kv-pool"]);
    assert!(!ad.plan().slots);
    assert!(ad.plan().prom);
    let slots = ad.derive_slots(&p).expect("crucible derives slot from kv-pool");
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert_eq!(slots[0]["n_prompt_tokens"], json!(512.0));
    assert_eq!(slots[0]["n_ctx"], json!(1024.0));
}

#[test]
fn crucible_detects_via_owned_by_and_metric_prefix() {
    let by_owner = EngineProbe {
        models: Some(json!({"data": [{"id": "m", "owned_by": "crucible"}]})),
        ..Default::default()
    };
    assert_eq!(detect(&by_owner).id(), "crucible");

    let mut metrics = std::collections::HashMap::new();
    metrics.insert("crucible_kv_cache_usage_ratio".to_string(), 0.25);
    metrics.insert("crucible_generation_tokens_total".to_string(), 100.0);
    let by_metric = EngineProbe {
        metrics: Some(metrics),
        ..Default::default()
    };
    assert_eq!(detect(&by_metric).id(), "crucible");
    let slots = detect(&by_metric)
        .derive_slots(&by_metric)
        .expect("crucible derives slot from metrics");
    assert_eq!(slots[0]["n_generated_tokens"], json!(100.0));
    assert_eq!(slots[0]["n_prompt_tokens"], json!(25.0));
    assert_eq!(slots[0]["n_ctx"], json!(100.0));
}
