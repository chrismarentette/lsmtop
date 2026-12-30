# Engines — what lsmtop speaks (id:d0eff2)

Every HTTP endpoint is classified by its ANSWER, never by a config label.
`src/net/adapter.rs` defines the `EngineAdapter` seam; `src/net/adapters/`
holds one module per engine and the registry whose order IS detection
priority. A resolved engine is sticky; any failed scrape resets it and the
endpoint is re-identified from payload on the next tick — the same
self-heal law as the router/single `strategy`.

## Support matrix

| Engine | Detect via | Scraped routes | Token rates | KV % | Phase |
|---|---|---|---|---|---|
| llama.cpp / UnbiasedHalo | `/slots` + `llamacpp:*` metrics (fallback: plain OpenAI listing) | `/models` `/slots` `/metrics` | native | native | native |
| Basalt-Ada | `owned_by == "basalt"` / `basalt_*` metrics (without `llamacpp:*`) | `/models` `/slots` `/metrics` (Prom 0.0.4 + JSON fallback) `/health` | `basalt_*` aliases; uncached prompt = total − prefix hits; JSON `live.tok_s` fallback | `/slots`, else `basalt_kv_cache_used/capacity_tokens` | native `/slots` |
| Strata / `unbiased-strata` | `strata:*` metrics / `owned_by == "unbiasedstrata"` (wins over vLLM compat metrics) | `/models` `/slots` `/metrics` `/health` | `strata:*` aliases (generation, uncached prompt, decode/prefill seconds, spec-decode) | `strata:kv_cache_usage_perc` / `/slots` | native `/slots`, synthetic fallback when `/slots` absent |
| Infernix | `infernix_*` metrics | `/models` `/slots` `/metrics` | `infernix_*` -> canonical `llamacpp:*` aliases (prefill, generation, spec-decode, decode rounds) | native `/slots` | native `/slots` |
| Crucible (read-only) | `owned_by == "crucible"` / `crucible_*` or `crucible:*` metrics / `GET /v1/identity` / `GET /v1/crucible/kv-pool` | `/models` `/metrics` `GET /v1/crucible/kv-pool` (+ detect-only `/v1/identity`) | `crucible_*` aliases when served | pool `used/total_bytes` or `used/total_blocks` or `usage_ratio`; metric ratio fallback | synthetic slot (busy = active streams / requests) |
| llama-swap (router) | `owned_by == "llama-swap"` / `meta.llamaswap` / `GET /running` | `/models` `/running` + ready children (`/slots` `/metrics`; `/upstream/<model>` fallback) | children are llama.cpp (router child lanes run through the seam) | children | children + loading/stopping states |
| vLLM | `vllm:*` metrics / `owned_by` containing `vllm` (incl. `vllm-frontend-rs`), unless Strata | `/v1/models` `/metrics` | `vllm:generation_tokens_total`, `prompt_tokens_total − prefix_cache_hits_total` (label sums), request decode/prefill seconds, spec-decode drafts/draft_tokens/accepted | `kv_cache_usage_perc` (fallback `gpu_cache_usage_perc`) | synthetic slot (busy = running+waiting) |
| SGLang | `sglang:*` metrics / `/get_model_info` | `/v1/models` `/metrics` `/get_model_info` | `generation/prompt_tokens_total` summed across `is_streaming` split | `token_usage` | synthetic slot (busy = running+queue) |
| Ollama | `/api/ps` + `/api/tags` envelopes / `owned_by == "ollama"` | `/v1/models` `/api/ps` `/api/tags` (`/metrics` if served) | none exposed/aliased | capacity only (`context_length`, occupancy unknown) | Idle (never fabricated) |
| LM Studio | `/api/v0/models` state/type envelope / `owned_by` contains `lmstudio` | `/v1/models` `/api/v0/models` | none exposed | capacity only (`max_context_length`) | Idle (never fabricated) |
| TabbyAPI / ExLlama | `/v1/health`, `/v1/lora`, `exllama*`/`tabbyapi*` series | `/v1/models` `/v1/health` `/v1/lora` `/metrics` | pattern aliases (`*tokens_generated*` -> GEN, `*prompt_tokens*total*` -> PROMPT; names drift per release) | `*current_context_length` / `*max_context_length` pair | Idle (no busy gauge exposed) |
| TGI | `tgi_*` metrics / `/info` | `/v1/models` `/metrics` `/info` | histogram `_sum` lines for generated/input tokens (step at request completion) | not reported (honestly blank) | busy = batch/queue gauges |

