//! lsmtop — top-style live monitor for llama.cpp / llama-swap (Rust).
//! Metrics-first by doctrine: throughput, KV, cache, GPU, journal. Server
//! lifecycle (start/stop/HUP) and model downloads are separate tools with
//! separate UIs — one tool does one thing, and this one measures.
use std::collections::HashMap;
use std::env;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode,
        MouseButton, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Terminal,
};

use lsmtop::app::{Action, App, AppEvent, EngineMode, SampleData, Screen, SetKey};
use lsmtop::config::{tick_step_from, Config};
use lsmtop::net::collector;
use lsmtop::paint::glyphs::{Chars, Fill};
use lsmtop::paint::modes::Mode;
use lsmtop::paint::ramps::Ramp;
use lsmtop::sampling::Sampler;
use lsmtop::graph_avg::GraphAvg;
use lsmtop::svc::source::{attach_log_stream, resolve_log_target, LogStream};
use lsmtop::svc::{poll_unit_status, UnitInfo};
use lsmtop::ui::dashboard::{Part,
    dash_avail_h, fmt_clk, graph_layout, graphs_min, hw_strip_h, journal_pane_h, metrics_strip,
    ring_stats, sections_rects, strip_layout, strip_text, temp_frac, DashRow, DashboardWidget,
    GraphKind, HwStrip, JournalPane, Legend, PaneSize, Section, StripTok,
};
use lsmtop::ui::graph_widget::GraphOpts;
use lsmtop::ui::logs::{LogState, LogsWidget};
use lsmtop::ui::opts::OptsState;
use lsmtop::ui::strip::{self, FootTok};
use lsmtop::ui::style;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// monotonic-ish ms clock for the key-repeat gate (tests inject their own)
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}



fn graph_opts_from(o: &OptsState) -> GraphOpts {
    let fill = match o.value("fill").as_str() {
        "bar" | "vert" => Some(Fill::Bar),
        "area" | "horiz" => Some(Fill::Area),
        _ => None,
    };
    GraphOpts {
        squish: o.value("timebase") == "squish",
        chars: match o.value("chars").as_str() {
            "block" => Chars::Block(fill),
            "line" => Chars::Line(fill),
            _ => Chars::Braille(fill),
        },
        colors: Mode::from_name(&o.value("colors")),
        ramp: Ramp::from_name(&o.value("ramp")),
    }
}

// ───────────────────────── headless fixture mode ─────────────────────────
// REAL fixture JSON → Sampler → dashboard text on stdout. M9's paint-parity
// hook; no network, no raw mode, exit 0.

fn read_ndecoded(nt: &serde_json::Value) -> Option<&serde_json::Value> {
    // llama.cpp quirk (measured 2026-11-10): next_token serializes as a
    // single-element ARRAY; n_decoded is the running decode total.
    let one = nt.as_array().and_then(|a| a.first()).unwrap_or(nt);
    one.get("n_decoded")
}

fn headless_fixture(dir: &str) -> io::Result<()> {
    let base = std::path::Path::new(dir);
    let models_str = std::fs::read_to_string(base.join("models.json")).unwrap_or_default();
    let slots_str = std::fs::read_to_string(base.join("slots.json")).unwrap_or_default();
    let metrics_str = std::fs::read_to_string(base.join("metrics.prom")).unwrap_or_default();
    let models: serde_json::Value =
        serde_json::from_str(&models_str).unwrap_or_else(|_| serde_json::json!({"data": []}));
    let slots: serde_json::Value =
        serde_json::from_str(&slots_str).unwrap_or_else(|_| serde_json::json!([]));
    let metrics = lsmtop::net::prom::parse_prom(&metrics_str);

    let mut lanes = HashMap::new();
    for (_m, port) in lsmtop::net::child_ports(&models) {
        lanes.insert(
            port.to_string(),
            lsmtop::net::LaneSample {
                slots: Some(slots.clone()),
                metrics: Some(metrics.clone()),
                health: None,
            },
        );
    }
    let sample = SampleData::Router(lsmtop::net::RouterSample {
        models: models.clone(),
        lanes,
        engine_id: None,
    });

    let mut sampler = Sampler::new();
    sampler.ingest(1000.0, &sample);
    sampler.ingest(1001.0, &sample);
    sampler.gpu_busy = lsmtop::gpu::gpu_busy_percent().map(|v| v as f64);
    sampler.gpu_clk = lsmtop::gpu::gpu_clock_mhz();
    sampler.gpu_pwr = lsmtop::gpu::gpu_power_w();
    // C2 (id:9893f8): the headless capture is a LOCAL capture — ride the
    // same hardware snapshot the live shell sandwiches into the strip.
    sampler.gpu_hw = Some(lsmtop::gpu::active_provider().sample_tick(true, false, 256.0));
    let (mem_used, mem_total) = lsmtop::gpu::sysinfo_mem();
    sampler.ram_percent = Some(if mem_total > 0.0 { mem_used / mem_total * 100.0 } else { 0.0 });

    let cfg = Config::load(None::<String>).map_err(|e| io::Error::other(e.to_string()))?;
    let opts_state = OptsState::from_config(&cfg);
    let gopts = graph_opts_from(&opts_state);

    let (rows_dash, _loaded_n, _total_n) = build_table_rows(Some(&models), &sampler.rows, true, None, &mut Vec::new(), sampler.focus.as_deref());
    let vis = [
        opts_state.value("gen_graph") == "on",
        opts_state.value("prompt_graph") == "on",
        opts_state.value("kv_graph") == "on",
        opts_state.value("gpu_graph") == "on",
    ];
    let sizes = {
        let mv = cfg.metrics();
        [
            PaneSize::from_mode(&mv.gen_size),
            PaneSize::from_mode(&mv.prompt_size),
            PaneSize::from_mode(&mv.kv_size),
            PaneSize::from_mode(&mv.gpu_size),
        ]
    };
    let strip_toks = metrics_strip();
    let stext = strip_text(&strip_toks);
    // headless fixture: mirror the ingest ticks so the legend avg shows
    // a fresh per-generation-tracker value instead of a windowed ring mean
    // (M9 paint-parity interior check; fixture has no journal, so the tick
    // is marked in_generation = true).
    let mut fixture_tracker = GraphAvg::new();
    fixture_tracker.tick(
        sampler.gen.last_value().unwrap_or(0.0),
        sampler.prompt.last_value().unwrap_or(0.0),
        true,
        1.0,
    );
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|f| {
        let gen_avg = fixture_tracker.gen_avg(1.0);
        let prompt_avg = fixture_tracker.prompt_avg(1.0);
        let s = &mut sampler;
        let w = DashboardWidget {
            seam: None,
            hotkeys: &stext,
            hotkey_toks: &strip_toks,
            opts: gopts.clone(),
            tick: s.polls,
            tick_ms: 2000, // fixture: reference cadence
            gen: &s.gen,
            gen_leaky: &mut s.gen_leaky,
            gen_legend: legend("GEN t/s", avg_max(&s.gen, gen_avg)),
            prompt: &s.prompt,
            prompt_leaky: &mut s.prompt_leaky,
            prompt_legend: legend("PROMPT t/s", avg_max(&s.prompt, prompt_avg)),
            kv: &s.kv,
            kv_legend: legend("KV\u{2248} %", Vec::new()),
            kv_multi: None,
            apu: &s.apu,
                apu_legend: legend(
                                        apu_title(),
                    // fixture offline: no live electrical number
                    Vec::new(),
                ),
            // offline fixture: no DRAM sample exists to overlay
            apu_mem: None,
            // headless capture is always a local capture (C2 strip law);
            // maintainer 2026-12-15: density follows the GPU graph visibility
            hw_strip: Some(local_hw_strip(s.gpu_hw.as_ref(), vis[3], s.gpu_mem_gbs)),
            section_order: Section::DEFAULT_ORDER,
            graph_order: GraphKind::DEFAULT_ORDER,
            journal_dim: false,
            vis,
            sizes,
            graph_scroll: 0,
            show_lanes: true,
            journal: None,
            journal_h: 0,
            rows: rows_dash.clone(),
            scale: lsmtop::ui::dashboard::ScalePos::Right,
        };
        f.render_widget(w, f.area());
    })?;
    let buf = terminal.backend().buffer().clone();
    for y in 0..buf.area().height {
        let line: String = (0..buf.area().width)
            .map(|x| {
                buf.cell((x, y))
                    .map(|c| c.symbol().chars().next().unwrap_or(' '))
                    .unwrap_or(' ')
            })
            .collect();
        println!("{}", line.trim_end());
    }
    Ok(())
}

// ───────────────────────── runtime state ─────────────────────────

/// One target's whole view-state. Every collector feeds ONLY its own index
/// and the dashboard paints the ACTIVE one (target_ix, cycled with `t`):
/// one server's outage rails ITS curves, never another server's. The R8
/// lane-alive ghost memory lives here too — ghosts belong to the box (the
/// server) that saw the lane, not to the app.
struct TState {
    sampler: Sampler,
    avg: GraphAvg,
    last_models: Option<serde_json::Value>,
    /// R8 lane-alive: ids that have been loaded/swapping since start —
    /// they keep a ghost row after unload so the LANES box never resizes
    /// (maintainer 2026-11-10). Cleared only when a dead server empties the bar.
    lane_alive: Vec<String>,
    last_sample_err: Option<String>,
    /// what the endpoint ANSWERED as (payload-classified, never the
    /// config label) — the banner reads it for unit-less targets
    mode: EngineMode,
    /// id:43ac7c: engine-identity badge from the collector's seam
    /// resolution — the header prints it verbatim (None = no badge).
    engine_id: Option<&'static str>,
}

impl TState {
    fn new() -> Self {
        Self {
            sampler: Sampler::new(),
            avg: GraphAvg::new(),
            last_models: None,
            lane_alive: Vec::new(),
            last_sample_err: None,
            mode: EngineMode::Unknown,
            engine_id: None,
        }
    }
}

struct Rt {
    config: Config,
    config_path: std::path::PathBuf,
    stack: Vec<Screen>,
    target_ix: usize,
    /// one TState per config target, index-aligned with the collectors
    states: Vec<TState>,
    opts: OptsState,
    /// B2: graphs pane scroll offset when squeezed; the draw snapshots
    /// (window rect, max_scroll) so wheel events can scroll the pane.
    graph_scroll: u16,
    graphs_win: Option<(ratatui::layout::Rect, u16)>,
    /// B4: journal lower pane state (its own tail LogState + child)
    jpane: Option<LogState>,
    jpane_stream: Option<LogStream>,
    jpane_mode: String,
    jpane_target: Option<usize>,
    jpane_win: Option<ratatui::layout::Rect>,
    /// Per-target journal truth (L5 law, maintainer 2026-12-11): keyed by target_ix.
    /// A single global slot let one server's last writer overwrite every row's
    /// TOTAL — and an End-less release froze cells forever after a killed run.
    /// Rows render ONLY the focused target's entry; background targets fall
    /// back to live-slot totals, never another stream's numbers.
    jtots: HashMap<usize, lsmtop::sampling::JournalTotal>,
    /// Consecutive "engine says nothing busy" ticks per target — with
    /// `slots_report_processing`, evicts stale live claims (STALE_JOURNAL_TICKS).
    jt_idle_ticks: HashMap<usize, i64>,
    logs: Option<LogState>,
    log_stream: Option<LogStream>,
    cli_log_file: Option<std::path::PathBuf>,
    collector: Vec<(JoinHandle<()>, Arc<AtomicBool>)>,
    /// tier the journal was on before J switched it off (restore target)
    journal_last: String,
    /// lanes size before L switched it off: "on" | "all" (restore target)
    lanes_last: String,
    unit_infos: HashMap<usize, Result<UnitInfo, String>>,
    units_polled: Instant,
    setst: Option<SetFocus>,
    /// hold-to-repeat gate for the Settings tick [ + ] / [ - ] keys
    step_gate: Option<StepGate>,
    /// interactive rects recorded by the LAST render (mouse hit map)
    hit: Vec<(Rect, Hit)>,
    dirty: bool,
}

impl Rt {
    /// the ACTIVE target's view (never empty: init guarantees >= 1)
    fn ts(&self) -> &TState {
        &self.states[self.target_ix.min(self.states.len() - 1)]
    }
    fn ts_mut(&mut self) -> &mut TState {
        let i = self.target_ix.min(self.states.len() - 1);
        &mut self.states[i]
    }
    fn target(&self) -> serde_json::Value {
        self.config.targets().into_iter().nth(self.target_ix).unwrap_or_else(|| {
            serde_json::json!({"kind": "router", "name": "none", "base_url": "http://127.0.0.1:8085"})
        })
    }
    fn top(&self) -> Screen {
        *self.stack.last().unwrap_or(&Screen::Metrics)
    }
    /// R5: action-feedback toast eliminated by request — results live in
    /// the state the action changed (rows, chips, tick value). Call sites
    /// keep their intent readable; nothing renders this.
    fn say(&mut self, _msg: impl Into<String>) {}
}

/// collector::spawn's flag: `true` = STOP (its loop is `while !stop`).
/// The cadence comes from the config Tick rate — one scrape per tick.
fn spawn_collector(
    target: serde_json::Value,
    tx: Sender<AppEvent>,
    tick_ms: u32,
    ix: usize,
) -> (JoinHandle<()>, Arc<AtomicBool>) {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = collector::spawn(target, tx, stop.clone(), tick_ms, ix);
    (handle, stop)
}

/// One collector PER config target; samples carry the index so the UI
/// routes each into ITS OWN TState (multi-server law, 2026-11-10).
fn spawn_all(rt: &mut Rt, tx: &Sender<AppEvent>) {
    let tick = rt.config.tick_ms();
    rt.collector = rt
        .config
        .targets()
        .into_iter()
        .enumerate()
        .map(|(ix, t)| spawn_collector(t, tx.clone(), tick, ix))
        .collect();
}

