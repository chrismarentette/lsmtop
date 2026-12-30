# Changelog
## v0.11.1 — 2026-12-30
Hotfix for v0.11.0 CI (macOS/Ubuntu/Windows) and masked-publish verification:
- **CI clippy fix (`src/net/discover.rs`):** removed the `needless_bool`
  if/return/false pattern in `is_inference_process()` (basalt wrapper
  detection) in favor of a direct boolean expression, clean under stable
  clippy `-D warnings` and MSRV 1.77.
- **Masked-publish test portability (`src/net/discover.rs`):** the `/proc`
  listener parser fixture now uses neutral TEST-NET-3 address `203.0.113.2`
  (`027100CB` little-endian hex) instead of a house LAN IP that
  `tools/build_publish.py` masks in text only — the unmasked and masked
  publish trees now both pass the same assertion without weakening it.
  Verified by running the full test + clippy gates inside the masked
  publish tree.
- **net_collector test isolation (card 274d4d, cherry-picked from `e1012ee`):**
  local-endpoint discovery is now injectable (`DiscoveryPolicy::{Ambient,
  Disabled, Fixed}`; production `spawn` keeps `Ambient` and still excludes the
  primary port). Existing collector error/cadence/index tests run with
  `Disabled`; added a deterministic mock-router positive discovery test, a
  reachable-mock `Disabled` negative control, and a policy unit test — fixing
  ambient `llama-server` interference (e.g. on `:8080`) without weakening or
  skipping any test.
- **GGUF cache test isolation (`src/gpu/gguf.rs`):** serialized the
  cache-touching GGUF unit tests (`serial_test::serial`) so parallel test
  threads cannot insert into the global estimate cache between the cache-hit
  length assertions; assertions are unchanged, suite stability improved.

## v0.11.0 — 2026-12-30
Multi-engine expansion and telemetry-veracity release (folds in the
unpublished v0.10.0 engine-adapter batch plus 21 post-v0.10 commits).
- **EngineAdapter multi-engine batch (v0.10.0):** every HTTP endpoint is
  classified by its ANSWER, never by a config label. One trait per engine
  under `src/net/adapters/` (registry order = detection priority, llama.cpp
  the documented fallback), plan-driven scraping, add-only canonical
  `llamacpp:*` normalization, sticky resolution with payload re-detection on
  failed scrape. Covers llama.cpp/UnbiasedHalo, Basalt-Ada, llama-swap,
  vLLM, SGLang, Ollama, LM Studio, TabbyAPI/ExLlama, TGI; engines without
  native `/slots` receive a synthetic slot carrying the engine's own
  cumulative counters (never fabricated). Full matrix:
  `docs/ENGINES.md`.
- **Basalt-Ada (v0.10.0 + fixes):** `/v1/models` (`owned_by = basalt`),
  Prometheus 0.0.4 `basalt_*` normalization with JSON fallback, local-target
  auto-discovery of ephemeral inference endpoints, and the honest uncached
  prefill graph (PROMPT rides `total − hits`, or the engine's live prefill
  gauge while `/slots` is silent). Follow-up fixes: Basalt null-prefill
  reset, reused-cache `%` fields (`reused`/`prompt_tokens`), JSON fallback
  keys (`live.tok_s`, `live.prefill_tok_s_mean`), and idle-KV `/slots`
  fallback when `basalt_kv_cache_used_tokens` is zero.
- **Expanded engine coverage:** new **Strata / `unbiased-strata`** adapter
  (`strata:*` metrics, `/slots` when served plus synthetic fallback,
  uncached-prompt prefix subtraction, decode/prefill seconds, spec-decode
  counters, MoE `/health` wiring; detected before vLLM even when `vllm:*`
  compatibility metrics are present); new **Infernix** adapter (`infernix_*`
  counters mapped onto canonical `llamacpp:*`, native `/slots`); new
  read-only **Crucible** adapter (`GET /v1/identity` +
  `GET /v1/crucible/kv-pool`; never calls `POST .../kv-pool/release`);
  **vLLM** now matches `owned_by` containing `vllm` (incl.
  `vllm-frontend-rs`) and aliases `spec_decode_num_drafts_total`, with
  prefix-cache subtraction for prompt totals; **Strata-ik2** CACHE% falls
  back to `/metrics` when `/slots` omits the cache field.
