//! M9: the sampling loop under PYTHON-TRUTH semantics (port of
//! MetricsState.rates + live_rates + curve_smooth). Curve = live truth
//! (MAX across lanes, EMA 0.55/0.45 between positives, strict zero);
//! table row = journal-synced busy-run label with 15 s hold + live overrides.
use lsmtop::app::SampleData;
use lsmtop::net::{LaneSample, RouterSample, ServerSample};
use lsmtop::sampling::Sampler;
use serde_json::{json, Value};
use std::collections::HashMap;

fn m(tok: f64, tsec: f64, ptok: f64, psec: f64) -> HashMap<String, f64> {
    [
        ("llamacpp:tokens_predicted_total".to_string(), tok),
        ("llamacpp:tokens_predicted_seconds_total".to_string(), tsec),
        ("llamacpp:prompt_tokens_total".to_string(), ptok),
        ("llamacpp:prompt_seconds_total".to_string(), psec),
    ]
    .into_iter()
    .collect()
}

fn slot(id: u64, pp: f64, pt: f64, gen: f64, proc: bool) -> Value {
    json!({ "id": id, "is_processing": proc, "n_ctx": 8192,
            "n_prompt_tokens": pt, "n_prompt_tokens_processed": pp,
            "n_prompt_tokens_cache": (pt / 5.0), "n_generated_tokens": gen })
}

type LaneFx = (&'static str, u16, Option<Value>, Option<HashMap<String, f64>>);

fn router(entries: Vec<LaneFx>) -> SampleData {
    let mut models = vec![];
    let mut lanes = HashMap::new();
    for (id, port, slots, metrics) in entries {
        models.push(json!({"id": id, "status": {"value": "loaded", "args": ["x", "--port", port.to_string()]}}));
        lanes.insert(
            id.to_string(),
            LaneSample { slots, metrics, health: None },
        );
    }
    SampleData::Router(RouterSample { models: json!({"data": models}), lanes, engine_id: None })
}

fn one(slots: Option<Value>, metrics: Option<HashMap<String, f64>>) -> SampleData {
    router(vec![("test-lane", 37347, slots, metrics)])
}

#[test]
fn counter_evidence_lane_wins_focus_when_slots_down() {
    // /slots can be down while the engine moves — the counter window IS
    // the measured evidence, and focus must follow the lane that produced
    // numbers (floodproof regression: honest data was discarded unfocused).
    let mut v = Sampler::new();
    v.ingest(1000.0, &one(None, Some(m(100.0, 2.0, 0.0, 0.0))));
    v.ingest(1001.0, &one(None, Some(m(180.0, 3.0, 0.0, 0.0)))); // +80 tok / 1 s
    assert_eq!(v.focus.as_deref(), Some("test-lane"), "counted lane owns the curve");
    assert!(v.gen.values().last().unwrap() > &0.0, "counted sample lands on the curve");
}

#[test]
fn server_lane_wears_the_model_name_not_the_path() {
    // bare llama.cpp reports the FULL PATH as its OpenAI id — the LANES
    // word is the model name (maintainer 2026-11-10), and it keys stably
    let mut v = Sampler::new();
    let s = |pp: f64| {
        SampleData::Server(ServerSample {
            models: json!({"object":"list","data":[
                {"id":"/home/m/models/phi-4-mini-instruct-q4_k_m.gguf","object":"model"}]}),
            slots: Some(json!([slot(0, pp, pp + 40.0, 0.0, true)])),
            metrics: None,
            health: None,
            engine_id: None,
        })
    };
    v.ingest(100.0, &s(10.0));
    v.ingest(101.0, &s(210.0));
    assert_eq!(v.rows[0].model, "phi-4-mini-instruct-q4_k_m");
    assert_eq!(v.focus.as_deref(), Some("phi-4-mini-instruct-q4_k_m"));
}

#[test]
fn first_tick_has_rows_but_no_rates() {
    let mut v = Sampler::new();
    v.ingest(1000.0, &one(Some(json!([slot(0, 100.0, 100.0, 0.0, false)])), Some(m(0.0, 0.0, 0.0, 0.0))));
    assert_eq!(v.rows.len(), 1);
    assert_eq!(v.rows[0].model, "test-lane");
    assert_eq!((v.rows[0].gen_ts, v.rows[0].prompt_ts), (0.0, 0.0));
    assert_eq!(v.gen.values().last().copied(), Some(0.0));
}

#[test]
fn prefill_advances_prompt_never_gen() {
    // engine-truth wall: prompt processing must NEVER paint the GEN curve
    let mut v = Sampler::new();
    v.ingest(
        1000.0,
        &one(Some(json!([slot(0, 100.0, 100.0, 0.0, false)])), Some(m(500.0, 10.0, 900.0, 3.0))),
    );
    v.ingest(
        1001.0,
        &one(
            Some(json!([slot(0, 1200.0, 1200.0, 0.0, true)])),
            Some(m(500.0, 10.0, 2000.0, 3.5)),
        ),
    );
    let r = &v.rows[0];
    assert!(v.prompt.values().last().unwrap() > &100.0, "prompt curve live");
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "PREFILL-NEVER-GEN rail");
    assert_eq!(r.gen_ts, 0.0, "GEN label pinned at 0 while prefilling");
    assert!(r.active);
}

