use crate::app::{AppEvent, EngineMode, SampleData, ScrapeError};
use crate::net::adapter::{EngineAdapter, EngineProbe};
use crate::net::discover::{discover_local_inference_endpoints, DiscoveredEndpoint};
use crate::net::{classify_models, mono_secs, LaneSample, RouterSample, Scraper};
use serde_json::Value;
use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// (host, port) from either spelling: router targets carry base_url,
/// server targets carry host+port; auto targets may carry either.
pub fn target_addr(t: &Value) -> (String, u16) {
    if let Some(bu) = t.get("base_url").and_then(|v| v.as_str()) {
        if let Ok(url) = reqwest::Url::parse(bu) {
            return (
                url.host_str().unwrap_or("127.0.0.1").to_string(),
                url.port_or_known_default().unwrap_or(8085),
            );
        }
    }
    (
        t.get("host")
            .and_then(|v| v.as_str())
            .unwrap_or("127.0.0.1")
            .to_string(),
        t.get("port")
            .and_then(|v| v.as_u64())
            .unwrap_or(9931) as u16,
    )
}
/// Loopback spellings only: `localhost`, 127.0.0.0/8, `::1` (incl. the
/// v4-mapped form). This is the fast pure-string half of the local
/// verdict; `is_local_target` adds the routing probe below, so a target
/// spelled with this machine's OWN interface address also counts local.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        return v4.is_loopback();
    }
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        return v6 == std::net::Ipv6Addr::LOCALHOST || v6.to_ipv4_mapped().is_some_and(|m| m.is_loopback());
    }
    false
}
/// True when the target's HTTP address lives on THIS machine: loopback
/// (`127.0.0.1`/`localhost`/`::1`) OR one of this box's own interface
/// addresses. A target spelled with the machine's own LAN IP (e.g.
/// `http://10.0.0.2:8086` viewed on that same box) is LOCAL — its GPU
/// sysfs, journalctl and systemctl really are this machine's — while a
/// genuinely off-machine host stays HTTP-only (card id:38a1ec intent).
pub fn is_local_target(t: &Value) -> bool {
    let host = target_addr(t).0;
    is_loopback_host(&host) || host_is_self(&host)
}

/// The routing-probe half of the local verdict. std has no interface
/// enumeration (getifaddrs), so the kernel's routing decision IS the
/// probe: bind a UDP socket and `connect` toward `host` —
/// connectionless, so zero packets ever leave the box — then read back
/// the source address the kernel picked. Equal-to-target (or a loopback
/// source) means local delivery ⇒ this machine. Verdicts are memoized
/// per host string: a hostname costs one DNS resolution per session, an
/// IP literal a sub-millisecond local bind/connect.
fn host_is_self(host: &str) -> bool {
    static MEMO: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let memo = MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&cached) = map.get(host) {
        return cached;
    }
    let verdict = route_is_self(host);
    map.insert(host.to_string(), verdict);
    verdict
}

fn route_is_self(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    // Loopback literals short-circuit: the kernel always answers those locally.
    if h.eq_ignore_ascii_case("localhost") || h == "::1" {
        return true;
    }
    if let Ok(a) = h.parse::<IpAddr>() {
        if a.is_loopback() {
            return true;
        }
    }
    // The (host, port) form is the resolving one: IP literals pass straight
    // through, hostnames cost one DNS lookup (memoized per host string).
    // NOTE: bare `h.to_socket_addrs()` only accepts "host:port" strings —
    // it never resolves plain names, so never use it here.
    let Ok(addrs) = (h, 9u16).to_socket_addrs() else {
        return false; // unresolvable: never local, never a hang
    };
    for a in addrs {
        let bound = if a.is_ipv6() {
            UdpSocket::bind(("::", 0u16))
        } else {
            UdpSocket::bind(("0.0.0.0", 0u16))
        };
        let Ok(sock) = bound else {
            continue;
        };
        // Connectionless connect: no SYN, no packet — a pure routing
        // decision. Failure (no route) means the host is off-box.
        if sock.connect((a.ip(), 9u16)).is_err() {
            continue;
        }
        if let Ok(local) = sock.local_addr() {
            // Same address back ⇒ local delivery. A loopback source means
            // the kernel answered locally too. Anything else ⇒ off-box.
            if local.ip() == a.ip() || local.ip().is_loopback() {
                return true;
            }
        }
    }
    false
}

