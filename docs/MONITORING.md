# Monitoring: the Monitor view and the engine metrics contract

Epic #3 (Monitoring), issue #23. Written 2026-12-26 against HEAD `92531ed3`.
This document is the UI-developer reference for the Monitor page and for every
metrics endpoint the engine exposes. Everything below was read from the code,
not inferred; the source reference for each claim is given inline.

Authoritative sources:

- Engine: `src/serve.rs` (`Stats` ~1312-1390, `SlotSnapshot` 1279-1289, `Last`
  1392-1409, `Totals`/`Usage` 1411-1433, `slots_for`/`inline_slots_reply`
  1254-1272, `prometheus()` 1688-1736, `system()` 1750+, `gpu_util()` 1811+,
  `Keys::who` 641-651), `src/main.rs` (route gates 4018-4056, 4138, 4177,
  7085-7098; `/slots` in `handle` 7329-7332; `usage_json`/`usage_file`
  6842-6856).
- UI: `ui/src/app.rs` (`monitor_view` 5594+, `metric_cards` 1348+,
  `engine_state_card` 5419+, `poll_controls_card` 5337+, `poll_banner`/
  `poll_warning` 5189-5290, `PollHealth` 1111-1160, `slot_row_*` 1452-1600,
  `recent_rows` 1784+, `chat_totals_card` 5537+), `ui/src/settings.rs`
  (cadence 9-20, 46-49), `ui/src/history.rs` (ring buffer + sparklines),
  `ui/src/engine/sessions.rs` (`ChatStats` 45-70), `ui/src/engine/process.rs`
  (polls 136, 230-234).

## 1. The Monitor view (UI)

The Monitor page is `monitor_view` in `ui/src/app.rs` (~5594). The app polls
only two endpoints — `GET /api/stats` and `GET /slots`
(`ui/src/engine/process.rs:136, 230-234`) — and renders everything from those
two payloads plus the persisted chat store.

### Section layout (top to bottom)