#[test]
fn decode_curve_ema_and_run_label_maturity() {
    // metrics + organic slot growth at 80,80,40 t/s across three ticks
    let mut v = Sampler::new();
    let st = |gen: f64| Some(json!([slot(0, 500.0, 540.0, gen, true)]));
    v.ingest(1000.0, &one(st(10.0), Some(m(100.0, 2.0, 500.0, 1.0)))); // seed
    v.ingest(1001.0, &one(st(90.0), Some(m(180.0, 3.0, 500.0, 1.0)))); // +80
    assert!((v.gen.values().last().unwrap() - 80.0).abs() < 1e-9, "first positive: no EMA yet");
    // run label silent until the window is honest (>=1.5 s)
    assert_eq!(v.rows[0].gen_ts, 80.0, "table rides journal-synced rates()");
    v.ingest(1002.0, &one(st(170.0), Some(m(260.0, 4.0, 500.0, 1.0)))); // +80
    assert!((v.gen.values().last().unwrap() - 80.0).abs() < 1e-9);
    v.ingest(1003.0, &one(st(210.0), Some(m(300.0, 5.0, 500.0, 1.0)))); // +40
    // curve: EMA 80*0.55 + 40*0.45 = 62
    assert!((v.gen.values().last().unwrap() - 62.0).abs() < 1e-9, "curve EMA (v9.2)");
    // watched decode window [1000..1003] = 200 tok / 3 s = 66.6667 (exact true
    // average across all three intervals; no off-by-one 1.5x inflation).
    assert!(
        (v.rows[0].gen_ts - (200.0 / 3.0)).abs() < 1e-9,
        "run_gen label after maturity: got {}",
        v.rows[0].gen_ts
    );
}

#[test]
fn idle_rails_but_table_holds_run_label() {
    let mut v = Sampler::new();
    let st = |gen: f64, proc: bool| Some(json!([slot(0, 500.0, 540.0, gen, proc)]));
    v.ingest(1000.0, &one(st(10.0, true), Some(m(100.0, 2.0, 500.0, 1.0))));
    v.ingest(1001.0, &one(st(90.0, true), Some(m(180.0, 3.0, 500.0, 1.0))));
    let held_gen = v.rows[0].gen_ts;
    v.ingest(1002.0, &one(st(90.0, false), Some(m(180.0, 3.0, 500.0, 1.0))));
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "rail the instant it stops");
    assert!((v.rows[0].gen_ts - held_gen).abs() < 1e-9, "run label HOLDS (15 s)");
    assert!(!v.rows[0].active);
    assert_eq!(v.rows[0].cache_pct, Some(20.0), "cache = 108/540 → 20%");
}