- **Router & multi-slot telemetry:** llama-swap child routing now runs
  through the EngineAdapter seam; `/running` `starting`/`stopping` states
  surface as loading/stopping markers; ready children without direct
  `/slots`/`/metrics` fall back to `/upstream/<model>` (URL-encoded); router
  child 404/timeout payloads are filtered; multi-slot aggregated
  GEN/PROMPT, CACHE% (from pp+g), ACT/ACCEPT, and spec-decode clamping
  (`acc` <= 100%, `draft_len` guard <= 32); PROMPT curve falls back to
  counter evidence when `/slots` omits pp/pt fields; per-lane explicit
  missing-telemetry markers (`no-tel` / `no-slots` / `no-prom`).
- **GPU/APU hardware telemetry:** AMD Strix Halo GTT shared-pool telemetry
  (kept separate from dedicated VRAM) plus amdgpu hwmon `edge`/`junction`/
  `temp1_input` -> CPU-package temperature fallback; strict median-interval
  VRAM growth detector (measured bytes only, resets on gaps/PID reuse,
  surfaces sustained GiB/hr growth); bounded cached GGUF v2/v3 header parser
  with strictly-labeled `est wt … | kv …/tok` estimate badge (never reads
  tensor weights, never conflated with measured VRAM); optional remote
  `(remote)` hardware tag and MoE expert-residency badge when engines export
  those metrics/`/health` fields.
- **UI & display fixes:** dual-mode multi-slot KV graphs (`kv_mode`:
  `auto` / `split` / `stacked` / `single`, with narrow-width fallback);
  Settings merges Layout order and Graph order into one unified six-item
  layout order (backward-compatible with legacy `sections`/`graph_order`);
  journal `ten` tier becomes `max` (fills available space, legacy `ten`
  loads as `max`); flow color mode cools leftward like lava; update-rate
  button repeat gate tightened; header omits the duplicate engine badge when
  the target name already names the engine.

## v0.9.1 — 2026-12-15
Bug fix: same-machine targets misread as remote (C1/C2 locality-law follow-up):
- **Local verdict:** `is_local_target` now treats a target spelled with this
  machine's OWN interface address as local, not just loopback
  (`127.0.0.1`/`localhost`/`::1`). Detection is the kernel routing decision
  itself — a UDP `connect` toward the host (connectionless: zero packets
  leave the box) whose source address comes back as the target or loopback —
  memoized per host string, so a hostname costs one DNS resolution per
  session. No new dependencies; Windows/macOS CI unaffected.
- **Restored on the box that owns the address:** viewing `http://10.0.0.2:8086`
  ON host-b again shows the journal pane (its own `unbiased-strata.service`
  journalctl stream), the GPU/APU + MEM panes, the hardware strip, the live
  unit chip, and drops the bogus `⇄ remote` badge. Genuinely remote hosts
  (e.g. host-a watching host-b) keep the HTTP-only behavior unchanged.
- **Docs:** help.md journal section + collector/main doc comments state the
  loopback-OR-own-interface rule.
- **Device row moves below the graphs:** the hardware strip leaves the
  KV/GPU sandwich and becomes a fixed one-line row directly below the
  graph stack and directly above the journal pane — it never scrolls
  with the content and never steals a pane's 3-row minimum.
- **Density inversion:** with the GPU graph ON, the graph legend now
  carries the data points (temp, VRAM, P-state, fan, throttle join
  clk/power) and the row keeps the device name only; with the graph
  OFF, the same row folds the whole sheet — device · P-state ·
  VRAM/UMA · temp · power · clocks · GPU/APU% · DRAM · fan · throttle —
  so one line never says less than the pane would. Power (and every
  other fact) lives in exactly one place either way.