/// Restart every collector at the CURRENT config tick (Settings ▸ Tick
/// rate is live: the cadence changes the moment the value does).
fn respawn_collector(rt: &mut Rt, tx: &Sender<AppEvent>) {
    for (h, s) in rt.collector.drain(..) {
        s.store(true, Ordering::Relaxed);
        let _ = h.join();
    }
    spawn_all(rt, tx);
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    // -h/--help, -V/--version, unknown-argument rejection (GNU/clap rules).
    if let lsmtop::cli::Decision::Print { stream, text, code } = lsmtop::cli::preflight(&args) {
        use lsmtop::cli::Stream;
        match stream {
            Stream::Out => println!("{text}"),
            Stream::Err => eprintln!("{text}"),
        }
        std::process::exit(code);
    }
    if args.iter().any(|a| a == "--probe-gpu") {
        match lsmtop::gpu::gpu_busy_percent() {
            Some(b) => println!("GPU Busy: {}%", b),
            None => println!("no GPU"),
        }
        if let Some((used, total)) = lsmtop::gpu::amd_gtt_gib_from(None) {
            println!("GTT: {:.1} / {:.1} GiB", used, total);
        }
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--headless") {
        let secs: f64 = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(60.0);
        let dump = args
            .iter()
            .position(|a| a == "--dump")
            .and_then(|i| args.get(i + 1))
            .cloned();
        let tname = args
            .iter()
            .position(|a| a == "--target")
            .and_then(|i| args.get(i + 1))
            .cloned();
        return headless(secs, dump.as_deref(), tname.as_deref());
    }
    if let Some(pos) = args.iter().position(|a| a == "--fixture") {
        let dir = args.get(pos + 1).cloned().unwrap_or_else(|| "tests/fixtures".into());
        return headless_fixture(&dir);
    }
    let cli_log_file = args
        .iter()
        .position(|a| a == "--log-file")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);

    let config_path = Config::default_path();
    let config = Config::load(Some(config_path.clone())).map_err(|e| io::Error::other(e.to_string()))?;
    let opts = OptsState::from_config(&config);
    // one view-state per configured target (multi-server, 2026-11-10)
    let n_targets = config.targets().len().max(1);
    let mut rt = Rt {
        config,
        config_path: config_path.clone(),
        stack: vec![Screen::Metrics],
        target_ix: 0,
        states: (0..n_targets).map(|_| TState::new()).collect(),
        opts,
        graph_scroll: 0,
        graphs_win: None,
        jpane: None,
        jpane_stream: None,
        jpane_mode: "off".to_string(),
        jpane_target: None,
        jpane_win: None,
        jtots: HashMap::new(),
        jt_idle_ticks: HashMap::new(),
        logs: None,
        log_stream: None,
        cli_log_file,
        collector: Vec::new(),
        journal_last: String::new(),
        lanes_last: String::from("on"),
        unit_infos: HashMap::new(),
        units_polled: Instant::now(),
        dirty: true,
        setst: None,
        step_gate: None,
        hit: Vec::new(),
    };

    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    // must not feel dead to
    // the pointer (maintainer: "Mouse support was previously integral")
    execute!(out, EnableMouseCapture)?;
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture);
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        original_hook(info);
    }));

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    let (tx, rx) = mpsc::channel::<AppEvent>();
    apply_jpane_mode(&mut rt, &tx); // B4: journal pane per config (no-op when off)
    let key_tx = tx.clone();
    let key_stop = Arc::new(AtomicBool::new(false)); // true = stop
    {
        let stop = key_stop.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if event::poll(Duration::from_millis(100)).unwrap_or(false) {
                    match event::read() {
                        Ok(Event::Key(k)) if lsmtop::input::should_handle_key_kind(k.kind) => {
                            if key_tx.send(AppEvent::Key(k)).is_err() { break; }
                        }
                        Ok(Event::Key(_)) => {}
                        Ok(Event::Mouse(m)) if key_tx.send(AppEvent::Mouse(m)).is_err() => break,
                        Ok(Event::Mouse(_)) => {}
                        _ => {}
                    }
                }
            }
        });
    }

    spawn_all(&mut rt, &tx);

    loop {
        if rt.dirty {
            terminal.draw(|f| render(&mut rt, f))?;
            rt.dirty = false;
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(AppEvent::Key(key)) => {
                if lsmtop::input::is_quit_chord(key.code, key.modifiers) {
                    break;
                }
                                // one key law everywhere — law + tests live in src/input.rs
                let code = lsmtop::input::normalize_key(key.code, key.modifiers);
                if !graph_hotkey(&mut rt, code) {
                    let action = App::handle_key(&rt.top(), code);
                    if !handle_action(&mut rt, action, &tx) {
                        break;
                    }
                }
                rt.dirty = true;
            }
            Ok(AppEvent::Mouse(m)) => {
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(ix) = hit_at(&rt.hit, m.column, m.row) {
                            let hit = rt.hit[ix].1.clone();
                            match hit {
                                Hit::Key(code) => {
                                    if !graph_hotkey(&mut rt, code) {
                                        let action = App::handle_key(&rt.top(), code);
                                        if !handle_action(&mut rt, action, &tx) {
                                            break;
                                        }
                                    }
                                }
                                h => mouse_hit(&mut rt, h, &tx),
                            }
                            rt.dirty = true;
                        }
                    }
                    // Settings owns the wheel while it is on top (the
                    // dashboard rects below would scroll INVISIBLE panes)
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if rt.top() == Screen::Settings && rt.setst.is_some() =>
                    {
                        if let Some(se) = rt.setst.as_mut() {
                            se.scroll = if matches!(m.kind, MouseEventKind::ScrollUp) {
                                se.scroll.saturating_sub(3)
                            } else {
                                se.scroll.saturating_add(3)
                            };
                            rt.dirty = true;
                        }
                    }
                    MouseEventKind::ScrollUp if rt.logs.is_some() => {
                        handle_action(&mut rt, Action::Scroll(-3), &tx);
                        rt.dirty = true;
                    }
                    MouseEventKind::ScrollDown if rt.logs.is_some() => {
                        handle_action(&mut rt, Action::Scroll(3), &tx);
                        rt.dirty = true;
                    }
                    // B4: wheel inside the journal pane parks/follows it
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if rt.logs.is_none()
                            && rt.top() == Screen::Metrics
                            && rt.jpane_win.is_some_and(|r| {
                                m.column >= r.x
                                    && m.column < r.x + r.width
                                    && m.row >= r.y
                                    && m.row < r.y + r.height
                            }) =>
                    {
                        if let Some(ls) = rt.jpane.as_mut() {
                            ls.scroll_by(if matches!(m.kind, MouseEventKind::ScrollUp) { 3 } else { -3 });
                            rt.dirty = true;
                        }
                    }
                    // B2: wheel over the graphs window scrolls the pane
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        if rt.logs.is_none() && rt.top() == Screen::Metrics =>
                    {
                        if let Some((win, max_scroll)) = rt.graphs_win {
                            let over = m.column >= win.x
                                && m.column < win.x + win.width
                                && m.row >= win.y
                                && m.row < win.y + win.height;
                            if over && max_scroll > 0 {
                                rt.graph_scroll = if matches!(m.kind, MouseEventKind::ScrollUp) {
                                    rt.graph_scroll.saturating_sub(3)
                                } else {
                                    (rt.graph_scroll + 3).min(max_scroll)
                                };
                                rt.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(AppEvent::Sample(ix, ts, Ok(data))) => {
                // route by TARGET: every server keeps its own sampler,
                // listing and ghosts; the GPU rings are this machine's
                // truth and ride the ACTIVE target's ticks only.
                let gpu_on = rt.opts.value("gpu_graph") == "on";
                // v0.7.0: the MEM overlay is a SATELLITE of gpu_graph —
                // sampled only while BOTH the toggle and the panel are on.
                let mem_on = gpu_on && rt.opts.value("gpu_mem") == "on";
                let active = ix == rt.target_ix;
                if active && rt.units_polled.elapsed() >= Duration::from_secs(1) {
                    poll_units(&mut rt); // ~1 Hz while samples flow
                }
                // engine-native busy gate OR the journal flag — a target
                // without a journal pane (remote servers) must not starve the avg,
                // and the active target's journal state must never bleed into
                // background targets.
                // L5: this TARGET's own journal claim only — a peer target's
                // decode must never mark this one's avg window as in_generation.
                let journal_busy = effective_journal_busy(active, rt.jtots.get(&ix));
                let now = now_secs();
                {
                    let i = ix.min(rt.states.len() - 1);
                    let st = &mut rt.states[i];
                    if let SampleData::Router(rs) = &data {
                        st.last_models = Some(rs.models.clone());
                    }
                    // the scrape STRATEGY that produced this sample is the
                    // engine truth (collector self-heals it from payloads)
                    st.mode = match &data {
                        SampleData::Router(_) => EngineMode::Router,
                        SampleData::Server(_) => EngineMode::Single,
                    };
                    // id:43ac7c: the collector stamps the adapter id it
                    // resolved (id:d0eff2 seam); native/unknown arrive
                    // None, so the header badge is pure display — the UI
                    // never branches on an engine name.
                    st.engine_id = data.engine_id();
                    // maintainer 2026-12-15: the dense device row (graph OFF)
                    // folds busy + hw into one line, so local active targets
                    // poll the hardware snapshot unconditionally; the RINGS
                    // and the gpu_busy/gpu_clk/gpu_pwr scalars keep the
                    // gpu_on gate (graph off still hides every curve — the
                    // v9.15 'off stops all GPU polling' law now applies to
                    // what is DRAWN, not to the local probe). C1 (id:38a1ec):
                    // a remote target must never attach the LOCAL GPU/MEM
                    // probes — HTTP-only for remote hosts.
                    if active && target_is_local(&rt.config, ix) {
                        // maintainer 2026-12-15: the dense row (graph OFF) folds
                        // the MEM sheet too, so poll mem whenever the graph
                        // toggle is on OR the graph is off — the drawn
                        // scalars/rings below keep the old gpu_on gate.
                        let gs = lsmtop::gpu::active_provider().sample_tick(
                            true,
                            mem_on || !gpu_on,
                            rt.config.gpu_mem_peak_gbs(),
                        );
                        // C2 (id:9893f8): the whole snapshot rides the
                        // sampler — the HW strip + parity legends read it.
                        st.sampler.gpu_hw = Some(gs.clone());
                        st.sampler.gpu_busy = if gpu_on { gs.busy_pct } else { None };
                        // maintainer 2026-12-15: the dense row (graph OFF) reads
                        // this scalar for its DRAM chip, so it follows the
                        // probe gate — not the drawn-panel gate.
                        if mem_on || !gpu_on {
                            st.sampler.gpu_mem_pct = gs.mem.map(|m| m.pct);
                            st.sampler.gpu_mem_gbs = gs.mem.and_then(|m| m.gbs);
                        } else {
                            st.sampler.gpu_mem_pct = None;
                            st.sampler.gpu_mem_gbs = None;
                        }
                        if gpu_on {
                            st.sampler.gpu_clk = gs.clock_mhz;
                            st.sampler.gpu_pwr = gs.power_w;
                        }
                    } else {
                        if active {
                            st.sampler.gpu_busy = None;
                            // C2: a background or REMOTE target never owns
                            // local hardware truth (HTTP-only law).
                            st.sampler.gpu_hw = None;
                        }
                        st.sampler.gpu_mem_pct = None;
                        st.sampler.gpu_mem_gbs = None;
                    }
                    st.sampler.ingest(ts, &data);
                    // per-generation avg tracker: one fresh sample per tick.
                    // ring tail = this tick's fresh value; idle/null samples
                    // are skipped, stale tails never re-enter. in_generation
                    // is derived from the FOCUSED lane's post-ingest live
                    // phase OR the journal flag — the engine signal is universal
                    // (llama-server/strata/router all emit /slots live rates).
                    let engine_busy = match st.sampler.focus.as_deref().and_then(|f| st.sampler.last_live.get(f)) {
                        Some(Some(l)) => matches!(l.phase, "prompt" | "decode" | "active"),
                        _ => false,
                    };
                    let in_generation = engine_busy || journal_busy;
                    st.avg.tick(
                        st.sampler.gen.last_value().unwrap_or(0.0),
                        st.sampler.prompt.last_value().unwrap_or(0.0),
                        in_generation,
                        now,
                    );
                    st.last_sample_err = None;
                }
                // L5 stale-TOTAL law: the End line dies with the process that
                // emitted it — a killed run would freeze its TOTAL forever.
                // The engine's own slot verdict contradicts frozen claims: after
                // STALE_JOURNAL_TICKS consecutive "nothing busy" scrapes, evict.
                reconcile_stale_jtot(
                    &mut rt.jtots,
                    &mut rt.jt_idle_ticks,
                    ix,
                    slots_busy_from_sample(&data),
                );
                rt.dirty = true;
            }
            Ok(AppEvent::Sample(ix, _ts, Err(e))) => {
                let gpu_on = rt.opts.value("gpu_graph") == "on";
                let mem_on = gpu_on && rt.opts.value("gpu_mem") == "on";
                let active = ix == rt.target_ix;
                {
                    let i = ix.min(rt.states.len() - 1);
                    let st = &mut rt.states[i];
                    st.sampler.ingest_error(&e.0);
                    st.last_sample_err = Some(e.0);
                    if st.sampler.err_streak >= 2 {
                        // Time continues over a dead target (maintainer 2026-11-09):
                        // rail samples from the 2nd consecutive error; the card
                        // keeps polling even with the llama server down (the
                        // dense device row needs it). Remote targets keep
                        // HTTP-only (id:38a1ec).
                        if active && target_is_local(&rt.config, ix) {
                            // maintainer 2026-12-15: same law as GATE1 — the
                            // dense row folds the MEM sheet too.
                            let gs = lsmtop::gpu::active_provider().sample_tick(
                                true,
                                mem_on || !gpu_on,
                                rt.config.gpu_mem_peak_gbs(),
                            );
                            st.sampler.gpu_hw = Some(gs.clone());
                            st.sampler.gpu_busy = if gpu_on { gs.busy_pct } else { None };
                            // same law as GATE1 — the dense row reads this
                            // scalar for its DRAM chip.
                            if mem_on || !gpu_on {
                                st.sampler.gpu_mem_pct = gs.mem.map(|m| m.pct);
                                st.sampler.gpu_mem_gbs = gs.mem.and_then(|m| m.gbs);
                            } else {
                                st.sampler.gpu_mem_pct = None;
                                st.sampler.gpu_mem_gbs = None;
                            }
                            if gpu_on {
                                st.sampler.gpu_clk = gs.clock_mhz;
                                st.sampler.gpu_pwr = gs.power_w;
                            }
                        } else {
                            if active {
                                st.sampler.gpu_busy = None;
                                st.sampler.gpu_hw = None;
                            }
                            st.sampler.gpu_mem_pct = None;
                            st.sampler.gpu_mem_gbs = None;
                        }
                        st.sampler.ingest_unreachable();
                    }
                    if st.sampler.err_streak >= 3 {
                        // Down ~3 ticks: empty the table honestly — dashes +
                        // `no model`, banner 0/0. The metrics of a dead server
                        // must not park as if live (maintainer: metrics is correct
                        // data). Next good scrape overwrites both; recovery is
                        // automatic and a transient blip never reaches 3.
                        st.sampler.rows.clear();
                        st.lane_alive.clear(); // a dead server owns no ghosts
                        st.last_models = Some(serde_json::json!({"data": []}));
                        // L5: the dead server's journal truth must not park —
                        // evict its frozen TOTAL; a fresh run earns a new claim
                        // from its own stream.
                        rt.jtots.remove(&ix);
                        rt.jt_idle_ticks.remove(&ix);
                    }
                }
                rt.dirty = true;
            }
            Ok(AppEvent::ScrapeError(m)) => {
                let st = rt.ts_mut();
                st.sampler.ingest_error(&m);
                st.last_sample_err = Some(m);
                rt.dirty = true;
            }
            Ok(AppEvent::LogLine(owner, l)) => {
                // L5: the line belongs to the stream that stamped it — never
                // to whatever target happens to be focused when it drains.
                if let Some(ev) = lsmtop::sampling::parse_journal_total(&l) {
                    lsmtop::sampling::apply_target_journal_total(&mut rt.jtots, owner, ev);
                    rt.dirty = true;
                }
                let theme = rt.config.theme();
                if let Some(ls) = rt.logs.as_mut() {
                    ls.push_line_themed(&l, &theme);
                    rt.dirty = true;
                }
            }
            Ok(AppEvent::JPaneLine(owner, l)) => {
                // L5: same per-target stamp as LogLine — the pane stream can
                // never stamp another target's state either.
                if let Some(ev) = lsmtop::sampling::parse_journal_total(&l) {
                    lsmtop::sampling::apply_target_journal_total(&mut rt.jtots, owner, ev);
                    rt.dirty = true;
                }
                let theme = rt.config.theme();
                if let Some(ls) = rt.jpane.as_mut() {
                    ls.push_line_themed(&l, &theme);
                    rt.dirty = true;
                }
            }
            Ok(AppEvent::Tick) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // graceful quit: ALL collectors and journal followers die.
    for (h, s) in rt.collector.drain(..) {
        s.store(true, Ordering::Relaxed);
        let _ = h.join();
    }
    close_logs(&mut rt);
    key_stop.store(true, Ordering::Relaxed);
    disable_raw_mode()?;
    let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

/// M9.4/M9.1: headless collection — no terminal, real collector cadence,
/// per-tick JSON timeline dumped for the parity/soak harnesses.
#[cfg(target_os = "linux")]
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        })
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
fn rss_kib() -> u64 {
    use sysinfo::{get_current_pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let Ok(pid) = get_current_pid() else { return 0 };
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::new().with_memory(),
    );
    sys.process(pid).map(|p| p.memory() / 1024).unwrap_or(0)
}

fn headless(secs: f64, dump: Option<&str>, tname: Option<&str>) -> io::Result<()> {
    let path = Config::default_path();
    let config = Config::load(Some(path)).map_err(|e| io::Error::other(e.to_string()))?;
    let tick = config.tick_ms();
    let targets = config.targets();
    let target = targets
        .iter()
        .find(|t| {
            tname
                .map(|n| t.get("name").and_then(serde_json::Value::as_str) == Some(n))
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| targets.into_iter().next())
        .ok_or_else(|| io::Error::other("no targets configured"))?;
    let (tx, rx) = mpsc::channel();
    let (handle, stop) = spawn_collector(target.clone(), tx.clone(), tick, 0);
    let mut sampler = Sampler::new();
    let t0 = Instant::now();
    let wall0 = now_secs();
    let rss0 = rss_kib();
    let mut events = 0u64;
    let mut errors = 0u64;
    let mut ticks: Vec<serde_json::Value> = Vec::new();
    while t0.elapsed().as_secs_f64() < secs {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(AppEvent::Sample(_, ts, Ok(data))) => {
                sampler.ingest(ts, &data);
                events += 1;
                if dump.is_some() {
                let rowj: Vec<serde_json::Value> = sampler
                    .rows
                    .iter()
                    .map(|r| {
                        let phase = sampler
                            .last_live
                            .get(&r.model)
                            .and_then(|o| o.as_ref())
                            .map(|l| l.phase);
                        let mut obj = serde_json::json!({
                            "model": r.model, "gen_ts": r.gen_ts, "prompt_ts": r.prompt_ts,
                            "cache_pct": r.cache_pct, "kv": r.kv, "active": r.active,
                            "phase": phase,
                            // L5: the slot-truth TOTAL rides the parity dump so
                            // engine_verify can regression-check it (was absent).
                            "total_tk": r.total_tk,
                        });
                        if r.slot_kv_pcts.len() > 1 {
                            obj["slot_kv"] = serde_json::json!({
                                "pcts": r.slot_kv_pcts,
                                "shares": r.slot_kv_share_pcts,
                                "static_split": r.kv_static_split,
                            });
                        }
                        obj
                    })
                    .collect();
                let one = |mid: &str, l: &lsmtop::net::LaneSample| {
                    let ctr = |m: Option<&std::collections::HashMap<String, f64>>| {
                        m.map(|mm| {
                            serde_json::json!({
                                "pred": mm.get("llamacpp:tokens_predicted_total"),
                                "pred_s": mm.get("llamacpp:tokens_predicted_seconds_total"),
                                "pr": mm.get("llamacpp:prompt_tokens_total"),
                                "pr_s": mm.get("llamacpp:prompt_seconds_total"),
                                "dec": mm.get("llamacpp:n_decode_total"),
                            })
                        })
                    };
                    let slim = l.slots.as_ref().and_then(|s| s.as_array()).map(|arr| {
                        arr.iter()
                            .map(|sl| serde_json::json!({
                                "id": sl.get("id"),
                                "proc": sl.get("is_processing"),
                                "pt": sl.get("n_prompt_tokens"),
                                "pp": sl.get("n_prompt_tokens_processed"),
                                "g": sl
                                    .get("n_generated_tokens")
                                    .or_else(|| sl.get("next_token").and_then(read_ndecoded)),
                            }))
                            .collect::<Vec<_>>()
                    });
                    serde_json::json!({
                        "id": mid,
                        "slots": slim,
                        "ctr": ctr(l.metrics.as_ref()),
                    })
                };
                let raw: Vec<serde_json::Value> = match &data {
                    SampleData::Router(r) => r.lanes.iter().map(|(m, l)| one(m, l)).collect(),
                    SampleData::Server(s) => vec![one(
                        "server",
                        &lsmtop::net::LaneSample {
                            slots: s.slots.clone(),
                            metrics: s.metrics.clone(),
                            health: s.health.clone(),
                        },
                    )],
                };
                    ticks.push(serde_json::json!({
                        "ts": ts, "rows": rowj,
                        "raw": raw,
                        "curve": [
                            sampler.gen.values().last().copied().unwrap_or(0.0),
                            sampler.prompt.values().last().copied().unwrap_or(0.0),
                        ],
                    }));
                }
            }
            Ok(AppEvent::Sample(_, _ts, Err(e))) => {
                sampler.ingest_error(&e.0);
                errors += 1;
            }
            Ok(AppEvent::ScrapeError(m)) => {
                sampler.ingest_error(&m);
                errors += 1;
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    stop.store(true, Ordering::Relaxed);
    handle
        .join()
        .map_err(|_| io::Error::other("collector thread panicked"))?;
    let end_rows: Vec<serde_json::Value> = sampler
        .rows
        .iter()
        .map(|r| {
            serde_json::json!({"model": r.model, "gen_ts": r.gen_ts,
                               "prompt_ts": r.prompt_ts, "cache_pct": r.cache_pct,
                               "kv": r.kv, "active": r.active})
        })
        .collect();
    let out = serde_json::json!({
        "target": target.get("name").cloned().unwrap_or(serde_json::Value::Null),
        "seconds": secs, "wall_start": wall0, "wall_end": now_secs(),
        "events": events, "errors": errors, "polls": sampler.polls,
        "tick_ms": tick,
        "rss_kib_start": rss0, "rss_kib_end": rss_kib(),
        "rows": end_rows, "ticks": ticks,
    });
    if let Some(p) = dump {
        std::fs::write(p, serde_json::to_string(&out)?)?;
    }
    println!(
        "headless done: polls {} events {} errors {} rss {}->{} KiB",
        sampler.polls,
        events,
        errors,
        rss0,
        rss_kib()
    );
    Ok(())
}

/// Settings ring state. The screen is HOTKEY-FIRST and has no text fields
/// anymore (server binary / models dir / HF token left with their features):
/// the ring walks the tick-rate row (0) and the embedded option rows (1+),
/// enter/space or ←/→ act on the focused row directly.
#[derive(Clone, Default)]
struct SetFocus {
    focus: usize,
    /// which tick button the keyboard highlight sits on: 0 = [ + ], 1 = [ - ]
    tick_sel: usize,
    /// content scroll (rows hidden above the fold; wheel + focus-follow)
    scroll: u16,
    /// which entry of the unified layout-order list the cursor is on
    sect_sel: usize,
    /// focus as of the last paint — follow-scroll fires only when the
    /// selection MOVED, so the mouse wheel can pan freely (maintainer 2026-12-16)
    fseen: usize,
}

/// Settings content row law — ONE source (the render loop below mirrors it
/// exactly): 0 section header, 1 blank, then per option row i a chip row at
/// 2+2i followed by a BLANK line (maintainer 2026-11-07: restore a space line
/// between graph options — back-to-back buttons read too tight). Row 0 of
/// the ring is the tick-rate row; rows 1..=N are the option chips; ring
/// row N+1 is the unified LAYOUT ORDER list (lanes, graphs, journal — 6 rows
/// under its header). Two tail padding rows follow. Content length = 2N + 13.
pub fn set_focus_rows(focus: usize, n_opts: usize) -> (u16, u16) {
    if focus <= n_opts {
        let row = 2 + 2 * focus as u16;
        (row, row)
    } else {
        let base = 2 * (n_opts as u16 + 2);
        (base + 1, base + 6) // unified layout list: 6 rows under its header
    }
}

/// focus-follow: keep the focused span inside the window [sc, sc+vis),
/// then clamp against the content bottom.
pub fn follow_scroll(scroll: u16, span: (u16, u16), vis: u16, content_len: u16) -> u16 {
    let mut sc = scroll;
    if span.0 < sc {
        sc = span.0;
    }
    if span.1 + 1 > sc + vis {
        sc = span.1 + 1 - vis;
    }
    clamp_scroll(sc, content_len, vis)
}

pub fn clamp_scroll(scroll: u16, content_len: u16, vis: u16) -> u16 {
    scroll.min(content_len.saturating_sub(vis))
}

/// what a mouse press lands on; rects are recorded during draw
#[derive(Clone, PartialEq)]
enum Hit {
    OptsChip(usize, usize),
    /// the tick-rate row's [ + ] / [ - ] button
    TickBtn(isize),
    /// anywhere else on a Settings row: focus it
    RowFocus(usize),
    /// a layout-order row: focus the unified list AND pick that entry
    SectRow(usize),
    /// a footer/hotkey-strip token: pressing it IS pressing the key
    Key(KeyCode),
}

fn hit_at(hits: &[(Rect, Hit)], x: u16, y: u16) -> Option<usize> {
    hits.iter().rposition(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
}

/// Settings routing: every row answers the same keys — ↑/↓ walk the ring,
/// enter/space PRESS the focused row (cycle a chip forward, or fire the
/// highlighted tick button), ←/→ act within the row (cycle a chip by one,
/// or slide the tick highlight between [ + ] and [ - ]). q is Back.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Route {
    Move(isize),
    /// cycle the chip row under focus (dir = ±1; +1 == the enter "press")
    CycleChip(isize),
    /// slide the tick [ + ]/[ - ] highlight (dir = ±1)
    TickSel(isize),
    /// fire the highlighted tick button (through the repeat gate)
    TickPress,
    /// slide the layout-order cursor across the sections (dir = ±1)
    SectSel(isize),
    /// move the selected section down (+1) / up (−1)
    SectMove(isize),
    /// send the selected section to the top (true) or the bottom (false)
    SectEnd(bool),
    EscBack,
    Ignore,
}

fn route_settings(sk: &SetKey, focus: usize, n_opts: usize) -> Route {
    // maintainer 2026-12-16: the last TWO ring rows own the ordered lists at the
    // bottom of Settings (layout-order then graph-order) — ←/→ pick an
    // entry, j/k move it, J/K send it to an end. Everywhere else those
    // letters stay inert.
    let lists = focus > n_opts;
    match sk {
        SetKey::NextField => Route::Move(1),
        SetKey::PrevField => Route::Move(-1),
        SetKey::Activate => match focus {
            0 => Route::TickPress,
            _ if lists => Route::Ignore,
            _ => Route::CycleChip(1),
        },
        SetKey::ChipDir(d) => match focus {
            0 => Route::TickSel(*d),
            _ if lists => Route::SectSel(*d),
            _ => Route::CycleChip(*d),
        },
        SetKey::Char(c) => match (lists, c) {
            (_, 'q') => Route::EscBack,
            (true, 'j') => Route::SectMove(1),
            (true, 'k') => Route::SectMove(-1),
            (true, 'J') => Route::SectEnd(false),
            (true, 'K') => Route::SectEnd(true),
            _ => Route::Ignore,
        },
    }
}

fn open_settings(rt: &mut Rt) {
    rt.setst =
        Some(SetFocus { focus: 0, tick_sel: 0, scroll: 0, sect_sel: 0, fseen: 0 });
    rt.step_gate = None;
    rt.stack.push(Screen::Settings);
}

/// R3: the metrics-options chips have no Save mechanic — every change
/// persists to config the moment it happens (graphs re-read opts from the
/// live OptsState each tick; the journal pane follows through its mode).
/// the layout-order list persists at once, same law as the chips (R3)
fn sections_live_save(rt: &mut Rt) {
    if let Err(e) = rt.config.save(&rt.config_path.clone()) {
        rt.say(format!("save failed: {e}"));
    }
}
/// move an entry in the unified layout-order list (6 items)
fn order_move(rt: &mut Rt, _focus: usize, d: isize) {
    let i = rt.setst.as_ref().map(|s| s.sect_sel).unwrap_or(0);
    let len = 6usize;
    let j = (i as isize + d).clamp(0, len as isize - 1) as usize;
    if i == j {
        return;
    }
    let mut o = rt.config.layout_order();
    o.swap(i, j);
    rt.config.set_layout_order(&o);
    sections_live_save(rt);
    if let Some(se) = rt.setst.as_mut() {
        se.sect_sel = j;
    }
}
fn order_end(rt: &mut Rt, _focus: usize, to_top: bool) {
    let i = rt.setst.as_ref().map(|s| s.sect_sel).unwrap_or(0);
    let len = 6usize;
    let j = if to_top { 0 } else { len - 1 };
    if i == j {
        return;
    }
    let mut v = rt.config.layout_order().to_vec();
    let item = v.remove(i);
    v.insert(j, item);
    rt.config.set_layout_order(&[v[0], v[1], v[2], v[3], v[4], v[5]]);
    sections_live_save(rt);
    if let Some(se) = rt.setst.as_mut() {
        se.sect_sel = j;
    }
}
fn opts_live_save(rt: &mut Rt, tx: &Sender<AppEvent>) {
    if let Err(e) = rt.opts.save(&mut rt.config, &rt.config_path.clone()) {
        rt.say(format!("save failed: {e}"));
    }
    let theme = rt.config.theme();
    if let Some(ls) = rt.jpane.as_mut() {
        ls.retheme(&theme);
    }
    if let Some(ls) = rt.logs.as_mut() {
        ls.retheme(&theme);
    }
    apply_jpane_mode(rt, tx);
}

// ───────────────────────── tick-rate key-repeat gate ─────────────────────────
// Terminal key repeat fires ~30/s — raw repeats would tear the value across
// its range. Law: the FIRST press applies at once; repeats that arrive while
// the key is still held (events < COALESCE apart) are SWALLOWED until the
// hold passes DELAY, then applied at most every GAP. A tap is one 50 ms
// step; a hold glides. Pure over an injectable ms clock, unit-proven.
#[derive(Clone, Copy, PartialEq, Debug)]
struct StepGate {
    first: u64,
    last_evt: u64,
    last_apply: u64,
    dir: i64,
}

const GATE_COALESCE_MS: u64 = 150; // silence past this = the next press is fresh
const GATE_DELAY_MS: u64 = 300; // a hold must age this long before repeating
const GATE_GAP_MS: u64 = 80; // once repeating, one step per GAP at most

fn step_gate_allow(now: u64, st: &mut Option<StepGate>, dir: isize) -> bool {
    let d = dir as i64;
    let held = st.filter(|g| g.dir == d && now.saturating_sub(g.last_evt) <= GATE_COALESCE_MS);
    let allow = match held {
        None => true, // fresh press (or a direction flip)
        Some(g) => {
            now.saturating_sub(g.first) >= GATE_DELAY_MS
                && now.saturating_sub(g.last_apply) >= GATE_GAP_MS
        }
    };
    let first = match held {
        Some(g) => g.first,
        None => now,
    };
    let last_apply = if allow { now } else { held.map(|g| g.last_apply).unwrap_or(now) };
    *st = Some(StepGate { first, last_evt: now, last_apply, dir: d });
    allow
}

/// Apply one tick step: clamp on the 500..5000 grid, persist, and restart
/// the collector at the new cadence. Mouse clicks bypass the gate (they are
/// discrete); the keyboard path filters through step_gate_allow first.
fn tick_step(rt: &mut Rt, dir: isize, tx: &Sender<AppEvent>) {
    let cur = rt.config.tick_ms();
    let Some(next) = tick_step_from(cur, dir) else { return };
    rt.config.set_tick_ms(next);
    if let Err(e) = rt.config.save(&rt.config_path.clone()) {
        rt.say(format!("tick save failed: {e}"));
    }
    respawn_collector(rt, tx);
}

/// a mouse press decoded into intent, applied
fn mouse_hit(rt: &mut Rt, hit: Hit, tx: &Sender<AppEvent>) {
    match hit {
        // footer tokens are dispatched by the caller as keypresses
        Hit::Key(_) => {}
        Hit::RowFocus(ix) => {
            if let Some(se) = rt.setst.as_mut() {
                se.focus = ix;
            }
            rt.step_gate = None;
        }
        Hit::SectRow(i) => {
            if let Some(se) = rt.setst.as_mut() {
                se.focus = 1 + rt.opts.rows.len();
                se.sect_sel = i;
            }
            rt.step_gate = None;
        }
        Hit::TickBtn(dir) => {
            if let Some(se) = rt.setst.as_mut() {
                // clicking a button focuses the row and lands the highlight
                // on the button that was pressed
                se.focus = 0;
                se.tick_sel = if dir > 0 { 0 } else { 1 };
            }
            rt.step_gate = None;
            tick_step(rt, dir, tx);
        }
        Hit::OptsChip(row, idx) => {
            if let Some(r) = rt.opts.rows.get_mut(row) {
                r.press(idx);
                rt.opts.sync_disabled();
            }
            opts_live_save(rt, tx); // R3: a clicked chip persists at once
        }
    }
}

fn close_jpane(rt: &mut Rt) {
    if let Some(mut st) = rt.jpane_stream.take() {
        st.stop();
    }
    rt.jpane = None;
}

fn close_logs(rt: &mut Rt) {
    if let Some(mut st) = rt.log_stream.take() {
        st.stop();
    }
    rt.logs = None;
}

fn poll_units(rt: &mut Rt) {
    rt.units_polled = Instant::now();
    for (i, t) in rt.config.targets().iter().enumerate() {
        let unit = t.get("unit").and_then(serde_json::Value::as_str).unwrap_or("");
        if unit.is_empty() {
            continue;
        }
        // systemctl is a LOCAL probe — a remote target's unit answers
        // nothing honest here (card id:38a1ec).
        if !collector::is_local_target(t) {
            rt.unit_infos.remove(&i);
            continue;
        }
        let scope = t.get("scope").and_then(serde_json::Value::as_str).unwrap_or("system");
        let r = poll_unit_status(unit, scope, Duration::from_millis(800));
        rt.unit_infos.insert(i, r);
    }
}
/// True when the configured target at `ix` lives on THIS machine:
/// loopback OR one of this box's own interface addresses (a same-machine
/// LAN IP is local — its GPU/MEM probes, journalctl and systemctl really
/// are this machine's; card id:38a1ec). Genuinely remote targets run
/// HTTP-only.
fn target_is_local(config: &Config, ix: usize) -> bool {
    let t = config
        .targets()
        .into_iter()
        .nth(ix)
        .unwrap_or_else(|| {
            serde_json::json!({"kind": "router", "name": "none", "base_url": "http://127.0.0.1:8085"})
        });
    collector::is_local_target(&t)
}

fn jpane_needs_reattach(
    mode: &str,
    prev_mode: &str,
    jpane_is_none: bool,
    prev_target: Option<usize>,
    target_ix: usize,
) -> bool {
    !(mode == prev_mode
        && (mode == "off") == jpane_is_none
        && (mode == "off" || prev_target == Some(target_ix)))
}

fn apply_jpane_mode(rt: &mut Rt, tx: &Sender<AppEvent>) {
    let mode = rt.config.metrics().journal;
    if !jpane_needs_reattach(
        &mode,
        &rt.jpane_mode,
        rt.jpane.is_none(),
        rt.jpane_target,
        rt.target_ix,
    ) {
        return;
    }
    rt.jpane_mode = mode.clone();
    close_jpane(rt);
    if mode == "off" {
        rt.jpane_target = None;
        rt.jpane_win = None;
        rt.dirty = true;
        return;
    }
    let owner = rt.target_ix;
    rt.jpane_target = Some(owner);
    rt.jtots.remove(&owner);
    rt.jt_idle_ticks.remove(&owner);
    let t = rt.target();
    let spec = resolve_log_target(
        &t,
        owner,
        &Config::logs_dir(),
        rt.cli_log_file.as_deref(),
        cfg!(target_os = "linux"),
        collector::is_local_target(&t),
    );
    let theme = rt.config.theme();
    let (ls, stream) = attach_log_stream(
        spec,
        &theme,
        Some("\u{2014} journal pane attaching \u{00b7} wheel parks the tail \u{2014}"),
        tx.clone(),
        Arc::new(move |l| AppEvent::JPaneLine(owner, l)),
    );
    rt.jpane = Some(ls);
    rt.jpane_stream = stream;
    rt.dirty = true;
}

fn open_logs(rt: &mut Rt, tx: Sender<AppEvent>) {
    close_logs(rt);
    let owner = rt.target_ix;
    rt.jtots.remove(&owner);
    rt.jt_idle_ticks.remove(&owner);
    let t = rt.target();
    let spec = resolve_log_target(
        &t,
        owner,
        &Config::logs_dir(),
        rt.cli_log_file.as_deref(),
        cfg!(target_os = "linux"),
        collector::is_local_target(&t),
    );
    let theme = rt.config.theme();
    let (ls, stream) = attach_log_stream(
        spec,
        &theme,
        Some("\u{2014} attaching to journalctl -f \u{2014}"),
        tx,
        Arc::new(move |l| AppEvent::LogLine(owner, l)),
    );
    rt.logs = Some(ls);
    rt.log_stream = stream;
}

/// returns false → quit
fn handle_action(rt: &mut Rt, action: Action, tx: &Sender<AppEvent>) -> bool {
    match action {
        Action::Quit => {
            close_logs(rt);
            close_jpane(rt);
            false
        }
        Action::GoBack => {
            // R7: esc/q back out of every nested screen; only the metrics
            // root's q quits. Chips and the tick value already match the
            // config on leaving Settings — there is nothing to cancel.
            if rt.top() == Screen::Logs {
                close_logs(rt);
            }
            if rt.stack.len() > 1 {
                rt.stack.pop();
            }
            rt.step_gate = None;
            true
        }
        Action::SwitchScreen(s) => {
            if s == Screen::Settings {
                open_settings(rt);
                return true;
            }
            rt.stack.push(s);
            true
        }
        Action::LanesSize => {
            // l: table SIZE, the unified law — on (active only) <-> all,
            // the cycle SKIPS off; from off it turns the pane back on.
            let cur = rt.config.metrics().lanes;
            let next = lsmtop::config::lanes_size_next(&cur);
            rt.lanes_last = next.to_string();
            if let Err(e) = rt.config.set_metric_opts(&[("lanes", next)]) {
                rt.say(&e);
            } else {
                let _ = rt.config.save(&rt.config_path.clone());
            }
            true
        }
        Action::LanesVis => {
            // L: table VISIBILITY only — on/all -> off -> back to the last
            // size seen. Mirrors the journal J rule exactly.
            let cur = rt.config.metrics().lanes;
            if cur != "off" {
                rt.lanes_last = cur.clone();
            }
            let next = lsmtop::config::lanes_vis_next(&cur, &rt.lanes_last);
            if let Err(e) = rt.config.set_metric_opts(&[("lanes", next)]) {
                rt.say(&e);
            } else {
                let _ = rt.config.save(&rt.config_path.clone());
            }
            true
        }
        Action::JournalToggle => {
            // J: journal VISIBILITY toggle — any tier (or the full screen)
            // goes OFF; from off it returns to the tier it was last on
            // (default four). The j cycle owns tier selection, J owns
            // visibility; both persist.
            let on_full = rt.top() == Screen::Logs;
            let cur = rt.config.metrics().journal;
            let next = if cur == "off" {
                if rt.journal_last.is_empty() {
                    "four".to_string()
                } else {
                    std::mem::take(&mut rt.journal_last)
                }
            } else {
                rt.journal_last = cur.clone();
                "off".to_string()
            };
            if let Err(e) = rt.config.set_metric_opts(&[("journal", next.as_str())]) {
                rt.say(&e);
            } else if let Err(e) = rt.config.save(&rt.config_path.clone()) {
                rt.say(format!("journal {next} (save failed: {e})"));
            }
            rt.opts = OptsState::from_config(&rt.config);
            apply_jpane_mode(rt, tx);
            if on_full && next == "off" {
                close_logs(rt);
                if rt.stack.len() > 1 {
                    rt.stack.pop();
                }
            }
            true
        }
        Action::JournalCycle => {
            // 'j' walks the journal on EVERY screen it reaches: off -> four
            // -> ten -> FULL-SCREEN journal, and on the full screen j CLOSES
            // it and the cycle restarts at four (maintainer: "esc Back is no
            // longer needed"). "off" is set by the chip or by the J toggle.
            let on_full = rt.top() == Screen::Logs;
            let cur = rt.config.metrics().journal;
            let (next, open_full) = lsmtop::config::journal_next(&cur, on_full);
            if let Err(e) = rt.config.set_metric_opts(&[("journal", next)]) {
                rt.say(&e);
            } else {
                match rt.config.save(&rt.config_path.clone()) {
                    Ok(()) => rt.say(format!(
                        "journal {next}{}",
                        if open_full { " · full screen" } else { "" }
                    )),
                    Err(e) => rt.say(format!("journal {next} (save failed: {e})")),
                }
            }
            rt.opts = OptsState::from_config(&rt.config);
            apply_jpane_mode(rt, tx);
            if on_full {
                close_logs(rt);
                if rt.stack.len() > 1 {
                    rt.stack.pop();
                }
            } else if open_full {
                open_logs(rt, tx.clone());
                rt.stack.push(Screen::Logs);
            }
            true
        }
        Action::NextTarget => {
            rt.target_ix = lsmtop::input::next_target(rt.target_ix, rt.states.len());
            // L5: no global clear — totals are keyed per target; switching must
            // not destroy the state of the target we switch TO. apply_jpane_mode
            // restarts only the NEW stream's truth on reattach (if any).
            apply_jpane_mode(rt, tx);
            true
        }
        Action::Clear => {
            if let Some(ls) = rt.logs.as_mut() {
                ls.clear_view();
            }
            true
        }
        Action::SetEdit(sk) => {
            let focus = rt.setst.as_ref().map(|s| s.focus).unwrap_or(0);
            match route_settings(&sk, focus, rt.opts.rows.len()) {
                Route::Move(d) => {
                    if let Some(se) = rt.setst.as_mut() {
                        // ring = tick row + option rows + unified layout-order list
                        let n = (2 + rt.opts.rows.len()) as isize;
                        se.focus = ((focus as isize + d).rem_euclid(n)) as usize;
                    }
                    rt.step_gate = None;
                }
                Route::CycleChip(d) => {
                    if let Some(r) = rt.opts.rows.get_mut(focus.saturating_sub(1)) {
                        r.cycle(d);
                    }
                    rt.opts.sync_disabled();
                    opts_live_save(rt, tx); // R3: chips persist at once
                }
                Route::TickSel(d) => {
                    if let Some(se) = rt.setst.as_mut() {
                        se.tick_sel = ((se.tick_sel as isize + d).clamp(0, 1)) as usize;
                    }
                }
                Route::TickPress => {
                    let dir = if rt.setst.as_ref().map(|s| s.tick_sel).unwrap_or(0) == 0 {
                        1
                    } else {
                        -1
                    };
                    if step_gate_allow(now_ms(), &mut rt.step_gate, dir) {
                        tick_step(rt, dir, tx);
                    }
                }
                Route::SectSel(d) => {
                    if let Some(se) = rt.setst.as_mut() {
                        se.sect_sel = ((se.sect_sel as isize + d).rem_euclid(6)) as usize;
                    }
                }
                Route::SectMove(d) => order_move(rt, focus, d),
                Route::SectEnd(to_top) => order_end(rt, focus, to_top),
                Route::EscBack => {
                    if rt.stack.len() > 1 {
                        rt.stack.pop();
                    }
                    rt.step_gate = None;
                    return true;
                }
                Route::Ignore => {}
            }
            true
        }
        Action::Scroll(d) => {
            if let Some(ls) = rt.logs.as_mut() {
                ls.scroll_by(if d == isize::MIN { -1_000_000 } else { d });
            }
            true
        }
        Action::Noop => true,
    }
}

/// G2: graph letters act DIRECTLY on the metrics screen — no focus mode.
/// Lowercase cycles that pane's size (full \u{2192} half \u{2192} single), Shift
/// toggles its visibility; g = GEN (Llama moved to 'L'), u = GPU. Every
/// change persists through config, same validated metric gate as Settings.
/// (Off the hotkey strip since the 2026-11-07 chrome pass — cataloged in
/// help.md, still live keys.)
fn graph_hotkey(rt: &mut Rt, code: KeyCode) -> bool {
    if rt.top() != Screen::Metrics {
        return false;
    }
    let (cfg_key, name, kind) = match lsmtop::input::graph_hotkey_map(code) {
        Some(v) => v,
        None => return false,
    };
    let what = match kind {
        lsmtop::input::HotKind::Size => "size",
        lsmtop::input::HotKind::Visibility => "graph",
    };
    let res = if what == "size" {
        rt.config.cycle_metric(cfg_key)
    } else {
        rt.config.toggle_metric(cfg_key)
    };
    match res {
        Ok(next) => {
            let msg = match rt.config.save(&rt.config_path.clone()) {
                Ok(()) => format!("{name} {what} {next}"),
                Err(e) => format!("{name} change applied, save failed: {e}"),
            };
            rt.opts = OptsState::from_config(&rt.config);
            rt.say(&msg);
        }
        Err(e) => rt.say(&e),
    }
    true
}

fn apu_title() -> &'static str {
    lsmtop::gpu::active_provider().backend().panel_title()
}

/// C2 (id:9893f8): the header badge a remote LAN target wears — a subtle
/// HTTP-only marker so nobody reads remote inference curves next to
/// absent local hardware as a bug. Local targets wear nothing.
fn remote_badge(is_local: bool) -> &'static str {
    if is_local {
        ""
    } else {
        " \u{00b7} \u{21c4} remote"
    }
}

/// C2 (id:9893f8): local hardware truth for the device row. The caller
/// decides visibility: a remote-LAN target never receives Some, so this
/// machine's silicon can never masquerade as the remote host's.
/// maintainer 2026-12-15 — density inversion: graph ON keeps the device name
/// only (the legend owns the data points); graph OFF folds the whole sheet
/// (temp, power, clocks, GPU%, DRAM, fan, throttle) into this one line —
/// every fact lives in exactly one place either way.
fn local_hw_strip(
    hw: Option<&lsmtop::gpu::GpuTickSample>,
    gpu_graph_on: bool,
    dram_gbs: Option<f64>,
) -> HwStrip {
    let (used, total, _avail) = lsmtop::gpu::mem_gib();
    HwStrip {
        device: lsmtop::gpu::device_labels().into_iter().next().unwrap_or_default(),
        dense: !gpu_graph_on,
        pstate: hw.and_then(|h| h.pstate.clone()),
        vram: lsmtop::gpu::vram_gib(),
        ram: Some((used, total)),
        temp_c: hw.and_then(|h| h.temp_c),
        power_w: hw.and_then(|h| h.power_w),
        power_estimated: hw.map(|h| h.power_estimated).unwrap_or(false),
        power_cap_w: hw.and_then(|h| h.power_cap_w),
        fan_pct: hw.and_then(|h| h.fan_pct),
        throttle: hw.and_then(|h| h.throttle),
        clk: hw.and_then(|h| h.core_mhz.map(|c| (c, h.core_max_mhz))),
        apu_pct: hw.and_then(|h| h.busy_pct),
        apu_label: if apu_title().starts_with("APU") { "APU" } else { "GPU" },
        dram_gbs,
        remote: false,
        moe: None,
        vram_growth_gib_hr: None,
        gguf_est: None,
    }
}

/// Banner tail slot: a systemd-unit target rides its unit state + PID
/// (2026-11-07 wording, harness-pinned); a bare target rides the engine
/// mode its endpoint REVEALED — a measured fact, never `? · PID 0` noise
/// for single-instance users (multi-server pass, 2026-11-10). Header law
/// holds: the banner states metrics, never directions.
fn banner_detail(unit: Option<(&str, Option<u64>)>, mode: EngineMode) -> String {
    match unit {
        Some((state, pid)) => format!("{state} \u{00b7} PID {}", pid.unwrap_or(0)),
        None => match mode {
            EngineMode::Router => "router".to_string(),
            EngineMode::Single => "single".to_string(),
            EngineMode::Unknown => "auto".to_string(),
        },
    }
}

#[cfg(test)]
mod banner_tests {
    use super::{banner_detail, engine_badge_for_name, engine_badge_txt, remote_badge, EngineMode};

    #[test]
    fn c2_remote_badge_only_for_remote() {
        // id:9893f8: local targets wear nothing; remote targets a badge.
        assert_eq!(remote_badge(true), "");
        let b = remote_badge(false);
        assert!(b.starts_with(' ') && b.contains("remote"), "{b:?}");
        assert!(!b.contains("http"), "badge must not smuggle URLs: {b:?}");
    }

    #[test]
    fn engine_badge_prints_only_what_the_collector_named() {
        // id:43ac7c negative law: native llama.cpp / unknown arrive None
        // and earn nothing; a named engine rides the seam id verbatim —
        // there is no engine-name table on this side of the seam.
        assert_eq!(engine_badge_txt(None), "");
        assert_eq!(engine_badge_txt(Some("vllm")), " \u{00b7} vllm");
    }

    #[test]
    fn engine_badge_for_name_avoids_duplicate_server_label() {
        // Custom names keep the detected engine badge cleanly.
        assert_eq!(engine_badge_for_name("host-a-server", Some("vllm")), " \u{00b7} vllm");
        assert_eq!(engine_badge_for_name("unbiased-halo", Some("basalt")), " \u{00b7} basalt");
        assert_eq!(engine_badge_for_name("host-a-server", None), "");

        // When target name already contains the detected engine token, omit duplicate badge.
        assert_eq!(engine_badge_for_name("vllm", Some("vllm")), "");
        assert_eq!(engine_badge_for_name("host-a vllm", Some("vllm")), "");
        assert_eq!(engine_badge_for_name("host-a-vLLM", Some("vllm")), "");
        assert_eq!(engine_badge_for_name("host-b_basalt", Some("basalt")), "");

        // Partial substring inside another word does not suppress the badge.
        assert_eq!(engine_badge_for_name("myvllmbox", Some("vllm")), " \u{00b7} vllm");
    }

    #[test]
    fn unit_wording_is_untouched() {
        assert_eq!(
            banner_detail(Some(("active", Some(1872))), EngineMode::Router),
            "active \u{00b7} PID 1872"
        );
        // a unit that answers no PID still reads PID 0 (old shape)
        assert_eq!(
            banner_detail(Some(("inactive", None)), EngineMode::Single),
            "inactive \u{00b7} PID 0"
        );
    }

    #[test]
    fn bare_target_rides_its_detected_mode() {
        assert_eq!(banner_detail(None, EngineMode::Single), "single");
        assert_eq!(banner_detail(None, EngineMode::Router), "router");
        // nothing answered yet: honest 'auto', never '? · PID 0'
        assert_eq!(banner_detail(None, EngineMode::Unknown), "auto");
    }
}

/// id:43ac7c: header badge for the engine the collector's seam identified.
/// Pure display — the caller passes `SampleData::engine_id` verbatim and
/// native llama.cpp / unknown already arrive None, so no engine-name
/// branch exists anywhere in the UI (the same law the id:d0eff2 seam keeps).
fn engine_badge_txt(engine_id: Option<&str>) -> String {
    match engine_id {
        Some(id) => format!(" \u{00b7} {id}"),
        None => String::new(),
    }
}

/// True when `name` already mentions `engine_id` as a standalone
/// ASCII-alphanumeric token (case-insensitive), so the header does not
/// duplicate the server name on both the left and right.
fn name_mentions_engine(name: &str, engine_id: &str) -> bool {
    let needle = engine_id.trim();
    if needle.is_empty() {
        return false;
    }
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.eq_ignore_ascii_case(needle))
}

/// Header engine badge filtered against the configured target `name`.
fn engine_badge_for_name(name: &str, engine_id: Option<&str>) -> String {
    match engine_id {
        Some(id) if !name_mentions_engine(name, id) => engine_badge_txt(Some(id)),
        _ => String::new(),
    }
}

/// B1 cell law: running-total tokens, compact. Blank (empty string) when
/// no counter is live — the column must EMPTY, never freeze a stale number.
fn fmt_total_tk(v: Option<f64>) -> String {
    match v {
        None => String::new(),
        Some(v) if v >= 99_950.0 => format!("{:.0}k", v / 1000.0),
        Some(v) if v >= 9_995.0 => format!("{:.1}k", v / 1000.0),
        Some(v) => format!("{v:.0}"),
    }
}

/// id:26ae0c — concise missing-telemetry marker: a loaded lane whose
/// /slots or /metrics route answered 404/timeout this tick wears an
/// explicit badge suffix (the same " · " badge style as the header's
/// engine/remote badges) instead of silent blank dashes.
fn tel_marker(t: lsmtop::sampling::TelState) -> &'static str {
    match t {
        lsmtop::sampling::TelState::Ok => "",
        lsmtop::sampling::TelState::NoSlots => " \u{00b7} no-slots",
        lsmtop::sampling::TelState::NoMetrics => " \u{00b7} no-prom",
        lsmtop::sampling::TelState::NoTel => " \u{00b7} no-tel",
        lsmtop::sampling::TelState::Loading => " \u{00b7} loading",
        lsmtop::sampling::TelState::Stopping => " \u{00b7} stopping",
    }
}

fn format_accept_cell(acc: Option<f64>, draft_len: Option<f64>, wide: bool) -> String {
    // id:a6f085: clamp at the display boundary too (0..=100%) and refuse a
    // non-finite/implausible draft length (a per-request drafts counter can
    // produce e.g. 158.3; never paint that into the ACCEPT cell).
    let acc = acc.filter(|a| a.is_finite()).map(|a| a.clamp(0.0, 100.0));
    let draft_len = draft_len.filter(|dl| dl.is_finite() && *dl > 0.0 && *dl <= 32.0);
    match (acc, draft_len) {
        (Some(a), Some(dl)) if wide => format!("{a:.0}% ({dl:.1})"),
        (Some(a), _) => format!("{a:.0}%"),
        (None, _) => "\u{2014}".into(),
    }
}

#[cfg(test)]
fn table_cells(r: &lsmtop::sampling::LaneRow, jt: Option<&lsmtop::sampling::JournalTotal>) -> [String; 9] {
    table_cells_for_width(r, jt, false)
}

fn table_cells_for_width(
    r: &lsmtop::sampling::LaneRow,
    jt: Option<&lsmtop::sampling::JournalTotal>,
    wide_accept: bool,
) -> [String; 9] {
    // exact formats; falsy rates render the em dash. Units ride the cells now (maintainer 2026-11-09).
    // B1: TOTAL tk rides between PROMPT and GEN.
    let is_transition = matches!(
        r.tel,
        lsmtop::sampling::TelState::Loading | lsmtop::sampling::TelState::Stopping
    );
    [
        format!("{}{}", r.model, tel_marker(r.tel)),
        if is_transition { "\u{2014}".into() } else { r.act.clone() },
        if r.prompt_ts > 0.0 { lsmtop::ui::dashboard::fmt_rate(r.prompt_ts) } else { "\u{2014}".into() },
        match jt {
            // decode: running n_gen; prompt: running n_tokens + known %
            Some(j) if j.decoding && j.gen.is_some() => fmt_total_tk(j.gen),
            Some(j) if !j.decoding && j.prompt_n.is_some() => format!(
                "{} {:.0}%",
                fmt_total_tk(j.prompt_n),
                j.prompt_pct.unwrap_or(0.0) * 100.0
            ),
            // No journal line for this run (bare server, journal off):
            // the slot counters ARE the running totals (maintainer 2026-11-10).
            _ if r.total_tk.is_some() => fmt_total_tk(r.total_tk),
            _ => "\u{2014}".into(),
        },
        if r.gen_ts > 0.0 { lsmtop::ui::dashboard::fmt_rate(r.gen_ts) } else { "\u{2014}".into() },
        if is_transition { "\u{2014}".into() } else { format!("{:.1}%", r.kv) }, // CACHE: % attached to the number (maintainer 2026-11-09)
        r.cache_pct.map(|c| format!("{:.0}%", c)).unwrap_or_else(|| "\u{2014}".into()),
        r.ctx_k.map(|k| format!("{k}k")).unwrap_or_else(|| "\u{2014}".into()),
        if is_transition {
            match r.tel {
                lsmtop::sampling::TelState::Loading => "loading".into(),
                lsmtop::sampling::TelState::Stopping => "stopping".into(),
                _ => "\u{2014}".into(),
            }
        } else {
            format_accept_cell(r.acc, r.draft_len, wide_accept)
        },
    ]
}

/// (rows, loaded_n, total_n) — table iterates /models status; loaded lanes
/// ride the sampler rows, unloaded show dashes with the status string
/// parked in ACCEPT; `show_all` lists everything. R8 lane-alive: `alive`
/// (caller-owned, sticky) remembers every id that was ever loaded or
/// swapping — those lanes keep a ghost row forever after, so the box never
/// changes size; only a lane set that was never known reads `no model`.
/// focus-pin law (maintainer 2026-11-10): the lane the curve follows rides the
/// TOP LANES row — there its status word reads `loaded`, and that is the
/// focus marker. Other lanes keep listing order; no focus moves nothing.
fn pin_focus_lanes(lanes: &[(String, String)], focus: Option<&str>) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..lanes.len()).collect();
    if let Some(f) = focus {
        if let Some(pos) = idx.iter().position(|&i| lanes[i].0 == f) {
            let id = idx.remove(pos);
            idx.insert(0, id);
        }
    }
    idx
}