#[test]
fn curve_is_the_focused_lane_never_a_sum() {
    // lane focus law (maintainer 2026-11-10): the curve IS the focused lane's
    // own measured value — never a sum across lanes. (Renamed from
    // curve_is_max_across_lanes_not_sum: with per-lane rings the graph no
    // longer max-blends; it follows ONE lane, and that lane is a.)
    let mut v = Sampler::new();
    let two = |g1: f64, g2: f64, proc: bool| {
        router(vec![
            (
                "lane-a",
                37347,
                Some(json!([slot(0, 500.0, 540.0, g1, proc)])),
                Some(m(100.0 + (g1 - 10.0), 2.0 + (g1 - 10.0) / 80.0, 500.0, 1.0)),
            ),
            (
                "lane-b",
                37348,
                Some(json!([slot(0, 500.0, 540.0, g2, proc)])),
                Some(m(100.0 + (g2 - 10.0), 2.0 + (g2 - 10.0) / 80.0, 500.0, 1.0)),
            ),
        ])
    };
    v.ingest(1000.0, &two(10.0, 10.0, true)); // seed
    v.ingest(1001.0, &two(90.0, 40.0, true)); // a: +80, b: +30
    assert_eq!(v.focus.as_deref(), Some("lane-a"), "auto-follow takes the generating lane");
    let g = *v.gen.values().last().unwrap();
    assert!((g - 80.0).abs() < 1e-9, "focused lane a = 80, NOT sum 110 → got {g}");
}

#[test]
fn next_focus_holds_retargets_and_holds_on_idle() {
    // pure auto-follow law: no ping-pong while the focused lane runs;
    // retarget when it stops; HOLD on full idle; honest None at start.
    use lsmtop::sampling::next_focus;
    let t = |s: &str| s.to_string();
    assert_eq!(next_focus(None, &[(t("a"), true), (t("b"), false)]).as_deref(), Some("a"));
    assert_eq!(
        next_focus(Some("a"), &[(t("a"), true), (t("b"), true)]).as_deref(),
        Some("a"),
        "concurrent lanes must not ping-pong the graph"
    );
    assert_eq!(
        next_focus(Some("a"), &[(t("a"), false), (t("b"), true)]).as_deref(),
        Some("b"),
        "lane switch retargets the curve"
    );
    assert_eq!(
        next_focus(Some("a"), &[(t("a"), false), (t("b"), false)]).as_deref(),
        Some("a"),
        "idle HOLDS the last lane (rails, never a blank subject)"
    );
    assert_eq!(next_focus(None, &[(t("a"), false)]).as_deref(), None);
}

#[test]
fn graph_continues_across_a_switch_and_the_seam_marks_the_break() {
    // maintainer ruling 2026-11-10: the curve is the ENDPOINT'S TIMELINE — a
    // lane switch must never erase history. Past columns keep the honest
    // record of their own ticks; from the seam rightward the curve wears
    // ONLY the new lane's measurements.
    let mut v = Sampler::new();
    let la = |gen: f64, proc: bool| {
        (
            "lane-a",
            37347,
            Some(json!([slot(0, 500.0, 540.0, gen, proc)])),
            Some(m(100.0 + (gen - 10.0), 2.0 + (gen - 10.0) / 80.0, 500.0, 1.0)),
        )
    };
    let lb = |gen: f64, proc: bool| {
        (
            "lane-b",
            37348,
            Some(json!([slot(1, 500.0, 540.0, gen, proc)])),
            Some(m(100.0 + (gen - 10.0), 2.0 + (gen - 10.0) / 80.0, 500.0, 1.0)),
        )
    };
    v.ingest(1000.0, &router(vec![la(10.0, true), lb(10.0, false)])); // seed
    v.ingest(1001.0, &router(vec![la(90.0, true), lb(10.0, false)])); // a runs +80
    assert_eq!(v.seam_back, None, "first focus is not a switch — no seam");
    v.ingest(1002.0, &router(vec![la(90.0, false), lb(90.0, true)])); // switch: b runs +80
    assert_eq!(v.focus.as_deref(), Some("lane-b"), "auto-follow moved a -> b");
    let g = v.gen.values();
    assert_eq!(g.len(), 3, "the timeline never resets — history survives the switch");
    assert!(g[1] > 10.0, "lane a's ink STAYS on the timeline (got {})", g[1]);
    assert!(g[2] > 10.0, "b's own measured value right of the seam (got {})", g[2]);
    // the table still shows BOTH lanes — focus names the graph, not the rows
    assert_eq!(v.rows.len(), 2);
    // the seam: appears at the right edge on the switch tick...
    assert_eq!(v.seam_back, Some(0), "switch column is the newest sample");
    v.ingest(1003.0, &router(vec![la(90.0, false), lb(90.0, false)])); // idle, holds b
    assert_eq!(v.focus.as_deref(), Some("lane-b"), "idle holds the lane");
    let g = v.gen.values();
    assert_eq!(g[3], 0.0, "idle rides the rail — no stale replay");
    assert_eq!(v.seam_back, Some(1), "...and travels left with time");
}


