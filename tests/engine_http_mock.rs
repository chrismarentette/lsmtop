//! id:d0eff2 — deterministic HTTP mock end-to-end: a loopback server per
//! engine fixture directory serving ONLY the routes that engine really
//! answers; lsmtop must cold-probe, resolve the engine, and scrape it into
//! the canonical view — no engine installed, no network, fully offline.

mod common;

use common::{metric, slots_of, MockServer};
use lsmtop::app::{AppEvent, SampleData};
use lsmtop::net::adapters::detect;
use lsmtop::net::collector::spawn;
use lsmtop::net::Scraper;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn drive(dir: &str, expect_id: &str) -> lsmtop::net::ServerSample {
    let srv = MockServer::fixtures(dir);
    let sc = Scraper::new();
    let probe = sc.probe_engine("127.0.0.1", srv.port);
    let ad = detect(&probe);
    assert_eq!(ad.id(), expect_id, "cold probe resolves mock {dir}");
    let (ss, ts) = sc
        .scrape_engine_at("127.0.0.1", srv.port, ad)
        .unwrap_or_else(|| panic!("{dir} scrape failed"));
    assert!(ts >= 1000.0, "monotonic scrape stamp");
    ss
}

#[test]
fn vllm_mock_end_to_end() {
    let ss = drive("vllm", "vllm");
    assert_eq!(metric(&ss.metrics, "llamacpp:tokens_predicted_total"), Some(18000.0));
    assert_eq!(metric(&ss.metrics, "llamacpp:prompt_seconds_total"), Some(12.25));
    let slots = slots_of(&ss);
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert_eq!(slots[0]["n_prompt_tokens"], json!(37.0));
    assert_eq!(slots[0]["synthetic"], json!(true));
}

#[test]
fn sglang_mock_end_to_end() {
    let ss = drive("sglang", "sglang");
    assert_eq!(metric(&ss.metrics, "llamacpp:prompt_tokens_total"), Some(1916.0));
    let slots = slots_of(&ss);
    assert_eq!(slots[0]["n_ctx"], json!(100.0));
    let kv = slots[0]["n_prompt_tokens"].as_f64().unwrap();
    assert!((kv - 28.0).abs() < 1e-9, "kv {kv}");
}

#[test]
fn tgi_mock_end_to_end() {
    let ss = drive("tgi", "tgi");
    assert_eq!(metric(&ss.metrics, "llamacpp:requests_deferred"), Some(2.0));
    let slots = slots_of(&ss);
    assert_eq!(slots[0]["is_processing"], json!(true));
    assert!(slots[0].get("n_ctx").is_none());
}

#[test]
fn ollama_mock_without_prometheus() {
    let ss = drive("ollama", "ollama");
    assert!(ss.metrics.is_none(), "fixture serves no /metrics — honestly absent");
    let slots = slots_of(&ss);
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0]["n_ctx"], json!(4096.0));
    assert_eq!(slots[0]["is_processing"], json!(false));
    assert_eq!(ss.models["data"][0]["id"], json!("gemma4"));
}

#[test]
fn lmstudio_mock_end_to_end() {
    let ss = drive("lmstudio", "lmstudio");
    let slots = slots_of(&ss);
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0]["n_ctx"], json!(131072.0));
}

#[test]
fn tabby_mock_end_to_end() {
    let ss = drive("tabby", "tabbyapi");
    assert_eq!(metric(&ss.metrics, "llamacpp:tokens_predicted_total"), Some(91234.0));
    let slots = slots_of(&ss);
    assert_eq!(slots[0]["n_prompt_tokens"], json!(3010.0));
    assert_eq!(slots[0]["n_ctx"], json!(8192.0));
}

#[test]
fn basalt_mock_keeps_its_native_slots() {
    // NEGATIVE CONTROL: engines with native /slots must never be overwritten
    // by derived slots — the real per-slot truth wins.
    let ss = drive("basalt", "basalt");
    let slots = slots_of(&ss);
    assert_eq!(slots.len(), 1);
    assert!(slots[0].get("synthetic").is_none());
    assert_eq!(slots[0]["n_generated_tokens"], json!(644)); // fixture's real slot
    assert_eq!(metric(&ss.metrics, "llamacpp:prompt_tokens_total"), Some(8587064.0));
}

