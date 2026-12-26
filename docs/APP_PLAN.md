# App Plan: RustingStrata desktop app (WinUI 3 via windows-reactor)

## Implementation status (2026-12-20)

Update 2026-12-25: **epic #4 (Chat view) landed** — all child issues #51-#67 and #80
merged. The chat experience went from bring-up quality to the finished feature set:
single-pass block parser keeping fenced blocks in source order (#51); Enter-to-send,
transcript auto-scroll, sidebar relative timestamps + most-recent-first ordering
(#52-#54); full inline markdown (bold/italic/strikethrough/code spans/links),
lists with one nesting level, blockquotes, pipe tables as monospace grids, code
cards with language badge + Copy (#55-#58); collapsible Thoughts sections, live
generation indicator (elapsed + tok/s), mid-stream error recovery with incomplete
marking + Retry (#59-#61); artifact cards with derived titles + Copy + Open-in-browser,
preview pane fallback notice after ~8 s + unique temp files (#62-#63); sidebar
rename, message actions Copy/Regenerate, new-chat empty state with suggestion
cards (#64-#66); wake-load send fix with "Waking model…" state (#80); test
coverage extraction into `blockplan.rs` + gap fills (#67, 212 tests). See the
phase rows in the status table below. `ui/README.md` updated to match (issue #68).

Update 2026-12-24: **shell redesigned to match Basalt Studio**
(github.com/ProteusFR/Basalt-Studio — an Electron/React app whose UI adapts the
Strata interface; the user pointed at its Model manager screen as the target
design). The custom three-column shell was replaced with Basalt's layout:
full-height left sidebar (260px, collapsible to a 72px rail) with brand row,
green New chat button, flat Chats list (search toggle, per-row delete with
confirmation), engine status card and Models/Monitor/Settings navigation; main
column with a 64px header (page title, chat model picker, status pill) over the
page content. New `ui/src/theme.rs` ports Basalt's dark design tokens
(`ui/strata/tokens.css` `[data-theme="dark"]`): `#0e1113` background, `#161a1d`
surfaces, `#2a3036` hairlines, `#34d399` emerald accent, 8/14/20px radii; the
window is forced to `WindowTheme::Dark`. Pages: Chat (emerald right-aligned user
bubbles, surfaced assistant cards, rounded composer card), **Models** (new model
library: folder card + per-model rows with green Load buttons / Loaded badges),
**Monitor** (metric cards + slots), **Settings** (Engine/Chat cards). The
workspaces tree UI was removed in favor of Basalt's flat chat list (the store
format keeps its `project` field; the engine client's projects API was removed
as unused). The WebView2 preview column stays in the tree at all times (zero
width unless a preview is open) so page switches never destroy the control.
Build clean (0 warnings), 30 tests pass. Note: CoreWebView2 initialization via
reactor 0.101's `request_core_web_view2` was observed to stall on this machine
(completion never fires; reproduced in a minimal app and via the
`windows-webview` crate's reactor feature) — the preview pane may stay black;
the globe toolbar button (open in browser) is the fallback.



Built and verified end-to-end on the dev machine (RX 7900 XTX, TheRock HIP).
Update 2026-12-20 (v2 shell): per the user's reference screenshot, the
NavigationView shell was replaced with a custom three-column layout — full-width
top bar (logo + collapse | title + model picker | preview tab with refresh and
open-in-browser), workspaces tree sidebar (projects from the store's
`/api/projects`, expandable, with create-workspace dialog and per-chat workspace
assignment chip), markdown message rendering (`ui/src/markdown.rs`, RichTextBlock
runs), composer sampling presets, and the WebView2 artifact preview column
(~4:3 center/preview split). Verified live again (model load, chat, artifact
preview, session save); 30 tests pass.
Update 2026-12-20 (later same day): **shell redesigned** per the user's reference
screenshot — sessions moved into the NavigationView pane (with search + New chat +
delete confirmation dialog), model picker moved to the header, model status card in
the pane footer, and a **right-side artifact preview column** rendering HTML/SVG
artifacts live via WebView2 (reactor 0.101 exposes no navigation API on its WebView2
declaration, so `ui/src/preview.rs` defines ICoreWebView2 itself — IID and vtable
layout copied from webview2-com-sys — and calls NavigateToString through
`ElementRef::request_core_web_view2`). Artifact cards under replies offer Preview.
Verified live: self-test reply produced an HTML artifact, extracted, previewed
(`selftest: preview preview.html`) without crashing, session saved. 22 tests pass.

| Plan phase | Status | Evidence |
|---|---|---|
| 1 — UI skeleton, model picker, streaming chat, stop | **Done** | Self-test log: engine spawned, model loaded on HIP in ~16-22 s, 21/70/73-token replies streamed and finished (`finish=stop`) |
| 2 — Dashboard (global stats + live slots) | **Done** | `/api/stats` + `/slots` polled every 500 ms; panels render model/state/VRAM/experts/KV/drafts/totals/slots; as-built contract in [MONITORING.md](MONITORING.md) (issue #23) |
| 3 — Session management | **Done** | Sessions stored via the engine's shared chat store HTTP API (`/api/chats`); auto-save after each reply verified on disk (`chats/chat*.json` with nodes + reasoning); list/open/delete/new wired |
| 4 — Settings + persistence | **Done** | `ui/src/settings.rs`: models dir, engine flags, HIP/ROCm paths, system prompt, sampling; atomic JSON save; Restart engine |
| 0/5 — engine facade + embedded impl | **Not done** | App runs the engine as a child process (`engine/process.rs`) behind the `Engine` trait; the embedded impl is the remaining work |
| Icon | **Done** | `ui/assets/` (SVG + PNGs + ICO, sub-agent); staged next to the exe by `ui/build.rs`, applied via `WindowVisuals::icon` |
| Epic #4 Ph 1 — correctness & quick wins (#51-#54) | **Done** | Single-pass block parser keeps fenced blocks in source order (`blockplan.rs`); Enter-to-send + Shift+Enter newline; transcript auto-scroll with scroll-pinning (`at_bottom`/`ScrollFollow`); sidebar relative timestamps + most-recent-first ordering (`relative_time`) |
| Epic #4 Ph 2 — rendering depth (#55-#58) | **Done** | Inline markdown: bold/italic/strikethrough/code spans/links (`markdown.rs` `inline_runs`); ordered/nested lists (one level) + blockquotes; pipe tables as monospace grids (`table_grid`, display-width aware); code cards with language badge + Copy (`blockplan.rs` `badge_label`) |
| Epic #4 Ph 3 — streaming & reasoning UX (#59-#61) | **Done** | Collapsible Thoughts section (`ThoughtsState`, expanded-while-streaming derived default); live generation indicator (`live_indicator_text`: elapsed + tok/s); mid-stream error marks reply incomplete + Retry (`ReplyStatus::Incomplete`, additive `incomplete` node marker) |
| Epic #4 Ph 4 — artifacts & preview (#62-#63) | **Done** | Artifact cards with derived titles (`derive_title`: first `<title>` else `preview.{ext}`) + Copy + Open-in-browser; preview fallback notice after 8 s (`FALLBACK_NOTICE_THRESHOLD`) + unique temp files per artifact |
| Epic #4 Ph 5 — session & message management (#64-#66) | **Done** | Sidebar inline rename (pencil icon, load-edit-save via `save_session`); message actions Copy any message + Regenerate last reply (linear, replaces); new-chat empty state with 3 suggestion cards prefilling the composer |
| Epic #4 Ph 6 — cross-cutting (#67, #80, #68) | **Done** | #67: `blockplan.rs` extraction + gap fills, 212 tests passing; #80: wake-load send fix with "Waking model…" state (~26 s wake wait tolerated); #68: this docs update (`ui/README.md` + `docs/APP_PLAN.md`) |
| Tests | **Done** | 212 tests passing (`cargo test` in `ui/`, issue #67 audit): HTTP/SSE client, chat streaming + stop against a mock server, settings persistence, session store shape, artifact extraction/title derivation, markdown subset, block planning, app-level pure helpers (retry/incomplete, regenerate, relative timestamps, scroll pinning, thoughts state) |
| Docs | **Done** | `ui/README.md` user guide (updated for epic #4 feature set, issue #68) |

Deviations from the original plan, with reasons:

- **Sessions go through the server's HTTP store API**, not `rusting_strata::chats` directly: the process-engine path must not depend on the engine lib (it is an optional, feature-gated dependency for the future embedded impl). The store files are the same ones the web page uses.
- **Token streaming uses a polled bus** (`engine::Bus` + `set_local_timeout` drain): windows-reactor 0.101 exposes no public cross-thread message sender (`ComponentSender` has no public constructor), so the plan's `ComponentSender` streaming was replaced with a background thread pushing into an `Arc<Mutex<Bus>>` drained on a 100 ms UI timer.
- **Added a headless self-test mode** (`$STRATA_UI_SELFTEST`) and event log (`$STRATA_UI_LOG`) so the full loop (engine start → load → chat → session save) is verifiable without clicking the UI.
- **Settings include HIP/ROCm paths**: discovered during verification that a double-clicked app has no ROCm environment, so HIP loads fail until `STRATA_HIPRTC`/`ROCM_PATH` are configured for the child process.

## Scope
 a native Windows app with a **dashboard** (global + per-session statistics), **session management**
(chat list, chat view, preview pane) and **settings**, with the inference engine **embedded in the app process**.
The app is a **separate crate and a separate binary** so rebases from upstream RustingStrata never touch it.

This plan extends [UI_PLAN.md](UI_PLAN.md) (which verified windows-reactor v0.101 and the engine's current
state) with the dashboard/session/settings scope and the embedding strategy. The embedded web chat page
(`src/web/index.html`) stays out of scope.

## 1. What the engine gives us today (verified in the code)

- The repo is a **single package**: library `rusting_strata` (`src/lib.rs`, every module `pub`) plus the
  `rustingstrata` binary (`src/main.rs`, ~9.1k lines).
- **All orchestration lives in the binary, not the lib**: the `Engine` clap struct, `Runner` enum,
  `Engine::runner()` (model load, backend open, calibration), the serve loop, and stats publishing are in
  `src/main.rs`. The lib has the building blocks (`model`, `gpu_model`, `tokenizer`, `chat` templates,
  `serve` helpers) but **no embeddable entry point**. In-process embedding therefore requires a small
  engine-side refactor (Phase 0 below) — this is the one piece of work that touches upstream files.
- Statistics surface already built, ready to reuse:
  - `serve::Stats` (`src/serve.rs`): model, backend, device, ctx, slots, `vram`, `ram_cap`, expert cache
    hits/misses, speculative drafts tried/accepted, `kv_host_bytes` + KV block-cache hits/misses
    (`--kv-offload`), `busy`/`live_tokens`, `state` (idle/loading/reading/generating), live prefill tok/s,
    request totals (requests, prompt/cached/completion tokens) and `recent: VecDeque<Last>` (per-request
    prefill_ms/decode_ms/finish).
  - `serve::SlotSnapshot`: per-slot `n_ctx`, `n_cache_tokens`, `n_ctx_processed`, `is_processing`,
    evaluated tokens — the live "sessions" view when serving parallel slots.
  - `serve::Usage`/`Totals`: persistent per-model and per-key totals (`usage.json` next to the models
    folder) — historical dashboard data across runs.
  - `serve::system()`: CPU %, RAM total/used, process RSS, CPU name, thread count (Windows impl exists).
  - `chats.rs`: the on-disk chat/project store (`chats/<id>.json`, `projects/<id>.json` beside the models
    folder) shared with the web page — the app can read/write the same files so sessions never diverge.
- `main.rs` also has `no_power_throttling()` (Windows EcoQoS opt-out) — private; the facade must expose it
  or the app must replicate it, otherwise decode slows when the app window is in the background.

## 2. Crate layout

```
RustingStrata/                     upstream package — untouched except Phase 0
├── Cargo.toml                     stays single-package, NO [workspace] added
├── src/...                        engine (lib) + CLI (bin)
└── ui/                            NEW — the app crate, upstream never has this directory
    ├── Cargo.toml                 [package] name = "rustingstrata-ui"
    │                              [workspace]            (empty table: detaches from any parent workspace)
    │                              rusting_strata = { path = ".." }
    │                              windows-reactor = "=0.101"   (pinned; preview API)
    ├── build.rs                   (later: windows-reactor-setup as_self_contained)
    └── src/
        ├── main.rs                #![windows_subsystem = "windows"]; App::run_component::<Root>
        ├── app.rs                 Root component: NavigationView shell, owns the engine handle
        ├── engine/
        │   ├── mod.rs             trait Engine (load/generate/stop/stats/sessions) + EngineEvent enum
        │   ├── embedded.rs        in-process impl over the Phase-0 facade  ← the target
        │   └── process.rs         fallback impl: spawns `rustingstrata serve`, talks HTTP/SSE
        ├── views/
        │   ├── dashboard.rs       global + per-session statistics
        │   ├── sessions.rs        chat/project list (chats.rs store), new/rename/delete
        │   ├── chat.rs            message list, streaming, think block, stop/regenerate, attach
        │   ├── preview.rs         preview pane (see open question 1)
        │   └── settings.rs        engine + app settings
        ├── state.rs               persisted app settings (%LOCALAPPDATA%\rusting_strata\ui\settings.json)
        └── components/            shared: stats meters, model picker, message list
```

Built explicitly on a Windows machine (`cargo build` inside `ui/`); Linux CI never sees the crate.

## 3. Rebase strategy (the point of the separate crate)

- `ui/` is a new directory upstream never touches → **zero merge conflicts** on rebase, ever. Its empty
  `[workspace]` table keeps it out of the root package's build, so `cargo test` and Linux CI are unaffected
  and the engine crate's dependency graph never grows a WinUI dependency.
- The **only** upstream-file change is Phase 0 (facade in the lib + `main.rs` slimmed to a wrapper). Keep it
  as **one isolatable commit on a dedicated branch** (e.g. `feat/engine-facade`), re-applied after each
  upstream rebase — or contribute it upstream, which eliminates the conflict entirely. Behavior must not
  change: `cargo test` green and CLI parity before/after.
- Honest tradeoff: truly zero-upstream-touch embedding is impossible, because the serve/generate
  orchestration today lives only in the binary. The `process.rs` engine impl (spawn the CLI, talk to its
  existing HTTP API) is the zero-touch fallback and shares the same `Engine` trait, so the UI is identical
  either way and the switch is a one-line change.

## 4. Engine integration

### Phase 0 — facade in the lib (new `src/engine.rs`, published from `lib.rs`)

- `EngineConfig`: plain data mirroring the `Engine` fields the app exposes (model path, ctx, backend,
  devices, sampling, kv type, MTP/draft/ngram, LoRA, think/effort, margins, parallel).
- `load_model(&EngineConfig) -> Result<LoadedModel>`: what `Engine::runner()` does today (calibration read,
  backend open, `GpuModel` load, warm-up), reporting progress phases.
- `LoadedModel`: `generate(messages, options, sink: &dyn Fn(EngineEvent))` streaming token/done/error
  events; `stop()` (flag checked per token); `set_options(...)`; `stats() -> serve::Stats`;
  `slots() -> Vec<SlotSnapshot>`.
- Route every model family through the same dispatch the CLI uses (DeepSeek/GLM/Hy4/Inkling 2/Gemma 4 have
  their own entry points in `main.rs`).
- Expose `no_power_throttling()`.
- Constraint to document: `STRATA_*` env setup is process-global → **one engine instance per process**;
  the app loads one model at a time.

### App-side `Engine` trait (in `ui/src/engine/mod.rs`)

```rust
trait Engine {
    fn load(&self, cfg: EngineConfig, progress: Callback<LoadPhase>) -> Result<(), String>;
    fn generate(&self, req: ChatRequest, events: ComponentSender<EngineEvent>) -> Task handle;
    fn stop(&self);
    fn stats(&self) -> StatsSnapshot;      // global dashboard
    fn slots(&self) -> Vec<SlotSnapshot>;  // per-session live view
}
```

Two impls: `embedded.rs` (calls the facade in-process — the goal) and `process.rs` (spawns
`rustingstrata serve --addr 127.0.0.1:<port>` and speaks its existing OpenAI/SSE + `/api/stats` + `/slots`
API — zero upstream changes). **Committed path (2025-12-20): both, flip later** — develop the UI against
`process.rs`, flip the one-line impl switch to `embedded.rs` when Phase 0 lands. `EngineEvent` is
`Send + Clone` so it crosses straight through a `ComponentSender`.

## 5. Feature design

### Dashboard (`views/dashboard.rs`)

| Panel | Data source |
|---|---|
| Engine state | `Stats.state`, model name, backend/device, ctx, slots |
| Live gauges | VRAM used/total, RAM cap, CPU % + RSS (`serve::system()`), live prefill tok/s, busy slots, live tokens |
| Engine counters | expert cache hit/miss, KV host offload bytes + block-cache hit/miss, drafts tried/accepted |
| Totals (session run) | requests, prompt/cached/completion tokens from `Stats` |
| Totals (all time) | `serve::Usage` per model from `usage.json` |
| Recent requests | `Stats.recent` (`Last`: prefill_ms, decode_ms, finish reason) |
| Per-session (live) | `slots()` — one row per slot: ctx used, cache tokens, processing, evaluated tokens |
| Per-session (chats) | per-chat accumulated tokens/timings the app records itself per request (SSE `usage`/timings or facade `Done` event), persisted as extra fields in the chat JSON via `chats::write` |

Refresh: ~500 ms `set_local_timeout` timer pulling `stats()`/`slots()`; engine stays push-driven for tokens.

**As-built contract (epic #3, issue #23): [MONITORING.md](MONITORING.md)** — the Monitor view's actual
section layout, cadence options and stale/error states, and the full field-by-field contract of
`GET /api/stats`, `GET /slots`, `GET /metrics` and `GET /api/usage` with admin gating and source
references. The panel table above is the original design; MONITORING.md is the authoritative reference
for what shipped.

### Session management (`views/sessions.rs`, `views/chat.rs`, `views/preview.rs`)

- **List**: `chats::list`/`projects` over the shared store (same files as the web page); new, rename,
  delete, search (`q`), project grouping.
- **Chat**: message list (`ItemsRepeater` in `ScrollViewer`, `RichTextBlock` per message), streaming tokens
  appended in `update`, thinking/reasoning block with effort selector, stop (per-token cancel), regenerate,
  edit-last-user-message, image attach (vision via mmproj), system prompt per chat/project.
- **Preview**: placeholder pane only for now — to be designed later (decision: 2025-12-20). The candidates
  when it is designed are (a) the web page's preview pane (pending attachments + rendered HTML/SVG/markdown
  code blocks) and (b) an engine-specific prompt preview (the exact rendered prompt from
  `chat::Template::render` plus its token count from `tokenizer` before sending).

### Settings (`views/settings.rs` + `state.rs`)

- Engine: model/models-dir, backend (cuda/vulkan/hip/cpu) + device indexes, ctx, kv type, parallel slots,
  sampling defaults (temp, top_k, top_p, min_p, penalties, seed), MTP/draft/ngram, LoRA specs, think default
  + reasoning effort, VRAM/RAM margins, auto-unload. Maps 1:1 onto `EngineConfig`.
- App: theme (light/dark `ColorScheme`, Mica via `SystemBackdrop`), stats poll interval, store location,
  per-model settings profiles (JSON next to the model, same pattern as calibration files).
- Persisted to `%LOCALAPPDATA%\rusting_strata\ui\settings.json`, written atomically (tmp + rename, the
  `chats::write` pattern).

## 6. Threading model

- Never block the UI thread: model load and generation run in `spawn_background` tasks (load reports
  `LoadPhase` progress; NVRTC first-compile ~15 s is a phase). Token streams arrive via
  `ComponentSender<EngineEvent>`; `update` only appends to state.
- Stop = `Arc<AtomicBool>` checked per token inside the generation loop + the task's `CancellationToken`.
  Window close must await or explicitly cancel an in-flight generation, not silently kill it.
- Stats polling is UI-side only (`ComponentTimer`); if a message ever needs a non-`Send` engine handle, fall
  back to a dedicated `std::sync::mpsc` worker thread.
- Call `no_power_throttling()` at app start (via the facade) so background-window decode stays fast.

## 7. Reply rendering

Decision (2025-12-20): **`RichTextBlock` first** — a hand-rolled markdown subset in phase 1 (no math, no
tables). WebView2 (Edge runtime, present on Win11) stays the later option if full markdown + KaTeX parity
with the web page (`src/web/katex`) is wanted.

## 8. Phases

| Phase | Work | Exit criteria |
|---|---|---|
| 0 | Engine facade into the lib (`src/engine.rs`); `main.rs` becomes a thin wrapper; expose `no_power_throttling` | `cargo test` green, CLI behavior identical, one isolatable commit |
| 1 | `ui/` crate skeleton: window, NavigationView shell, model picker, load progress; chat with streaming + stop via the `Engine` trait (`process.rs` impl — committed path) | Load a model and chat with streaming replies in the app window |
| 2 | Dashboard: global panels + live slots + recent requests, 500 ms polling | All `Stats`/`SlotSnapshot`/`system()` fields visible and updating live |
| 3 | Session management: chat list over the shared `chats` store, chat view, preview pane, per-session persisted stats | Create/switch/delete chats; stats survive restart; web page sees the same chats |
| 4 | Settings panel: every `EngineConfig` knob + app settings + per-model profiles | All CLI-tunable knobs reachable from the UI and persisted |
| 5 | Flip `Engine` impl to `embedded.rs` (in-process); self-contained packaging (`windows-reactor-setup`); release artifact | App runs the engine in-process; ship `rustingstrata-ui.exe` + staged runtime |

## 9. Risks

- **windows-reactor is preview** (v0.101 verified in UI_PLAN.md): pin `=0.101`, keep `update`/`view` thin,
  treat upstream `reactor-gallery` + controlled/component-input/async-state samples as the compatibility
  reference; re-verify control names against docs.rs on every bump.
- **Windows-only crate must not leak into the engine**: empty `[workspace]` in `ui/Cargo.toml`; root stays
  single-package; Linux CI untouched.
- **Phase 0 is the only upstream-touching work**: keep it one commit on its own branch; re-apply after
  rebases or upstream it.
- **Process-global env config**: one engine instance per process; serialize any env setup.
- **`update` must stay fast**: coalesce token bursts in state, never do engine work inline.
- **EcoQoS**: without `no_power_throttling()` decode slows when the window is unfocused.

## Open questions

Resolved 2025-12-20: (1) Preview pane is a placeholder for now, designed later; (2) embedding path is **both
impls behind the `Engine` trait — build on `process.rs`, flip to `embedded.rs` when the facade lands**;
(3) reply rendering is **RichTextBlock first**, WebView2 later if needed.
