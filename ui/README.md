# RustingStrata UI

A native Windows desktop app (WinUI 3, built with the `windows-reactor` crate) that serves as a
chat/dashboard front-end for the RustingStrata inference engine. The engine runs as a child process
(`rustingstrata serve`) that the app spawns automatically on startup — there is no manual server
start. The app talks to it over its existing HTTP/SSE API on a localhost port.

The crate (`rustingstrata-ui`) is deliberately separate from the engine repo: it has its own
`[workspace]` table in `ui/Cargo.toml`, so the engine crate stays cross-platform and Linux CI never
sees WinUI. See `docs/APP_PLAN.md` for the design.

## Requirements

- Windows 10/11 with the **Windows App Runtime 2.6.4 or newer** installed (windows-reactor 0.101
  targets that runtime; see `docs/UI_PLAN.md`).
- The `rustingstrata` CLI binary, located in this order:
  1. `$STRATA_CLI` (must name an existing file),
  2. next to the app executable (`rustingstrata.exe` beside `rustingstrata-ui.exe`),
  3. the engine repo's `target/release/` then `target/debug/` folder (this crate lives in `<repo>/ui`).
- A folder of GGUF models for the engine to serve.

## Building and running

Requires the MSVC target and Visual Studio Build Tools (windows-reactor only builds on Windows).

```
cd ui
cargo build --release     # or: cargo run
```

The executable lands in `ui/target/debug\rustingstrata-ui.exe` or `ui/target/release\`. The window
icon (`assets/icon.ico`) is staged next to the exe by `build.rs`.

## First-run configuration (Settings page)

On first launch the app starts the engine with default settings; open the **Settings** page to
configure:

- **Models folder** — where the engine looks for `.gguf` files (default:
  `%LOCALAPPDATA%\rusting_strata\models`, overridable with `$STRATA_MODELS_DIR`).
- **Engine flags** — extra space-separated arguments for `rustingstrata serve`, e.g.
  `--gpu --backend hip` for AMD GPUs via TheRock/ROCm. Default is `--gpu`.
- **HIP compiler path** — path to `hiprtc*.dll` (e.g. `D:/Tools/AMD/TheRock/bin/hiprtc0717.dll`),
  passed to the engine child as `STRATA_HIPRTC`. Empty = the engine's own search.
- **ROCm path** — ROCm tree root, passed to the engine child as `ROCM_PATH`. Empty = unset.
- **Chat options** — system prompt, temperature, top P, top K, max reply tokens (empty = engine
  default; these apply to the next message, no restart needed).

Why the HIP/ROCm paths matter: the engine child **inherits the app's environment**. An app launched
by double-clicking has no ROCm environment variables, so HIP models fail to load until
`STRATA_HIPRTC`/`ROCM_PATH` are set here (or in the environment the app was launched from).

Click **Save settings** (persisted to `%LOCALAPPDATA%\rusting_strata\ui\settings.json`, written
atomically), then **Restart engine** — engine changes (folder, flags, HIP path) only apply on
restart. Restart is refused while a reply is generating.

## Using the app

The shell follows the **Basalt Studio** design (github.com/ProteusFR/Basalt-Studio, itself adapted
from Strata): a full-height left sidebar next to a main column with a 64px header over the page
content. Colors, radii and metrics are ported from Basalt's design tokens into `src/theme.rs`
(near-black `#0e1113` background, raised `#161a1d` surfaces, hairline `#2a3036` borders, emerald
`#34d399` accent). The window is forced to the dark theme.

- **Sidebar** (260px, collapsible to a 72px icon rail) — brand row (app icon + name + collapse
  toggle), a green **New chat** button, the **Chats** list (search toggle, click a chat to open
  it, relative timestamp per row — "5m ago", "2h ago", "yesterday" — ordered most-recent-first,
  a pencil icon per row for inline rename, trash icon per row with a confirmation dialog), and a
  foot with the engine status card (click it to open Monitor) plus **Models** / **Monitor** /
  **Settings** navigation. The active page is highlighted.