#[test]
fn llamacpp_mock_is_byte_unchanged_behaviour() {
    let ss = drive("llamacpp", "llama.cpp");
    let slots = slots_of(&ss);
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().all(|s| s.get("synthetic").is_none()));
    assert_eq!(slots[0]["n_generated_tokens"], json!(210));
    assert_eq!(metric(&ss.metrics, "llamacpp:tokens_predicted_total"), Some(91337.0));
}

#[test]
fn junk_server_falls_back_and_probes_extras_exactly_once_per_resolve() {
    let srv = MockServer::fixtures("unknown");
    let sc = Scraper::new();
    let probe = sc.probe_engine("127.0.0.1", srv.port);
    assert_eq!(detect(&probe).id(), "llama.cpp");
    assert_eq!(srv.hit_count("/api/ps"), 1, "detect extras probed once");
    let (ss, _) = sc
        .scrape_engine_at("127.0.0.1", srv.port, detect(&probe))
        .expect("fallback scrape works like the historical path");
    assert!(ss.models.is_object() || ss.models.is_array());
    // Steady-state llama.cpp plan never re-probes the engine extras.
    assert_eq!(srv.hit_count("/info"), 1);
    assert_eq!(srv.hit_count("/api/v0/models"), 1);
    let _ = slots_of(&ss);
}

