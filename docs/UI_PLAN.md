# UI Plan: native Windows UI for RustingStrata

Goal: a full-fledged desktop UI, built with [windows-reactor](https://github.com/microsoft/windows-rs/blob/master/crates/libs/reactor/readme.md)
(WinUI 3), wrapping the inference engine that already exists in this project. The existing embedded web chat page is
out of scope and is not extended.

## Why a separate crate, not a second binary

`windows-reactor` only builds on Windows (MSVC or supported LLVM-GNU target) and pulls in WinUI 3. The engine crate
(`rusting_strata`) is cross-platform and its CI builds on Linux. Adding the dependency to the main crate would break
both. So:

- New crate at `ui/` (workspace member or path-dependency crate) named e.g. `rustingstrata-ui`.
- It depends on `rusting_strata = { path = ".." }` for the engine, and on `windows-reactor` for the UI.
- The engine crate gains a `#[cfg(windows)]`-free façade (see Phase 0) so the UI does not depend on `src/main.rs`.
- The root `Cargo.toml` stays single-package: `cargo test` / CI on Linux never even sees the UI crate. The UI crate
  is built explicitly (`cargo build -p rustingstrata-ui` on a Windows machine), not via a default workspace build.

## What windows-reactor is (v0.101)

Verified against the crate readme, samples, and docs.rs for version `0.101` (targets Windows App Runtime 2.6.4):

- **Elm-ish components**: a `Component` trait with `type Message`, `type Input`, and `create` / `update` / `view`
  methods. All state lives in the component; mutation only happens in `update`.
- **Composition**: child components are embedded with `component::<Child>("key", input)`; a child's input is a typed
  struct the parent rebuilds in `view`. Children talk back up with `context.forward()` as a `Callback` (the
  component-input sample pattern) — this replaces the hand-rolled `UiCommand`/`EngineEvent` enums with plain typed
  messages.
- **Controlled inputs**: controls raise typed callbacks — `on_click(context.message(Message::X))`,
  `on_text_changed(context.callback(Message::Text))`, `on_value_changed(context.callback(Message::Number))`.
- **Background work**: `ComponentContext::spawn_background(move |CancellationToken| -> Message)` runs blocking work
  off the UI thread, delivers one `Message` on completion, and hands the closure a `CancellationToken` that also
  triggers on component detach. The returned `ComponentTask` is cancelable — this covers engine cancellation natively.
- **Cross-thread sends**: `ComponentSender<M>` (requires `M: Send + 'static`) sends messages from any thread; used to
  push token streams from an engine worker into a component.
- **Timers**: `set_local_timeout` / `set_timeout` return a `ComponentTimer` — usable for UI polling (stats ticks),
  but not as the engine↔UI channel.
- **Available controls**: `TextBox`, `NumberBox`, `Slider`, `ComboBox`, `CheckBox`, `ToggleSwitch`, `RadioButton(s)`,
  `ProgressBar`, `ProgressRing`, `RichEditBox`, `RichTextBlock`, `ItemsRepeater`, `ListView`, `TreeView`,
  `ScrollViewer`, `NavigationView`, `SplitView`, `TabView`, `InfoBar`, `ContentDialog`, `ColorPicker`,
  `AutoSuggestBox`, `SwapChainPanel`, plus `AppBarButton`, `CommandBar`, `Expander`, `Pivot`, `TeachingTip`.
- **Theming**: `ColorScheme` (active light/dark), `ThemeBrush`/`ResourceOverrides` for theme resources, and
  `SystemBackdrop`/`SystemBackdropElement` for native Mica-style acrylic — covers the "theme like the web page" goal.
- **Windows**: `App::run_component::<Root>(input)`; `ViewContext::window_frame/title`; `open_window` for extra
  windows; `WindowPolicy`/`WindowVisuals`/`WindowSize` for placement and theming.
- **Packaging helpers**: `#![windows_subsystem = "windows"]`; self-contained runtime staging via the
  `windows-reactor-setup` build dependency (`as_self_contained()` in `build.rs`).
- The upstream `reactor-gallery` sample (run with `cargo run -p reactor-gallery` from the windows-rs repo) is the
  reference for control usage; the controlled/component-input/async-state samples show input wiring, composition,
  and background tasks — the three patterns this plan is built on.

## Current state of the engine (what the UI must drive)

- CLI/engine settings and orchestration live in `src/main.rs`: the `Engine` struct (ctx, backend, device, sampling,
  kv, mtp/speculative, lora, think, reasoning effort, ...), `Engine::runner()` (loads `Model`, opens backends,
  applies calibration, builds `Runner::Cpu`/`Runner::Gpu`), and per-family chat entry points.
- `src/serve.rs` already defines an OpenAI-compatible server with `ChatRequest`, streaming/SSE, `Stats` (tok/s,
  VRAM/RAM, expert cache), `list_models`, model downloading via `src/hf.rs`, and think/reasoning splitting.
- `src/chat.rs` renders chat templates (`Template::detect`, Qwen/DeepSeek/GLM families); `src/tokenizer.rs`
  encodes/decodes; `src/model.rs` / `src/gpu_model.rs` do CPU/GPU forwards with `prefill`/`step` and a `done(n)`
  callback.
- Blocking, long-running work: model load (tens of seconds to minutes) and generation. Everything must run off the
  UI thread.

## Architecture

```mermaid
graph TD
    A[UI crate - windows-reactor WinUI 3] --> B[Engine facade - rusting_strata lib]
    B --> C[Model / GpuModel / chat templates / tokenizer]
    C --> D[CUDA / Vulkan / HIP backends]
    A --> E[Worker thread per model]
    E --> B
```

### 1. Engine facade (Phase 0, engine-side refactor)

Move the reusable parts out of `src/main.rs` into the library so the UI can build a configured engine without the
CLI. Keep `src/main.rs` as a thin clap wrapper over the same facade.

New `src/engine.rs` (or extend `src/lib.rs` modules):

- `EngineConfig`: plain data struct mirroring the `Engine` fields the UI exposes (model path, ctx, backend, device
  list, sampling params, kv type, mtp/draft, lora specs, think default, reasoning effort, ram/cache margins, ...).
  Derived from the CLI args and from the UI; `Engine` becomes `EngineConfig + run methods`.
- `load_model(EngineConfig) -> Result<LoadedModel>`: does what `Engine::runner` does today (calibration read,
  backend open, `GpuModel::load_split_margins`, ngram setup, prompt cache).
- `LoadedModel`: owns the runner plus a `Sampler`, and exposes non-blocking commands:
  - `generate(messages, options, progress: &dyn Fn(EngineEvent))` — streams token events, `done` event with
    timings. `EngineEvent` lives in the engine crate and is `Send + Clone` so the UI can forward it straight
    through a `ComponentSender` (see section 3).
  - `stop()` — cancel flag checked inside the generation loop (token by token).
  - `set_options(...)` — sampling/think/effort changes between requests.
  - `stats()` — reuse `serve::Stats` fields (VRAM, RAM, experts, tok/s).
- Keep process-global env-var setup (`STRATA_*`) inside the load path as today; document that the facade assumes
  one engine instance per process (the UI loads one model at a time).

### 2. UI app structure (windows-reactor, Elm-ish)

Each screen is a `Component` with typed `Message` enum; state lives in the component, all mutation via `update`.
Background work via `spawn_background` + `ComponentSender`; UI never blocks. Composition follows the upstream
component-input sample: the root owns app state, children are embedded with `component::<Child>(key, input)`, and
children raise messages upward through forwarded callbacks.

```
App (root Component — owns engine state, active conversation, settings)
├── ModelPicker        — list models dir, cached + HF hub models, load/unload, download (hf.rs)
├── ChatView           — message list, streaming tokens, thinking block, stop button, image attach
├── SettingsPanel      — sampling sliders, ctx/kv/backend/device, mtp/spec, lora, think, effort
├── StatusPanel        — tok/s, VRAM/RAM meters, expert cache stats, last timings
└── ConversationList   — multiple chats, persistence, rename/delete
```

Control mapping (all confirmed present in v0.101):

| UI need | Control(s) |
|---|---|
| Message list / streaming transcript | `ItemsRepeater` in a `ScrollViewer` (virtualized); `RichTextBlock` per message |
| Chat composer | `RichEditBox` (multi-line) + `Button` via `on_click` |
| Sampling knobs | `Slider` + `NumberBox` pairs with `on_value_changed` callbacks |
| Backend/device/ctx/kv | `ComboBox` (backend, device indexes), `NumberBox` (ctx), `RadioButton`s (kv type) |
| Think / effort / spec toggles | `ToggleSwitch` + `ComboBox` (effort) |
| Model / conversation lists | `ListView` (models, chats), `TreeView` for HF hub browsing |
| Download & load progress | `ProgressBar` + `ProgressRing` fed by `Phase` messages |
| Stats meters | `ProgressBar`s bound to `Stats` values; live tok/s text via `RichTextBlock` |
| Stop generation | `AppBarButton` wired to the cancel command |
| Errors / notices | `InfoBar` (severity from `Error(String)`); confirm dialogs via `ContentDialog` |
| Settings as side pane | `NavigationView` + `SplitView`; per-screen `Pivot` items |
| Image attach | `BitmapIcon`/`Image` previews; native file dialog via `WindowHandle` run-loop work |

### 3. Threading model

Prefer reactor's built-in mechanisms over hand-rolled plumbing; fall back to channels only where a message type
is not `Send`-clean or the worker must outlive a component.

- **Generation worker**: one `spawn_background` task owns `LoadedModel` for the current reply. It streams `EngineEvent`s
  back as messages through a `ComponentSender<EngineEvent>` (`Token(u32)` or text chunk, `Done(DoneInfo)`,
  `Error(String)`), cloned into the closure; `update` appends tokens to the component state.
- **Cancel**: the closure's `CancellationToken` is the UI-side handle; the Stop button flips an
  `Arc<AtomicBool>` that the generation loop checks per token and returns early. The `ComponentTask` returned by
  `spawn_background` also cancels the task on component detach (window close), which must not silently kill a
  generation the user expects to finish — close should await or explicitly cancel first.
- **Model load**: separate `spawn_background` task; reports `Progress(Phase)` messages (open backend → upload
  weights → warm up) so the UI shows a `ProgressRing` with phase text. NVRTC first-compile (~15 s) happens inside
  load and is reported as a phase.
- **Stats polling**: `set_local_timeout` on a ~500 ms `ComponentTimer` pulls `stats()` (`serve::Stats` fields:
  VRAM, RAM, experts, tok/s) and updates `StatusPanel`. Timers are UI-side only; the engine stays push-driven.
- **Fallback**: if a message must carry non-`Send` engine handles (e.g. borrowing a `Model`), use a dedicated
  `std::sync::mpsc` worker thread instead of `spawn_background`, and keep only `Send` event types crossing the
  boundary. `ComponentSender::send` works from any thread, so channels feed messages the same way.

### 4. Feature set (parity with CLI/serve surface)

Must-have:
- Chat with streaming, think/reasoning toggle and reasoning-effort selector, thinking-budget cap.
- Full sampling panel: temp, top_k, top_p, min_p, presence/frequency/repeat penalties (+last_n), DRY, seed.
- Backend/device selection (cuda/vulkan/hip, device indexes, split), ctx, kv type, vram margin.
- MTP / draft model / ngram spec decoding toggles.
- Model management: models dir browsing, size + fit estimate (VRAM/RAM), HF download with progress, LoRA specs.
- Stop generation, regenerate, edit last user message, copy reply.
- System prompt, chat template detection per model, image input (vision via mmproj).
- Status panel with live tok/s, VRAM/RAM, expert cache hit/miss, request totals (reuse `serve::Stats`).

Later phases:
- Bench and calibrate triggers from the UI (run `bench`/`calibrate` code paths in the worker, show Braille-style
  graphs natively).
- Tool/function-calling UI (tools panel, tool-call rendering).
- Multi-model serving panel (serve mode with slots), usage/keys management.
- Export conversation (markdown/JSON), import.

### 5. Persistence

- Conversations: JSON under `%LOCALAPPDATA%\rusting_strata\ui\conversations\` (or XDG-equivalent), one file per
  conversation with messages, model, settings snapshot.
- Settings: reuse the calibration-JSON pattern — per-model defaults file the UI writes on close.
- Theme: light/dark via `ColorScheme` + `ThemeBrush`/`ResourceOverrides`; native acrylic via
  `SystemBackdrop`/`SystemBackdropElement` (Mica-style) for the shell, accent tint like the web page.

### 6. Packaging

- `#![windows_subsystem = "windows"]` to hide the console; keep a debug build with console for diagnostics.
- Windows App Runtime dependency by default (reactor 0.101 targets runtime 2.6.4); self-contained distribution via
  the `windows-reactor-setup` build dependency — `build.rs` calling `as_self_contained()` stages the runtime files
  next to the exe and embeds the deployment manifest. First self-contained build needs network plus Windows
  `curl.exe`/`tar.exe`; the package cache lives under `%LOCALAPPDATA%`. Ship the exe together with the staged
  DLLs/subdirectories preserving layout — copying only the `.exe` is not self-contained. `cargo clean` does not
  clear the cache.
- Ship as a second binary in releases (or a separate `rustingstrata-ui` release) so the CLI release stays lean.

## Phases

| Phase | Work | Exit criteria |
|---|---|---|
| 0 | Engine facade refactor into lib; CLI becomes wrapper; no behavior change | `cargo test` passes; parity unchanged; CLI identical |
| 1 | UI skeleton: `App::run_component` window, `component::<ModelPicker>` list, load progress via `spawn_background` + `ProgressRing`, chat pane with streaming tokens via `ComponentSender`, stop via `CancellationToken`/`AtomicBool` | Load a model and chat with streaming replies |
| 2 | Settings panel (sliders/combos/toggles), think/effort, sampling, backend/device/kv, spec decoding, conversations with `ListView`/`TreeView` | All CLI-tunable knobs reachable; multi-chat |
| 3 | Model download (HF) with `ProgressBar`, vision, LoRA, status/metrics panel (`set_local_timeout` stats), persistence, export | Feature parity with the web page |
| 4 | Bench/calibrate UI, tools UI, self-contained packaging (`windows-reactor-setup`), docs | Shippable release artifact |

## Risks and notes

- **windows-reactor is preview** (0.101): APIs may change. Pin an exact version (`windows-reactor = "=0.101"`),
  keep `update`/`view` bodies thin so a bump touches little, and treat the upstream `reactor-gallery` + the
  controlled/component-input/async-state samples as the compatibility reference. Verify control names against the
  pinned version's docs.rs before each bump — several (`RichEditBox`, `ItemsRepeater`, `ColorPicker`) are newer
  additions.
- **Windows-only**: the UI crate must not leak into the engine crate's dependency graph; CI stays green on Linux.
  Reactor requires a supported Windows target with the MSVC linker (or supported LLVM-GNU linker); keep the UI
  crate out of the default workspace build so Linux jobs are unaffected.
- **Env-var config**: the engine sets `STRATA_*` env vars at load time (process-global). One engine instance per
  process is assumed; do not load two models concurrently without serializing env setup.
- **Long loads**: model load must never block the UI thread; progress phases must be reported from the worker.
- **Engine families**: DeepSeek/GLM/Hy4/Inkling 2/Gemma 4 have their own generate/chat entry points in `main.rs`;
  the facade should route through the same dispatch the CLI uses so every supported model works in the UI.
- **Cancellation granularity**: token-level cancel is enough; prefill cancellation can be added later.
- **`update` must stay fast**: reactor renders synchronously on the UI thread. Token bursts arrive as individual
  messages; coalesce by accumulating in `update` and rendering from state, never by doing engine work inline.
- **`view` borrows state immutably**: clone anything the background closure needs (input structs, message enums)
  at spawn time; `ComponentContext::input()` is borrowed only for the lifecycle call.
- **Message payloads**: `spawn_background` returns one `Message`; make `EngineEvent` an enum variant set so a
  single task can deliver `Token`, `Progress`, `Done`, and `Error` through the same `ComponentSender`.