#[test]
fn failed_scrape_holds_rows_and_banner_not_state() {
    let mut v = Sampler::new();
    let st = |gen: f64| Some(json!([slot(0, 500.0, 540.0, gen, true)]));
    v.ingest(1000.0, &one(st(10.0), Some(m(100.0, 2.0, 500.0, 1.0))));
    v.ingest(1001.0, &one(st(90.0), Some(m(180.0, 3.0, 500.0, 1.0))));
    let before = v.rows.clone();
    v.ingest_error("connection refused");
    assert_eq!(v.rows, before, "failed scrape must HOLD, not zero");
    assert_eq!(v.gen.values().len(), 2, "no fake sample pushed");
    // a tick where the CHILD scrape failed (slots+metrics gone) also holds
    // the table (disp hold) while the curve rails — parity
    v.ingest(1002.0, &one(None, None));
    assert_eq!(v.rows[0].gen_ts, before[0].gen_ts, "table holds via disp");
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "curve rails on failed scrape");
}

#[test]
fn server_target_yields_single_lane() {
    let mut v = Sampler::new();
    let s = |pp: f64| {
        SampleData::Server(ServerSample {
            models: json!({"data":[{"model":"direct-llm"}]}),
            slots: Some(json!([slot(0, pp, pp + 40.0, 0.0, true)])),
            metrics: None,
            health: None,
            engine_id: None,
        })
    };
    v.ingest(100.0, &s(10.0));
    v.ingest(101.0, &s(210.0));
    assert_eq!(v.rows.len(), 1);
    assert_eq!(v.rows[0].model, "direct-llm");
    assert!(v.prompt.values().last().unwrap() > &100.0, "prompt curve live");
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "prefill never GEN");
}

#[test]
fn single_instance_lane_rides_the_openai_id() {
    // bare llama.cpp /models is OpenAI shape: the name rides "id", and a
    // generic "llama-server" label must never shadow a real name
    let mut v = Sampler::new();
    let s = |pp: f64| {
        SampleData::Server(ServerSample {
            models: json!({"object":"list","data":[
                {"id":"gemma-3-12b","object":"model","owned_by":"llamacpp"}]}),
            slots: Some(json!([slot(0, pp, pp + 40.0, 0.0, true)])),
            metrics: None,
            health: None,
            engine_id: None,
        })
    };
    v.ingest(100.0, &s(10.0));
    assert_eq!(v.rows.len(), 1);
    assert_eq!(v.rows[0].model, "gemma-3-12b", "OpenAI id is the lane name");
}

#[test]
fn counter_reset_is_new_run_not_huge_rate() {
    // engine delta: counters shrinking (service restart) → NEW RUN reset,
    // never a huge/negative rate (live_rates reset path)
    let mut v = Sampler::new();
    let st = |pp: f64| Some(json!([slot(0, pp, pp, 0.0, true)]));
    v.ingest(1000.0, &one(st(900.0), None));
    v.ingest(1001.0, &one(st(10.0), None));
    // the reset tick spans [1000.0..1001.0] (1.0 s), so run_prompt = 10/1.0 = 10,
    // never a 5x 0.2s clamp spike (50) nor the huge/negative delta (-890/890).
    assert_eq!(v.prompt.values().last().copied(), Some(10.0), "reset: 1s span, not 5x floor spike");
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "reset must never forge GEN");
    assert_eq!(v.rows[0].prompt_ts, 10.0);
}

