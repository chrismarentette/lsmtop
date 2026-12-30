//! id:d0eff2 — offline replay traces: `tests/fixtures/engines/<id>/replay.
//! jsonl` carries per-tick snapshots (raw prom bodies / engine JSON routes)
//! as they were captured from the engine's dialect. Every line is pushed
//! through the real adapter pipeline (detect → normalize → derive_slots →
//! engine::slot_phase on counter deltas), asserting the canonical view and,
//! where the engine exposes cumulative counters, the per-slot phase law
//! idle → prefill → decode. No engine needs to be installed to regress this.

mod common;

use lsmtop::engine::{slot_phase, Phase};
use lsmtop::net::adapter::EngineProbe;
use lsmtop::net::adapters::detect;
use lsmtop::net::prom;
use serde_json::{json, Value};

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn replay(dir: &str) {
    let path = common::engines_dir().join(dir).join("replay.jsonl");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{dir}: no replay trace: {e}"));
    let mut prev_gen: Option<f64> = None;
    let mut prev_prompt: Option<f64> = None;
    for (i, raw) in text.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let v: Value = serde_json::from_str(raw).expect("trace line is JSON");
        let mut p = EngineProbe::default();
        if let Some(m) = v.get("metrics").and_then(|m| m.as_str()) {
            p.metrics_raw = Some(m.to_string());
            p.metrics = Some(prom::parse_prom(m));
        }
        if let Some(m) = v.get("models") {
            p.models = Some(m.clone());
        }
        if let Some(s) = v.get("slots") {
            p.slots = Some(s.clone());
        }
        if let Some(obj) = v.as_object() {
            for (k, val) in obj {
                if k.starts_with('/') {
                    p.extra.insert(k.clone(), val.clone());
                }
            }
        }
        let ad = detect(&p);
        if let Some(m) = p.metrics.as_mut() {
            ad.normalize(m, p.metrics_raw.as_deref());
        }
        let exp = v.get("expect").cloned().unwrap_or_else(|| json!({}));
        let ctx = format!("{dir} trace line {i}");

        if exp.get("native") == Some(&json!(true)) {
            assert!(
                ad.derive_slots(&p).is_none(),
                "{ctx}: native-slot engine must never derive synthetic slots"
            );
        }
        let slots = ad.derive_slots(&p);

        if let Some(len) = exp.get("slots_len").and_then(|x| x.as_u64()) {
            assert_eq!(
                slots.as_ref().map(|s| s.len()),
                Some(len as usize),
                "{ctx}: slot count"
            );
        }
        let gen = p
            .metrics
            .as_ref()
            .and_then(|m| m.get("llamacpp:tokens_predicted_total"))
            .copied();
        let prompt = p
            .metrics
            .as_ref()
            .and_then(|m| m.get("llamacpp:prompt_tokens_total"))
            .copied();
        if let Some(want) = exp.get("gen").and_then(|x| x.as_f64()) {
            assert_eq!(gen, Some(want), "{ctx}: canonical GEN total");
        }
        if let Some(want) = exp.get("prompt").and_then(|x| x.as_f64()) {
            assert_eq!(prompt, Some(want), "{ctx}: canonical prompt total");
        }
        if let Some(sl) = slots.as_ref().and_then(|s| s.first()) {
            if let Some(busy) = exp.get("busy").and_then(|x| x.as_bool()) {
                assert_eq!(sl["is_processing"], json!(busy), "{ctx}: busy law");
            }
            if let Some(kv) = exp.get("kv").and_then(|x| x.as_array()) {
                let used = kv[0].as_f64().unwrap();
                let total = kv[1].as_f64().unwrap();
                assert!(
                    near(sl["n_prompt_tokens"].as_f64().unwrap(), used)
                        && near(sl["n_ctx"].as_f64().unwrap(), total),
                    "{ctx}: KV {used}/{total}"
                );
            }
            if let Some(ph) = v.get("phase").and_then(|x| x.as_str()) {
                let d_pp = match (prev_prompt, prompt) {
                    (Some(a), Some(b)) => (b - a).max(0.0) as u64,
                    _ => 0,
                };
                let d_gen = match (prev_gen, gen) {
                    (Some(a), Some(b)) => (b - a).max(0.0) as u64,
                    _ => 0,
                };
                let want = match ph {
                    "idle" => Phase::Idle,
                    "prefill" => Phase::Prefill,
                    "decode" => Phase::Decode,
                    other => panic!("{ctx}: unknown phase {other}"),
                };
                assert_eq!(slot_phase(sl, d_pp, d_gen), want, "{ctx}: phase law");
            }
        }
        prev_gen = gen;
        prev_prompt = prompt;
    }
}

