pub mod adapter;
pub mod adapters;
pub mod discover;
pub mod prom;

use crate::app::EngineMode;
use crate::net::adapter::{EngineAdapter, EngineProbe};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Track B5: parse optional remote GPU telemetry exported by `basalt_gpu_*`
/// or `strata:gpu_*` in `/metrics`. Returns `None` when none of those series
/// are present so local and remote HW telemetry are never mixed.
pub fn remote_gpu_hw_from_metrics(
    metrics: &HashMap<String, f64>,
) -> Option<crate::gpu::GpuTickSample> {
    let pick = |keys: &[&str]| keys.iter().find_map(|k| metrics.get(*k).copied());
    let busy_pct = pick(&[
        "basalt_gpu_utilization_percent",
        "strata:gpu_utilization_percent",
    ])
    .or_else(|| {
        pick(&[
            "basalt_gpu_utilization_ratio",
            "strata:gpu_utilization_ratio",
        ])
        .map(|r| (r * 100.0).clamp(0.0, 100.0))
    });
    let temp_c = pick(&[
        "basalt_gpu_temperature_celsius",
        "strata:gpu_temperature_celsius",
    ]);
    let power_w = pick(&["basalt_gpu_power_watts", "strata:gpu_power_watts"]);
    let vram_used_b = pick(&[
        "basalt_gpu_vram_used_bytes",
        "basalt_gpu_memory_used_bytes",
        "strata:gpu_vram_used_bytes",
        "strata:gpu_memory_used_bytes",
    ]);
    let vram_total_b = pick(&[
        "basalt_gpu_vram_total_bytes",
        "basalt_gpu_memory_total_bytes",
        "strata:gpu_vram_total_bytes",
        "strata:gpu_memory_total_bytes",
    ]);
    if busy_pct.is_none()
        && temp_c.is_none()
        && power_w.is_none()
        && vram_used_b.is_none()
        && vram_total_b.is_none()
    {
        return None;
    }
    let mut gs = crate::gpu::GpuTickSample {
        busy_pct,
        temp_c,
        power_w,
        ..Default::default()
    };
    if let (Some(u), Some(t)) = (vram_used_b, vram_total_b) {
        if t > 0.0 {
            gs.mem = Some(crate::gpu::MemSample {
                pct: ((u / t) * 100.0).clamp(0.0, 100.0),
                gbs: None,
            });
        }
    }
    Some(gs)
}

/// Process-wide monotonic clock in seconds (offset by 1000.0 so timestamps
/// never collide with uninitialized `0.0` sentinels in sampler state).
pub fn mono_secs() -> f64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    1000.0 + EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// The ONE engine classifier. A llama-swap router marks every model with
/// status.value; a bare llama.cpp /models is plain OpenAI shape.
/// `slots_ok`: /slots answered on the same host (llama.cpp serves it).
/// Payload decides — a config label never overrides reality.
/// True when `/models` or `/v1/models` is served by Basalt / Basalt-Ada
/// (`owned_by == "basalt"`). Basalt exposes `status.value == "loaded"` on its
/// single-server endpoint, so it must classify as `Single` rather than `Router`.
pub fn is_basalt_models(models: &Value) -> bool {
    let Some(arr) = models
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| models.as_array())
    else {
        return false;
    };
    arr.iter()
        .any(|m| m.get("owned_by").and_then(|o| o.as_str()) == Some("basalt"))
}

pub fn classify_models(models: &Value, slots_ok: bool) -> EngineMode {
    let Some(arr) = models
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| models.as_array())
    else {
        return EngineMode::Unknown;
    };
    if is_basalt_models(models) {
        return EngineMode::Single;
    }
    if arr.iter().any(|m| {
        m.get("status")
            .and_then(|s| s.get("value"))
            .and_then(|v| v.as_str())
            .is_some()
    }) {
        return EngineMode::Router;
    }
    if !arr.is_empty() || slots_ok {
        return EngineMode::Single;
    }
    EngineMode::Unknown
}

