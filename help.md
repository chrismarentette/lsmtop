# lsmtop

A terminal monitor for llama.cpp, llama-swap, and Strata inference
services — also auto-detecting Basalt-Ada, Infernix, Crucible (read-only),
vLLM, SGLang, Ollama, LM Studio, TabbyAPI (ExLlama) and TGI endpoints — with live token-throughput graphs,
per-model lanes, GPU vitals, and the engine journal. lsmtop only
observes — it never starts, stops, or configures your inference servers.
Run `lsmtop --help` any time for the
option list; this file is the full guide.

## Layout

The dashboard shows, top to bottom:

- **Title bar** — the model/target name, loaded lanes (`2/11`), service
  state and PID (or the engine kind — `router` / `single` — for a plain
  server with no service unit), with a live clock at the right edge.
  A remote LAN target also wears a subtle `⇄ remote` badge. When the
  endpoint answers as a non-native engine, the bar rides its identity
  (e.g. `· vllm`, `· llama-swap`); plain llama.cpp wears none.
- **Lanes table** — one row per model lane: id, active marker, prompt
  (t/s rides the cell), TOTAL, gen (t/s rides the cell), CACHE (%,
  context occupancy), HIT (prompt-cache hit rate), context use, accept
  rate. It sits directly under the title bar, so opening and closing
  it grows cleanly downward. The line under the lanes shows `loading`
  while a model is being swapped in, `no model` when every lane is
  unloaded.
- **Graphs** — GEN t/s, PROMPT t/s and KV≈ % stacked, then GPU/APU
  utilization (with a side-by-side `MEM %` DRAM-bandwidth graph beside
  it when `gpu_mem` is on). The device row sits directly below the
  graph stack.
- **Device row** — one fixed line of local-machine hardware truth below
  the graphs and above the journal: device name, P-state, VRAM (or
  unified RAM on an APU), temperature, power (`~` when estimated,
  `/ cap` where the cap is known), clock, GPU/APU%, DRAM bandwidth,
  fan duty and a throttle badge. With the GPU graph ON the legend
  carries those numbers and the row keeps just the device name; with
  the graph OFF the same row folds the full sheet, so one line never
  says less than the pane would. Temperature, power, clock ratio and
  memory load paint on a green→yellow→orange→red heat ramp. Remote
  targets never show this row — your silicon is not theirs.
- **Journal** — engine log lines, color-coded per service.
- **Strip** — `Journal  Lanes  Settings  Quit`: click a word or press
  its key (`j`, `L`, `s`, `q`).

## Keys

| Key | Action |
|-----|--------|
| `q` / `Esc` | leave Settings or the full-screen journal; on the dashboard they quit. `Ctrl+C` always quits |
| `s` | open Settings |
| `e` | switch the shown server — Endpoint (`E` too; multi-target) |
| `j` | journal size: off → four lines → max (fills available space) → full screen → closes back to off |
| `J` | journal on/off — returns to whatever size it was last on |
| `p` `g` `v` `u` | cycle PROMPT / GEN / KV / GPU graph size: full → half → one-line |
| `P` `G` `V` `U` | show/hide that graph |
| `l` | lanes table: active models ↔ every model |
| `L` | lanes table on/off |
| `↑` `↓` (or `k`) | journal: read back / scroll down (reaching the bottom resumes live following) |
| `PageUp` `PageDown` | journal: jump ten lines |
| `End` | journal: jump back to the live tail |
| `c` | journal: clear the view |

In Settings: `↑`/`↓` (or `Tab`) move between rows, `←`/`→` choose the
`[ + ]` / `[ - ]` buttons, `Enter`/`space` presses, `q`/`Esc` go back.
At the bottom of Settings, one **Layout order** list restacks the screen —
LANES table, the four graph panes (GEN / PROMPT / KV / GPU) and the journal:
`←`/`→` pick an entry, `j`/`k` move it down/up, `J`/`K` send it to the
bottom/top. The mouse wheel scrolls the whole page.
Each graph can also be switched on or off from the Metrics options
there — with the GPU graph off, the whole slot hides (the device row
keeps its row — now a dense folded sheet of the hardware numbers).
The `gpu_mem` toggle (the side-by-side DRAM-bandwidth
graph next to the GPU/APU graph) is Settings-only by design — no hotkey —
and greys out while the GPU graph is off. Every change saves and applies
immediately.

## Mouse

- Click any strip or footer word to press it.
- In Settings, click a chip or `[ + ]` / `[ - ]` to use it.
- Scroll wheel over the journal reads back through history; scrolling
  down to the bottom resumes live following.
- Scroll wheel over a graph pans history when the graph is squeezed
  narrower than its stored range.

## Display options (Settings)

All choices persist across runs.

- **tick rate** — sampling interval, 500–5000 ms in 50 ms steps
  (default 2000). Applies at once.
- **layout order** — one list restacking the LANES table, the four graph
  panes (GEN / PROMPT / KV / GPU) and the journal pane. Reorder at the
  bottom of Settings. Applies at once.
- **single rows** — a graph minimized to one row keeps its micro-spark;
  when the row is narrow, its data points trim tail-first so the curve
  always keeps its columns.
- **chars** — how plots are drawn: `braille` (dots), `block` (bar
  columns), `line` (plain box-drawing stair-steps).
- **fill** — area under the curve: `bar`, `area`, `line`. With
  `chars = line` this row offers `off`, `vert`, `horiz` instead.
- **scale** — where the value ruler sits: `right` (default), `left`,
  `both`, `off`. The colored number riding the ruler is the current
  value; `off` removes the ruler and the number together.
