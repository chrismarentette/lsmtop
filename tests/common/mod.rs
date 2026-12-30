// Shared offline harness for the id:d0eff2 engine suites:
// fixture probing + a deterministic loopback mock of each engine's HTTP surface.
#![allow(dead_code)]

use lsmtop::net::adapter::EngineProbe;
use lsmtop::net::prom;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub fn engines_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("engines")
    }

/// `/api/ps` <-> `probe__api_ps.json` (slashes -> `__`; real underscores kept).
pub fn extra_path_from_filename(name: &str) -> String {
    let stem = name
        .strip_prefix("probe__")
        .and_then(|s| s.strip_suffix(".json"))
        .expect("probe file");
    "/" .to_string() + &stem.replace("__", "/")
}

/// Build an EngineProbe from `tests/fixtures/engines/<id>/`.
pub fn load_probe(id: &str) -> EngineProbe {
    let dir = engines_dir().join(id);
    let mut p = EngineProbe::default();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let body = std::fs::read_to_string(&path).unwrap();
        if name == "models.json" {
            p.models = Some(serde_json::from_str(&body).unwrap());
        } else if name == "slots.json" {
            p.slots = Some(serde_json::from_str(&body).unwrap());
        } else if name == "metrics.txt" || name == "metrics.prom" {
            p.metrics_raw = Some(body.clone());
            p.metrics = Some(prom::parse_prom(&body));
        } else if name.starts_with("probe__") && name.ends_with(".json") {
            let key = extra_path_from_filename(&name);
            p.extra.insert(key, serde_json::from_str(&body).unwrap());
        }
    }
    p
}

/// Engines whose OpenAI listing lives at `/models` (llama.cpp heritage).
fn native_models_route(id: &str) -> bool {
    matches!(id, "llamacpp" | "basalt" | "llamaswap")
}

/// Deterministic HTTP mock serving one engine fixture directory:
/// `models.json` -> `/models` (heritage engines) or `/v1/models` (OpenAI
/// engines), `slots.json` -> `/slots`, `metrics.txt` -> `/metrics`,
/// `probe__X__Y.json` -> `/X/Y`. Every other route answers 404 — engines
/// only get the routes they really serve.
pub struct MockServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub hits: Arc<Mutex<Vec<String>>>,
}

impl MockServer {
    pub fn fixtures(id: &str) -> Self {
        let dir = engines_dir().join(id);
        let mut routes: HashMap<String, String> = HashMap::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let body = std::fs::read_to_string(&path).unwrap();
            if name == "replay.jsonl" {
                continue;
            }
            let route = if name == "models.json" {
                if native_models_route(id) {
                    "/models".to_string()
                } else {
                    "/v1/models".to_string()
                }
            } else if name == "slots.json" {
                "/slots".to_string()
            } else if name == "metrics.txt" || name == "metrics.prom" {
                "/metrics".to_string()
            } else if name.starts_with("probe__") && name.ends_with(".json") {
                extra_path_from_filename(&name)
            } else {
                continue;
            };
            routes.insert(route, body);
        }
        Self::start(routes)
    }

    pub fn start(routes: HashMap<String, String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let hits = Arc::new(Mutex::new(Vec::new()));
        let hits_bg = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_ok() {
                            let path = line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .to_string();
                            hits_bg.lock().unwrap().push(path.clone());
                            let body = routes.get(&path);
                            let resp = match body {
                                Some(b) => format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    if b.trim_start().starts_with('{')
                                        || b.trim_start().starts_with('[')
                                    {
                                        "application/json"
                                    } else {
                                        "text/plain; version=0.0.4"
                                    },
                                    b.len(),
                                    b
                                ),
                                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                            };
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }
                        drop(stream);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
            hits,
        }
    }

    pub fn hit_count(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_str() == path)
            .count()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn metric(ss_metrics: &Option<HashMap<String, f64>>, key: &str) -> Option<f64> {
    ss_metrics.as_ref().and_then(|m| m.get(key)).copied()
}

pub fn slots_of(ss: &lsmtop::net::ServerSample) -> Vec<Value> {
    ss.slots
        .as_ref()
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}
