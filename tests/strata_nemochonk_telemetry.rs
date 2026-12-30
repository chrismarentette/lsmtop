//! id:26ae0c — strata-nemochonk telemetry contract. UnbiasedHalo 306ea2f
//! made the nemochonk child serve a non-blocking `/slots` (JSON) and
//! `/metrics` (Prometheus `llamacpp:*`); these tests pin the payload
//! shapes lsmtop consumes, the fallback-engine resolution, and the
//! explicit missing-telemetry marker for children that answer 404/
//! timeout on those routes instead of silent blank dashes.
mod common;
use common::load_probe;
use lsmtop::app::SampleData;
use lsmtop::net::adapters::detect;
use lsmtop::net::{LaneSample, RouterSample};
use lsmtop::sampling::{Sampler, TelState};
use serde_json::{json, Value};
use std::collections::HashMap;

fn nemochonk_slots() -> Value {
    serde_json::from_str(include_str!("fixtures/engines/strata-nemochonk/slots.json")).unwrap()
}

fn nemochonk_metrics() -> HashMap<String, f64> {
    lsmtop::net::prom::parse_prom(include_str!(
        "fixtures/engines/strata-nemochonk/metrics.prom"
    ))
}

/// One loaded llama-swap lane (router shape: status.value loaded + args port).
fn router_sample(slots: Option<Value>, metrics: Option<HashMap<String, f64>>) -> SampleData {
    let mut lanes = HashMap::new();
    lanes.insert("mistral-5-nano".to_string(), LaneSample { slots, metrics, health: None });
    SampleData::Router(RouterSample {
        models: json!({"data": [{
            "id": "mistral-5-nano",
            "status": {"value": "loaded", "args": ["x", "--port", "18103"]}
        }]}),
        lanes,
        engine_id: None,
    })
}

#[test]
fn nemochonk_payload_feeds_every_table_cell() {
    // Tick 1: counters seed, rates stay honest at 0 (first-tick law).
    let mut v = Sampler::new();
    v.ingest(
        100.0,
        &router_sample(Some(nemochonk_slots()), Some(nemochonk_metrics())),
    );
    let r = &v.rows[0];
    assert_eq!(r.model, "mistral-5-nano");
    assert_eq!(r.tel, TelState::Ok, "both routes answered");
    assert_eq!(r.ctx_k, Some(128), "n_ctx 131072 -> 128k");
    assert_eq!(r.cache_pct, Some(50.0), "2048 cached of 4096 prompt tokens");
    assert!((r.kv - 3.125).abs() < 1e-9, "kv occupancy 4096/131072");
    assert_eq!(r.act, "1", "requests_processing gauge");
    let acc = r.acc.expect("MTP acceptance from spec-decode counters");
    assert!((acc - 71.9921875).abs() < 1e-6, "1843/2560 accepted");
    assert_eq!(
        (r.gen_ts, r.prompt_ts),
        (0.0, 0.0),
        "first tick: no rates yet"
    );
    assert_eq!(r.total_tk, None, "nothing live/cold on the first tick");

    // Tick 2 (+2s): counters advance -> measured rates ride the table.
    let mut m2 = nemochonk_metrics();
    for (k, val) in [
        ("llamacpp:tokens_predicted_total", 768.0),
        ("llamacpp:tokens_predicted_seconds_total", 16.1),
        ("llamacpp:prompt_tokens_total", 8192.0),
        ("llamacpp:prompt_seconds_total", 10.0),
        ("llamacpp:spec_decode_num_draft_tokens_total", 3840.0),
        ("llamacpp:spec_decode_num_accepted_tokens_total", 2765.0),
    ] {
        m2.insert(k.to_string(), val);
    }
    let slots2 = json!([{
        "id": 0, "n_ctx": 131072, "is_processing": true,
        "n_prompt_tokens": 4096, "n_prompt_tokens_cache": 2048,
        "n_prompt_tokens_processed": 4096, "n_generated_tokens": 768,
        "next_token": [{"n_decoded": 768}]
    }]);
    v.ingest(102.0, &router_sample(Some(slots2), Some(m2)));
    let r = &v.rows[0];
    assert!(r.gen_ts > 0.0, "decode rate measured (256 tok / 5.5 s)");
    assert!(r.prompt_ts > 0.0, "prefill rate measured");
    assert_eq!(r.tel, TelState::Ok);
}

#[test]
fn nemochonk_metrics_parse_to_the_canonical_counters() {
    // UnbiasedHalo 306ea2f serves exactly the llamacpp:* surface lsmtop reads.
    let m = nemochonk_metrics();
    for (k, want) in [
        ("llamacpp:prompt_tokens_total", 4096.0),
        ("llamacpp:prompt_seconds_total", 8.2),
        ("llamacpp:tokens_predicted_total", 512.0),
        ("llamacpp:tokens_predicted_seconds_total", 10.6),
        ("llamacpp:n_decode_total", 260.0),
        ("llamacpp:kv_cache_usage_ratio", 0.03125),
        ("llamacpp:kv_cache_tokens", 4096.0),
        ("llamacpp:requests_processing", 1.0),
        ("llamacpp:requests_deferred", 0.0),
        ("llamacpp:spec_decode_num_draft_tokens_total", 2560.0),
        ("llamacpp:spec_decode_num_accepted_tokens_total", 1843.0),
    ] {
        assert_eq!(m.get(k), Some(&want), "canonical counter {k}");
    }
}

#[test]
fn nemochonk_resolves_to_the_llamacpp_fallback_with_native_counters() {
    // owned_by "strata-nemochonk" is claimed by NO registry adapter — the
    // payload rides the documented llama.cpp fallback, and its native
    // llamacpp:* metrics need no normalization.
    let p = load_probe("strata-nemochonk");
    assert_eq!(detect(&p).id(), "llama.cpp");
    assert!(p.slots.is_some(), "fixture /slots payload present");
    let m = p.metrics.expect("fixture /metrics parsed");
    assert_eq!(m.get("llamacpp:n_decode_total"), Some(&260.0));
    assert_eq!(m.get("llamacpp:kv_cache_usage_ratio"), Some(&0.03125));
}

#[test]
fn silent_telemetry_routes_mark_the_lane_row_instead_of_blank_dashes() {
    // Pre-306ea2f nemochonk: /slots AND /metrics answered 404 -> both
    // routes silent -> the explicit NoTel marker (never silent dashes).
    let mut v = Sampler::new();
    v.ingest(100.0, &router_sample(None, None));
    assert_eq!(v.rows[0].tel, TelState::NoTel);

    // /slots silent, /metrics alive: the H3 counter path keeps rates —
    // the marker still says which route is missing.
    let mut v2 = Sampler::new();
    v2.ingest(100.0, &router_sample(None, Some(nemochonk_metrics())));
    assert_eq!(v2.rows[0].tel, TelState::NoSlots);

    // /metrics silent (bare llama.cpp without --metrics answers 501),
    // /slots alive: MTP cannot ride — the marker says so.
    let mut v3 = Sampler::new();
    v3.ingest(100.0, &router_sample(Some(nemochonk_slots()), None));
    assert_eq!(v3.rows[0].tel, TelState::NoMetrics);

    // Both routes alive -> no marker (negative control).
    let mut v4 = Sampler::new();
    v4.ingest(
        100.0,
        &router_sample(Some(nemochonk_slots()), Some(nemochonk_metrics())),
    );
    assert_eq!(v4.rows[0].tel, TelState::Ok);
}
