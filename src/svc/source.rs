use std::io::{self, BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;

use crate::config::Config;
#[cfg(target_os = "linux")]
use crate::svc::logs::journal_cmd;
use crate::ui::logs::{LogSource, LogState};
use crate::ui::theme::Theme;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogTargetSpec {
    ConfiguredFile { name: String, path: PathBuf },
    SystemdJournal { name: String, unit: String, scope: String },
    OwnedFile { name: String, port: u16, path: PathBuf },
    Unavailable { name: String, reason: String },
}

pub fn expand_tilde_with_home(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

pub fn resolve_log_target(
    target: &Value,
    ix: usize,
    logs_dir: &Path,
    cli_log_file: Option<&Path>,
    is_linux: bool,
    is_local: bool,
) -> LogTargetSpec {
    let name = target
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("target")
        .to_string();
    if let Some(p) = cli_log_file {
        let raw = p.to_string_lossy();
        return LogTargetSpec::ConfiguredFile {
            name,
            path: expand_tilde_with_home(&raw, &Config::home_dir()),
        };
    }
    let cfg_file = target
        .get("log_file")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !cfg_file.is_empty() {
        return LogTargetSpec::ConfiguredFile {
            name,
            path: expand_tilde_with_home(cfg_file, &Config::home_dir()),
        };
    }
    // Remote HTTP targets never attach LOCAL streams (card id:38a1ec):
    // only an explicit --log-file / "log_file" above may tail files.
    if !is_local {
        return LogTargetSpec::Unavailable {
            name,
            reason: "target is remote — journalctl and engine logs live on that machine, not here — pass --log-file or set \"log_file\" to tail a local copy (HTTP-only mode active)"
                .to_string(),
        };
    }
    let unit = target
        .get("unit")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let scope = target
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("system")
        .to_string();
    if !unit.is_empty() {
        if is_linux {
            return LogTargetSpec::SystemdJournal { name, unit, scope };
        }
        return LogTargetSpec::Unavailable {
            name,
            reason: "systemd journal is Linux-only — pass --log-file or set \"log_file\" on this target (HTTP-only mode active)"
                .to_string(),
        };
    }
    let port = target.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
    let path = logs_dir.join(format!("svc-{ix}.log"));
    if path.exists() || is_linux {
        LogTargetSpec::OwnedFile { name, port, path }
    } else {
        LogTargetSpec::Unavailable {
            name,
            reason: "HTTP-only mode — pass --log-file <path> or set \"log_file\" to tail engine logs"
                .to_string(),
        }
    }
}

pub struct LogStream {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
    handles: Vec<JoinHandle<()>>,
}

impl LogStream {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for LogStream {
    fn drop(&mut self) {
        self.stop();
        for h in self.handles.drain(..) {
            let _ = h;
        }
    }
}

/// Tail newly appended bytes from `path` (initial tail is loaded by `LogState`).
pub fn follow_file<E: Send + 'static>(
    path: PathBuf,
    tx: Sender<E>,
    stop: Arc<AtomicBool>,
    map: Box<dyn Fn(String) -> E + Send>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader: Option<io::BufReader<std::fs::File>> = None;
        while !stop.load(Ordering::Relaxed) {
            if reader.is_none() {
                match std::fs::File::open(&path) {
                    Ok(f) => {
                        let mut r = io::BufReader::new(f);
                        let _ = r.seek(SeekFrom::End(0));
                        reader = Some(r);
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
            }
            let r = reader.as_mut().unwrap();
            let mut line = String::new();
            match r.read_line(&mut line) {
                Ok(1..) => {
                    if tx.send(map(line.trim_end().to_string())).is_err() {
                        break;
                    }
                }
                Ok(0) => thread::sleep(Duration::from_millis(250)),
                Err(_) => {
                    reader = None;
                    thread::sleep(Duration::from_millis(500));
                }
            }
        }
    })
}

pub fn attach_log_stream<E: Send + 'static>(
    spec: LogTargetSpec,
    theme: &Theme,
    banner: Option<&str>,
    tx: Sender<E>,
    map: Arc<dyn Fn(String) -> E + Send + Sync>,
) -> (LogState, Option<LogStream>) {
    match spec {
        LogTargetSpec::ConfiguredFile { name, path } => {
            let ls = LogState::new_themed(
                LogSource::OwnedFile {
                    name,
                    port: 0,
                    path: path.clone(),
                },
                theme,
            );
            let stop = Arc::new(AtomicBool::new(false));
            let m = map.clone();
            let h = follow_file(path, tx, stop.clone(), Box::new(move |l| m(l)));
            (
                ls,
                Some(LogStream {
                    stop,
                    child: None,
                    handles: vec![h],
                }),
            )
        }
        LogTargetSpec::OwnedFile { name, port, path } => {
            let ls = LogState::new_themed(
                LogSource::OwnedFile {
                    name,
                    port,
                    path: path.clone(),
                },
                theme,
            );
            let stop = Arc::new(AtomicBool::new(false));
            let m = map.clone();
            let h = follow_file(path, tx, stop.clone(), Box::new(move |l| m(l)));
            (
                ls,
                Some(LogStream {
                    stop,
                    child: None,
                    handles: vec![h],
                }),
            )
        }
        LogTargetSpec::SystemdJournal { name, unit, scope } => {
            let mut ls = LogState::new_themed(
                LogSource::Journal {
                    name,
                    unit: unit.clone(),
                    scope: scope.clone(),
                },
                theme,
            );
            if let Some(b) = banner {
                ls.push_plain_themed(b, theme);
            }
            #[cfg(target_os = "linux")]
            {
                use std::process::{Command, Stdio};
                let argv = journal_cmd(&unit, &scope);
                match Command::new(&argv[0])
                    .args(&argv[1..])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                {
                    Ok(mut child) => {
                        let stop = Arc::new(AtomicBool::new(false));
                        let mut handles = Vec::new();
                        let so = child.stdout.take();
                        let se = child.stderr.take();
                        if let Some(e) = se {
                            let etx = tx.clone();
                            let em = map.clone();
                            handles.push(thread::spawn(move || {
                                for l in io::BufReader::new(e).lines().map_while(Result::ok) {
                                    let _ = etx.send(em(l));
                                }
                            }));
                        }
                        let om = map;
                        handles.push(thread::spawn(move || {
                            if let Some(o) = so {
                                for l in io::BufReader::new(o).lines().map_while(Result::ok) {
                                    if tx.send(om(l)).is_err() {
                                        break;
                                    }
                                }
                            }
                        }));
                        (
                            ls,
                            Some(LogStream {
                                stop,
                                child: Some(child),
                                handles,
                            }),
                        )
                    }
                    Err(e) => {
                        ls.push_plain(&format!("journalctl not available on this host ({e})"));
                        (ls, None)
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (tx, map, unit, scope);
                ls.push_plain_themed(
                    "journalctl is Linux-only — pass --log-file <path> to tail logs",
                    theme,
                );
                (ls, None)
            }
        }
        LogTargetSpec::Unavailable { name, reason } => {
            let mut ls = LogState::new_themed(
                LogSource::Journal {
                    name,
                    unit: String::new(),
                    scope: String::new(),
                },
                theme,
            );
            ls.push_plain_themed(&reason, theme);
            (ls, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_log_target_matrix() {
        let tmp = tempfile::tempdir().unwrap();
        let logs_dir = tmp.path();
        let cli = Path::new("/tmp/cli.log");

        let t_unit = json!({"name": "r1", "unit": "llama-server.service", "log_file": "/other.log"});
        assert_eq!(
            resolve_log_target(&t_unit, 0, logs_dir, Some(cli), true, true),
            LogTargetSpec::ConfiguredFile {
                name: "r1".into(),
                path: cli.to_path_buf(),
            }
        );

        let t_cfg = json!({"name": "r2", "unit": "llama-server.service", "log_file": "~/logs/srv.log"});
        assert_eq!(
            resolve_log_target(&t_cfg, 0, logs_dir, None, false, true),
            LogTargetSpec::ConfiguredFile {
                name: "r2".into(),
                path: Config::home_dir().join("logs").join("srv.log"),
            }
        );

        let t_sys = json!({"name": "r3", "unit": "llama-server.service", "scope": "user"});
        assert_eq!(
            resolve_log_target(&t_sys, 0, logs_dir, None, true, true),
            LogTargetSpec::SystemdJournal {
                name: "r3".into(),
                unit: "llama-server.service".into(),
                scope: "user".into(),
            }
        );
        match resolve_log_target(&t_sys, 0, logs_dir, None, false, true) {
            LogTargetSpec::Unavailable { name, reason } => {
                assert_eq!(name, "r3");
                assert!(reason.contains("--log-file"));
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }

        let t_plain = json!({"name": "r4", "port": 8085});
        assert!(matches!(
            resolve_log_target(&t_plain, 0, logs_dir, None, false, true),
            LogTargetSpec::Unavailable { .. }
        ));

        let svc0 = logs_dir.join("svc-0.log");
        std::fs::write(&svc0, "hi\n").unwrap();
        assert_eq!(
            resolve_log_target(&t_plain, 0, logs_dir, None, false, true),
            LogTargetSpec::OwnedFile {
                name: "r4".into(),
                port: 8085,
                path: svc0,
            }
        );
    }

    #[test]
    fn remote_targets_never_attach_local_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let logs_dir = tmp.path();
        // Even on Linux with a unit and a stale svc log present, a remote
        // target resolves to Unavailable — no journalctl fork, no tail.
        std::fs::write(logs_dir.join("svc-1.log"), "stale\n").unwrap();
        let t_remote = json!({"name": "rr", "host": "10.0.0.9", "unit": "llama-server.service"});
        match resolve_log_target(&t_remote, 1, logs_dir, None, true, false) {
            LogTargetSpec::Unavailable { name, reason } => {
                assert_eq!(name, "rr");
                assert!(reason.contains("remote"));
                assert!(reason.contains("--log-file"));
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
        let t_plain = json!({"name": "rp", "base_url": "http://gpu-box:8085"});
        assert!(matches!(
            resolve_log_target(&t_plain, 1, logs_dir, None, true, false),
            LogTargetSpec::Unavailable { .. }
        ));
        // The explicit local file paths still win over remoteness.
        let cli = Path::new("/tmp/cli.log");
        assert_eq!(
            resolve_log_target(&t_remote, 1, logs_dir, Some(cli), true, false),
            LogTargetSpec::ConfiguredFile {
                name: "rr".into(),
                path: cli.to_path_buf(),
            }
        );
    }

    #[test]
    fn log_stream_drop_stops_follower() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test.log");
        std::fs::write(&path, "hello\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel::<String>();
        let (_ls, stream) = attach_log_stream(
            LogTargetSpec::ConfiguredFile {
                name: "t".into(),
                path,
            },
            &Theme::console(),
            None,
            tx,
            Arc::new(|s| s),
        );
        let mut stream = stream.unwrap();
        let flag = stream.stop.clone();
        assert!(!flag.load(Ordering::Relaxed));
        stream.stop();
        assert!(flag.load(Ordering::Relaxed));
    }
}
