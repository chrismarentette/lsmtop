# lsmtop

> **Status:** Active development (WIP — pre-1.0). Layout, CLI flags, and config keys may evolve before `v1.0.0`.

A `top`-style terminal dashboard for [llama.cpp](https://github.com/ggml-org/llama.cpp)
servers, [llama-swap](https://github.com/Mostly-Mainly/llama-swap) routers, and
**Strata** inference engines: live PROMPT / GEN throughput, KV occupancy,
cache %, GPU/APU vitals, per-model lanes, and the service journal — in one
keyboard-first TUI.

Works with any server exposing `llama.cpp`-compatible `/metrics`, `/slots`,
and `/models` endpoints (including `llama-server`, `llama-swap`, and
Strata single-slot/router services), with optional `systemd` unit &
`journalctl` log tailing. Other engines are auto-detected from their
own endpoints and metric names — Basalt-Ada, Strata/`unbiased-strata`,
Infernix, Crucible (read-only), [vLLM](https://docs.vllm.ai),
[SGLang](https://docs.sglang.ai), [Ollama](https://ollama.com),
[LM Studio](https://lmstudio.ai),
[TabbyAPI/ExLlama](https://github.com/theroyallab/tabbyAPI), and
[TGI](https://huggingface.co/docs/text-generation-inference) — and every
engine is monitored strictly from what it really reports
([docs/ENGINES.md](docs/ENGINES.md)).

lsmtop measures. Server lifecycle (start/stop/reload) and model downloads
are separate tools with separate UIs — one tool does one thing, well.

Built from scratch in Rust on plain ratatui. Rates come from the engine's
own counters and journal lines, graphs are unsmoothed, and busy-run numbers
match what the engine itself prints.

![lsmtop demo](assets/demo.gif)


<details>
<summary>Static screenshots (Console, Solar, Forrest, Block/Spectrum, Line/Ice, Settings, Journal)</summary>

| Console (`braille` · `heat` · `gradient`) | Block (`block` · `spectrum`) |
|---|---|
| ![Dashboard Braille/Heat](assets/dashboard.png) | ![Dashboard Block/Spectrum](assets/dashboard-block-spectrum.png) |

| Solar (`theme = "solar"`) | Forrest (`theme = "forrest"`) |
|---|---|
| ![Dashboard Solar](assets/dashboard-solar.png) | ![Dashboard Forrest](assets/dashboard-forrest.png) |

| Line (`line` · `vert` · `flow` · `ice`) | Live Settings (`s`) |
|---|---|
| ![Dashboard Line/Ice](assets/dashboard-line-ice.png) | ![Settings](assets/settings.png) |

</details>

## Engine Support

Endpoints are classified by what they ANSWER, never by a config label; a
failed scrape re-detects from payload on the next tick. The resolved
engine shows in the title bar after the mode word (`single · vllm`,
`router · llama-swap`). Full details:
[docs/ENGINES.md](docs/ENGINES.md).

| Engine | Detected via | What you get |
|---|---|---|
| llama.cpp / UnbiasedHalo | `/slots` + `llamacpp:*` metrics | Full native telemetry |
| Basalt-Ada | `owned_by: basalt` / `basalt_*` metrics | Native telemetry + uncached-prompt graph (`basalt_*` metrics, JSON fallback) |
| Strata / `unbiased-strata` | `strata:*` metrics / `owned_by: unbiasedstrata` | Native `/slots` when served (synthetic fallback), aliases, KV %, MoE `/health` |
| Infernix | `infernix_*` metrics | Native `/slots` + `infernix_*` counter aliases |
| Crucible (read-only) | `GET /v1/identity` / `owned_by: crucible` / `crucible_*` metrics | GET-only KV-pool occupancy + request counters |
| llama-swap (router) | Router listing signature / `GET /running` | Per-child llama.cpp telemetry, loading/stopping markers, `/upstream` fallback |
| vLLM | `vllm:*` metrics / `owned_by` contains `vllm` | GEN/PROMPT rates (uncached prompt), KV gauge, spec-decode (synthetic slot) |
| SGLang | `sglang:*` metrics / `/get_model_info` | GEN/PROMPT rates + KV gauge (synthetic slot) |
| Ollama | `/api/ps` + `/api/tags` | Models + capacity (no rates exposed) |
| LM Studio | `/api/v0/models` envelope | Models + capacity (no rates exposed) |
| TabbyAPI / ExLlama | `/v1/health`, `/v1/lora`, `exllama*`/`tabbyapi*` series | Models + KV context pair + pattern-aliased counters (Idle only) |
| TGI | `tgi_*` metrics / `/info` | Request counters + batch/queue gauges (no KV %) |

Engines without `/slots` ride a synthetic slot carrying the engine's own
cumulative counters — every number comes from what the engine really
reports, and an engine without an activity signal shows Idle instead of
a fabricated rate.

## Quickstart

**Prebuilt binary** (static `x86_64` Linux — runs on any distro): download
`lsmtop-vX.Y.Z-x86_64-linux.tar.gz` from the
[latest release](https://github.com/chrismarentette/lsmtop/releases),
extract, and run:

```sh
tar xzf lsmtop-vX.Y.Z-x86_64-linux.tar.gz
./lsmtop
```

**From source** (Rust stable, edition 2021, MSRV 1.77):

```sh
cargo install --git https://github.com/chrismarentette/lsmtop
```

lsmtop looks for an endpoint at `http://localhost:9931` (`llama-server`
default). To watch a `llama-swap` router, a **Strata** engine, or
multiple servers, edit `~/.lsmtop/config.json` (mode `0600`, or set
`LSMTOP_CONFIG` for an alternate file):

```json
{
  "targets": [
    { "kind": "router", "name": "House Router", "host": "127.0.0.1", "port": 8080 },
    { "kind": "server", "name": "Strata", "host": "127.0.0.1", "port": 8086 }
  ]
}
```

### Command line

```sh
lsmtop                                    # launch the TUI dashboard
lsmtop --probe-gpu                        # one-shot GPU backend report, then exit
lsmtop --headless 60 --dump run.json      # sample for 60 s, write timeline JSON
lsmtop --headless 60 --target "Server 0"  # target a specific config entry
lsmtop --help                             # full CLI options (-h / -V)
```

## Display & Graph Customization

Press `s` inside `lsmtop` to open **Settings** — every option applies live and
persists immediately to `~/.lsmtop/config.json`.

| Option | Values | Default | Notes |
|---|---|---|---|
| `chars` | `braille`, `block`, `line` | `braille` | Plot glyph style |
| `fill` / `fill_line` | `bar`, `area`, `line` / `off`, `vert`, `horiz` | `bar` / `off` | Under-curve fill (`fill_line` applies when `chars=line`) |
| `scale` | `right`, `left`, `both`, `off` | `right` | Value ruler and live cursor position |
| `colors` | `gradient`, `flow`, `solid` | `gradient` | Curve coloring mode |
| `ramp` | `heat`, `spectrum`, `ice` | `heat` | Color ramp palette |
| `theme` | `console`, `solar`, `forrest`, custom | `console` | Full UI & ramp theme (editable under `themes` in config) |
| `timebase` | `scroll`, `squish` | `scroll` | 1:1 scroll vs ~30 s real-time + compressed history |
| `journal` | `off`, `four`, `max` | `off` | Lower log pane height (`max` fills available space; `j` also cycles full-screen) |
| `kv_mode` | `auto`, `split`, `stacked`, `single` | `auto` | Multi-slot KV graph display mode |
| `lanes` | `on`, `all`, `off` | `on` | Active lanes, all loaded lanes, or hidden |
| `tick_ms` | `500`–`5000` (step `50`) | `2000` | Collector poll interval |
- **Baseline rail** is always drawn: every graph keeps a continuous floor row (braille `⣀`, block `▁`, line `─`) regardless of options — it is not configurable.
- **Unified layout order:** Settings stacks the LANES table, the four graph panes (`gen`, `prompt`, `kv`, `gpu`) and the journal in one reorderable list (legacy `sections`/`graph_order` configs migrate automatically).
- **Custom themes:** define or override any palette color (`bg`, `surface`, `fg`, `fg_bright`, `dim`, `border`, `header_bg`, `header_fg`, `button_bg`, `button_fg`, `accent`, `ok`, `warn`, `err`, `info`, `alt`, `rail`) and ramp stop list (`ramps.heat`, `ramps.spectrum`, `ramps.ice`) under top-level `"themes"` in `~/.lsmtop/config.json` (with an optional `"base": "console" | "solar" | "forrest"`).

Per-graph size (`p`, `g`, `v`, `u` → `full` / `half` / `single` sparkline)
and visibility (`P`, `G`, `V`, `U`) can also be toggled directly from the dashboard.

## Platform Support

- **Linux (NVIDIA & AMD):** Primary, tested platform — full TUI metrics, `amdgpu` sysfs (`gpu_metrics` v3.0 / `hwmon`), `nvidia-smi` single-call telemetry, `systemd` unit/journal integration, and `--log-file` tailing.
- **macOS & Windows (experimental source builds):** Cross-platform source builds are supported for community testing (`cargo build --release`).
  - Defaults to HTTP-only endpoint monitoring (`/slots`, `/metrics`, `/v1/models`). Pass `--log-file <path>` (or set `"log_file"` on a target in `~/.lsmtop/config.json`) to tail local engine log files.
  - On Windows, `nvidia-smi.exe` telemetry works automatically when in `PATH` or standard NVIDIA install directories; config lives at `%USERPROFILE%\.lsmtop\config.json`.
  - On macOS or hosts without a supported GPU backend, GPU/MEM panels are cleanly omitted with zero errors.
  - Feedback and native test reports on macOS/Windows are welcome!

## Documentation & Building

- **Full user manual:** [`help.md`](help.md) — all keybindings, mouse controls, and metric definitions.
- **Build from source:**

```sh
cargo build --release          # binary: target/release/lsmtop
```

Default features are `nvml` (NVIDIA `nvidia-smi` telemetry on Linux/Windows) and
`tls` (`rustls-tls` HTTPS support). Build with `--no-default-features --features tls`
to drop NVML while keeping HTTPS (Linux AMD sysfs works without `nvml`), or
`--no-default-features` for plain HTTP-only builds (useful for static `musl` or
toolchain-free cross-checks):

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl --no-default-features --features tls
```

- **Release quality:** Every release passes `scripts/release-gate.sh --pty-coverage`
  (unit suite, `clippy -D warnings`, and ≥ 80% `llvm-cov` coverage including PTY
  harnesses). See [`docs/release-gate.md`](docs/release-gate.md).

## Roadmap

Planned before `v1.0.0`:

- [ ] Activity-driven cross-endpoint auto-follow
- [ ] `install.sh` / distro packaging for `v1.0.0`

## License

Apache-2.0 — see [`LICENSE`](LICENSE).