1. **Title + subtitle** — "System activity"; the subtitle states the effective
   poll state: "Live engine readings, refreshed every ".cadence_label(...)"."
   or "Polling paused — readings frozen at the last update." (#16).
2. **Polling controls card** (#16, `poll_controls_card` ~5337) — cadence
   buttons 250 ms / 500 ms / 1 s / 2 s (the selected one is a primary button;
   the choice persists to `settings.json` on click) plus a Pause/Resume toggle
   and an accent "paused" pill while paused.
3. **Warning banner** (#15, `poll_banner` ~5247) — amber, shown only when a
   poll is failing (suppressed while paused). Text names the failing endpoint
   ("stats"/"slots") and the age of the oldest reading still on screen; a
   "Restart engine" action is offered only when an unreachable endpoint is
   also stale — HTTP error answers (engine reachable) never get the restart
   CTA.
4. **Engine lifecycle empty states** — "Engine stopped" (with Restart engine
   button) when the engine process is not running, and "Starting the engine…"
   (spinner) while it launches (#15, ~5373/5398). These return early; nothing
   below renders.
5. **Engine identity/state card** (#11, `engine_state_card` ~5419) — model
   name (or "No model loaded"), a state badge colored by `state`
   (generating/reading = accent, loading = amber, else muted), a spinner +
   "loading model…" while `loading`, backend · device, "ctx N tokens · M
   slots", uptime, and an amber "auto-unloaded — the next chat request loads
   the model again" line when `unloaded` is set. Absent until the first stats
   poll answers.
6. **Metric cards grid** (`metric_cards` ~1348, extracted for #22) — a
   3-column grid of cards, each label + big value + subtitle. Cards whose
   source field is absent/null are omitted; Context / Prompt tokens /
   Completion tokens / Busy replies always render with zero defaults. In
   display order:
   | Card | Source field(s) | Subtitle |
   |---|---|---|
   | VRAM | `vram` [used, total] | "used / total" |
   | Process memory | `system.rss` (+ `ram_cap`) | "RSS / host RAM cap" once `ram_cap` > 0, else "engine RSS" (#12) |
   | CPU | `system.cpu_pct` | "engine process" |
   | Context | `ctx` | "tokens" |
   | Prompt tokens | `prompt_tokens` | "N cached" (`cached_tokens`) |
   | Completion tokens | `completion_tokens` | "N requests" (`requests`) |
   | Live prefill | `live_prefill_tok_s` | "current generation" |
   | Prompt progress | `live_prompt_read` / `live_prompt` | shown only while `state` == "reading" (#12) |
   | Busy replies | `busy` | "N live tokens" (`live_tokens`); always rendered (#12) |
   | KV in host RAM | `kv_host_bytes` | "offloaded cache" |
   | KV block cache | `kv_cache` [hits, misses] | "N% hit rate" or "no lookups yet" (#12) |
   | Expert cache | `experts` [hits, misses] | "hits / misses" |
   | Speculative drafts | `drafts` [tried, accepted] | "tried / accepted" |
   Byte values format as GiB (1 decimal) at/above 1 GiB, MiB below, em dash
   for missing/non-integer (`gi` ~1279).
7. **Sparklines** (#17) — the VRAM, Process memory (RSS), CPU and Live
   prefill cards carry a 32-column block-character sparkline
   (`SPARK_CHARS` ▁▂▃▄▅▆▇█, `ui/src/history.rs`) over the client-side history
   ring buffer: 120 timestamped samples (`HISTORY_CAPACITY`), ≈ 60 s at the
   default 500 ms cadence, oldest evicted FIFO. A sparkline renders only with
   ≥ 2 samples holding the metric. Pausing freezes the sparkline with no
   special case. `history.rs` also has a designed-in `decode_tok_s` sample
   field and `Metric::DecodeTokS` variant (reads `live_decode_tok_s` when
   present) — **no gauge card renders it yet** (see §7).
8. **Recent requests table** (#13) — the engine's `Stats.recent` (oldest
   first on the wire) shown newest first, columns: Time (UTC), Model, Prompt,
   Cached, Completion, Prefill ms, Decode ms, tok/s (completion_tokens /
   decode_ms), Finish. Capped at the latest 15 rows (`RECENT_CAP` = 15,
   `ui/src/app.rs:1760`) with a "Show all N" / "Show latest 15" toggle.
   Refreshed by the same stats poll; identical payloads never reshuffle rows.
9. **Per-chat totals card** (#18, `chat_totals_card` ~5537) — every listed
   chat with its accumulated Requests, Prompt, Cached, Completion, Mean
   prefill ms, Mean decode ms, read from the additive optional `stats` key
   (`ChatStats`, `ui/src/engine/sessions.rs:45-70`) this app persists on each
   chat JSON — **not** from the live poll. Chats without stats show zeros and
   dash means. Refreshed on list refreshes and page opens.
10. **Slots card** (#14, ~5834) — one row per `GET /slots` record: "slot N"
    title, busy/idle dot + label, a context progress bar filling
    `n_ctx_processed / n_ctx` (clamped to [0,1]), "cache N" (`n_cache_tokens`)
    and evaluated-token count. Empty states (below) replace the rows.

### Update cadence (#16)

- Options: 250 / 500 / 1000 / 2000 ms (`MONITOR_CADENCE_OPTIONS`,
  `ui/src/settings.rs:11`); default 500 ms (`DEFAULT_MONITOR_CADENCE_MS`),
  persisted as `monitor_cadence_ms`. A hand-edited out-of-range value falls
  back to the default (`sanitize_monitor_cadence`, settings.rs:19) rather than
  driving the poll at a weird rate.
- The cadence applies while the Monitor page is visible; on any other page the
  stats/slots poll runs at a reduced 2000 ms (`REDUCED_STATS_INTERVAL_MS`,
  `ui/src/app.rs:34`) — the sidebar engine card only needs
  state/backend/device. Pause stops polls entirely (`stats_poll_interval_ms`
  returns None, app.rs:1174-1187).

### States: health, stale, empty (#14, #15, #16)

Each endpoint (stats, slots) has a `PollHealth` (`ui/src/app.rs:1111-1160`)
tracking: consecutive failures, consecutive **transport** failures
(`unreachable` — the engine did not answer at all) vs the last **HTTP error
answer** (`last_http` — engine reachable, endpoint errored), and the last
success time. Transport and HTTP failures are tracked separately so only the
former raise the "engine unreachable" alarm.

- **Stale**: after `POLL_STALE_AFTER` = 3 consecutive polls without data, the
  affected cards get an amber "stale" pill and 0.55 opacity. While paused the
  stale mark is suspended (`stale_marked`, app.rs:1165) — a freeze is
  intentional, not a failure; failures earned before the pause resurface on
  resume. Recovery is automatic on the next success.
- **Stats empty states** (in `monitor_view`): engine stopped / engine starting
  (above); transport failures before any success → "No stats yet — the stats
  poll is failing"; an HTTP error answer → "No stats yet — the stats poll
  returned HTTP {status}: {message}" (neutral, no alarm); first poll pending →
  spinner + "Waiting for the first stats poll…".
- **Slots empty states** (`slots_empty_state`/`slots_empty_message`,
  app.rs:1519-1560): transport failure → "no slot data — the slots poll is
  failing"; HTTP 503 → "no model loaded — load a model to see slot state";
  HTTP 501 → "slot state not available for this backend"; other HTTP errors →
  the endpoint's own message; no answer yet → "waiting for the first slots
  poll…". 503/501 are expected empty states from a reachable engine, shown
  without alarm.

## 2. `GET /api/stats` — field contract

Serde-serialized `serve::Stats` (`src/serve.rs:1312-1390`) plus two fields the
route injects (`system`, `uptime_s`; `src/main.rs:4050-4052`). Answered on the
connection thread after `refresh_live()` so the live rates are current on
every read. Fields marked `#[serde(skip)]` in the struct — `file`, `ctx_train`,
`own`, `efforts`, `slot_list`, `prefill_base`, `prefill_started`,
`decode_base`, `decode_started` — are **not** in the JSON.

| Field | Type | Null when | Meaning (source: `src/serve.rs` field docs) |
|---|---|---|---|
| `model` | string \| null | no model loaded/loading | The loaded model's name, or the one loading |
| `loading` | bool | — | A model is loading |
| `unloaded` | bool | — | `--auto-unload` freed the model; a chat request loads it again |
| `backend` | string | — | The compute backend name ("cuda", "vulkan", "hip" or "cpu"; the field doc lists cuda/vulkan/cpu) |
| `device` | string | — | The GPU's name |
| `ctx` | uint | — | Context limit in tokens |
| `slots` | uint | — | Requests decoded at once (`--parallel`) |
| `vram` | [used, total] uints \| null | not measured (no GPU backend / external server) | Device memory in use and total, measured after the load and after each request |
| `gpu_util_pct` | float \| null | CPU backend, external server (`Runner::Slot`), no usable counter, non-Windows | GPU compute utilization of this process, 0-100, same cadence as `vram` (#21; §7) |
| `ram_cap` | uint \| null | undetectable | Host RAM cap in bytes (`total - --ram-margin`, or `--max-ram`) |
| `experts` | [hits, misses] uints \| null | no MoE expert cache | MoE expert cache hits/misses since the model loaded |
| `drafts` | [tried, accepted] uints \| null | no speculative decoding | Speculative drafts tried/accepted since the model loaded |
| `kv_host_bytes` | uint \| null | `--kv-offload` off | QSA K/V held in host RAM |
| `kv_cache` | [hits, misses] uints \| null | offload off or cache has not run | QSA block-cache hits/misses since the model loaded |
| `draft_kind` | string \| null | no draft label | Label for `drafts` (unload summary of `Runner::Own` models) |
| `busy` | uint | — | Replies being generated |
| `live_tokens` | uint | — | Their tokens so far |
| `state` | string | — | "idle", "loading" (model loads), "reading" (prompt prefills), "generating" (reply decodes) |
| `live_prompt` | uint | — | Prompt tokens of the newest in-flight request |
| `live_prompt_read` | uint | — | How many the model actually processed (prefix-cache hits excluded) |
| `live_prefill_tok_s` | float | — (0.0 while unknown/idle) | Engine-measured mean prefill rate of the in-flight request |
| `live_decode_tok_s` | float | — (0.0 while idle or prefilling) | Reply tokens decoded per second since the decode phase began (#20; §7) |
| `requests` | uint | — | Chat requests answered since start |
| `prompt_tokens` | uint | — | Prompt tokens of answered requests |
| `cached_tokens` | uint | — | Prompt tokens reused from earlier requests |
| `completion_tokens` | uint | — | Reply tokens of answered requests |
| `recent` | array of `Last` | — (empty until first reply) | Latest requests, oldest first, at most 40 |
| `system` | object | — (injected by the route) | `serve::system()` (`src/serve.rs:1750+`; full block on Linux and Windows — elsewhere only `threads`): `threads`, `cpu_pct` (CPU use over the time since the previous call; null only when two consecutive samples fall in the same clock tick, `dt == 0` — the first call after server start reports the average since boot, `PREV` starts at (0,0) and the OS counters are since boot), `ram_total`, `ram_used`, `rss` (this process), `cpu` (CPU name) |
| `uptime_s` | uint | — (injected by the route) | Seconds since the server started |

`recent[]` records (`Last`, `src/serve.rs:1392-1409`): `at` (unix seconds when
the request started), `model`, `system_tokens`, `cached_tokens`,
`prompt_tokens`, `completion_tokens`, `prefill_ms` (up to the first token),
`decode_ms`, `finish` (finish reason string).

## 3. `GET /slots` — record contract and behaviors

Envelope: `{"slots": [SlotSnapshot, ...], "n_slots": N}`. One record per slot
(`SlotSnapshot`, `src/serve.rs:1279-1289`), published by the model thread so a
connection thread can answer without queueing behind an in-flight generation:

| Field | Type | Meaning |
|---|---|---|
| `id` | uint | Slot index |
| `n_ctx` | uint | The slot's context size |
| `is_processing` | bool | A request is being read/generated on this slot |
| `n_prompt_tokens` | uint | Prompt tokens of the current request |
| `n_prompt_tokens_processed` | uint | How many of them are processed |
| `n_ctx_processed` | uint | Context positions processed (tracks `n_prompt_tokens_processed`) |
| `n_cache_tokens` | uint | Cached prompt tokens (reset when a different owner takes the slot) |
| `owner` | uint | Owning key's id (0 for admin/open; a hash of the key otherwise — `Keys::who`, `src/serve.rs:641-651`) |
| `search_start` | uint | Prefix-cache search start position |
| `n_evaluated_tokens` | uint | Tokens evaluated on this slot |

Status behaviors (`inline_slots_reply`, `src/serve.rs:1264-1272`; mirrored in
`handle()` at `src/main.rs:7329-7332`):

- **503 Service Unavailable** `{"error": {"message": "no model loaded", "type":
  "server_error"}}` — no model loaded, a model is loading, or the model was
  auto-unloaded.
- **501 Not Implemented** `{"error": {"message": "slot state is not available
  for this model", "type": "not_supported_error"}}` — a model is loaded but
  exposes no slot state (empty `slot_list`; CPU/own-backend models).
- **200 OK** otherwise. While a single slot is `reading`, the connection
  thread advances its `n_prompt_tokens_processed`/`n_ctx_processed` from
  `live_prompt_read` before answering (`src/main.rs:4177-4189`).

Access: any key may read `/slots` (it is in the customer allowlist,
`src/main.rs:7096`), but `slots_for` (`src/serve.rs:1254-1261`) filters the
array for a customer key to only the slots whose `owner` equals that key's id
— a customer cannot read another key's owner id or cached prompt length. An
admin key (or an open server, no keys configured) sees every slot.

## 4. `GET /metrics` — Prometheus contract

`Stats::prometheus()` (`src/serve.rs:1688-1736`), served as
`Content-Type: text/plain; version=0.0.4` after `refresh_live()`
(`src/main.rs:4032-4041`). All metrics carry the `strata_` prefix. Conditional
metrics appear/disappear with the backend state, so a scraper must tolerate
their absence.

| Metric | Type | Present when | Meaning |
|---|---|---|---|
| `strata_up` | gauge | always | 1 when a model is loaded and not loading |
| `strata_slots` | gauge | always | Requests generated at once (`--parallel`) |
| `strata_busy` | gauge | always | Replies being generated |
| `strata_waiting` | gauge | always | Requests being read, generated or queued (open connections − 1) |
| `strata_uptime_seconds` | counter | always | Seconds since the server started |
| `strata_requests_total` | counter | always | Chat requests answered since start |
| `strata_prompt_tokens_total` | counter | always | Prompt tokens of answered requests |
| `strata_cached_prompt_tokens_total` | counter | always | Prompt tokens reused from earlier requests |
| `strata_completion_tokens_total` | counter | always | Reply tokens of answered requests |
| `strata_vram_used_bytes` | gauge | `vram` measured | Device memory in use |
| `strata_vram_total_bytes` | gauge | `vram` measured | Device memory in total |
| `strata_ram_cap_bytes` | gauge | `ram_cap` known | Host RAM cap (total minus margin, or `--max-ram`) |
| `strata_expert_hits_total` | counter | `experts` present | Routed experts found on the GPU since load |
| `strata_expert_misses_total` | counter | `experts` present | Routed experts computed on the CPU since load |
| `strata_kv_host_bytes` | gauge | `kv_host_bytes` present | QSA K/V held in host RAM (`--kv-offload`) |
| `strata_kv_cache_hits_total` | counter | `kv_cache` present | QSA block-cache hits since load |
| `strata_kv_cache_misses_total` | counter | `kv_cache` present | QSA block-cache misses since load |
| `strata_context_limit_tokens` | gauge | model loaded, not loading, not unloaded, and `ctx` != 0 | Context limit of the loaded model |
| `strata_model_info{model="..."}` | gauge | model loaded, not loading, not unloaded — emitted regardless of `ctx` (no `ctx` != 0 requirement; that guard wraps only `strata_context_limit_tokens`) | The loaded model by its public name (label-escaped) |
| `strata_live_decode_tok_s` | gauge | **always** (0 while idle) | Reply tokens decoded per second since the decode phase began (#20) |
| `strata_gpu_util_pct` | gauge | `gpu_util_pct` measured | GPU compute utilization of this process, 0-100 (#21) |

## 5. `GET /api/usage` — all-time totals (#19)

Admin-gated like `/api/stats` (same gate, `src/main.rs:4030`, handler
4042-4045). Answers the `usage.json` totals — the same JSON
`rustingstrata stats` prints — loaded from disk on every request
(`usage_json`, `src/main.rs:6847-6853`), so the route stays current while the
server runs; each answered chat writes the file through `Usage::add`
(atomic tmp+rename under a lock file, `src/serve.rs` `Usage::add`).

Shape (`Usage`/`Totals`, `src/serve.rs:1411-1433`):

```json
{"models": {"<model>": Totals, ...}, "keys": {"<key name>": Totals, ...}}
```

`Totals` fields: `requests`, `prompt_tokens`, `cached_tokens`,
`completion_tokens`, `prefill_ms` (summed), `decode_ms` (summed), `first` and
`last` (unix seconds of the first and latest request). The key name is "open"
without `--api-keys`. File location: `usage.json` next to the models folder
(`usage_file`, `src/main.rs:6842`). A missing file answers 200 with empty
totals (`{"models": {}, "keys": {}}`); a corrupt file answers 500 naming the
file.

## 6. Admin gating and the other read routes

The gate at `src/main.rs:4030-4031` answers `GET /api/stats`, `GET /api/usage`
and `GET /metrics` on the connection thread (never queued behind a generation)
only when the caller is an **admin**: an admin key, or — on an open server with
no keys configured — any caller that passes the Host check, who reads as the
implicit admin `Who { id: 0, admin: true }` (`Keys::who`, `src/serve.rs:641-646`).
A bad key or Host falls through to `handle()`, which refuses it: 401 for a
missing/wrong key, and 403 for a **customer key** on any route outside its
allowlist (`src/main.rs:7096-7098`: `/v1/chat/completions`, `/v1/messages`,
`/v1/messages/count_tokens`, `/v1/models`, `/tokenize`, `/detokenize`,
`/slots` — the 403 message lists exactly these). Customer keys therefore
cannot read `/api/stats`, `/api/usage` or `/metrics` at all.

| Route | Who can read | Notes |
|---|---|---|
| `GET /api/stats` | admin only | §2; connection-thread answer, `refresh_live()` first |
| `GET /api/usage` | admin only | §5 |
| `GET /metrics` | admin only | §4 |
| `GET /slots` | any key; customers see only their own slots | §3 (`slots_for` filter) |
| `GET /health` | anyone — no key, no Host check | Load-balancer probe (`src/main.rs:4018-4027`): 200 `{"status": "ok", "service": "rustingstrata", "model", "max_context", "waiting", "slots"}` when a model is loaded (an auto-unloaded model still answers 200 with `"unloaded": true` instead of `"slots"`); 503 `{"status": "loading"}` while loading, `{"status": "no model"}` when idle |
| `GET /v1/models` | any key or Host check (`src/main.rs:4138`) | Lists the loaded model with `reasoning_efforts` and `meta {n_ctx, n_ctx_train, reasoning_effort}`; an **admin** additionally sees the other offered models by file name (a chat naming one loads it); customer keys see only the loaded model |

## 7. Engine-side capabilities: landed vs remaining (epic #3)

The issue's original "engine-side pending" list is outdated — all three engine
children have landed and are committed:

- **#19 — `GET /api/usage`: landed.** Contract in §5.
- **#20 — live decode rate: landed.** `live_decode_tok_s` in `GET /api/stats`
  (always present, 0.0 while idle or prefilling) and the
  `strata_live_decode_tok_s` gauge in `GET /metrics` (always present, so a
  scraper can read it unconditionally). Semantics (`src/serve.rs` field doc +
  `refresh_live` ~1653): reply tokens decoded per second since the decode
  phase began (the first token after the prefill), measured from
  `live_tokens` on each stats read. Under `--parallel`, `live_tokens` is
  server-wide, so the rate counts every token decoded since this request's
  decode began.
- **#21 — GPU utilization: landed.** `gpu_util_pct` in `GET /api/stats`
  (null where unmeasurable) and the `strata_gpu_util_pct` gauge in
  `GET /metrics` (present only when measured, so it appears/disappears with
  the backend). Source (`gpu_util`/`windows_gpu_util`, `src/serve.rs:1811+`):
  on Windows the PDH `GPU Engine(*)\Utilization Percentage` counters kept to
  this process's instances and reduced to the busiest engine — the
  per-process number Task Manager shows; an OS-level source, so it serves HIP
  and Vulkan alike. Sampled on the same cadence as `vram` (after the load and
  after each request, never in the token loop); the PDH query stays open
  between samples because the counters are interval counters. `None` on the
  CPU backend, an external server (`Runner::Slot`), or no usable counter;
  non-Windows returns `None` for now (rocm-smi would be the HIP source on
  Linux).

Genuinely remaining gaps (all UI-side; the engine contract is complete):

- **No Monitor gauge card renders `live_decode_tok_s` yet.** `ui/src/history.rs`
  has the designed-in slot — a `decode_tok_s` sample field read from
  `live_decode_tok_s` when present, and a `Metric::DecodeTokS` variant — but
  no card consumes it (only unit tests construct the variant today); the
  series fills in by itself once a card reads it. `#17` delivered the ring
  buffer and the four wired sparklines (VRAM, RSS, CPU, prefill tok/s) only.
- **No Monitor gauge card renders `gpu_util_pct`**, and the history ring
  buffer has no GPU-util sample field either. `#21` delivered the engine null
  contract only.
- **The app does not consume `GET /api/usage` or `GET /metrics`.** The UI
  polls only `/api/stats` and `/slots` (`ui/src/engine/process.rs:136,
  230-234`); the all-time totals card on the Monitor page is the per-chat
  `ChatStats` accumulation (#18), not the server's `usage.json` totals.

## 8. Related docs

- [APP_PLAN.md](APP_PLAN.md) — the app plan; §5 "Feature design → Dashboard"
  holds the original dashboard panel design this page implements.
- [USAGE.md](USAGE.md) — engine CLI flags (`--parallel`, `--api-key`,
  `--kv-offload`, `--auto-unload`, `--ram-margin`/`--max-ram`) the metrics
  above depend on.