macro_rules! replay_tests {
    ($($name:ident => $dir:literal),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                replay($dir);
            }
        )*
    };
}

replay_tests! {
    replay_vllm_phases_idle_prefill_decode => "vllm",
    replay_sglang_phases_with_streaming_split_counters => "sglang",
    replay_tgi_request_granularity => "tgi",
    replay_ollama_load_unload => "ollama",
    replay_lmstudio_load_unload => "lmstudio",
    replay_tabby_context_growth => "tabby",
    replay_basalt_native_passthrough => "basalt",
    replay_llamacpp_native_passthrough => "llamacpp",
    replay_llamaswap_native_passthrough => "llamaswap",
    replay_unknown_fallback => "unknown",
}

#[test]
fn replay_unbiased_strata_2slot_wave4_aggregation_and_layout() {
    use lsmtop::app::SampleData;
    use lsmtop::net::{LaneSample, RouterSample};
    use lsmtop::sampling::{aggregate_kv_pct, Sampler};
    use lsmtop::ui::dashboard::{lanes_table_layout, DashRow};
    use std::collections::HashMap;

    let models = json!({"data": [
        {"id": "model-c", "owned_by": "llama-swap",
         "status": {"value": "loaded", "args": ["--port", "18103"]}}
    ]});
    let mk_sample = |s0_proc: bool,
                     s0_pt: u64,
                     s0_gen: u64,
                     s1_proc: bool,
                     s1_pt: u64,
                     s1_gen: u64,
                     metrics: HashMap<String, f64>| {
        let mut lanes = HashMap::new();
        lanes.insert(
            "model-c".to_string(),
            LaneSample {
                slots: Some(json!([
                    {
                        "id": 0,
                        "id_task": if s0_proc { 101 } else { -1 },
                        "n_ctx": 262144,
                        "is_processing": s0_proc,
                        "n_prompt_tokens": s0_pt,
                        "n_generated_tokens": s0_gen,
                        "stop_sent": false
                    },
                    {
                        "id": 1,
                        "id_task": if s1_proc { 102 } else { -1 },
                        "n_ctx": 262144,
                        "is_processing": s1_proc,
                        "n_prompt_tokens": s1_pt,
                        "n_generated_tokens": s1_gen,
                        "stop_sent": false
                    }
                ])),
                metrics: Some(metrics),
                health: None,
            },
        );
        SampleData::Router(RouterSample {
            models: models.clone(),
            lanes,
            engine_id: None,
        })
    };
    let mk_metrics = |proc_n: f64, dq: f64, preempt: f64, kv_ratio: Option<f64>| {
        let mut m = HashMap::new();
        m.insert("llamacpp:requests_processing".to_string(), proc_n);
        m.insert("llamacpp:requests_deferred".to_string(), dq);
        if preempt > 0.0 {
            m.insert("llamacpp:requests_preempted_total".to_string(), preempt);
        }
        if let Some(r) = kv_ratio {
            m.insert("llamacpp:kv_cache_usage_ratio".to_string(), r);
        }
        m.insert("llamacpp:spec_decode_num_draft_tokens_total".to_string(), 400.0);
        m.insert("llamacpp:spec_decode_num_accepted_tokens_total".to_string(), 300.0);
        m.insert("llamacpp:spec_decode_num_drafts_total".to_string(), 88.0);
        m
    };

    let mut smp = Sampler::new();
    // Tick 0: exact Wave-4 idle shape (0/2, 0.0% KV)
    smp.ingest(1000.0, &mk_sample(false, 0, 0, false, 0, 0, mk_metrics(0.0, 0.0, 0.0, None)));
    assert_eq!(smp.rows[0].act, "0/2");
    assert_eq!(smp.rows[0].kv, 0.0);

    // Tick 1: both slots start decoding (131072 + 65536 = 196608 / 524288 = 37.5% KV)
    smp.ingest(
        1001.0,
        &mk_sample(true, 131072, 0, true, 65536, 0, mk_metrics(2.0, 0.0, 0.0, None)),
    );
    assert_eq!(smp.rows[0].act, "2/2");
    assert!((smp.rows[0].kv - 37.5).abs() < 1e-6, "aggregate KV expected 37.5%, got {}", smp.rows[0].kv);

    // Tick 2..4: slot 0 decodes at 40 t/s, slot 1 decodes at 35 t/s -> aggregate 75 t/s
    for step in 1u64..=3 {
        let ts = 1001.0 + step as f64;
        smp.ingest(
            ts,
            &mk_sample(
                true,
                131072,
                step * 40,
                true,
                65536,
                step * 35,
                mk_metrics(2.0, 1.0, 2.0, None),
            ),
        );
    }
    let lv = smp.last_live["model-c"]
        .as_ref()
        .expect("live output present");
    assert_eq!((lv.active_slots, lv.total_slots), (2, 2));
    assert!((lv.gen - 75.0).abs() < 1e-6, "summed gen rate expected 75.0, got {}", lv.gen);
    assert!(
        lv.run_gen.unwrap_or(0.0) > 65.0,
        "aggregate run_gen must sum slots (not .max()=40), got {:?}",
        lv.run_gen
    );
    let r = &smp.rows[0];
    assert_eq!(r.act, "2/2+1!2p");
    assert!((r.kv - 37.5).abs() < 1e-6);
    assert_eq!(r.acc, Some(75.0));
    assert!((r.draft_len.unwrap() - (300.0 / 88.0)).abs() < 1e-6);

    // Basalt KV gauge ratio path (used / capacity)
    let mut basalt_m = HashMap::new();
    basalt_m.insert("basalt_kv_cache_used_tokens".to_string(), 196608.0);
    basalt_m.insert("basalt_kv_cache_capacity_tokens".to_string(), 262144.0);
    assert!((aggregate_kv_pct(None, Some(&basalt_m)) - 75.0).abs() < 1e-6);

    // Authoritative llamacpp:kv_cache_usage_ratio overrides slot fallback
    let slots_val = json!([
        {"id": 0, "n_ctx": 262144, "n_prompt_tokens": 131072},
        {"id": 1, "n_ctx": 262144, "n_prompt_tokens": 65536}
    ]);
    let arr = slots_val.as_array().unwrap().clone();
    let mut ratio_m = HashMap::new();
    ratio_m.insert("llamacpp:kv_cache_usage_ratio".to_string(), 0.625);
    assert!((aggregate_kv_pct(Some(&arr), Some(&ratio_m)) - 62.5).abs() < 1e-6);

    // Layout check on narrow (80-col -> inner 78) and wide (140-col -> inner 138)
    let narrow_rows = vec![DashRow {
        cells: [
            "model-c".into(),
            "2/2".into(),
            "1.2kt/s".into(),
            "12.3k".into(),
            "75.0t/s".into(),
            "37.5%".into(),
            "50%".into(),
            "256k".into(),
            "75%".into(),
        ],
    }];
    let (wn, spn) = lanes_table_layout(&narrow_rows, 78);
    let total_narrow: u16 = wn.iter().sum::<u16>() + 8 * spn;
    assert!(total_narrow <= 78, "narrow 80-col overflow: {total_narrow} > 78");
    assert!(wn[1] >= 3, "narrow ACT column must fit 2/2");

    let wide_rows = vec![DashRow {
        cells: [
            "model-c".into(),
            "2/2".into(),
            "1.2kt/s".into(),
            "12.3k".into(),
            "75.0t/s".into(),
            "37.5%".into(),
            "50%".into(),
            "256k".into(),
            "75% (3.4)".into(),
        ],
    }];
    let (ww, spw) = lanes_table_layout(&wide_rows, 138);
    let total_wide: u16 = ww.iter().sum::<u16>() + 8 * spw;
    assert!(total_wide <= 138, "wide 140-col overflow: {total_wide} > 138");
    assert!(ww[1] >= 3, "wide ACT column must fit 2/2");
    assert!(ww[8] >= 9, "wide ACCEPT column must fit '75% (3.4)'");
}