pub fn child_ports(models: &Value) -> Vec<(String, u16)> {
    let mut out = Vec::new();
    let data = match models.get("data").and_then(|d| d.as_array()) {
        Some(arr) => arr,
        None => return out,
    };

    for m in data {
        if let Some(status) = m.get("status") {
            if status.get("value").and_then(|v| v.as_str()) != Some("loaded") {
                continue;
            }
            if let Some(args) = status.get("args").and_then(|a| a.as_array()) {
                if let Some(pos) = args.iter().position(|x| x.as_str() == Some("--port")) {
                    if let Some(port_str) = args.get(pos + 1).and_then(|x| x.as_str()) {
                        if let Ok(port) = port_str.parse::<u16>() {
                            if let Some(id) = m.get("id").and_then(|i| i.as_str()) {
                                out.push((id.to_string(), port));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// Whether `/models` comes from a `llama-swap` router (`owned_by == "llama-swap"`
/// or `meta.llamaswap` present). `llama-swap` auto-loads models on `/upstream/<id>`,
/// so `lsmtop` MUST discover ready children passively via `GET /running` instead.
pub fn is_llama_swap_router(models: &Value) -> bool {
    let Some(data) = models.get("data").and_then(|d| d.as_array()) else {
        return false;
    };
    data.iter().any(|m| {
        m.get("owned_by").and_then(|o| o.as_str()) == Some("llama-swap")
            || m.get("meta").and_then(|mt| mt.get("llamaswap")).is_some()
    })
}

/// Passive child `(model_id, base_url)` targets from `llama-swap`'s `GET /running`.
/// Only `"ready"` children are scraped; `"starting"` / `"stopping"` / unloaded
/// models are skipped so monitoring never triggers or fights model swaps.
/// Loopback `proxy` hosts (`localhost` / `127.0.0.1`) are rewritten to `host`
/// when `host` is remote so cross-node scrapes reach `host:<port>`.
pub fn llama_swap_ready_lanes(running: &Value, host: &str) -> Vec<(String, String)> {
    let Some(arr) = running.get("running").and_then(|r| r.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if item.get("state").and_then(|s| s.as_str()) != Some("ready") {
            continue;
        }
        let Some(mid) = item.get("model").and_then(|m| m.as_str()) else {
            continue;
        };
        let Some(proxy) = item.get("proxy").and_then(|p| p.as_str()) else {
            continue;
        };
        let base = rewrite_loopback_proxy(proxy.trim_end_matches('/'), host);
        out.push((mid.to_string(), base));
    }
    out
}

/// Normalize a `llama-swap` `GET /running` item `state` into the canonical
/// router `status.value` string used across `lsmtop`.
fn normalize_running_state(state: &str) -> Option<&'static str> {
    match state {
        "starting" | "loading" => Some("loading"),
        "stopping" | "unloading" => Some("stopping"),
        "ready" | "loaded" => Some("loaded"),
        _ => None,
    }
}

/// Percent-encode a single URL path segment (RFC 3986 unreserved characters
/// pass through untouched). Used for `llama-swap` `/upstream/<model>` fallback
/// routes without adding a URL-encoding dependency.
pub fn encode_path_segment(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Extract the TCP port from a `llama-swap` `GET /running` `proxy` URL
/// (e.g. `http://localhost:18103/`, `http://[::1]:18103`).
pub fn extract_proxy_port(proxy: &str) -> Option<u16> {
    let s = proxy.trim();
    let after_scheme = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    let port_str = if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once("]:")?.1
    } else {
        authority.rsplit_once(':')?.1
    };
    port_str.parse::<u16>().ok().filter(|&p| p > 0)
}

/// Merge passive lifecycle states from `llama-swap`'s `GET /running` payload
/// into the router's `/models` JSON so `"starting"` and `"stopping"` models
/// surface as `"loading"` and `"stopping"` instead of appearing unloaded or
/// disappearing during swaps. Existing `status` fields (e.g. `args`) are kept;
/// ready children without `--port` preserve the port from their `proxy` URL.
pub fn merge_llama_swap_states(models: &mut Value, running: &Value) {
    let Some(running_arr) = running.get("running").and_then(|r| r.as_array()) else {
        return;
    };
    let Some(data) = models.get_mut("data").and_then(|d| d.as_array_mut()) else {
        return;
    };
    for item in running_arr {
        let Some(mid) = item.get("model").and_then(|m| m.as_str()) else {
            continue;
        };
        let Some(mapped) = item
            .get("state")
            .and_then(|s| s.as_str())
            .and_then(normalize_running_state)
        else {
            continue;
        };
        let proxy_port = (mapped == "loaded")
            .then(|| item.get("proxy").and_then(|p| p.as_str()).and_then(extract_proxy_port))
            .flatten();
        if let Some(entry) = data
            .iter_mut()
            .find(|m| m.get("id").and_then(|i| i.as_str()) == Some(mid))
        {
            if let Some(obj) = entry.as_object_mut() {
                let status = obj
                    .entry("status")
                    .or_insert_with(|| serde_json::json!({}));
                if let Some(sobj) = status.as_object_mut() {
                    sobj.insert("value".to_string(), Value::String(mapped.to_string()));
                    if let Some(port) = proxy_port {
                        let has_port = sobj
                            .get("args")
                            .and_then(|a| a.as_array())
                            .is_some_and(|args| args.iter().any(|x| x.as_str() == Some("--port")));
                        if !has_port {
                            let port_s = port.to_string();
                            if let Some(args) = sobj.get_mut("args").and_then(|a| a.as_array_mut())
                            {
                                args.push(Value::String("--port".to_string()));
                                args.push(Value::String(port_s));
                            } else {
                                sobj.insert(
                                    "args".to_string(),
                                    serde_json::json!(["--port", port_s]),
                                );
                            }
                        }
                    }
                } else if let Some(port) = proxy_port {
                    *status = serde_json::json!({"value": mapped, "args": ["--port", port.to_string()]});
                } else {
                    *status = serde_json::json!({"value": mapped});
                }
            }
        } else if matches!(mapped, "loading" | "stopping") {
            data.push(serde_json::json!({
                "id": mid,
                "owned_by": "llama-swap",
                "status": {"value": mapped}
            }));
        }
    }
}

/// Transitioning router models (`"loading"` / `"stopping"`) from `/models`
/// `status.value` so the sampler can emit explicit lifecycle markers without
/// scraping non-ready children.
pub fn router_lifecycle_lanes(models: &Value) -> Vec<(String, &'static str)> {
    let Some(arr) = models
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| models.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for m in arr {
        let Some(mid) = m.get("id").and_then(|i| i.as_str()) else {
            continue;
        };
        let mapped = match m
            .get("status")
            .and_then(|s| s.get("value"))
            .and_then(|v| v.as_str())
        {
            Some("starting" | "loading") => "loading",
            Some("stopping" | "unloading") => "stopping",
            _ => continue,
        };
        out.push((mid.to_string(), mapped));
    }
    out
}

fn rewrite_loopback_proxy(proxy: &str, host: &str) -> String {
    if host != "localhost" && host != "127.0.0.1" {
        if let Some(rest) = proxy.strip_prefix("http://localhost:") {
            return format!("http://{}:{}", host, rest);
        }
        if let Some(rest) = proxy.strip_prefix("http://127.0.0.1:") {
            return format!("http://{}:{}", host, rest);
        }
    }
    proxy.to_string()
}

/// Child scrape ENDPOINTS for a router listing: (lane id, host, port).
/// Normally every loaded lane exposes its child port in status.args. A
/// llama-swap running children with `--port 0` (or an equivalent listing
/// without args) proxy-mounts the children on its OWN port — there every
/// loaded lane answers through the router address. Empty when nothing is
/// loaded (an empty listing is not a lane).
pub fn router_child_endpoints(models: &Value, host: &str, port: u16) -> Vec<(String, String, u16)> {
    let kids = child_ports(models);
    if !kids.is_empty() {
        return kids
            .into_iter()
            .map(|(m, p)| (m, "127.0.0.1".to_string(), p))
            .collect();
    }
    let data = match models.get("data").and_then(|d| d.as_array()) {
        Some(arr) => arr,
        None => return Vec::new(),
    };
    for m in data {
        if m.get("status")
            .and_then(|s| s.get("value"))
            .and_then(|v| v.as_str())
            == Some("loaded")
        {
            if let Some(id) = m.get("id").and_then(|i| i.as_str()) {
                return vec![(id.to_string(), host.to_string(), port)];
            }
        }
    }
    Vec::new()
}

#[derive(Clone, PartialEq, Debug)]
pub struct ServerSample {
    pub models: Value,
    pub slots: Option<Value>,
    pub metrics: Option<HashMap<String, f64>>,
    /// id:616d01 — optional `/health` JSON payload for MoE residency badges
    /// (`vram_experts`/`total_experts`, `expert_slots`/`expert_slots_requested`).
    pub health: Option<Value>,
    /// id:43ac7c — engine-identity badge: the adapter id the collector
    /// resolved through the id:d0eff2 seam. Native llama.cpp and undecided
    /// engines ride None so the UI shows no badge and branches on no name.
    pub engine_id: Option<&'static str>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct RouterSample {
    pub models: Value,
    pub lanes: HashMap<String, LaneSample>,
    /// id:43ac7c — router-identity badge (`llama-swap` on a positive
    /// signature, None otherwise) — same no-branch law as `ServerSample`.
    pub engine_id: Option<&'static str>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct LaneSample {
    pub slots: Option<Value>,
    pub metrics: Option<HashMap<String, f64>>,
    pub health: Option<Value>,
}

pub struct Scraper {
    client: reqwest::blocking::Client,
    /// Per-router-child resolved `EngineAdapter` cache, keyed by
    /// `(model_id, child_base_url)`. Self-heals: evicted on empty scrape or
    /// when the child disappears from the router's active target list.
    lane_adapters: std::sync::Mutex<HashMap<(String, String), &'static dyn EngineAdapter>>,
}

#[allow(clippy::new_without_default)]
impl Scraper {
    pub fn new() -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap(),
            lane_adapters: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn scrape_server(&self, host: &str, port: u16) -> Option<ServerSample> {
        self.scrape_server_at(host, port).map(|(s, _)| s)
    }

    /// Scrape `/models`, `/slots`, `/metrics` and return the monotonic
    /// timestamp captured immediately after `/slots` completes (before
    /// `/metrics` or channel delivery) so `dg / dt` uses the true `/slots`
    /// sampling interval.
    fn fetch_models(&self, base: &str) -> Option<Value> {
        let resp = self
            .client
            .get(format!("{}/models", base))
            .timeout(Duration::from_secs(3))
            .send()
            .ok()?;
        if resp.status().is_success() {
            let v = resp.json::<Value>().unwrap_or_else(|_| serde_json::json!({}));
            if v.get("data").is_some() || v.is_array() {
                return Some(v);
            }
        }
        // OpenAI-standard fallback (e.g. engines exposing only /v1/models)
        let resp_v1 = self
            .client
            .get(format!("{}/v1/models", base))
            .timeout(Duration::from_secs(3))
            .send()
            .ok()?;
        if !resp_v1.status().is_success() {
            return None;
        }
        Some(resp_v1.json::<Value>().unwrap_or_else(|_| serde_json::json!({})))
    }

    fn fetch_metrics(&self, base: &str) -> Option<HashMap<String, f64>> {
        self.fetch_metrics_body(base).map(|(_, m)| m)
    }

    /// `/metrics` as (raw body, parsed map). The raw body lets adapters SUM
    /// counter families that Prometheus splits across label sets — the map
    /// alone keeps only the last series of every family.
    fn fetch_metrics_body(&self, base: &str) -> Option<(String, HashMap<String, f64>)> {
        // Sending `Accept: text/plain` asks Basalt-Ada for Prometheus 0.0.4
        // directly while llama.cpp / UnbiasedHalo continue serving llamacpp:*.
        let text = self
            .client
            .get(format!("{}/metrics", base))
            .header("Accept", "text/plain")
            .timeout(Duration::from_secs(4))
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.text().ok())?;
        if text.trim_start().starts_with('{') {
            if let Some(prom_txt) = self
                .client
                .get(format!("{}/metrics?format=prometheus", base))
                .timeout(Duration::from_secs(4))
                .send()
                .ok()
                .filter(|r| r.status().is_success())
                .and_then(|r| r.text().ok())
            {
                if !prom_txt.trim_start().starts_with('{') {
                    return Some((prom_txt.clone(), prom::parse_metrics_body(&prom_txt)));
                }
            }
        }
        Some((text.clone(), prom::parse_metrics_body(&text)))
    }

    /// GET a JSON route; None on any failure (extras are optional evidence).
    fn fetch_json(&self, url: &str) -> Option<Value> {
        self.client
            .get(url)
            .timeout(Duration::from_secs(2))
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.json::<Value>().ok())
    }

    fn fetch_extras(&self, base: &str, paths: &[&'static str], probe: &mut EngineProbe) {
        for path in paths {
            if probe.extra.contains_key(*path) {
                continue;
            }
            if let Some(v) = self.fetch_json(&format!("{base}{path}")) {
                probe.extra.insert((*path).to_string(), v);
            }
        }
    }

    /// Full cold probe: primary routes, then the detect-extra routes only
    /// while the primary payload remains undecided.
    pub fn probe_engine(&self, host: &str, port: u16) -> EngineProbe {
        let base = format!("http://{host}:{port}");
        let (mut probe, _) = self.probe_primary_at(&base, None);
        let extras = adapters::pending_detect_extras(&probe);
        self.fetch_extras(&base, &extras, &mut probe);
        probe
    }

    fn probe_primary_at(
        &self,
        base: &str,
        prefetched_models: Option<Value>,
    ) -> (EngineProbe, f64) {
        let models = prefetched_models.or_else(|| self.fetch_models(base));
        // id:26ae0c: filter 2xx BEFORE parsing — an engine that does not
        // serve /slots answers 404 with a JSON error body (strata-
        // nemochonk's `{"error":...}`); that body must never ride as a
        // slots payload.
        let slots = self
            .client
            .get(format!("{}/slots", base))
            .timeout(Duration::from_secs(2))
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.json::<Value>().ok());
        // Timestamp captured immediately after /slots completes (before
        // /metrics or channel delivery) so dg / dt uses the true interval.
        let scraped_at = mono_secs();
        let (metrics_raw, metrics) = match self.fetch_metrics_body(base) {
            Some((raw, m)) => (Some(raw), Some(m)),
            None => (None, None),
        };
        (
            EngineProbe {
                models,
                slots,
                metrics,
                metrics_raw,
                extra: HashMap::new(),
            },
            scraped_at,
        )
    }

    /// Scrape one router child lane through the `EngineAdapter` seam:
    /// detect on first sighting (or after self-heal eviction), run the
    /// adapter's `ScrapePlan`, `normalize()`, and `derive_slots()` fallback
    /// for engines without native `/slots`.
    fn scrape_lane_at(
        &self,
        mid: &str,
        cbase: &str,
        prefetched_models: Option<Value>,
    ) -> (LaneSample, f64) {
        let key = (mid.to_string(), cbase.to_string());
        let cached = self
            .lane_adapters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied();

        if let Some(ad) = cached {
            let plan = ad.plan();
            let slots = if plan.slots {
                self.client
                    .get(format!("{cbase}/slots"))
                    .timeout(Duration::from_secs(2))
                    .send()
                    .ok()
                    .filter(|r| r.status().is_success())
                    .and_then(|r| r.json::<Value>().ok())
            } else {
                None
            };
            let scraped_at = mono_secs();
            let mut probe = EngineProbe {
                models: prefetched_models,
                slots,
                metrics: None,
                metrics_raw: None,
                extra: HashMap::new(),
            };
            if plan.prom {
                if let Some((raw, mut m)) = self.fetch_metrics_body(cbase) {
                    ad.normalize(&mut m, Some(&raw));
                    probe.metrics_raw = Some(raw);
                    probe.metrics = Some(m);
                }
            }
            self.fetch_extras(cbase, plan.extras, &mut probe);
            let slots = probe
                .slots
                .clone()
                .or_else(|| ad.derive_slots(&probe).map(Value::from));
            if slots.is_none() && probe.metrics.is_none() && probe.extra.is_empty() {
                // Self-heal: evict cached adapter when the child goes silent
                // so a swapped engine behind the same port re-detects next tick.
                self.lane_adapters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
            }
            return (
                LaneSample {
                    slots,
                    metrics: probe.metrics,
                    health: self.fetch_health(cbase),
                },
                scraped_at,
            );
        }

        let (mut probe, scraped_at) = self.probe_primary_at(cbase, prefetched_models);
        let extras = adapters::pending_detect_extras(&probe);
        self.fetch_extras(cbase, &extras, &mut probe);
        let ad = adapters::detect(&probe);
        let plan = ad.plan();
        if !plan.slots {
            probe.slots = None;
        }
        if plan.prom {
            if let Some(m) = probe.metrics.as_mut() {
                ad.normalize(m, probe.metrics_raw.as_deref());
            }
        } else {
            probe.metrics = None;
        }
        self.fetch_extras(cbase, plan.extras, &mut probe);
        let had_signal = probe.models.is_some()
            || probe.slots.is_some()
            || probe.metrics.is_some()
            || !probe.extra.is_empty();
        if had_signal {
            self.lane_adapters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, ad);
        }
        let slots = probe
            .slots
            .clone()
            .or_else(|| ad.derive_slots(&probe).map(Value::from));
        (
            LaneSample {
                slots,
                metrics: probe.metrics,
                health: self.fetch_health(cbase),
            },
            scraped_at,
        )
    }

    /// Resolve the engine behind an endpoint from an ALREADY-fetched primary
    /// sample; extra detection routes are fetched only when undecided.
    /// Payload decides — a config label never overrides reality.
    pub fn resolve_engine(&self, host: &str, port: u16, primary: &ServerSample) -> &'static dyn EngineAdapter {
        let base = format!("http://{host}:{port}");
        let mut probe = EngineProbe {
            models: Some(primary.models.clone()),
            slots: primary.slots.clone(),
            metrics: primary.metrics.clone(),
            metrics_raw: None,
            extra: HashMap::new(),
        };
        let extras = adapters::pending_detect_extras(&probe);
        self.fetch_extras(&base, &extras, &mut probe);
        adapters::detect(&probe)
    }

    /// One plan-driven tick scrape of a RESOLVED engine: engine surface
    /// fetched, metrics canonicalized (add-only), slots synthesized when the
    /// engine has no native `/slots`. Failure law unchanged: no models
    /// listing (not even an adapter fallback) ⇒ None, never zeros.
    pub fn scrape_engine_at(
        &self,
        host: &str,
        port: u16,
        ad: &'static dyn EngineAdapter,
    ) -> Option<(ServerSample, f64)> {
        let base = format!("http://{host}:{port}");
        let plan = ad.plan();
        let models = self.fetch_models(&base);
        let slots = if plan.slots {
            self.client
                .get(format!("{}/slots", base))
                .timeout(Duration::from_secs(2))
                .send()
                .ok()
                .filter(|r| r.status().is_success())
                .and_then(|r| r.json::<Value>().ok())
        } else {
            None
        };
        // Same timestamp law as scrape_server_at: right after the slots
        // (or models) fetch, before metrics or channel delivery.
        let scraped_at = mono_secs();
        let mut probe = EngineProbe {
            models,
            slots,
            metrics: None,
            metrics_raw: None,
            extra: HashMap::new(),
        };
        if plan.prom {
            if let Some((raw, mut m)) = self.fetch_metrics_body(&base) {
                ad.normalize(&mut m, Some(&raw));
                probe.metrics_raw = Some(raw);
                probe.metrics = Some(m);
            }
        }
        self.fetch_extras(&base, plan.extras, &mut probe);
        let models = probe.models.clone().or_else(|| ad.models_fallback(&probe))?;
        let slots = probe
            .slots
            .clone()
            .or_else(|| ad.derive_slots(&probe).map(Value::from));
        let health = self.fetch_health(&base);
        Some((
            ServerSample {
                models,
                slots,
                metrics: probe.metrics,
                health,
                engine_id: None,
            },
            scraped_at,
        ))
    }

    fn fetch_health(&self, base: &str) -> Option<Value> {
        self.client
            .get(format!("{}/health", base))
            .timeout(Duration::from_secs(1))
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.json::<Value>().ok())
    }

    pub fn scrape_server_at(&self, host: &str, port: u16) -> Option<(ServerSample, f64)> {
        let base = format!("http://{}:{}", host, port);
        let models = self.fetch_models(&base)?;

        let slots = self
            .client
            .get(format!("{}/slots", base))
            .timeout(Duration::from_secs(2))
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| r.json::<Value>().ok());
        let scraped_at = mono_secs();

        let metrics = self.fetch_metrics(&base);
        let health = self.fetch_health(&base);

        // FAILED scrape yields None, NEVER zeros (zeros once read as counter-reset and corrupted rates)

        Some((ServerSample { models, slots, metrics, health, engine_id: None }, scraped_at))
    }

    pub fn scrape_router(&self, host: &str, port: u16) -> Option<RouterSample> {
        self.scrape_router_at(host, port).map(|(s, _)| s)
    }

    pub fn scrape_router_at(&self, host: &str, port: u16) -> Option<(RouterSample, f64)> {
        let base = format!("http://{}:{}", host, port);
        let mut models = self.fetch_models(&base)?;

        let mut lanes = HashMap::new();
        let mut scraped_at = None;
        let is_llama_swap = is_llama_swap_router(&models);
        let targets: Vec<(String, String)> = if is_llama_swap {
            let running = self
                .client
                .get(format!("{}/running", base))
                .timeout(Duration::from_secs(2))
                .send()
                .ok()
                .filter(|r| r.status().is_success())
                .and_then(|r| r.json::<Value>().ok())
                .unwrap_or_else(|| serde_json::json!({}));
            merge_llama_swap_states(&mut models, &running);
            // Only `state == "ready"` children enter `targets` — unloaded,
            // starting, and stopping models are never probed (no auto-load).
            llama_swap_ready_lanes(&running, host)
        } else {
            router_child_endpoints(&models, host, port)
                .into_iter()
                .map(|(mid, chost, cport)| (mid, format!("http://{}:{}", chost, cport)))
                .collect()
        };

        let mut active_keys: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();

        for (mid, cbase) in targets {
            let upstream_base = is_llama_swap
                .then(|| format!("{}/upstream/{}", base, encode_path_segment(&mid)));
            let use_cached_upstream = upstream_base.as_ref().is_some_and(|ub| {
                ub != &cbase
                    && self
                        .lane_adapters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains_key(&(mid.clone(), ub.clone()))
            });

            let (lane, ts) = if use_cached_upstream {
                let ub = upstream_base.as_ref().unwrap();
                let res = self.scrape_lane_at(&mid, ub, None);
                active_keys.insert((mid.clone(), ub.clone()));
                res
            } else {
                let prefetched = (cbase == base).then(|| models.clone());
                let (direct_lane, direct_ts) = self.scrape_lane_at(&mid, &cbase, prefetched);
                if direct_lane.slots.is_none() && direct_lane.metrics.is_none() {
                    // Ready llama-swap child whose direct proxy URL yielded
                    // neither /slots nor /metrics (e.g. loopback-only remote
                    // child): fall back via the same EngineAdapter seam to
                    // `/upstream/<url_encoded_model>`.
                    if let Some(ub) = upstream_base.filter(|ub| ub != &cbase) {
                        let (fb_lane, fb_ts) = self.scrape_lane_at(&mid, &ub, None);
                        if fb_lane.slots.is_some() || fb_lane.metrics.is_some() {
                            active_keys.insert((mid.clone(), ub));
                            (fb_lane, fb_ts)
                        } else {
                            active_keys.insert((mid.clone(), cbase));
                            (direct_lane, direct_ts)
                        }
                    } else {
                        active_keys.insert((mid.clone(), cbase));
                        (direct_lane, direct_ts)
                    }
                } else {
                    active_keys.insert((mid.clone(), cbase));
                    (direct_lane, direct_ts)
                }
            };
            scraped_at.get_or_insert(ts);
            lanes.insert(mid, lane);
        }

        // Prune cached adapters for children no longer active on this router.
        self.lane_adapters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k, _| active_keys.contains(k));

        Some((
            RouterSample {
                models,
                lanes,
                engine_id: None,
            },
            scraped_at.unwrap_or_else(mono_secs),
        ))
    }
}
pub mod collector;