/// id:43ac7c — engine-identity badge riding every sample: the adapter id
/// the id:d0eff2 seam resolved. Native llama.cpp IS the pre-adapter default
/// surface and an undecided endpoint resolves to FALLBACK, so both ride
/// None — the UI prints the id verbatim or shows nothing, and never learns
/// an engine name to branch on (same law as the seam).
fn engine_badge(ad: &'static dyn EngineAdapter) -> Option<&'static str> {
    // The catch-all IS the native default surface: no identity to show.
    if ad.id() == crate::net::adapters::FALLBACK.id() {
        None
    } else {
        Some(ad.id())
    }
}
/// Router identity read from the ALREADY-fetched models listing — zero
/// extra HTTP per tick. Only a positively-signed llama-swap router earns
/// the badge; any other router shape stays honest (unknown = no badge).
fn router_badge(models: &Value) -> Option<&'static str> {
    let probe = EngineProbe {
        models: Some(models.clone()),
        ..Default::default()
    };
    engine_badge(crate::net::adapters::detect(&probe))
}

/// Policy controlling local fallback discovery when a local primary target is
/// unreachable or an empty router. Production uses [`DiscoveryPolicy::Ambient`];
/// tests inject `Disabled` or `Fixed` endpoints so ambient localhost servers
/// (e.g. an unrelated `llama-server` on `:8080`) cannot change test outcomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryPolicy {
    /// Production default: passively scan local listening inference processes
    /// via `/proc`, excluding the primary target's port.
    Ambient,
    /// Never follow discovered local endpoints; primary errors stay errors.
    Disabled,
    /// Follow only these explicit endpoints (still excluding the primary port).
    /// Lets tests exercise the discovery Ok path against an in-process mock.
    Fixed(Vec<DiscoveredEndpoint>),
}

/// One scrape per `tick_ms` (Settings ▸ Tick rate; caller passes the
/// validated config value, bounds re-applied defensively — a 0 here would
/// hot-loop the engine).
///
/// Scrape STRATEGY is decided by the endpoint's ANSWER, not the config
/// label: the config `kind` is only the INITIAL guess; every successful
/// scrape classifies the payload (`classify_models`) and a positive
/// detection that contradicts the strategy switches it immediately — a
/// bare llama-server mislabeled `router` is scraped as what it is, and a
/// host that flips roles between restarts recovers without a config edit.
pub fn spawn(
    target: Value,
    tx: std::sync::mpsc::Sender<AppEvent>,
    stop: Arc<AtomicBool>,
    tick_ms: u32,
    ix: usize,
) -> JoinHandle<()> {
    spawn_with_discovery(target, tx, stop, tick_ms, ix, DiscoveryPolicy::Ambient)
}