- **Single-row micro-spark guaranteed:** in a single-size pane the
  legend's data points now trim tail-first per window width so the
  trailing sparkline always keeps its columns — a long GPU% legend can no
  longer starve the left half of a split GPU/MEM row (only MEM showed).
- **Reorderable sections:** a new **Layout order** list at the bottom of
  Settings stacks the LANES table, the graph stack (device row included)
  and the journal pane in any order: `←`/`→` picks a section, `j`/`k`
  move it, `J`/`K` send it to the bottom/top. Persists immediately (the
  `sections` key); the default order is pixel-identical to today.
- **Reorderable graphs too:** a **Graph order** list (same keys) stacks
  the four panes — `gen`/`prompt`/`kv`/`gpu` — inside the graph block;
  size/visibility hotkeys stay bound to the graph itself. Persists as
  `graph_order`.
- **Settings mouse-wheel fix:** the wheel now pans the Settings list
  freely — focus-follow only kicks in when the selection actually moves
  (previously the view was pinned to the selected row every frame, so
  the wheel did nothing until an arrow key moved). Two tail padding rows
  let the last row scroll clear of the hint line.
- **Local probe law:** local active targets now poll the hardware
  snapshot unconditionally (the dense row needs it); the rings and
  scalars keep the `gpu_graph` gate — graphs off still hides every
  curve. Remote targets stay HTTP-only.

## v0.9.0 — 2026-12-15
Dashboard layout rework & hardware probe parity (cuts C1+C2):
- **GPU/MEM probe parity (C1):** NVIDIA folds cur/max clocks, temperature, power draw/limit, fan and pstate into one 900 ms-cached nvidia-smi call; missing/<=0.5 W power.draw falls back to a ~W load model flagged power_estimated. AMD answers purely from sysfs (pp_dpm levels, pp_cur_state, gpu_metrics v3, 0xFFFF N/A guards) — zero rocm-smi forks. is_local_target() keeps remote targets off local GPU/MEM probes, journalctl streams and systemctl.
- **Top LANES layout (C2):** LANES table moves to the top directly under the blue header; the redundant GPU%/VRAM/Device stats line is removed; a 1-row sandwiched hardware strip (Device · P-State · VRAM/UMA · Temp · Power · Fan · Throttle) is reserved between the inference graphs and the GPU/APU + MEM graphs; Journal pane stays solo at the bottom.
- **Remote-LAN alignment:** one frame_is_local verdict drives the remote badge, strip/row hiding and journal auto-collapse (unless --log-file); per-target gpu_hw snapshots so E-switching leaves zero stale rings or legend bleed.
- **Parity legends & thermal ramp:** GPU/APU% and MEM% legends carry cur/max MHz + power / GB/s; Part::RawHeat paints the green-yellow-orange-red heat4 ramp (temp, power, clock ratio, VRAM/MEM saturation) with narrow-terminal truncation safety.
- **Gates:** replay_gate mocks the C1 combined 12-field NV_HW query; local + remote-LAN snapshot goldens rebaselined; new c2_layout_tests suite; help.md rewritten for C2.
## v0.8.2 — 2026-12-13
Test-only release (Windows CI compatibility):
- **NET_COLLECTOR TESTS (`tests/net_collector.rs`):** replaced the hard-coded
  port-1 connection target with an ephemeral `FastErrServer` (127.0.0.1:0
  listener that shuts every accepted socket immediately) so the fast-fail
  path behaves identically on all OSes; Windows loopback SYN to an unbound
  port incurs ~2 s of retransmission before `WSAECONNREFUSED`, which broke
  the sub-second collector cadence assertion on `windows-latest`.
## v0.8.1 — 2026-12-13
Cross-platform compile & test CI:
- **GITHUB ACTIONS CI (`.github/workflows/ci.yml`):** runs `cargo test` across
  `ubuntu-latest`, `macos-latest`, and `windows-latest` plus strict
  `cargo clippy --all-targets -- -D warnings` on Linux for `main` pushes and PRs.