#[test]
fn bench_engine_without_metrics_decodes_from_next_token() {
    // Measured on maintainer's bench 2026-11-10: a bare llama.cpp started without
    // --metrics answers 501, and its /slots carries no n_generated_tokens —
    // the running decode total lives ONLY in next_token.n_decoded. TOTAL, ACT
    // and the GEN curve must stay honest on that engine anyway.
    let mut v = Sampler::new();
    let tick = |v: &mut Sampler, ts: f64, pp: f64, ndec: Option<f64>| {
        let mut sl = json!({"id":0,"n_ctx":4096,"is_processing":true,
                            "n_prompt_tokens":58.0,"n_prompt_tokens_processed":pp});
        if let Some(d) = ndec {
            // measured llama.cpp quirk 2026-11-10: next_token is a 1-elem ARRAY
            sl["next_token"] = json!([{"has_next_token": true, "n_remain": 27, "n_decoded": d}]);
        }
        let s = SampleData::Server(ServerSample {
            models: json!({"object":"list","data":[{"id":"phi","object":"model"}]}),
            slots: Some(json!([sl])),
            metrics: None,
            health: None,
            engine_id: None,
        });
        v.ingest(ts, &s);
    };
    tick(&mut v, 100.0, 10.0, None); // prefill (seed tick)
    tick(&mut v, 101.0, 58.0, None); // prompt done
    tick(&mut v, 102.0, 58.0, Some(5.0)); // decode underway
    tick(&mut v, 103.0, 58.0, Some(45.0)); // +40 tok organically in 1 s
    tick(&mut v, 104.0, 58.0, Some(85.0));
    // TOTAL is the RUN COUNT (exact from the first token), not an average:
    // 5 + 40 + 40 tokens decoded across the run.
    assert_eq!(v.rows[0].total_tk, Some(85.0), "TOTAL = the run's decoded tokens");
    assert_eq!(v.rows[0].act, "1", "the busy slot IS the ACT cell without metrics");
    // 85 tokens across [101..104] = 28.33 tok/s average
    assert!(
        (v.rows[0].gen_ts - (85.0 / 3.0)).abs() < 1e-6,
        "GEN rides organic next_token growth: got {}",
        v.rows[0].gen_ts
    );
    assert_eq!(v.focus.as_deref(), Some("phi"), "a decoding bench lane owns the curve");
}

#[test]
fn resync_dt_under_200ms_does_not_spike_via_counter_evidence() {
    // Regression: when two queued samples drain back-to-back (dt < 0.2s),
    // live_rates() returns None (resync). Previously ingest() fell through to
    // counter_evidence() even though /slots answered, dividing a full-second
    // token delta by the 0.2s clamp when %.6g pred_s stayed on the same integer
    // second (50 tok / 0.2s = 250 tok/s raw -> 140 tok/s smoothed).
    let mut v = Sampler::new();
    let st = |gen: f64| Some(json!([slot(0, 5000.0, 5000.0, gen, true)]));
    let m_quant = |tok: f64, tsec: f64| {
        let mut hm = m(tok, tsec, 10000.0, 20.0);
        hm.insert("llamacpp:n_decode_total".to_string(), tok);
        hm
    };
    v.ingest(1000.0, &one(st(100.0), Some(m_quant(6_000_000.0, 128_895.0))));
    v.ingest(1001.0, &one(st(150.0), Some(m_quant(6_000_050.0, 128_896.0))));
    assert!((v.gen.values().last().copied().unwrap() - 50.0).abs() < 1e-9);
    // Queued tick drains 50ms later; %.6g pred_s stayed at 128_896.0 while
    // pred jumped +50 tokens. Must NOT spike via counter_evidence!
    v.ingest(1001.05, &one(st(200.0), Some(m_quant(6_000_100.0, 128_896.0))));
    let peak = v.gen.values().into_iter().fold(0.0f64, f64::max);
    assert!(
        peak <= 50.1,
        "resync tick must never fabricate a counter_evidence spike (peak={peak})"
    );
}