/// Same collector loop as [`spawn`], with an explicit [`DiscoveryPolicy`].
pub fn spawn_with_discovery(
    target: Value,
    tx: std::sync::mpsc::Sender<AppEvent>,
    stop: Arc<AtomicBool>,
    tick_ms: u32,
    ix: usize,
    discovery: DiscoveryPolicy,
) -> JoinHandle<()> {
    let tick_ms = crate::config::normalize_tick_ms(tick_ms);
    let local_target = is_local_target(&target);
    thread::spawn(move || {
        let scraper = Scraper::new();
        let discovery_enabled = !matches!(discovery, DiscoveryPolicy::Disabled);
        let kind = target
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();
        let (host, port) = target_addr(&target);
        let mut strategy = match kind.as_str() {
            "router" => EngineMode::Router,
            // "server" and any explicit "auto"/unknown start as Single:
            // the plainest llama.cpp reading; Router is detected from a
            // status-bearing payload and self-heals on the first tick.
            _ => EngineMode::Single,
        };
        // Resolved engine adapter (id:d0eff2): sticky while reachable; any
        // failed scrape resets it so a swapped engine re-detects from
        // payload on the next tick — same self-heal law as `strategy`.
        let mut engine: Option<&'static dyn EngineAdapter> = None;
        let mut last_discover_at = Instant::now() - Duration::from_secs(10);
        let mut last_probe_at = Instant::now() - Duration::from_secs(10);
        let mut cached_eps: Vec<DiscoveredEndpoint> = Vec::new();

        while !stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();

            let (mut sample, mut ts) = match strategy {
                EngineMode::Router => match scraper.scrape_router_at(&host, port) {
                    Some((rs, ts)) => (Ok(SampleData::Router(rs)), ts),
                    None => (Err(ScrapeError("Router unreachable".into())), mono_secs()),
                },
                _ => match engine {
                    Some(ad) => match scraper.scrape_engine_at(&host, port, ad) {
                        Some((ss, ts)) => (Ok(SampleData::Server(ss)), ts),
                        None => {
                            engine = None;
                            (Err(ScrapeError("Server unreachable".into())), mono_secs())
                        }
                    },
                    None => match scraper.scrape_server_at(&host, port) {
                        Some((ss, ts)) => {
                            let ad = scraper.resolve_engine(&host, port, &ss);
                            engine = Some(ad);
                            // First sample of a non-native engine is
                            // re-scraped once through the adapter plan so
                            // tick 1 already carries canonical keys/slots.
                            if ad.plan() != crate::net::adapter::ScrapePlan::LLAMA {
                                match scraper.scrape_engine_at(&host, port, ad) {
                                    Some((ss2, ts2)) => (Ok(SampleData::Server(ss2)), ts2),
                                    None => (Ok(SampleData::Server(ss)), ts),
                                }
                            } else {
                                (Ok(SampleData::Server(ss)), ts)
                            }
                        }
                        None => {
                            // No OpenAI models route (pre-OpenAI Ollama, or
                            // a still-booting server): rate-limited detect
                            // probe may resolve an engine from extras alone;
                            // the scrape goes canonical from the NEXT tick.
                            if last_probe_at.elapsed() >= Duration::from_secs(5) {
                                last_probe_at = Instant::now();
                                let probe = scraper.probe_engine(&host, port);
                                let ad = crate::net::adapters::detect(&probe);
                                if ad.id() != "llama.cpp" {
                                    engine = Some(ad);
                                }
                            }
                            (Err(ScrapeError("Server unreachable".into())), mono_secs())
                        }
                    },
                },
            };
            // self-heal: act only on POSITIVE detections (Unknown never
            // moves the strategy — a cold empty listing is not evidence)
            if let Ok(data) = &sample {
                let (models, slots_ok) = match data {
                    SampleData::Router(rs) => (&rs.models, false),
                    SampleData::Server(ss) => (&ss.models, ss.slots.is_some()),
                };
                let seen = classify_models(models, slots_ok);
                if seen != EngineMode::Unknown && seen != strategy {
                    strategy = seen;
                    engine = None;
                    let (res, new_ts) = match seen {
                        EngineMode::Router => match scraper.scrape_router_at(&host, port) {
                            Some((rs, ts)) => (Ok(SampleData::Router(rs)), ts),
                            None => (Err(ScrapeError("Router unreachable".into())), mono_secs()),
                        },
                        _ => match scraper.scrape_server_at(&host, port) {
                            Some((ss, ts)) => {
                                engine = Some(scraper.resolve_engine(&host, port, &ss));
                                (Ok(SampleData::Server(ss)), ts)
                            }
                            None => (Err(ScrapeError("Server unreachable".into())), mono_secs()),
                        },
                    };
                    sample = res;
                    ts = new_ts;
                }
            }

            // Local testing-endpoint auto-follow: ONLY on local targets
            // (never remote HTTP-only targets) when the primary endpoint is
            // unreachable or a router has 0 loaded lanes (e.g. unloaded during
            // an exclusive GPU ABBA test running on an ephemeral port like :8091).
            if discovery_enabled && local_target && primary_needs_discovery(&sample) {
                if last_discover_at.elapsed() >= Duration::from_secs(2) {
                    cached_eps = resolve_discovery_endpoints(&discovery, port);
                    last_discover_at = Instant::now();
                }
                if let Some((disc_rs, disc_ts)) = scrape_discovered_endpoints(&scraper, &cached_eps) {
                    sample = Ok(SampleData::Router(disc_rs));
                    ts = disc_ts;
                }
            } else {
                cached_eps.clear();
            }

            // id:43ac7c: stamp the identity the seam resolved onto the
            // sample for the header badge. Stickiness law: `engine` is
            // Some only while the endpoint keeps answering, and a failed
            // scrape already cleared it — a dead or undecided endpoint
            // delivers no badge, and native llama.cpp never does.
            match &mut sample {
                Ok(SampleData::Server(ss)) => ss.engine_id = engine.and_then(engine_badge),
                Ok(SampleData::Router(rs)) => rs.engine_id = router_badge(&rs.models),
                Err(_) => {}
            }
            let _ = tx.send(AppEvent::Sample(ix, ts, sample));

            let elapsed = t0.elapsed();
            let target_duration = Duration::from_millis(tick_ms as u64);
            let min_duration = Duration::from_millis(200);

            let sleep_time = if elapsed < target_duration {
                let rem = target_duration - elapsed;
                std::cmp::max(rem, min_duration)
            } else {
                min_duration
            };
            // Sleep in 50 ms chunks: a Settings tick change JOINS this
            // thread from the UI loop, and one full uninterruptible sleep
            // would freeze the interface for a whole tick.
            let wake = Instant::now() + sleep_time;
            while !stop.load(Ordering::Relaxed) {
                let rem = wake.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                thread::sleep(std::cmp::min(rem, Duration::from_millis(50)));
            }
        }
    })
}