- **CANONICAL PUBLISH BUILDER (`tools/build_publish.py`):** builds and verifies
  the masked orphan `publish` snapshot while preserving `.github/workflows/ci.yml`
  and passing `hooks/pre-push`.

## v0.8.0 — 2026-12-13
Cross-platform portability architecture (Linux primary; experimental Windows & macOS source builds):
- **GPU/MEM PROVIDER SEAM (`src/gpu/`):** split `gpu.rs` behind `GpuProvider`
  (`LinuxGpuProvider` with `amdgpu` sysfs/`gpu_metrics` v3.0 + `nvidia-smi`;
  `WinGpuProvider` with `nvidia-smi.exe` + standard NVSMI lookup; `NullGpuProvider`
  on macOS/unsupported hosts omitting GPU/MEM curves with zero errors).
- **LOG SOURCE & SERVICE SEAM (`src/svc/source.rs`, `--log-file`):** gated
  `journalctl` and `systemctl` to `target_os = "linux"`, added `--log-file <path>`
  and per-target `"log_file"` config support via RAII `LogStream`, and defaulted
  non-Linux targets cleanly to HTTP-only mode.
- **LEAN FEATURE & PLATFORM PATHS:** moved `rustls-tls` behind default-on `tls`,
  target-gated `nvml-wrapper` to `linux`/`windows`, slimmed `sysinfo` to `system`,
  guarded `PermissionsExt` with `#[cfg(unix)]`, filtered Windows `KeyEventKind::Release`,
  and added `Config::home_dir()` (`HOME` / `USERPROFILE`) + portable `rss_kib()`.

## v0.7.2 — 2026-12-13
Asset & packaging cleanup:
- **SINGLE ANIMATION FORMAT (`assets/demo.gif`):** removed redundant
  `assets/demo.mp4` and `assets/demo.webp` (saving ~4.5 MB in repo clones)
  and updated `README.md` + `tools/record_demo.py` to emit GIF only.
- **LEAN CARGO PACKAGING:** added `exclude = ["assets/**"]` to `Cargo.toml`
  so Cargo source distributions omit README media assets.

## v0.7.1 — 2026-12-13
Live-captured replay testing + real-session visual assets:
- **PASSIVE CAPTURE + DETERMINISTIC REPLAY GATE (`tools/capture_session.py`, `tools/replay_gate.py`):**
  replaces disruptive live-slot gating with offline deterministic replay
  against passively captured `llama.cpp` + `unbiased-strata` session traces
  (verifying journal/rate parity, prefill-never-GEN, GPU/MEM probes, and the
  `<= 0.5%` CPU budget).
- **ISOLATED SYSFS ROOT (`LSMTOP_DRM_ROOT`):** `src/gpu.rs` respects
  `LSMTOP_DRM_ROOT` when probing `amdgpu` `gpu_metrics` v3.0, `hwmon`
  clock/power, and `rocm-smi` device labels so full `amdgpu` telemetry paths
  replay deterministically on any host.
- **REAL-SESSION MEDIA (`assets/`):** regenerated all screenshots and demo
  animations (`demo.gif`, `demo.mp4`, `demo.webp`) via `record_demo.py --trace`
  using sanitized real sessions (`model-c` on Strix Halo
  `amdgpu` + `Qwen4-35B-A3B` on NVIDIA RTX 4060).

## v0.7.0 — 2026-12-13
Side-by-side GPU/MEM DRAM-bandwidth graph + bug-fix rollup:

- **SIDE-BY-SIDE MEM % GRAPH (new):** when `gpu_mem` is on (and the
  terminal is wide enough), slot 3 splits horizontally to place a
  standalone `MEM %` DRAM-bandwidth graph beside the GPU/APU graph with
  the same height, style, timebase, and scale ruler (`0-100%`). Columns
  with no sample stay untouched; the legend shows `dram` GB/s when the
  driver exposes raw bandwidth. When `gpu_mem` is off, GPU/APU uses the
  full width; when `gpu_graph` is off, the entire slot hides.