#[test]
fn decode_start_spans_first_interval_no_inflation() {
    // Regression: steady 50 tok/s across 1s and 2s cadences must report 50.0
    // in the LANES table GEN column once mature, never 75.0 (1.5x) or 100.0 (2x).
    for dt in [1.0f64, 2.0f64] {
        let mut v = Sampler::new();
        let st = |gen: f64| Some(json!([slot(0, 4000.0, 4000.0, gen, true)]));
        for k in 0..=4 {
            let ts = 1000.0 + dt * (k as f64);
            let g = 100.0 + 50.0 * dt * (k as f64);
            v.ingest(ts, &one(st(g), None));
            if k >= 2 {
                let got = v.rows[0].gen_ts;
                assert!(
                    (got - 50.0).abs() < 1e-6,
                    "dt={dt} k={k}: expected steady 50.0 tok/s, got {got}"
                );
            }
        }
    }
}

#[test]
fn back_to_back_task_switch_with_longer_prompt_does_not_leak_quantized_est() {
    // Regression: Task A ends (pp=100k, g=500) and Task B launches immediately
    // with a longer prompt (pp=105k, g=0) before the next scrape. Because
    // o.pp >= old.pp, only o.g < old.g signals the new run; and because this
    // lane already streamed organic /slots tokens, quantized n_decode_total
    // must NOT leak fake decode into the GEN curve during Task B's prefill.
    let mut v = Sampler::new();
    let mk = |pp: f64, pt: f64, g: f64, tok: f64, tsec: f64| {
        let mut hm = m(tok, tsec, 1_000_000.0, 500.0);
        hm.insert("llamacpp:n_decode_total".to_string(), tok);
        one(Some(json!([slot(0, pp, pt, g, true)])), Some(hm))
    };
    v.ingest(1000.0, &mk(100_000.0, 100_000.0, 400.0, 6_000_000.0, 128_895.0));
    v.ingest(1001.0, &mk(100_000.0, 100_000.0, 450.0, 6_000_050.0, 128_896.0));
    v.ingest(1002.0, &mk(100_000.0, 100_000.0, 500.0, 6_000_100.0, 128_897.0));
    // Task B starts with larger prompt and g reset to 0 while pred/dec stepped +50
    v.ingest(1003.0, &mk(102_000.0, 105_000.0, 0.0, 6_000_150.0, 128_898.0));
    assert_eq!(
        v.gen.values().last().copied(),
        Some(0.0),
        "new task prefilling with g=0 must rail GEN, never leak quantized est"
    );
}

#[test]
fn counter_evidence_refuses_sub_200ms_window_without_engine_dt() {
    // Even when /slots is down (None), a <200ms scrape gap where %.6g pred_s
    // did not advance must not divide tokens by the 0.2s clamp.
    let mut v = Sampler::new();
    v.ingest(1000.0, &one(None, Some(m(6_000_000.0, 128_895.0, 0.0, 0.0))));
    v.ingest(1000.05, &one(None, Some(m(6_000_060.0, 128_895.0, 0.0, 0.0))));
    assert_eq!(
        v.gen.values().last().copied(),
        Some(0.0),
        "sub-200ms counter_evidence with dg_sec=0 must not fabricate 300 tok/s"
    );
}