fn resolve_discovery_endpoints(
    policy: &DiscoveryPolicy,
    primary_port: u16,
) -> Vec<DiscoveredEndpoint> {
    match policy {
        DiscoveryPolicy::Ambient => discover_local_inference_endpoints(&[primary_port]),
        DiscoveryPolicy::Disabled => Vec::new(),
        DiscoveryPolicy::Fixed(eps) => eps
            .iter()
            .filter(|ep| ep.port != primary_port)
            .cloned()
            .collect(),
    }
}

/// True when the primary scrape yielded no live lanes (offline or empty router),
/// making local ephemeral testing-endpoint discovery eligible on local targets.
pub fn primary_needs_discovery(sample: &Result<SampleData, ScrapeError>) -> bool {
    match sample {
        Err(_) => true,
        Ok(SampleData::Router(rs)) => rs.lanes.is_empty(),
        Ok(SampleData::Server(_)) => false,
    }
}

/// Extract a readable lane name from a discovered local server's `/models` JSON,
/// tagging it with `[test :<port>]` so the operator immediately sees an
/// ephemeral testing endpoint is being followed.
pub fn discovered_lane_label(models: &Value, comm: &str, port: u16) -> String {
    let first = models
        .get("data")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let raw = first
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .or_else(|| first.and_then(|m| m.get("model")).and_then(Value::as_str))
        .unwrap_or(comm);
    let base = raw
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .trim_end_matches(".gguf");
    format!("{} [test :{}]", base, port)
}

