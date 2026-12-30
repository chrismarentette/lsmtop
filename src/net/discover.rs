//! Passive local inference endpoint discovery via Linux `/proc`.
//!
//! When a configured local router/service is unloaded or stopped during an
//! exclusive GPU test window (e.g. an ephemeral `unbiased-strata` on `:8091`
//! or `basalt` on `:8086`), `lsmtop` discovers listening local inference
//! processes without spawning subprocesses and follows them automatically until
//! the primary target returns.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredEndpoint {
    pub pid: u32,
    pub comm: String,
    pub host: String,
    pub port: u16,
}

/// True when a process name / cmdline belongs to a local LLM inference server
/// that speaks `/models`, `/slots`, and `/metrics`. Excludes routers
/// (`llama-swap`) so fallback never loops back onto an unloaded router.
pub fn is_inference_process(comm: &str, cmdline: &str) -> bool {
    let c = comm.trim().to_ascii_lowercase();
    if matches!(
        c.as_str(),
        "unbiased-strata"
            | "strata"
            | "strata-q4"
            | "strata-ik2"
            | "strata-poly"
            | "strata-nemochonk"
            | "strata-dsv41"
            | "strata-hy4flash"
            | "llama-server"
            | "basalt"
    ) {
        return true;
    }
    // Wrapper launchers (e.g. uv / interpreter running basalt serve)
    let cl = cmdline.to_ascii_lowercase();
    if (cl.contains("/basalt ") || cl.contains("basalt.serve") || cl.contains("basalt_config"))
        && (cl.contains("serve") || cl.contains("--port") || cl.contains("basalt_config"))
    {
        return true;
    }
    false
}

/// Parse `/proc/net/tcp` or `/proc/net/tcp6` lines for sockets in `LISTEN`
/// state (`0A`), returning `(inode, bind_host, port)`.
pub fn parse_proc_net_tcp_listeners(content: &str, is_v6: bool) -> Vec<(u64, String, u16)> {
    let mut out = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        // State 0A == TCP_LISTEN
        if cols[3] != "0A" {
            continue;
        }
        let Some((ip_hex, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        if port < 1024 {
            continue;
        }
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        if inode == 0 {
            continue;
        }
        let host = decode_proc_ip(ip_hex, is_v6);
        out.push((inode, host, port));
    }
    out
}

fn decode_proc_ip(ip_hex: &str, is_v6: bool) -> String {
    if !is_v6 && ip_hex.len() == 8 {
        if let Ok(raw) = u32::from_str_radix(ip_hex, 16) {
            let b = raw.to_le_bytes();
            if b == [0, 0, 0, 0] || b[0] == 127 {
                return "127.0.0.1".to_string();
            }
            return format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]);
        }
    }
    "127.0.0.1".to_string()
}

/// Discover live local inference servers listening on ports not in `exclude_ports`.
/// Pure `/proc` scan on Linux; returns empty on non-Linux targets.
#[cfg(target_os = "linux")]
pub fn discover_local_inference_endpoints(exclude_ports: &[u16]) -> Vec<DiscoveredEndpoint> {
    use std::collections::{HashMap, HashSet};
    use std::fs;

    let mut inode_map: HashMap<u64, (String, u16)> = HashMap::new();
    for (path, is_v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        if let Ok(text) = fs::read_to_string(path) {
            for (inode, host, port) in parse_proc_net_tcp_listeners(&text, is_v6) {
                if !exclude_ports.contains(&port) {
                    inode_map.entry(inode).or_insert((host, port));
                }
            }
        }
    }
    if inode_map.is_empty() {
        return Vec::new();
    }

    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut seen_ports: HashSet<u16> = HashSet::new();

    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(pid_str) = fname.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let pdir = entry.path();
        let comm = match fs::read_to_string(pdir.join("comm")) {
            Ok(s) => s.trim().to_string(),
            Err(_) => continue,
        };
        let cmdline = fs::read(pdir.join("cmdline"))
            .map(|bytes| {
                bytes
                    .into_iter()
                    .map(|b| if b == 0 { b' ' } else { b })
                    .collect::<Vec<u8>>()
            })
            .ok()
            .and_then(|v| String::from_utf8(v).ok())
            .unwrap_or_default();
        if !is_inference_process(&comm, &cmdline) {
            continue;
        }
        let Ok(fds) = fs::read_dir(pdir.join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(link) = fs::read_link(fd.path()) else {
                continue;
            };
            let Some(ls) = link.to_str() else {
                continue;
            };
            let Some(rest) = ls.strip_prefix("socket:[") else {
                continue;
            };
            let Some(ino_str) = rest.strip_suffix(']') else {
                continue;
            };
            let Ok(inode) = ino_str.parse::<u64>() else {
                continue;
            };
            if let Some((host, port)) = inode_map.get(&inode) {
                if seen_ports.insert(*port) {
                    found.push(DiscoveredEndpoint {
                        pid,
                        comm: comm.clone(),
                        host: host.clone(),
                        port: *port,
                    });
                }
            }
        }
    }

    found.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.pid.cmp(&b.pid)));
    found
}

#[cfg(not(target_os = "linux"))]
pub fn discover_local_inference_endpoints(_exclude_ports: &[u16]) -> Vec<DiscoveredEndpoint> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{is_inference_process, parse_proc_net_tcp_listeners};

    #[test]
    fn parses_listen_sockets_and_skips_established_and_privileged() {
        let sample = concat!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
",
            "   0: 0100007F:1F9B 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 998877 1 0 100 0 0 10 0
",
            "   1: 00000000:1F96 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 112233 1 0 100 0 0 10 0
",
            "   2: 02002A0A:1F95 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 445566 1 0 100 0 0 10 0
",
            "   3: 0100007F:1F9B 0100007F:C001 01 00000000:00000000 00:00000000 00000000  1000        0 777777 1 0 100 0 0 10 0
",
            "   4: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 888888 1 0 100 0 0 10 0
",
        );
        let got = parse_proc_net_tcp_listeners(sample, false);
        assert_eq!(
            got,
            vec![
                (998877, "127.0.0.1".to_string(), 8091),
                (112233, "127.0.0.1".to_string(), 8086),
                (445566, "10.0.0.2".to_string(), 8085),
            ]
        );
    }

    #[test]
    fn inference_process_filter_matches_engines_and_rejects_routers_or_daemons() {
        assert!(is_inference_process("unbiased-strata", ""));
        assert!(is_inference_process("llama-server", ""));
        assert!(is_inference_process("basalt", ""));
        assert!(is_inference_process("strata-q4", ""));
        assert!(is_inference_process("strata-nemochonk", ""));
        assert!(is_inference_process("strata-dsv41", ""));
        assert!(is_inference_process("strata-hy4flash", ""));
        assert!(is_inference_process("uv", "/usr/bin/uv run /opt/basalt serve --config basalt_config.json"));
        assert!(!is_inference_process("llama-swap", "llama-swap --listen :8086"));
        assert!(!is_inference_process("sshd", "sshd -D"));
        assert!(!is_inference_process("caddy", "caddy run"));
    }
}