- **CALIBRATED SOURCES:** amdgpu `gpu_metrics` v3.0 (offset 42 gfx
  activity — parsed but not drawn, the busy trace already is activity;
  offsets 94/96 u16 LE DRAM reads/writes in raw MB/s, `0xFFFF` = N/A)
  totals reads+writes into GB/s against a configurable peak
  (`metrics.gpu_mem_peak_gbs`, default 256.0 — Strix Halo calibration).
  Fallback order, first readable wins: v3 GB/s → AMD dGPU
  `mem_busy_percent` (pct only) → ONE `nvidia-smi` call asking
  `utilization.gpu,utilization.memory` together (pct only). Dead sysfs
  never degrades into a guess, and %-only sources never print a fake
  GB/s.
- **SETTINGS-ONLY TOGGLE:** `metrics.gpu_mem` (default on), Settings
  screen only by design — no hotkey. Satellite of `gpu_graph`: off
  (greyed) while the GPU panel is off, whatever the stored value says.
- **PER-SAMPLER ISOLATION:** the overlay ring (`apu_mem`) plus
  `gpu_mem_pct`/`gpu_mem_gbs` live per target; a None sample skips the
  ring push instead of fabricating a zero, so an endpoint switch can
  never bleed one target's bandwidth into another's overlay.

## v0.6.1 — 2026-12-11
Journal TOTAL veracity fixes (L5):

- PER-TARGET JOURNAL TOTALS: totals are keyed per endpoint target instead of one
  global slot; log/journal events now carry their producing target so queued lines
  can never drain into the wrong lane row after an endpoint switch. Target rotation
  no longer wipes totals; reattach/open_logs clear only the current target's entry.
- CUMULATIVE PROMPT TOTAL: a running prompt TOTAL is the cumulative processed count
  (with a fallback when absent) instead of riding the chunk-local `fresh=` figure,
  which froze the cell while prefill chewed through long prompts.
- STALE-CLAIM EVICTION: a frozen journal total claiming a live run is evicted after
  five consecutive scrapes in which the engine's own slot state positively reports
  zero busy slots; an unknown slot shape never evicts, and a dead server drops the
  claim too.
- HEADLESS DUMP: now carries `total_tk` so parity harnesses can regression-check the
  TOTAL cell end to end.

## v0.6.0 — 2026-12-06
Config-editable themes, themed ramps, and refined demo pipeline:

- APP THEMES (`console`, `solar`, `forrest`, + custom config themes): added
  `metrics.theme` (Settings bottom multi-toggle chip row) and top-level
  `themes` palette + ramp stop definitions in `~/.lsmtop/config.json`.
  Every GUI surface (full-screen background, header bar, graph legends,
  scale ticks, rails, seams, lanes border/table, hotkey strip, Settings,
  and Journal log styles) refreshes live when the theme changes.
- THEMED GRAPH RAMPS: `heat`, `spectrum`, and `ice` ramp stops now adapt to
  the active theme (`Console`, `Solar`, `Forrest`, or custom ramp stop lists).
- DEMO PIPELINE (`tools/record_demo.py`): updated mock endpoints and live
  synchronized `svc-0.log` streaming with realistic model lanes, KV cache
  hits, speculative draft acceptance, and theme showcase captures.

## v0.5.5 — 2026-12-06
Telemetry veracity fixes across graphs, lanes, averages, and journal parsing:

- GEN DECODE-ENTRY TRUTH: on engines exposing live `tokens_predicted_seconds_total`
  (such as `unbiased-strata`), recover the true burst rate and `decode_start`
  when decode shares its entry tick with prefill or idle instead of dividing
  a few tail tokens by the full tick interval; on frozen-`/metrics` engines
  (`llama.cpp`), skip seeding `curve_smooth` or anchoring `decode_start` across
  idle/prefill-shared entry ticks.