fn scrape_discovered_endpoints(
    scraper: &Scraper,
    eps: &[DiscoveredEndpoint],
) -> Option<(RouterSample, f64)> {
    if eps.is_empty() {
        return None;
    }
    let mut lanes: HashMap<String, LaneSample> = HashMap::new();
    let mut model_entries: Vec<Value> = Vec::new();
    let mut scraped_at: Option<f64> = None;

    for ep in eps {
        let Some((ss, ts)) = scraper.scrape_server_at(&ep.host, ep.port) else {
            continue;
        };
        scraped_at.get_or_insert(ts);
        let label = discovered_lane_label(&ss.models, &ep.comm, ep.port);
        model_entries.push(serde_json::json!({
            "id": label,
            "status": {
                "value": "loaded",
                "args": ["--port", ep.port.to_string()]
            }
        }));
        lanes.insert(
            label,
            LaneSample {
                slots: ss.slots,
                metrics: ss.metrics,
                health: ss.health,
            },
        );
    }
    if lanes.is_empty() {
        return None;
    }
    Some((
        RouterSample {
            models: serde_json::json!({"data": model_entries}),
            lanes,
            engine_id: None,
        },
        scraped_at.unwrap_or_else(mono_secs),
    ))
}

#[cfg(test)]
mod badge_tests {
    use super::{engine_badge, router_badge};
    use crate::net::adapter::EngineProbe;
    use crate::net::adapters;
    use serde_json::json;
    #[test]
    fn native_or_undecided_engines_earn_no_badge() {
        // An undecided probe resolves to FALLBACK — exactly the native/
        // unknown negative-control law of id:43ac7c.
        let fallback = adapters::detect(&EngineProbe::default());
        assert_eq!(engine_badge(fallback), None);
        assert_eq!(engine_badge(adapters::FALLBACK), None);
    }
    #[test]
    fn named_engine_resolves_to_its_badge() {
        let p = EngineProbe {
            models: Some(json!({"data": [{"id": "m", "owned_by": "vllm"}]})),
            ..Default::default()
        };
        assert_eq!(engine_badge(adapters::detect(&p)), Some("vllm"));
    }
    #[test]
    fn router_badge_only_on_positive_router_signature() {
        let swap = json!({"data": [{"id": "m", "owned_by": "llama-swap",
            "status": {"value": "loaded"}}]});
        assert_eq!(router_badge(&swap), Some("llama-swap"));
        // A status-bearing listing WITHOUT the llama-swap marker stays
        // honest: unknown router shape, no badge.
        let other = json!({"data": [{"id": "m", "status": {"value": "loaded"}}]});
        assert_eq!(router_badge(&other), None);
    }
}
#[cfg(test)]
mod tests {
    use super::target_addr;
    use super::{host_is_self, is_local_target, is_loopback_host};
    use serde_json::json;

    #[test]
    fn addr_reads_base_url_then_host_port() {
        let r = json!({"kind":"router","base_url":"http://10.0.0.2:8085"});
        assert_eq!(target_addr(&r), ("10.0.0.2".into(), 8085));
        let s = json!({"kind":"server","host":"127.0.0.1","port":8080});
        assert_eq!(target_addr(&s), ("127.0.0.1".into(), 8080));
        // auto spelling with base_url only still resolves
        let a = json!({"kind":"auto","base_url":"http://localhost:9931"});
        assert_eq!(target_addr(&a), ("localhost".into(), 9931));
        // nothing sane → the fresh-config default
        assert_eq!(target_addr(&json!({})), ("127.0.0.1".into(), 9931));
    }

    #[test]
    fn loopback_classification_laws() {
        for h in ["localhost", "LOCALHOST", "Localhost", "127.0.0.1", "127.42.0.7", "::1", "[::1]"] {
            assert!(is_loopback_host(h), "{h} must be loopback");
        }
        for h in [
            "10.0.0.2",
            "192.168.1.10",
            "0.0.0.0",
            "::",
            "::ffff:10.0.0.2",
            "bench-laptop",
            "gpu-box.local",
            "not an ip",
            "",
        ] {
            assert!(!is_loopback_host(h), "{h} must be remote");
        }
    }