- **colors** — how lines are colored: `gradient` (along the line's
  position), `flow` (pulses travel right-to-left with time), `solid`
  (each line takes its value's heat color).
- **ramp** — the palette behind colors: `heat`, `spectrum`, `ice`.
- **theme** — overall UI + ramp palette (`console`, `solar`, `forrest`, or custom entries under `themes` in `config.json`).
- **timebase** — `scroll` slides one column per tick; `squish` keeps the
  last ~30 seconds exactly real-time and compresses older history.
- **journal** — panel height: `off`, `four`, `max` (`max` fills available
  space; full screen is the `j` key).
- **lanes** — `on` shows active models, `all` shows every loaded model,
  `off` hides the table.
- **kv_mode** — multi-slot KV graph display: `auto`, `split`, `stacked`,
  `single`.
- Per graph: size `full` / `half` / `single` and visibility `on` / `off`.

## What the numbers mean

- **GEN** — decode speed (t/s rides the cell). Prefers live `/slots`
  token counts when available (staying exact even when `/metrics`
  counters are quantized, as on Strata) and falls back to `n_decode_total`
  estimation otherwise. Prompt processing is never counted as generation.
- **PROMPT** — prompt-eval speed (t/s rides the cell), averaged over the
  current busy run excluding reused KV-cache prefix tokens (so prefix
  cache hits on Strata or `llama.cpp` do not spike prompt t/s).
- **CACHE** — context occupancy (% rides the cell): how much of the model's
  context window is occupied.
- **HIT** (% rides the cell) — prefix-cache reuse: how much of the work was
  skipped because the engine already had it.
- **TOTAL** (lane table) — running token count from the engine's journal
  lines (`print_timing`), falling back to `/slots` totals when omitted.
- **ACCEPT** — speculative / draft-token acceptance rate when the engine
  reports drafting stats.
- Graphs plot one engine sample per tick, newest at the right edge.
  Nothing is smoothed: real dips and spikes appear exactly as the
  engine had them. `squish` timebase keeps the last ~30 seconds exact
  while still showing your full stored history.

## Reading the graphs

- Each panel's label row explains what it plots: PROMPT — average and
  peak prompt t/s; GEN — average, peak, and `gen%` (share of the
  model's output room in use); KV — `hit%` cache hits and `proc%` of
  time spent prompting; GPU/APU — utilization, plus `clk` (current/max
  core MHz) and `pwr` (watts, `~` when estimated, `/ cap` where the
  cap is known) where your hardware reports them. When `gpu_mem` is
  on (and the terminal is wide enough), slot 3 splits horizontally to
  place a standalone `MEM %` graph beside GPU/APU with the same height,
  style, timebase, and scale ruler, showing `clk` (memory MHz) and
  `dram` GB/s when the driver exposes them; when `gpu_mem` is off,
  GPU/APU uses the full width, and when `gpu_graph` is off, the entire
  slot hides.
- The ruler gives the value scale; the colored number on it is the live
  value. Values above 999 shorten (`1k`, `2½k`). Auto-ranged graphs
  (`PROMPT`, `GEN`) switch to `log1p` scaling automatically when values
  span a wide dynamic range (such as fast prompt bursts vs normal rates).
- A panel shrunk to a single line becomes a sparkline of the same
  series: dots, growing bars, or a stroke ladder, colored by the same
  `colors` setting.
- Titles adapt automatically to your hardware (`GPU %` or `APU %`).
  Missing hardware readings are left blank rather than guessed.

## The journal

Lines are colored per service and follow live by default. Scrolling up
parks the view so you can read; the moment you reach the bottom again
(or press `End`), following resumes on its own. The full-screen journal
is plain log rows; `c` clears the view. The pane reads the local
machine's logs: a target on this very box — loopback or its own
interface address, e.g. the house LAN IP of the machine lsmtop runs on —
counts as local and keeps the pane live. A genuinely remote LAN target
stays collapsed unless a file feeds it (`--log-file` or the target's
`"log_file"`) — with nothing to read, the `Journal` strip word rides dim
as a hint only.

## Configuration file

`~/.lsmtop/config.json` is created on first run and updated whenever you
change anything in Settings — endpoints, layout, colors, tick rate all
live there. Delete it to return to defaults. Point the `LSMTOP_CONFIG`
environment variable somewhere else to keep a second setup.

**Multiple servers.** `targets` is a list — watch as many
`llama.cpp`-compatible endpoints as you like (`llama-server`,
`llama-swap` routers, or Strata / `unbiased-strata` engines). Each
target keeps its own lanes, curves and history; `e` (or `E`) walks the
list and the whole dashboard repaints for that server. A target may be a
router (`{"kind": "router", "base_url": "http://127.0.0.1:8080"}`) or a
single-endpoint server (`{"kind": "server", "host": "127.0.0.1", "port":
8086}`, with optional `"unit"` / `"scope"` for `systemd` journal
tailing). The kind is only a starting guess: lsmtop reads what the
endpoint actually answers and scrapes it that way, so `{"kind": "auto"}`
(or a wrong label) still works. Other engines (Basalt-Ada, Strata,
Infernix, Crucible, vLLM, SGLang, Ollama, LM Studio, TabbyAPI, TGI) are recognized the same way — from
their own endpoints and metric names — and show whatever throughput and
KV truth the engine really exposes; see `docs/ENGINES.md`. A remote LAN
target is inference-only
over HTTP: it wears a `⇄ remote` badge in the title bar, and the local
hardware strip plus the GPU/APU + MEM graphs hide cleanly — this
machine's silicon never masquerades as the remote one. `e` / `E`
re-lays the whole dashboard for the selected target.