Engines without native `/slots` receive a **synthetic slot** carrying the
engine's OWN cumulative counters (`n_generated_tokens` = generation counter,
`n_prompt_tokens_processed` = prompt counter) plus KV as
`n_prompt_tokens`/`n_ctx` (ratio gauges use the `n_ctx = 100` PCT form so
the sampler's `KV = pt / n_ctx` math lands exactly). The synthetic slot is
marked `synthetic: true`; absent fields are omitted, never fabricated as
zero. The sampler's engine-truth laws then apply unchanged: GEN comes only
from organic counter deltas, advancing prompt deltas are the prefill
evidence, and an engine without an activity signal shows Idle rails instead
of a guess.

### Known limitations (by design, honest absence)

- **Crucible** is strictly read-only: only GET routes are scraped; the
  mutating `POST /v1/crucible/kv-pool/release` is never called.
- **llama-swap** probes only `state == "ready"` children (never triggers an
  auto-load); `starting`/`stopping` surface as lifecycle markers. A ready
  child whose direct routes answer neither `/slots` nor `/metrics` is
  retried via `/upstream/<url-encoded model>`.
- **vLLM / SGLang / TGI** token totals ride request-level counters: vLLM
  decode/prefill seconds and TGI histogram `_sum` lines step at request
  completion, so live curves can lag/burst at boundaries; TGI reports no KV
  occupancy. Synthetic-slot engines expose one aggregate lane.
- **Ollama / LM Studio / TabbyAPI** expose no token-throughput counters (and
  TabbyAPI no busy gauge), so their lanes stay Idle with capacity/context
  truth only.
- Lanes whose `/slots` or `/metrics` route stays silent carry an explicit
  middle-dot marker (`no-tel` / `no-slots` / `no-prom`) instead of blank
  dashes.
- Remote targets never probe local GPU/MEM hardware; engines that export
  `basalt_gpu_*` / `strata:gpu_*` metrics may populate the remote hardware
  strip, tagged `(remote)`.

Add-only law: adapters ADD canonical `llamacpp:*` aliases and never rewrite
the engine's own series — a llama.cpp endpoint that also carries foreign
keys keeps its own truth (negative-control tested). Strata detection runs
before vLLM so upstream Strata's `vllm:*` compatibility metrics never
misclassify it.

## Offline regression (no engines required)

- `tests/fixtures/engines/<id>/` — real-shaped payloads per engine:
  `models.json`, `slots.json`, `metrics.txt`/`metrics.prom`, `probe__<path>.json`
  (route key: trim `/`, `/` → `__`, real underscores kept verbatim).
- `tests/engine_adapters.rs` — detection matrix: each fixture must win its
  OWN adapter and every other adapter must reject it (cross-claim negative
  controls) + canonical-table tests per engine (Crucible is covered inline
  with identity/kv-pool probes; `strata-nemochonk` adds router-child cases).
- `tests/engine_http_mock.rs` — deterministic loopback mock serving only
  the routes each engine really answers; cold-probe → resolve → scrape
  end-to-end through the real `Scraper` and the collector thread, including
  router swap lifecycle and `/upstream` fallback.
- `tests/fixtures/engines/<id>/replay.jsonl` + `tests/engine_replay.rs` —
  per-tick replay traces (raw prom bodies / engine JSON routes) pushed
  through detect → normalize → derive_slots → `engine::slot_phase`,
  asserting the idle → prefill → decode law for vLLM/SGLang/Strata/Infernix
  and honest absence elsewhere.

## Adding an engine

1. New module in `src/net/adapters/`: implement `EngineAdapter`
   (`id`, `detect`, `plan`, plus `normalize` / `derive_slots` /
   `models_fallback` / `detect_extras` as the dialect needs).
2. Register it BEFORE the engines it could be confused with
   (`mod.rs::registry`); never add branches to the scraper or sampler.
3. Ship `tests/fixtures/engines/<id>/` payloads + `replay.jsonl` and add
   the directory to the `ENGINES` matrix in `engine_adapters.rs` and a
   mock test in `engine_http_mock.rs`.
4. Metric names must be verified against the engine's own docs/source,
   and counters split across label sets must be aliased via `alias_sum`
   (the parsed map alone keeps only the last series).