    #[test]
    fn is_local_target_reads_both_address_spellings() {
        assert!(is_local_target(&json!({"kind":"router","base_url":"http://localhost:8085"})));
        assert!(is_local_target(&json!({"kind":"server","host":"127.0.0.1","port":8080})));
        assert!(is_local_target(&json!({"kind":"server","host":"::1","port":8080})));
        // fresh-config default host is local
        assert!(is_local_target(&json!({})));
        // Unrouted/unresolvable hosts stay remote everywhere. The
        // same-machine LAN-IP case (e.g. 10.0.0.2 viewed ON host-b) is a
        // per-box fact and cannot be pinned portably — it is verified by
        // the live tmux capture gate on host-b, not here.
        assert!(!is_local_target(&json!({"kind":"router","base_url":"http://10.0.0.2:8086"})));
        assert!(!is_local_target(&json!({"kind":"server","host":"gpu-box","port":8086})));
    }

    #[test]
    fn host_is_self_loopback_and_unrouted() {
        // Loopback is self on every machine — no routing decision needed.
        assert!(host_is_self("127.0.0.1"));
        assert!(host_is_self("::1"));
        // TEST-NET-1 and the reserved broadcast range are never routable
        // on a house network or a CI runner: must classify remote, not hang.
        assert!(!host_is_self("192.0.2.1"));
        assert!(!host_is_self("240.0.0.1"));
        // Unresolvable names are remote; the `.invalid` TLD fails fast
        // without a network round trip.
        assert!(!host_is_self("lsmtop-selfcheck-nonexistent.invalid"));
    }

    #[test]
    fn discovery_policy_is_port_scoped_and_can_be_disabled() {
        use super::{resolve_discovery_endpoints, DiscoveryPolicy};
        use crate::net::discover::DiscoveredEndpoint;
        let ep = |port| DiscoveredEndpoint {
            pid: 42,
            comm: "mock".into(),
            host: "127.0.0.1".into(),
            port,
        };
        assert!(resolve_discovery_endpoints(&DiscoveryPolicy::Disabled, 8091).is_empty());
        // Fixed injection still excludes the primary port (same law as Ambient).
        let fixed = DiscoveryPolicy::Fixed(vec![ep(8091), ep(8092)]);
        assert_eq!(resolve_discovery_endpoints(&fixed, 8091), vec![ep(8092)]);
    }

    #[test]
    fn discovery_trigger_and_label_laws() {
        use super::{discovered_lane_label, primary_needs_discovery};
        use crate::app::{SampleData, ScrapeError};
        use crate::net::{LaneSample, RouterSample, ServerSample};
        use std::collections::HashMap;

        // Offline or empty router triggers local testing discovery
        assert!(primary_needs_discovery(&Err(ScrapeError("down".into()))));
        assert!(primary_needs_discovery(&Ok(SampleData::Router(RouterSample {
            models: json!({"data": []}),
            lanes: HashMap::new(),
            engine_id: None,
        }))));
        // Loaded router or active server suppresses discovery (primary owns the screen)
        let mut active_lanes = HashMap::new();
        active_lanes.insert("m".to_string(), LaneSample { slots: None, metrics: None, health: None });
        assert!(!primary_needs_discovery(&Ok(SampleData::Router(RouterSample {
            models: json!({"data": []}),
            lanes: active_lanes,
            engine_id: None,
        }))));
        assert!(!primary_needs_discovery(&Ok(SampleData::Server(ServerSample {
            models: json!({"data": [{"id": "Qwen4-35B-A3B"}]}),
            slots: None,
            metrics: None,
            health: None,
            engine_id: None,
        }))));

        let lbl = discovered_lane_label(
            &json!({"data": [{"id": "/models/model-c.gguf"}]}),
            "unbiased-strata",
            8091,
        );
        assert_eq!(lbl, "model-c [test :8091]");
        // Negative control: empty models falls back to process name
        assert_eq!(
            discovered_lane_label(&json!({}), "unbiased-strata", 8091),
            "unbiased-strata [test :8091]"
        );
    }
}