- PROMPT TICK-1 FIX: anchor `run_start` to interval start (`st.ts`) on the
  first prefill tick and on counter resets so 1 s ticks are no longer divided
  by the `0.2 s` floor (eliminating 5x tick-1 PROMPT spikes).
- STRATA CACHED-PREFIX FILTER: detect Strata slot semantics (`engine_slot` or
  cache-inclusive `n_prompt_tokens_processed` jumps) and strip
  `n_prompt_tokens_cache` at every context size (replacing the 50k tok/s
  threshold) without under-reporting `llama.cpp` prompts.
- BACK-TO-BACK PROMPT BASELINE RESET: close `rates()` prompt baseline `p0`
  cleanly on request boundaries whenever slots are healthy and prompt seconds
  stop advancing, instead of requiring 3 consecutive idle ticks.
- STRATA JOURNAL PARSING & TARGET ISOLATION: parse `unbiased-strata`
  `prompt eval progress` and `on_done: ... DONE` lines in `parse_journal_total`,
  and gate `journal_busy` on the active target only so background endpoints
  never read the foreground target's journal state.
- COLD-START `GraphAvg` FIX: represent optional prior-generation sticky seeds as
  `Option<f64>` (and ignore expired stickies) so the first generation's `avg`
  legend is never halved by `seed == 0.0`.
- DOCS: added `docs/RELEASE_SOP.md` covering verification and release gates.

## v0.5.4 — 2026-12-04
Shorten the block baseline rail:
- PERMANENT BASELINE: the bottom row of block graphs (bar, area, and the
  quadrant-stroke painter) is drawn unconditionally in the dim rail colour.
  It previously painted U+2584 (▄, half block); it now paints U+2581 (▁,
  one-eighth block) so the rail reads as a thin floor line consistent with
  the braille single-dot baseline and the thin line style.
- README: updated baseline-rail documentation (block ▄ → ▁).
- DEMO ASSETS: refreshed screenshots and the demo animation from live-anchored
  captures — both GEN and PROMPT charts now show real request-cycle activity
  across the full width, system readouts come from captured telemetry averages,
  and a mid-recording router lane switch demonstrates focus retargeting.

## v0.5.3 — 2026-11-29
Always-on graph baseline across glyph styles:
- PERMANENT BASELINE: the bottom row of every graph (braille → U+28C0 rail,
  block → U+2584 rail, line → U+2500) is drawn unconditionally for all three
  line styles. The baseline toggle setting was removed — it no longer exists
  in Settings; a saved config may still carry the field and it is ignored.
- README + SCREENSHOTS: refreshed screenshots and demo assets for the new
  always-on look.

## v0.5.2 — 2026-11-28
Strata metrics parity, wide-window scaling, and sampling stability:

- STRATA METRICS PARITY: prefer organic `/slots` `n_generated_tokens` over
  `%.6g`-quantized Prometheus counters on `unbiased-strata`, and exclude
  reused KV-cache prefix tokens (`n_prompt_tokens_cache`) from prompt
  throughput so prefix-cache hits never spike PROMPT t/s.
- MONOTONIC /SLOTS TIMESTAMPS & SPIKE FIXES: stamp monotonic timestamps
  right after `/slots` scrapes, anchor `decode_start` to the interval
  start, and suppress `n_decode_total` estimator overrides once organic
  `/slots` decode counts are observed — eliminating resync holes and
  first-tick decode spikes.
- AUTO-LOG Y-AXIS & BOUNDED SQUISH TAIL: auto-ranged throughput graphs
  (`PROMPT`, `GEN`) switch to `log1p` scaling on wide dynamic ranges, and
  `squish` keeps a bounded real-time tail with fixed-window scaling.

## v0.5.1 — 2026-11-23
- Adaptive LANES column sizing and compact `ACT` formatting (`active+q`).
- Scroll-mode lane seam support and snapshot alignment.

## v0.5.0 — 2026-11-23
- Added **Strata** (`unbiased-strata`) engine compatibility and updated
  README for Strata + `llama.cpp`-compatible endpoints.
