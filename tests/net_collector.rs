mod common;

use lsmtop::app::{AppEvent, SampleData};
use lsmtop::net::collector::{spawn_with_discovery, DiscoveryPolicy};
use lsmtop::net::discover::DiscoveredEndpoint;
use serde_json::json;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Local ephemeral responder returning HTTP 500 in <1 ms on every OS.
/// Still needed for the Windows fast-500 path (see v0.8.2): tests pair it
/// with `DiscoveryPolicy::Disabled` so ambient localhost inference servers
/// cannot convert the expected Err into a discovered Router ok sample.
/// Windows loopback SYN to an unbound port (e.g. port 1) incurs ~2 s TCP
/// retransmission delays before WSAECONNREFUSED, breaking sub-second cadence tests.
struct FastErrServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FastErrServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        drop(stream);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for FastErrServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn test_collector_thread() {
    let srv = FastErrServer::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let target = json!({
        "kind": "server",
        "host": "127.0.0.1",
        "port": srv.port,
    });
    let handle =
        spawn_with_discovery(target, tx, stop_clone, 500, 0, DiscoveryPolicy::Disabled);
    let mut errors = 0;
    let t0 = Instant::now();
    let mut prev_ts = 0.0f64;
    while errors < 3 {
        if let Ok(AppEvent::Sample(_, ts, Err(_))) = rx.recv() {
            assert!(ts >= 1000.0, "monotonic scrape ts must be initialized, got {ts}");
            assert!(ts >= prev_ts, "scrape ts must be non-decreasing: {ts} < {prev_ts}");
            prev_ts = ts;
            errors += 1;
        }
        if t0.elapsed().as_secs() > 5 {
            break;
        }
    }
    assert!(errors >= 3);
    stop.store(true, Ordering::Relaxed);
    let t1 = Instant::now();
    handle.join().unwrap();
    assert!(t1.elapsed().as_secs_f64() < 1.5);
}

#[test]
fn collector_honours_the_tick_cadence() {
    // Settings > Tick rate drives the scrape loop. Immediate HTTP 500
    // scrapes answer in <1 ms on every OS, so events land ON the tick:
    // 500 ms -> several events in 2.6 s; 5000 ms stays at ONE.
    let run = |tick: u32, window_ms: u64| -> usize {
        let srv = FastErrServer::start();
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let sc = stop.clone();
        let target = json!({"kind": "server", "host": "127.0.0.1", "port": srv.port});
        let handle = spawn_with_discovery(
            target,
            tx,
            sc,
            tick,
            0,
            DiscoveryPolicy::Disabled,
        );
        let t0 = Instant::now();
        let mut n = 0;
        while t0.elapsed() < Duration::from_millis(window_ms) {
            if let Ok(AppEvent::Sample(_, _, Err(_))) =
                rx.recv_timeout(Duration::from_millis(300))
            {
                n += 1;
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        n
    };
    let fast = run(500, 2600);
    assert!((4..=9).contains(&fast), "tick 500 ms -> ~5 events in 2.6 s, got {fast}");
    let slow = run(5000, 2600);
    assert_eq!(slow, 1, "tick 5000 ms -> the FIRST event only, got {slow}");
}

#[test]
fn collector_stamps_its_own_target_index() {
    let srv = FastErrServer::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let target = json!({"kind": "auto", "host": "127.0.0.1", "port": srv.port});
    let handle = spawn_with_discovery(
        target,
        tx,
        stop.clone(),
        500,
        7,
        DiscoveryPolicy::Disabled,
    );
    let t0 = Instant::now();
    let mut got = 0;
    while got < 2 && t0.elapsed().as_secs() < 5 {
        if let Ok(AppEvent::Sample(ix, ts, _)) = rx.recv() {
            assert_eq!(ix, 7, "every sample carries the spawn index");
            assert!(ts >= 1000.0, "every sample carries a monotonic scrape timestamp");
            got += 1;
        }
    }
    assert_eq!(got, 2);
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn injected_discovery_produces_router_sample_from_local_mock() {
    // Positive control: with a deterministic Fixed endpoint pointing at an
    // in-process mock serving valid /models (plus /slots + /metrics), a local
    // primary Err must be replaced by a discovered Router sample carrying the
    // [test :port] lane — independent of any ambient localhost server.
    let mock = common::MockServer::fixtures("llamacpp");
    let srv = FastErrServer::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let target = json!({"kind": "server", "host": "127.0.0.1", "port": srv.port});
    let fixed = vec![DiscoveredEndpoint {
        pid: 0,
        comm: "mock-llamacpp".into(),
        host: "127.0.0.1".into(),
        port: mock.port,
    }];
    let handle = spawn_with_discovery(
        target,
        tx,
        stop.clone(),
        500,
        4,
        DiscoveryPolicy::Fixed(fixed),
    );
    let label = format!("gemma-3-27b-qat [test :{}]", mock.port);
    let t0 = Instant::now();
    let mut got_router = false;
    while !got_router && t0.elapsed() < Duration::from_secs(5) {
        if let Ok(AppEvent::Sample(ix, ts, Ok(SampleData::Router(rs)))) =
            rx.recv_timeout(Duration::from_millis(300))
        {
            assert_eq!(ix, 4);
            assert!(ts >= 1000.0, "discovered sample carries monotonic ts");
            assert!(rs.lanes.contains_key(&label), "lanes: {:?}", rs.lanes.keys());
            assert_eq!(rs.models["data"][0]["id"], json!(label));
            assert_eq!(rs.engine_id, None, "non-llama-swap discovered router has no badge");
            let lane = &rs.lanes[&label];
            assert!(lane.slots.is_some(), "mock /slots propagated into lane");
            assert!(lane.metrics.is_some(), "mock /metrics propagated into lane");
            got_router = true;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert!(got_router, "injected discovery must yield a Router sample");
}

#[test]
fn disabled_discovery_ignores_reachable_local_mock() {
    // Negative control for the discovery path: a reachable local mock must NOT
    // be followed when discovery is Disabled; primary Err stays Err regardless
    // of any ambient server listening on localhost.
    let mock = common::MockServer::fixtures("llamacpp");
    let srv = FastErrServer::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let target = json!({"kind": "server", "host": "127.0.0.1", "port": srv.port});
    // Sanity: the mock really is reachable on localhost while the test runs.
    assert!(lsmtop::net::Scraper::new()
        .scrape_server_at("127.0.0.1", mock.port)
        .is_some());
    let handle = spawn_with_discovery(target, tx, stop.clone(), 500, 0, DiscoveryPolicy::Disabled);
    let t0 = Instant::now();
    let mut errors = 0;
    while errors < 2 && t0.elapsed() < Duration::from_secs(3) {
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(AppEvent::Sample(_, _, Err(_))) => errors += 1,
            Ok(AppEvent::Sample(_, _, Ok(_))) => panic!("Disabled discovery must not follow mock"),
            _ => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert_eq!(errors, 2);
}