fn build_table_rows(
    models: Option<&serde_json::Value>,
    rows: &[lsmtop::sampling::LaneRow],
    show_all: bool,
    jt: Option<&lsmtop::sampling::JournalTotal>,
    alive: &mut Vec<String>,
    focus: Option<&str>,
) -> (Vec<DashRow>, usize, usize) {
    build_table_rows_for_width(models, rows, show_all, jt, alive, focus, false)
}

fn build_table_rows_for_width(
    models: Option<&serde_json::Value>,
    rows: &[lsmtop::sampling::LaneRow],
    show_all: bool,
    jt: Option<&lsmtop::sampling::JournalTotal>,
    alive: &mut Vec<String>,
    focus: Option<&str>,
    wide_accept: bool,
) -> (Vec<DashRow>, usize, usize) {
    let mut out = Vec::new();
    let (mut loaded_n, mut total_n) = (0usize, 0usize);
    // llama-swap answers {"data":[...]} — digging only here (not the bare
    // array fallback) is what made the banner read 1/1 next to  1/11.
    let arr_opt = models.and_then(|m| {
        m.get("data")
            .and_then(|d| d.as_array())
            .or_else(|| m.as_array())
    });
    if let Some(arr) = arr_opt {
        // Pass 1: read the snapshot's truth BEFORE painting (R9, maintainer
        // 2026-11-10): a ghost row exists ONLY while NOTHING is loaded — it
        // holds the box open at idle. Any live lane (loaded OR swapping —
        // a swap is the act of loading, Task-4 name law) evicts every ghost
        // permanently, so the list never rides live+ghost side by side.
        let lanes: Vec<(String, String)> = arr
            .iter()
            .map(|m| {
                let mid = m.get("id").and_then(|v| v.as_str()).unwrap_or("?").to_string();
                let sval = m
                    .get("status")
                    .and_then(|s| s.get("value"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_string();
                (mid, sval)
            })
            .collect();
        // A single llama.cpp lists its model WITHOUT status fields — the
        // presence of a sampler row IS the loaded truth (the server IS its
        // model; there is no unloaded state to paint).
        let is_loaded = |id: &str, s: &str| {
            s == "loaded" || (s == "?" && rows.iter().any(|r| r.model == id))
        };
        let is_swapping = |s: &str| matches!(s, "loading" | "stopping" | "unloading");
        let is_live = |id: &str, s: &str| {
            is_loaded(id, s) || is_swapping(s)
        };
        let live: Vec<&String> = lanes
            .iter()
            .filter(|(id, s)| is_live(id, s))
            .map(|(id, _)| id)
            .collect();
        loaded_n = lanes
            .iter()
            .filter(|(id, s)| is_loaded(id, s))
            .count();
        total_n = lanes.len();
        for (mid, sval) in &lanes {
            if (sval == "loaded" || is_swapping(sval))
                && !alive.contains(mid)
            {
                alive.push(mid.clone());
            }
        }
        if !live.is_empty() {
            // eviction: the box's memory is the CURRENT run, not a museum
            let live_ids: Vec<&str> = live.iter().map(|s| s.as_str()).collect();
            alive.retain(|g| live_ids.contains(&g.as_str()));
        }
        // Pass 2: paint. Live lanes always ride (swapping keeps its name,
        // status word parks in ACCEPT). Cold alive lanes ride only while
        // nothing is live; show_all rides every listed lane. The focused
        // lane is PINNED to the top row (pin_focus_lanes law).
        for &li in &pin_focus_lanes(&lanes, focus) {
            let (mid, sval) = (&lanes[li].0, &lanes[li].1);
            let loaded = is_live(mid, sval);
            let swapping = is_swapping(sval);
            let ghost = !loaded && !swapping && alive.contains(mid);
            if !loaded && !swapping && !show_all && !ghost {
                continue;
            }
            match rows.iter().find(|r| r.model == *mid) {
                Some(r) => out.push(DashRow {
                    cells: table_cells_for_width(r, jt, wide_accept),
                }),
                None => out.push(DashRow {
                    cells: [
                        mid.clone(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(), // TOTAL: unloaded has no live counter
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        sval.clone(),
                    ],
                }),
            }
        }
        // ghosts that VANISHED from this snapshot (a direct llama.cpp router
        // stops listing what it unloaded): they hold the idle box open —
        // and only an idle box (R9).
        if live.is_empty() {
            for g in alive.iter() {
                if lanes.iter().any(|(id, _)| id == g) {
                    continue;
                }
                out.push(DashRow {
                    cells: [
                        g.clone(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "\u{2014}".into(),
                        "idle".into(),
                    ],
                });
            }
        }
    } else {
        // no models endpoint: every sampler row is a live lane
        alive.clear();
        for r in rows {
            total_n += 1;
            loaded_n += 1;
            alive.push(r.model.clone());
            out.push(DashRow {
                cells: table_cells_for_width(r, jt, wide_accept),
            });
        }
    }
    // Nothing alive and nothing loaded — the ONE case that reads `no model`
    // (in the first column, a real row; never a reserved blank line).
    if out.is_empty() {
        out.push(DashRow {
            cells: [
                "no model".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
                "\u{2014}".into(),
            ],
        });
    }
    (out, loaded_n, total_n)
}

fn legend<'a>(title: &'a str, mut parts: Vec<Part<'a>>) -> Legend<'a> {
    // the parts ARE the label-row truth (KV drops avg/max on purpose)
    let _ = &mut parts;
    Legend { title, parts }
}

/// avg/max pair for the throughput graphs (tight, no `now`).
fn avg_max(ring: &lsmtop::hist::Ring, avg: Option<f64>) -> Vec<Part<'static>> {
    let (_avg, max) = ring_stats(ring);
    let mut parts = Vec::new();
    if let Some(a) = avg {
        parts.push(Part::Num("avg", a));
    }
    parts.push(Part::Num("max", max));
    parts
}

/// GEN label extras (maintainer 2026-11-07): current n_gen as % of the real
/// output room = ctx minus this task's prompt. Journal truth only.
fn effective_journal_busy(active: bool, jtot: Option<&lsmtop::sampling::JournalTotal>) -> bool {
    active && jtot.map(|j| j.decoding || j.prompt_n.is_some()).unwrap_or(false)
}

/// L5: from one scrape's payload, the engine's own "is any slot working"
/// verdict. `None` = unknown shape — must NEVER be read as idle (guessing
/// idle would evict live totals on a scrape-format quirk).
fn slots_busy_from_sample(data: &SampleData) -> Option<bool> {
    use lsmtop::sampling::slots_report_processing;
    match data {
        SampleData::Server(ss) => slots_report_processing(ss.slots.as_ref()),
        SampleData::Router(rs) => {
            // busy anywhere ⇒ busy; a single silent lane blocks the
            // positive-idle verdict (no guessing); all arrays known-idle ⇒ idle
            let mut unknown = false;
            for l in rs.lanes.values() {
                match slots_report_processing(l.slots.as_ref()) {
                    Some(true) => return Some(true),
                    Some(false) => {}       // known-idle lane: contributes nothing
                    None => unknown = true, // silent lane ⇒ verdict is not positive
                }
            }
            if unknown { None } else { Some(false) }
        }
    }
}

/// L5 stale-TOTAL wiring: one scrape's slot verdict against this target's
/// consecutive-idle counter. Returns true when a frozen claim was evicted.
fn reconcile_stale_jtot(
    jtots: &mut HashMap<usize, lsmtop::sampling::JournalTotal>,
    idle: &mut HashMap<usize, i64>,
    ix: usize,
    slots_busy: Option<bool>,
) -> bool {
    match slots_busy {
        Some(true) => {
            // engine busy: the claim might be right — reset the counter
            idle.remove(&ix);
            false
        }
        Some(false) if jtots.contains_key(&ix) => {
            let n = idle.entry(ix).or_insert(0);
            *n += 1;
            let stuck = lsmtop::sampling::journal_total_stuck(jtots.get(&ix), Some(false), *n);
            if stuck {
                jtots.remove(&ix);
                idle.remove(&ix);
            }
            stuck
        }
        // unknown verdict, or nothing to evict: counter untouched
        _ => false,
    }
}

fn gen_pct_of(ctx_k: Option<u64>, jt: Option<lsmtop::sampling::JournalTotal>) -> Option<f64> {
    let j = jt.filter(|j| j.decoding && j.gen.unwrap_or(0.0) > 0.0)?;
    let ctx = ctx_k? as f64 * 1024.0;
    let room = ctx - j.prompt_n.unwrap_or(0.0);
    if room > 0.0 {
        Some((j.gen? / room * 100.0).min(100.0))
    } else {
        None
    }
}

/// Header parity: full-width accent bar, page title centered, live clock
/// right. ONE title bar for the whole app (maintainer 2026-11-07): every screen
/// names itself here — " Settings ", " Journal " — never a second title
/// inside the page or a box title on the journal.
fn draw_header(buf: &mut ratatui::buffer::Buffer, area: Rect, title: &str, theme: &lsmtop::ui::theme::Theme) {
    let bar = style::header_with(theme);
    for x in area.x..area.x + area.width {
        buf[(x, area.y)].set_char(' ').set_style(bar);
    }
    if area.width >= 12 {
        buf.set_string(area.x, area.y, " \u{2b58}", bar);
        let tx = area.x + (area.width.saturating_sub(title.chars().count() as u16)) / 2;
        buf.set_string(tx, area.y, title, bar);
        let clock = chrono::Local::now().format("%H:%M:%S").to_string();
        if area.width > clock.chars().count() as u16 + 6 {
            buf.set_string(
                area.x + area.width - clock.chars().count() as u16 - 1,
                area.y,
                &clock,
                bar,
            );
        }
    }
}

/// Settings label column law: 16 wide ("tick rate 2000ms" is exactly 16),
/// arrow at 0, a space, then buttons/chips start at column 18. The spans
/// AND the hit rects below feed these constants — the mirror trap.
const LBL_W: usize = 16;
const CHIP_COL: u16 = 18;

fn render(rt: &mut Rt, f: &mut ratatui::Frame) {
    rt.hit.clear(); // rebuilt by the draws below (last-frame hit map)
    let full = f.area();
    let theme = rt.config.theme();
    f.buffer_mut().set_style(full, Style::default().fg(theme.fg).bg(theme.bg));
    // C2 (id:9893f8): ONE local/remote verdict for the whole metrics
    // frame — header badge, GPU pane/strip visibility and the journal
    // law all read this, so an endpoint switch (E) re-lays out coherently.
    let frame_is_local =
        target_is_local(&rt.config, rt.target_ix.min(rt.states.len().saturating_sub(1)));
    // ONE title bar: the metrics screen shows the live banner; every other
    // screen just names itself in the same blue/white chrome.
    let head_title: String = if matches!(rt.top(), Screen::Metrics) && full.height >= 5 {
        let t = rt.target();
        let name = t
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("router")
            .to_string();
        let st = rt.ts();
        // L5: the banner counts what THIS target's lanes carry — journal
        // truth is read per target, never globally.
        let jtot_banner = rt.jtots.get(&rt.target_ix);
        let (_, loaded_n, total_n) =
            build_table_rows(st.last_models.as_ref(), &st.sampler.rows, true, jtot_banner, &mut Vec::new(), st.sampler.focus.as_deref());
        let uinfo = rt.unit_infos.get(&rt.target_ix).and_then(|r| r.as_ref().ok());
        let u = uinfo.map(|ui| (ui.active_state.as_str(), ui.main_pid));
        // tightened per the 2026-11-07 pass: the bare count, not "1/11 lanes loaded"
        // C2: a remote target wears the subtle ⇄ remote badge in the bar.
        format!(
            " {name} \u{00b7} {loaded_n}/{total_n} \u{00b7} {}{}{} ",
            banner_detail(u, st.mode),
            engine_badge_for_name(&name, st.engine_id),
            remote_badge(frame_is_local)
        )
    } else {
        match rt.top() {
            Screen::Settings => " Settings ".to_string(),
            Screen::Logs => " Journal ".to_string(),
            Screen::Metrics => " lsmtop ".to_string(),
        }
    };
    let body = if full.height >= 5 {
        draw_header(
            f.buffer_mut(),
            Rect { x: full.x, y: full.y, width: full.width, height: 1 },
            &head_title,
            &theme,
        );
        Rect { x: full.x, y: full.y + 1, width: full.width, height: full.height - 1 }
    } else {
        full
    };
    match rt.top() {
        Screen::Metrics => {
            // v9.15 shell: stats · 4 legend graphs · 8-col table ·
            // hotkeys (the banner rides the header bar now).
            let gopts = graph_opts_from(&rt.opts);
            let gpu_supported =
                lsmtop::gpu::active_provider().backend() != lsmtop::gpu::GpuBackendKind::None;
            // C2 (id:9893f8): remote-LAN alignment — the GPU/APU + MEM row
            // is LOCAL silicon; over HTTP it hides cleanly (its rings are
            // per-target and were never fed, so no stale curve can bleed).
            let vis = [
                rt.opts.value("gen_graph") == "on",
                rt.opts.value("prompt_graph") == "on",
                rt.opts.value("kv_graph") == "on",
                rt.opts.value("gpu_graph") == "on" && gpu_supported && frame_is_local,
            ];
            // v0.7.1: GPU/MEM is a satellite of slot 3 (GPU/APU) — off when
            // gpu_graph is off, whatever the stored toggle says.
            let gpu_mem_on = vis[3] && rt.opts.value("gpu_mem") == "on";
            let sizes = {
                let mv = rt.config.metrics();
                [
                    PaneSize::from_mode(&mv.gen_size),
                    PaneSize::from_mode(&mv.prompt_size),
                    PaneSize::from_mode(&mv.kv_size),
                    PaneSize::from_mode(&mv.gpu_size),
                ]
            };
            // lanes TABLE mode (L cycles, chip `lanes` edits): on = active
            // only, all = every model, off = the pane is GONE (graphs take
            // the space; the shared graph_layout law gets show=false).
            let lmode = rt.config.metrics().lanes;
            let show_lanes = lmode != "off";
            let ti = rt.target_ix.min(rt.states.len() - 1);
            // L5: journal truth for the RENDERED target only — rows fall back
            // to their own slot counters when this target has no live claim.
            let jtot_rows = rt.jtots.get(&ti);
            let st = &mut rt.states[ti];
            let wide_accept = full.width >= 100;
            let (mut rows_dash, _loaded_n, _total_n) = build_table_rows_for_width(
                st.last_models.as_ref(),
                &st.sampler.rows,
                lmode == "all",
                jtot_rows,
                &mut st.lane_alive,
                st.sampler.focus.as_deref(),
                wide_accept,
            );
            if !show_lanes {
                rows_dash.clear();
            }
            let rows_len_win = if show_lanes { rows_dash.len() } else { 0 };
            // C2 (id:9893f8): the GPU%/VRAM/Device stats line under the
            // header is GONE — that hardware truth lives in the device row
            // below the graphs, local targets only (remote = no row at all).
            // maintainer 2026-12-15: graph ON -> device name only (the legend
            // carries the data points); graph OFF -> the folded sheet.
            let dram_gbs = st.sampler.gpu_mem_gbs;
            let hw_sample = rt.states[ti].sampler.gpu_hw.clone();
            let hw_strip = frame_is_local.then(|| {
                local_hw_strip(hw_sample.as_ref(), vis[3], dram_gbs)
            });
            let strip_h = hw_strip_h(hw_strip.is_some());
            // G2: the strip is the primary UI — accented letters, each a
            // mouse target, no focus mode anywhere.
            let strip_toks: Vec<StripTok> = metrics_strip();
            let (stext, strip_cols) = strip_layout(&strip_toks);
            // B4/G1: pane size law against the live body; the journal
            // flexes before graphs lose their per-pane minimums. Tiers are
            // FIXED row counts (four/ten) — nothing about the newest line
            // may change the dashboard's flow anymore.
            // C2 remote law: auto-collapse the pane unless an explicit
            // --log-file / "log_file" feeds it — the local journalctl is
            // not the remote host's journal. The Journal strip word rides
            // fully dim as a hint in that state.
            let jmode = rt.config.metrics().journal;
            let log_override = rt.cli_log_file.is_some()
                || !rt
                    .target()
                    .get("log_file")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .is_empty();
            let remote_journal_off = !frame_is_local && !log_override;
            let jh = journal_pane_h(
                body.height,
                if remote_journal_off { "off" } else { &jmode },
                graphs_min(&vis, &sizes).saturating_add(strip_h),
            );
            let journal = if jh > 0 {
                rt.jpane.as_ref().map(|ls| JournalPane {
                    lines: &ls.lines,
                    scroll: ls.scroll,
                })
            } else {
                None
            };
            {
                let ti = rt.target_ix.min(rt.states.len() - 1);
                let gen_avg = rt.states[ti].avg.gen_avg(now_secs());
                let prompt_avg = rt.states[ti].avg.prompt_avg(now_secs());
                let s = &mut rt.states[ti].sampler;
                // label-row extras (maintainer 2026-11-07 law): no 'now' — the
                // value rides the right edge; GEN gains gen%, KV gains
                // hit% + proc%, the GPU line carries its electrical number
                // L5: legend extras read THIS target's claim only.
                let jt = rt.jtots.get(&ti).copied();
                let lane = s.rows.iter().find(|r| r.active).or_else(|| s.rows.first());
                let hit = lane.and_then(|l| l.cache_pct);
                let proc = jt.filter(|j| !j.decoding).and_then(|j| j.prompt_pct);
                let genp = gen_pct_of(lane.and_then(|l| l.ctx_k), jt);
                let clk = s.gpu_clk; // sampled per tick, never per frame (nvidia-smi costs a fork)
                let pwr = s.gpu_pwr;
                // C2 parity legends (id:9893f8): GPU/APU% shows cur/max
                // MHz + pwr (the ~ marks the estimator, cap after the
                // slash); MEM% shows cur/max MHz + GB/s. cur/max clock
                // ratios and DRAM saturation ride the thermal ramp.
                let hw = s.gpu_hw.clone();
                let mut gpu_parts: Vec<Part> = Vec::new();
                if let Some(c) = hw.as_ref().and_then(|h| h.core_mhz).or(clk) {
                    let mx = hw.as_ref().and_then(|h| h.core_max_mhz);
                    let frac = match mx {
                        Some(m) if m > 0.0 => (c / m).clamp(0.0, 1.0),
                        _ => 0.0,
                    };
                    gpu_parts.push(Part::RawHeat("clk", fmt_clk(c, mx), frac));
                }
                if let Some(wv) = hw.as_ref().and_then(|h| h.power_w).or(pwr) {
                    let cap = hw.as_ref().and_then(|h| h.power_cap_w);
                    let est = hw.as_ref().map(|h| h.power_estimated).unwrap_or(false);
                    let frac = match cap {
                        Some(cp) if cp > 0.0 => (wv / cp).clamp(0.0, 1.0),
                        _ => 0.0,
                    };
                    let txt = match (est, cap) {
                        (true, Some(cp)) => format!("~{wv:.0}W/{cp:.0}W"),
                        (true, None) => format!("~{wv:.0}W"),
                        (false, Some(cp)) => format!("{wv:.0}W/{cp:.0}W"),
                        (false, None) => format!("{wv:.0}W"),
                    };
                    gpu_parts.push(Part::RawHeat("pwr", txt, frac));
                }
                // maintainer 2026-12-15 — graph ON: the labels carry the data
                // points, so the device row below the graphs stays
                // device-name only. Temp/VRAM/P-state/fan/throttle join
                // clk+power here; the dense row (graph OFF) folds the same
                // numbers into one line instead — every fact lives in
                // exactly one place either way.
                if let Some(tc) = hw.as_ref().and_then(|h| h.temp_c) {
                    gpu_parts.push(Part::RawHeat(
                        "temp",
                        format!("{tc:.0}\u{00b0}C"),
                        temp_frac(tc),
                    ));
                }
                if let Some((u, t)) = lsmtop::gpu::vram_gib() {
                    let frac = if t > 0.0 { u / t } else { 0.0 };
                    gpu_parts.push(Part::RawHeat("vram", format!("{u:.1}/{t:.1}GiB"), frac));
                }
                if let Some(p) = hw.as_ref().and_then(|h| h.pstate.as_ref()) {
                    gpu_parts.push(Part::Raw("pstate", p.clone()));
                }
                if let Some(f) = hw.as_ref().and_then(|h| h.fan_pct) {
                    gpu_parts.push(Part::Raw("fan", format!("{f:.0}%")));
                }
                if let Some(true) = hw.as_ref().and_then(|h| h.throttle) {
                    gpu_parts.push(Part::RawHeat("thr", "\u{25b2}THROTTLE".to_string(), 1.0));
                }
                let mut mem_parts: Vec<Part> = Vec::new();
                if let Some(m) = hw.as_ref().and_then(|h| h.mem_mhz) {
                    let mx = hw.as_ref().and_then(|h| h.mem_max_mhz);
                    let frac = match mx {
                        Some(x) if x > 0.0 => (m / x).clamp(0.0, 1.0),
                        _ => 0.0,
                    };
                    mem_parts.push(Part::RawHeat("clk", fmt_clk(m, mx), frac));
                }
                if let Some(g) = s.gpu_mem_gbs {
                    let frac = s
                        .gpu_mem_pct
                        .map(|p| (p / 100.0).clamp(0.0, 1.0))
                        .unwrap_or(0.0);
                    mem_parts.push(Part::RawHeat("dram", format!("{g:.1}GB/s"), frac));
                }
                let apu_mem_widget = gpu_mem_on
                    .then_some((&s.apu_mem, legend("MEM %", mem_parts)));
                let w = DashboardWidget {
            seam: s.seam_back,
                    hotkeys: &stext,
                    hotkey_toks: &strip_toks,
                    opts: gopts,
                    tick: s.polls,
                    tick_ms: rt.config.tick_ms() as u64,
                    gen: &s.gen,
                    gen_leaky: &mut s.gen_leaky,
                    gen_legend: legend(
                        "GEN t/s",
                        [
                            avg_max(&s.gen, gen_avg),
                            genp.map(|p| vec![Part::Pct("gen", p)]).unwrap_or_default(),
                        ]
                        .concat(),
                    ),
                    prompt: &s.prompt,
                    prompt_leaky: &mut s.prompt_leaky,
                    prompt_legend: legend("PROMPT t/s", avg_max(&s.prompt, prompt_avg)),
                    kv: &s.kv,
                    kv_legend: legend(
                        "KV\u{2248} %",
                        [
                            hit.map(|h| Part::Pct("hit", h)),
                            proc.map(|pr| Part::Pct("proc", pr * 100.0)),
                        ]
                        .into_iter()
                        .flatten()
                        .collect(),
                    ),
                    kv_multi: (s.slot_kv.len() >= 2).then(|| {
                        lsmtop::ui::dashboard::KvMulti {
                            mode: lsmtop::ui::dashboard::KvMode::parse(&rt.opts.value("kv_mode")),
                            slot_rings: &s.slot_kv,
                            share_rings: &s.slot_kv_share,
                            static_split: s.slot_kv_static_split,
                        }
                    }),
                    apu: &s.apu,
                    apu_legend: legend(apu_title(), gpu_parts),
                    apu_mem: apu_mem_widget,
                    hw_strip,
                    journal_dim: remote_journal_off,
                    vis,
                    sizes,
                    graph_scroll: rt.graph_scroll,
                    show_lanes,
                    journal,
                    journal_h: jh,
                    rows: rows_dash,
                    scale: lsmtop::ui::dashboard::ScalePos::parse(&rt.config.metrics().scale),
                    section_order: rt.config.section_order(),
                    graph_order: rt.config.graph_order(),
                };
                w.render_themed(body, f.buffer_mut(), &theme);
            }
            // B2/G1: snapshot the graphs window for wheel scrolling — the
            // SAME shared geometry functions the widget uses (dash_avail_h
            // / graphs_rect / journal_pane_rect); drift = wheel pans the
            // wrong band (the B4 mirror trap).
            {
                let avail = dash_avail_h(body.height, jh, strip_h);
                let (content, table_h, gh) = graph_layout(
                    avail,
                    rows_len_win as u16,
                    graphs_min(&vis, &sizes),
                    show_lanes,
                );
                let (lanes_w, graphs_w, jpane_w) =
                    sections_rects(body, table_h, gh, strip_h, jh, &rt.config.section_order());
                let _ = lanes_w;
                rt.jpane_win = jpane_w;
                rt.graphs_win = Some((graphs_w, content.saturating_sub(gh)));
            }
            // G2: every strip WORD is a mouse target (btop style: the
            // hotkey letter is inside the word); columns come from
            // strip_layout — the same source that painted the strip.
            {
                let row = body.y + body.height.saturating_sub(1);
                for (t, (start, _hot, key)) in strip_toks.iter().zip(&strip_cols) {
                    rt.hit.push((
                        Rect::new(body.x + start, row, t.label.chars().count() as u16, 1),
                        Hit::Key(KeyCode::Char(*key)),
                    ));
                }
            }
        }
        Screen::Settings => {
            // Options screen, 2026-11-07 law: no text fields left (the
            // server/HF settings left with their features). The ring walks
            // the TICK row + every option chip row, one BLANK line between
            // rows, all buttons share the blue/white button doctrine.
            let n_opts = rt.opts.rows.len();
            let n_rows = 3 + n_opts; // ring rows: tick + options + both lists
            let se0 = rt.setst.clone().unwrap_or_default();
            let vis = body.height.saturating_sub(1); // footer row excluded
            let span = set_focus_rows(se0.focus, n_opts);
            // +8: the two list blocks add a header row beyond their
            // blanks, and the tail gets two padding rows (maintainer 2026-12-16:
            // the list keeps growing — the last row must scroll clear)
            let content_len = (2 + 2 * n_rows + 8) as u16;
            // maintainer 2026-12-16: focus-follow fires ONLY when the selection
            // moved (keys or a row click) — pinning the view to the focused
            // row every frame meant the mouse wheel could never pan past
            // it. Otherwise the wheel owns the view; just clamp.
            let scroll = if se0.fseen != se0.focus {
                follow_scroll(se0.scroll, span, vis.max(1), content_len)
            } else {
                clamp_scroll(se0.scroll, content_len, vis)
            };
            if let Some(se) = rt.setst.as_mut() {
                se.scroll = scroll;
                se.fseen = se.focus;
            }
            let se = rt.setst.clone().unwrap_or_default();
            let mut lines: Vec<Line> = Vec::new();
            lines.push(Line::styled(
                "  Metrics".to_string(),
                Style::default().fg(theme.fg_bright).add_modifier(Modifier::BOLD),
            ));
            lines.push(Line::from(""));
            let mut opt_rows: Vec<u16> = Vec::new();

            // ROW 0 of the ring: Tick rate — a number field the keys never
            // type into; `ms` is painted with the value, and the two small
            // buttons do the stepping.
            {
                let focused = se.focus == 0;
                let lstyle = if focused { style::focus_label_with(&theme) } else { Style::default().fg(theme.fg) };
                let ms = rt.config.tick_ms();
                let mut spans = vec![
                    Span::styled(if focused { "\u{25b8}" } else { " " }, lstyle),
                    Span::styled(format!("{:>1$}", "tick rate", LBL_W), lstyle),
                    Span::styled(" ", Style::default()),
                ];
                for (i, (txt, st)) in [
                    (
                        "[ + ]".to_string(),
                        style::plus_with(focused && se.tick_sel == 0, &theme),
                    ),
                    (
                        "[ - ]".to_string(),
                        style::minus_with(focused && se.tick_sel == 1, &theme),
                    ),
                ]
                .iter()
                .enumerate()
                {
                    if i > 0 {
                        spans.push(Span::styled(" ", Style::default()));
                    }
                    spans.push(Span::styled(txt.clone(), *st));
                }
                // value rides to the RIGHT of the buttons (maintainer
                // 2026-11-07): the row reads  tick rate [ + ] [ - ] 1000ms
                // T2: tick-rate value rides plain at all times — no focus-style
                // highlight on the ms suffix; only buttons wear the row-color.
                spans.push(Span::styled(format!("   {ms}ms"), Style::default().fg(theme.fg)));
                opt_rows.push(lines.len() as u16);
                lines.push(Line::from(spans));
                lines.push(Line::from(""));
            }
            for (i, row) in rt.opts.rows.iter().enumerate() {
                let focused = se.focus == 1 + i;
                let lstyle = if focused { style::focus_label_with(&theme) } else { Style::default().fg(theme.fg) };
                let base = if row.disabled {
                    style::button_disabled_with(&theme)
                } else {
                    Style::default()
                };
                let mut spans = vec![
                    Span::styled(if focused { "\u{25b8}" } else { " " }, lstyle),
                    Span::styled(format!("{:>1$}", row.key, LBL_W), lstyle),
                    Span::styled(" ", base),
                ];
                for (j, v) in row.values.iter().enumerate() {
                    // button doctrine: EVERY bracketed value is lit (white on
                    // muted blue); the active one is the title-bar blue/white
                    // combo (REVERSED = visible everywhere, harness included)
                    let st = if j == row.active && !row.disabled {
                        style::button_active_with(&theme)
                    } else {
                        style::button_with(&theme).patch(base)
                    };
                    spans.push(Span::styled(format!("[ {} ]", v), st));
                    if j + 1 < row.values.len() {
                        spans.push(Span::styled(" ", base));
                    }
                }
                opt_rows.push(lines.len() as u16);
                lines.push(Line::from(spans));
                lines.push(Line::from("")); // one space line between options
            }
            // unified Layout order list (lsmtop:5c6d06): lanes, graphs, and
            // journal in one ordered list — ←/→ pick, j/k move, J/K to ends.
            let layout_ix = 1 + n_opts; // ring index of the list
            let order = rt.config.layout_order();
            let dimst = Style::default().add_modifier(Modifier::DIM);
            lines.push(Line::styled(
                "  Layout order".to_string(),
                Style::default().fg(theme.fg_bright).add_modifier(Modifier::BOLD),
            ));
            let mut lay_rows: Vec<u16> = Vec::new();
            for (i, item) in order.iter().enumerate() {
                let hot = se.focus == layout_ix && se.sect_sel == i;
                let lstyle = if se.focus == layout_ix {
                    style::focus_label_with(&theme)
                } else {
                    Style::default().fg(theme.fg)
                };
                let mut spans = vec![
                    Span::styled(
                        if hot { "\u{25b8}" } else { " " },
                        if hot { style::focus_label_with(&theme) } else { dimst },
                    ),
                    Span::styled(format!("  {}. ", i + 1), lstyle),
                    Span::styled(item.name().to_string(), lstyle),
                ];
                if se.focus == layout_ix && i == 0 {
                    spans.push(Span::styled(
                        "    \u{2190}/\u{2192} pick \u{b7} j/k move \u{b7} J/K to ends",
                        dimst,
                    ));
                }
                lay_rows.push(lines.len() as u16);
                lines.push(Line::from(spans));
            }
            // tail padding: the last row scrolls clear of the hint line
            lines.push(Line::from(""));
            lines.push(Line::from(""));
            f.render_widget(
                Paragraph::new(lines).scroll((scroll, 0)),
                Rect { x: body.x, y: body.y, width: body.width, height: vis },
            );
            // mouse hits — content rows shifted UP by the scroll, clipped to
            // the visible window (a rect above the fold must not eat clicks)
            let win = |cy: u16| -> Option<u16> {
                if cy < scroll || cy >= scroll + vis {
                    None
                } else {
                    Some(body.y + cy - scroll)
                }
            };
            // Row-focus rects go FIRST; chip/button rects are pushed after
            // and win the rposition() match in hit_at.
            for (ix, ry) in opt_rows.iter().enumerate() {
                if let Some(y) = win(*ry) {
                    rt.hit.push((
                        Rect { x: body.x, y, width: body.width, height: 1 },
                        Hit::RowFocus(ix),
                    ));
                }
            }
            // layout rows: focus the list, and the deeper rect picks the
            // entry (pushed after RowFocus so rposition() prefers it)
            for (i, ry) in lay_rows.iter().enumerate() {
                if let Some(y) = win(*ry) {
                    rt.hit.push((
                        Rect { x: body.x, y, width: body.width, height: 1 },
                        Hit::RowFocus(layout_ix),
                    ));
                    rt.hit.push((
                        Rect { x: body.x, y, width: body.width, height: 1 },
                        Hit::SectRow(i),
                    ));
                }
            }
            // tick row buttons at CHIP_COL (the mirror trap: paint and hit
            // come from the same constants)
            if let Some(y) = win(opt_rows[0]) {
                for (i, dir) in [(0usize, 1isize), (1, -1)].iter() {
                    let x = body.x + CHIP_COL + (*i as u16) * 6;
                    rt.hit.push((Rect { x, y, width: 5, height: 1 }, Hit::TickBtn(*dir)));
                }
            }
            for (i, row) in rt.opts.rows.iter().enumerate() {
                let ry = match win(opt_rows[1 + i]) {
                    Some(y) => y,
                    None => continue,
                };
                let mut cx = body.x + CHIP_COL;
                for (j, v) in row.values.iter().enumerate() {
                    let lw = v.chars().count() as u16 + 4;
                    if cx + lw > body.x + body.width {
                        break;
                    }
                    rt.hit.push((
                        Rect { x: cx, y: ry, width: lw, height: 1 },
                        Hit::OptsChip(i, j),
                    ));
                    cx += lw + 1;
                }
            }
            // footer via the shared strip: back is esc AND q; the chips and
            // the tick value save the moment they change — no save talk
            let foot = [
                FootTok { hot: "esc/q", label: " Back", key: Some(KeyCode::Esc) },
                FootTok {
                    hot: "\u{2191}\u{2193}",
                    label: " Select",
                    key: Some(KeyCode::Down),
                },
                FootTok { hot: "enter", label: " Pick", key: Some(KeyCode::Enter) },
            ];
            let hits =
                strip::draw_foot_themed(f.buffer_mut(), body.x, body.y + vis, body.width, &foot, &theme);
            rt.hit.extend(hits.into_iter().map(|(r, k)| (r, Hit::Key(k))));
        }
        Screen::Logs => {
            // Full-screen journal: bare rows (no box, no second Clear hint
            // — the title bar and the bottom strip carry the chrome).
            if let Some(ls) = rt.logs.as_ref() {
                // R2: the back hint lives in the bottom strip, left-most,
                // like every other screen.
                let logs_area = Rect { height: body.height.saturating_sub(1), ..body };
                f.render_widget(LogsWidget(ls), logs_area);
            }
            // hot strip: j CLOSES the full screen (cycle continues, maintainer:
            // "esc Back is no longer needed"), so j rides the hot glyphs;
            // the click dispatches Esc, its equivalent.
            let toks = [
                FootTok { hot: "esc/q/j", label: " Back", key: Some(KeyCode::Esc) },
                FootTok { hot: "c", label: " Clear", key: Some(KeyCode::Char('c')) },
            ];
            let fy = body.y + body.height.saturating_sub(1);
            let hits = strip::draw_foot_themed(f.buffer_mut(), body.x, fy, body.width, &toks, &theme);
            rt.hit.extend(hits.into_iter().map(|(r, k)| (r, Hit::Key(k))));
        }
    }
}

#[cfg(test)]
mod shell_tests {
    //! Settings is hotkey-first with NO text fields; the hit map must
    //! resolve to the widget the pixels show; the tick repeat gate must
    //! behave like a hold (one step on tap, delayed glide on hold).
    use super::*;

    fn sk(k: SetKey) -> SetKey {
        k
    }

    #[test]
    fn route_covers_ring_activate_and_dir() {
        const N: usize = 14;
        // tick row (0): enter fires the highlighted button, arrows slide it
        assert_eq!(route_settings(&sk(SetKey::Activate), 0, N), Route::TickPress);
        assert_eq!(route_settings(&sk(SetKey::ChipDir(1)), 0, N), Route::TickSel(1));
        assert_eq!(route_settings(&sk(SetKey::ChipDir(-1)), 0, N), Route::TickSel(-1));
        // option rows (1+): enter cycles forward, arrows cycle by one
        assert_eq!(route_settings(&sk(SetKey::Activate), 1, N), Route::CycleChip(1));
        assert_eq!(route_settings(&sk(SetKey::ChipDir(-1)), 12, N), Route::CycleChip(-1));
        // the layout-order list (ring row N+1): arrows pick, j/k/J/K move
        assert_eq!(route_settings(&sk(SetKey::ChipDir(1)), 15, N), Route::SectSel(1));
        assert_eq!(route_settings(&sk(SetKey::Activate), 15, N), Route::Ignore);
        assert_eq!(route_settings(&sk(SetKey::Char('j')), 15, N), Route::SectMove(1));
        assert_eq!(route_settings(&sk(SetKey::Char('k')), 15, N), Route::SectMove(-1));
        assert_eq!(route_settings(&sk(SetKey::Char('J')), 15, N), Route::SectEnd(false));
        assert_eq!(route_settings(&sk(SetKey::Char('K')), 15, N), Route::SectEnd(true));
        // the graph-order list (ring row N+2) routes the same way
        assert_eq!(route_settings(&sk(SetKey::ChipDir(1)), 16, N), Route::SectSel(1));
        assert_eq!(route_settings(&sk(SetKey::Char('k')), 16, N), Route::SectMove(-1));
        assert_eq!(route_settings(&sk(SetKey::Char('J')), 16, N), Route::SectEnd(false));
        // the same letters do nothing on a chip row
        assert_eq!(route_settings(&sk(SetKey::Char('j')), 1, N), Route::Ignore);
        // ring + q
        assert_eq!(route_settings(&sk(SetKey::NextField), 0, N), Route::Move(1));
        assert_eq!(route_settings(&sk(SetKey::PrevField), 0, N), Route::Move(-1));
        assert_eq!(route_settings(&sk(SetKey::Char('q')), 0, N), Route::EscBack);
        assert_eq!(route_settings(&sk(SetKey::Char('m')), 0, N), Route::Ignore);
    }
    #[test]
    fn settings_row_law_has_a_blank_between_rows() {
        // row f lives at 2+2f: every option row is followed by a blank
        assert_eq!(set_focus_rows(0, 14), (2, 2));
        assert_eq!(set_focus_rows(1, 14), (4, 4));
        assert_eq!(set_focus_rows(14, 14), (30, 30));
        // the unified layout-order list (focus 15) spans its 6 rows (33..=38)
        assert_eq!(set_focus_rows(15, 14), (33, 38));
    }

    #[test]
    fn settings_scroll_follow_and_clamp() {
        // focus below the window pulls the scroll down (minimal: line 30
        // rides the LAST row of a 10-row window -> sc 21); above pulls it up
        assert_eq!(follow_scroll(0, (30, 30), 10, 32), 21);
        assert_eq!(follow_scroll(22, (30, 30), 10, 32), 22);
        assert_eq!(follow_scroll(12, (2, 2), 10, 32), 2);
        // clamp: never scroll past the content bottom
        assert_eq!(clamp_scroll(99, 32, 10), 22);
        assert_eq!(clamp_scroll(5, 32, 40), 0); // content fits -> no scroll
    }

    #[test]
    fn up_down_ring_includes_the_tick_row_and_every_option() {
        // ring math is applied in the handler as
        // (focus + d).rem_euclid(1 + n_opts)
        let n = (1 + lsmtop::ui::opts::ROW_KEYS.len()) as isize;
        let mut focus = 0usize;
        for _ in 0..n {
            focus = ((focus as isize - 1).rem_euclid(n)) as usize;
        }
        assert_eq!(focus, 0);
        assert_eq!(((n - 1 + 1).rem_euclid(n)) as usize, 0); // last row wraps back
    }

    #[test]
    fn hit_map_resolves_inside_only() {
        let r = Rect { x: 2, y: 3, width: 10, height: 1 };
        let hits = vec![(r, Hit::RowFocus(0))];
        assert_eq!(hit_at(&hits, 2, 3), Some(0));
        assert_eq!(hit_at(&hits, 11, 3), Some(0));
        assert_eq!(hit_at(&hits, 12, 3), None);
        assert_eq!(hit_at(&hits, 2, 4), None);
    }

    #[test]
    fn tick_gate_taps_apply_holds_glide() {
        // a single tap: applies immediately
        let mut g = None;
        assert!(step_gate_allow(1000, &mut g, 1));
        // terminal repeats right away: swallowed (fine tuning = one step)
        for t in [1033, 1066, 1099, 1132, 1199, 1266] {
            assert!(!step_gate_allow(t, &mut g, 1), "repeat at {t} must be swallowed");
        }
        // hold passes the 300 ms delay: repeats start, throttled to one/GAP
        assert!(step_gate_allow(1301, &mut g, 1), "delay elapsed -> apply");
        assert!(!step_gate_allow(1334, &mut g, 1), "inside the GAP throttle");
        assert!(step_gate_allow(1381, &mut g, 1), "past the GAP -> glide");
        // release silence > COALESCE (crisp double-tap at 200 ms), applies at once
        assert!(step_gate_allow(1582, &mut g, 1));
        // direction flip always re-arms the first-press rule
        assert!(step_gate_allow(1587, &mut g, -1));
    }

    #[test]
    fn tick_bounds_are_the_grid_ends() {
        // 500..5000 in 50 steps: bound presses are no-ops (None), not wraps
        assert_eq!(tick_step_from(500, -1), None);
        assert_eq!(tick_step_from(500, 1), Some(550));
        assert_eq!(tick_step_from(5000, 1), None);
        assert_eq!(tick_step_from(5000, -1), Some(4950));
        assert_eq!(lsmtop::config::normalize_tick_ms(123), 500);
        assert_eq!(lsmtop::config::normalize_tick_ms(99999), 5000);
        assert_eq!(lsmtop::config::normalize_tick_ms(2037), 2050);
        assert_eq!(lsmtop::config::normalize_tick_ms(2024), 2000);
    }
}

// ANTI-FIXTURE GATE (maintainer 2026-11-09): the dashboard snapshots hand-build
// DashRow cell strings and therefore prove geometry only. THESE asserts are
// the only proof that the REAL table_cells() output carries the 2026-11-09
// unit law (units ride PROMPT/GEN/CACHE cells; falsy -> em dash).
#[cfg(test)]
mod cell_format_tests {
    use super::table_cells;
    use lsmtop::sampling::{JournalTotal, LaneRow};

    fn row() -> LaneRow {
        LaneRow {
            port: 8081,
            model: "gemma".into(),
            gen_ts: 45.23,
            prompt_ts: 610.4,
            cache_pct: Some(82.0),
            kv: 33.0,
            active: true,
            act: "1".into(),
            ctx_k: Some(128),
            acc: Some(71.0),
            draft_len: None,
            total_tk: Some(812.0),
            tel: lsmtop::sampling::TelState::default(),
            moe: None,
            slot_kv_pcts: Vec::new(),
            slot_kv_share_pcts: Vec::new(),
            kv_static_split: false,
        }
    }

    #[test]
    fn live_lane_cells_carry_units() {
        // A live run's slot counters ARE the running total — no journal,
        // no blank (maintainer 2026-11-10: TOTAL never renders empty while the
        // lane counts tokens).
        assert_eq!(
            table_cells(&row(), None),
            ["gemma", "1", "610t/s", "812", "45.2t/s", "33.0%", "82%", "128k", "71%"]
        );
    }
    #[test]
    fn missing_telemetry_lane_wears_an_explicit_marker() {
        // id:26ae0c: a loaded lane whose telemetry route answered 404/
        // timeout wears a concise marker instead of silent blank dashes
        // (user report: mistral-5-nano session, nemochonk child served
        // neither /slots nor /metrics pre-306ea2f). The healthy-lane
        // negative control is live_lane_cells_carry_units (tel defaults to
        // Ok -> no suffix, cells unchanged).
        let mut r = row();
        r.tel = lsmtop::sampling::TelState::NoTel;
        assert_eq!(table_cells(&r, None)[0], "gemma \u{00b7} no-tel");
        let mut r = row();
        r.tel = lsmtop::sampling::TelState::NoSlots;
        assert_eq!(table_cells(&r, None)[0], "gemma \u{00b7} no-slots");
        let mut r = row();
        r.tel = lsmtop::sampling::TelState::NoMetrics;
        assert_eq!(table_cells(&r, None)[0], "gemma \u{00b7} no-prom");
        let mut r = row();
        r.tel = lsmtop::sampling::TelState::Loading;
        let c = table_cells(&r, None);
        assert_eq!(c[0], "gemma \u{00b7} loading");
        assert_eq!(c[1], "\u{2014}");
        assert_eq!(c[5], "\u{2014}");
        assert_eq!(c[8], "loading");
        let mut r = row();
        r.tel = lsmtop::sampling::TelState::Stopping;
        let c = table_cells(&r, None);
        assert_eq!(c[0], "gemma \u{00b7} stopping");
        assert_eq!(c[1], "\u{2014}");
        assert_eq!(c[5], "\u{2014}");
        assert_eq!(c[8], "stopping");
    }

    #[test]
    fn prompt_tier_prints_kt_s() {
        let mut r = row();
        r.prompt_ts = 1240.0;
        assert_eq!(table_cells(&r, None)[2], "1.2kt/s");
    }

    #[test]
    fn idle_lane_is_all_dashes_except_zero_cache() {
        let mut r = row();
        r.gen_ts = 0.0;
        r.prompt_ts = 0.0;
        r.cache_pct = None;
        r.kv = 0.0;
        r.ctx_k = None;
        r.acc = None;
        r.total_tk = None; // nothing live/cold never counts (B1 blank law)
        assert_eq!(
            table_cells(&r, None),
            ["gemma", "1", "\u{2014}", "\u{2014}", "\u{2014}", "0.0%", "\u{2014}", "\u{2014}", "\u{2014}"]
        );
    }

    #[test]
    fn journal_total_rides_between_prompt_and_gen() {
        let jt = JournalTotal { decoding: true, gen: Some(812.0), prompt_n: None, prompt_pct: None };
        assert_eq!(table_cells(&row(), Some(&jt))[3], "812");
        let jt = JournalTotal {
            decoding: false,
            gen: None,
            prompt_n: Some(2048.0),
            prompt_pct: Some(0.5),
        };
        assert_eq!(table_cells(&row(), Some(&jt))[3], "2048 50%");
    }

    #[test]
    fn accept_cell_shows_draft_len_only_when_width_allows() {
        let mut r = row();
        r.acc = Some(75.0);
        r.draft_len = Some(3.4);
        assert_eq!(super::table_cells_for_width(&r, None, false)[8], "75%");
        assert_eq!(super::table_cells_for_width(&r, None, true)[8], "75% (3.4)");
        r.draft_len = None;
        assert_eq!(super::table_cells_for_width(&r, None, true)[8], "75%");
    }

    #[test]
    fn accept_cell_clamps_over_100_and_guards_draft_len() {
        // id:a6f085 — display-layer defense: never paint >100% or a bogus
        // DSV4.1 DSpark per-request draft-length ratio (158.3) in ACCEPT.
        assert_eq!(super::format_accept_cell(Some(158.3), None, false), "100%");
        assert_eq!(super::format_accept_cell(Some(-5.0), None, false), "0%");
        assert_eq!(super::format_accept_cell(Some(f64::NAN), None, false), "\u{2014}");
        assert_eq!(super::format_accept_cell(Some(75.0), Some(158.3), true), "75%");
        assert_eq!(super::format_accept_cell(Some(75.0), Some(f64::INFINITY), true), "75%");
        assert_eq!(super::format_accept_cell(Some(75.0), Some(3.4), true), "75% (3.4)");
    }
}

// Task 4 (maintainer 2026-11-09): the LANES bar reserves a status line —
// R8 LANE-ALIVE LAW (supersedes R7's reserved status line): a lane that
// was loaded once keeps a ghost row after unload so the LANES box never
// resizes; `no model` rides the first column only when nothing is known.
#[cfg(test)]
mod lane_alive_tests {
    use super::{build_table_rows, pin_focus_lanes};
    use serde_json::json;

    #[test]
    fn a_loaded_lane_never_leaves_the_box() {
        let mut alive = Vec::new();
        let loaded = json!({"data":[{"id":"a","status":{"value":"loaded"}}]});
        let (rows, l, t) = build_table_rows(Some(&loaded), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1);
        assert_eq!((l, t), (1, 1));
        // the model unloads AND vanishes from the listing (direct llama.cpp
        // router): the ghost row keeps the box the same size (R8, maintainer)
        let gone = json!({"data":[]});
        let (rows, l, t) = build_table_rows(Some(&gone), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1, "ghost row keeps the box size");
        assert_eq!(rows[0].cells[0], "a");
        assert_eq!(rows[0].cells[8], "idle");
        assert_eq!((l, t), (0, 0));
        // show_all must not paint the ghost twice
        let (rows, _, _) = build_table_rows(Some(&gone), &[], true, None, &mut alive, None);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn listed_ghost_rides_the_engines_own_word() {
        let mut alive = Vec::new();
        let loaded = json!({"data":[{"id":"a","status":{"value":"loaded"}}]});
        build_table_rows(Some(&loaded), &[], false, None, &mut alive, None);
        // llama-swap keeps listing the model, now cold: the alive lane stays
        // in the normal view carrying the ENGINE's word, not a spare line
        let unload = json!({"data":[{"id":"a","status":{"value":"unloaded"}}]});
        let (rows, l, t) = build_table_rows(Some(&unload), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1, "alive lane stays even though cold");
        assert_eq!(rows[0].cells[0], "a");
        assert_eq!(rows[0].cells[8], "unloaded");
        assert_eq!((l, t), (0, 1));
    }

    #[test]
    fn loading_lane_keeps_name_with_status_in_accept() {
        let mut alive = Vec::new();
        let loading = json!({"data":[{"id":"a","status":{"value":"loading"}}]});
        let (rows, l, _t) = build_table_rows(Some(&loading), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "a");
        assert_eq!(rows[0].cells[8], "loading");
        assert_eq!(l, 0);
    }

    // R9 (maintainer 2026-11-10, live router test): a ghost row exists ONLY
    // while NOTHING is loaded — it holds the box open at idle. The moment a
    // live lane appears, ghosts are EVICTED for good, not just hidden.
    
    #[test]
    fn focused_lane_pins_the_top_row() {
        // pin law (maintainer 2026-11-10): the curve's lane rides the TOP row —
        // its `loaded` word there IS the focus marker; no focus, no move.
        let lanes = vec![
            ("a".to_string(), "loaded".to_string()),
            ("b".to_string(), "loaded".to_string()),
            ("c".to_string(), "unloaded".to_string()),
        ];
        assert_eq!(pin_focus_lanes(&lanes, Some("b")), vec![1, 0, 2]);
        assert_eq!(pin_focus_lanes(&lanes, None), vec![0, 1, 2]);
        assert_eq!(pin_focus_lanes(&lanes, Some("zz")), vec![0, 1, 2]);
        // paint proof: the focused lane is top even when listed second
        let both = json!({"data":[
            {"id":"a","status":{"value":"loaded"}},
            {"id":"b","status":{"value":"loaded"}}]});
        let (rows, _l, _t) =
            build_table_rows(Some(&both), &[], false, None, &mut Vec::new(), Some("b"));
        assert_eq!(rows[0].cells[0], "b", "the curve's lane owns the top row");
        assert_eq!(rows[1].cells[0], "a");
    }

    #[test]
    fn ghost_evicts_when_another_model_loads() {
        let mut alive = Vec::new();
        let a = json!({"data":[{"id":"a","status":{"value":"loaded"}}]});
        build_table_rows(Some(&a), &[], false, None, &mut alive, None);
        // A goes cold, B loads (llama-swap lists both): only B rides the
        // table — one row, not live + persistent ghost.
        let both = json!({"data":[
            {"id":"a","status":{"value":"unloaded"}},
            {"id":"b","status":{"value":"loaded"}}]});
        let (rows, l, t) = build_table_rows(Some(&both), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1, "live lane leaves no room for ghosts");
        assert_eq!(rows[0].cells[0], "b");
        assert_eq!((l, t), (1, 2));
        assert_eq!(alive.as_slice(), &["b".to_string()]);
        // a VANISHED ghost (direct router stopped listing it) is evicted too
        let mut alive2 = vec!["a".to_string()];
        let b_only = json!({"data":[{"id":"b","status":{"value":"loaded"}}]});
        let (rows, _, _) = build_table_rows(Some(&b_only), &[], false, None, &mut alive2, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "b");
        assert_eq!(alive2.as_slice(), &["b".to_string()]);
        // when B later unloads, only B's memory holds the box — A is gone
        let b_cold = json!({"data":[{"id":"b","status":{"value":"unloaded"}}]});
        let (rows, _, _) = build_table_rows(Some(&b_cold), &[], false, None, &mut alive2, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "b");
    }

    #[test]
    fn swapping_lane_is_live_so_ghosts_evict() {
        let mut alive = vec!["a".to_string()];
        // B mid-swap is real activity: A's ghost is evicted, B keeps its
        // name with the status word (Task-4 swap law survives R9)
        let swapping = json!({"data":[
            {"id":"a","status":{"value":"unloaded"}},
            {"id":"b","status":{"value":"loading"}}]});
        let (rows, _, _) = build_table_rows(Some(&swapping), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "b");
        assert_eq!(rows[0].cells[8], "loading");
        assert_eq!(alive.as_slice(), &["b".to_string()]);

        // stopping is also live: keeps its row visible and evicts stale ghosts.
        let mut alive2 = vec!["a".to_string()];
        let stopping = json!({"data":[
            {"id":"a","status":{"value":"unloaded"}},
            {"id":"old","status":{"value":"stopping"}}]});
        let (rows, _, _) = build_table_rows(Some(&stopping), &[], false, None, &mut alive2, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "old");
        assert_eq!(rows[0].cells[8], "stopping");
        assert_eq!(alive2.as_slice(), &["old".to_string()]);

        // When Sampler supplies lifecycle LaneRows, middle-dot markers render cleanly.
        let mut load_row = one_row("Qwen3.8");
        load_row.tel = lsmtop::sampling::TelState::Loading;
        let mut stop_row = one_row("Old");
        stop_row.tel = lsmtop::sampling::TelState::Stopping;
        let models = json!({"data":[
            {"id":"Qwen3.8","status":{"value":"loading"}},
            {"id":"Old","status":{"value":"stopping"}}]});
        let (rows, l, t) =
            build_table_rows(Some(&models), &[load_row, stop_row], false, None, &mut Vec::new(), None);
        assert_eq!((l, t), (0, 2));
        assert_eq!(rows[0].cells[0], "Qwen3.8 \u{00b7} loading");
        assert_eq!(rows[0].cells[8], "loading");
        assert_eq!(rows[1].cells[0], "Old \u{00b7} stopping");
        assert_eq!(rows[1].cells[8], "stopping");
    }

    #[test]
    fn nothing_known_reads_no_model_in_first_column() {
        let mut alive = Vec::new();
        let empty = json!({"data":[]});
        let (rows, _, _) = build_table_rows(Some(&empty), &[], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0], "no model");
        // a cold never-loaded catalogue is NOT a known lane: still no model
        let cold = json!({"data":[{"id":"z","status":{"value":"unloaded"}}]});
        let (rows, _, _) = build_table_rows(Some(&cold), &[], false, None, &mut alive, None);
        assert_eq!(rows[0].cells[0], "no model");
    }

    // Phase 1 (single llama.cpp): a bare instance lists its model WITHOUT
    // status fields; the sampler row IS the loaded truth — the table must
    // never read `no model` beside a live single-instance row.
    fn one_row(model: &str) -> lsmtop::sampling::LaneRow {
        lsmtop::sampling::LaneRow {
            port: 0,
            model: model.into(),
            gen_ts: 0.0,
            prompt_ts: 0.0,
            cache_pct: None,
            kv: 0.0,
            active: true,
            act: "0".into(),
            ctx_k: None,
            acc: None,
            draft_len: None,
            total_tk: None,
            tel: lsmtop::sampling::TelState::default(),
            moe: None,
            slot_kv_pcts: Vec::new(),
            slot_kv_share_pcts: Vec::new(),
            kv_static_split: false,
        }
    }

    #[test]
    fn single_instance_listing_with_live_row_counts_loaded() {
        let mut alive = Vec::new();
        let models = json!({"object":"list","data":[
            {"id":"gemma-3-12b","object":"model"}]});
        let r = one_row("gemma-3-12b");
        let (rows, l, t) = build_table_rows(Some(&models), &[r], false, None, &mut alive, None);
        assert_eq!(rows.len(), 1, "status-less listing paints its row");
        assert_eq!(rows[0].cells[0], "gemma-3-12b");
        assert_eq!((l, t), (1, 1), "banner reads 1/1, not 0/1");
        // a status-less entry WITHOUT a sampler row is not evidence:
        let (rows, l, _) = build_table_rows(Some(&models), &[], false, None, &mut alive, None);
        assert_eq!(rows[0].cells[0], "no model");
        assert_eq!(l, 0);
    }

    #[test]
    fn jpane_reattaches_when_endpoint_target_changes() {
        use super::jpane_needs_reattach;
        assert!(!jpane_needs_reattach("four", "four", false, Some(0), 0));
        assert!(jpane_needs_reattach("four", "four", false, Some(0), 1));
        assert!(!jpane_needs_reattach("off", "off", true, None, 1));
        assert!(jpane_needs_reattach("four", "off", true, None, 1));
    }

    #[test]
    fn effective_journal_busy_gates_background_targets() {
        let jt = lsmtop::sampling::JournalTotal { decoding: true, gen: Some(100.0), prompt_n: None, prompt_pct: None };
        assert!(!super::effective_journal_busy(false, Some(&jt)));
        assert!(super::effective_journal_busy(true, Some(&jt)));
        assert!(!super::effective_journal_busy(true, None));
    }
}

// L5 (maintainer 2026-12-11): regression net for the lane/TOTAL veracity bugs.
// The event loop itself isn't unit-reachable; the pieces that used to let
// one target's journal freeze into every row ARE: per-target keying, the
// slot-shape verdict, and the stale-claim eviction wiring.
#[cfg(test)]
mod l5_journal_veracity_tests {
    use super::*;

    fn total_row(total: Option<f64>) -> lsmtop::sampling::LaneRow {
        lsmtop::sampling::LaneRow {
            port: 0,
            model: "fake-model".into(),
            gen_ts: 0.0,
            prompt_ts: 0.0,
            cache_pct: None,
            kv: 0.0,
            active: false,
            act: String::new(),
            ctx_k: None,
            acc: None,
            draft_len: None,
            total_tk: total,
            tel: lsmtop::sampling::TelState::default(),
            moe: None,
            slot_kv_pcts: Vec::new(),
            slot_kv_share_pcts: Vec::new(),
            kv_static_split: false,
        }
    }

    #[test]
    fn lane_counter_total_survives_when_the_journal_speaks_nothing() {
        // Before L5 one global jtot shadowed EVERY row's own counter — a
        // target with no journal truth now falls through to the slot law.
        let r = total_row(Some(137.0));
        assert_eq!(table_cells(&r, None)[3], "137", "no journal claim ⇒ slot truth rides");
        // …but an entry that EXISTS for this target still outranks it (B1)
        let jt = lsmtop::sampling::JournalTotal { decoding: true, gen: Some(99.0), prompt_n: None, prompt_pct: None };
        assert_eq!(table_cells(&r, Some(&jt))[3], "99");
        // and an entryless render leaves the em dash, never a frozen number
        let cold = total_row(None);
        assert_eq!(table_cells(&cold, None)[3], "\u{2014}");
    }

    #[test]
    fn per_target_keying_isolates_streams_end_to_end() {
        let mut jtots = HashMap::new();
        // target 0 decodes; its numbers must never surface for target 1
        lsmtop::sampling::apply_target_journal_total(
            &mut jtots, 0, lsmtop::sampling::JournalTotalEvent::Gen(512.0));
        let row = total_row(None);
        assert_eq!(table_cells(&row, jtots.get(&0))[3], "512", "owner sees its claim");
        assert_eq!(table_cells(&row, jtots.get(&1))[3], "\u{2014}", "peer target sees nothing");
        // target 0 releases: only its own entry drops
        lsmtop::sampling::apply_target_journal_total(
            &mut jtots, 0, lsmtop::sampling::JournalTotalEvent::End);
        assert_eq!(jtots.get(&0), None);
    }

    #[test]
    fn slots_verdict_reads_only_real_slot_arrays() {
        use lsmtop::net::{LaneSample, RouterSample, ServerSample};
        let models = serde_json::json!({"data": []});
        let busy = serde_json::json!([{"id": 0, "is_processing": true}]);
        let idle = serde_json::json!([{"id": 0, "is_processing": false}]);
        // server shape: the array IS the verdict
        assert_eq!(super::slots_busy_from_sample(&SampleData::Server(ServerSample {
            models: models.clone(), slots: Some(busy), metrics: None, health: None, engine_id: None,
        })), Some(true));
        let mut lanes = HashMap::new();
        lanes.insert("m1".to_string(), LaneSample { slots: Some(idle.clone()), metrics: None, health: None });
        assert_eq!(super::slots_busy_from_sample(&SampleData::Router(RouterSample {
            models: models.clone(), lanes, engine_id: None,
        })), Some(false));
        // one lane silent ⇒ unknown — never guessed as idle
        let mut lanes2 = HashMap::new();
        lanes2.insert("m1".to_string(), LaneSample { slots: None, metrics: None, health: None });
        assert_eq!(super::slots_busy_from_sample(&SampleData::Router(RouterSample {
            models, lanes: lanes2, engine_id: None,
        })), None);
    }

    #[test]
    fn frozen_total_evicts_only_after_consecutive_idle_verdicts() {
        let mut jtots = HashMap::new();
        let mut idle = HashMap::new();
        jtots.insert(0, lsmtop::sampling::JournalTotal { decoding: true, gen: Some(7.0), prompt_n: None, prompt_pct: None });
        // unknown shape: counter never advances, claim survives
        assert!(!super::reconcile_stale_jtot(&mut jtots, &mut idle, 0, None));
        assert_eq!(idle.get(&0), None);
        // engine busy: stays, counter resets
        super::reconcile_stale_jtot(&mut jtots, &mut idle, 0, Some(true));
        // N-1 consecutive idle verdicts: still kept (a blip is not death)
        for _ in 0..lsmtop::sampling::STALE_JOURNAL_TICKS - 1 {
            assert!(!super::reconcile_stale_jtot(&mut jtots, &mut idle, 0, Some(false)));
            assert!(jtots.contains_key(&0), "must not evict before the threshold");
        }
        // the Nth consecutive idle scrape evicts — and drops its counter too
        assert!(super::reconcile_stale_jtot(&mut jtots, &mut idle, 0, Some(false)));
        assert!(!jtots.contains_key(&0));
        assert_eq!(idle.get(&0), None);
    }
}