- Journal pane now follows the active endpoint on `e`/`E` target switches
  and guards digit/span slicing across UTF-8 boundaries.

## v0.4.1 — 2026-11-11
- Slot-backed `TOTAL` token counts for servers or logs without
  `print_timing` journal lines.

## v0.4.0 — 2026-11-11
- Multi-target endpoint switching (`e`/`E` strip token), per-target
  history rings, auto-detected `single` vs `router` mode, lane-focus
  tracking with switch seams, and friendly path-derived lane names.

## v0.3.0 — 2026-11-10
The reliability-and-performance release: the GEN curve stopped lying, the
LANES box stopped resizing, and a third support pillar — measured perf —
joined coverage and validation.

- GEN CURVE RELIABILITY: a /slots scrape gap no longer holes or freezes the
  curve. No stale replay — current-tick counter evidence fills the gap, or
  the rail; a placeholder is later corrected only by the measured average,
  and only fresh (same-tick) evidence may drive a curve. The ratio-seed
  dead zone for freshly-loaded engines is gone.
- TIME CONTINUES WHEN THE SERVER STOPS: two consecutive scrape errors keep
  the curves scrolling (GEN rails at zero); the GPU/APU ring keeps painting
  its own truth; after three ticks unreachable the table clears to dashes,
  status `no model`, banner 0/0. Recovery is automatic on the next scrape.
  Proven live by tools/scrollproof.py.
- LANE-ALIVE LANES (R8): a lane that has been loaded keeps a dashed ghost
  row after unloading — the box never changes size mid-run. `no model`
  appears only when nothing has ever been known.
- HEADER LAW: the banner states metrics, never instructions; the
  GPU-graph-off pointer moved to help.md.
- TABLE: headers HIT / CACHE %; PROMPT/GEN cells carry t/s units (kt/s over
  1000); the graph ceiling number rides the gutter top tick; the tick-rate
  value rides plain beside its buttons.
- PERF PILLAR: criterion benches (render frame across history scales,
  buffer diff with the zero-cell unchanged-frame law, parse + ingest
  throughput), tools/floodproof.py pty stress (payload, journal, input
  floods + RSS ceiling), and scripts/perf-check.sh regression gate with
  measured-minus-margin floors (contract: docs/perf-gate.md).

## v0.2.1 — 2026-11-08
The gutter-and-veracity release: the scale ruler learned to move, single
lines learned to grow, and the repo grew a real release gate.

- DEFAULT PORT: fresh configs target `127.0.0.1:9931`, matching the
  current llama-server default (llama-swap users keep pointing at their
  own port via `targets`).
- CLI FLAGS: `-h/--help` and `-V/--version` per GNU/clap convention
  (stdout, exit 0); unknown arguments fail fast with exit 2 pointing at
  `--help`. Pure argv preflight in `src/cli.rs`, unit-tested.
- DOCS SPLIT + BINARY: README is getting-started only; help.md is the
  finalized user manual (keys, mouse, options, metric meanings). The
  release ships a static x86_64 Linux binary asset (static-pie musl,
  NVIDIA stats via runtime driver load).

- SCALE GUTTER: `metrics.scale` right|left|both|off (Settings chips,
  RIGHT is the new default). The three-column ruler mirrors; graph data
  is never drawn behind it; the live value retired from riding the trace
  and now rides the gutter vertically (both edges on `both`, gone on
  `off`). Locked by ink-guard + four position snapshots.
- SPARKLINE MINI GRAPHS fixed and lawed: block eighths grow again (a
  double normalization had flattened every spark to the rail); gradient
  fades LEFT-to-RIGHT across the whole single line, flow pulses travel
  RIGHT-to-LEFT with time, solid colors each glyph by value; `chars:
  line` sparks use a stroke-position ladder (bottom / middle / axis /
  top rules). Snapshots lock all three styles.
