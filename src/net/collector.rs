use crate::app::{AppEvent, EngineMode, SampleData, ScrapeError};
use crate::net::{classify_models, mono_secs, Scraper};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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
/// v4-mapped form). Remote LAN IPs and hostnames are NOT local — they
/// must never attach local probes (GPU/MEM sysfs, journalctl, systemctl).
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
/// True when the target's HTTP address is on THIS machine (default host
/// `127.0.0.1` included). Remote targets run HTTP-only.
pub fn is_local_target(t: &Value) -> bool {
    is_loopback_host(&target_addr(t).0)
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
    let tick_ms = crate::config::normalize_tick_ms(tick_ms);
    thread::spawn(move || {
        let scraper = Scraper::new();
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

        while !stop.load(Ordering::Relaxed) {
            let t0 = Instant::now();

            let (mut sample, mut ts) = match strategy {
                EngineMode::Router => match scraper.scrape_router_at(&host, port) {
                    Some((rs, ts)) => (Ok(SampleData::Router(rs)), ts),
                    None => (Err(ScrapeError("Router unreachable".into())), mono_secs()),
                },
                _ => match scraper.scrape_server_at(&host, port) {
                    Some((ss, ts)) => (Ok(SampleData::Server(ss)), ts),
                    None => (Err(ScrapeError("Server unreachable".into())), mono_secs()),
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
                    let (res, new_ts) = match seen {
                        EngineMode::Router => match scraper.scrape_router_at(&host, port) {
                            Some((rs, ts)) => (Ok(SampleData::Router(rs)), ts),
                            None => (Err(ScrapeError("Router unreachable".into())), mono_secs()),
                        },
                        _ => match scraper.scrape_server_at(&host, port) {
                            Some((ss, ts)) => (Ok(SampleData::Server(ss)), ts),
                            None => (Err(ScrapeError("Server unreachable".into())), mono_secs()),
                        },
                    };
                    sample = res;
                    ts = new_ts;
                }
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

#[cfg(test)]
mod tests {
    use super::target_addr;
    use super::{is_local_target, is_loopback_host};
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
        assert!(!is_local_target(&json!({"kind":"router","base_url":"http://10.0.0.2:8086"})));
        assert!(!is_local_target(&json!({"kind":"server","host":"gpu-box","port":8086})));
    }
}