#[test]
fn strata_decode_entry_uses_live_pred_sec_no_slow_start() {
    // Bug 1a: idle -> prefill+decode in the same 1s tick on unbiased-strata.
    // 6 tokens decoded in dpred_sec=0.1s (true 60 tok/s) must NOT seed the
    // curve at 6.0 tok/s or anchor decode_start 0.9s too early.
    let mut v = Sampler::new();
    let strata_slot = |pp: f64, pt: f64, pc: f64, g: f64, proc: bool| {
        json!({
            "id": 0, "is_processing": proc, "n_ctx": 262144,
            "n_prompt_tokens": pt, "n_prompt_tokens_processed": pp,
            "n_prompt_tokens_cache": pc, "n_generated_tokens": g,
            "engine_slot": -1
        })
    };
    v.ingest(1013.0, &one(Some(json!([strata_slot(0.0, 146929.0, 146107.0, 0.0, false)])), Some(m(861000.0, 18150.0, 2325000.0, 2058.0))));
    v.ingest(1014.0, &one(Some(json!([strata_slot(147100.0, 147100.0, 146933.0, 6.0, true)])), Some(m(861006.0, 18150.1, 2325170.0, 2058.56))));
    let g14 = v.gen.values().last().copied().unwrap();
    assert!((g14 - 60.0).abs() < 1e-6, "decode-entry must use 6/0.1 = 60 tok/s, got {g14}");
    v.ingest(1015.0, &one(Some(json!([strata_slot(147100.0, 147100.0, 146933.0, 50.0, true)])), Some(m(861050.0, 18151.0, 2325170.0, 2058.56))));
    v.ingest(1016.0, &one(Some(json!([strata_slot(147100.0, 147100.0, 146933.0, 107.0, true)])), Some(m(861107.0, 18152.1, 2325170.0, 2058.56))));
    // decode_start was 1014.0 - 0.1 = 1013.9 -> at 1016.0 elapsed=2.1s -> 107/2.1 = 50.952 tok/s
    let expect = 107.0 / 2.1;
    assert!((v.rows[0].gen_ts - expect).abs() < 1e-6, "expected {expect}, got {}", v.rows[0].gen_ts);
}

#[test]
fn frozen_metrics_decode_entry_skips_partial_tick_slow_start() {
    // Bug 1b: llama.cpp keeps /metrics frozen mid-run. When prefill finishes
    // and only a few tokens decode at the tail of a 1s tick, curve_smooth must
    // not seed at 6.0 tok/s or dilute run_gen with the prefill portion.
    let mut v = Sampler::new();
    let frozen_m = m(1000.0, 40.0, 5000.0, 20.0);
    let sl = |pp: f64, g: f64| Some(json!([{
        "id": 0, "is_processing": true, "n_ctx": 131072,
        "n_prompt_tokens": 5000.0 + g, "n_prompt_tokens_processed": pp,
        "n_prompt_tokens_cache": 0.0, "n_generated_tokens": g
    }]));
    v.ingest(1000.0, &one(sl(100.0, 0.0), Some(frozen_m.clone())));
    v.ingest(1001.0, &one(sl(300.0, 0.0), Some(frozen_m.clone())));
    // Prefill finishes + 6 decode tokens in the last fraction of [1001..1002]
    v.ingest(1002.0, &one(sl(500.0, 6.0), Some(frozen_m.clone())));
    assert_eq!(v.gen.values().last().copied(), Some(0.0), "partial tick must not seed 6 tok/s");
    assert_eq!(v.rows[0].total_tk, Some(6.0), "TOTAL still counts all 6 decoded tokens");
    // Full decode ticks at 26 tok/s
    v.ingest(1003.0, &one(sl(500.0, 32.0), Some(frozen_m.clone())));
    assert!((v.gen.values().last().copied().unwrap() - 26.0).abs() < 1e-6, "curve starts clean at 26 tok/s");
    v.ingest(1004.0, &one(sl(500.0, 58.0), Some(frozen_m)));
    assert!((v.rows[0].gen_ts - 26.0).abs() < 1e-6, "run_gen unbiased at 26 tok/s, got {}", v.rows[0].gen_ts);
}

#[test]
fn first_prefill_tick_does_not_spike_5x_via_0_2s_clamp() {
    // Bug 2: tick-1 prefill over 1.0s must yield 200 tok/s, never 200/0.2 = 1000 tok/s.
    let mut v = Sampler::new();
    let sl = |pp: f64, proc: bool| Some(json!([{
        "id": 0, "is_processing": proc, "n_ctx": 8192,
        "n_prompt_tokens": 1000.0, "n_prompt_tokens_processed": pp,
        "n_prompt_tokens_cache": 0.0, "n_generated_tokens": 0.0
    }]));
    v.ingest(1000.0, &one(sl(0.0, false), None));
    v.ingest(1001.0, &one(sl(200.0, true), None));
    assert!((v.prompt.values().last().copied().unwrap() - 200.0).abs() < 1e-6);
    assert!((v.rows[0].prompt_ts - 200.0).abs() < 1e-6);
}