#[cfg(test)]
mod tests {
    use super::{child_ports, router_child_endpoints};
    use serde_json::json;

    #[test]
    fn router_child_endpoints_honor_args_ports() {
        let m = json!({"data": [
            {"id": "a", "status": {"value": "loaded", "args": ["x", "--port", "9001"]}},
            {"id": "b", "status": {"value": "unloaded"}}
        ]});
        assert_eq!(router_child_endpoints(&m, "10.0.0.9", 8085),
                   vec![("a".to_string(), "127.0.0.1".to_string(), 9001)]);
    }

    #[test]
    fn router_without_args_ports_scrapes_the_proxy_itself() {
        // llama-swap `--port 0`: loaded lane, no args → the router's own
        // host:port is the only endpoint that answers (floodproof law)
        let m = json!({"data": [
            {"id": "filler", "status": {"value": "unloaded"}},
            {"id": "m", "status": {"value": "loaded"}}
        ]});
        assert_eq!(router_child_endpoints(&m, "10.0.0.9", 8085),
                   vec![("m".to_string(), "10.0.0.9".to_string(), 8085)]);
        // nothing loaded → no lanes
        let e = json!({"data": [{"id": "x", "status": {"value": "unloaded"}}]});
        assert!(router_child_endpoints(&e, "h", 1).is_empty());
    }