- KEY LAW extracted to `src/input.rs` as pure functions (CSI-u SHIFT
  normalization, quit chord, the p/g/v/u + P/G/V/U table) — eight-key
  table + exclusions locked by unit tests.
- Release gate `scripts/release-gate.sh`: ordered unit → lint/build →
  llvm-cov coverage step, with an opt-in instrumented-pty stage that
  counts the pty harnesses' screen time; measured 82.7% lines merged.
  `docs/release-gate.md` is canonical.
- Coverage arc: style/net/gpu/svc-logs/input law tests (gpu.rs 8% ->
  67%, style + input 100%); the journal-colour oracle lock pins the
  ported bare-number repaint quirk as law; lib suite 45 -> 77.
- the release gate counts pty harness time: `scripts/release-gate.sh
  --pty-coverage` (or `PTY_COVERAGE=1`) merges the instrumented
  `ui_verify_v3/v4` + `sparkproof` LLVM profiles with the test suite's into
  ONE llvm-cov report before `--fail-under-lines` is evaluated (clean
  profraw set -> `--no-report` suite run -> harness against the same binary
  -> `cargo llvm-cov report`). Harnesses must run under that same
  instrumented build (profile-hash identity; the runner refuses an
  uninstrumented binary and 0-byte profiles, and `q`-quits to flush), each
  in its own fakehome with `HOME`+`LSMTOP_CONFIG` pointed into it and the
  live config sha256-guarded. Merged TOTAL **82.74% lines** vs 67.79%
  unit-only (`main.rs` 7.93% -> 54.88%): the 80 target goes green with the
  opt-in, no exclusions, plain runs byte-identical to before. Verified
  clean-room: a `git archive` checkout (no `.git`) at the untouched default
  floor passed the full gate — 22 suites green, 26 raw profiles merged,
  TOTAL 82.74% lines, live config untouched — while the same room run plain
  measured 67.79% and failed at 80, the documented unit-only undercount.
  Harness runner fix: its orphan `pkill -f` is now `^`-anchored —
  unanchored, a caller passing `--bin` made the pattern match the runner's
  own argv and SIGTERM it at exit.
- release gate documented: `docs/release-gate.md` + a README section cover
  the llvm-cov 80% line gate (`--fail-under-lines`), its placement after
  P1+P2, the instrumented-pty counting path that meets 80 (82.74%
  measured), the expected 82–85% ceiling, and the known-uncoverable areas
  (TTY event loop, NVML/fork glue); `scripts/release-gate.sh` landed in
  this batch. With the pty path measured green, the interim-floor wording
  is retired: 80 is the default and the shipping number, `COV_MIN_LINES`
  below it is an explicit escape hatch for pty-less environments only, and
  file exclusions + branch gating stay prohibited doctrine.
- coverage arc P1–P2: the key law now lives in `src/input.rs` as pure
  functions (CSI-u SHIFT normalization, quit chord, the `p g v u` /
  `P G V U` table) with the eight-key table + exclusions locked;
  `gpu.rs` grew fs_root-injected sysfs fixtures and N/A-honest smi
  parsers; `svc/logs` carries an EXACT full-run oracle lock (the
  bare-number repaint quirk IS the law); style/net/chips/journal_cmd
  laws added. Lib suite 53 -> 75.
- sparkline mini graphs fixed and lawed: block eighths were dead
  (double normalization - `to_columns` already returns 0..1); flow pulses
  now travel right-to-left with time; gradient pinned left-to-right;
  `chars: line` sparks use a stroke-position ladder (⎽ ⎼ ─ ‾).
  `tools/sparkproof.py` + spark snapshots lock all three styles.
- SCALE GUTTER law: `metrics.scale` right|left|both|off (Settings chips,
  RIGHT is the new default). The three-column ruler mirrors; graph data
  is never drawn behind it; the live value retired from riding the trace
  and now rides the gutter vertically (both edges on `both`, gone on
  `off`). Locked by ink-guard + four position snapshots; proof:
  `tools/scaleproof.py`.