#[test]
fn collector_thread_resolves_engine_and_delivers_canonical_samples() {
    let srv = MockServer::fixtures("vllm");
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let target = json!({"kind": "server", "host": "127.0.0.1", "port": srv.port});
    let handle = spawn(target, tx, stop.clone(), 250, 3);
    let t0 = Instant::now();
    let mut got = 0;
    while got < 2 && t0.elapsed() < Duration::from_secs(8) {
        if let Ok(AppEvent::Sample(ix, _, Ok(SampleData::Server(ss)))) = rx.recv() {
            assert_eq!(ix, 3);
            // id:43ac7c: the collector must hand the UI the resolved
            // adapter id — the badge source (the UI detects nothing).
            assert_eq!(ss.engine_id, Some("vllm"));
            // Already canonical on the FIRST delivered sample (resolution
            // tick re-scrapes through the adapter plan).
            assert_eq!(
                metric(&ss.metrics, "llamacpp:tokens_predicted_total"),
                Some(18000.0),
                "collector must deliver the canonical vllm view"
            );
            let slots = slots_of(&ss);
            assert_eq!(slots[0]["synthetic"], json!(true));
            got += 1;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert_eq!(got, 2, "two canonical samples within the window");
}
#[test]
fn collector_leaves_native_llama_unbadged() {
    // id:43ac7c negative control: the engine the house actually runs gets
    // NO identity badge — the banner stays byte-identical to before.
    let srv = MockServer::fixtures("llamacpp");
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let target = json!({"kind": "server", "host": "127.0.0.1", "port": srv.port});
    let handle = spawn(target, tx, stop.clone(), 250, 0);
    let t0 = Instant::now();
    let mut got = false;
    while !got && t0.elapsed() < Duration::from_secs(8) {
        if let Ok(AppEvent::Sample(_, _, Ok(SampleData::Server(ss)))) = rx.recv() {
            assert_eq!(ss.engine_id, None, "native llama.cpp earns no badge");
            got = true;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert!(got, "native sample delivered");
}

/// Minimal mutable loopback HTTP server for dynamic router state transitions.
struct DynMockServer {
    port: u16,
    routes: Arc<std::sync::Mutex<std::collections::HashMap<String, (u16, String)>>>,
    hits: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DynMockServer {
    fn start(initial: std::collections::HashMap<String, (u16, String)>) -> Self {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let routes = Arc::new(std::sync::Mutex::new(initial));
        let routes_bg = Arc::clone(&routes);
        let hits = Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let hits_bg = Arc::clone(&hits);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_ok() {
                            let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                            *hits_bg.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                            let entry = routes_bg.lock().unwrap().get(&path).cloned();
                            let resp = match entry {
                                Some((code, body)) => {
                                    let reason = if code == 200 { "OK" } else { "ERR" };
                                    let ct = if body.trim_start().starts_with('{')
                                        || body.trim_start().starts_with('[')
                                    {
                                        "application/json"
                                    } else {
                                        "text/plain; version=0.0.4"
                                    };
                                    format!(
                                        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                        body.len()
                                    )
                                }
                                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                            };
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            routes,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn set(&self, path: &str, code: u16, body: impl Into<String>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), (code, body.into()));
    }

    fn hit_count(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    fn hits_with_prefix(&self, prefix: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(_, v)| *v)
            .sum()
    }
}

impl Drop for DynMockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn scrape_router_at_dispatches_vllm_child_through_adapter_and_caches_plan() {
    let vllm_child = MockServer::fixtures("vllm");
    let mut rroutes = std::collections::HashMap::new();
    rroutes.insert(
        "/models".to_string(),
        json!({"data": [
            {"id": "vllm-ready", "owned_by": "llama-swap", "status": {"value": "loaded"}},
            {"id": "booting-model", "owned_by": "llama-swap", "status": {"value": "unloaded"}},
            {"id": "draining-model", "owned_by": "llama-swap", "status": {"value": "unloaded"}}
        ]})
        .to_string(),
    );
    rroutes.insert(
        "/running".to_string(),
        json!({"running": [
            {"model": "vllm-ready", "state": "ready", "proxy": format!("http://127.0.0.1:{}", vllm_child.port)},
            {"model": "booting-model", "state": "starting", "proxy": "http://127.0.0.1:19991"},
            {"model": "draining-model", "state": "stopping", "proxy": "http://127.0.0.1:19992"}
        ]})
        .to_string(),
    );
    let router = MockServer::start(rroutes);
    let sc = Scraper::new();

    let (rs1, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape 1");
    let lane = rs1.lanes.get("vllm-ready").expect("ready vllm lane scraped");
    assert_eq!(
        metric(&lane.metrics, "llamacpp:tokens_predicted_total"),
        Some(18000.0),
        "vllm label-split counters must be summed through EngineAdapter"
    );
    assert_eq!(
        metric(&lane.metrics, "llamacpp:prompt_seconds_total"),
        Some(12.25)
    );
    let slots = lane.slots.as_ref().and_then(|v| v.as_array()).unwrap();
    assert_eq!(slots[0]["synthetic"], json!(true));
    assert_eq!(slots[0]["n_prompt_tokens"], json!(37.0));
    // Only the ready child is scraped; starting/stopping are never fetched.
    assert_eq!(rs1.lanes.len(), 1);
    assert_eq!(vllm_child.hit_count("/slots"), 1);
    assert_eq!(vllm_child.hit_count("/v1/models"), 1);

    // Tick 2 reuses the cached Vllm ScrapePlan (slots: false -> no /slots or /v1/models hit).
    let (rs2, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape 2");
    assert_eq!(vllm_child.hit_count("/slots"), 1, "cached Vllm plan skips /slots");
    assert_eq!(
        vllm_child.hit_count("/v1/models"),
        1,
        "cached Vllm plan skips /v1/models"
    );

    // Sampler surfaces Ok + Loading + Stopping without shifting focus to non-ready rows.
    let mut smp = lsmtop::sampling::Sampler::new();
    smp.ingest(100.0, &SampleData::Router(rs2));
    let by_id: std::collections::HashMap<_, _> =
        smp.rows.iter().map(|r| (r.model.as_str(), r)).collect();
    assert_eq!(
        by_id.get("vllm-ready").unwrap().tel,
        lsmtop::sampling::TelState::Ok
    );
    assert_eq!(
        by_id.get("booting-model").unwrap().tel,
        lsmtop::sampling::TelState::Loading
    );
    assert_eq!(
        by_id.get("draining-model").unwrap().tel,
        lsmtop::sampling::TelState::Stopping
    );
    assert_ne!(smp.focus.as_deref(), Some("booting-model"));
    assert_ne!(smp.focus.as_deref(), Some("draining-model"));
}

#[test]
fn scrape_router_at_dispatches_basalt_and_preserves_e69d8b_fixes() {
    let basalt_prom = MockServer::fixtures("basalt");
    // Second child simulates Basalt JSON /metrics fallback + null prefill_done/reused mid-prefill.
    let basalt_json = DynMockServer::start(std::collections::HashMap::new());
    basalt_json.set(
        "/slots",
        200,
        json!([{
            "id": 0,
            "is_processing": true,
            "prompt_tokens": 1000,
            "prefill_done": null,
            "reused": null,
            "generated": 0,
            "n_ctx": 4096
        }])
        .to_string(),
    );
    basalt_json.set(
        "/metrics",
        200,
        r#"{"engine":{"max_context":262144},"live":{"tok_s":54.2,"prefill_tok_s_mean":780.0}}"#,
    );

    let mut rroutes = std::collections::HashMap::new();
    rroutes.insert(
        "/models".to_string(),
        json!({"data": [
            {"id": "basalt-prom", "owned_by": "llama-swap", "status": {"value": "loaded"}},
            {"id": "basalt-json", "owned_by": "llama-swap", "status": {"value": "loaded"}}
        ]})
        .to_string(),
    );
    rroutes.insert(
        "/running".to_string(),
        json!({"running": [
            {"model": "basalt-prom", "state": "ready", "proxy": format!("http://127.0.0.1:{}", basalt_prom.port)},
            {"model": "basalt-json", "state": "ready", "proxy": format!("http://127.0.0.1:{}", basalt_json.port)}
        ]})
        .to_string(),
    );
    let router = MockServer::start(rroutes);
    let sc = Scraper::new();

    let (rs1, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape basalt tick 1");
    let lp = rs1.lanes.get("basalt-prom").unwrap();
    assert_eq!(
        metric(&lp.metrics, "llamacpp:prompt_tokens_total"),
        Some(8587064.0),
        "Basalt uncached prompt subtraction survives router adapter dispatch"
    );
    assert!(
        lp.slots.as_ref().unwrap()[0].get("synthetic").is_none(),
        "Basalt keeps native /slots"
    );

    let lj = rs1.lanes.get("basalt-json").unwrap();
    assert_eq!(
        metric(&lj.metrics, "basalt_decode_tokens_per_second"),
        Some(54.2),
        "e69d8b live.tok_s JSON fallback key preserved"
    );
    assert_eq!(
        metric(&lj.metrics, "basalt_prefill_tokens_per_second"),
        Some(780.0),
        "e69d8b live.prefill_tok_s_mean JSON fallback key preserved"
    );

    let mut smp = lsmtop::sampling::Sampler::new();
    smp.ingest(100.0, &SampleData::Router(rs1));
    let json_row1 = smp.rows.iter().find(|r| r.model == "basalt-json").unwrap();
    assert_eq!(json_row1.tel, lsmtop::sampling::TelState::Ok);
    assert_eq!(
        json_row1.cache_pct, None,
        "null reused yields None rather than 0%"
    );

    // Tick 2: real prefill_done + reused arrive -> no false 1000-token reset spike, CACHE % = 40%.
    basalt_json.set(
        "/slots",
        200,
        json!([{
            "id": 0,
            "is_processing": true,
            "prompt_tokens": 1000,
            "prefill_done": 512,
            "reused": 400,
            "generated": 0,
            "n_ctx": 4096
        }])
        .to_string(),
    );
    let (rs2, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape basalt tick 2");
    smp.ingest(101.0, &SampleData::Router(rs2));
    let json_row2 = smp.rows.iter().find(|r| r.model == "basalt-json").unwrap();
    assert_eq!(
        json_row2.cache_pct,
        Some(40.0),
        "e69d8b Basalt reused/prompt_tokens CACHE % works through router"
    );
    // Fresh prefill delta is 512 - 400 = 112 (never 1000 false reset spike).
    assert!(
        json_row2.prompt_ts < 900.0,
        "null prefill_done must not cause false counter-reset spike, got {}",
        json_row2.prompt_ts
    );
}

#[test]
fn scrape_router_at_handles_strata_nemochonk_and_filters_404_error_bodies() {
    let nemo = MockServer::fixtures("strata-nemochonk");
    let silent = DynMockServer::start(std::collections::HashMap::new());
    silent.set(
        "/models",
        200,
        json!({"data": [{"id": "pre-306ea2f", "owned_by": "strata-nemochonk"}]}).to_string(),
    );
    silent.set("/slots", 404, r#"{"error":"not found"}"#);
    silent.set("/metrics", 404, r#"{"error":"not found"}"#);

    let mut rroutes = std::collections::HashMap::new();
    rroutes.insert(
        "/models".to_string(),
        json!({"data": [
            {"id": "mistral-5-nano", "owned_by": "llama-swap", "status": {"value": "loaded"}},
            {"id": "pre-306ea2f", "owned_by": "llama-swap", "status": {"value": "loaded"}}
        ]})
        .to_string(),
    );
    rroutes.insert(
        "/running".to_string(),
        json!({"running": [
            {"model": "mistral-5-nano", "state": "ready", "proxy": format!("http://127.0.0.1:{}", nemo.port)},
            {"model": "pre-306ea2f", "state": "ready", "proxy": format!("http://127.0.0.1:{}", silent.port)}
        ]})
        .to_string(),
    );
    let router = MockServer::start(rroutes);
    let sc = Scraper::new();

    let (rs, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape nemochonk");
    let l_ok = rs.lanes.get("mistral-5-nano").unwrap();
    assert!(l_ok.slots.is_some());
    assert_eq!(metric(&l_ok.metrics, "llamacpp:n_decode_total"), Some(260.0));

    let l_silent = rs.lanes.get("pre-306ea2f").unwrap();
    assert!(
        l_silent.slots.is_none(),
        "404 JSON error body must never ride as /slots"
    );
    assert!(l_silent.metrics.is_none());

    let mut smp = lsmtop::sampling::Sampler::new();
    smp.ingest(100.0, &SampleData::Router(rs));
    let by_id: std::collections::HashMap<_, _> =
        smp.rows.iter().map(|r| (r.model.as_str(), r.tel)).collect();
    assert_eq!(
        by_id.get("mistral-5-nano").copied(),
        Some(lsmtop::sampling::TelState::Ok)
    );
    assert_eq!(
        by_id.get("pre-306ea2f").copied(),
        Some(lsmtop::sampling::TelState::NoTel)
    );
}

#[test]
fn scrape_router_at_tracks_swap_lifecycle_and_rejects_non_2xx_models() {
    let child = MockServer::fixtures("llamacpp");
    let router = DynMockServer::start(std::collections::HashMap::new());
    router.set("/models", 500, r#"{"error":"boom"}"#);
    let sc = Scraper::new();
    assert!(
        sc.scrape_router_at("127.0.0.1", router.port).is_none(),
        "non-2xx /models must yield None, never bogus empty object"
    );

    router.set(
        "/models",
        200,
        json!({"data": [{"id": "m1", "owned_by": "llama-swap", "status": {"value": "unloaded"}}]})
            .to_string(),
    );
    let mut smp = lsmtop::sampling::Sampler::new();

    // 1. starting -> Loading
    router.set(
        "/running",
        200,
        json!({"running": [{"model": "m1", "state": "starting", "proxy": format!("http://127.0.0.1:{}", child.port)}]})
            .to_string(),
    );
    let (rs, _) = sc.scrape_router_at("127.0.0.1", router.port).unwrap();
    assert!(rs.lanes.is_empty());
    assert_eq!(rs.models["data"][0]["status"]["value"], json!("loading"));
    smp.ingest(100.0, &SampleData::Router(rs));
    assert_eq!(smp.rows[0].tel, lsmtop::sampling::TelState::Loading);

    // 2. ready -> Ok
    router.set(
        "/running",
        200,
        json!({"running": [{"model": "m1", "state": "ready", "proxy": format!("http://127.0.0.1:{}", child.port)}]})
            .to_string(),
    );
    let (rs, _) = sc.scrape_router_at("127.0.0.1", router.port).unwrap();
    assert_eq!(rs.lanes.len(), 1);
    smp.ingest(101.0, &SampleData::Router(rs));
    assert_eq!(smp.rows[0].tel, lsmtop::sampling::TelState::Ok);

    // 3. stopping -> Stopping (and adapter cache pruned cleanly)
    router.set(
        "/running",
        200,
        json!({"running": [{"model": "m1", "state": "stopping", "proxy": format!("http://127.0.0.1:{}", child.port)}]})
            .to_string(),
    );
    let (rs, _) = sc.scrape_router_at("127.0.0.1", router.port).unwrap();
    assert!(rs.lanes.is_empty());
    assert_eq!(rs.models["data"][0]["status"]["value"], json!("stopping"));
    smp.ingest(102.0, &SampleData::Router(rs));
    assert_eq!(smp.rows[0].tel, lsmtop::sampling::TelState::Stopping);
}

#[test]
fn llama_swap_ready_unreachable_proxy_falls_back_to_upstream_never_for_non_ready() {
    // Grab an unused loopback port so direct proxy connect fails fast (ECONNREFUSED).
    let dead_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let router = DynMockServer::start(std::collections::HashMap::new());
    router.set(
        "/models",
        200,
        json!({"data": [
            {"id": "model-c", "owned_by": "llama-swap", "status": {"value": "loaded"}},
            {"id": "unloaded-model", "owned_by": "llama-swap", "status": {"value": "unloaded"}},
            {"id": "starting-model", "owned_by": "llama-swap", "status": {"value": "unloaded"}},
            {"id": "stopping-model", "owned_by": "llama-swap", "status": {"value": "unloaded"}}
        ]})
        .to_string(),
    );
    router.set(
        "/running",
        200,
        json!({"running": [
            {"model": "model-c", "state": "ready", "proxy": format!("http://127.0.0.1:{dead_port}")},
            {"model": "starting-model", "state": "starting", "proxy": format!("http://127.0.0.1:{dead_port}")},
            {"model": "stopping-model", "state": "stopping", "proxy": format!("http://127.0.0.1:{dead_port}")}
        ]})
        .to_string(),
    );
    // Router root mimics live host-b:8086: /slots -> 404, /metrics -> llamaswap_cpu_util_percent only
    router.set("/metrics", 200, "llamaswap_cpu_util_percent 12.5\n");
    // Exact Wave-4 unbiased-strata 2-slot /upstream/<model>/slots payload
    router.set(
        "/upstream/model-c/slots",
        200,
        json!([
            {"id": 0, "id_task": -1, "n_ctx": 262144, "is_processing": false, "n_generated_tokens": 0, "stop_sent": false},
            {"id": 1, "id_task": -1, "n_ctx": 262144, "is_processing": false, "n_generated_tokens": 0, "stop_sent": false}
        ])
        .to_string(),
    );
    router.set(
        "/upstream/model-c/metrics",
        200,
        concat!(
            "llamacpp:tokens_predicted_total 1200\n",
            "llamacpp:tokens_predicted_seconds_total 20.0\n",
            "llamacpp:kv_cache_usage_ratio 0.25\n",
            "llamacpp:requests_processing 0\n",
            "llamacpp:requests_deferred 0\n",
            "llamacpp:spec_decode_num_draft_tokens_total 400\n",
            "llamacpp:spec_decode_num_accepted_tokens_total 300\n",
            "llamacpp:spec_decode_num_drafts_total 100\n",
        ),
    );

    let sc = Scraper::new();
    let (rs1, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape with upstream fallback");

    // Ready child fell back to /upstream/<model> and returned both 2 slots and metrics
    let lane = rs1
        .lanes
        .get("model-c")
        .expect("ready lane scraped via /upstream fallback");
    assert_eq!(lane.slots.as_ref().and_then(|v| v.as_array()).map(|a| a.len()), Some(2));
    assert_eq!(metric(&lane.metrics, "llamacpp:tokens_predicted_total"), Some(1200.0));
    assert_eq!(metric(&lane.metrics, "llamacpp:kv_cache_usage_ratio"), Some(0.25));
    // Child port from GET /running proxy URL is preserved in models status.args
    assert_eq!(
        lsmtop::net::child_ports(&rs1.models),
        vec![("model-c".to_string(), dead_port)]
    );

    // Non-ready models (unloaded, starting, stopping) NEVER hit /upstream/<model>
    assert_eq!(router.hits_with_prefix("/upstream/unloaded-model"), 0);
    assert_eq!(router.hits_with_prefix("/upstream/starting-model"), 0);
    assert_eq!(router.hits_with_prefix("/upstream/stopping-model"), 0);
    assert_eq!(router.hit_count("/upstream/model-c/slots"), 1);
    assert_eq!(router.hit_count("/upstream/model-c/metrics"), 1);

    // Tick 2 reuses the cached upstream adapter directly (no extra /upstream/.../models probe)
    let models_hits_before = router.hit_count("/upstream/model-c/models");
    let (rs2, _) = sc
        .scrape_router_at("127.0.0.1", router.port)
        .expect("router scrape tick 2");
    assert_eq!(router.hit_count("/upstream/model-c/models"), models_hits_before);
    assert_eq!(router.hit_count("/upstream/model-c/slots"), 2);
    assert_eq!(router.hit_count("/upstream/model-c/metrics"), 2);

    // Sampler reflects 2-slot ACT=0/2, KV=25.0%, ACCEPT=75%, draft_len=3.0
    let mut smp = lsmtop::sampling::Sampler::new();
    smp.ingest(1000.0, &SampleData::Router(rs2));
    let ready_row = smp
        .rows
        .iter()
        .find(|r| r.model == "model-c")
        .unwrap();
    assert_eq!(ready_row.port, dead_port);
    assert_eq!(ready_row.act, "0/2");
    assert!((ready_row.kv - 25.0).abs() < 1e-9);
    assert_eq!(ready_row.acc, Some(75.0));
    assert_eq!(ready_row.draft_len, Some(3.0));
    assert_eq!(ready_row.tel, lsmtop::sampling::TelState::Ok);
}