    // ── engine classifier (Phase 1: single-instance + multi-server) ──
    #[test]
    fn classifier_reads_llama_swap_router() {
        let v = json!({"data":[
            {"id":"m1","status":{"value":"unloaded","args":["--port","0"]}}]});
        assert_eq!(
            super::classify_models(&v, false),
            crate::app::EngineMode::Router
        );
    }
    #[test]
    fn classifier_reads_bare_llamacpp_single() {
        let v = json!({"object":"list","data":[
            {"id":"gemma","object":"model","owned_by":"llamacpp"}]});
        assert_eq!(
            super::classify_models(&v, true),
            crate::app::EngineMode::Single
        );
        // empty data but /slots answers → still single (model loading)
        assert_eq!(
            super::classify_models(&json!({"data":[]}), true),
            crate::app::EngineMode::Single
        );
    }
    #[test]
    fn classifier_reads_basalt_ada_as_single_despite_status_field() {
        let v = json!({"object":"list","data":[
            {"id":"Qwen4-35B-A3B","object":"model","owned_by":"basalt",
             "status":{"value":"loaded"},"meta":{"n_ctx":262144}}]});
        assert!(super::is_basalt_models(&v));
        assert_eq!(
            super::classify_models(&v, true),
            crate::app::EngineMode::Single
        );
    }