- **Header** — the page title on the left; on the right the chat model picker (Chat page) and a
  status pill (dot + model name, or "No model loaded").
- **Chat** — user messages are emerald bubbles aligned right, assistant replies are surfaced
  cards aligned left. Replies render a markdown subset in source order: inline formatting
  (**bold**, *italic*, ~~strikethrough~~, `code spans`, [links](https://example.com) that open
  in the default browser), headers, bullet/ordered lists with one nesting level, blockquotes,
  and pipe tables rendered as monospace aligned grids. Fenced code blocks render in place as
  **code cards** with a language badge and a **Copy** button; fenced `html`/`svg` blocks render
  as **artifact cards** with a derived title (first HTML `<title>`, else `preview.{ext}`) and
  **Preview** / **Copy** / **Open in browser** actions. Reasoning shows above the reply as a
  collapsible **Thoughts** section (expanded while streaming, collapsed once done, click the
  header to toggle). While a reply streams, a live indicator shows elapsed time and running
  tok/s; the transcript auto-scrolls to the newest content while you are at the bottom (scrolling
  up pins the view). A mid-stream error marks the partial reply **incomplete** (muted treatment,
  caption) with a **Retry** button that resends history through the last user message. Each
  message has an action row: **Copy** (any message) and **Regenerate** (last assistant reply —
  replaces it, no branching). If the engine must wake/load the model before answering, the
  composer shows a "Waking model…" state and the send still succeeds. A fresh new chat shows an
  empty state with **suggestion cards** that prefill the composer (review + Enter to send). The
  composer is a rounded card with a sampling preset dropdown (Default / Greedy / Balanced /
  Creative) and a green **Send** button (becomes **Stop** while generating). The composer sends
  on **Enter**; **Shift+Enter** inserts a newline. Enter while a reply is generating does not
  send (Stop stays the primary action), and Enter on an empty composer does nothing (issue #52).
- **Preview pane** (right of the chat, opens when an artifact is previewed) — renders the
  artifact live in WebView2 with a small toolbar (title, refresh, open-in-browser, close). While
  #1 is open (CoreWebView2 init can stall), if init has been pending past ~8 s an inline notice
  appears — "Live preview unavailable — open in browser" — with the globe action promoted;
  init keeps retrying quietly so the pane comes alive if the runtime is fixed. Each artifact
  gets a unique temp file (no more fixed `strata-preview.html` clobbering).
- **Models** — the model library: folder card (models directory, model count, Change folder,
  refresh) and one card row per model (icon, name, path, size, a VRAM/RAM fit badge — Fits /
  Tight / Too large — green **Load** button or a "Loaded" badge with an **Unload** action that
  asks for confirmation).
- **Monitor** — live engine readings as metric cards (VRAM, process memory, CPU, context,
  prompt/completion tokens, live prefill tok/s, KV in host RAM, expert cache, speculative
  drafts), polled every ~500 ms, plus a **Recent requests** table (per-request prefill/decode
  ms, finish reason; toggle to show all rows) and a structured per-slot list (context
  progress, cache tokens, processing state, evaluated tokens).
- **Settings** — Engine card (models folder, engine flags, HIP compiler path, ROCm path, Save
  settings / Restart engine) and Chat card (system prompt, temperature, top P, top K, max reply
  tokens).

## Environment variables (power users)

| Variable | Effect |
|---|---|
| `STRATA_CLI` | Path of the `rustingstrata` binary to spawn (overrides auto-detection). |
| `STRATA_MODELS_DIR` | Default models folder for new settings. |
| `STRATA_ENGINE_ARGS` | Default engine flags (default `--gpu`). |
| `STRATA_HIPRTC` | Default HIP compiler path (seeded into Settings). |
| `ROCM_PATH` | Default ROCm path (seeded into Settings). |
| `STRATA_UI_LOG` | If set to a file path, every UI event is appended there with a timestamp (diagnostics). |
| `STRATA_UI_SELFTEST` | If set, headless self-test: loads the first model and sends a test message, driving the same code paths as the buttons. |
| `STRATA_UI_PAGE` | Initial page: `Models`, `Monitor`, `Settings`, or `Chat` (default). Verification aid. |

Note: the `STRATA_*`/`ROCM_PATH` values above seed the *defaults* on first run; after settings are
saved, the Settings page values win.

## Known limitations

- Message rendering is a markdown subset via `RichTextBlock` — no images or math
  (see `docs/APP_PLAN.md`). HTML/SVG *artifacts* render live in the preview
  column via WebView2.
- Inline `code spans` render **bold with their backticks retained**: reactor
  0.101's `RichTextRun` exposes no monospace/font-family lever, so the
  backticks are the unambiguous "this is code" signal (issue #55).
- Blocks containing a link render with **text selection disabled** — WinUI
  hyperlinks do not receive clicks while `RichTextBlock` text selection is
  enabled (microsoft-ui-xaml#6215 workaround, issue #55).
- Pipe tables render as **monospace aligned grids** (Consolas, U+2502 column
  separators). A cell wider than the column cap (`max(16, 88/columns)`)
  overflows its column and its row wraps with misaligned continuation lines
  in the chat bubble — wrapping is preferred over clipping since the
  transcript scrolls vertically only (issue #57). The display-width
  calculation handles CJK/emoji/fullwidth ranges but exotic scripts outside
  those ranges may be off by a cell.
- After clicking a suggestion card, the composer is prefilled but the **caret
  resets to offset 0** — WinUI resets the caret when `Text` is set
  programmatically and reactor 0.101 exposes no caret/selection API. Users
  who want to append text click at the end first (or press Ctrl+End); the
  expected flow is review + Enter, which works regardless of caret position
  (issue #66).
- The engine runs as a **child process** for now; in-process embedding (the `embedded` cargo
  feature / plan phase 0+5) is planned but not wired up.
- If the app is force-killed, the engine child can survive as an orphan — close the window normally
  (the engine is shut down on drop) or kill `rustingstrata.exe` too.
- One engine instance at a time: the app spawns a single `rustingstrata serve` child and loads one
  model at a time.
- The WebView2 preview pane depends on reactor 0.101's `request_core_web_view2`; on this machine
  the CoreWebView2 initialization has been observed to stall (the completion never fires), so the
  pane can stay black (issue #1, still open). Since #63, an inline "Live preview unavailable —
  open in browser" notice appears after ~8 s and each artifact gets a unique temp file; "Open in
  browser" (globe button) always works as a fallback.

## Tests

```
cd ui
cargo test
```

212 tests (issue #67 audit; count documented per the epic #4 testing issue): HTTP/SSE client
parsing (`engine/http.rs`), chat streaming, stop and the full request shape against a mock
engine server (`engine/process.rs`), session store shape and id rules (`engine/sessions.rs`),
settings persistence/defaults/env overrides (`settings.rs`), artifact extraction and title
derivation (`artifacts.rs`), the markdown subset (`markdown.rs`), the chat view's pure block
planning — interleaved prose/fence/artifact render ordering (`blockplan.rs`), and the app-level
pure helpers in `app.rs` (retry/incomplete state machine, regenerate, relative timestamps,
session list behavior, scroll pinning, thoughts state). No test requires a GPU or a live
engine — unit tests plus the `TcpListener` mock-server pattern only.

Sessions live in the engine's shared store (`chats/<id>.json` beside the models
folder) — the **same files the web chat page uses**, so conversations open in
both apps. Chats are saved automatically after each reply (first save creates
the session, titled from the first user message). The store also supports
workspaces ("projects"), but the desktop UI currently exposes a flat chat list
like Basalt Studio.
