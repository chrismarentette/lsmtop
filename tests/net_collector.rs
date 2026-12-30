use lsmtop::app::AppEvent;
use lsmtop::net::collector::spawn;
use serde_json::json;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Local ephemeral responder returning HTTP 500 in <1 ms on every OS.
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
    let handle = spawn(target, tx, stop_clone, 500, 0);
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
        let handle = spawn(target, tx, sc, tick, 0);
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
    let handle = spawn(target, tx, stop.clone(), 500, 7);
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