    #[test]
    fn classifier_reads_junk_as_unknown() {
        assert_eq!(
            super::classify_models(&json!({}), false),
            crate::app::EngineMode::Unknown
        );
    }

    #[test]
    fn only_loaded_models_yield_ports() {
        let v = json!({"data": [
            {"id": "a", "status": {"value": "loaded", "args": ["x", "--port", "8081"]}},
            {"id": "b", "status": {"value": "unloading", "args": ["x", "--port", "8082"]}},
            {"id": "c", "status": {"value": "loaded", "args": ["x"]}},
            {"id": "d", "status": {"value": "loaded", "args": ["--port", "notaport"]}},
            {"id": "e", "status": {"value": "loaded", "args": ["--port", "8085", "--port", "8086"]}},
            {"id": "f"}
        ]});
        // first --port wins; unloadable/no-port/bad-port/no-status all drop
        assert_eq!(child_ports(&v), vec![("a".to_string(), 8081u16), ("e".to_string(), 8085u16)]);
    }

    #[test]
    fn llama_swap_scrapes_only_ready_running_proxies_never_upstream() {
        let m = json!({"data": [
            {"id": "model-c", "owned_by": "llama-swap",
             "meta": {"llamaswap": {"type": "model"}},
             "status": {"value": "loaded"}}
        ]});
        assert!(super::is_llama_swap_router(&m));
        let running = json!({"running": [
            {"model": "model-c", "state": "ready", "proxy": "http://localhost:18103/"},
            {"model": "model-b", "state": "starting", "proxy": "http://10.0.0.2:18104"},
            {"model": "Old", "state": "stopping", "proxy": "http://10.0.0.2:18102"}
        ]});
        assert_eq!(
            super::llama_swap_ready_lanes(&running, "10.0.0.2"),
            vec![("model-c".into(), "http://10.0.0.2:18103".into())]
        );
        // Empty or stopping-only returns zero targets (never triggers auto-load)
        assert!(super::llama_swap_ready_lanes(&json!({"running": []}), "10.0.0.2").is_empty());
        // Plain llama.cpp router is not flagged as llama-swap
        let plain = json!({"data": [{"id": "m", "status": {"value": "loaded"}}]});
        assert!(!super::is_llama_swap_router(&plain));
    }