#[test]
fn strata_strips_cached_prefix_below_50k_without_undercounting_llamacpp() {
    // Bug 3a: unbiased-strata with 25k cached prefix (< 50k threshold!) + 250 fresh
    // must report 250 tok/s, never 25,250 tok/s.
    let mut vs = Sampler::new();
    let strata_sl = |pp: f64, pt: f64, pc: f64, proc: bool| Some(json!([{
        "id": 0, "is_processing": proc, "n_ctx": 262144,
        "n_prompt_tokens": pt, "n_prompt_tokens_processed": pp,
        "n_prompt_tokens_cache": pc, "n_generated_tokens": 0.0,
        "engine_slot": -1
    }]));
    vs.ingest(1000.0, &one(strata_sl(0.0, 0.0, 0.0, false), None));
    vs.ingest(1001.0, &one(strata_sl(25_250.0, 25_250.0, 25_000.0, true), None));
    assert!((vs.prompt.values().last().copied().unwrap() - 250.0).abs() < 1e-6);
    assert!((vs.rows[0].prompt_ts - 250.0).abs() < 1e-6);

    // Bug 3b: llama.cpp excludes cache from n_prompt_tokens_processed (pp + pc <= pt).
    // With pc=500 and pp=1000 (pt=1540), all 1000 tokens are fresh -> never strip 500.
    let mut vl = Sampler::new();
    let llama_sl = |pp: f64, pt: f64, pc: f64, proc: bool| Some(json!([{
        "id": 0, "is_processing": proc, "n_ctx": 8192,
        "n_prompt_tokens": pt, "n_prompt_tokens_processed": pp,
        "n_prompt_tokens_cache": pc, "n_generated_tokens": 0.0
    }]));
    vl.ingest(1000.0, &one(llama_sl(0.0, 1540.0, 500.0, false), None));
    vl.ingest(1001.0, &one(llama_sl(1000.0, 1540.0, 500.0, true), None));
    assert!((vl.prompt.values().last().copied().unwrap() - 1000.0).abs() < 1e-6);
    assert!((vl.rows[0].prompt_ts - 1000.0).abs() < 1e-6);
}

#[test]
fn back_to_back_requests_reset_prompt_metrics_baseline() {
    // Bug 4: 1 idle tick (< 3) between Request 1 and Request 2 must still reset
    // rates() prompt baseline so Request 2's prompt_ts isn't averaged with Request 1.
    let mut v = Sampler::new();
    let idle_sl = || Some(json!([{
        "id": 0, "is_processing": false, "n_ctx": 8192,
        "n_prompt_tokens": 0.0, "n_prompt_tokens_processed": 0.0,
        "n_prompt_tokens_cache": 0.0, "n_generated_tokens": 0.0
    }]));
    let dec_sl = |pp: f64, g: f64| Some(json!([{
        "id": 0, "is_processing": true, "n_ctx": 8192,
        "n_prompt_tokens": pp, "n_prompt_tokens_processed": pp,
        "n_prompt_tokens_cache": 0.0, "n_generated_tokens": g
    }]));
    // Req 1: 1000 prompt tokens in 1.0s (= 1000 tok/s)
    v.ingest(1000.0, &one(idle_sl(), Some(m(100.0, 2.0, 1000.0, 1.0))));
    v.ingest(1001.0, &one(dec_sl(1000.0, 10.0), Some(m(110.0, 2.2, 2000.0, 2.0))));
    assert!((v.rows[0].prompt_ts - 1000.0).abs() < 1e-6);
    // Only 1 idle tick at 1002.0
    v.ingest(1002.0, &one(idle_sl(), Some(m(110.0, 2.2, 2000.0, 2.0))));
    // Req 2: 500 prompt tokens in 0.25s (= 2000 tok/s)
    v.ingest(1003.0, &one(dec_sl(500.0, 20.0), Some(m(130.0, 2.6, 2500.0, 2.25))));
    assert!(
        (v.rows[0].prompt_ts - 2000.0).abs() < 1e-6,
        "Req 2 must report 2000.0, not cross-request blend: got {}",
        v.rows[0].prompt_ts
    );
}