    #[test]
    fn llama_swap_rewrite_loopback_keeps_localhost_when_target_is_local() {
        let running = json!({"running": [
            {"model": "m1", "state": "ready", "proxy": "http://127.0.0.1:18103"}
        ]});
        assert_eq!(
            super::llama_swap_ready_lanes(&running, "127.0.0.1"),
            vec![("m1".into(), "http://127.0.0.1:18103".into())]
        );
        assert_eq!(
            super::llama_swap_ready_lanes(&running, "10.0.0.2"),
            vec![("m1".into(), "http://10.0.0.2:18103".into())]
        );
    }

    #[test]
    fn missing_or_malformed_data_is_empty() {
        assert!(child_ports(&json!({})).is_empty());
        assert!(child_ports(&json!({"data": []})).is_empty());
        assert!(child_ports(&json!({"data": "nope"})).is_empty());
        assert!(child_ports(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn merge_llama_swap_states_surfaces_loading_stopping_and_preserves_args() {
        let mut models = json!({"data": [
            {"id": "a", "owned_by": "llama-swap", "status": {"value": "unloaded", "args": ["--port", "18101"]}},
            {"id": "b", "owned_by": "llama-swap", "status": {"value": "loaded"}},
            {"id": "c", "owned_by": "llama-swap", "status": {"value": "unloaded"}}
        ]});
        let running = json!({"running": [
            {"model": "a", "state": "starting", "proxy": "http://localhost:18101"},
            {"model": "b", "state": "stopping", "proxy": "http://localhost:18102"},
            {"model": "ghost", "state": "starting", "proxy": "http://localhost:18104"}
        ]});
        super::merge_llama_swap_states(&mut models, &running);
        assert_eq!(models["data"][0]["status"]["value"], json!("loading"));
        assert_eq!(models["data"][0]["status"]["args"], json!(["--port", "18101"]));
        assert_eq!(models["data"][1]["status"]["value"], json!("stopping"));
        assert_eq!(models["data"][2]["status"]["value"], json!("unloaded"));
        assert_eq!(models["data"][3]["id"], json!("ghost"));
        assert_eq!(models["data"][3]["status"]["value"], json!("loading"));
        assert_eq!(
            super::router_lifecycle_lanes(&models),
            vec![
                ("a".to_string(), "loading"),
                ("b".to_string(), "stopping"),
                ("ghost".to_string(), "loading"),
            ]
        );
        // Only loaded models yield ports — loading/stopping never trigger scrapes.
        assert!(child_ports(&models).is_empty());
    }

    #[test]
    fn router_lifecycle_lanes_maps_unloading_to_stopping() {
        let models = json!({"data": [
            {"id": "l", "status": {"value": "loading"}},
            {"id": "u", "status": {"value": "unloading"}},
            {"id": "r", "status": {"value": "loaded"}},
            {"id": "i", "status": {"value": "unloaded"}}
        ]});
        assert_eq!(
            super::router_lifecycle_lanes(&models),
            vec![("l".to_string(), "loading"), ("u".to_string(), "stopping")]
        );
    }

    #[test]
    fn encode_path_segment_and_extract_proxy_port() {
        assert_eq!(
            super::encode_path_segment("model-c"),
            "model-c"
        );
        assert_eq!(
            super::encode_path_segment("org/model name:v1"),
            "org%2Fmodel%20name%3Av1"
        );
        assert_eq!(
            super::extract_proxy_port("http://localhost:18103/"),
            Some(18103)
        );
        assert_eq!(super::extract_proxy_port("http://[::1]:18104"), Some(18104));
        assert_eq!(super::extract_proxy_port("http://localhost"), None);
        assert_eq!(super::extract_proxy_port("http://localhost:0"), None);
    }

    #[test]
    fn merge_llama_swap_states_preserves_ready_proxy_port() {
        let mut models = json!({"data": [
            {"id": "ready-no-args", "owned_by": "llama-swap", "status": {"value": "unloaded"}},
            {"id": "ready-has-port", "owned_by": "llama-swap", "status": {"value": "loaded", "args": ["--port", "19001"]}}
        ]});
        let running = json!({"running": [
            {"model": "ready-no-args", "state": "ready", "proxy": "http://127.0.0.1:18103/"},
            {"model": "ready-has-port", "state": "ready", "proxy": "http://127.0.0.1:19999/"}
        ]});
        super::merge_llama_swap_states(&mut models, &running);
        assert_eq!(
            child_ports(&models),
            vec![
                ("ready-no-args".to_string(), 18103),
                ("ready-has-port".to_string(), 19001),
            ]
        );
    }
}
