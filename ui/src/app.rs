//! The root component. Shell follows the Basalt Studio reference design
//! (github.com/ProteusFR/Basalt-Studio, itself adapted from Strata): a
//! full-width top bar (sidebar toggle left, chat search right) over a
//! full-height left sidebar (Chats list + new-chat icon and page
//! navigation) next to a main column with a 64px header (page title,
//! model picker, status pill) over the page content. Pages: Chat (with the
//! artifact preview pane on the right), Models (library), Monitor, Settings.
//!
//! All engine I/O happens off the UI thread (background tasks and one reader
//! thread per generation); the UI thread only applies events.

use std::cell::RefCell;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_reactor::*;

use crate::artifacts;
use crate::blockplan::{self, PlannedBlock};
use crate::engine::process::ProcessEngine;
use crate::engine::{
    new_bus, Bus, ChatEvent, ChatMessage, ChatStats, Engine, Generation, ModelInfo, PollError,
    Session, SessionNode, SessionSummary, SharedBus,
};
use crate::history::{self, History, Metric, Sample, HISTORY_CAPACITY, SPARKLINE_COLUMNS};
use crate::markdown::{self, Block, InlineText};
use crate::preview::{advance_notice, Preview};
use crate::theme;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Issue #16: stats/slots poll cadence on pages other than Monitor — the
/// Models page fit badges read the last stats answer, so it stays live at
/// 2 s. The Monitor page itself polls at the user's selected cadence.
const REDUCED_STATS_INTERVAL_MS: u64 = 2000;
const SIDEBAR_WIDTH: f64 = 260.0;
const RAIL_WIDTH: f64 = 72.0;
const CONTENT_WIDTH: f64 = 992.0;

const PRESETS: [(&str, Option<f64>, Option<f64>); 4] = [
    ("Default", None, None),
    ("Greedy", Some(0.0), None),
    ("Balanced", Some(0.7), Some(0.9)),
    ("Creative", Some(1.0), Some(0.95)),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Chat,
    Models,
    Monitor,
    Settings,
}

/// Which confirmation dialog is open, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialog {
    DeleteSession,
    /// Issue #40: confirm unloading the loaded model.
    UnloadModel,
}

/// Issue #64: outcome of a rename save round-trip. Carries the previous
/// title so a failed save can revert the optimistic in-memory title update
/// (header + sidebar row) applied at commit time; `error` is None on
/// success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameOutcome {
    pub id: String,
    pub old_title: String,
    pub new_title: String,
    pub error: Option<String>,
}

#[derive(Clone)]
pub enum Msg {
    EngineReady(Arc<ProcessEngine>),
    EngineFailed(String),
    Models(Vec<ModelInfo>, String),
    ModelsFailed(String),
    RefreshModels,
    PickModel(Option<usize>),
    LoadModelAt(usize),
    Loaded(Result<(), String>),
    /// Issue #40: the loaded model's row Unload button; opens the confirmation
    /// dialog (the POST itself fires on DialogClosed Primary).
    AskUnloadModel,
    Unloaded(Result<(), String>),
    Composer(String),
    /// Enter pressed in the composer (issue #52). reactor 0.101's TextBox
    /// exposes no key-down event of its own, so the key is observed on the
    /// Border wrapping the composer via `on_preview_key_down`; the bool is
    /// whether Shift was held, captured at press time.
    ComposerEnterDown(bool),
    /// Enter released in the composer (`on_key_up` on the same Border). By
    /// then the newline Enter inserted has already been applied through
    /// `Composer`; the update turns it into a send unless Shift was held.
    /// The bool is the Shift state at release, used when no
    /// `ComposerEnterDown` was observed for the press.
    ComposerEnterUp(bool),
    /// Issue #66: a suggestion card in the new-chat empty state was clicked
    /// — prefill the composer with the card's prompt (prefill only, never
    /// sends) and return keyboard focus to the composer. Carries the card's
    /// index into [`SUGGESTIONS`].
    Suggestion(usize),
    Send,
    Stop,
    /// Issue #61: Retry button on an incomplete reply — resends the
    /// conversation through the last user message, dropping the failed
    /// partial. Carries the failed message's index.
    Retry(usize),
    /// Issue #65: Regenerate button on the last assistant reply — removes
    /// that reply and re-sends the history through the last user message
    /// via the existing send path. Linear store, NO branching (epic open
    /// question 6): the old reply is REPLACED, not kept as an alternative
    /// branch. Carries the replaced message's index.
    Regenerate(usize),
    Poll,
    /// Poll results carry the poll epoch (bumped on every engine restart) so
    /// in-flight answers from a previous engine are dropped (issue #15).
    Stats(u64, Result<serde_json::Value, PollError>),
    Slots(u64, Result<serde_json::Value, PollError>),
    DismissError,
    SetPage(Page),
    ToggleSidebar,
    /// Monitor "Recent requests" table (issue #13): show all rows instead of
    /// the latest few.
    ToggleRecentAll,
    /// Issue #16: Monitor cadence button (250/500/1000/2000 ms). Applies to
    /// the settings form through the same path as typing and persists
    /// immediately via the existing save machinery.
    SetMonitorCadence(u64),
    /// Issue #16: pause/resume the stats/slots poll. Runtime state only —
    /// not persisted; the cadence choice is.
    TogglePollPause,
    /// Issue #90: toggle the Monitor bottom drawer (the engine-log pane).
    /// Runtime state only — not persisted; closed by default.
    ToggleLogDrawer,
    /// Issue #90: a snapshot of the engine's live log ring buffer, polled on
    /// the 100 ms UI tick while the drawer is open. Carries the poll epoch so
    /// in-flight snapshots from a previous engine are dropped (the issue #15
    /// Stats/Slots pattern).
    EngineLog(u64, Vec<String>),
    /// Issue #16: the cadence auto-save round-trip finished; Ok carries the
    /// exact snapshot written so `last_saved` re-syncs without touching the
    /// rest of the form (issue #27 badge semantics preserved).
    MonitorCadenceSaved(Result<crate::settings::Settings, String>),
    // Settings form fields.
    SetModelsDir(String),
    SetEngineArgs(String),
    SetHiprtc(String),
    SetRocm(String),
    SetSystemPrompt(String),
    SetTemperature(Option<f64>),
    SetTopP(Option<f64>),
    SetTopK(Option<f64>),
    SetMaxTokens(Option<f64>),
    /// Copy `Settings::default()` into the form fields through the same
    /// `Msg::Set*` path as typing (issue #26). Never writes to disk: the
    /// user still clicks Save settings to persist.
    ResetSettings,
    SaveSettings,
    /// Ok carries the exact snapshot this save wrote to disk, so the
    /// unsaved-changes badge (issue #27) compares the form against what is
    /// actually persisted even when the user kept typing mid-save.
    SettingsSaved(Result<crate::settings::Settings, String>),
    RestartEngine,
    // Sessions (sidebar chat list).
    Sessions(Vec<SessionSummary>),
    SessionsFailed(String),
    OpenSession(usize),
    SessionLoaded(Result<Session, String>),
    NewSession,
    SessionFilter(String),
    ToggleChatSearch,
    AskDeleteSessionAt(usize),
    /// Issue #64: pencil on a sidebar row; opens the inline rename editor
    /// for that row (refused while that chat is generating).
    AskRenameSessionAt(usize),
    /// Issue #9: the pointer entered a sidebar session row. reactor 0.101
    /// Buttons expose no pointer events (only `on_click`); `Border` is the
    /// control with `on_pointer_entered`/`on_pointer_exited`, so each row is
    /// wrapped in a transparent-background Border that reports hover here.
    /// Carries the row's session id.
    SessionHoverEnter(String),
    /// Issue #9: the pointer left a sidebar session row. Carries the row's
    /// session id so a stale leave cannot clear a newer row's hover.
    SessionHoverLeave(String),
    /// Issue #64: the rename editor's TextBox content changed.
    RenameText(String),
    /// Issue #64: Save in the inline rename editor (Enter does the same).
    RenameCommit,
    /// Issue #64: Cancel in the inline rename editor (Escape does the same).
    RenameCancel,
    /// Issue #64: the rename save round-trip finished; carries the previous
    /// title so a failure can revert the optimistic in-memory update.
    SessionRenamed(RenameOutcome),
    DialogClosed(ContentDialogResult),
    SessionSaved(Result<(), String>),
    /// Issue #18: the per-chat accumulated totals for the Monitor
    /// "Per-chat totals" card, loaded from each listed chat's full JSON
    /// (the `/api/chats` list carries only id/title/at/project).
    ChatTotals(Vec<ChatTotal>),
    // Artifact preview pane.
    PreviewArtifact(String, String),
    ClosePreview,
    RefreshPreview,
    OpenInBrowser,
    /// Issue #62: "Open" action on a previewable artifact card; carries the
    /// artifact's exact code. Shares the [`open_html_in_browser`] helper
    /// with the preview toolbar's globe ([`Msg::OpenInBrowser`]) but does
    /// NOT read the preview pane's content, so it works while the pane is
    /// black (issue #1 WebView2 stall).
    OpenArtifactInBrowser(String),
    /// Issue #58: Copy button on a code block card or artifact card; writes
    /// the raw block text (no fences) to the Windows clipboard. The text
    /// travels inside the message so the side effect stays in `update`, out
    /// of the pure render path.
    CopyCode(String),
    /// Issue #65: Copy button in a message's action row; writes the
    /// message's copy text ([`copy_text_for`]) to the Windows clipboard
    /// through the same #58 clipboard path. Carries the message index; the
    /// text is read at click time in `update`, so a streamed partial copies
    /// exactly what is on screen at that moment.
    CopyMessage(usize),
    /// Issue #59: click on a message's Thoughts header; toggles that
    /// message's section and pins the new state. Carries the message index.
    ToggleThoughts(usize),
    // Composer sampling preset.
    Preset(Option<usize>),
}

/// Issue #59: expand state of one message's Thoughts section. Pure view
/// state — it lives in [`UiMessage`], is never persisted, and a freshly
/// constructed message (session reload, new chat) starts unpinned, which
/// renders collapsed because nothing is streaming. Keying the state by the
/// message itself rather than by index in a side table means a reload cannot
/// leak expand state between sessions: the old messages, and their state,
/// are gone.
///
/// The streaming default is *derived*, not stored: [`ThoughtsState::expanded`]
/// takes the message's streaming flag, so `ChatEvent::Done` needs no state
/// write at all — the next render sees `generating == false` and collapses
/// every unpinned section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ThoughtsState {
    /// User override from clicking the header: `Some(true)` pinned open,
    /// `Some(false)` pinned closed, `None` follows the streaming default.
    pin: Option<bool>,
}

impl ThoughtsState {
    /// Whether the body shows: the streaming default unless the user pinned
    /// a state. Pure — no UI, no I/O.
    fn expanded(self, streaming: bool) -> bool {
        self.pin.unwrap_or(streaming)
    }

    /// Header click: flip the current visual state and pin it, so the user
    /// override wins over the streaming default from then on (including
    /// across `ChatEvent::Done`).
    fn toggled(self, streaming: bool) -> Self {
        Self {
            pin: Some(!self.expanded(streaming)),
        }
    }
}

/// Issue #61: whether the message at `index` is the in-flight assistant
/// reply — the last message, while a generation runs. Drives the Thoughts
/// streaming default (expanded while streaming, collapsed once Done clears
/// `generating`). Pure.
fn is_streaming_message(generating: bool, message_count: usize, index: usize, role: &str) -> bool {
    generating && index + 1 == message_count && role == "assistant"
}

/// Issue #61: lifecycle status of an assistant reply. View-only state —
/// like #60's `caption` it is never persisted as such; a failed partial
/// reaches the store through the additive `incomplete` node marker
/// ([`SessionNode::incomplete`]) and is restored into this field on
/// session reload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReplyStatus {
    /// Streaming, finished, or stopped — no special treatment.
    #[default]
    Normal,
    /// The stream errored mid-reply ([`ChatEvent::Error`] after content
    /// arrived): the partial text stays visible with a muted border, an
    /// "incomplete" caption and a Retry button.
    Incomplete,
}

/// Issue #61: build the view messages from a stored session. Every message
/// gets a fresh [`ThoughtsState`], so a reload restores all Thoughts
/// sections collapsed; the persisted `reasoning` text is unchanged (no store
/// format change). A node carrying the additive `incomplete` marker
/// (issue #61 auto-save decision) reloads as an incomplete reply, so the
/// muted treatment and Retry survive a reload. Pure.
fn messages_from_session(session: &Session) -> Vec<UiMessage> {
    session
        .nodes
        .iter()
        .map(|n| UiMessage {
            role: n.role.clone(),
            content: n.content.clone(),
            reasoning: n.reasoning.clone().unwrap_or_default(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status: if n.incomplete == Some(true) {
                ReplyStatus::Incomplete
            } else {
                ReplyStatus::Normal
            },
        })
        .collect()
}

/// One displayed message; `reasoning` is the think block, shown above the
/// reply in a collapsible Thoughts section (issue #59); `thoughts` is that
/// section's per-view expand state.
struct UiMessage {
    role: String,
    content: String,
    reasoning: String,
    thoughts: ThoughtsState,
    /// Issue #60: subtle caption under a finished reply (finish reason +
    /// token count, or "stopped after N tokens"). View-only: never persisted
    /// to the session store, so a session reload shows no captions.
    caption: Option<String>,
    /// Issue #61: reply lifecycle status — a stream that errored mid-reply
    /// is marked incomplete (muted border, "incomplete" caption, Retry).
    /// View-only; persisted indirectly via the additive `incomplete` node
    /// marker, see [`ReplyStatus`].
    status: ReplyStatus,
}

impl UiMessage {
    /// Issue #59: replies without reasoning render unchanged — no Thoughts
    /// header at all.
    fn has_thoughts(&self) -> bool {
        !self.reasoning.is_empty()
    }
}

pub struct Root {
    page: Page,
    engine: Option<Arc<ProcessEngine>>,
    status: String,
    error: Option<String>,
    models: Vec<ModelInfo>,
    settings: crate::settings::Settings,
    /// Snapshot of the settings last loaded from or saved to disk (issue #27);
    /// the form is compared against it for the "Unsaved changes" badge.
    last_saved: crate::settings::Settings,
    /// Issue #27, criterion 5: true while the form's models folder came from
    /// an engine report adopted into a clean field (issue #24) instead of from
    /// the user. Cleared by typing, Reset to defaults and a successful Save.
    models_dir_from_engine: bool,
    /// The models folder the engine last reported (`GET /api/models`). Shown on the
    /// Models page, and the baseline for the Settings form: while the form field
    /// still equals this, a refresh may adopt the engine's dir; once the user types
    /// a different value the field is dirty and refreshes must not overwrite it.
    engine_models_dir: String,
    selected: usize,
    loading: bool,
    /// Issue #40: true while a `unload_model` round-trip is in flight.
    unloading: bool,
    messages: Vec<UiMessage>,
    composer: String,
    generating: bool,
    /// Issue #80: true while the engine has not answered the request head yet
    /// (typically wake-loading a model); drives the "Waking model…" pill and
    /// the transcript hint. Cleared on the first content event, Done, Error.
    waiting: bool,
    /// Issue #60: when the current generation was sent; drives the live
    /// elapsed-since-send indicator. Cleared on Done/Error.
    gen_sent_at: Option<Instant>,
    /// Issue #60: when the first streamed piece (content or reasoning)
    /// arrived; starts the generation clock the live tok/s estimate divides
    /// by, so a long #80 wake wait does not dilute the rate. Cleared on
    /// Done/Error and reset on every send.
    gen_first_token_at: Option<Instant>,
    /// Issue #60: cumulative characters of the drained Content/Reasoning
    /// pieces; the live tok/s heuristic estimates tokens from this
    /// (chars / 4). Reset on every send, cleared on Done/Error.
    gen_stream_chars: u64,
    /// Shift state of the composer Enter press currently in flight (issue
    /// #52): set by `ComposerEnterDown`, consumed by `ComposerEnterUp`.
    pending_enter_shift: Option<bool>,
    bus: SharedBus,
    generation: Option<Generation>,
    stats: Option<serde_json::Value>,
    slots: Option<serde_json::Value>,
    poll_timer: Option<ComponentTimer>,
    last_stats: Instant,
    /// Poll health per endpoint (issue #15): drives the Monitor warning
    /// banner, stale marking and recovery.
    stats_health: PollHealth,
    slots_health: PollHealth,
    /// Issue #17: client-side metrics history ring buffer behind the Monitor
    /// sparklines. Sample-count FIFO, so the window duration follows the #16
    /// cadence; cleared on engine restart and on model change; runtime only,
    /// never persisted.
    history: History,
    /// Issue #16: true while the user paused the stats/slots poll (Monitor
    /// page toggle). Runtime only — not persisted; the cadence choice is.
    paused: bool,
    /// Bumped on every engine restart; poll results tagged with an older
    /// epoch are dropped (in-flight answers from the previous engine).
    poll_epoch: u64,
    /// True while a `start_engine` round-trip is in flight (initial start and
    /// restarts); distinguishes "starting" from "stopped" on the Monitor page.
    engine_starting: bool,
    /// Headless self-test stage (`$STRATA_UI_SELFTEST`): 1 = load requested,
    /// 2 = chat requested, 3 = preview requested. Drives the same code paths
    /// as the buttons.
    selftest: u8,
    sessions: Vec<SessionSummary>,
    /// Issue #18: per-chat accumulated totals for the Monitor "Per-chat
    /// totals" card, refreshed from the store whenever the sessions list
    /// refreshes or the Monitor page opens.
    chat_totals: Vec<ChatTotal>,
    session_selected: usize,
    /// The session being edited; None until the first save creates one.
    current_session: Option<Session>,
    session_filter: String,
    /// Whether the sidebar chat search box is open.
    search_open: bool,
    /// Sidebar expanded (false = 72px icon rail).
    sidebar_open: bool,
    /// Whether the Monitor recent-requests table shows every row instead of
    /// the latest [`RECENT_CAP`] (issue #13).
    recent_show_all: bool,
    dialog: Option<Dialog>,
    /// Sidebar row index pending delete confirmation.
    delete_target: Option<usize>,
    /// Issue #64: id of the session whose inline rename editor is open.
    /// Keyed by id, not position, so a list refresh or #54's recency
    /// re-sort cannot redirect the edit to another row.
    renaming: Option<String>,
    /// Issue #9: id of the sidebar session row the pointer is currently
    /// over; drives the delete button's hover-reveal. Keyed by id, like
    /// `renaming`, so a list re-sort cannot redirect the reveal to
    /// another row.
    hovered_session: Option<String>,
    /// Issue #64: the rename editor's current text.
    rename_text: String,
    /// Issue #64: inline feedback in the rename editor (rejected empty
    /// title, failed save); None when the edit is clean.
    rename_error: Option<String>,
    preview: Preview,
    /// Title and HTML of the page shown in the preview pane.
    preview_title: String,
    preview_html: String,
    /// Issue #63: when the current pane-open session started (the first
    /// Preview click that opened the pane); drives the stalled-init fallback
    /// notice threshold. None while no preview is open.
    preview_opened_at: Option<Instant>,
    /// Issue #63: whether the stalled-init fallback notice is showing inside
    /// the pane. Advanced on every poll tick by [`advance_notice`] (pure,
    /// unit-tested in `crate::preview`); the WebView2 init/retry mechanism
    /// itself is untouched (issue #1).
    preview_notice_shown: bool,
    /// Composer sampling preset index into [`PRESETS`].
    preset: usize,
    /// Transcript auto-scroll (issue #53): follow state, metrics observation
    /// and the `ScrollView` element reference.
    transcript_scroll: TranscriptScroll,
    /// Issue #90: the Monitor bottom drawer — the latest engine-log snapshot,
    /// the open state (runtime only, closed by default, not persisted) and
    /// the pane's own auto-scroll follow state (#53 pattern).
    engine_log: Vec<String>,
    log_drawer_open: bool,
    log_scroll: TranscriptScroll,
    /// Issue #66: focus handle for the composer TextBox — a suggestion card
    /// click returns keyboard focus to the composer after prefilling
    /// (reactor 0.101 `ElementRef::request_focus`).
    composer_focus: ElementRef<TextBox>,
}

/// Opt-in event log for headless verification and diagnostics: when
/// `$STRATA_UI_LOG` names a file, every message the root component processes is
/// appended there with a timestamp.
fn log_event(line: &str) {
    use std::io::Write;
    let Ok(path) = std::env::var("STRATA_UI_LOG") else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(f, "[{secs}] {line}");
    }
}

fn describe(m: &Msg) -> String {
    match m {
        Msg::EngineReady(e) => format!("engine-ready {}", e.addr()),
        Msg::EngineFailed(e) => format!("engine-failed {e}"),
        Msg::Models(m, dir) => format!("models {} in {dir}", m.len()),
        Msg::ModelsFailed(e) => format!("models-failed {e}"),
        Msg::RefreshModels => "refresh-models".into(),
        Msg::PickModel(i) => format!("pick-model {i:?}"),
        Msg::LoadModelAt(i) => format!("load-model-at {i}"),
        Msg::Loaded(Ok(())) => "loaded ok".into(),
        Msg::Loaded(Err(e)) => format!("loaded err {e}"),
        Msg::AskUnloadModel => "ask-unload-model".into(),
        Msg::Unloaded(Ok(())) => "unloaded ok".into(),
        Msg::Unloaded(Err(e)) => format!("unloaded err {e}"),
        Msg::Composer(_) => "composer".into(),
        Msg::ComposerEnterDown(shift) => format!("composer-enter-down shift={shift}"),
        Msg::ComposerEnterUp(shift) => format!("composer-enter-up shift={shift}"),
        Msg::Suggestion(i) => format!("suggestion {i}"),
        Msg::Send => "send".into(),
        Msg::Stop => "stop".into(),
        Msg::Retry(i) => format!("retry {i}"),
        Msg::Regenerate(i) => format!("regenerate {i}"),
        Msg::Poll => "poll".into(),
        Msg::Stats(_, Ok(_)) => "stats ok".into(),
        Msg::Stats(_, Err(e)) => format!("stats err {e}"),
        Msg::Slots(_, Ok(_)) => "slots ok".into(),
        Msg::Slots(_, Err(e)) => format!("slots err {e}"),
        Msg::DismissError => "dismiss-error".into(),
        Msg::SetPage(p) => format!("set-page {p:?}"),
        Msg::ToggleSidebar => "toggle-sidebar".into(),
        Msg::ToggleRecentAll => "toggle-recent-all".into(),
        Msg::SetMonitorCadence(ms) => format!("set-monitor-cadence {ms}"),
        Msg::TogglePollPause => "toggle-poll-pause".into(),
        Msg::ToggleLogDrawer => "toggle-log-drawer".into(),
        Msg::EngineLog(..) => "engine-log".into(),
        Msg::MonitorCadenceSaved(Ok(_)) => "monitor-cadence-saved".into(),
        Msg::MonitorCadenceSaved(Err(e)) => format!("monitor-cadence-save-err {e}"),
        Msg::SetModelsDir(_) => "set-models-dir".into(),
        Msg::SetEngineArgs(_) => "set-engine-args".into(),
        Msg::SetHiprtc(_) => "set-hiprtc".into(),
        Msg::SetRocm(_) => "set-rocm".into(),
        Msg::SetSystemPrompt(_) => "set-system-prompt".into(),
        Msg::SetTemperature(_) => "set-temperature".into(),
        Msg::SetTopP(_) => "set-top-p".into(),
        Msg::SetTopK(_) => "set-top-k".into(),
        Msg::SetMaxTokens(_) => "set-max-tokens".into(),
        Msg::ResetSettings => "reset-settings".into(),
        Msg::SaveSettings => "save-settings".into(),
        Msg::SettingsSaved(Ok(_)) => "settings-saved".into(),
        Msg::SettingsSaved(Err(e)) => format!("settings-save-err {e}"),
        Msg::RestartEngine => "restart-engine".into(),
        Msg::Sessions(list) => format!("sessions {}", list.len()),
        Msg::SessionsFailed(e) => format!("sessions-failed {e}"),
        Msg::OpenSession(i) => format!("open-session {i}"),
        Msg::SessionLoaded(Ok(s)) => format!("session-loaded {}", s.id),
        Msg::SessionLoaded(Err(e)) => format!("session-load-err {e}"),
        Msg::NewSession => "new-session".into(),
        Msg::SessionFilter(_) => "session-filter".into(),
        Msg::ToggleChatSearch => "toggle-chat-search".into(),
        Msg::AskDeleteSessionAt(i) => format!("ask-delete-session-at {i}"),
        Msg::AskRenameSessionAt(i) => format!("ask-rename-session-at {i}"),
        Msg::SessionHoverEnter(id) => format!("session-hover-enter {id}"),
        Msg::SessionHoverLeave(id) => format!("session-hover-leave {id}"),
        Msg::RenameText(_) => "rename-text".into(),
        Msg::RenameCommit => "rename-commit".into(),
        Msg::RenameCancel => "rename-cancel".into(),
        Msg::SessionRenamed(o) => format!("session-renamed {} err={:?}", o.id, o.error),
        Msg::DialogClosed(r) => format!("dialog-closed {r:?}"),
        Msg::SessionSaved(Ok(())) => "session-saved".into(),
        Msg::SessionSaved(Err(e)) => format!("session-save-err {e}"),
        Msg::ChatTotals(t) => format!("chat-totals {}", t.len()),
        Msg::PreviewArtifact(title, _) => format!("preview-artifact {title}"),
        Msg::ClosePreview => "close-preview".into(),
        Msg::RefreshPreview => "refresh-preview".into(),
        Msg::OpenInBrowser => "open-in-browser".into(),
        Msg::OpenArtifactInBrowser(_) => "open-artifact-in-browser".into(),
        // The copied text is deliberately not logged.
        Msg::CopyCode(_) => "copy-code".into(),
        Msg::CopyMessage(i) => format!("copy-message {i}"),
        Msg::ToggleThoughts(i) => format!("toggle-thoughts {i}"),
        Msg::Preset(i) => format!("preset {i:?}"),
    }
}

/// Wrap a view in a Grid cell carrying the attached column property (View
/// itself has no attached-property methods; controls do).
fn cell(view: View, column: i32) -> View {
    View::from(Grid::new().children((view,)).grid_column(column))
}

/// Same as [`cell`] with an explicit row as well.
fn cell_at(view: View, row: i32, column: i32) -> View {
    View::from(
        Grid::new()
            .children((view,))
            .grid_row(row)
            .grid_column(column),
    )
}

/// Horizontal row with vertically centered children.
fn hrow(spacing: f64, children: Vec<View>) -> View {
    View::from(
        StackPanel::new()
            .spacing(spacing)
            .orientation(Orientation::Horizontal)
            .children(children),
    )
}

/// Vertical stack.
fn vstack(spacing: f64, children: Vec<View>) -> View {
    View::from(StackPanel::new().spacing(spacing).children(children))
}

/// Record the models folder the engine reported and adopt it into the Settings
/// form field, unless the user has typed a different value since the last report
/// (the field is dirty then and a refresh must not clobber it). The reported dir
/// is always remembered for Models-page display. Returns true when the adoption
/// actually moved the form value — the caller uses that to tell an
/// engine-response change apart from a user edit (issue #27, criterion 5).
fn apply_engine_models_dir(form: &mut String, engine_dir: &mut String, reported: &str) -> bool {
    let moved = *form == *engine_dir && *form != reported;
    if *form == *engine_dir {
        *form = reported.to_string();
    }
    *engine_dir = reported.to_string();
    moved
}

/// Apply one settings form-field message (`Msg::Set*`) to the in-memory form
/// state, returning false for any other message. Shared by the field handlers
/// and Reset to defaults (issue #26) so a reset travels the exact same path
/// as typing: an unsaved-changes indicator (epic child #27) comparing the
/// form against the last-saved state cannot tell them apart. Pure, unit-tested.
fn apply_form_msg(settings: &mut crate::settings::Settings, msg: &Msg) -> bool {
    match msg {
        Msg::SetModelsDir(v) => settings.models_dir = v.clone(),
        Msg::SetEngineArgs(v) => settings.engine_args = v.clone(),
        Msg::SetHiprtc(v) => settings.hiprtc_path = v.clone(),
        Msg::SetRocm(v) => settings.rocm_path = v.clone(),
        Msg::SetSystemPrompt(v) => settings.system_prompt = v.clone(),
        Msg::SetTemperature(v) => settings.temperature = v.map(|x| x as f32),
        Msg::SetTopP(v) => settings.top_p = v.map(|x| x as f32),
        Msg::SetTopK(v) => settings.top_k = v.map(|x| x as u32),
        Msg::SetMaxTokens(v) => settings.max_tokens = v.map(|x| x as u32),
        Msg::SetMonitorCadence(v) => {
            settings.monitor_cadence_ms = crate::settings::sanitize_monitor_cadence(*v)
        }
        _ => return false,
    }
    true
}

/// The form-field messages that copy `defaults` into the form, in field
/// order. Reset to defaults (issue #26) applies these through
/// [`apply_form_msg`]; nothing is written to disk until Save settings.
fn reset_form_msgs(defaults: &crate::settings::Settings) -> [Msg; 10] {
    [
        Msg::SetModelsDir(defaults.models_dir.clone()),
        Msg::SetEngineArgs(defaults.engine_args.clone()),
        Msg::SetHiprtc(defaults.hiprtc_path.clone()),
        Msg::SetRocm(defaults.rocm_path.clone()),
        Msg::SetSystemPrompt(defaults.system_prompt.clone()),
        Msg::SetTemperature(defaults.temperature.map(|x| x as f64)),
        Msg::SetTopP(defaults.top_p.map(|x| x as f64)),
        Msg::SetTopK(defaults.top_k.map(|x| x as f64)),
        Msg::SetMaxTokens(defaults.max_tokens.map(|x| x as f64)),
        Msg::SetMonitorCadence(defaults.monitor_cadence_ms),
    ]
}

/// Issue #27: whether the Settings form holds changes not yet saved to disk,
/// driving the "Unsaved changes" badge next to the Save button. `last_saved`
/// is the snapshot of what load or the last successful Save put on disk.
/// `models_dir_from_engine` marks that the form's models folder was last
/// written by an engine `/api/models` report adopted into a clean field
/// (issue #24) rather than by the user: engine-response-only changes must not
/// raise the badge (criterion 5), so models_dir is left out of the comparison
/// while the flag is set — every other field still compares, and typing or
/// Reset clears the flag (the value is the user's again). Pure, unit-tested.
fn has_unsaved_changes(
    form: &crate::settings::Settings,
    last_saved: &crate::settings::Settings,
    models_dir_from_engine: bool,
) -> bool {
    if !models_dir_from_engine {
        return form != last_saved;
    }
    let mut form = form.clone();
    form.models_dir = last_saved.models_dir.clone();
    form != *last_saved
}

/// Issue #52: whether an Enter key press in the composer sends the message.
/// Shift+Enter never sends (its newline stays in the composer); a plain Enter
/// sends only when no reply is generating and the composer holds
/// non-whitespace text — the same guards [`Root::send`] itself applies, so
/// Enter and the Send button can never disagree. Pure, unit-tested below.
fn enter_sends(composer: &str, generating: bool, shift: bool) -> bool {
    !shift && !generating && !composer.trim().is_empty()
}

/// Issue #66: the new-chat empty-state suggestion cards — (card label,
/// composer prefill). Pure data: the empty state renders one card per entry
/// and a click prefills the composer with the entry's prompt (prefill only;
/// the user reviews and sends — see [`empty_state_visible`]).
const SUGGESTIONS: [(&str, &str); 3] = [
    (
        "Explain a Rust concept",
        "Explain the Rust borrow checker with a small code example.",
    ),
    (
        "Write an HTML page I can preview",
        "Write a tiny HTML page in a fenced html code block that displays the text: hello from RustingStrata",
    ),
    (
        "Help me debug an error",
        // Single line on purpose (QA round 1): a multi-line prefill gets its
        // newlines normalized by WinUI ("\n" → "\r\n") on the way into the
        // TextBox, which made the prefill readback differ byte-for-byte.
        "Help me debug this error: ",
    ),
];

/// Issue #66: whether the empty-state suggestion block is visible. Pure,
/// unit-tested below. Visible only when ALL hold: the transcript is empty,
/// the composer holds no text, and this is a fresh new chat (no session
/// open). Documented edge cases:
/// - a whitespace-only composer still counts as empty (the same trim
///   [`enter_sends`] and [`Root::send`] apply), so typing spaces cannot
///   strand the user on an empty transcript with no hint;
/// - clearing the composer in a fresh chat brings the block back (the
///   predicate is a pure function of the current state); once a message was
///   sent the transcript is non-empty, so it never returns;
/// - if every message of an OPEN session were deleted, the block stays
///   hidden because a session is open — the block exists for fresh new
///   chats only. `Msg::SessionLoaded` populates messages and opens the
///   session, so opening an existing session never shows it.
fn empty_state_visible(message_count: usize, composer: &str, session_open: bool) -> bool {
    message_count == 0 && composer.trim().is_empty() && !session_open
}

/// Issue #66: the composer prefill for a suggestion card click — the card's
/// prompt, or None for an out-of-range index. Pure, unit-tested below.
fn suggestion_prefill(index: usize) -> Option<&'static str> {
    SUGGESTIONS.get(index).map(|(_, prefill)| *prefill)
}

/// Whether the loaded model's row Unload button is enabled (issue #40): never
/// while a load, an unload or a generation is in flight.
fn unload_enabled(loading: bool, generating: bool, unloading: bool) -> bool {
    !loading && !generating && !unloading
}

/// Issue #80: the status line while the engine is still answering the request
/// head — typically wake-loading a model, which takes ~26 s for the large
/// model here. Pure, unit-tested below.
fn wake_status(elapsed: Duration) -> String {
    format!(
        "waiting for the engine — the model may be loading ({}s)…",
        elapsed.as_secs()
    )
}

/// Issue #80: the transcript placeholder for a reply with no content yet — a
/// plain ellipsis normally, a wake hint while the engine is still answering
/// the request head (model loading). Pure, unit-tested below.
fn empty_reply_hint(generating: bool, waiting: bool) -> &'static str {
    match (generating, waiting) {
        (true, true) => "waking the model — large models can take ~30 s…",
        (true, false) => "…",
        _ => "",
    }
}

/// Issue #60: format an elapsed duration for the live indicator — plain
/// seconds under a minute, then minutes+seconds, then hours+minutes. Pure,
/// unit-tested below.
fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Issue #60: estimate generated tokens from drained stream characters.
/// Heuristic: ~4 characters per token, the classic English-text rule of
/// thumb. Counts content AND reasoning characters because the engine's
/// `completion_tokens` (`out.len()`) counts every generated token id,
/// reasoning included. Approximate by design — the final caption uses the
/// exact usage count instead. Pure, unit-tested below.
fn estimate_tokens(chars: u64) -> u64 {
    chars / 4
}

/// Issue #60: running tokens/sec from estimated tokens and the generation
/// clock (time since the first streamed piece). None while there is nothing
/// meaningful to divide: no tokens estimated yet, or no measurable
/// generation time. Pure, unit-tested below.
fn live_tok_s(est_tokens: u64, gen_elapsed: Duration) -> Option<f64> {
    let secs = gen_elapsed.as_secs_f64();
    (est_tokens > 0 && secs > 0.0).then(|| est_tokens as f64 / secs)
}

/// Issue #60: the live indicator text attached to the streaming reply.
/// Elapsed is wall time since Send — it runs through the #80 wake wait too.
/// The tok/s estimate appears only once the first piece started the
/// generation clock, so a long wake wait never dilutes the rate; during the
/// wake wait the indicator shows elapsed only, while the #80 "Waking
/// model…" pill and transcript hint explain the wait. Pure, unit-tested.
fn live_indicator_text(
    sent_elapsed: Duration,
    est_tokens: u64,
    gen_elapsed: Option<Duration>,
) -> String {
    let base = format_elapsed(sent_elapsed);
    match gen_elapsed.and_then(|g| live_tok_s(est_tokens, g)) {
        Some(rate) => format!("{base} · {rate:.1} tok/s"),
        None => base,
    }
}

/// Issue #60: human label for an engine finish reason, used in the done
/// caption. Unknown reasons pass through raw; empty maps to "unknown". Pure.
fn finish_label(finish: &str) -> &str {
    match finish {
        "stop" => "stop",
        "length" => "length (token limit)",
        "tool_calls" => "tool calls",
        "content_filter" => "content filtered",
        "" => "unknown",
        other => other,
    }
}

/// Issue #60: caption under a completed reply — finish reason + token count.
/// Pure, unit-tested below.
fn done_caption(finish: &str, tokens: u64) -> String {
    format!("{} · {} tokens", finish_label(finish), tokens)
}

/// Issue #60: caption under a stopped reply. Pure, unit-tested below.
fn stopped_caption(tokens: u64) -> String {
    format!("stopped after {tokens} tokens")
}

/// Issue #60: which token count a caption shows — the exact usage count when
/// the engine sent one, else the live char estimate (the usual case on Stop,
/// where the usage chunk only arrives at the very end of the stream and never
/// makes it out mid-abort). Pure, unit-tested below.
fn caption_tokens(exact: Option<u64>, estimate: u64) -> u64 {
    exact.unwrap_or(estimate)
}

/// Issue #80 (QA round 1): a failed session save must not replace an error
/// already on screen — the distinct chat error (e.g. "connect: …" when the
/// engine is dead) stays primary; the save failure is only logged (the Msg
/// log line already records it, and against a dead engine it adds nothing the
/// chat error does not say). With no error displayed it surfaces as before.
/// Pure, unit-tested below.
fn save_failure_error(current: &Option<String>, save_err: String) -> Option<String> {
    if current.is_some() {
        None
    } else {
        Some(format!("saving session: {save_err}"))
    }
}

/// Issue #61: settle the transcript when a chat stream errors. An empty
/// assistant placeholder is popped (issue #80: a send that never produced
/// content — dead engine, error during the wake wait — leaves nothing
/// partial to mark, and the user message stays); a partial assistant reply
/// is marked incomplete so it renders with the muted treatment and Retry;
/// anything else (a user message last) is left untouched. Pure, unit-tested
/// below.
fn settle_after_error(messages: &mut Vec<UiMessage>) {
    let pop_placeholder = messages.last().is_some_and(|m| {
        m.role == "assistant" && m.content.is_empty() && m.reasoning.is_empty()
    });
    if pop_placeholder {
        messages.pop();
    } else if let Some(last) = messages.last_mut() {
        if last.role == "assistant" {
            last.status = ReplyStatus::Incomplete;
            // A failed reply never carries a Done/Stop caption (#60).
            last.caption = None;
        }
    }
}

/// Issue #61: whether the Retry button is offered on the message at
/// `index`. Retry resends the conversation through the last user message,
/// dropping the failed partial — only well-defined when the failed reply
/// is the transcript's newest message, so an incomplete reply further
/// back (the user continued chatting, or a reloaded session) gets no
/// Retry. Never offered while a generation is running or the engine is
/// still waking. Pure, unit-tested below.
fn retry_offered(
    generating: bool,
    waiting: bool,
    message_count: usize,
    index: usize,
    m: &UiMessage,
) -> bool {
    !generating
        && !waiting
        && index + 1 == message_count
        && m.role == "assistant"
        && m.status == ReplyStatus::Incomplete
}

/// Issue #65: the text the Copy action puts on the clipboard. DECISION
/// (documented for QA's byte-exact verification): the RAW message content —
/// for a user message the text exactly as typed; for an assistant message
/// the reply's raw markdown source exactly as streamed and as persisted by
/// auto-save. Reasoning is NEVER copied (issue #59: it lives in the
/// collapsible Thoughts section, a separate field, so it is excluded by
/// construction). No marker stripping: stripping markdown markers would be
/// lossy (code fences, table pipes, quote and header markers, artifact
/// wrappers) and would diverge from the stored session, so the clipboard
/// matches the saved message byte-for-byte. Pure, unit-tested below.
fn copy_text_for(m: &UiMessage) -> &str {
    &m.content
}

/// Issue #94: CREATE_NO_WINDOW — spawn the browser-fallback `cmd /c start`
/// child without allocating a console window. A console-subsystem child
/// spawned from this GUI-subsystem app would otherwise get a new console,
/// which Windows 11 delegates to the default terminal app (a visible Windows
/// Terminal window pops on every fallback invocation). The flag suppresses
/// the console allocation entirely. Safe because the child detaches
/// immediately (`start` shell-executes the file, then cmd exits) and never
/// reads console input; stdio stays inherited exactly as before.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Issue #62: shared "open in browser" helper for the preview pane
/// toolbar's globe ([`Msg::OpenInBrowser`]), the artifact card's Open
/// action ([`Msg::OpenArtifactInBrowser`]) and the preview pane's
/// stalled-init fallback notice (issue #63). Writes `html` to a temp file
/// and asks the shell to open it with the default browser.
///
/// Issue #63: the temp file name is unique per artifact CONTENT
/// ([`preview_temp_path`]), so the browser fallback never clobbers a
/// previous artifact's still-open file. Re-opening identical content reuses
/// the same file — the bytes would be identical anyway (documented
/// decision).
///
/// Issue #94: on Windows the spawn carries CREATE_NO_WINDOW (const above)
/// so the fallback never pops a console/terminal window.
fn open_html_in_browser(html: &str) -> Result<(), String> {
    let path = preview_temp_path(html);
    std::fs::write(&path, html).map_err(|e| format!("writing preview: {e}"))?;
    let mut cmd = std::process::Command::new("cmd");
    cmd.arg("/c").arg("start").arg("").arg(&path);
    // Issue #94: no visible console/terminal window for the detaching child
    // (empirically verified with an EnumWindows A/B: without the flag every
    // spawn pops a Windows Terminal window, with it none do, and the file
    // still opens in the default browser).
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("opening browser: {e}"))?;
    Ok(())
}

/// Issue #63(b): the temp file for an artifact's HTML,
/// `%TEMP%\strata-preview-<hash>.html`. Same content always maps to the
/// same path (stable FNV-1a hash, so re-opens are idempotent); distinct
/// content maps to distinct paths. Pure given the directory — see
/// [`preview_temp_path_in`], unit-tested below.
fn preview_temp_path(html: &str) -> std::path::PathBuf {
    preview_temp_path_in(&std::env::temp_dir(), html)
}

/// Issue #63(b): pure core of [`preview_temp_path`] — the directory is a
/// parameter so the naming scheme is unit-testable without touching the
/// real temp dir.
fn preview_temp_path_in(dir: &std::path::Path, html: &str) -> std::path::PathBuf {
    dir.join(format!(
        "strata-preview-{:016x}.html",
        fnv1a64(html.as_bytes())
    ))
}

/// FNV-1a 64-bit hash (offset basis 0xcbf29ce484222325, prime
/// 0x100000001b3) over the UTF-8 bytes. Pure and stable across runs and
/// platforms; used for the issue #63 temp-file names. Collisions are
/// theoretically possible but require deliberately crafted content.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Issue #65: whether the Regenerate button is offered on the message at
/// `index`. The transcript's last message only, an assistant reply, and
/// only while idle — not generating and not waking (issue #80's wake wait
/// counts as busy, so the button cannot fire into a half-started stream).
///
/// DECISION on the #61 interaction (edge case "regenerate on an incomplete
/// last message"): an INCOMPLETE last reply keeps its #61 Retry button
/// instead of Regenerate — Retry performs the identical drop-and-resend for
/// failed partials, so offering both would be two buttons for one
/// operation. Regenerate targets complete (Normal) replies. Pure,
/// unit-tested below.
fn regenerate_offered(
    generating: bool,
    waiting: bool,
    message_count: usize,
    index: usize,
    m: &UiMessage,
) -> bool {
    !generating
        && !waiting
        && index + 1 == message_count
        && m.role == "assistant"
        && m.status == ReplyStatus::Normal
}

/// Issue #65: Regenerate's transcript surgery, pure and unit-tested below.
/// Removes the assistant reply at `index` — offered only on the
/// transcript's last message, re-checked here — and appends a fresh empty
/// placeholder for the new reply to stream into.
///
/// Linear store, NO branching (epic open question 6): the old reply is
/// REPLACED — gone from the transcript and from the next auto-save
/// ([`save_current_session`] rebuilds the store nodes from `messages`), no
/// alternative branch is kept. The fresh placeholder carries a default
/// [`ThoughtsState`], no caption and [`ReplyStatus::Normal`], so the
/// replaced reply's thoughts expand state (#59), caption (#60) and
/// incomplete marker (#61) cannot leak into the new reply. The rebuilt
/// history ([`history_from_messages`], called by [`Root::begin_generation`])
/// drops the empty placeholder and therefore ends at the last user message.
/// Returns false when the surgery does not apply (non-assistant, not last,
/// out of bounds). Issue #61's [`Root::retry`] performs the same surgery
/// inline; it was left untouched to keep the landed #61 diff minimal.
fn replace_last_reply(messages: &mut Vec<UiMessage>, index: usize) -> bool {
    match messages.get(index) {
        Some(m) if m.role == "assistant" && index + 1 == messages.len() => {
            messages.remove(index);
            messages.push(UiMessage {
                role: "assistant".into(),
                content: String::new(),
                reasoning: String::new(),
                thoughts: ThoughtsState::default(),
                caption: None,
                status: ReplyStatus::Normal,
            });
            true
        }
        _ => false,
    }
}

/// Issue #61: rebuild the chat history from the transcript for a send or
/// retry. Failed partial replies (status incomplete) are dropped — they
/// are not valid assistant turns and must never be fed back to the model;
/// empty assistant placeholders are dropped; user messages always stay.
/// The system prompt leads when set. Pure, unit-tested below.
fn history_from_messages(messages: &[UiMessage], system_prompt: &str) -> Vec<ChatMessage> {
    let mut history = Vec::new();
    if !system_prompt.trim().is_empty() {
        history.push(ChatMessage::system(system_prompt.trim()));
    }
    history.extend(
        messages
            .iter()
            .filter(|m| {
                m.status != ReplyStatus::Incomplete && (!m.content.is_empty() || m.role == "user")
            })
            .map(|m| ChatMessage {
                role: m.role.clone(),
                content: m.content.clone(),
            }),
    );
    history
}

/// Issue #61: the store node for a transcript message. Auto-save decision
/// (documented in the PR): an errored partial reply is PERSISTED with the
/// additive `incomplete` marker, not skipped — no streamed work is lost,
/// the web UI ignores the unknown key exactly like `reasoning`, and #80's
/// guarantee (the user message is always saved on error) is unchanged.
/// Pure, unit-tested below.
fn node_from_message(m: &UiMessage) -> SessionNode {
    SessionNode {
        role: m.role.clone(),
        content: m.content.clone(),
        reasoning: (!m.reasoning.is_empty()).then(|| m.reasoning.clone()),
        incomplete: (m.status == ReplyStatus::Incomplete).then_some(true),
    }
}

/// Issue #61: footer content under an assistant reply — the live indicator
/// while streaming, the "incomplete" marker on a failed partial (which
/// wins over any stored caption, so it cannot conflict with #60's
/// Done/Stop captions), else the stored caption. Pure, unit-tested below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplyFooter {
    Live,
    Incomplete,
    Caption,
    None,
}

fn reply_footer(streaming: bool, status: ReplyStatus, has_caption: bool) -> ReplyFooter {
    if streaming {
        ReplyFooter::Live
    } else if status == ReplyStatus::Incomplete {
        ReplyFooter::Incomplete
    } else if has_caption {
        ReplyFooter::Caption
    } else {
        ReplyFooter::None
    }
}

/// Issue #61 (QA round 1, Finding 1): whether an engine-ready event should
/// heal the session store by re-saving the in-memory transcript. Saves made
/// while the engine was down fail — the store API is served by the engine,
/// so a kill-by-PID breaks the error-time save (#80's user-message
/// guarantee included) — and a Monitor restart picks a new port, so the
/// failed save never retroactively succeeds. The store dir is
/// port-independent, so re-saving through the new engine heals it and a
/// session-row reload then restores the transcript (incomplete marker and
/// Retry included). Skipped while a generation runs (its placeholder must
/// not be persisted) and when no session is open (fresh launch). Pure,
/// unit-tested below.
fn heal_save_on_engine_ready(
    current_session_open: bool,
    message_count: usize,
    generating: bool,
) -> bool {
    current_session_open && message_count > 0 && !generating
}

/// Issue #61: caption text under a failed partial reply. Pure.
fn incomplete_caption() -> &'static str {
    "incomplete — the reply failed mid-stream"
}

/// Remove one trailing line break ("\r\n", "\n" or "\r") if present — the one
/// the composer TextBox inserted for an Enter key press (issue #52). Returns
/// whether a break was removed. WinUI reports line breaks as "\r" or "\r\n"
/// depending on the runtime, so all three forms are accepted.
fn strip_trailing_line_break(text: &mut String) -> bool {
    if text.ends_with("\r\n") {
        text.truncate(text.len() - 2);
        true
    } else if text.ends_with(&['\n', '\r'][..]) {
        text.truncate(text.len() - 1);
        true
    } else {
        false
    }
}

/// Poll health for one endpoint (issue #15). Drives the Monitor page's warning
/// banner, the stale marking after [`POLL_STALE_AFTER`] polls without data,
/// and automatic recovery on the next success. Pure state transitions,
/// unit-tested below.
///
/// Transport failures (the engine did not answer) and HTTP error answers (the
/// engine is reachable, the endpoint errored — e.g. `GET /slots` 503 "no model
/// loaded" while idle) are tracked separately so only the former raise the
/// "engine unreachable" alarm.
#[derive(Default)]
struct PollHealth {
    /// Consecutive polls that delivered no data (transport or HTTP error).
    failures: u32,
    /// Consecutive transport failures — the engine did not answer at all.
    unreachable: u32,
    last_ok: Option<Instant>,
    /// Most recent HTTP error answer (status, endpoint message); the engine
    /// was reachable. Cleared on the next success.
    last_http: Option<(u16, String)>,
}

/// Consecutive polls without data after which readings are marked stale.
const POLL_STALE_AFTER: u32 = 3;

impl PollHealth {
    fn record_ok(&mut self, now: Instant) {
        self.failures = 0;
        self.unreachable = 0;
        self.last_ok = Some(now);
        self.last_http = None;
    }

    /// Transport failure: the engine did not answer.
    fn record_unreachable(&mut self) {
        self.failures += 1;
        self.unreachable += 1;
    }

    /// HTTP error answer: the engine is reachable again, but the endpoint
    /// delivered no data.
    fn record_http(&mut self, status: u16, message: String) {
        self.failures += 1;
        self.unreachable = 0;
        self.last_http = Some((status, message));
    }

    fn is_stale(&self) -> bool {
        self.failures >= POLL_STALE_AFTER
    }
}

/// Issue #16: whether a poll health reads as stale on screen. While polling
/// is paused the readings are intentionally frozen — paused polls are not
/// failures — so issue #15's stale mark is suspended until polling resumes.
/// Everything gated on staleness follows: the Monitor stale tags, the warning
/// banner (suppressed while paused) and #44's fit-badge freshness gate, which
/// must not flip badges to "Unknown" because the user paused polling.
/// Pure, unit-tested.
fn stale_marked(health: &PollHealth, paused: bool) -> bool {
    !paused && health.is_stale()
}

/// Issue #16: the stats/slots poll interval for the current UI state, in
/// milliseconds: the user's cadence while the Monitor page is visible, the
/// reduced cadence on any other page (the Models fit badges read the last
/// stats answer), and None while paused (no polls spawn at all). An
/// out-of-range cadence (hand-edited settings.json) falls back to the
/// default. Pure, unit-tested.
fn stats_poll_interval_ms(page: Page, cadence_ms: u64, paused: bool) -> Option<u64> {
    if paused {
        return None;
    }
    Some(if page == Page::Monitor {
        crate::settings::sanitize_monitor_cadence(cadence_ms)
    } else {
        REDUCED_STATS_INTERVAL_MS
    })
}

/// Issue #16: a cadence option's button label ("250 ms", "1 s"). Pure,
/// unit-tested.
fn cadence_label(ms: u64) -> String {
    if ms >= 1000 && ms % 1000 == 0 {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// Context progress ratio for one slot row (issue #14): `n_ctx_processed /
/// n_ctx`, clamped to [0, 1]; 0 when the slot reports no context size, so a
/// malformed record can never draw a negative or over-full bar.
fn slot_context_ratio(n_ctx_processed: u64, n_ctx: u64) -> f64 {
    if n_ctx == 0 {
        0.0
    } else {
        (n_ctx_processed as f64 / n_ctx as f64).clamp(0.0, 1.0)
    }
}

/// Fit classification of one model against a memory limit (issue #44).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FitClass {
    Fits,
    Tight,
    TooLarge,
    Unknown,
}

/// Headroom under the limit, in percent, below which the fit turns "Tight"
/// (issue #44's ~10-15% band; 15 chosen).
const FIT_TIGHT_HEADROOM_PCT: u64 = 15;

/// Pure classification (issue #44): a model's bytes against a memory limit —
/// the GPU VRAM total, or the host RAM cap for CPU/offload models. A missing
/// or zero limit (the engine has not reported a total) and a zero-byte model
/// (no known size) classify as `Unknown`. Over the limit is `TooLarge`;
/// within `FIT_TIGHT_HEADROOM_PCT` percent under it is `Tight`; anything
/// smaller is `Fits`. Exactly at the limit is `Tight` (no headroom left);
/// exactly at the tight boundary is `Fits`.
fn classify_fit(model_bytes: u64, limit: Option<u64>) -> FitClass {
    let Some(limit) = limit.filter(|&l| l > 0) else {
        return FitClass::Unknown;
    };
    if model_bytes == 0 {
        return FitClass::Unknown;
    }
    if model_bytes > limit {
        return FitClass::TooLarge;
    }
    if (model_bytes as u128) * 100 > (limit as u128) * (100 - FIT_TIGHT_HEADROOM_PCT as u128) {
        FitClass::Tight
    } else {
        FitClass::Fits
    }
}

/// The memory limit a model's fit is classified against (issue #44), read
/// from the last `GET /api/stats` answer: the GPU VRAM total when the engine
/// reports one (`vram: [used, total]`), else the host RAM cap (`ram_cap`) —
/// the limit that binds CPU/offload models, and the only one a CPU-only
/// engine ever reports. Both totals are populated only once a model has
/// loaded, so at idle this is `None` and every badge reads "unknown".
/// Returns the limit in bytes and a label naming the resource for the tooltip.
fn fit_limit(stats: &serde_json::Value) -> Option<(&'static str, u64)> {
    if let Some(total) = stats["vram"]
        .as_array()
        .and_then(|v| v.get(1))
        .and_then(|v| v.as_u64())
        .filter(|&t| t > 0)
    {
        return Some(("GPU VRAM total", total));
    }
    if let Some(cap) = stats["ram_cap"].as_u64().filter(|&c| c > 0) {
        return Some(("host RAM cap", cap));
    }
    None
}

/// Bytes as a compact GiB/MiB label for the fit tooltip (issue #44).
fn gib_label(bytes: u64) -> String {
    if bytes >= 1073741824 {
        format!("{:.1} GiB", bytes as f64 / 1073741824.0)
    } else {
        format!("{:.0} MiB", bytes as f64 / 1048576.0)
    }
}

/// Issue #22: the Monitor's byte formatting for a stats JSON value — GiB at
/// or above 1 GiB (one decimal), MiB below (no decimals), and an em dash for
/// a missing or non-integer value. Extracted verbatim from monitor_view's
/// inline `gi` closure (behavior-preserving refactor for testability; the
/// closure's body is unchanged). Pure, unit-tested.
fn gi(v: &serde_json::Value) -> String {
    v.as_u64().map_or("—".into(), |b| {
        if b >= 1073741824 {
            format!("{:.1} GiB", b as f64 / 1073741824.0)
        } else {
            format!("{:.0} MiB", b as f64 / 1048576.0)
        }
    })
}

/// Issue #12: the Monitor's Process memory card value and subtitle. Once the
/// engine reports the host RAM cap (`ram_cap`, populated with a model
/// loaded) the card reads "used / cap"; before that, or when the cap is
/// undetectable, it stays plain RSS. A zero cap reads as absent, as in
/// `fit_limit`. Pure, unit-tested.
fn rss_card(rss: u64, ram_cap: Option<u64>) -> (String, String) {
    match ram_cap.filter(|&c| c > 0) {
        Some(cap) => (
            format!("{} / {}", gib_label(rss), gib_label(cap)),
            "RSS / host RAM cap".to_string(),
        ),
        None => (gib_label(rss), "engine RSS".to_string()),
    }
}

/// Issue #12: the KV block-cache card value and subtitle — "hits / misses"
/// with the hit-rate percentage. With no lookups yet (hits + misses == 0)
/// the rate is undefined, so the subtitle says so instead of dividing by
/// zero. Pure, unit-tested.
fn kv_cache_card(hits: u64, misses: u64) -> (String, String) {
    let lookups = hits as f64 + misses as f64;
    let sub = if lookups <= 0.0 {
        "no lookups yet".to_string()
    } else {
        format!("{:.0}% hit rate", hits as f64 * 100.0 / lookups)
    };
    (format!("{hits} / {misses}"), sub)
}

/// Issue #12: the Busy replies card value and subtitle — replies being
/// generated and their tokens so far. Always rendered; both read 0 while
/// the engine is idle. Pure, unit-tested.
fn busy_card(busy: u64, live_tokens: u64) -> (String, String) {
    (busy.to_string(), format!("{live_tokens} live tokens"))
}

/// Issue #12: the Prompt progress card value and subtitle while a prompt
/// prefills (state "reading"): tokens the model has processed / the
/// prompt's total tokens. Pure, unit-tested.
fn prompt_progress_card(read: u64, total: u64) -> (String, String) {
    (
        format!("{read} / {total}"),
        "prompt tokens read / total".to_string(),
    )
}

/// Issue #22: the Monitor's metric cards for one `GET /api/stats` payload —
/// (label, value, subtitle, history-metric tag) per card, in display order.
/// Extracted verbatim from monitor_view's inline assembly (behavior-preserving
/// refactor for testability; no formatting change). Cards whose source field
/// is absent or null are omitted; Context / Prompt tokens / Completion tokens /
/// Busy replies always render with zero defaults, as before. Issue #91: the
/// vram / experts / drafts cards also require both array elements — a short
/// or empty array omits the card (the direct index used to panic). The fourth
/// tuple field tags the cards that carry a history sparkline (issue #17: VRAM
/// used, CPU %, RSS, live prefill tok/s; issue #92 adds live decode tok/s).
/// Issue #93 adds the GPU utilization card after CPU (no sparkline: the issue
/// asks for none and history.rs has no Metric slot for GPU util). Per the
/// orchestrator/user ruling on the null-rendering ambiguity, a present-but-null
/// gpu_util_pct renders the card with the em dash; only a missing field omits it.
/// Pure, unit-tested.
fn metric_cards(stats: &serde_json::Value) -> Vec<(String, String, String, Option<Metric>)> {
    let mut metrics: Vec<(String, String, String, Option<Metric>)> = Vec::new();
    if let Some(vram) = stats["vram"].as_array() {
        // Issue #91: bounds-checked — the card renders only when the array
        // has both elements (used, total); a short or empty array omits it,
        // like a null field, instead of panicking on the direct index.
        if let (Some(used), Some(total)) = (vram.first(), vram.get(1)) {
            metrics.push((
                "VRAM".into(),
                format!("{} / {}", gi(used), gi(total)),
                "used / total".into(),
                Some(Metric::VramUsed),
            ));
        }
    }
    if let Some(sys) = stats.get("system") {
        if let Some(rss) = sys["rss"].as_u64() {
            // Issue #12: "used / cap" once the engine reports the
            // host RAM cap, plain RSS before a model loads.
            let (value, sub) = rss_card(rss, stats["ram_cap"].as_u64());
            metrics.push((
                "Process memory".into(),
                value,
                sub,
                Some(Metric::Rss),
            ));
        }
        if let Some(cpu) = sys["cpu_pct"].as_f64() {
            metrics.push((
                "CPU".into(),
                format!("{cpu:.0}%"),
                "engine process".into(),
                Some(Metric::Cpu),
            ));
        }
    }
    // Issue #93: GPU utilization, next to the CPU card — both are hardware
    // utilization readings. The engine samples gpu_util_pct on the vram
    // cadence (after load and after each request, never mid-generation), so
    // the subtitle states the cadence: a value read mid-generation is the
    // previous cadence sample, not a live reading. Per the orchestrator/user
    // ruling on the null-rendering ambiguity (issue #93): the engine always
    // serializes the field (#21 contract) — null when unmeasured (CPU
    // backend, Slot runner, non-Windows, no model), a number when measured.
    // Null is a first-class contract state distinct from missing: a
    // present-but-null field renders the card with the em dash (the
    // value-level dash convention of gi()/format_mean_ms()), keeping the
    // card stable across model load/unload and self-explanatory on CPU-only
    // machines; only a field entirely MISSING from the payload (older
    // engine, #91 missing-field convention) omits the card. No history tag:
    // the issue asks for no sparkline and history.rs has no Metric slot for
    // GPU util.
    if let Some(field) = stats.get("gpu_util_pct") {
        let value = field
            .as_f64()
            .map_or_else(|| "—".to_string(), |util| format!("{util:.0}%"));
        metrics.push((
            "GPU".into(),
            value,
            "sampled after each request".into(),
            None,
        ));
    }
    metrics.push((
        "Context".into(),
        stats["ctx"].as_u64().unwrap_or(0).to_string(),
        "tokens".into(),
        None,
    ));
    metrics.push((
        "Prompt tokens".into(),
        stats["prompt_tokens"].as_u64().unwrap_or(0).to_string(),
        format!("{} cached", stats["cached_tokens"].as_u64().unwrap_or(0)),
        None,
    ));
    metrics.push((
        "Completion tokens".into(),
        stats["completion_tokens"].as_u64().unwrap_or(0).to_string(),
        format!("{} requests", stats["requests"].as_u64().unwrap_or(0)),
        None,
    ));
    if let Some(rate) = stats["live_prefill_tok_s"].as_f64() {
        metrics.push((
            "Live prefill".into(),
            format!("{rate:.0} tok/s"),
            "current generation".into(),
            Some(Metric::PrefillTokS),
        ));
    }
    // Issue #92: the live decode rate, next to the live prefill rate. The
    // engine always serializes live_decode_tok_s (#20: 0.0 while idle), so
    // the card renders whenever the payload carries the field — idle reads
    // "0 tok/s", the same idle rendering as the prefill card; a payload
    // without the field (an older engine) omits the card like any other
    // absent optional.
    if let Some(rate) = stats["live_decode_tok_s"].as_f64() {
        metrics.push((
            "Live decode".into(),
            format!("{rate:.0} tok/s"),
            "current generation".into(),
            Some(Metric::DecodeTokS),
        ));
    }
    // Issue #12: prompt progress (read / total tokens) while a
    // prompt prefills, next to the live prefill rate. Hidden in
    // every other state.
    if stats["state"].as_str() == Some("reading") {
        let (value, sub) = prompt_progress_card(
            stats["live_prompt_read"].as_u64().unwrap_or(0),
            stats["live_prompt"].as_u64().unwrap_or(0),
        );
        metrics.push(("Prompt progress".into(), value, sub, None));
    }
    // Issue #12: busy replies and their live tokens. Always rendered
    // — both read 0 while the engine is idle. No history tag: these
    // are event-driven counters that sit at 0 between requests, so a
    // sparkline would be flat noise rather than a trend.
    let (value, sub) = busy_card(
        stats["busy"].as_u64().unwrap_or(0),
        stats["live_tokens"].as_u64().unwrap_or(0),
    );
    metrics.push(("Busy replies".into(), value, sub, None));
    if let Some(kv) = stats["kv_host_bytes"].as_u64() {
        metrics.push((
            "KV in host RAM".into(),
            gi(&serde_json::json!(kv)),
            "offloaded cache".into(),
            None,
        ));
    }
    // Issue #12: block-cache hits/misses with the hit rate, next to
    // the KV-host-bytes card. Hidden while kv_cache is null (offload
    // off or the cache has not run yet).
    if let Some(kv) = stats["kv_cache"].as_array() {
        let (value, sub) = kv_cache_card(
            kv.first().and_then(|v| v.as_u64()).unwrap_or(0),
            kv.get(1).and_then(|v| v.as_u64()).unwrap_or(0),
        );
        metrics.push(("KV block cache".into(), value, sub, None));
    }
    if let Some(e) = stats["experts"].as_array() {
        // Issue #91: same bounds check as vram — hits / misses both present.
        if let (Some(hits), Some(misses)) = (e.first(), e.get(1)) {
            metrics.push((
                "Expert cache".into(),
                format!("{} / {}", hits, misses),
                "hits / misses".into(),
                None,
            ));
        }
    }
    if let Some(d) = stats["drafts"].as_array() {
        // Issue #91: same bounds check as vram — tried / accepted both present.
        if let (Some(tried), Some(accepted)) = (d.first(), d.get(1)) {
            metrics.push((
                "Speculative drafts".into(),
                format!("{} / {}", tried, accepted),
                "tried / accepted".into(),
                None,
            ));
        }
    }
    metrics
}

/// One slot's structured reading for the Monitor slots card (issue #14),
/// parsed from a `GET /slots` record (`SlotSnapshot` in `src/serve.rs`).
#[derive(Debug, Clone, PartialEq)]
struct SlotRow {
    id: u64,
    busy: bool,
    n_ctx: u64,
    n_ctx_processed: u64,
    n_cache_tokens: u64,
    n_evaluated_tokens: u64,
}

impl SlotRow {
    fn from_json(v: &serde_json::Value) -> SlotRow {
        SlotRow {
            id: v["id"].as_u64().unwrap_or(0),
            busy: v["is_processing"].as_bool().unwrap_or(false),
            n_ctx: v["n_ctx"].as_u64().unwrap_or(0),
            n_ctx_processed: v["n_ctx_processed"].as_u64().unwrap_or(0),
            n_cache_tokens: v["n_cache_tokens"].as_u64().unwrap_or(0),
            n_evaluated_tokens: v["n_evaluated_tokens"].as_u64().unwrap_or(0),
        }
    }

    /// Context progress bar fill, 0.0-1.0 (issue #14).
    fn context_ratio(&self) -> f64 {
        slot_context_ratio(self.n_ctx_processed, self.n_ctx)
    }
}

/// Issue #22: the text content of one Monitor slot row — title, busy/idle
/// state label, and the context / cache / evaluated count strings. Extracted
/// verbatim from slot_row_view (behavior-preserving refactor for testability;
/// the strings are unchanged) so the row formatting is unit-testable without
/// building reactor Views. Pure, unit-tested.
struct SlotRowText {
    title: String,
    state: &'static str,
    ctx: String,
    cache: String,
    eval: String,
}

fn slot_row_text(row: &SlotRow) -> SlotRowText {
    SlotRowText {
        title: format!("slot {}", row.id),
        state: if row.busy { "busy" } else { "idle" },
        ctx: format!("{}/{} ctx", row.n_ctx_processed, row.n_ctx),
        cache: format!("cache {}", row.n_cache_tokens),
        eval: format!("eval {}", row.n_evaluated_tokens),
    }
}

/// Why the slots card shows an empty state instead of rows (issue #14). 503
/// ("no model loaded") and 501 ("slot state not available for this backend")
/// are HTTP answers from a reachable engine — expected empty states, not
/// outages — while a transport failure is the unreachable alarm (issue #15).
#[derive(Debug, Clone, PartialEq)]
enum SlotsEmptyState {
    /// The engine did not answer at all.
    Unreachable,
    /// HTTP 503: no model is loaded.
    NoModelLoaded,
    /// HTTP 501: the backend exposes no slot state.
    NotAvailable,
    /// Any other HTTP error answer: the endpoint's own message.
    HttpMessage(String),
    /// No poll has answered yet.
    Waiting,
}

/// Classify the slots card's empty state from the poll health (issue #14).
/// A transport failure takes priority over any earlier HTTP answer, matching
/// the warning banner's framing (issue #15).
fn slots_empty_state(health: &PollHealth) -> SlotsEmptyState {
    if health.unreachable > 0 {
        return SlotsEmptyState::Unreachable;
    }
    match &health.last_http {
        Some((503, _)) => SlotsEmptyState::NoModelLoaded,
        Some((501, _)) => SlotsEmptyState::NotAvailable,
        Some((_, message)) => SlotsEmptyState::HttpMessage(message.clone()),
        None => SlotsEmptyState::Waiting,
    }
}

/// The explanatory line the slots card shows for an empty state (issue #14).
fn slots_empty_message(state: &SlotsEmptyState) -> String {
    match state {
        SlotsEmptyState::Unreachable => "no slot data — the slots poll is failing".into(),
        SlotsEmptyState::NoModelLoaded => "no model loaded — load a model to see slot state".into(),
        SlotsEmptyState::NotAvailable => "slot state not available for this backend".into(),
        SlotsEmptyState::HttpMessage(message) => message.clone(),
        SlotsEmptyState::Waiting => "waiting for the first slots poll…".into(),
    }
}

/// Issue #90: how many of the newest log lines the drawer renders.
const LOG_TAIL: usize = 18;

/// Issue #90: the slice of log lines the drawer renders — the newest `cap`
/// lines (all of them when fewer have arrived). Pure, unit-tested.
fn log_tail(lines: &[String], cap: usize) -> &[String] {
    if lines.len() > cap {
        &lines[lines.len() - cap..]
    } else {
        lines
    }
}

/// Issue #90: whether a log line reads as an error — rendered bold in the
/// drawer. DECISION (documented for QA): case-insensitive match on the common
/// error markers anywhere in the line ("error", "fatal", "panic"); the
/// engine's lines are timestamped, so the marker is rarely at offset 0.
/// Pure, unit-tested.
fn log_line_is_error(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("error") || lower.contains("fatal") || lower.contains("panic")
}

/// Issue #90: the drawer body's placeholder when there are no lines to
/// render — None when lines exist. Distinguishes "engine not running" from
/// "running but silent yet". Pure, unit-tested.
fn log_placeholder(engine_running: bool, line_count: usize) -> Option<&'static str> {
    if line_count > 0 {
        None
    } else if engine_running {
        Some("engine running — no output yet")
    } else {
        Some("engine not running — restart it to see its log")
    }
}

/// One structured slot row for the Monitor slots card (issue #14): busy/idle
/// dot and label, a context progress bar filling proportionally to
/// `n_ctx_processed / n_ctx`, and the cache / evaluated token counts.
fn slot_row_view(row: &SlotRow) -> View {
    const TRACK_WIDTH: f64 = 160.0;
    const BAR_HEIGHT: f64 = 6.0;
    // Issue #22: the row's text content comes from slot_row_text (extracted
    // verbatim for unit-testability; the strings are unchanged).
    let text = slot_row_text(row);
    let (dot_color, state_ink, fill_color) = if row.busy {
        (theme::ACCENT, theme::ACCENT_TEXT, theme::ACCENT)
    } else {
        (theme::INK_MUTED, theme::INK_MUTED, theme::INK_MUTED)
    };
    let bar = View::from(
        Border::new()
            .width(TRACK_WIDTH)
            .height(BAR_HEIGHT)
            .corner_radius(CornerRadius::uniform(BAR_HEIGHT / 2.0))
            .background(theme::SURFACE_2)
            .vertical_alignment(VerticalAlignment::Center)
            .content(View::from(
                Border::new()
                    .width(TRACK_WIDTH * row.context_ratio())
                    .height(BAR_HEIGHT)
                    .corner_radius(CornerRadius::uniform(BAR_HEIGHT / 2.0))
                    .background(fill_color)
                    .horizontal_alignment(HorizontalAlignment::Left),
            )),
    );
    hrow(
        10.0,
        vec![
            theme::dot(dot_color, 8.0),
            theme::text(text.title, theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
            theme::text(text.state, theme::FS_CAPTION, state_ink, FontWeight::MEDIUM),
            bar,
            theme::text(text.ctx, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::NORMAL),
            theme::text(text.cache, theme::FS_CAPTION, theme::INK_MUTED, FontWeight::NORMAL),
            theme::text(text.eval, theme::FS_CAPTION, theme::INK_MUTED, FontWeight::NORMAL),
        ],
    )
}

/// Human age of a reading for the warning banner: "just now", "12s ago",
/// "3m 40s ago", "2h 5m ago".
fn format_age(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 5 {
        "just now".into()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m {}s ago", secs / 60, secs % 60)
    } else {
        format!("{}h {}m ago", secs / 3600, (secs % 3600) / 60)
    }
}

/// Engine uptime as h:mm:ss for the Monitor engine card (issue #11): hours
/// are not zero-padded, minutes and seconds are. Pure, unit-tested below.
fn format_uptime(secs: u64) -> String {
    format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// Unix seconds now — the "now" side of [`relative_time`] (issue #54).
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Relative "last active" stamp for a sidebar chat row (issue #54): "just
/// now", "5m ago", "2h ago", "yesterday", "3d ago", then the UTC date. Pure
/// and unit-tested below; `at` and `now` are unix seconds. A future `at`
/// (clock skew) reads as "just now".
fn relative_time(at: u64, now: u64) -> String {
    let secs = now.saturating_sub(at);
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 172_800 {
        "yesterday".into()
    } else if secs < 604_800 {
        format!("{}d ago", secs / 86_400)
    } else {
        format_date_utc(at)
    }
}

/// `YYYY-MM-DD` (UTC) for unix seconds — the date fallback of
/// [`relative_time`]. Civil-from-days algorithm (Howard Hinnant), so no date
/// crate is needed.
fn format_date_utc(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Most-recent-first ordering for the sidebar chat list (issue #54). The
/// server already answers `GET /api/chats` newest first (src/chats.rs);
/// sorting again client-side is a safe no-op that also covers any other list
/// source. Stable: rows with equal `at` keep their incoming order.
fn sort_by_recency(list: &mut [SessionSummary]) {
    list.sort_by(|a, b| b.at.cmp(&a.at));
}

/// Issue #64: the rename title rule — trimmed and non-empty; the trimmed
/// form is what gets saved. Pure, unit-tested below.
fn validate_rename_title(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err("title cannot be empty")
    } else {
        Ok(trimmed.to_string())
    }
}

/// Issue #64: whether a rename must be refused — a generation is running in
/// that very session. Mirrors the New chat guard (`Msg::NewSession`), but
/// per session: a generation only ever runs in the open chat, so renaming a
/// *different* chat mid-generation is allowed. Pure, unit-tested below.
fn rename_refused(generating: bool, current_id: Option<&str>, target_id: &str) -> bool {
    generating && current_id == Some(target_id)
}

/// Issue #64: a copy of `session` under a new title. `at` and `nodes` are
/// preserved — decision: a rename is not new activity, so #54's recency
/// order is undisturbed. Pure, unit-tested below.
fn retitled(session: &Session, title: &str) -> Session {
    let mut renamed = session.clone();
    renamed.title = title.to_string();
    renamed
}

/// Issue #64: apply a rename to the open session in memory — this is what
/// updates the header title immediately. Returns the previous title when
/// the id matched. Pure, unit-tested below.
fn rename_current(current: &mut Option<Session>, id: &str, title: &str) -> Option<String> {
    let session = current.as_mut()?;
    if session.id != id {
        return None;
    }
    Some(std::mem::replace(&mut session.title, title.to_string()))
}

/// Issue #64: apply a rename to a sidebar list entry, keyed by id rather
/// than position, so a refresh or #54's recency re-sort cannot redirect the
/// edit to another row. Returns the previous title when found. Pure,
/// unit-tested below.
fn rename_in_list(list: &mut [SessionSummary], id: &str, title: &str) -> Option<String> {
    let entry = list.iter_mut().find(|s| s.id == id)?;
    Some(std::mem::replace(&mut entry.title, title.to_string()))
}

/// Issue #9: whether a sidebar session row reveals its delete button —
/// while the pointer is over the row (hover-reveal, Basalt parity) and
/// always on the current (open) chat's row, so the action stays reachable
/// without a pointer (keyboard) and even if hover events were ever lost.
/// Pure, unit-tested below.
fn delete_revealed(hovered: Option<&str>, current: bool, id: &str) -> bool {
    current || hovered == Some(id)
}

/// Issue #9: clear the hovered-row id on pointer leave, but only when the
/// leave matches the row currently hovered — pointer callbacks are queued,
/// so a leave for row A delivered after row B's enter must not clear B's
/// hover. Pure, unit-tested below.
fn clear_hover_if_matching(hovered: &mut Option<String>, id: &str) {
    if hovered.as_deref() == Some(id) {
        *hovered = None;
    }
}

/// Issue #18: one row of the Monitor "Per-chat totals" card — a listed chat
/// and the accumulated stats its chat JSON carries (`None` when the chat
/// has no recorded replies yet; the card renders zeros and dash means
/// then, so old chats without the additive `stats` key display gracefully).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatTotal {
    id: String,
    title: String,
    stats: Option<ChatStats>,
}

/// Issue #18: one decimal for a mean millisecond value, or a dash when no
/// reply is counted yet (the mean helpers return `None` then — their
/// divide-by-zero guard).
fn format_mean_ms(mean: Option<f64>) -> String {
    mean.map_or_else(|| "—".to_string(), |v| format!("{v:.1}"))
}

/// One row of the Monitor "Recent requests" table (issue #13), parsed from
/// `Stats.recent` — the engine's `Last` (src/serve.rs): `at` (unix seconds),
/// `model`, `system_tokens`, `cached_tokens`, `prompt_tokens`,
/// `completion_tokens`, `prefill_ms`, `decode_ms` (f64), `finish`.
#[derive(Clone, Debug, PartialEq)]
struct RecentRow {
    at: u64,
    model: String,
    prompt_tokens: u64,
    cached_tokens: u64,
    completion_tokens: u64,
    prefill_ms: f64,
    decode_ms: f64,
    finish: String,
}

/// How many recent requests the Monitor table shows before the "show all"
/// toggle (issue #13).
const RECENT_CAP: usize = 15;

/// `HH:MM:SS` (UTC) for unix seconds — the time column of the recent
/// requests table (issue #13). UTC, like [`format_date_utc`]: the time of
/// day is simply the seconds within the day, so no date crate is needed.
fn format_clock_utc(secs: u64) -> String {
    let s = secs % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Implied decode rate of one answered request (issue #13): completion
/// tokens over the decode window, in tokens/second. `None` when the decode
/// window is missing or zero — the rate is undefined then and the table
/// shows a dash.
fn decode_tok_s(completion_tokens: u64, decode_ms: f64) -> Option<f64> {
    (decode_ms > 0.0).then(|| completion_tokens as f64 * 1000.0 / decode_ms)
}

/// Parse and order the `recent` array of a `GET /api/stats` answer for the
/// Monitor table (issue #13). The engine publishes oldest first; the table
/// shows newest first. The ordering is a total order — `at` descending, ties
/// (same-second requests) broken by arrival order, latest first — so an
/// identical payload always renders in an identical order and the 500 ms
/// poll never reshuffles existing rows.
fn recent_rows(stats: &serde_json::Value) -> Vec<RecentRow> {
    let mut rows: Vec<RecentRow> = stats["recent"].as_array().map_or_else(Vec::new, |list| {
        list.iter()
            .rev() // newest first; also the tiebreak order for equal `at`
            .map(|v| RecentRow {
                at: v["at"].as_u64().unwrap_or(0),
                model: v["model"].as_str().unwrap_or("").to_string(),
                prompt_tokens: v["prompt_tokens"].as_u64().unwrap_or(0),
                cached_tokens: v["cached_tokens"].as_u64().unwrap_or(0),
                completion_tokens: v["completion_tokens"].as_u64().unwrap_or(0),
                prefill_ms: v["prefill_ms"].as_f64().unwrap_or(0.0),
                decode_ms: v["decode_ms"].as_f64().unwrap_or(0.0),
                finish: v["finish"].as_str().unwrap_or("").to_string(),
            })
            .collect()
    });
    // Stable sort: equal `at` keeps the reversed (newest-first) arrival order.
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    rows
}

/// The rows of the recent-requests table to display (issue #13): the latest
/// [`RECENT_CAP`] unless the user toggled "show all".
fn cap_recent(rows: &[RecentRow], show_all: bool) -> &[RecentRow] {
    if show_all || rows.len() <= RECENT_CAP {
        rows
    } else {
        &rows[..RECENT_CAP]
    }
}

/// Display name and shard count for a model id, mirroring the engine's
/// `shard_parts` (src/serve.rs): a trailing `-NNNNN-of-NNNNN` shard suffix and
/// the `.gguf` extension are stripped; any other id is shown unchanged. The
/// raw id stays the load key and picker value — only the display changes
/// (issue #37). When the engine exposes a name field, prefer it and keep this
/// derivation as the fallback.
fn display_name(id: &str) -> (String, u32) {
    let digits = |s: &str| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit());
    let shard = id.strip_suffix(".gguf").and_then(|head| {
        let (head, total) = head.rsplit_once("-of-")?;
        let (stem, i) = head.rsplit_once('-')?;
        if !digits(i) || !digits(total) {
            return None;
        }
        let total = total.parse::<u32>().ok()?;
        (total > 0).then(|| (stem, total))
    });
    match shard {
        Some((stem, total)) => (stem.to_string(), total),
        None => match id.strip_suffix(".gguf") {
            // Single-file GGUF (or a malformed shard suffix): just the filename.
            Some(head) => (head.to_string(), 1),
            // Non-GGUF ids are shown unchanged.
            None => (id.to_string(), 1),
        },
    }
}

/// Issue #108 (epic #103 child 4/5, user point 7): the model label surfaced
/// in the composer — the loaded model's display name, or "No model loaded"
/// when nothing is resident. Same residency rule as the header status pill
/// (issue #40): an asleep (unloaded) model is not labeled as loaded.
fn composer_model_label(loaded_id: Option<&str>) -> String {
    match loaded_id {
        Some(id) => display_name(id).0,
        None => "No model loaded".to_string(),
    }
}

/// Issue #108 (user point 7) treatment choice, documented per the
/// orchestrator default (comment 1921): the input placeholder carries the
/// model label — "Message <model>…" while a model is loaded, otherwise the
/// app name with an explicit no-model hint. The persistent model title on
/// the control row (point 10) shows the same label, so the hint disappearing
/// once text is typed costs nothing.
fn composer_placeholder(loaded_id: Option<&str>) -> String {
    match loaded_id {
        Some(id) => format!("Message {}…", display_name(id).0),
        None => "Message RustingStrata… (no model loaded)".to_string(),
    }
}

/// Pixel tolerance for at-bottom detection and offset-change classification.
const SCROLL_EPS: f64 = 2.0;

/// Whether the transcript is scrolled to (within [`SCROLL_EPS`] of) the
/// bottom; a transcript shorter than the viewport counts as at-bottom.
fn at_bottom(m: &ScrollViewMetrics) -> bool {
    m.extent_height <= m.viewport_height + SCROLL_EPS
        || m.vertical_offset + m.viewport_height >= m.extent_height - SCROLL_EPS
}

/// The vertical offset that shows the end of the transcript. WinUI clamps
/// scroll requests to the scrollable range, so this is exact while the
/// metrics are fresh.
fn bottom_offset(m: &ScrollViewMetrics) -> f64 {
    (m.extent_height - m.viewport_height).max(0.0)
}

/// Follow state machine for the transcript auto-scroll (issue #53). Pure:
/// fed with observed scroll metrics, it decides whether the view should
/// scroll to the bottom. Unit-tested below.
///
/// The one ambiguity — an offset change can come from the user or from our
/// own programmatic scroll — is resolved by direction: programmatic scrolls
/// only ever target the bottom, so they never move the offset up. An upward
/// offset change with a stable or growing extent is therefore the user
/// scrolling up, and pins the view; reaching the bottom (however we got
/// there) resumes following.
struct FollowState {
    /// Whether new content should pull the view to the bottom.
    following: bool,
    last_offset: f64,
    last_extent: f64,
    /// Whether any metrics have been observed since the last [`FollowState::reset`].
    seen: bool,
}

impl FollowState {
    fn new() -> Self {
        Self {
            following: true,
            last_offset: 0.0,
            last_extent: 0.0,
            seen: false,
        }
    }

    /// Session open, new session, send, or returning to the chat page: follow
    /// again and treat the next metrics as a fresh baseline (the view may
    /// have been re-bound to a new native element, which starts at offset 0).
    fn reset(&mut self) {
        self.following = true;
        self.seen = false;
    }

    /// Record fresh metrics; returns true when the view should scroll to the
    /// bottom now: content grew (or the first measurement arrived) while
    /// following and the view is not already at the bottom.
    fn on_metrics(&mut self, m: &ScrollViewMetrics) -> bool {
        let first = !self.seen;
        let scrolled_up = self.seen && m.vertical_offset < self.last_offset - SCROLL_EPS;
        let extent_grew = m.extent_height > self.last_extent + SCROLL_EPS;
        // A shrinking extent clamps the offset down on its own (session
        // switch, cleared transcript); that is not the user scrolling up.
        let extent_shrank = m.extent_height < self.last_extent - SCROLL_EPS;
        if scrolled_up && !extent_shrank {
            self.following = false;
        }
        if at_bottom(m) {
            self.following = true;
        }
        self.last_offset = m.vertical_offset;
        self.last_extent = m.extent_height;
        self.seen = true;
        self.following && !at_bottom(m) && (extent_grew || first)
    }
}

/// Shared transcript scroll state, written by the metrics observation
/// callback and read by the poll tick (the same `Rc<RefCell<..>>` pattern as
/// [`Preview`]).
struct ScrollShared {
    follow: FollowState,
    /// Latest observed metrics; `None` until the view is bound and measured.
    metrics: Option<ScrollViewMetrics>,
    /// Scroll to the bottom at the next opportunity even when the extent does
    /// not change (session opened, message sent, chat page re-shown). Cleared
    /// once the view is observed at the bottom; retried by
    /// [`TranscriptScroll::poll`] while a scroll request is refused (the
    /// native control ignores scrolls before its template is applied).
    force_bottom: bool,
}

/// Issue #53: transcript auto-scroll. reactor 0.101's `ScrollViewer` exposes
/// no programmatic scroll API (only scrollbar visibility), so the transcript
/// uses the newer `ScrollView` control, whose [`ElementRef`] offers
/// `observe_view` (offset/viewport/extent metrics on every view, extent and
/// size change) and `request_scroll_to` (WinUI clamps to the scrollable
/// range; `animate = false` scrolls instantly).
///
/// While the user is at the bottom the view follows new content; scrolling up
/// mid-stream pins it until the user returns to the bottom. Opening a session
/// (or sending a message) forces a scroll to the most recent content.
struct TranscriptScroll {
    element_ref: ElementRef<ScrollView>,
    shared: Rc<RefCell<ScrollShared>>,
    /// Keeps the metrics observation alive; dropping it revokes the observation.
    _observation: ElementObservation,
}

impl TranscriptScroll {
    fn new() -> Self {
        let element_ref = ElementRef::new();
        let shared = Rc::new(RefCell::new(ScrollShared {
            follow: FollowState::new(),
            metrics: None,
            // Land at the bottom on the first show of a long transcript.
            force_bottom: true,
        }));
        let observed = Rc::clone(&shared);
        let scroller = element_ref.clone();
        let observation = element_ref.observe_view(move |m| {
            let target = {
                let mut s = observed.borrow_mut();
                s.metrics = Some(m);
                let follow_want = s.follow.on_metrics(&m);
                if at_bottom(&m) {
                    s.force_bottom = false;
                }
                let want = follow_want || s.force_bottom;
                (want && !at_bottom(&m)).then(|| bottom_offset(&m))
            };
            if let Some(target) = target {
                request_scroll_to_bottom(&scroller, &observed, target);
            }
        });
        Self {
            element_ref,
            shared,
            _observation: observation,
        }
    }

    /// Attach to the transcript view (`ScrollView::new().element_ref(..)`).
    fn element_ref(&self) -> &ElementRef<ScrollView> {
        &self.element_ref
    }

    /// Follow again and pull to the bottom at the next opportunity (session
    /// open, new session, send, returning to the chat page).
    fn reset(&self) {
        let mut s = self.shared.borrow_mut();
        s.follow.reset();
        s.force_bottom = true;
    }

    /// Poll-tick driver: retry a pending force-bottom scroll. The metrics
    /// callback handles extent growth on its own; this covers scroll requests
    /// the native control refused (template not yet applied) and force-bottom
    /// requests whose extent never changes.
    fn poll(&self) {
        let target = {
            let s = self.shared.borrow();
            if !s.force_bottom {
                None
            } else {
                s.metrics.filter(|m| !at_bottom(m)).map(|m| bottom_offset(&m))
            }
        };
        if let Some(target) = target {
            request_scroll_to_bottom(&self.element_ref, &self.shared, target);
        }
    }
}

/// Enqueue an instant scroll to `target`; a completed scroll that reaches the
/// bottom clears the force-bottom flag (a scroll that lands short — the
/// extent grew mid-request — leaves it set so the next opportunity retries).
fn request_scroll_to_bottom(
    element_ref: &ElementRef<ScrollView>,
    shared: &Rc<RefCell<ScrollShared>>,
    target: f64,
) {
    let observed = Rc::clone(shared);
    // False when the ref is not bound to a rendered element yet; the
    // force-bottom flag stays set and the poll tick retries.
    let _enqueued = element_ref.request_scroll_to(0.0, target, false, move |result| {
        if let Ok(m) = result {
            if at_bottom(&m) {
                // try_borrow: a completion can fire synchronously when the
                // imperative queue is full; never panic over a flag clear.
                if let Ok(mut s) = observed.try_borrow_mut() {
                    s.force_bottom = false;
                }
            }
        }
    });
}

impl Component for Root {
    type Input = ();
    type Message = Msg;

    fn create(_input: &(), context: &ComponentContext<Self>) -> Self {
        let settings = crate::settings::Settings::load();
        start_engine(context, settings.clone());
        let page = match std::env::var("STRATA_UI_PAGE").as_deref() {
            Ok("models") | Ok("Models") => Page::Models,
            Ok("monitor") | Ok("Monitor") => Page::Monitor,
            Ok("settings") | Ok("Settings") => Page::Settings,
            _ => Page::Chat,
        };
        Self {
            page,
            engine: None,
            status: "starting the engine…".into(),
            error: None,
            models: Vec::new(),
            engine_models_dir: settings.models_dir.clone(),
            last_saved: settings.clone(),
            models_dir_from_engine: false,
            settings,
            selected: 0,
            loading: false,
            unloading: false,
            messages: Vec::new(),
            composer: String::new(),
            generating: false,
            waiting: false,
            gen_sent_at: None,
            gen_first_token_at: None,
            gen_stream_chars: 0,
            pending_enter_shift: None,
            bus: new_bus(),
            generation: None,
            stats: None,
            slots: None,
            poll_timer: None,
            last_stats: Instant::now(),
            stats_health: PollHealth::default(),
            slots_health: PollHealth::default(),
            history: History::new(HISTORY_CAPACITY),
            paused: false,
            poll_epoch: 0,
            engine_starting: true,
            selftest: u8::from(std::env::var("STRATA_UI_SELFTEST").is_ok()),
            sessions: Vec::new(),
            chat_totals: Vec::new(),
            session_selected: 0,
            current_session: None,
            session_filter: String::new(),
            search_open: false,
            sidebar_open: true,
            recent_show_all: false,
            dialog: None,
            delete_target: None,
            renaming: None,
            hovered_session: None,
            rename_text: String::new(),
            rename_error: None,
            preview: Preview::new(Rc::new(|s: String| log_event(&s))),
            preview_title: String::new(),
            preview_html: String::new(),
            preview_opened_at: None,
            preview_notice_shown: false,
            preset: 0,
            transcript_scroll: TranscriptScroll::new(),
            engine_log: Vec::new(),
            log_drawer_open: false,
            log_scroll: TranscriptScroll::new(),
            composer_focus: ElementRef::new(),
        }
    }

    fn update(&mut self, message: Msg, context: &ComponentContext<Self>) {
        if !matches!(
            message,
            Msg::Poll
                | Msg::Composer(_)
                | Msg::Stats(..)
                | Msg::Slots(..)
                | Msg::SessionFilter(_)
                | Msg::EngineLog(..)
        ) {
            log_event(&describe(&message));
        }
        match message {
            Msg::EngineReady(engine) => {
                self.status = format!("engine listening on http://{}", engine.addr());
                self.engine = Some(Arc::clone(&engine));
                self.engine_starting = false;
                self.refresh_models(context, engine.clone());
                self.refresh_sessions(context, engine);
                // Issue #61 (QA round 1, Finding 1): heal saves that failed
                // while the engine was down — above all the error-time save
                // after a mid-stream kill.
                if heal_save_on_engine_ready(
                    self.current_session.is_some(),
                    self.messages.len(),
                    self.generating,
                ) {
                    self.save_current_session(context);
                }
                self.poll_timer = Some(context.set_local_timeout(POLL_INTERVAL, || Msg::Poll));
            }
            Msg::EngineFailed(e) => {
                self.status = "engine failed to start".into();
                self.engine_starting = false;
                self.error = Some(e);
            }
            Msg::Models(models, dir) => {
                if apply_engine_models_dir(
                    &mut self.settings.models_dir,
                    &mut self.engine_models_dir,
                    &dir,
                ) {
                    // The engine response moved a clean form field (issue #24):
                    // not a user edit, so the badge must not light up for it
                    // (issue #27, criterion 5).
                    self.models_dir_from_engine = true;
                }
                self.selected = models.iter().position(|m| m.resident()).unwrap_or(0);
                self.models = models;
                if self.models.is_empty() {
                    self.status = format!("no models in {}", self.engine_models_dir);
                } else if self.selftest == 1 {
                    self.selftest = 2;
                    log_event("selftest: requesting model load");
                    self.load_model_at(0, context);
                }
            }
            Msg::ModelsFailed(e) => self.error = Some(e),
            Msg::RefreshModels => {
                if let Some(engine) = self.engine.clone() {
                    self.refresh_models(context, engine);
                }
            }
            Msg::PickModel(i) => {
                if let Some(i) = i {
                    self.selected = i;
                }
            }
            Msg::LoadModelAt(i) => self.load_model_at(i, context),
            Msg::AskUnloadModel => {
                // Issue #40: only offer the confirmation when a model is loaded
                // and nothing else is in flight (the button is disabled then too).
                if self.loaded_model().is_some() && unload_enabled(self.loading, self.generating, self.unloading) {
                    self.dialog = Some(Dialog::UnloadModel);
                }
            }
            Msg::Unloaded(result) => {
                self.unloading = false;
                match result {
                    Ok(()) => {
                        self.status = "model unloaded".into();
                        // Same post-load refresh pattern: the row returns to a
                        // Load button and the header to "No model loaded".
                        if let Some(engine) = self.engine.clone() {
                            self.refresh_models(context, engine);
                        }
                    }
                    Err(e) => {
                        // Surface the engine's message inline; no refresh, so
                        // the row keeps its loaded state.
                        self.status = "unload failed".into();
                        self.error = Some(e);
                    }
                }
            }
            Msg::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(()) => {
                        self.status = "model loaded".into();
                        if let Some(engine) = self.engine.clone() {
                            self.refresh_models(context, engine);
                        }
                        if self.selftest == 2 {
                            self.selftest = 3;
                            log_event("selftest: sending chat message");
                            self.composer = "Reply with a tiny HTML page in a fenced html code block; the page must display the text: strata self-test ok".into();
                            self.send(context);
                        }
                    }
                    Err(e) => {
                        self.status = "load failed".into();
                        self.error = Some(e);
                    }
                }
            }
            Msg::Composer(text) => self.composer = text,
            Msg::ComposerEnterDown(shift) => self.pending_enter_shift = Some(shift),
            Msg::ComposerEnterUp(shift_at_release) => {
                // Issue #52: Enter sends, Shift+Enter keeps the newline it
                // inserted. The newline is already in `self.composer` (the
                // TextChanged message precedes this one in the queue), so a
                // plain Enter first drops that one trailing line break and
                // then sends through the same path as the Send button.
                let shift = self.pending_enter_shift.take().unwrap_or(shift_at_release);
                if !shift {
                    strip_trailing_line_break(&mut self.composer);
                }
                if enter_sends(&self.composer, self.generating, shift) {
                    self.send(context);
                }
            }
            Msg::Suggestion(i) => {
                // Issue #66: prefill only — the user reviews the prompt and
                // sends with Enter or the Send button. The click itself
                // focuses the card button, so keyboard focus is explicitly
                // returned to the composer; reactor 0.101's
                // `ElementRef::request_focus` enqueues a native
                // `Focus(FocusState::Programmatic)` on the published TextBox
                // (a no-op returning false when the composer is not currently
                // published — e.g. another page is showing).
                //
                // Known limitation (QA round 1, explicitly accepted): WinUI
                // resets the caret to offset 0 when Text is set
                // programmatically, and reactor 0.101 exposes no
                // caret/selection API (TextBox declares no selection methods
                // and ElementRef has no TextBox specialization), so the caret
                // cannot be moved to the end of the prefill. Users who want
                // to append text click at the end first (or press Ctrl+End);
                // the expected flow is review + Enter, which works regardless
                // of caret position.
                if let Some(prefill) = suggestion_prefill(i) {
                    self.composer = prefill.to_string();
                    let _ = self.composer_focus.request_focus();
                }
            }
            Msg::Send => self.send(context),
            Msg::Stop => {
                if let Some(g) = &self.generation {
                    g.stop();
                }
            }
            Msg::Retry(i) => self.retry(i, context),
            Msg::Regenerate(i) => self.regenerate(i, context),
            Msg::Poll => self.poll(context),
            Msg::Stats(epoch, result) => {
                if epoch != self.poll_epoch {
                    return; // in-flight answer from a previous engine
                }
                match result {
                    Ok(v) => {
                        // Issue #17: record the arrival in the metrics history
                        // ring buffer before the payload moves into state.
                        // Sampling on arrival (not on a fixed schedule) is what
                        // makes the #16 pause freeze the sparklines with no
                        // special case; a model change clears the buffer inside
                        // History::push.
                        let model = v["model"].as_str().unwrap_or("").to_string();
                        let sample = Sample::from_stats(&v, history::now_ms());
                        self.stats = Some(v);
                        self.stats_health.record_ok(Instant::now());
                        if self.history.push(sample, &model) {
                            log_event("metrics history cleared: model change");
                        }
                    }
                    Err(PollError::Unreachable(e)) => {
                        self.stats_health.record_unreachable();
                        log_event(&format!(
                            "stats poll unreachable ({} consecutive): {e}",
                            self.stats_health.unreachable
                        ));
                    }
                    Err(PollError::Http { status, message }) => {
                        self.stats_health.record_http(status, message.clone());
                        log_event(&format!("stats poll answered HTTP {status}: {message}"));
                    }
                }
            }
            Msg::Slots(epoch, result) => {
                if epoch != self.poll_epoch {
                    return; // in-flight answer from a previous engine
                }
                match result {
                    Ok(v) => {
                        self.slots = Some(v);
                        self.slots_health.record_ok(Instant::now());
                    }
                    Err(PollError::Unreachable(e)) => {
                        self.slots_health.record_unreachable();
                        log_event(&format!(
                            "slots poll unreachable ({} consecutive): {e}",
                            self.slots_health.unreachable
                        ));
                    }
                    Err(PollError::Http { status, message }) => {
                        self.slots_health.record_http(status, message.clone());
                        log_event(&format!("slots poll answered HTTP {status}: {message}"));
                    }
                }
            },
            Msg::DismissError => self.error = None,
            Msg::SetPage(page) => {
                // Issue #53: returning to the chat page re-creates the
                // transcript view (a fresh native element starts at offset
                // 0); follow again and land at the bottom, not the top.
                if page == Page::Chat && self.page != Page::Chat {
                    self.transcript_scroll.reset();
                }
                self.page = page;
                // Issue #18: opening the Monitor page re-reads the per-chat
                // totals, so the card is fresh even if no list refresh
                // happened since the last reply.
                if page == Page::Monitor {
                    if let Some(engine) = self.engine.clone() {
                        self.refresh_chat_totals(context, engine);
                    }
                }
            }
            Msg::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Msg::ToggleRecentAll => self.recent_show_all = !self.recent_show_all,
            Msg::SetMonitorCadence(_) => {
                // Issue #16: through the same form path as typing, then
                // persisted immediately via the existing save machinery. The
                // snapshot written is last_saved with only the cadence field
                // updated, so the user's other unsaved form edits stay
                // unsaved (the #27 badge keeps comparing them) and the
                // engine-adopted models_dir provenance flag is untouched
                // (issue #24).
                if apply_form_msg(&mut self.settings, &message) {
                    let mut snapshot = self.last_saved.clone();
                    snapshot.monitor_cadence_ms = self.settings.monitor_cadence_ms;
                    context.spawn_background(move |_| {
                        Msg::MonitorCadenceSaved(snapshot.save().map(|_| snapshot))
                    });
                }
            }
            Msg::MonitorCadenceSaved(result) => match result {
                // Re-sync the badge snapshot with what the auto-save wrote;
                // a failed save leaves it untouched, so the badge lights up
                // for the unpersisted cadence (issue #27, criterion 3).
                Ok(saved) => self.last_saved = saved,
                Err(e) => self.error = Some(format!("saving monitor cadence: {e}")),
            },
            Msg::TogglePollPause => {
                // Issue #16: runtime-only toggle. While paused no polls spawn
                // and last_stats keeps aging, so the first tick after resume
                // polls at once; in-flight poll answers still land and are
                // recorded normally.
                self.paused = !self.paused;
            }
            Msg::ToggleLogDrawer => {
                // Issue #90: plain show/hide (the slide animation is the #77
                // spike). Opening re-follows the bottom (#53 pattern) so the
                // newest lines are visible at once; the state is runtime-only
                // and starts closed.
                self.log_drawer_open = !self.log_drawer_open;
                if self.log_drawer_open {
                    self.log_scroll.reset();
                }
            }
            Msg::EngineLog(epoch, lines) => {
                // Issue #90: the 100 ms tick's log snapshot. Epoch-tagged like
                // Stats/Slots so an in-flight snapshot from a previous engine
                // is dropped; unchanged snapshots are not re-stored.
                if epoch != self.poll_epoch {
                    return;
                }
                if lines != self.engine_log {
                    // One countable line per change in $STRATA_UI_LOG (the
                    // poll-spawn pattern), so live-update latency stays
                    // verifiable from the log; the per-tick message itself
                    // stays out of the log (skip list above).
                    log_event(&format!("engine-log {} lines", lines.len()));
                    self.engine_log = lines;
                }
            }
            Msg::SetModelsDir(_) => {
                apply_form_msg(&mut self.settings, &message);
                // Typing makes the models folder the user's own value again.
                self.models_dir_from_engine = false;
            }
            Msg::SetEngineArgs(_)
            | Msg::SetHiprtc(_)
            | Msg::SetRocm(_)
            | Msg::SetSystemPrompt(_)
            | Msg::SetTemperature(_)
            | Msg::SetTopP(_)
            | Msg::SetTopK(_)
            | Msg::SetMaxTokens(_) => {
                apply_form_msg(&mut self.settings, &message);
            }
            Msg::ResetSettings => {
                // Issue #26: copy Settings::default() into the form through
                // the same Msg::Set* path as typing. No disk write — the
                // user still clicks Save settings to persist.
                let defaults = crate::settings::Settings::default();
                for m in reset_form_msgs(&defaults) {
                    apply_form_msg(&mut self.settings, &m);
                }
                // The defaults are form values like typed ones, not an
                // engine-reported dir (issue #27).
                self.models_dir_from_engine = false;
                self.status =
                    "defaults loaded into the form — click Save settings to persist".into();
            }
            Msg::SaveSettings => {
                let settings = self.settings.clone();
                context.spawn_background(move |_| {
                    Msg::SettingsSaved(settings.save().map(|_| settings))
                });
            }
            Msg::SettingsSaved(result) => match result {
                Ok(saved) => {
                    // Issue #27: re-sync the badge snapshot with what this save
                    // actually wrote, not with the live form (the user may have
                    // kept typing while the save was in flight).
                    self.last_saved = saved;
                    self.models_dir_from_engine = false;
                    self.status = format!(
                        "settings saved to {}",
                        crate::settings::Settings::path().display()
                    )
                }
                // A failed save leaves the snapshot untouched, so the badge
                // stays visible (issue #27, criterion 3).
                Err(e) => self.error = Some(format!("saving settings: {e}")),
            },
            Msg::RestartEngine => {
                if self.generating {
                    self.error = Some("stop the reply before restarting the engine".into());
                } else {
                    if let Some(engine) = self.engine.take() {
                        engine.shutdown();
                    }
                    self.models.clear();
                    self.sessions.clear();
                    self.stats = None;
                    self.slots = None;
                    // Issue #90: the new engine starts with an empty log
                    // buffer; drop the previous engine's lines.
                    self.engine_log = Vec::new();
                    // Issue #17: the metrics history resets with the stats.
                    self.history.clear();
                    self.stats_health = PollHealth::default();
                    self.slots_health = PollHealth::default();
                    self.poll_epoch += 1;
                    self.engine_starting = true;
                    self.status = "restarting the engine…".into();
                    let settings = self.settings.clone();
                    start_engine(context, settings);
                }
            }
            Msg::Sessions(mut list) => {
                // Issue #54: most-recent-first, applied client-side on every
                // list refresh (the server already sorts; this is a safe
                // re-sort that keeps every index-based lookup consistent).
                sort_by_recency(&mut list);
                self.sessions = list;
                // Issue #18: keep the Monitor per-chat totals in step with
                // the list — every save/delete/rename refreshes the list,
                // so the totals follow each completed reply too.
                if let Some(engine) = self.engine.clone() {
                    self.refresh_chat_totals(context, engine);
                }
            }
            Msg::SessionsFailed(e) => self.error = Some(e),
            Msg::OpenSession(i) => {
                let Some(engine) = self.engine.clone() else { return };
                let Some(sum) = self.sessions.get(i) else { return };
                self.session_selected = i;
                let id = sum.id.clone();
                context.spawn_background(move |_| Msg::SessionLoaded(engine.session(&id)));
            }
            Msg::SessionLoaded(result) => match result {
                Ok(session) => {
                    // Issue #59: fresh ThoughtsState per message, so the
                    // reload restores every section collapsed.
                    self.messages = messages_from_session(&session);
                    self.current_session = Some(session);
                    self.page = Page::Chat;
                    self.status = "session opened".into();
                    // Issue #53: land at the most recent message.
                    self.transcript_scroll.reset();
                }
                Err(e) => self.error = Some(e),
            },
            Msg::NewSession => {
                if self.generating {
                    self.error = Some("stop the reply before starting a new session".into());
                } else {
                    self.messages.clear();
                    self.current_session = None;
                    self.composer.clear();
                    self.preview_title.clear();
                    self.preview_html.clear();
                    self.preview_opened_at = None;
                    self.preview_notice_shown = false;
                    self.page = Page::Chat;
                    self.status = "new session".into();
                    self.transcript_scroll.reset();
                }
            }
            Msg::SessionFilter(text) => {
                self.session_filter = text;
                self.session_selected = 0;
            }
            Msg::ToggleChatSearch => {
                self.search_open = !self.search_open;
                if !self.search_open {
                    self.session_filter.clear();
                }
            }
            Msg::AskDeleteSessionAt(i) => {
                if self.sessions.get(i).is_some() {
                    self.delete_target = Some(i);
                    self.dialog = Some(Dialog::DeleteSession);
                }
            }
            Msg::AskRenameSessionAt(i) => {
                let Some(sum) = self.sessions.get(i) else { return };
                let id = sum.id.clone();
                // Issue #64: same guard as New chat, per session.
                if rename_refused(
                    self.generating,
                    self.current_session.as_ref().map(|s| s.id.as_str()),
                    &id,
                ) {
                    self.error = Some("stop the reply before renaming this chat".into());
                    return;
                }
                self.renaming = Some(id);
                self.rename_text = sum.title.clone();
                self.rename_error = None;
            }
            Msg::SessionHoverEnter(id) => {
                self.hovered_session = Some(id);
            }
            Msg::SessionHoverLeave(id) => {
                clear_hover_if_matching(&mut self.hovered_session, &id);
            }
            Msg::RenameText(text) => {
                self.rename_text = text;
                self.rename_error = None;
            }
            Msg::RenameCommit => self.commit_rename(context),
            Msg::RenameCancel => {
                self.renaming = None;
                self.rename_text.clear();
                self.rename_error = None;
            }
            Msg::SessionRenamed(outcome) => match &outcome.error {
                None => {
                    // The in-memory title was already updated at commit;
                    // apply again idempotently, close the editor and re-read
                    // the list. The order is undisturbed: `at` was preserved.
                    rename_current(&mut self.current_session, &outcome.id, &outcome.new_title);
                    rename_in_list(&mut self.sessions, &outcome.id, &outcome.new_title);
                    if self.renaming.as_deref() == Some(outcome.id.as_str()) {
                        self.renaming = None;
                        self.rename_text.clear();
                        self.rename_error = None;
                    }
                    if let Some(engine) = self.engine.clone() {
                        self.refresh_sessions(context, engine);
                    }
                }
                Some(e) => {
                    // Revert the optimistic update for the session that
                    // failed; keep its editor open with inline feedback.
                    rename_current(&mut self.current_session, &outcome.id, &outcome.old_title);
                    rename_in_list(&mut self.sessions, &outcome.id, &outcome.old_title);
                    let msg = format!("renaming chat: {e}");
                    if self.renaming.as_deref() == Some(outcome.id.as_str()) {
                        self.rename_error = Some(msg);
                    } else {
                        self.error = Some(msg);
                    }
                }
            },
            Msg::DialogClosed(result) => {
                let dialog = self.dialog.take();
                if !matches!(result, ContentDialogResult::Primary) {
                    self.delete_target = None;
                    return;
                }
                match dialog {
                    Some(Dialog::DeleteSession) => {
                        if let Some(i) = self.delete_target.take() {
                            self.delete_session_at(i, context);
                        }
                    }
                    Some(Dialog::UnloadModel) => self.unload_model(context),
                    None => {}
                }
            }
            Msg::SessionSaved(result) => match result {
                Ok(()) => {
                    if let Some(engine) = self.engine.clone() {
                        self.refresh_sessions(context, engine);
                    }
                }
                Err(e) => {
                    // Issue #80 (QA round 1): never clobber an error already on
                    // screen (the distinct chat error) with the save failure.
                    if let Some(msg) = save_failure_error(&self.error, e) {
                        self.error = Some(msg);
                    }
                }
            },
            Msg::ChatTotals(totals) => self.chat_totals = totals,
            Msg::PreviewArtifact(title, html) => {
                // Issue #63: a fresh pane-open session starts the fallback
                // notice clock only when the pane was closed; switching
                // artifacts while open keeps the original click time (the
                // stall, if any, predates the switch).
                if self.preview_html.is_empty() {
                    self.preview_opened_at = Some(Instant::now());
                    self.preview_notice_shown = false;
                }
                self.preview_title = title;
                self.preview_html = html.clone();
                self.preview.show(&html);
                self.page = Page::Chat;
            }
            Msg::ClosePreview => {
                self.preview_title.clear();
                self.preview_html.clear();
                // Issue #63: closing the pane dismisses the notice and its
                // clock.
                self.preview_opened_at = None;
                self.preview_notice_shown = false;
            }
            Msg::RefreshPreview => {
                if !self.preview_html.is_empty() {
                    let html = self.preview_html.clone();
                    self.preview.show(&html);
                }
            }
            Msg::OpenInBrowser => {
                if self.preview_html.is_empty() {
                    return;
                }
                // Issue #62: shared with the artifact card's Open action.
                if let Err(e) = open_html_in_browser(&self.preview_html) {
                    self.error = Some(e);
                    return;
                }
                log_event("open-in-browser");
            }
            Msg::OpenArtifactInBrowser(code) => {
                // Issue #62: card action — opens THIS artifact's code, not
                // the preview pane's content, so it works while the pane is
                // black (issue #1). Issue #63: unique temp file per artifact
                // content via the shared helper.
                if let Err(e) = open_html_in_browser(&code) {
                    self.error = Some(e);
                    return;
                }
                log_event("open-artifact-in-browser");
            }
            Msg::CopyCode(code) => {
                // Issue #58: the clipboard side effect lives here in the
                // update loop, not in the render path.
                if let Err(e) = crate::clipboard::set_text(&code) {
                    self.error = Some(format!("copy to clipboard failed: {e}"));
                }
            }
            Msg::CopyMessage(i) => {
                // Issue #65: message action-row Copy — same #58 clipboard
                // path; the text is [copy_text_for] of the message as it
                // stands at click time (a streaming partial copies what is
                // on screen).
                if let Some(m) = self.messages.get(i) {
                    if let Err(e) = crate::clipboard::set_text(copy_text_for(m)) {
                        self.error = Some(format!("copy to clipboard failed: {e}"));
                    }
                }
            }
            Msg::ToggleThoughts(i) => {
                // Issue #59: flip this message's Thoughts section and pin the
                // result; the streaming flag is sampled now, at click time.
                if i < self.messages.len() {
                    let streaming = is_streaming_message(
                        self.generating,
                        self.messages.len(),
                        i,
                        &self.messages[i].role,
                    );
                    self.messages[i].thoughts = self.messages[i].thoughts.toggled(streaming);
                }
            }
            Msg::Preset(i) => {
                if let Some(i) = i {
                    self.preset = i;
                }
            }
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        let sidebar_w = if self.sidebar_open {
            SIDEBAR_WIDTH
        } else {
            RAIL_WIDTH
        };
        let title = self
            .current_session
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "RustingStrata".into());
        let root = View::from(
            Grid::new()
                .columns([GridLength::Pixel(sidebar_w), GridLength::Star(1.0)])
                .background(theme::BG)
                .children((
                    cell(self.sidebar(context), 0),
                    cell(self.main_column(context), 1),
                )),
        )
        .content_dialog(self.dialog_view(context));

        let mut visuals = WindowVisuals::new()
            .theme(WindowTheme::Dark)
            .backdrop(SystemBackdrop::None)
            .client_size(1440.0, 900.0)
            .initial_position(ScreenPoint::new(120, 60));
        if let Ok(exe) = std::env::current_exe() {
            let icon = exe.with_file_name("icon.ico");
            if icon.is_file() {
                visuals = visuals.icon(icon.to_string_lossy().to_string());
            }
        }
        context.window_visuals(visuals);
        // Issue #105: build the window frame manually instead of via
        // context.window_frame() so the WinUI 3 TitleBar carries the app
        // icon (IconSource) alongside the title text. window_frame only
        // sets .title(); the TitleBar extends into the OS title bar area
        // (SetExtendsContentIntoTitleBar) but renders no icon unless
        // IconSource is explicitly set — AppWindow.SetIcon (applied from
        // visuals.icon) only affects taskbar/Alt+Tab, not the title bar.
        context.window_title(title.clone());
        let mut title_bar = TitleBar::new().title(title.clone());
        if let Ok(exe) = std::env::current_exe() {
            let icon_path = exe.with_file_name("icon.ico");
            if icon_path.is_file() {
                if let Ok(icon) = Icon::image_file(&icon_path) {
                    title_bar = title_bar.icon(icon);
                }
            }
        }
        View::from(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .children((
                    View::from(title_bar),
                    View::from(Border::new().grid_row(1).content(root)),
                )),
        )
    }
}

/// Spawn the engine child off the UI thread with the given settings; the result
/// arrives as `Msg::EngineReady` / `Msg::EngineFailed`.
fn start_engine(context: &ComponentContext<Root>, settings: crate::settings::Settings) {
    context.spawn_background(move |_| {
        let result = crate::engine::process::cli_path().and_then(|cli| {
            ProcessEngine::start(
                &cli,
                std::path::Path::new(&settings.models_dir),
                &settings.engine_args_vec(),
                &settings.engine_env(),
            )
        });
        match result {
            Ok(engine) => Msg::EngineReady(engine),
            Err(e) => Msg::EngineFailed(e),
        }
    });
}

impl Root {
    fn refresh_models(&self, context: &ComponentContext<Self>, engine: Arc<ProcessEngine>) {
        context.spawn_background(move |_| match engine.models() {
            Ok((models, dir)) => Msg::Models(models, dir),
            Err(e) => Msg::ModelsFailed(e),
        });
    }

    fn refresh_sessions(&self, context: &ComponentContext<Self>, engine: Arc<ProcessEngine>) {
        context.spawn_background(move |_| match engine.sessions() {
            Ok(list) => Msg::Sessions(list),
            Err(e) => Msg::SessionsFailed(e),
        });
    }

    /// Issue #18: load every listed chat's full JSON and collect its
    /// accumulated stats for the Monitor "Per-chat totals" card. Data
    /// source decision (QA baseline finding): `GET /api/chats` strips
    /// everything except {id, title, at, project} server-side, so the
    /// totals come from the same per-chat read (`GET /api/chat?id=`,
    /// whole file) the sidebar open uses — no engine change, and the
    /// shared store's list shape stays untouched for the web page. A chat
    /// that fails to load (deleted mid-refresh) reports no stats and
    /// renders as a zero/dash row rather than breaking the card.
    fn refresh_chat_totals(&self, context: &ComponentContext<Self>, engine: Arc<ProcessEngine>) {
        let listed: Vec<(String, String)> = self
            .sessions
            .iter()
            .map(|s| (s.id.clone(), s.title.clone()))
            .collect();
        context.spawn_background(move |_| {
            let totals = listed
                .into_iter()
                .map(|(id, title)| {
                    let stats = engine.session(&id).ok().and_then(|s| s.stats);
                    ChatTotal { id, title, stats }
                })
                .collect();
            Msg::ChatTotals(totals)
        });
    }

    /// Load models[i]; shared by the header Load button, the model cards and
    /// the self-test.
    fn load_model_at(&mut self, i: usize, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        let Some(model) = self.models.get(i) else { return };
        if self.loading || self.generating {
            return;
        }
        self.selected = i;
        self.loading = true;
        self.status = format!("loading {}… large models take a minute", model.id);
        let id = model.id.clone();
        context.spawn_background(move |_| Msg::Loaded(engine.load_model(&id)));
    }

    /// Unload the loaded model (issue #40); fired by the Models row's Unload
    /// button after the ContentDialog confirmation. The engine answers once
    /// the runner is dropped.
    fn unload_model(&mut self, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        if self.loading || self.generating || self.unloading {
            return;
        }
        if self.loaded_model().is_none() {
            return;
        }
        self.unloading = true;
        self.status = "unloading model…".into();
        context.spawn_background(move |_| Msg::Unloaded(engine.unload_model()));
    }

    /// Issue #60: account one drained stream piece for the live indicator —
    /// start the generation clock on the first piece and accumulate the
    /// characters the tok/s heuristic estimates from. The extra
    /// `chars().count()` pass is O(piece), the same order as the append the
    /// drain already does; no timers are involved.
    fn note_stream_piece(&mut self, piece: &str) {
        if self.gen_first_token_at.is_none() {
            self.gen_first_token_at = Some(Instant::now());
        }
        self.gen_stream_chars += piece.chars().count() as u64;
    }

    /// Issue #60: the live indicator text for the in-flight reply, computed
    /// at render time from the send/first-piece timestamps. The existing
    /// 100 ms poll timer re-renders every tick (reactor re-renders after
    /// every processed message), so the elapsed seconds refresh well over
    /// once per second with no new timer. None when no generation is in
    /// flight.
    fn live_indicator(&self) -> Option<String> {
        let sent = self.gen_sent_at?;
        let gen_elapsed = self.gen_first_token_at.map(|t| t.elapsed());
        Some(live_indicator_text(
            sent.elapsed(),
            estimate_tokens(self.gen_stream_chars),
            gen_elapsed,
        ))
    }

    /// Issue #61: the engine/model precondition for starting a generation;
    /// sets the error banner and returns false when unmet. Shared by
    /// send() and retry() so both fail the same way.
    fn chat_precondition(&mut self) -> bool {
        if self.engine.is_none() {
            self.error = Some("the engine is not running".into());
            return false;
        }
        if self.models.get(self.selected).is_none() {
            self.error = Some("pick a model first".into());
            return false;
        }
        true
    }

    fn send(&mut self, context: &ComponentContext<Self>) {
        let text = self.composer.trim().to_string();
        if text.is_empty() || self.generating {
            return;
        }
        if !self.chat_precondition() {
            return;
        }
        self.messages.push(UiMessage {
            role: "user".into(),
            content: text,
            reasoning: String::new(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status: ReplyStatus::Normal,
        });
        self.messages.push(UiMessage {
            role: "assistant".into(),
            content: String::new(),
            reasoning: String::new(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status: ReplyStatus::Normal,
        });
        self.composer.clear();
        self.begin_generation(context);
    }

    /// Issue #61: Retry on an incomplete reply — resend the conversation
    /// through the last user message, dropping the failed partial at
    /// `index`. The partial is REPLACED: removed from the transcript when
    /// Retry is clicked, and the fresh reply streams into a new placeholder
    /// in its place (it stays in the session store, saved at error time
    /// with the additive marker, until this retry's own save overwrites
    /// the session). Not offered while a generation runs or the engine is
    /// waking — re-checked here, not only in the render path.
    fn retry(&mut self, index: usize, context: &ComponentContext<Self>) {
        let Some(m) = self.messages.get(index) else { return };
        if !retry_offered(
            self.generating,
            self.waiting,
            self.messages.len(),
            index,
            m,
        ) {
            return;
        }
        if !self.chat_precondition() {
            return;
        }
        self.messages.remove(index);
        self.messages.push(UiMessage {
            role: "assistant".into(),
            content: String::new(),
            reasoning: String::new(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status: ReplyStatus::Normal,
        });
        self.begin_generation(context);
    }

    /// Issue #65: Regenerate on the last assistant reply — remove that
    /// reply and re-send the history through the last user message via the
    /// existing send path ([`Root::begin_generation`], shared with send()
    /// and #61's retry()). Linear store, NO branching (epic open question
    /// 6): the old reply is REPLACED — removed from the transcript here and
    /// from the store by the next auto-save; no alternative branch is
    /// kept. The fresh placeholder starts with default thoughts state, no
    /// caption and Normal status, so nothing of the replaced reply (#59
    /// thoughts, #60 caption, #61 incomplete marker) leaks into the new
    /// one. An error during the regenerated stream settles through
    /// #61's [`settle_after_error`] exactly like any other stream; a
    /// regenerate while the model is asleep rides #80's wake path
    /// (`waiting` hides the button only while a wake is already in
    /// flight). Not offered while generating or waking — re-checked here,
    /// not only in the render path.
    fn regenerate(&mut self, index: usize, context: &ComponentContext<Self>) {
        let Some(m) = self.messages.get(index) else { return };
        if !regenerate_offered(
            self.generating,
            self.waiting,
            self.messages.len(),
            index,
            m,
        ) {
            return;
        }
        if !self.chat_precondition() {
            return;
        }
        replace_last_reply(&mut self.messages, index);
        self.begin_generation(context);
    }

    /// Issue #61: shared tail of send() and retry() — mark the generation
    /// running, rebuild the history from the transcript (failed partials
    /// dropped), and start the chat stream. On a start failure the empty
    /// placeholder is popped and the conversation persisted (issue #80:
    /// the user message is never lost).
    fn begin_generation(&mut self, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        let Some(model) = self.models.get(self.selected).map(|m| m.id.clone()) else {
            return;
        };
        self.generating = true;
        self.waiting = false;
        // Issue #60: start the live indicator clocks (elapsed since send;
        // the generation clock starts with the first streamed piece).
        self.gen_sent_at = Some(Instant::now());
        self.gen_first_token_at = None;
        self.gen_stream_chars = 0;
        self.error = None;
        // Issue #53: a sent message pulls the view to the newest content.
        self.transcript_scroll.reset();

        let history = history_from_messages(&self.messages, &self.settings.system_prompt);
        let mut options = self.settings.chat_options();
        if let (_, Some(t), p) = PRESETS[self.preset] {
            options["temperature"] = serde_json::json!(t);
            if let Some(p) = p {
                options["top_p"] = serde_json::json!(p);
            }
        }
        match engine.start_chat(&model, &history, &options, self.bus.clone()) {
            Ok(g) => self.generation = Some(g),
            Err(e) => {
                self.generating = false;
                self.gen_sent_at = None;
                self.messages.pop();
                self.error = Some(e);
                // Issue #80: the user message stays in the transcript; persist
                // it too so a failed send never loses it.
                self.save_current_session(context);
            }
        }
    }

    /// Timer tick: drain streamed events into the conversation, reschedule
    /// itself, and poll stats/slots at a slower cadence.
    fn poll(&mut self, context: &ComponentContext<Self>) {
        for event in Bus::drain(&self.bus) {
            match event {
                ChatEvent::Content(piece) => {
                    self.waiting = false;
                    self.note_stream_piece(&piece);
                    if let Some(last) = self.messages.last_mut() {
                        last.content.push_str(&piece);
                    }
                }
                ChatEvent::Reasoning(piece) => {
                    self.waiting = false;
                    self.note_stream_piece(&piece);
                    if let Some(last) = self.messages.last_mut() {
                        last.reasoning.push_str(&piece);
                    }
                }
                ChatEvent::Waiting(elapsed) => {
                    // Issue #80: the engine is still answering the request head
                    // (typically wake-loading a model); the message is in
                    // flight, not lost.
                    self.waiting = true;
                    self.status = wake_status(elapsed);
                }
                ChatEvent::Done { finish, usage, timings, aborted } => {
                    self.generating = false;
                    self.waiting = false;
                    self.generation = None;
                    let exact = usage
                        .as_ref()
                        .and_then(|u| u["completion_tokens"].as_u64());
                    let tokens = exact.unwrap_or(0);
                    log_event(&format!(
                        "chat-done finish={finish} tokens={tokens} aborted={aborted}"
                    ));
                    // Issue #60: replace the live indicator with a caption
                    // under the reply. The count is the exact usage number
                    // when present, else the live char estimate (the usual
                    // case on Stop, where the usage chunk never arrived).
                    let estimate = estimate_tokens(self.gen_stream_chars);
                    let caption = if aborted {
                        stopped_caption(caption_tokens(exact, estimate))
                    } else {
                        done_caption(&finish, caption_tokens(exact, estimate))
                    };
                    if let Some(last) = self.messages.last_mut() {
                        if last.role == "assistant" {
                            last.caption = Some(caption);
                        }
                    }
                    self.gen_sent_at = None;
                    self.gen_first_token_at = None;
                    self.gen_stream_chars = 0;
                    // Issue #18: fold the completed reply's usage/timings
                    // into the chat's accumulated totals BEFORE the
                    // auto-save below persists them. Counting semantics
                    // (documented on [`Session::add_reply_usage`]): every
                    // Done carrying a usage block counts — plain sends,
                    // #61 retries, #65 regenerations and #80 wake-load
                    // sends all funnel through this handler, and a
                    // regenerated reply ADDS on top of the replaced one
                    // (append-only consumption counters; regenerate's
                    // replace-last-reply surgery does not subtract). A Done
                    // without usage (Stop before the final chunk, errored
                    // streams) adds nothing. take_or_create_session keeps
                    // the accumulators on the session the save then
                    // persists, surviving save_current_session's
                    // take/clone.
                    if let Some(u) = &usage {
                        let mut session = self.take_or_create_session();
                        session.add_reply_usage(u, timings.as_ref());
                        self.current_session = Some(session);
                    }
                    self.save_current_session(context);
                    if self.selftest == 3 {
                        self.selftest = 4;
                        let found = self
                            .messages
                            .last()
                            .map(|m| artifacts::extract(&m.content))
                            .unwrap_or_default()
                            .into_iter()
                            .find(|a| artifacts::is_previewable(&a.lang));
                        match found {
                            Some(a) => {
                                log_event(&format!("selftest: preview {}", a.title()));
                                self.preview_title = a.title();
                                self.preview_html = a.code.clone();
                                // Issue #63: the selftest opens the pane the
                                // same way a Preview click does.
                                self.preview_opened_at = Some(Instant::now());
                                self.preview_notice_shown = false;
                                self.preview.show(&a.code);
                            }
                            None => log_event("selftest: no previewable artifact in reply"),
                        }
                    }
                    self.status = if aborted {
                        format!("stopped after {tokens} tokens")
                    } else {
                        format!("finished: {finish} ({tokens} tokens)")
                    };
                }
                ChatEvent::Error(e) => {
                    self.generating = false;
                    self.waiting = false;
                    self.generation = None;
                    self.gen_sent_at = None;
                    self.gen_first_token_at = None;
                    self.gen_stream_chars = 0;
                    log_event(&format!("chat-error {e}"));
                    // Issue #80: never lose the user's message — drop the empty
                    // assistant placeholder and persist the conversation (user
                    // message included) even though the reply failed.
                    // Issue #61: a partial reply stays visible but is marked
                    // incomplete — muted border, "incomplete" caption, Retry.
                    settle_after_error(&mut self.messages);
                    self.error = Some(e);
                    // Issue #61 (QA round 1, Finding 2): when the engine
                    // itself died (kill-by-PID) this save FAILS — the store
                    // API is served by the engine — so the store-JSON
                    // expectations hold only when the engine is reachable
                    // at save time. The failed save is healed on the next
                    // Msg::EngineReady (heal_save_on_engine_ready).
                    self.save_current_session(context);
                }
            }
        }
        if let Some(e) = self.preview.take_error() {
            log_event(&format!("preview-error {e}"));
            self.error = Some(e);
        }
        self.preview.poll();
        // Issue #63: advance the stalled-init fallback notice (UX around
        // issue #1; the init/retry mechanism itself is untouched). Pure
        // transition, unit-tested in crate::preview. The 100 ms poll tick
        // re-renders, so the notice appears within a tick of the threshold.
        let pane_open = !self.preview_html.is_empty();
        let notice_elapsed = self
            .preview_opened_at
            .map(|at| at.elapsed())
            .unwrap_or_default();
        self.preview_notice_shown = advance_notice(
            self.preview_notice_shown,
            pane_open,
            self.preview.is_ready(),
            notice_elapsed,
        );
        self.transcript_scroll.poll();
        self.log_scroll.poll();
        // Issue #90: while the Monitor drawer is open, snapshot the engine's
        // log ring buffer on this same 100 ms tick — off the UI thread via
        // the same spawn pattern as the stats/slots polls below, and gated on
        // the drawer so a closed drawer costs nothing. The snapshot takes the
        // log mutex only for the clone (ProcessEngine::log_lines); the
        // stats/slots cadence logic below is untouched.
        if self.log_drawer_open {
            if let Some(engine) = self.engine.clone() {
                let epoch = self.poll_epoch;
                context.spawn_background(move |_| Msg::EngineLog(epoch, engine.log_lines()));
            }
        }
        self.poll_timer = Some(context.set_local_timeout(POLL_INTERVAL, || Msg::Poll));

        // Issue #16: visibility-gated stats/slots poll. The user's cadence
        // while the Monitor page is visible, the reduced cadence elsewhere
        // (the Models fit badges read the last stats answer), and no
        // polls at all while paused. The 100 ms UI timer above is untouched,
        // and chat token streaming stays push-driven (the bus drain above).
        if let Some(interval_ms) =
            stats_poll_interval_ms(self.page, self.settings.monitor_cadence_ms, self.paused)
        {
            if self.last_stats.elapsed() >= Duration::from_millis(interval_ms) {
                self.last_stats = Instant::now();
                if let Some(engine) = self.engine.clone() {
                    let epoch = self.poll_epoch;
                    let e2 = Arc::clone(&engine);
                    // One countable line per spawn in $STRATA_UI_LOG, so the
                    // effective cadence can be verified per time window.
                    log_event(&format!("poll spawn page={:?} every={interval_ms}ms", self.page));
                    context.spawn_background(move |_| Msg::Stats(epoch, e2.stats()));
                    context.spawn_background(move |_| Msg::Slots(epoch, engine.slots()));
                }
            }
        }
    }

    /// Persist the current conversation after a reply finishes. Creates the
    /// session on first save; the store is the one the web chat page shares.
    fn save_current_session(&mut self, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        if self.messages.is_empty() {
            return;
        }
        let mut session = self.take_or_create_session();
        session.nodes = self.messages.iter().map(node_from_message).collect();
        session.touch();
        self.current_session = Some(session.clone());
        context.spawn_background(move |_| Msg::SessionSaved(engine.save_session(&session)));
    }

    /// Issue #18: the session being edited, taken out of `current_session`
    /// and created on first use with the same title derivation as before
    /// (the first user message, truncated to 60 chars). Shared by
    /// [`Root::save_current_session`] and the #18 usage accumulation in the
    /// `ChatEvent::Done` handler, so a first reply's stats land on the very
    /// session the save then persists — the accumulators live on the
    /// `Session` itself and survive the take/clone round-trip.
    fn take_or_create_session(&mut self) -> Session {
        self.current_session.take().unwrap_or_else(|| {
            let title = self
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| m.content.chars().take(60).collect::<String>())
                .unwrap_or_else(|| "conversation".into());
            Session::new(title)
        })
    }

    fn delete_session_at(&mut self, i: usize, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        let Some(sum) = self.sessions.get(i) else { return };
        let id = sum.id.clone();
        if self.current_session.as_ref().is_some_and(|s| s.id == id) {
            self.current_session = None;
            self.messages.clear();
            self.preview_title.clear();
            self.preview_html.clear();
            self.preview_opened_at = None;
            self.preview_notice_shown = false;
        }
        let engine2 = engine.clone();
        context.spawn_background(move |_| match engine.delete_session(&id) {
            Ok(()) => match engine2.sessions() {
                Ok(list) => Msg::Sessions(list),
                Err(e) => Msg::SessionsFailed(e),
            },
            Err(e) => Msg::SessionsFailed(e),
        });
    }

    /// Issue #64: Save in the inline rename editor. Validates the title,
    /// re-checks the generation guard, applies the new title optimistically
    /// in memory (the header and the sidebar row update immediately, and a
    /// concurrent save_current_session already carries the new title), then
    /// persists through the existing engine.save_session overwrite — load →
    /// edit title → save, no engine change (epic open question 3). The
    /// session's `at` is preserved: a rename is not new activity, so #54's
    /// recency order is undisturbed. A failed save reverts the optimistic
    /// update and keeps the editor open with inline feedback.
    fn commit_rename(&mut self, context: &ComponentContext<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        let Some(id) = self.renaming.clone() else { return };
        if rename_refused(
            self.generating,
            self.current_session.as_ref().map(|s| s.id.as_str()),
            &id,
        ) {
            self.rename_error = Some("stop the reply before renaming this chat".into());
            return;
        }
        let old_title = self
            .current_session
            .as_ref()
            .filter(|s| s.id == id)
            .map(|s| s.title.clone())
            .or_else(|| self.sessions.iter().find(|s| s.id == id).map(|s| s.title.clone()));
        let Some(old_title) = old_title else { return };
        let new_title = match validate_rename_title(&self.rename_text) {
            Ok(title) => title,
            Err(e) => {
                self.rename_error = Some(e.to_string());
                return;
            }
        };
        if new_title == old_title {
            // Unchanged: close the editor, nothing to save.
            self.renaming = None;
            self.rename_text.clear();
            self.rename_error = None;
            return;
        }
        // Optimistic in-memory update; reverted on save failure.
        rename_current(&mut self.current_session, &id, &new_title);
        rename_in_list(&mut self.sessions, &id, &new_title);
        // What gets persisted: the in-memory session when renaming the open
        // chat (no load round-trip, so fresher nodes can never be clobbered
        // by a stale load), otherwise the store's copy. Either way only the
        // title changes — `at` and nodes are preserved.
        let open = self.current_session.clone().filter(|s| s.id == id);
        let outcome = RenameOutcome {
            id: id.clone(),
            old_title,
            new_title: new_title.clone(),
            error: None,
        };
        context.spawn_background(move |_| {
            let saved = match open {
                Some(session) => engine.save_session(&retitled(&session, &new_title)),
                None => engine
                    .session(&id)
                    .and_then(|session| engine.save_session(&retitled(&session, &new_title))),
            };
            Msg::SessionRenamed(RenameOutcome {
                error: saved.err(),
                ..outcome
            })
        });
    }

    fn matches_filter(&self, s: &SessionSummary) -> bool {
        let q = self.session_filter.trim().to_lowercase();
        q.is_empty() || s.title.to_lowercase().contains(&q) || s.id.contains(&q)
    }

    fn loaded_model(&self) -> Option<&ModelInfo> {
        // Issue #40: residency, not the engine's remembered selection — an
        // asleep (unloaded) model is not loaded for the header or the picker.
        self.models.iter().find(|m| m.resident())
    }

    // ----- shell -----

    fn main_column(&self, context: &mut ViewContext<Self>) -> View {
        // The preview column is always in the tree so the WebView2 control
        // stays alive across page switches (destroying it cancels in-flight
        // CoreWebView2 init); it gets zero width unless a preview is open.
        let preview_open = self.page == Page::Chat && !self.preview_html.is_empty();
        let (content_w, preview_w) = if preview_open {
            (GridLength::Star(4.0), GridLength::Star(3.0))
        } else {
            (GridLength::Star(1.0), GridLength::Pixel(0.0))
        };
        let page_area = Grid::new()
            .columns([content_w, preview_w])
            .children((
                cell(self.page_content(context), 0),
                cell(self.preview_column(context), 1),
            ));
        // Issue #102: mount the error row's content only while an error
        // exists. The old no-error branch was an empty TextBlock whose line
        // height (~19px) the Auto row still reserved, leaving a dead band at
        // the bottom of every view; an Auto row with no child measures zero,
        // so the page area now extends to the client bottom. With an error
        // set the cell mounts and the row sizes to the InfoBar as before.
        let mut children: Vec<View> = vec![
            cell_at(self.header(context), 0, 0),
            cell_at(View::from(page_area), 1, 0),
        ];
        if let Some(e) = &self.error {
            children.push(cell_at(self.error_view(e, context), 2, 0));
        }
        View::from(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .children(children),
        )
    }

    fn page_content(&self, context: &mut ViewContext<Self>) -> View {
        match self.page {
            Page::Chat => self.chat_column(context),
            Page::Models => self.models_view(context),
            Page::Monitor => self.monitor_view(context),
            Page::Settings => self.settings_view(context),
        }
    }

    // ----- header -----

    fn header(&self, context: &mut ViewContext<Self>) -> View {
        let title = match self.page {
            Page::Chat => self
                .current_session
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "New chat".into()),
            Page::Models => "Model manager".into(),
            Page::Monitor => "System activity".into(),
            Page::Settings => "Preferences".into(),
        };
        let mut right: Vec<View> = Vec::new();
        if self.page == Page::Chat && !self.models.is_empty() {
            // Display names only; the selection index still maps to the raw id.
            // Issue #71: width 230 -> 232, the nearest Fluent 4px-grid value
            // (the SP scale has no 230; 232 rounds up, never narrower).
            let names: Vec<String> = self.models.iter().map(|m| display_name(&m.id).0).collect();
            right.push(View::from(
                ComboBox::new()
                    .placeholder_text("Choose model")
                    .items_source(names)
                    .selected_index(Some(self.selected))
                    .width(232.0)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_selection_changed(context.callback(|i: Option<usize>| Msg::PickModel(i))),
            ));
        }
        right.push(self.status_pill());
        let title_view = View::from(
            TextBlock::new()
                .text(title)
                .font_family(theme::FONT_UI)
                .font_size(theme::FS_BODY)
                .foreground(theme::INK)
                .font_weight(FontWeight::SEMI_BOLD)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .vertical_alignment(VerticalAlignment::Center),
        );
        View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, 0.0, 0.0, theme::HAIRLINE))
                .height(theme::SP_64)
                .padding(Thickness::new(theme::SP_24, 0.0, theme::SP_20, 0.0))
                .content(View::from(
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto])
                        .children((
                            cell(title_view, 0),
                            cell(
                                View::from(
                                    StackPanel::new()
                                        .spacing(theme::SP_12)
                                        .orientation(Orientation::Horizontal)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .children(right),
                                ),
                                1,
                            ),
                        )),
                )),
        )
    }

    /// Rounded status pill (`.st-pill`): dot + label. Issue #71 / epic O4:
    /// height H_CONTROL (32, matches the header ComboBox row) with the fully
    /// rounded radius kept via r_pill(height).
    fn status_pill(&self) -> View {
        let (label, color) = if self.generating && self.waiting {
            // Issue #80: the engine is still waking/loading the model.
            ("Waking model…".to_string(), theme::ACCENT)
        } else if self.generating {
            ("Generating…".to_string(), theme::ACCENT)
        } else if self.loading {
            ("Loading model…".to_string(), theme::ACCENT)
        } else if self.unloading {
            ("Unloading model…".to_string(), theme::ACCENT)
        } else if let Some(m) = self.loaded_model() {
            (m.id.clone(), theme::ACCENT)
        } else {
            ("No model loaded".to_string(), theme::INK_MUTED)
        };
        View::from(
            Border::new()
                .background(theme::SURFACE_2)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::uniform(theme::HAIRLINE))
                .corner_radius(CornerRadius::uniform(theme::r_pill(theme::H_CONTROL)))
                .padding(Thickness::new(theme::SP_12, 0.0, theme::SP_12, 0.0))
                .height(theme::H_CONTROL)
                .vertical_alignment(VerticalAlignment::Center)
                .content(hrow(
                    theme::SP_8,
                    vec![
                        theme::dot(color, theme::SP_8),
                        theme::text(label, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::MEDIUM),
                    ],
                )),
        )
    }

    // ----- sidebar header (issue #110) -----

    /// Sidebar-local header block. Issue #110 / epic #103, review-cycle-2
    /// ruling 2: the full-width in-client top bar (#105) is removed and the
    /// content view takes the full right side, full height below the OS title
    /// bar. The sidebar hide/show toggle and the chat search toggle live in
    /// ONE block on the sidebar's top row — toggle leftmost — spanning the
    /// sidebar width only. Issue #111 (review-cycle-3 ruling, revises the
    /// #110 styling): the block is a COMPACT ICON ROW — the SP_64 band and
    /// the bottom hairline are removed; height is content-driven (the sidebar
    /// Grid's row 0 is Auto): H_CONTROL (32) + SP_4 top + SP_4 bottom = 40px
    /// in both modes, so content begins immediately below. Msg wiring and
    /// automation_name values are unchanged ("Toggle sidebar" / "Search
    /// chats"); back/forward icons stay deferred. Explicit automation_name
    /// (issue #90 pattern): icon-only content propagates no UIA name, and the
    /// actions must stay UIA reachable. Rail mode (72px): both 32px buttons
    /// stay side by side, horizontally centered (32 + SP_4 + 32 = 68 <= 72),
    /// so the toggle remains reachable and search stays toggleable while
    /// collapsed; rail padding is vertical-only — horizontal padding would
    /// need 76 > 72 and clip the buttons.
    fn sidebar_header(&self, context: &mut ViewContext<Self>) -> View {
        let rail = !self.sidebar_open;
        let pane_button = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(if rail { Symbol::OpenPane } else { Symbol::ClosePane })
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .padding(Thickness::uniform(0.0))
                .width(theme::H_CONTROL)
                .height(theme::H_CONTROL)
                .resource_overrides(theme::icon_resources())
                .automation_name("Toggle sidebar")
                .on_click(context.message(Msg::ToggleSidebar)),
        );
        let search_button = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(if self.search_open { Symbol::Cancel } else { Symbol::Find })
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .padding(Thickness::uniform(0.0))
                .width(theme::H_CONTROL)
                .height(theme::H_CONTROL)
                .resource_overrides(theme::icon_resources())
                .automation_name("Search chats")
                .on_click(context.message(Msg::ToggleChatSearch)),
        );
        // Issue #111: no band, no hairline — the Border only carries padding.
        // Height is content-driven (Auto row): H_CONTROL + SP_4 + SP_4 = 40px.
        View::from(
            Border::new()
                .padding(if rail {
                    Thickness::new(0.0, theme::SP_4, 0.0, theme::SP_4)
                } else {
                    Thickness::new(theme::SP_12, theme::SP_4, theme::SP_12, theme::SP_4)
                })
                .content(View::from(
                    Grid::new()
                        .children((cell(
                            hrow(theme::SP_4, vec![pane_button, search_button]),
                            0,
                        ),))
                        .horizontal_alignment(if rail {
                            HorizontalAlignment::Center
                        } else {
                            HorizontalAlignment::Left
                        }),
                )),
        )
    }

    // ----- sidebar -----

    fn sidebar(&self, context: &mut ViewContext<Self>) -> View {
        let rail = !self.sidebar_open;

        // Scrollable middle: Chats header row + Chats list. Issue #104: the
        // emerald "+ New chat" button is replaced by a + icon action on the
        // Chats header row, reusing Msg::NewSession so the behavior is
        // identical to the removed button. Issue #110 (review-cycle-2 ruling
        // 1): the + icon sits at the RIGHT end of the Chats row, the "Chats"
        // label on the left. Explicit automation_name (issue #90 pattern):
        // icon-only content propagates no UIA name, and the action must stay
        // UIA/keyboard reachable. The collapsed rail keeps the same + icon
        // button at the top of the scroll area, restyled from emerald primary
        // to the standard icon button so no emerald remains anywhere in the
        // sidebar.
        let mut items: Vec<View> = Vec::new();
        let new_chat_button = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(Symbol::Add)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .padding(Thickness::uniform(0.0))
                .width(theme::H_CONTROL)
                .height(theme::H_CONTROL)
                .resource_overrides(theme::icon_resources())
                .automation_name("New chat")
                .on_click(context.message(Msg::NewSession)),
        );

        if rail {
            items.push(View::from(
                Grid::new()
                    .children((cell(new_chat_button, 0),))
                    .horizontal_alignment(HorizontalAlignment::Center),
            ));
        } else {
            // Chats header row (issue #110, ruling 1): "Chats" label on the
            // LEFT, + new-chat icon at the RIGHT end of the row. The search
            // toggle lives in the sidebar header block above (issue #110),
            // not on this row.
            items.push(View::from(
                Grid::new()
                    .columns([GridLength::Star(1.0), GridLength::Auto])
                    .children((
                        cell(theme::group_label("Chats"), 0),
                        cell(new_chat_button, 1),
                    )),
            ));
            // Issue #110 decision: the search box stays inside the scroll
            // area, directly under the Chats row and above the list it
            // filters (it does not render in rail mode, same as before).
            if self.search_open {
                items.push(View::from(
                    AutoSuggestBox::new()
                        .placeholder_text("Search chats…")
                        .text(self.session_filter.clone())
                        .on_text_changed(
                            context.callback(|t: Rc<str>| Msg::SessionFilter(t.to_string())),
                        ),
                ));
            }
            let mut rows: Vec<View> = Vec::new();
            for (i, s) in self.sessions.iter().enumerate() {
                if self.matches_filter(s) {
                    rows.push(self.session_row(i, s, context));
                }
            }
            if rows.is_empty() {
                rows.push(View::from(
                    TextBlock::new()
                        .text(if self.sessions.is_empty() {
                            "No chats yet"
                        } else {
                            "No matching chats"
                        })
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_CAPTION)
                        .foreground(theme::INK_MUTED)
                        .padding(Thickness::new(theme::SP_8, theme::SP_4, theme::SP_8, theme::SP_4)),
                ));
            }
            items.push(vstack(2.0, rows));
        }

        let scroll = View::from(
            Border::new()
                .padding(Thickness::new(theme::SP_12, theme::SP_12, theme::SP_12, theme::SP_16))
                .content(View::from(
                    ScrollViewer::new().content(vstack(theme::SP_20, items)),
                )),
        );

        // Foot: page navigation. Issue #106 / epic #103 point 5: the engine
        // status card is removed from the sidebar; engine status stays
        // visible via the header status pill and the Monitor engine card.
        let mut foot: Vec<View> = Vec::new();
        // Issue #61 (QA round 1, Finding 1): a Chat nav item — after an
        // engine kill + Monitor restart the only ways back to the chat page
        // were New chat (clears the transcript) or a session row (reloads
        // from the possibly stale store). This returns to the in-memory
        // transcript — incomplete partial and Retry included — without
        // clearing or reloading anything.
        for (label, icon, page) in [
            ("Chat", Symbol::Message, Page::Chat),
            ("Models", Symbol::ViewAll, Page::Models),
            ("Monitor", Symbol::ShowResults, Page::Monitor),
            ("Settings", Symbol::Setting, Page::Settings),
        ] {
            foot.push(self.nav_item(label, icon, page, rail, context));
        }
        let foot_panel = View::from(
            Border::new()
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, theme::HAIRLINE, 0.0, 0.0))
                .padding(Thickness::new(theme::SP_12, theme::SP_12, theme::SP_12, theme::SP_16))
                .content(vstack(theme::SP_4, foot)),
        );

        View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, 0.0, theme::HAIRLINE, 0.0))
                .content(View::from(
                    Grid::new()
                        .rows([
                            GridLength::Auto,
                            GridLength::Star(1.0),
                            GridLength::Auto,
                        ])
                        .children((
                            cell_at(self.sidebar_header(context), 0, 0),
                            cell_at(scroll, 1, 0),
                            cell_at(foot_panel, 2, 0),
                        )),
                )),
        )
    }

    /// One chat row in the sidebar (`.navsession`): the title plus a relative
    /// last-active stamp under it (issue #54).
    fn session_row(&self, i: usize, s: &SessionSummary, context: &mut ViewContext<Self>) -> View {
        // Issue #64: while this row's rename editor is open it replaces the
        // row content.
        if self.renaming.as_deref() == Some(s.id.as_str()) {
            return self.session_rename_row(context);
        }
        let current = self.page == Page::Chat
            && self
                .current_session
                .as_ref()
                .is_some_and(|c| c.id == s.id);
        let title = View::from(
            TextBlock::new()
                .text(s.title.clone())
                .font_family(theme::FONT_UI)
                .font_size(theme::FS_BODY)
                .foreground(if current { theme::INK } else { theme::INK_MUTED })
                .font_weight(if current {
                    FontWeight::SEMI_BOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_trimming(TextTrimming::CharacterEllipsis)
                .vertical_alignment(VerticalAlignment::Center),
        );
        let stamp = View::from(
            TextBlock::new()
                .text(relative_time(s.at, now_unix()))
                .font_family(theme::FONT_UI)
                .font_size(theme::FS_CAPTION)
                .foreground(theme::INK_MUTED)
                .text_trimming(TextTrimming::CharacterEllipsis),
        );
        let open = View::from(
            Button::new()
                .content(vstack(1.0, vec![title, stamp]))
                .height(theme::H_PROMINENT)
                .padding(Thickness::new(theme::SP_8, 0.0, theme::SP_8, 0.0))
                .horizontal_content_alignment(HorizontalAlignment::Left)
                .resource_overrides(theme::session_resources())
                .background(if current {
                    theme::SURFACE_2
                } else {
                    Color::transparent()
                })
                .on_click(context.message(Msg::OpenSession(i))),
        );
        // Issue #64: pencil opens the inline rename editor for this row.
        let rename = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(Symbol::Edit)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .width(theme::H_CONTROL)
                .height(theme::H_CONTROL)
                .padding(Thickness::uniform(0.0))
                .resource_overrides(theme::icon_resources())
                .vertical_alignment(VerticalAlignment::Center)
                .on_click(context.message(Msg::AskRenameSessionAt(i))),
        );
        // Issue #9: the delete button is revealed on row hover (Basalt
        // parity) and stays visible on the current chat's row. reactor
        // 0.101 Buttons expose no pointer events — only `on_click` — but
        // `Border` has `on_pointer_entered`/`on_pointer_exited`
        // (generated_declarations.rs), natively wired to WinUI's
        // PointerEntered/PointerExited. WinUI raises those on a
        // hit-test-visible parent once when the pointer enters its bounds
        // (even over a child) and does not re-fire them when moving
        // between children, so a Border wrapping the row tracks row hover.
        // The background must be non-null (transparent qualifies): a null
        // background is not hit-test visible and the events never fire.
        // The button stays in the tree at opacity 0 — stable row layout,
        // no reflow on hover — with hit-testing disabled so it cannot be
        // clicked while hidden.
        let revealed =
            delete_revealed(self.hovered_session.as_deref(), current, s.id.as_str());
        let delete = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(Symbol::Delete)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .width(theme::H_CONTROL)
                .height(theme::H_CONTROL)
                .padding(Thickness::uniform(0.0))
                .resource_overrides(theme::icon_resources())
                .vertical_alignment(VerticalAlignment::Center)
                .opacity(if revealed { 1.0 } else { 0.0 })
                .is_hit_test_visible(revealed)
                .on_click(context.message(Msg::AskDeleteSessionAt(i))),
        );
        let row = View::from(
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Auto, GridLength::Auto])
                .children((cell(open, 0), cell(rename, 1), cell(delete, 2))),
        );
        let enter_id = s.id.clone();
        let leave_id = s.id.clone();
        View::from(
            Border::new()
                .background(Color::transparent())
                .on_pointer_entered(
                    context.callback(move |_: PointerEventInfo| {
                        Msg::SessionHoverEnter(enter_id.clone())
                    }),
                )
                .on_pointer_exited(
                    context.callback(move |_: PointerEventInfo| {
                        Msg::SessionHoverLeave(leave_id.clone())
                    }),
                )
                .content(row),
        )
    }

    /// Issue #64: the inline rename editor for one sidebar row — a TextBox
    /// seeded with the current title, Save/Cancel buttons and inline
    /// feedback for a rejected (empty) title or a failed save. Enter
    /// commits, Escape cancels. Reached only for the row whose session id
    /// matches `self.renaming`, so a list refresh mid-edit cannot redirect
    /// it to another row.
    fn session_rename_row(&self, context: &mut ViewContext<Self>) -> View {
        let commit = context.message(Msg::RenameCommit);
        let cancel = context.message(Msg::RenameCancel);
        let field = View::from(
            Border::new()
                .on_preview_key_down(RoutedCallback::new(move |info: KeyEventInfo| {
                    if info.key == VirtualKey::ENTER {
                        commit.call(());
                        true
                    } else if info.key == VirtualKey::ESCAPE {
                        cancel.call(());
                        true
                    } else {
                        false
                    }
                }))
                .content(View::from(
                    TextBox::new()
                        .text(self.rename_text.clone())
                        .placeholder_text("Chat title")
                        .background(theme::SURFACE)
                        .border_brush(theme::LINE)
                        .border_thickness(Thickness::uniform(1.5))
                        .corner_radius(CornerRadius::uniform(theme::R_CONTROL))
                        .padding(Thickness::new(10.0, 4.0, 10.0, 4.0))
                        .on_text_changed(
                            context.callback(|t: Rc<str>| Msg::RenameText(t.to_string())),
                        ),
                )),
        );
        let mut stack = vec![field];
        if let Some(e) = &self.rename_error {
            stack.push(View::from(
                TextBlock::new()
                    .text(e.clone())
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_CAPTION)
                    .foreground(theme::WARN)
                    .text_wrapping(TextWrapping::Wrap),
            ));
        }
        let save = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(Symbol::Save)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .width(28.0)
                .height(28.0)
                .padding(Thickness::uniform(0.0))
                .resource_overrides(theme::icon_resources())
                .vertical_alignment(VerticalAlignment::Center)
                .on_click(context.message(Msg::RenameCommit)),
        );
        let cancel_button = View::from(
            Button::new()
                .content(View::from(
                    SymbolIcon::new()
                        .symbol(Symbol::Cancel)
                        .vertical_alignment(VerticalAlignment::Center),
                ))
                .width(28.0)
                .height(28.0)
                .padding(Thickness::uniform(0.0))
                .resource_overrides(theme::icon_resources())
                .vertical_alignment(VerticalAlignment::Center)
                .on_click(context.message(Msg::RenameCancel)),
        );
        View::from(
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Auto, GridLength::Auto])
                .children((
                    cell(vstack(2.0, stack), 0),
                    cell(save, 1),
                    cell(cancel_button, 2),
                )),
        )
    }

    /// Sidebar navigation item (`.navitem`).
    fn nav_item(
        &self,
        label: &str,
        icon: Symbol,
        page: Page,
        rail: bool,
        context: &mut ViewContext<Self>,
    ) -> View {
        let active = self.page == page;
        let content = if rail {
            View::from(
                SymbolIcon::new()
                    .symbol(icon)
                    .vertical_alignment(VerticalAlignment::Center),
            )
        } else {
            hrow(
                theme::SP_12,
                vec![
                    View::from(
                        SymbolIcon::new()
                            .symbol(icon)
                            .vertical_alignment(VerticalAlignment::Center),
                    ),
                    theme::text(
                        label,
                        theme::FS_BODY,
                        if active { theme::INK } else { theme::INK_SOFT },
                        if active {
                            FontWeight::SEMI_BOLD
                        } else {
                            FontWeight::MEDIUM
                        },
                    ),
                ],
            )
        };
        let button = View::from(
            Button::new()
                .content(content)
                .height(theme::H_PROMINENT)
                .padding(Thickness::new(theme::SP_8, 0.0, theme::SP_8, 0.0))
                .horizontal_content_alignment(if rail {
                    HorizontalAlignment::Center
                } else {
                    HorizontalAlignment::Left
                })
                .resource_overrides(theme::nav_resources())
                .background(if active {
                    theme::SURFACE_2
                } else {
                    Color::transparent()
                })
                .on_click(context.message(Msg::SetPage(page))),
        );
        if rail {
            View::from(
                Grid::new()
                    .children((cell(button, 0),))
                    .horizontal_alignment(HorizontalAlignment::Center),
            )
        } else {
            button
        }
    }
}

impl Root {
    // ----- preview pane -----

    fn preview_column(&self, context: &mut ViewContext<Self>) -> View {
        let title = View::from(
            TextBlock::new()
                .text(if self.preview_title.is_empty() {
                    "Preview".to_string()
                } else {
                    self.preview_title.clone()
                })
                .font_family(theme::FONT_UI)
                .font_size(theme::FS_CAPTION)
                .foreground(theme::INK_SOFT)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .vertical_alignment(VerticalAlignment::Center),
        );
        let buttons = hrow(
            theme::SP_4,
            vec![
                theme::icon_button(
                    View::from(
                        SymbolIcon::new()
                            .symbol(Symbol::Refresh)
                            .vertical_alignment(VerticalAlignment::Center),
                    ),
                    context.message(Msg::RefreshPreview),
                ),
                theme::icon_button(
                    View::from(
                        SymbolIcon::new()
                            .symbol(Symbol::Globe)
                            .vertical_alignment(VerticalAlignment::Center),
                    ),
                    context.message(Msg::OpenInBrowser),
                ),
                theme::icon_button(
                    View::from(
                        SymbolIcon::new()
                            .symbol(Symbol::Cancel)
                            .vertical_alignment(VerticalAlignment::Center),
                    ),
                    context.message(Msg::ClosePreview),
                ),
            ],
        );
        let toolbar = View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, 0.0, 0.0, theme::HAIRLINE))
                .height(theme::H_PROMINENT)
                .padding(Thickness::new(theme::SP_12, 0.0, theme::SP_8, 0.0))
                .content(View::from(
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto])
                        .children((cell(title, 0), cell(buttons, 1))),
                )),
        );
        // Issue #63: while WebView2 init is stalled (issue #1 — NOT fixed
        // here) past the user-facing threshold, an inline notice covers the
        // black pane and promotes Open in browser. The WebView2 stays
        // MOUNTED underneath (appended sibling in the same grid cell, so
        // reactor's reconciliation leaves its element untouched) and the
        // background init retry keeps running — the notice dismisses itself
        // when init succeeds.
        let mut body = vec![
            cell_at(toolbar, 0, 0),
            cell_at(
                View::from(WebView2::new().element_ref(self.preview.element_ref())),
                1,
                0,
            ),
        ];
        if self.preview_notice_shown {
            body.push(cell_at(self.preview_notice(context), 1, 0));
        }
        View::from(
            Grid::new()
                .rows([GridLength::Auto, GridLength::Star(1.0)])
                .children(body),
        )
    }

    /// Issue #63: the inline fallback notice shown inside the preview pane
    /// while WebView2 init is stalled (issue #1 — this issue deliberately
    /// does not fix the init itself). Promotes the Open-in-browser action,
    /// which shares the #62 helper and now writes a unique temp file per
    /// artifact content. Rendered only while `preview_notice_shown`;
    /// disappears when init succeeds (code-level only on machines where
    /// init never completes — issue #1).
    fn preview_notice(&self, context: &mut ViewContext<Self>) -> View {
        let globe = View::from(
            FontIcon::new()
                .glyph("\u{E774}")
                .font_size(theme::ICON_INLINE)
                .foreground(theme::ACCENT_INK)
                .vertical_alignment(VerticalAlignment::Center),
        );
        View::from(
            Border::new()
                .background(theme::SURFACE)
                .padding(Thickness::new(24.0, 24.0, 24.0, 24.0))
                .content(View::from(
                    StackPanel::new()
                        .spacing(12.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center)
                        .children(vec![
                            theme::text(
                                "Live preview unavailable on this system",
                                theme::FS_BODY,
                                theme::INK,
                                FontWeight::SEMI_BOLD,
                            ),
                            View::from(
                                TextBlock::new()
                                    .text(
                                        "WebView2 initialization has not completed (known issue #1). \
                                         Use Open in browser to view this artifact.",
                                    )
                                    .font_family(theme::FONT_UI)
                                    .font_size(theme::FS_CAPTION)
                                    .foreground(theme::INK_SOFT)
                                    .text_wrapping(TextWrapping::Wrap)
                                    .text_alignment(TextAlignment::Center),
                            ),
                            theme::primary_button(
                                hrow(
                                    6.0,
                                    vec![
                                        globe,
                                        theme::text(
                                            "Open in browser",
                                            theme::FS_BODY,
                                            theme::ACCENT_INK,
                                            FontWeight::SEMI_BOLD,
                                        ),
                                    ],
                                ),
                                context.message(Msg::OpenInBrowser),
                            ),
                        ]),
                )),
        )
    }

    // ----- chat page -----

    /// Issue #66: the new-chat empty state — a short heading plus one card
    /// per [`SUGGESTIONS`] entry, replacing the single muted line. A card
    /// click prefills the composer (`Msg::Suggestion`); it never sends.
    fn empty_state_view(&self, context: &mut ViewContext<Self>) -> View {
        let cards: Vec<View> = SUGGESTIONS
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                View::from(
                    Button::new()
                        .content(theme::text(*label, theme::FS_BODY, theme::INK, FontWeight::MEDIUM))
                        .padding(Thickness::new(16.0, 10.0, 16.0, 10.0))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .resource_overrides(theme::secondary_resources())
                        .on_click(context.message(Msg::Suggestion(i))),
                )
            })
            .collect();
        View::from(
            Border::new()
                .max_width(720.0)
                .margin(Thickness::new(40.0, 40.0, 40.0, 0.0))
                .content(vstack(
                    12.0,
                    vec![
                        theme::strong("Start a new chat"),
                        theme::text(
                            "Send a message, or pick a suggestion to prefill the composer:",
                            theme::FS_CAPTION,
                            theme::INK_MUTED,
                            FontWeight::NORMAL,
                        ),
                        vstack(8.0, cards),
                    ],
                )),
        )
    }

    fn chat_column(&self, context: &mut ViewContext<Self>) -> View {
        let transcript: Vec<View> = self
            .messages
            .iter()
            .enumerate()
            .map(|(i, m)| self.message_view(i, m, context))
            .collect();
        let transcript = if transcript.is_empty() {
            // Issue #66: in a fresh new chat the suggestion block REPLACES
            // the single muted line — it hides once text is typed or a
            // message is sent, and the old line does not come back (the
            // composer already holds the draft). The muted line is kept only
            // for the open-session edge case (an existing session whose
            // transcript is empty), preserving the old behavior there.
            if empty_state_visible(
                self.messages.len(),
                &self.composer,
                self.current_session.is_some(),
            ) {
                vec![self.empty_state_view(context)]
            } else if self.current_session.is_some() {
                vec![View::from(
                    TextBlock::new()
                        .text("Send a message to start chatting.")
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_BODY)
                        .foreground(theme::INK_MUTED)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .margin(Thickness::uniform(theme::SP_40)),
                )]
            } else {
                Vec::new()
            }
        } else {
            transcript
        };

        // Issue #108 (epic #103 child 4/5, user points 7/9/10; orchestrator
        // default comment 1921): the composer is two rows — the input on top
        // and a control row BELOW it carrying the dropdown, the model title
        // and an arrow-only send button.
        let loaded_id = self.loaded_model().map(|m| m.id.as_str());
        let send_button = if self.generating {
            theme::secondary_button(
                theme::text("Stop", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                context.message(Msg::Stop),
            )
        } else {
            // Point 9: arrow icon only, the "Send" text is removed. Built
            // directly instead of via theme::primary_button so the explicit
            // automation_name can be attached (issue #90 pattern: icon-only
            // content propagates no UIA name, and send must stay UIA and
            // keyboard reachable); primary_resources keep the accent look.
            // The glyph is the same Segoe MDL2 Send glyph Symbol::Send maps
            // to; FontIcon is kept because reactor 0.101's SymbolIcon
            // exposes no font_size/foreground (#76 sizing conventions).
            View::from(
                Button::new()
                    .content(View::from(
                        FontIcon::new()
                            .glyph("\u{E724}")
                            .font_size(theme::ICON_INLINE)
                            .foreground(theme::ACCENT_INK)
                            .vertical_alignment(VerticalAlignment::Center),
                    ))
                    .padding(Thickness::new(theme::SP_16, 0.0, theme::SP_16, 0.0))
                    .height(theme::H_PROMINENT)
                    .resource_overrides(theme::primary_resources())
                    .automation_name("Send message")
                    .on_click(context.message(Msg::Send)),
            )
        };
        let preset_names: Vec<String> = PRESETS.iter().map(|(n, _, _)| n.to_string()).collect();
        // Point 10 + the default: control row = [dropdown] [model title]
        // .... [send arrow]. Fresh-grep note (HEAD 8c6343ad): this ComboBox
        // is the sampling-preset picker (Msg::Preset over PRESETS —
        // Default/Greedy/Balanced/Creative), NOT a model picker; the model
        // picker (Msg::PickModel) lives in the 64px header and is out of
        // scope here. Kept as a dropdown per the default; the automation_name
        // makes it UIA-findable and says what the box actually is.
        let composer_bar = View::from(
            Grid::new()
                .columns([
                    GridLength::Auto,
                    GridLength::Auto,
                    GridLength::Star(1.0),
                    GridLength::Auto,
                ])
                .children((
                    cell(
                        View::from(
                            ComboBox::new()
                                .items_source(preset_names)
                                .selected_index(Some(self.preset))
                                .width(140.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .automation_name("Sampling preset")
                                .on_selection_changed(
                                    context.callback(|i: Option<usize>| Msg::Preset(i)),
                                ),
                        ),
                        0,
                    ),
                    cell(
                        View::from(
                            TextBlock::new()
                                .text(composer_model_label(loaded_id))
                                .font_family(theme::FONT_UI)
                                .font_size(theme::FS_CAPTION)
                                .foreground(if loaded_id.is_some() {
                                    theme::INK_SOFT
                                } else {
                                    theme::INK_MUTED
                                })
                                .vertical_alignment(VerticalAlignment::Center)
                                .margin(Thickness::new(theme::SP_8, 0.0, 0.0, 0.0)),
                        ),
                        1,
                    ),
                    cell(View::from(TextBlock::new().text("")), 2),
                    cell(send_button, 3),
                )),
        );
        // Issue #52: Enter sends, Shift+Enter inserts a newline. reactor
        // 0.101's TextBox exposes no key-down event of its own, so the Enter
        // key is observed on a Border wrapping only the composer TextBox (key
        // events bubble from the focused TextBox; the preset dropdown and the
        // Send/Stop button are siblings outside this Border and never reach
        // these handlers). The handlers only observe and queue messages — they
        // never mark the event handled — so the TextBox keeps its native
        // behavior and the update loop converts the inserted newline into a
        // send (see `Msg::ComposerEnterUp`).
        let enter_down = context.callback(|shift: bool| Msg::ComposerEnterDown(shift));
        let enter_up = context.callback(|shift: bool| Msg::ComposerEnterUp(shift));
        let composer_input = View::from(
            Border::new()
                .on_preview_key_down(RoutedCallback::new(move |info: KeyEventInfo| {
                    if info.key == VirtualKey::ENTER {
                        enter_down.call(info.modifiers.contains(InputModifiers::SHIFT));
                    }
                    false
                }))
                .on_key_up(RoutedCallback::new(move |info: KeyEventInfo| {
                    if info.key == VirtualKey::ENTER {
                        enter_up.call(info.modifiers.contains(InputModifiers::SHIFT));
                    }
                    false
                }))
                .content(View::from(
                    TextBox::new()
                        // Issue #108 (point 7): the placeholder carries the
                        // model label — see composer_placeholder.
                        .placeholder_text(composer_placeholder(loaded_id))
                        .accepts_return(true)
                        .text(self.composer.clone())
                        // Issue #66: focus handle so a suggestion card click
                        // can return keyboard focus to the composer.
                        .element_ref(&self.composer_focus)
                        .background(Color::transparent())
                        .border_thickness(Thickness::uniform(0.0))
                        .padding(Thickness::new(theme::SP_8, theme::SP_4, theme::SP_8, theme::SP_4))
                        .on_text_changed(
                            context.callback(|s: Rc<str>| Msg::Composer(s.to_string())),
                        ),
                )),
        );
        let composer = View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::uniform(theme::HAIRLINE))
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                // Issue #72: 10->SP_12 (stock WinUI ~12px control padding);
                // with the TextBox vertical padding 6->SP_4 above, the combined
                // vertical inset stays 16px so the text does not move.
                .padding(Thickness::uniform(theme::SP_12))
                .margin(Thickness::new(theme::SP_24, 0.0, theme::SP_24, theme::SP_20))
                .content(vstack(theme::SP_8, vec![composer_input, composer_bar])),
        );

        View::from(
            Grid::new()
                .rows([GridLength::Star(1.0), GridLength::Auto])
                .children((
                    cell_at(
                        View::from(
                            // Issue #53: ScrollView, not ScrollViewer — reactor
                            // 0.101's ScrollViewer exposes no programmatic
                            // scroll API, while ScrollView's ElementRef offers
                            // observe_view (metrics) and request_scroll_to.
                            // Anchor ratios NaN disable WinUI's built-in
                            // anchoring so the follow logic owns the offset.
                            ScrollView::new()
                                .content_orientation(ScrollingContentOrientation::Vertical)
                                .vertical_scroll_bar_visibility(
                                    ScrollingScrollBarVisibility::Visible,
                                )
                                .horizontal_scroll_bar_visibility(
                                    ScrollingScrollBarVisibility::Hidden,
                                )
                                .vertical_anchor_ratio(f64::NAN)
                                .horizontal_anchor_ratio(f64::NAN)
                                .element_ref(self.transcript_scroll.element_ref())
                                .content(
                                    Border::new()
                                        .padding(Thickness::new(theme::SP_24, theme::SP_24, theme::SP_24, theme::SP_12))
                                        .content(vstack(theme::SP_16, transcript)),
                                ),
                        ),
                        0,
                        0,
                    ),
                    cell_at(composer, 1, 0),
                )),
        )
    }

    fn message_view(&self, index: usize, m: &UiMessage, context: &mut ViewContext<Self>) -> View {
        if m.role == "user" {
            let bubble = View::from(
                Border::new()
                    .background(theme::ACCENT)
                    // Issue #72 / epic O3: asymmetric tail kept on the token
                    // scale - R_CONTAINER body, R_SMALL tail (bottom-right for
                    // the right-aligned user bubble).
                    .corner_radius(CornerRadius::new(theme::R_CONTAINER, theme::R_CONTAINER, theme::R_SMALL, theme::R_CONTAINER))
                    .padding(Thickness::new(theme::SP_16, theme::SP_12, theme::SP_16, theme::SP_12))
                    .max_width(720.0)
                    .content(View::from(
                        TextBlock::new()
                            .text(m.content.clone())
                            .font_family(theme::FONT_UI)
                            .font_size(theme::FS_BODY)
                            .foreground(theme::ACCENT_INK)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(true),
                    )),
            );
            // Right-aligned like `.st-msg--user`; issue #65 adds the subtle
            // action row (Copy) under the bubble, right-aligned to match.
            let actions = self.message_actions(index, m, context, true);
            return View::from(
                Grid::new()
                    .columns([GridLength::Star(1.0), GridLength::Auto])
                    .children((
                        cell(View::from(TextBlock::new().text("")), 0),
                        cell(vstack(2.0, vec![bubble, actions]), 1),
                    )),
            );
        }

        // Issue #67: the bubble's block order is planned by the pure
        // blockplan module (unit-tested there, including interleaved
        // prose/fence/artifact ordering); this loop only maps each planned
        // item to its widget, exactly as the inline assembly did.
        let hint = empty_reply_hint(self.generating, self.waiting);
        let mut blocks: Vec<View> = Vec::new();
        for planned in blockplan::plan_message_blocks(&m.content, m.has_thoughts(), hint) {
            let block = match planned {
                PlannedBlock::Thoughts => {
                    // Issue #59: collapsible Thoughts section instead of the raw
                    // `thoughts:` line.
                    blocks.push(self.thoughts_view(index, m, context));
                    continue;
                }
                PlannedBlock::Hint(text) => {
                    blocks.push(theme::text(text, theme::FS_BODY, theme::INK_MUTED, FontWeight::NORMAL));
                    continue;
                }
                PlannedBlock::Markdown(b) => b,
            };
            blocks.push(match block {
                Block::Paragraph(t) | Block::Bullet(t) | Block::Ordered(t) => {
                    let InlineText { rich, has_link } = t;
                    View::from(
                        RichTextBlock::new()
                            .paragraphs(rich)
                            .text_wrapping(TextWrapping::Wrap)
                            // WinUI hyperlinks get no clicks while text
                            // selection is on (microsoft-ui-xaml#6215).
                            .is_text_selection_enabled(!has_link),
                    )
                }
                Block::NestedBullet(t) => {
                    let InlineText { rich, has_link } = t;
                    View::from(
                        RichTextBlock::new()
                            .paragraphs(rich)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(!has_link)
                            // One nesting level: indent under the parent item.
                            .margin(Thickness::new(theme::SP_24, 0.0, 0.0, 0.0)),
                    )
                }
                Block::Quote(t) => {
                    let InlineText { rich, has_link } = t;
                    View::from(
                        Border::new()
                            // Left accent border marks the quote; RichTextRun
                            // has no color lever, so the quoted text is muted
                            // with opacity instead of a foreground brush.
                            .border_brush(theme::ACCENT)
                            .border_thickness(Thickness::new(theme::SP_4, 0.0, 0.0, 0.0))
                            .padding(Thickness::new(theme::SP_8, theme::R_SMALL, theme::SP_8, theme::R_SMALL))
                            .margin(Thickness::new(0.0, theme::SP_4, 0.0, theme::SP_4))
                            .content(View::from(
                                RichTextBlock::new()
                                    .paragraphs(rich)
                                    .text_wrapping(TextWrapping::Wrap)
                                    .is_text_selection_enabled(!has_link)
                                    .opacity(0.75),
                            )),
                    )
                }
                Block::Header(t, size) => {
                    let InlineText { rich, has_link } = t;
                    View::from(
                        RichTextBlock::new()
                            .paragraphs(rich)
                            // Issue #75 ruling A: `size` is theme::MD_H1/H2/H3
                            // from markdown.rs — named content-typography
                            // exceptions, sizes unchanged (20/18/16).
                            .font_size(size)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(!has_link),
                    )
                }
                Block::Code(c) => {
                    // Issue #58: card with a header row — language badge on
                    // the left, Copy button on the right — over the dark
                    // Cascadia Code body (issue #75: was Consolas). The copy
                    // text travels in the message so the clipboard side
                    // effect stays in `update`.
                    let badge = if c.lang.is_empty() {
                        // Neutral badge for a fence without a language.
                        View::from(
                            TextBlock::new()
                                .text(c.badge_label())
                                .font_family(theme::FONT_UI)
                                .font_size(theme::FS_CAPTION)
                                .foreground(theme::INK_MUTED)
                                .font_weight(FontWeight::SEMI_BOLD)
                                .vertical_alignment(VerticalAlignment::Center),
                        )
                    } else {
                        View::from(
                            Border::new()
                                .background(theme::ACCENT_TINT)
                                // Issue #72 / epic O4: lang badge keeps the pill
                                // shape via r_pill(height) (the #71 status_pill
                                // pattern); SP_20 matches its natural height and
                                // R_SMALL vertical padding keeps the 11px label
                                // unclipped inside the fixed height.
                                .corner_radius(CornerRadius::uniform(theme::r_pill(theme::SP_20)))
                                .height(theme::SP_20)
                                .padding(Thickness::new(theme::SP_8, theme::R_SMALL, theme::SP_8, theme::R_SMALL))
                                .vertical_alignment(VerticalAlignment::Center)
                                .content(theme::text(
                                    c.badge_label(),
                                    theme::FS_CAPTION,
                                    theme::ACCENT_TEXT,
                                    FontWeight::SEMI_BOLD,
                                )),
                        )
                    };
                    let code = c.code.clone();
                    let copy = theme::secondary_button(
                        theme::text("Copy", theme::FS_CAPTION, theme::INK, FontWeight::SEMI_BOLD),
                        context.callback(move |()| Msg::CopyCode(code.clone())),
                    );
                    View::from(
                        Border::new()
                            .background(Color::rgb(0x0a, 0x0c, 0x0e))
                            .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                            .margin(Thickness::new(0.0, theme::SP_4, 0.0, theme::SP_4))
                            .content(vstack(
                                0.0,
                                vec![
                                    View::from(
                                        Border::new()
                                            .border_brush(theme::LINE)
                                            .border_thickness(Thickness::new(0.0, 0.0, 0.0, theme::HAIRLINE))
                                            .padding(Thickness::new(theme::SP_12, theme::SP_4, theme::SP_12, theme::SP_4))
                                            .content(View::from(
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Auto,
                                                        GridLength::Star(1.0),
                                                        GridLength::Auto,
                                                    ])
                                                    .column_spacing(theme::SP_12)
                                                    .children((
                                                        cell(badge, 0),
                                                        cell(
                                                            View::from(TextBlock::new().text("")),
                                                            1,
                                                        ),
                                                        cell(copy, 2),
                                                    )),
                                            )),
                                    ),
                                    View::from(
                                        Border::new()
                                            .padding(Thickness::new(theme::SP_12, theme::SP_8, theme::SP_12, theme::SP_12))
                                            .content(View::from(
                                                TextBlock::new()
                                                    .text(c.code)
                                                    .font_family(theme::FONT_CODE)
                                                    .font_size(theme::FS_CODE)
                                                    .foreground(Color::rgb(0xe6, 0xe9, 0xec))
                                                    .text_wrapping(TextWrapping::Wrap),
                                            )),
                                    ),
                                ],
                            )),
                    )
                }
                Block::Table(t) => {
                    // Issue #57: monospace aligned grid (the rendering spike
                    // picked this over stacked label:value rows; see the
                    // spike notes). One Cascadia Code TextBlock per row
                    // (issue #75: was Consolas) — the
                    // header bold, a box-drawing rule under it, body rows
                    // regular. Wrap stays on: a row over the column cap
                    // wraps with misaligned continuation lines rather than
                    // clipping unreachably (the transcript scrolls
                    // vertically only).
                    let grid = markdown::table_grid(&t);
                    let row = |text: String, bold: bool, color: Color| {
                        let mut tb = TextBlock::new()
                            .text(text)
                            .font_family(theme::FONT_CODE)
                            .font_size(theme::FS_CODE)
                            .foreground(color)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(true);
                        if bold {
                            // Issue #75 ruling C: BOLD kept as a documented
                            // exception at code-emphasis sites — Cascadia Code
                            // registers only Regular here, so SEMI_BOLD would
                            // likely render plain Regular (losing emphasis)
                            // while BOLD renders faux-bold. QA verifies the
                            // rendering in phase 2.
                            tb = tb.font_weight(FontWeight::BOLD);
                        }
                        View::from(tb)
                    };
                    let mut rows = vec![
                        row(grid.header, true, theme::INK),
                        row(grid.rule, false, theme::INK_MUTED),
                    ];
                    rows.extend(
                        grid.rows
                            .into_iter()
                            .map(|r| row(r, false, theme::INK_SOFT)),
                    );
                    View::from(
                        Border::new()
                            .background(theme::SURFACE_2)
                            .border_brush(theme::LINE)
                            .border_thickness(Thickness::uniform(theme::HAIRLINE))
                            .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                            .padding(Thickness::new(theme::SP_8, theme::SP_8, theme::SP_8, theme::SP_8))
                            .margin(Thickness::new(0.0, theme::SP_4, 0.0, theme::SP_4))
                            .content(vstack(2.0, rows)),
                    )
                }
                Block::Artifact(a) => self.artifact_card(&a, context),
            });
        }
        // Issue #61: a failed partial reply gets a muted amber border —
        // distinct from the normal line border, softer than danger red.
        let border = if m.status == ReplyStatus::Incomplete {
            theme::WARN
        } else {
            theme::LINE
        };
        let bubble = View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(border)
                .border_thickness(Thickness::uniform(theme::HAIRLINE))
                // Issue #72 / epic O3: asymmetric tail kept on the token
                // scale - R_CONTAINER body, R_SMALL tail (bottom-left for the
                // left-aligned assistant bubble).
                .corner_radius(CornerRadius::new(theme::R_CONTAINER, theme::R_CONTAINER, theme::R_CONTAINER, theme::R_SMALL))
                .padding(Thickness::new(theme::SP_16, theme::SP_12, theme::SP_16, theme::SP_12))
                .max_width(720.0)
                .content(vstack(theme::SP_8, blocks)),
        );
        // Issue #60/#61: footer under the reply bubble — the live
        // elapsed/tok-s indicator while this message streams, the
        // "incomplete" marker plus Retry on a failed partial, else the
        // stored caption (finish reason + token count, or stopped after N).
        let streaming =
            is_streaming_message(self.generating, self.messages.len(), index, &m.role);
        let mut column = vec![bubble];
        let caption_block = |text: String| {
            View::from(
                TextBlock::new()
                    .text(text)
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_CAPTION)
                    .foreground(theme::INK_MUTED)
                    .margin(Thickness::new(theme::SP_8, theme::SP_4, 0.0, 0.0)),
            )
        };
        match reply_footer(streaming, m.status, m.caption.is_some()) {
            ReplyFooter::Live => {
                if let Some(text) = self.live_indicator() {
                    column.push(caption_block(text));
                }
            }
            ReplyFooter::Incomplete => {
                let mut row = vec![View::from(
                    TextBlock::new()
                        .text(incomplete_caption())
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_CAPTION)
                        .foreground(theme::INK_MUTED)
                        .vertical_alignment(VerticalAlignment::Center),
                )];
                if retry_offered(self.generating, self.waiting, self.messages.len(), index, m) {
                    row.push(theme::secondary_button(
                        theme::text("Retry", theme::FS_CAPTION, theme::INK, FontWeight::SEMI_BOLD),
                        context.callback(move |()| Msg::Retry(index)),
                    ));
                }
                column.push(View::from(
                    StackPanel::new()
                        .spacing(theme::SP_8)
                        .orientation(Orientation::Horizontal)
                        .children(row)
                        .margin(Thickness::new(theme::SP_8, theme::SP_4, 0.0, 0.0)),
                ));
            }
            ReplyFooter::Caption => {
                if let Some(text) = m.caption.clone() {
                    column.push(caption_block(text));
                }
            }
            ReplyFooter::None => {}
        }
        // Issue #65: subtle action row under the reply and its footer —
        // Copy on any message; Regenerate only where regenerate_offered
        // holds (last assistant reply, idle, not waking).
        column.push(self.message_actions(index, m, context, false));
        // Left-aligned like `.st-msg--assistant`.
        View::from(
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0)])
                .children((
                    cell(vstack(2.0, column), 0),
                    cell(View::from(TextBlock::new().text("")), 1),
                )),
        )
    }

    /// Issue #65: the subtle action row under a message bubble — Copy on
    /// any message ([`copy_text_for`]); Regenerate only where
    /// [`regenerate_offered`] holds. Small muted text buttons in the #59
    /// Thoughts-header style (transparent background, hover surface, muted
    /// foreground). Right-aligned under user bubbles, left-aligned under
    /// assistant replies. Copy stays visible on the in-flight placeholder
    /// too: it copies the partial text on screen at click time.
    fn message_actions(
        &self,
        index: usize,
        m: &UiMessage,
        context: &mut ViewContext<Self>,
        right_aligned: bool,
    ) -> View {
        let mut row = vec![View::from(
            Button::new()
                .content(theme::text(
                    "Copy",
                    theme::FS_CAPTION,
                    theme::INK_MUTED,
                    FontWeight::SEMI_BOLD,
                ))
                .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                .resource_overrides(theme::session_resources())
                .on_click(context.callback(move |()| Msg::CopyMessage(index))),
        )];
        if regenerate_offered(
            self.generating,
            self.waiting,
            self.messages.len(),
            index,
            m,
        ) {
            row.push(View::from(
                Button::new()
                    .content(theme::text(
                        "Regenerate",
                        theme::FS_CAPTION,
                        theme::INK_MUTED,
                        FontWeight::SEMI_BOLD,
                    ))
                    .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                    .resource_overrides(theme::session_resources())
                    .on_click(context.callback(move |()| Msg::Regenerate(index))),
            ));
        }
        let mut panel = StackPanel::new()
            .spacing(4.0)
            .orientation(Orientation::Horizontal)
            .children(row)
            .margin(Thickness::new(6.0, 0.0, 0.0, 0.0));
        if right_aligned {
            panel = panel.horizontal_alignment(HorizontalAlignment::Right);
        }
        View::from(panel)
    }

    /// Issue #59: the collapsible Thoughts section above an assistant reply.
    /// A header row (chevron + "Thoughts", muted) toggles the body on click.
    /// Expanded while this message is the in-flight reply, collapsed once
    /// Done arrives, unless the user pinned a state by clicking the header.
    /// While streaming the body follows new reasoning tokens because every
    /// poll drain re-renders the transcript.
    fn thoughts_view(&self, index: usize, m: &UiMessage, context: &mut ViewContext<Self>) -> View {
        let streaming =
            is_streaming_message(self.generating, self.messages.len(), index, &m.role);
        let expanded = m.thoughts.expanded(streaming);
        // Issue #76: chevrons render from Segoe Fluent Icons (FontIcon
        // default font family = SymbolThemeFontFamily on Win11): U+E70D
        // ChevronDown (expanded) / U+E70E ChevronUp (collapsed), replacing
        // the former Segoe UI text triangles U+25BC/U+25B2 at 9px.
        let chevron = if expanded { "\u{E70D}" } else { "\u{E70E}" };
        let header = View::from(
            Button::new()
                .content(hrow(
                    6.0,
                    vec![
                        View::from(
                            FontIcon::new()
                                .glyph(chevron)
                                .font_size(theme::ICON_INLINE)
                                .foreground(theme::INK_MUTED)
                                .vertical_alignment(VerticalAlignment::Center),
                        ),
                        theme::text("Thoughts", theme::FS_CAPTION, theme::INK_MUTED, FontWeight::SEMI_BOLD),
                    ],
                ))
                .padding(Thickness::new(6.0, 3.0, 10.0, 3.0))
                .horizontal_alignment(HorizontalAlignment::Left)
                .horizontal_content_alignment(HorizontalAlignment::Left)
                .resource_overrides(theme::nav_resources())
                .on_click(context.callback(move |()| Msg::ToggleThoughts(index))),
        );
        let mut rows = vec![header];
        if expanded {
            rows.push(View::from(
                Border::new()
                    .border_brush(theme::LINE)
                    .border_thickness(Thickness::new(2.0, 0.0, 0.0, 0.0))
                    .padding(Thickness::new(10.0, 2.0, 4.0, 2.0))
                    .margin(Thickness::new(2.0, 0.0, 0.0, 2.0))
                    .content(View::from(
                        TextBlock::new()
                            .text(m.reasoning.clone())
                            .font_family(theme::FONT_UI)
                            .font_size(theme::FS_CAPTION)
                            .foreground(theme::INK_MUTED)
                            .text_wrapping(TextWrapping::Wrap)
                            .is_text_selection_enabled(true),
                    )),
            ));
        }
        View::from(
            Border::new()
                .background(theme::SURFACE_2)
                .border_brush(theme::LINE_SOFT)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                .padding(Thickness::new(4.0, 2.0, 4.0, 4.0))
                .content(vstack(2.0, rows)),
        )
    }

    fn artifact_card(&self, artifact: &artifacts::Artifact, context: &mut ViewContext<Self>) -> View {
        let previewable = artifacts::is_previewable(&artifact.lang);
        let title = artifact.title();
        let code = artifact.code.clone();
        let badge = View::from(
            Border::new()
                .background(theme::ACCENT_TINT)
                // Issue #72 / epic O4: pill via r_pill(height), #71 pattern.
                .corner_radius(CornerRadius::uniform(theme::r_pill(theme::SP_20)))
                .height(theme::SP_20)
                .padding(Thickness::new(theme::SP_8, theme::R_SMALL, theme::SP_8, theme::R_SMALL))
                .vertical_alignment(VerticalAlignment::Center)
                .content(theme::text(
                    artifact.lang.to_uppercase(),
                    theme::FS_CAPTION,
                    theme::ACCENT_TEXT,
                    FontWeight::SEMI_BOLD,
                )),
        );
        // Issue #58: artifact cards get a Copy button too, next to Preview,
        // so every fenced block can be copied. Issue #62: previewable cards
        // also get an Open action sharing the preview toolbar's
        // open-in-browser helper (issue #63: unique temp file per artifact
        // content).
        let copy = {
            let code = code.clone();
            theme::secondary_button(
                theme::text("Copy", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                context.callback(move |()| Msg::CopyCode(code.clone())),
            )
        };
        let action = if previewable {
            let preview = {
                let title = title.clone();
                let code = code.clone();
                theme::secondary_button(
                    theme::text("Preview", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                    context.callback(move |()| {
                        Msg::PreviewArtifact(title.clone(), code.clone())
                    }),
                )
            };
            let open = {
                let code = code.clone();
                theme::secondary_button(
                    hrow(
                        theme::SP_8,
                        vec![
                            View::from(
                                FontIcon::new()
                                    .glyph("\u{E774}")
                                    .font_size(theme::ICON_INLINE)
                                    .foreground(theme::INK)
                                    .vertical_alignment(VerticalAlignment::Center),
                            ),
                            theme::text("Open", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                        ],
                    ),
                    context.callback(move |()| Msg::OpenArtifactInBrowser(code.clone())),
                )
            };
            hrow(theme::SP_8, vec![copy, preview, open])
        } else {
            copy
        };
        View::from(
            Border::new()
                .background(theme::SURFACE_2)
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                .padding(Thickness::new(theme::SP_12, theme::SP_8, theme::SP_12, theme::SP_8))
                .margin(Thickness::new(0.0, theme::SP_4, 0.0, 0.0))
                .content(View::from(
                    Grid::new()
                        .columns([
                            GridLength::Auto,
                            GridLength::Star(1.0),
                            GridLength::Auto,
                            GridLength::Auto,
                        ])
                        .column_spacing(theme::SP_12)
                        .children((
                            cell(badge, 0),
                            cell(
                                View::from(
                                    TextBlock::new()
                                        .text(artifact.title())
                                        .font_family(theme::FONT_UI)
                                        .font_size(theme::FS_BODY)
                                        .foreground(theme::INK)
                                        .font_weight(FontWeight::SEMI_BOLD)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .vertical_alignment(VerticalAlignment::Center),
                                ),
                                1,
                            ),
                            cell(theme::label(artifact.size_label()), 2),
                            cell(action, 3),
                        )),
                )),
        )
    }

    // ----- models page -----

    fn models_view(&self, context: &mut ViewContext<Self>) -> View {
        let mut content: Vec<View> = vec![
            View::from(
                TextBlock::new()
                    .text("Model library")
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_TITLE)
                    .foreground(theme::INK)
                    .font_weight(FontWeight::SEMI_BOLD),
            ),
            View::from(
                TextBlock::new()
                    .text("Choose a model to load for chatting, or pick one in the chat header.")
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_BODY)
                    .foreground(theme::INK_MUTED)
                    .text_wrapping(TextWrapping::Wrap),
            ),
        ];

        // Folder card.
        let folder_icon = View::from(
            FontIcon::new()
                .glyph("\u{E8B7}")
                .font_size(theme::ICON_NAV)
                .foreground(theme::ACCENT_TEXT)
                .vertical_alignment(VerticalAlignment::Center),
        );
        let folder_text = vstack(
            2.0,
            vec![
                View::from(
                    TextBlock::new()
                        .text(self.engine_models_dir.clone())
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_BODY)
                        .foreground(theme::INK)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                ),
                theme::text(
                    format!(
                        "{} model{}",
                        self.models.len(),
                        if self.models.len() == 1 { "" } else { "s" }
                    ),
                    theme::FS_CAPTION,
                    theme::INK_MUTED,
                    FontWeight::NORMAL,
                ),
            ],
        );
        let folder_card = View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::uniform(theme::HAIRLINE))
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                // Issue #73: 15->SP_16 horizontal, 10->SP_12 vertical
                // (stock WinUI ~12px control padding, #72 composer precedent).
                .padding(Thickness::new(theme::SP_16, theme::SP_12, theme::SP_16, theme::SP_12))
                .content(View::from(
                    Grid::new()
                        .columns([
                            GridLength::Auto,
                            GridLength::Star(1.0),
                            GridLength::Auto,
                            GridLength::Auto,
                        ])
                        .column_spacing(theme::SP_12)
                        .children((
                            cell(folder_icon, 0),
                            cell(folder_text, 1),
                            cell(
                                theme::secondary_button(
                                    theme::text(
                                        "Change folder",
                                        theme::FS_BODY,
                                        theme::INK,
                                        FontWeight::SEMI_BOLD,
                                    ),
                                    context.message(Msg::SetPage(Page::Settings)),
                                ),
                                2,
                            ),
                            cell(
                                theme::icon_button(
                                    View::from(
                                        SymbolIcon::new()
                                            .symbol(Symbol::Refresh)
                                            .vertical_alignment(VerticalAlignment::Center),
                                    ),
                                    context.message(Msg::RefreshModels),
                                ),
                                3,
                            ),
                        )),
                )),
        );
        content.push(folder_card);

        // Model collection card.
        let mut rows: Vec<View> = Vec::new();
        for (i, m) in self.models.iter().enumerate() {
            rows.push(self.model_row(i, m, context));
        }
        if rows.is_empty() {
            rows.push(View::from(
                TextBlock::new()
                    .text("No models found. Put GGUF files in the models folder (Settings).")
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_BODY)
                    .foreground(theme::INK_MUTED)
                    .text_wrapping(TextWrapping::Wrap)
                    .padding(Thickness::uniform(theme::SP_20)),
            ));
        }
        content.push(View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::uniform(theme::HAIRLINE))
                // Issue #73: 16->R_CONTAINER (overlay/container radius).
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                .content(vstack(0.0, rows)),
        ));

        self.page_scroll(content, CONTENT_WIDTH)
    }

    fn model_row(&self, i: usize, m: &ModelInfo, context: &mut ViewContext<Self>) -> View {
        let (title, shards) = display_name(&m.id);
        let initial = title
            .chars()
            .find(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| "?".into());
        let icon = View::from(
            Border::new()
                .background(theme::ACCENT_TINT)
                // Issue #73: 12->R_CONTAINER; 40x40 -> SP_40 (token scale).
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                .width(theme::SP_40)
                .height(theme::SP_40)
                .vertical_alignment(VerticalAlignment::Center)
                .content(View::from(
                    TextBlock::new()
                        .text(initial)
                        .font_family(theme::FONT_UI)
                        // Issue #75 ruling B: the avatar initial is a text
                        // LETTER, not a glyph — in scope: 16 BOLD -> Body
                        // Strong (FS_BODY 14 semibold).
                        .font_size(theme::FS_BODY)
                        .foreground(theme::ACCENT_TEXT)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center),
                )),
        );
        let name = vstack(
            2.0,
            vec![
                View::from(
                    TextBlock::new()
                        .text(title)
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_BODY)
                        .foreground(theme::INK)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                ),
                View::from(
                    TextBlock::new()
                        .text(self.engine_models_dir.clone())
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_CAPTION)
                        .foreground(theme::INK_MUTED)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                ),
            ],
        );
        let action = if m.resident() {
            // Issue #40: the loaded badge plus an Unload button (confirmed via
            // ContentDialog), disabled while a load/unload/generation is in flight.
            let label = if self.unloading { "Unloading…" } else { "Unload" };
            hrow(
                theme::SP_12,
                vec![
                    View::from(
                        Border::new()
                            .background(theme::ACCENT_TINT)
                            // Issue #73 / epic O4 (absorbing the #97 badge
                            // item): fully-rounded pill via r_pill(height),
                            // the #71 status_pill pattern; height H_CONTROL
                            // matches the adjacent Load/Unload button.
                            .corner_radius(CornerRadius::uniform(theme::r_pill(theme::H_CONTROL)))
                            .padding(Thickness::new(theme::SP_12, 0.0, theme::SP_12, 0.0))
                            .height(theme::H_CONTROL)
                            .vertical_alignment(VerticalAlignment::Center)
                            .content(hrow(
                                theme::SP_8,
                                vec![
                                    theme::dot(theme::ACCENT, theme::SP_8),
                                    theme::text("Loaded", theme::FS_CAPTION, theme::ACCENT_TEXT, FontWeight::SEMI_BOLD),
                                ],
                            )),
                    ),
                    View::from(
                        Button::new()
                            .content(theme::text(label, theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD))
                            // Issue #73: 36->H_CONTROL (standard 32px control
                            // height, matches the secondary_button builder);
                            // 18->SP_16 horizontal padding.
                            .height(theme::H_CONTROL)
                            .padding(Thickness::new(theme::SP_16, 0.0, theme::SP_16, 0.0))
                            .vertical_alignment(VerticalAlignment::Center)
                            .is_enabled(unload_enabled(self.loading, self.generating, self.unloading))
                            .resource_overrides(theme::secondary_resources())
                            .on_click(context.message(Msg::AskUnloadModel)),
                    ),
                ],
            )
        } else {
            let label = if self.loading && self.selected == i {
                "Loading…"
            } else {
                "Load"
            };
            View::from(
                Button::new()
                    .content(theme::text(label, theme::FS_BODY, theme::ACCENT_INK, FontWeight::SEMI_BOLD))
                    // Issue #73: 36->H_CONTROL, 18->SP_16 (same as Unload).
                    .height(theme::H_CONTROL)
                    .padding(Thickness::new(theme::SP_16, 0.0, theme::SP_16, 0.0))
                    .vertical_alignment(VerticalAlignment::Center)
                    .is_enabled(!self.loading && !self.generating)
                    .resource_overrides(theme::primary_resources())
                    .on_click(context.message(Msg::LoadModelAt(i))),
            )
        };
        let size = if shards > 1 {
            format!("{} · {shards} shards", m.size_label())
        } else {
            m.size_label()
        };
        // Issue #44: fit badge. The classification reads the last stats
        // answer at render time, so it updates on the existing stats poll
        // without re-fetching the model list; when the stats are missing or
        // stale (engine unreachable) the badge reads "unknown". Issue #16:
        // pausing polling suspends the stale mark, so a pause never flips
        // the badges to "Unknown" — the last classification stays.
        let stats_fresh = self.stats.is_some() && !stale_marked(&self.stats_health, self.paused);
        let limit = if stats_fresh {
            self.stats.as_ref().and_then(fit_limit)
        } else {
            None
        };
        let fit = classify_fit(m.bytes, limit.map(|(_, l)| l));
        let (fit_label, fit_fg, fit_bg, fit_dot) = match fit {
            FitClass::Fits => ("Fits", theme::ACCENT_TEXT, theme::ACCENT_TINT, theme::ACCENT),
            FitClass::Tight => ("Tight", theme::WARN, theme::WARN_TINT, theme::WARN),
            FitClass::TooLarge => ("Too large", theme::DANGER, theme::DANGER_TINT, theme::DANGER),
            FitClass::Unknown => ("Unknown", theme::INK_MUTED, theme::SURFACE_2, theme::INK_MUTED),
        };
        let fit_tooltip = match limit {
            Some((resource, bytes)) => format!(
                "Fit estimate: weights only, no KV cache, no offload. Model {} vs {resource} {}.",
                m.size_label(),
                gib_label(bytes)
            ),
            None if stats_fresh => "Fit unknown: the engine reports no VRAM/RAM totals yet (they appear once a model is loaded). Estimate assumes weights only, no KV cache, no offload.".to_string(),
            None => "Fit unknown: engine stats unavailable (the engine is unreachable or has not answered yet).".to_string(),
        };
        let fit_badge = View::from(
            Border::new()
                .background(fit_bg)
                // Issue #73 / epic O4: compact pill via r_pill(SP_24)
                // (r_pill(24)=12, same shape as before, now token-driven);
                // 10->SP_8 padding, 6->SP_4 dot and inner gap (compact badge).
                .corner_radius(CornerRadius::uniform(theme::r_pill(theme::SP_24)))
                .padding(Thickness::new(theme::SP_8, 0.0, theme::SP_8, 0.0))
                .height(theme::SP_24)
                .vertical_alignment(VerticalAlignment::Center)
                .content(hrow(
                    theme::SP_4,
                    vec![
                        theme::dot(fit_dot, theme::SP_4),
                        theme::text(fit_label, theme::FS_CAPTION, fit_fg, FontWeight::SEMI_BOLD),
                    ],
                )),
        )
        .tooltip(fit_tooltip);
        let row = View::from(
            Grid::new()
                .columns([
                    GridLength::Auto,
                    GridLength::Star(1.0),
                    GridLength::Auto,
                    GridLength::Auto,
                ])
                .column_spacing(theme::SP_16)
                .children((
                    cell(icon, 0),
                    cell(name, 1),
                    cell(
                        hrow(
                            theme::SP_8,
                            vec![
                                theme::text(size, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::SEMI_BOLD),
                                fit_badge,
                            ],
                        ),
                        2,
                    ),
                    cell(action, 3),
                )),
        );
        View::from(
            Border::new()
                .border_brush(theme::LINE_SOFT)
                .border_thickness(if i == 0 {
                    Thickness::uniform(0.0)
                } else {
                    Thickness::new(0.0, theme::HAIRLINE, 0.0, 0.0)
                })
                // Issue #73: 18->SP_16 horizontal (matches button padding),
                // 14->SP_12 vertical (compact rows).
                .padding(Thickness::new(theme::SP_16, theme::SP_12, theme::SP_16, theme::SP_12))
                .content(row),
        )
    }

    // ----- monitor page -----

    /// The warning banner text for failed polls, if any (issue #15).
    ///
    /// Transport failures raise "Engine unreachable". HTTP error answers do
    /// not: the engine is reachable, and while no data is on screen (e.g.
    /// `GET /slots` 503 "no model loaded" when idle) the endpoint's message is
    /// shown on the card itself as an expected empty state — no banner. Only
    /// when previously-received data is aging on screen does an HTTP error
    /// produce a (correctly framed) warning.
    fn poll_warning(&self) -> Option<String> {
        // Issue #16: while polling is paused no polls are running, so there
        // is no failure to warn about — the paused indicator on the Monitor
        // page communicates the frozen readings instead. Failures earned
        // before the pause resurface on resume.
        if self.paused {
            return None;
        }
        let unreachable: Vec<&str> = [("stats", &self.stats_health), ("slots", &self.slots_health)]
            .into_iter()
            .filter(|(_, h)| h.unreachable > 0)
            .map(|(name, _)| name)
            .collect();
        if !unreachable.is_empty() {
            let what = unreachable.join(" and ");
            let plural = if unreachable.len() > 1 { "s" } else { "" };
            // Oldest reading still shown among the unreachable endpoints.
            let oldest = [&self.stats_health, &self.slots_health]
                .into_iter()
                .filter(|h| h.unreachable > 0)
                .filter_map(|h| h.last_ok)
                .min();
            return Some(match oldest {
                Some(t) => format!(
                    "Engine unreachable — {what} poll{plural} failing; showing data from {}",
                    format_age(t.elapsed())
                ),
                None => format!(
                    "Engine unreachable — {what} poll{plural} failing; no readings received yet"
                ),
            });
        }
        // HTTP errors with data on screen: the engine answered but the
        // endpoint is erroring, so the shown data is aging.
        let mut parts: Vec<String> = Vec::new();
        for (name, health, has_data) in [
            ("Stats", &self.stats_health, self.stats.is_some()),
            ("Slots", &self.slots_health, self.slots.is_some()),
        ] {
            if health.unreachable == 0 && health.failures > 0 && has_data {
                if let (Some((status, message)), Some(t)) = (&health.last_http, health.last_ok) {
                    parts.push(format!(
                        "{name} poll returned HTTP {status}: {message} — showing data from {}",
                        format_age(t.elapsed())
                    ));
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }

    /// Amber warning banner on the Monitor page (issue #15). The Restart
    /// engine action is offered only when an unreachable endpoint is stale —
    /// HTTP error answers (engine reachable) never get the restart CTA.
    fn poll_banner(&self, context: &mut ViewContext<Self>) -> Option<View> {
        let message = self.poll_warning()?;
        let restart_offered = (self.stats_health.unreachable > 0 && self.stats_health.is_stale())
            || (self.slots_health.unreachable > 0 && self.slots_health.is_stale());
        let text = cell(
            View::from(
                TextBlock::new()
                    .text(message)
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_BODY)
                    .foreground(theme::INK)
                    .text_wrapping(TextWrapping::Wrap)
                    .vertical_alignment(VerticalAlignment::Center),
            ),
            0,
        );
        let action = if restart_offered {
            cell(
                theme::secondary_button(
                    theme::text("Restart engine", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                    context.message(Msg::RestartEngine),
                ),
                1,
            )
        } else {
            cell(View::from(TextBlock::new().text("")), 1)
        };
        Some(View::from(
            Border::new()
                .background(theme::WARN_TINT)
                .border_brush(theme::WARN)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(theme::R_CONTAINER))
                .padding(Thickness::new(14.0, 10.0, 14.0, 10.0))
                .content(View::from(
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto])
                        .column_spacing(12.0)
                        .children((text, action)),
                )),
        ))
    }

    /// Small "stale" pill for cards whose polls have failed 3+ times.
    fn stale_tag() -> View {
        View::from(
            Border::new()
                .background(theme::WARN_TINT)
                .border_brush(theme::WARN)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(6.0))
                .padding(Thickness::new(8.0, 3.0, 8.0, 3.0))
                .vertical_alignment(VerticalAlignment::Center)
                .content(theme::text("stale", theme::FS_CAPTION, theme::WARN, FontWeight::SEMI_BOLD)),
        )
    }

    /// Issue #27: "Unsaved changes" pill shown next to the Save settings
    /// button while the form differs from the last-saved snapshot.
    fn unsaved_tag() -> View {
        View::from(
            Border::new()
                .background(theme::WARN_TINT)
                .border_brush(theme::WARN)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(6.0))
                .padding(Thickness::new(8.0, 3.0, 8.0, 3.0))
                .vertical_alignment(VerticalAlignment::Center)
                .content(theme::text("Unsaved changes", theme::FS_CAPTION, theme::WARN, FontWeight::SEMI_BOLD)),
        )
    }

    /// Issue #16: "paused" pill shown next to the poll controls while the
    /// stats/slots poll is paused — an accent info tag, not a warning (the
    /// freeze is intentional, unlike #15's amber "stale").
    fn paused_tag() -> View {
        View::from(
            Border::new()
                .background(theme::ACCENT_TINT)
                .border_brush(theme::ACCENT)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(6.0))
                .padding(Thickness::new(8.0, 3.0, 8.0, 3.0))
                .vertical_alignment(VerticalAlignment::Center)
                .content(theme::text("paused", theme::FS_CAPTION, theme::ACCENT_TEXT, FontWeight::SEMI_BOLD)),
        )
    }

    /// Issue #16: Monitor-page poll controls — the cadence choice (250 ms /
    /// 500 ms / 1 s / 2 s, persisted in Settings on click) and the
    /// pause/resume toggle with its visible paused indicator.
    fn poll_controls_card(&self, context: &mut ViewContext<Self>) -> View {
        let cadence = self.settings.monitor_cadence_ms;
        let mut row: Vec<View> = vec![theme::strong("Polling")];
        for ms in crate::settings::MONITOR_CADENCE_OPTIONS {
            let selected = ms == cadence;
            let label = theme::text(
                cadence_label(ms),
                theme::FS_BODY,
                if selected { theme::ACCENT_INK } else { theme::INK },
                FontWeight::SEMI_BOLD,
            );
            let msg = Msg::SetMonitorCadence(ms);
            row.push(if selected {
                theme::primary_button(label, context.message(msg))
            } else {
                theme::secondary_button(label, context.message(msg))
            });
        }
        row.push(theme::secondary_button(
            theme::text(
                if self.paused { "Resume" } else { "Pause" },
                theme::FS_BODY,
                theme::INK,
                FontWeight::SEMI_BOLD,
            ),
            context.message(Msg::TogglePollPause),
        ));
        if self.paused {
            row.push(Self::paused_tag());
        }
        View::from(theme::card(hrow(10.0, row)))
    }

    /// Monitor empty state when the engine is not running (issue #15):
    /// distinct from the first-poll skeleton and offers the same Restart
    /// engine action as Settings.
    fn engine_stopped_card(&self, context: &mut ViewContext<Self>) -> View {
        View::from(theme::card(vstack(
            12.0,
            vec![
                theme::strong("Engine stopped"),
                View::from(
                    TextBlock::new()
                        .text("The engine is not running, so there are no live readings.")
                        .font_family(theme::FONT_UI)
                        .font_size(theme::FS_CAPTION)
                        .foreground(theme::INK_MUTED)
                        .text_wrapping(TextWrapping::Wrap),
                ),
                hrow(
                    0.0,
                    vec![theme::primary_button(
                        theme::text("Restart engine", theme::FS_BODY, theme::ACCENT_INK, FontWeight::SEMI_BOLD),
                        context.message(Msg::RestartEngine),
                    )],
                ),
            ],
        )))
    }

    /// Loading card shown while the engine process is starting (initial launch
    /// and restarts), distinct from both the stopped and the pending states.
    fn engine_starting_card(&self) -> View {
        View::from(theme::card(hrow(
            12.0,
            vec![
                View::from(
                    ProgressRing::new()
                        .is_indeterminate(true)
                        .is_active(true)
                        .width(20.0)
                        .height(20.0),
                ),
                theme::text("Starting the engine…", theme::FS_BODY, theme::INK_MUTED, FontWeight::MEDIUM),
            ],
        )))
    }

    /// Engine identity/state card at the top of the Monitor page (issue #11):
    /// model name, state badge, backend · device, ctx / slot count and uptime,
    /// all read from the latest `GET /api/stats` poll — no new engine fields.
    /// None until the first stats poll answers; the stopped/starting empty
    /// states and the first-poll skeleton cover those cases instead.
    fn engine_state_card(&self) -> Option<View> {
        let s = self.stats.as_ref()?;
        // Issue #16: suspended while paused (frozen readings are intentional).
        let stale = stale_marked(&self.stats_health, self.paused);
        let state = s["state"].as_str().unwrap_or("?");
        let (badge_ink, badge_bg, badge_line) = match state {
            "generating" | "reading" => (theme::ACCENT_TEXT, theme::ACCENT_TINT, theme::ACCENT),
            "loading" => (theme::WARN, theme::WARN_TINT, theme::WARN),
            _ => (theme::INK_MUTED, theme::SURFACE_2, theme::LINE),
        };
        let badge = View::from(
            Border::new()
                .background(badge_bg)
                .border_brush(badge_line)
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(999.0))
                .padding(Thickness::new(10.0, 3.0, 10.0, 3.0))
                .vertical_alignment(VerticalAlignment::Center)
                .content(hrow(
                    6.0,
                    vec![
                        theme::dot(badge_line, 8.0),
                        theme::text(state, theme::FS_CAPTION, badge_ink, FontWeight::SEMI_BOLD),
                    ],
                )),
        );
        let mut header = vec![theme::strong("Engine")];
        if stale {
            header.push(Self::stale_tag());
        }
        header.push(badge);
        if s["loading"].as_bool().unwrap_or(false) {
            header.push(View::from(
                ProgressRing::new()
                    .is_indeterminate(true)
                    .is_active(true)
                    .width(16.0)
                    .height(16.0),
            ));
            header.push(theme::text(
                "loading model…",
                theme::FS_CAPTION,
                theme::WARN,
                FontWeight::MEDIUM,
            ));
        }
        let model = match s["model"].as_str() {
            Some(m) if !m.is_empty() => theme::text(m, theme::FS_SUBTITLE, theme::INK, FontWeight::SEMI_BOLD),
            _ => theme::text("No model loaded", theme::FS_SUBTITLE, theme::INK_MUTED, FontWeight::SEMI_BOLD),
        };
        let backend_device = [s["backend"].as_str().unwrap_or(""), s["device"].as_str().unwrap_or("")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let ctx = s["ctx"].as_u64().unwrap_or(0);
        let slots = s["slots"].as_u64().unwrap_or(0);
        let mut rows = vec![
            hrow(10.0, header),
            model,
            theme::label(if backend_device.is_empty() {
                "—".to_string()
            } else {
                backend_device
            }),
            theme::label(format!(
                "ctx {ctx} tokens · {slots} slot{}",
                if slots == 1 { "" } else { "s" }
            )),
            theme::label(format!(
                "uptime {}",
                format_uptime(s["uptime_s"].as_u64().unwrap_or(0))
            )),
        ];
        if s["unloaded"].as_bool().unwrap_or(false) {
            rows.push(theme::text(
                "auto-unloaded — the next chat request loads the model again",
                theme::FS_CAPTION,
                theme::WARN,
                FontWeight::MEDIUM,
            ));
        }
        Some(View::from(
            theme::card(vstack(8.0, rows)).opacity(if stale { 0.55 } else { 1.0 }),
        ))
    }

    /// Issue #17: the sparkline row under a live gauge card — the metric's
    /// history window rendered as block characters in one monospace
    /// TextBlock, or None while fewer than two samples hold the metric (a
    /// single point draws nothing meaningful). The text changes only when a
    /// new sample arrives, so between polls the declaration is identical and
    /// the 100 ms render tick diffs it as a no-op: no relayout beyond the
    /// existing render loop, and a #16 pause freezes the sparkline with no
    /// special case. Rendering approach (block-character TextBlock rather
    /// than composed Line shapes) is documented in crate::history.
    fn sparkline_row(&self, metric: Metric) -> Option<View> {
        let values = self.history.series(metric);
        if values.len() < 2 {
            return None;
        }
        Some(View::from(
            TextBlock::new()
                .text(history::sparkline(&values, SPARKLINE_COLUMNS))
                .font_family(theme::FONT_CODE)
                .font_size(theme::FS_BODY)
                .foreground(theme::ACCENT_TEXT),
        ))
    }

    /// Issue #18: the Monitor "Per-chat totals" card — every listed chat
    /// with its accumulated requests, prompt/cached/completion tokens and
    /// mean prefill/decode ms, read from the additive optional `stats` key
    /// this app persists on each chat JSON (schema provisional pending
    /// epic-#4 ratification; see [`ChatStats`]). Chats without stats — old
    /// files, or no completed reply yet — show zeros and dash means, so the
    /// shared store's other consumers and pre-existing chats are unaffected.
    /// Style matches the Recent requests table (issue #13).
    fn chat_totals_card(&self) -> View {
        let mut rows: Vec<View> = vec![theme::strong("Per-chat totals")];
        if self.chat_totals.is_empty() {
            rows.push(theme::label("no chats yet"));
        } else {
            let headers = [
                "Chat",
                "Requests",
                "Prompt",
                "Cached",
                "Completion",
                "Mean prefill ms",
                "Mean decode ms",
            ];
            let mut cells: Vec<View> = Vec::new();
            for (c, h) in headers.iter().enumerate() {
                cells.push(cell_at(theme::label(*h), 0, c as i32));
            }
            for (r, total) in self.chat_totals.iter().enumerate() {
                let stats = total.stats.clone().unwrap_or_default();
                let values = [
                    total.title.clone(),
                    stats.requests.to_string(),
                    stats.prompt_tokens.to_string(),
                    stats.cached_tokens.to_string(),
                    stats.completion_tokens.to_string(),
                    format_mean_ms(stats.mean_prefill_ms()),
                    format_mean_ms(stats.mean_decode_ms()),
                ];
                for (c, v) in values.iter().enumerate() {
                    cells.push(cell_at(
                        theme::text(v, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::NORMAL),
                        (r + 1) as i32,
                        c as i32,
                    ));
                }
            }
            rows.push(View::from(
                Grid::new()
                    .columns([
                        GridLength::Star(1.0),
                        GridLength::Auto,
                        GridLength::Auto,
                        GridLength::Auto,
                        GridLength::Auto,
                        GridLength::Auto,
                        GridLength::Auto,
                    ])
                    .rows(vec![GridLength::Auto; self.chat_totals.len() + 1])
                    .row_spacing(4.0)
                    .column_spacing(14.0)
                    .children(cells),
            ));
        }
        View::from(theme::card(vstack(10.0, rows)))
    }

    fn monitor_view(&self, context: &mut ViewContext<Self>) -> View {
        // Issue #16: the subtitle reflects the effective poll state — the
        // selected cadence, or the paused freeze.
        let subtitle = if self.paused {
            "Polling paused — readings frozen at the last update.".to_string()
        } else {
            format!(
                "Live engine readings, refreshed every {}.",
                cadence_label(self.settings.monitor_cadence_ms)
            )
        };
        let mut content: Vec<View> = vec![
            View::from(
                TextBlock::new()
                    .text("System activity")
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_TITLE)
                    .foreground(theme::INK)
                    .font_weight(FontWeight::SEMI_BOLD),
            ),
            View::from(
                TextBlock::new()
                    .text(subtitle)
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_BODY)
                    .foreground(theme::INK_MUTED),
            ),
        ];

        // Issue #16: cadence choice + pause/resume controls.
        content.push(self.poll_controls_card(context));

        if let Some(banner) = self.poll_banner(context) {
            content.push(banner);
        }

        // Engine lifecycle empty states come first: stopped (restart offered)
        // and starting are distinct from a running engine awaiting its first
        // poll (issue #15).
        if !self.engine_starting && self.engine.is_none() {
            content.push(self.engine_stopped_card(context));
            return self.monitor_page(content, context);
        }
        if self.engine_starting {
            content.push(self.engine_starting_card());
            return self.monitor_page(content, context);
        }

        // Engine identity/state card (issue #11) leads the readings.
        if let Some(card) = self.engine_state_card() {
            content.push(card);
        }

        // Issue #17: the fourth tuple field tags the cards that carry a
        // history sparkline (VRAM used, CPU %, RSS, live prefill tok/s;
        // issue #92 adds live decode tok/s).
        // Issue #22: the assembly lives in metric_cards (extracted verbatim
        // from this spot for unit-testability; behavior unchanged).
        let mut metrics: Vec<(String, String, String, Option<Metric>)> =
            self.stats.as_ref().map_or_else(Vec::new, metric_cards);
        let stats_stale = stale_marked(&self.stats_health, self.paused);
        if self.stats.is_some() {
            if metrics.is_empty() {
                metrics.push(("Stats".into(), "—".into(), "no recognized fields".into(), None));
            }
            let rows = metrics.len().div_ceil(3);
            let mut cells: Vec<View> = Vec::new();
            for (i, (label, value, sub, metric)) in metrics.iter().enumerate() {
                let label_row = if stats_stale {
                    hrow(8.0, vec![theme::label(label), Self::stale_tag()])
                } else {
                    theme::label(label)
                };
                let mut card_rows = vec![
                    label_row,
                    theme::text(
                        value,
                        // Issue #75: 26 BLACK -> Subtitle 20 semibold; the
                        // page Title (28) stays strictly above hero values.
                        theme::FS_SUBTITLE,
                        if stats_stale { theme::INK_MUTED } else { theme::INK },
                        FontWeight::SEMI_BOLD,
                    ),
                    theme::text(sub, theme::FS_CAPTION, theme::INK_MUTED, FontWeight::NORMAL),
                ];
                // Issue #17: sparkline of the metric over the history window.
                if let Some(m) = metric {
                    if let Some(spark) = self.sparkline_row(*m) {
                        card_rows.push(spark);
                    }
                }
                let card = theme::card(vstack(10.0, card_rows))
                    .opacity(if stats_stale { 0.55 } else { 1.0 });
                cells.push(cell_at(View::from(card), (i / 3) as i32, (i % 3) as i32));
            }
            content.push(View::from(
                Grid::new()
                    .columns([
                        GridLength::Star(1.0),
                        GridLength::Star(1.0),
                        GridLength::Star(1.0),
                    ])
                    .rows(vec![GridLength::Auto; rows])
                    .row_spacing(12.0)
                    .column_spacing(12.0)
                    .children(cells),
            ));
        } else if self.stats_health.unreachable > 0 {
            // Transport failures before any success: an error empty state,
            // distinct from the first-poll skeleton below (issue #15).
            content.push(View::from(theme::card(vstack(
                8.0,
                vec![
                    theme::strong("No stats yet"),
                    theme::label("the stats poll is failing; no readings have been received"),
                ],
            ))));
        } else if let Some((status, message)) = &self.stats_health.last_http {
            // The engine answered with an HTTP error (reachable): surface the
            // endpoint's own message as a neutral empty state, no alarm.
            content.push(View::from(theme::card(vstack(
                8.0,
                vec![
                    theme::strong("No stats yet"),
                    theme::label(format!("the stats poll returned HTTP {status}: {message}")),
                ],
            ))));
        } else {
            // First poll still pending: a loading skeleton, not an error.
            content.push(View::from(theme::card(hrow(
                12.0,
                vec![
                    View::from(
                        ProgressRing::new()
                            .is_indeterminate(true)
                            .is_active(true)
                            .width(20.0)
                            .height(20.0),
                    ),
                    theme::text(
                        "Waiting for the first stats poll…",
                        theme::FS_BODY,
                        theme::INK_MUTED,
                        FontWeight::MEDIUM,
                    ),
                ],
            ))));
        }

        // Recent requests table (issue #13): the engine's `Stats.recent`
        // (oldest first on the wire), shown newest first and refreshed by the
        // same 500 ms stats poll. `recent_rows` yields a total order, so
        // identical payloads never reshuffle existing rows.
        if let Some(s) = &self.stats {
            let rows = recent_rows(s);
            let mut recent: Vec<View> = Vec::new();
            recent.push(if stats_stale {
                hrow(
                    8.0,
                    vec![theme::strong("Recent requests"), Self::stale_tag()],
                )
            } else {
                theme::strong("Recent requests")
            });
            if rows.is_empty() {
                recent.push(theme::label("no answered requests yet"));
            } else {
                let shown = cap_recent(&rows, self.recent_show_all);
                let headers = [
                    "Time (UTC)",
                    "Model",
                    "Prompt",
                    "Cached",
                    "Completion",
                    "Prefill ms",
                    "Decode ms",
                    "tok/s",
                    "Finish",
                ];
                let mut cells: Vec<View> = Vec::new();
                for (c, h) in headers.iter().enumerate() {
                    cells.push(cell_at(theme::label(*h), 0, c as i32));
                }
                for (r, row) in shown.iter().enumerate() {
                    let tok_s = decode_tok_s(row.completion_tokens, row.decode_ms)
                        .map_or_else(|| "—".to_string(), |v| format!("{v:.1}"));
                    let values = [
                        format_clock_utc(row.at),
                        row.model.clone(),
                        row.prompt_tokens.to_string(),
                        row.cached_tokens.to_string(),
                        row.completion_tokens.to_string(),
                        format!("{:.1}", row.prefill_ms),
                        format!("{:.1}", row.decode_ms),
                        tok_s,
                        row.finish.clone(),
                    ];
                    for (c, v) in values.iter().enumerate() {
                        cells.push(cell_at(
                            theme::text(v, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::NORMAL),
                            (r + 1) as i32,
                            c as i32,
                        ));
                    }
                }
                recent.push(View::from(
                    Grid::new()
                        .columns([
                            GridLength::Auto,
                            GridLength::Star(1.0),
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                        ])
                        .rows(vec![GridLength::Auto; shown.len() + 1])
                        .row_spacing(4.0)
                        .column_spacing(14.0)
                        .children(cells),
                ));
                if rows.len() > RECENT_CAP {
                    let label = if self.recent_show_all {
                        format!("Show latest {RECENT_CAP}")
                    } else {
                        format!("Show all {}", rows.len())
                    };
                    recent.push(theme::secondary_button(
                        theme::text(label, theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
                        context.message(Msg::ToggleRecentAll),
                    ));
                }
            }
            content.push(View::from(
                theme::card(vstack(10.0, recent)).opacity(if stats_stale { 0.55 } else { 1.0 }),
            ));
        }

        // Issue #18: per-chat accumulated totals, read from the store (not
        // from the live stats poll — these are persisted per-chat
        // accumulators, refreshed on list refreshes and page opens).
        content.push(self.chat_totals_card());

        // Slots card (per-session state). Issue #16: the stale mark is
        // suspended while paused.
        let slots_stale = stale_marked(&self.slots_health, self.paused) && self.slots.is_some();
        let header = if slots_stale {
            hrow(8.0, vec![theme::strong("Slots"), Self::stale_tag()])
        } else {
            theme::strong("Slots")
        };
        let mut slot_rows: Vec<View> = vec![header];
        match &self.slots {
            Some(slots) => {
                if let Some(list) = slots["slots"].as_array() {
                    for slot in list {
                        slot_rows.push(slot_row_view(&SlotRow::from_json(slot)));
                    }
                }
                if slot_rows.len() == 1 {
                    slot_rows.push(theme::label("no slots"));
                }
            }
            None => {
                // 503 "no model loaded" and 501 "slot state not available"
                // are expected empty states from a reachable engine, shown
                // without any alarm (issue #15); only a transport failure
                // reads as the poll failing (issue #14).
                let state = slots_empty_state(&self.slots_health);
                slot_rows.push(theme::label(slots_empty_message(&state)));
            }
        }
        content.push(View::from(
            theme::card(vstack(8.0, slot_rows)).opacity(if slots_stale { 0.55 } else { 1.0 }),
        ));

        self.monitor_page(content, context)
    }

    /// Issue #90: the Monitor page wrapped with the Splash-style bottom
    /// drawer — page content above, a drawer handle bar below it, and the
    /// engine-log panel under the handle while open. Plain show/hide (the
    /// slide animation is the #77 spike). Every monitor_view exit point
    /// routes through here, so the handle is present in every engine state
    /// (stopped, starting, running).
    fn monitor_page(&self, content: Vec<View>, context: &mut ViewContext<Self>) -> View {
        // Issue #76: chevrons from Segoe Fluent Icons as in the #59 Thoughts
        // header (U+E70D ChevronDown / U+E70E ChevronUp).
        let chevron = if self.log_drawer_open { "\u{E70D}" } else { "\u{E70E}" };
        let handle = View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, theme::HAIRLINE, 0.0, 0.0))
                .padding(Thickness::new(theme::SP_12, 0.0, theme::SP_12, 0.0))
                .content(View::from(
                    Button::new()
                        .content(hrow(
                            theme::SP_8,
                            vec![
                                View::from(
                                    FontIcon::new()
                                        .glyph(chevron)
                                        .font_size(theme::ICON_INLINE)
                                        .foreground(theme::INK_MUTED)
                                        .vertical_alignment(VerticalAlignment::Center),
                                ),
                                theme::text("Engine log", theme::FS_CAPTION, theme::INK_SOFT, FontWeight::SEMI_BOLD),
                            ],
                        ))
                        .padding(Thickness::new(theme::SP_8, theme::SP_4, theme::SP_8, theme::SP_4))
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .resource_overrides(theme::nav_resources())
                        // Issue #90: explicit UIA name — the StackPanel content
                        // does not propagate one (reactor 0.101 Button has
                        // automation_name via the attached-properties macro).
                        .automation_name("Engine log")
                        .on_click(context.message(Msg::ToggleLogDrawer)),
                )),
        );
        let mut rows = vec![
            cell_at(self.page_scroll(content, CONTENT_WIDTH), 0, 0),
            cell_at(handle, 1, 0),
        ];
        let mut grid_rows = vec![GridLength::Star(1.0), GridLength::Auto];
        if self.log_drawer_open {
            rows.push(cell_at(self.log_drawer_view(), 2, 0));
            grid_rows.push(GridLength::Auto);
        }
        View::from(Grid::new().rows(grid_rows).children(rows))
    }

    /// Issue #90: the drawer's engine-log panel — a fixed-height pane with
    /// the newest [`LOG_TAIL`] log lines in Cascadia Code (issue #75: was
    /// Consolas). Auto-scrolls to the
    /// newest line while the user stays at the bottom and pins when they
    /// scroll up (the #53 ScrollView + ElementRef pattern, this pane's own
    /// TranscriptScroll). DECISION: lines matching an error marker render
    /// bold in the danger color (the issue's optional bold). A placeholder
    /// shows when the engine is not running or has not emitted anything yet.
    fn log_drawer_view(&self) -> View {
        let body = match log_placeholder(self.engine.is_some(), self.engine_log.len()) {
            Some(text) => View::from(
                TextBlock::new()
                    .text(text)
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_CAPTION)
                    .foreground(theme::INK_MUTED)
                    .padding(Thickness::new(theme::SP_16, theme::SP_12, theme::SP_16, theme::SP_12)),
            ),
            None => {
                let lines: Vec<View> = log_tail(&self.engine_log, LOG_TAIL)
                    .iter()
                    .map(|line| {
                        let error = log_line_is_error(line);
                        View::from(
                            TextBlock::new()
                                .text(line.clone())
                                .font_family(theme::FONT_CODE)
                                .font_size(theme::FS_CAPTION)
                                .foreground(if error { theme::DANGER } else { theme::INK_SOFT })
                                // Issue #75 ruling C: BOLD kept as a documented
                                // exception at code-emphasis sites (Cascadia
                                // Regular-only; SEMI_BOLD would likely render
                                // plain Regular). QA verifies faux-bold in
                                // phase 2; error-line emphasis is functional.
                                .font_weight(if error { FontWeight::BOLD } else { FontWeight::NORMAL })
                                .text_wrapping(TextWrapping::Wrap)
                                .is_text_selection_enabled(true),
                        )
                    })
                    .collect();
                View::from(
                    // Issue #53 pattern: ScrollView, not ScrollViewer — reactor
                    // 0.101's ScrollViewer has no programmatic scroll; anchor
                    // ratios NaN so the follow logic owns the offset.
                    ScrollView::new()
                        .content_orientation(ScrollingContentOrientation::Vertical)
                        .vertical_scroll_bar_visibility(ScrollingScrollBarVisibility::Visible)
                        .horizontal_scroll_bar_visibility(ScrollingScrollBarVisibility::Hidden)
                        .vertical_anchor_ratio(f64::NAN)
                        .horizontal_anchor_ratio(f64::NAN)
                        .element_ref(self.log_scroll.element_ref())
                        .content(View::from(
                            Border::new()
                                .padding(Thickness::new(theme::SP_12, theme::SP_8, theme::SP_12, theme::SP_8))
                                .content(vstack(0.0, lines)),
                        )),
                )
            }
        };
        View::from(
            Border::new()
                .background(theme::SURFACE)
                .border_brush(theme::LINE)
                .border_thickness(Thickness::new(0.0, theme::HAIRLINE, 0.0, 0.0))
                .height(240.0)
                .content(body),
        )
    }

    // ----- settings page -----

    fn settings_view(&self, context: &mut ViewContext<Self>) -> View {
        let s = &self.settings;
        let text_field = |value: &str, msg: fn(String) -> Msg| -> View {
            View::from(
                TextBox::new()
                    .text(value.to_string())
                    .background(theme::SURFACE)
                    .border_brush(theme::LINE)
                    .border_thickness(Thickness::uniform(theme::HAIRLINE))
                    .corner_radius(CornerRadius::uniform(theme::R_CONTROL))
                    .padding(Thickness::new(theme::SP_12, theme::SP_8, theme::SP_12, theme::SP_8))
                    .on_text_changed(context.callback(move |t: Rc<str>| msg(t.to_string()))),
            )
        };
        let number_field =
            |value: Option<f64>, min: f64, max: f64, msg: fn(Option<f64>) -> Msg| -> View {
                View::from(
                    NumberBox::new()
                        .minimum(min)
                        .maximum(max)
                        .value(value)
                        .on_value_changed(context.callback(msg)),
                )
            };
        let field = |label: &str, control: View| -> View {
            vstack(
                theme::SP_8,
                vec![
                    theme::text(label, theme::FS_CAPTION, theme::INK_SOFT, FontWeight::MEDIUM),
                    control,
                ],
            )
        };

        // Issue #27: the action row carries an "Unsaved changes" badge next to
        // Save whenever the form differs from the last-saved snapshot.
        let mut actions = vec![
            theme::primary_button(
                theme::text(
                    "Save settings",
                    theme::FS_BODY,
                    theme::ACCENT_INK,
                    FontWeight::SEMI_BOLD,
                ),
                context.message(Msg::SaveSettings),
            ),
        ];
        if has_unsaved_changes(&self.settings, &self.last_saved, self.models_dir_from_engine) {
            actions.push(Self::unsaved_tag());
        }
        actions.push(theme::secondary_button(
            theme::text(
                "Reset to defaults",
                theme::FS_BODY,
                theme::INK,
                FontWeight::SEMI_BOLD,
            ),
            context.message(Msg::ResetSettings),
        ));
        actions.push(theme::secondary_button(
            theme::text("Restart engine", theme::FS_BODY, theme::INK, FontWeight::SEMI_BOLD),
            context.message(Msg::RestartEngine),
        ));

        let engine_card = theme::card(vstack(
            theme::SP_16,
            vec![
                theme::strong("Engine"),
                field("Models folder", text_field(&s.models_dir, Msg::SetModelsDir)),
                field(
                    "Engine flags (space separated)",
                    text_field(&s.engine_args, Msg::SetEngineArgs),
                ),
                field(
                    "HIP compiler path (hiprtc*.dll, empty = engine search)",
                    text_field(&s.hiprtc_path, Msg::SetHiprtc),
                ),
                field(
                    "ROCm path (empty = unset)",
                    text_field(&s.rocm_path, Msg::SetRocm),
                ),
                // Issue #74: action-row gap 10 -> SP_12. SP_12 (12px)
                // chosen over SP_8 for clearer visual separation between
                // the Save / Reset / Restart actions (Restart is
                // destructive-adjacent). Both are on the 4px grid.
                hrow(theme::SP_12, actions),
            ],
        ));
        let chat_card = theme::card(vstack(
            theme::SP_16,
            vec![
                theme::strong("Chat"),
                field(
                    "System prompt (empty = none)",
                    text_field(&s.system_prompt, Msg::SetSystemPrompt),
                ),
                field(
                    "Temperature (empty = engine default)",
                    number_field(s.temperature.map(|x| x as f64), 0.0, 2.0, Msg::SetTemperature),
                ),
                field(
                    "Top P (empty = engine default)",
                    number_field(s.top_p.map(|x| x as f64), 0.0, 1.0, Msg::SetTopP),
                ),
                field(
                    "Top K (empty = engine default)",
                    number_field(s.top_k.map(|x| x as f64), 0.0, 1000.0, Msg::SetTopK),
                ),
                field(
                    "Max reply tokens (empty = engine default)",
                    number_field(
                        s.max_tokens.map(|x| x as f64),
                        1.0,
                        100000.0,
                        Msg::SetMaxTokens,
                    ),
                ),
            ],
        ));
        let note = View::from(
            TextBlock::new()
                .text("Engine changes (folder, flags, HIP path) apply on Restart engine. Chat options apply to the next message.")
                .font_family(theme::FONT_UI)
                .font_size(theme::FS_CAPTION)
                .foreground(theme::INK_MUTED)
                .text_wrapping(TextWrapping::Wrap),
        );
        let content = vec![
            View::from(
                TextBlock::new()
                    .text("Preferences")
                    .font_family(theme::FONT_UI)
                    .font_size(theme::FS_TITLE)
                    .foreground(theme::INK)
                    .font_weight(FontWeight::SEMI_BOLD),
            ),
            View::from(engine_card),
            View::from(chat_card),
            note,
        ];
        self.page_scroll(content, 832.0)
    }

    /// Scrollable page body: generous padding, content centered up to
    /// `max_width` like Basalt's `.page` + `.content`.
    fn page_scroll(&self, content: Vec<View>, max_width: f64) -> View {
        View::from(
            ScrollViewer::new().content(View::from(
                Border::new()
                    .padding(Thickness::new(40.0, 36.0, 40.0, 48.0))
                    .content(View::from(
                        StackPanel::new()
                            .spacing(20.0)
                            .max_width(max_width)
                            .horizontal_alignment(HorizontalAlignment::Center)
                            .children(content),
                    )),
            )),
        )
    }

    // ----- dialogs and errors -----

    fn dialog_view(&self, context: &mut ViewContext<Self>) -> ContentDialog {
        let on_closed = context.callback(|r: ContentDialogResult| Msg::DialogClosed(r));
        match self.dialog {
            Some(Dialog::DeleteSession) => {
                let title = self
                    .delete_target
                    .and_then(|i| self.sessions.get(i))
                    .map(|s| s.title.clone())
                    .unwrap_or_default();
                ContentDialog::new()
                    .is_open(true)
                    .title("Delete chat?")
                    .content(View::from(
                        TextBlock::new()
                            .text(format!("“{title}” will be deleted from this computer."))
                            .font_family(theme::FONT_UI)
                            .text_wrapping(TextWrapping::Wrap),
                    ))
                    .primary_button_text("Delete")
                    .close_button_text("Cancel")
                    .on_closed(on_closed)
            }
            Some(Dialog::UnloadModel) => {
                // Issue #40: confirm before POST /api/unload.
                let title = self
                    .loaded_model()
                    .map(|m| display_name(&m.id).0)
                    .unwrap_or_default();
                ContentDialog::new()
                    .is_open(true)
                    .title("Unload model?")
                    .content(View::from(
                        TextBlock::new()
                            .text(format!("“{title}” will be unloaded from the engine. The conversation stays on this computer."))
                            .font_family(theme::FONT_UI)
                            .text_wrapping(TextWrapping::Wrap),
                    ))
                    .primary_button_text("Unload")
                    .close_button_text("Cancel")
                    .on_closed(on_closed)
            }
            None => ContentDialog::new().is_open(false).on_closed(on_closed),
        }
    }

    /// Issue #102: called only while an error exists — main_column mounts this
    /// cell conditionally, so there is no no-error branch anymore; the empty
    /// TextBlock that used to reserve the Auto row's line height is gone.
    fn error_view(&self, message: &str, context: &mut ViewContext<Self>) -> View {
        View::from(
            Border::new()
                .padding(Thickness::new(20.0, 8.0, 20.0, 8.0))
                .content(View::from(
                    InfoBar::new()
                        .title("Error")
                        .message(message)
                        .severity(InfoBarSeverity::Error)
                        .is_open(true)
                        .is_closable(true)
                        .on_closed(context.message(Msg::DismissError)),
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_path_is_unique_per_distinct_content() {
        // Issue #63(b) acceptance: two different artifacts opened in the
        // browser produce two different temp files, both intact.
        let dir = std::path::Path::new("C:/temp");
        let a = preview_temp_path_in(dir, "<html><title>One</title></html>");
        let b = preview_temp_path_in(dir, "<html><title>Two</title></html>");
        assert_ne!(a, b);
        assert_ne!(a.file_name(), b.file_name());
        assert!(a.starts_with(dir));
        assert!(b.starts_with(dir));
    }

    #[test]
    fn temp_path_is_stable_for_identical_content() {
        // Documented decision: same input → same path (the file's bytes
        // would be identical anyway, so re-opening clobbers nothing).
        let dir = std::path::Path::new("C:/temp");
        let html = "<html><title>Same</title></html>";
        assert_eq!(preview_temp_path_in(dir, html), preview_temp_path_in(dir, html));
    }

    #[test]
    fn temp_path_name_carries_the_content_hash() {
        let dir = std::path::Path::new("C:/temp");
        let path = preview_temp_path_in(dir, "hello");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(name, format!("strata-preview-{:016x}.html", fnv1a64(b"hello")));
        assert!(name.starts_with("strata-preview-"));
        assert!(name.ends_with(".html"));
        // The real helper targets the process temp dir with the same scheme.
        let real = preview_temp_path("hello");
        assert_eq!(real.file_name(), path.file_name());
        assert!(real.starts_with(std::env::temp_dir()));
    }

    #[test]
    fn fnv1a64_matches_published_test_vectors() {
        // FNV-1a 64-bit reference vectors (stable across runs/platforms).
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
    }

    /// Issue #94: the browser fallback spawns `cmd /c start` with
    /// CREATE_NO_WINDOW on Windows so no console/terminal window pops; the
    /// flag must not break the spawn itself. Pins the constant and proves a
    /// console-subsystem child still spawns and exits 0 with the flag under
    /// the fallback's inherited stdio. Window suppression itself is verified
    /// empirically (EnumWindows A/B, see the issue #94 dev notes) — a unit
    /// test cannot observe top-level windows from a console parent.
    #[cfg(windows)]
    #[test]
    fn create_no_window_fallback_child_still_spawns() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/c", "exit", "0"]);
        cmd.creation_flags(CREATE_NO_WINDOW);
        let status = cmd.status().expect("spawn cmd with CREATE_NO_WINDOW");
        assert!(status.success());
    }

    #[test]
    fn clean_form_adopts_the_engine_reported_dir() {
        // First launch: the form still shows the loaded value, so the engine's
        // dir is adopted into it (issue #24, acceptance criterion 2).
        let (mut form, mut engine) = (String::from("A"), String::from("A"));
        apply_engine_models_dir(&mut form, &mut engine, "B");
        assert_eq!(form, "B");
        assert_eq!(engine, "B");
        // A clean form keeps tracking the engine on later refreshes.
        apply_engine_models_dir(&mut form, &mut engine, "C");
        assert_eq!(form, "C");
        assert_eq!(engine, "C");
    }

    #[test]
    fn dirty_form_survives_a_models_refresh() {
        // The user typed "X"; a refresh must not clobber it, while the reported
        // dir is still remembered for Models-page display (criterion 1).
        let (mut form, mut engine) = (String::from("X"), String::from("A"));
        apply_engine_models_dir(&mut form, &mut engine, "A");
        assert_eq!(form, "X");
        assert_eq!(engine, "A");
        apply_engine_models_dir(&mut form, &mut engine, "B");
        assert_eq!(form, "X");
        assert_eq!(engine, "B");
        // Typing the engine's dir back makes the form clean again.
        form = String::from("B");
        apply_engine_models_dir(&mut form, &mut engine, "B");
        assert_eq!(form, "B");
    }

    #[test]
    fn save_and_restart_leaves_the_form_on_the_actual_dir() {
        // The user typed and saved "X"; the restarted engine runs with "X" and
        // reports it back, so the form shows the dir the engine actually uses
        // (criterion 3) without ever being overwritten by the old engine's dir.
        let (mut form, mut engine) = (String::from("X"), String::from("A"));
        apply_engine_models_dir(&mut form, &mut engine, "X");
        assert_eq!(form, "X");
        assert_eq!(engine, "X");
        apply_engine_models_dir(&mut form, &mut engine, "X");
        assert_eq!(form, "X");
    }

    #[test]
    fn reset_form_msgs_restore_defaults_through_the_typing_path() {
        // Issue #26: Reset to defaults drives the same Msg::Set* messages as
        // typing, so every field returns to the defaults and nothing else
        // changes. Uses an explicit defaults value (not Settings::default())
        // so the test does not depend on process env vars.
        let defaults = crate::settings::Settings {
            models_dir: "D:/defaults/models".into(),
            engine_args: "--gpu".into(),
            hiprtc_path: String::new(),
            rocm_path: String::new(),
            system_prompt: String::new(),
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: None,
            monitor_cadence_ms: 500,
        };
        let mut form = crate::settings::Settings {
            models_dir: "D:/user/models".into(),
            engine_args: "--gpu --backend hip --ctx 8192".into(),
            hiprtc_path: "D:/rocm/bin/hiprtc0717.dll".into(),
            rocm_path: "D:/rocm".into(),
            system_prompt: "Be brief.".into(),
            temperature: Some(0.7),
            top_p: Some(0.9),
            top_k: Some(40),
            max_tokens: Some(128),
            monitor_cadence_ms: 2000,
        };
        for m in reset_form_msgs(&defaults) {
            assert!(apply_form_msg(&mut form, &m));
        }
        assert_eq!(form, defaults);
    }

    #[test]
    fn apply_form_msg_casts_number_fields_like_the_field_handlers() {
        // The NumberBox hands over f64; the stored types are f32/u32 and
        // None clears the option (empty = engine default).
        let mut form = crate::settings::Settings {
            models_dir: String::new(),
            engine_args: String::new(),
            hiprtc_path: String::new(),
            rocm_path: String::new(),
            system_prompt: String::new(),
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: Some(128),
            monitor_cadence_ms: 500,
        };
        assert!(apply_form_msg(&mut form, &Msg::SetTemperature(Some(0.5))));
        assert_eq!(form.temperature, Some(0.5f32));
        assert!(apply_form_msg(&mut form, &Msg::SetTopP(Some(0.9))));
        assert_eq!(form.top_p, Some(0.9f32));
        assert!(apply_form_msg(&mut form, &Msg::SetTopK(Some(40.0))));
        assert_eq!(form.top_k, Some(40u32));
        assert!(apply_form_msg(&mut form, &Msg::SetMaxTokens(None)));
        assert_eq!(form.max_tokens, None);
    }

    #[test]
    fn apply_form_msg_ignores_non_field_messages() {
        // Reset must only ever travel through Msg::Set*; any other message
        // leaves the form untouched.
        let mut form = crate::settings::Settings {
            models_dir: "D:/x".into(),
            engine_args: "--gpu".into(),
            hiprtc_path: String::new(),
            rocm_path: String::new(),
            system_prompt: String::new(),
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: None,
            monitor_cadence_ms: 500,
        };
        let before = form.clone();
        assert!(!apply_form_msg(&mut form, &Msg::SaveSettings));
        assert!(!apply_form_msg(&mut form, &Msg::ResetSettings));
        assert!(!apply_form_msg(&mut form, &Msg::RestartEngine));
        assert_eq!(form, before);
    }

    /// A fully-populated Settings with recognizable values, for the
    /// unsaved-changes badge tests (issue #27).
    fn sample_settings(models_dir: &str, temperature: Option<f32>) -> crate::settings::Settings {
        crate::settings::Settings {
            models_dir: models_dir.into(),
            engine_args: "--gpu --backend hip".into(),
            hiprtc_path: "D:/rocm/bin/hiprtc0717.dll".into(),
            rocm_path: "D:/rocm".into(),
            system_prompt: "Be brief.".into(),
            temperature,
            top_p: Some(0.9),
            top_k: Some(40),
            max_tokens: Some(128),
            monitor_cadence_ms: 500,
        }
    }

    #[test]
    fn badge_hidden_when_form_matches_last_saved() {
        // Criterion 2: launching with an existing settings.json puts the same
        // values in the form and the snapshot, so no badge shows.
        let s = sample_settings("D:/models", Some(0.7));
        assert!(!has_unsaved_changes(&s, &s, false));
        assert!(!has_unsaved_changes(&s, &s, true));
    }

    #[test]
    fn badge_shows_for_any_edited_field_and_hides_after_save() {
        // Criterion 1: editing any Settings field shows the badge; a
        // successful Save re-syncs the snapshot and hides it again.
        let saved = sample_settings("D:/models", Some(0.7));
        let edits: Vec<Box<dyn Fn(&mut crate::settings::Settings)>> = vec![
            Box::new(|s| s.models_dir = "D:/other".into()),
            Box::new(|s| s.engine_args = "--gpu --ctx 8192".into()),
            Box::new(|s| s.hiprtc_path = "D:/other/hiprtc.dll".into()),
            Box::new(|s| s.rocm_path = "D:/other-rocm".into()),
            Box::new(|s| s.system_prompt = "Be terse.".into()),
            Box::new(|s| s.temperature = Some(0.2)),
            Box::new(|s| s.top_p = None),
            Box::new(|s| s.top_k = Some(1)),
            Box::new(|s| s.max_tokens = None),
            Box::new(|s| s.monitor_cadence_ms = 250),
        ];
        for edit in edits {
            let mut form = saved.clone();
            edit(&mut form);
            assert!(has_unsaved_changes(&form, &saved, false));
            // The snapshot the save wrote equals the form: badge hidden.
            assert!(!has_unsaved_changes(&form, &form, false));
        }
    }

    #[test]
    fn badge_survives_when_the_save_snapshot_lags_the_form() {
        // The user kept typing while a save was in flight: the snapshot is
        // what was written, the form has moved on, so the badge must stay.
        let saved = sample_settings("D:/models", Some(0.7));
        let mut form = saved.clone();
        form.system_prompt = "Be terse.".into();
        assert!(has_unsaved_changes(&form, &saved, false));
    }

    #[test]
    fn reset_to_defaults_shows_the_badge_when_defaults_differ() {
        // Criterion 4 with issue #26: Reset drives the same Msg::Set* path as
        // typing, so the reset form compares against the snapshot like any
        // other edit.
        let saved = sample_settings("D:/models", Some(0.7));
        let defaults = sample_settings("D:/defaults/models", None);
        let mut form = saved.clone();
        for m in reset_form_msgs(&defaults) {
            assert!(apply_form_msg(&mut form, &m));
        }
        assert_eq!(form, defaults);
        assert!(has_unsaved_changes(&form, &saved, false));
        // Defaults already saved: reset leaves nothing unsaved.
        assert!(!has_unsaved_changes(&form, &defaults, false));
    }

    #[test]
    fn engine_adopted_models_dir_does_not_raise_the_badge() {
        // Criterion 5 with issue #24: an engine /api/models report adopted
        // into a clean form field is not a user edit.
        let saved = sample_settings("D:/models", Some(0.7));
        let mut form = saved.clone();
        form.models_dir = "D:/engine-reported".into();
        // Engine-set provenance: the models_dir difference is ignored...
        assert!(!has_unsaved_changes(&form, &saved, true));
        // ...but the same difference made by typing (flag cleared) counts.
        assert!(has_unsaved_changes(&form, &saved, false));
        // Other fields still compare while the flag is set.
        form.system_prompt = "Be terse.".into();
        assert!(has_unsaved_changes(&form, &saved, true));
    }

    #[test]
    fn engine_models_dir_adoption_reports_only_value_changes() {
        // The Msg::Models handler sets the engine provenance flag only when
        // the adoption actually moves the form value; a no-op adoption into a
        // field the user typed must not clear the badge.
        let (mut form, mut engine) = (String::from("A"), String::from("A"));
        // Clean form, new reported dir: adopted, value moved.
        assert!(apply_engine_models_dir(&mut form, &mut engine, "B"));
        assert_eq!(form, "B");
        assert_eq!(engine, "B");
        // Same dir reported again: adopted but no value change.
        assert!(!apply_engine_models_dir(&mut form, &mut engine, "B"));
        // Dirty form (user typed "X"): refresh must not clobber, no adoption.
        form = String::from("X");
        assert!(!apply_engine_models_dir(&mut form, &mut engine, "C"));
        assert_eq!(form, "X");
        assert_eq!(engine, "C");
    }

    #[test]
    fn poll_health_marks_stale_after_three_failures_and_recovers() {
        // Issue #15: 1-2 failures warn but stay fresh; the 3rd consecutive
        // poll without data marks the readings stale; a success clears all.
        let mut h = PollHealth::default();
        assert_eq!(h.failures, 0);
        assert!(!h.is_stale());
        assert_eq!(h.last_ok, None);

        h.record_unreachable();
        h.record_unreachable();
        assert_eq!(h.failures, 2);
        assert!(!h.is_stale());

        h.record_unreachable();
        assert!(h.is_stale());
        h.record_unreachable();
        assert!(h.is_stale());

        let now = Instant::now();
        h.record_ok(now);
        assert_eq!(h.failures, 0);
        assert_eq!(h.unreachable, 0);
        assert!(!h.is_stale());
        assert_eq!(h.last_ok, Some(now));
        assert_eq!(h.last_http, None);
    }

    #[test]
    fn poll_health_keeps_the_last_success_through_failures() {
        // The banner must still be able to say "showing data from <time>"
        // while polls fail, so failures must not erase the last-ok stamp.
        let mut h = PollHealth::default();
        let t = Instant::now();
        h.record_ok(t);
        h.record_unreachable();
        assert_eq!(h.failures, 1);
        assert_eq!(h.unreachable, 1);
        assert_eq!(h.last_ok, Some(t));
        // A later success restamps it.
        let later = t + Duration::from_secs(10);
        h.record_ok(later);
        assert_eq!(h.last_ok, Some(later));
        assert_eq!(h.failures, 0);
    }

    #[test]
    fn poll_health_distinguishes_http_answers_from_unreachable() {
        // Issue #15 QA round 1: `GET /slots` answers 503 "no model loaded"
        // while idle — the engine is reachable, so this must not count as
        // unreachable (no "engine unreachable" banner, no restart CTA, no
        // amber dot), though the missing data still ages toward stale.
        let mut h = PollHealth::default();
        h.record_http(503, "no model loaded".into());
        assert_eq!(h.failures, 1);
        assert_eq!(h.unreachable, 0);
        assert_eq!(h.last_http, Some((503, "no model loaded".into())));
        assert!(!h.is_stale());

        h.record_http(503, "no model loaded".into());
        h.record_http(503, "no model loaded".into());
        assert!(h.is_stale()); // data would be aging if any were on screen
        assert_eq!(h.unreachable, 0); // but never "unreachable"

        // An HTTP answer also proves reachability after transport failures.
        let mut h = PollHealth::default();
        h.record_unreachable();
        h.record_unreachable();
        assert_eq!(h.unreachable, 2);
        h.record_http(503, "no model loaded".into());
        assert_eq!(h.unreachable, 0);
        assert_eq!(h.failures, 3);

        // Success clears the HTTP error message.
        h.record_ok(Instant::now());
        assert_eq!(h.last_http, None);
        assert_eq!(h.failures, 0);
    }

    #[test]
    fn stats_poll_interval_gates_on_page_cadence_and_pause() {
        // Issue #16: the user's cadence on the Monitor page, the reduced 2 s
        // cadence on every other page (status bar stays live), and no polls
        // at all while paused. An out-of-range cadence falls back to the
        // default.
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 500, false), Some(500));
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 250, false), Some(250));
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 1000, false), Some(1000));
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 2000, false), Some(2000));
        assert_eq!(stats_poll_interval_ms(Page::Chat, 500, false), Some(2000));
        assert_eq!(stats_poll_interval_ms(Page::Models, 250, false), Some(2000));
        assert_eq!(stats_poll_interval_ms(Page::Settings, 2000, false), Some(2000));
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 500, true), None);
        assert_eq!(stats_poll_interval_ms(Page::Chat, 500, true), None);
        assert_eq!(stats_poll_interval_ms(Page::Monitor, 999, false), Some(500));
    }

    #[test]
    fn stale_mark_is_suspended_while_paused() {
        // Issue #16 x #15: paused polls are intentional, not failures — the
        // stale mark (and everything gated on it, e.g. #44's fit-badge
        // freshness) is suspended while paused and returns on resume if the
        // failures earned before the pause still stand.
        let mut h = PollHealth::default();
        for _ in 0..POLL_STALE_AFTER {
            h.record_unreachable();
        }
        assert!(h.is_stale());
        assert!(!stale_marked(&h, true)); // paused: suspended
        assert!(stale_marked(&h, false)); // resumed: failures still count
        let fresh = PollHealth::default();
        assert!(!stale_marked(&fresh, true));
        assert!(!stale_marked(&fresh, false));
        // Reduced-cadence semantics: 3 missed polls at 2 s = 6 s of aging
        // before the mark appears — the same counter, a slower clock.
        let mut slow = PollHealth::default();
        slow.record_unreachable();
        slow.record_unreachable();
        assert!(!stale_marked(&slow, false));
        slow.record_unreachable();
        assert!(stale_marked(&slow, false));
    }

    #[test]
    fn cadence_labels_read_naturally() {
        assert_eq!(cadence_label(250), "250 ms");
        assert_eq!(cadence_label(500), "500 ms");
        assert_eq!(cadence_label(1000), "1 s");
        assert_eq!(cadence_label(2000), "2 s");
    }

    #[test]
    fn apply_form_msg_sanitizes_the_monitor_cadence() {
        // Issue #16: the cadence travels the same form path as typing
        // (issue #26/#27 machinery) and out-of-range values fall back to the
        // default.
        let mut form = sample_settings("D:/models", Some(0.7));
        assert!(apply_form_msg(&mut form, &Msg::SetMonitorCadence(250)));
        assert_eq!(form.monitor_cadence_ms, 250);
        assert!(apply_form_msg(&mut form, &Msg::SetMonitorCadence(999)));
        assert_eq!(form.monitor_cadence_ms, 500);
    }

    #[test]
    fn format_age_buckets() {
        assert_eq!(format_age(Duration::from_secs(0)), "just now");
        assert_eq!(format_age(Duration::from_millis(4999)), "just now");
        assert_eq!(format_age(Duration::from_secs(12)), "12s ago");
        assert_eq!(format_age(Duration::from_secs(59)), "59s ago");
        assert_eq!(format_age(Duration::from_secs(60)), "1m 0s ago");
        assert_eq!(format_age(Duration::from_secs(220)), "3m 40s ago");
        assert_eq!(format_age(Duration::from_secs(3599)), "59m 59s ago");
        assert_eq!(format_age(Duration::from_secs(3600)), "1h 0m ago");
        assert_eq!(format_age(Duration::from_secs(7325)), "2h 2m ago");
    }

    #[test]
    fn format_uptime_h_mm_ss() {
        // Issue #11: the Monitor engine card shows uptime as h:mm:ss — hours
        // unpadded, minutes and seconds zero-padded.
        assert_eq!(format_uptime(0), "0:00:00");
        assert_eq!(format_uptime(7), "0:00:07");
        assert_eq!(format_uptime(59), "0:00:59");
        assert_eq!(format_uptime(60), "0:01:00");
        assert_eq!(format_uptime(3599), "0:59:59");
        assert_eq!(format_uptime(3600), "1:00:00");
        assert_eq!(format_uptime(3725), "1:02:05");
        assert_eq!(format_uptime(36000), "10:00:00");
        assert_eq!(format_uptime(360000), "100:00:00");
    }

    #[test]
    fn display_name_strips_shard_suffix_and_extension() {
        // Issue #37: a split GGUF is listed by its first shard's filename.
        assert_eq!(
            display_name("Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"),
            (String::from("Qwen4-35B-A3B-UD-IQ4_XS"), 2)
        );
        assert_eq!(
            display_name("dir/model-00001-of-00003.gguf"),
            (String::from("dir/model"), 3)
        );
    }

    #[test]
    fn display_name_single_file_and_passthrough() {
        // Single-file models show the filename without .gguf.
        assert_eq!(display_name("model.gguf"), (String::from("model"), 1));
        // Ids with no shard suffix and non-GGUF ids are unchanged.
        assert_eq!(display_name("model"), (String::from("model"), 1));
        assert_eq!(display_name("readme.txt"), (String::from("readme.txt"), 1));
        assert_eq!(
            display_name("model-00001-of-00002.bin"),
            (String::from("model-00001-of-00002.bin"), 1)
        );
    }

    #[test]
    fn display_name_malformed_suffixes_keep_the_filename() {
        // Not a valid `-NNNNN-of-NNNNN` suffix (the engine's shard_parts
        // agrees): only the .gguf extension comes off, shard count stays 1.
        for (id, want) in [
            ("model-0001-of-0002.gguf", "model-0001-of-0002"),
            ("model-00001-of-002.gguf", "model-00001-of-002"),
            ("model-0000a-of-00002.gguf", "model-0000a-of-00002"),
            ("model-00001-of-.gguf", "model-00001-of-"),
            ("model-of-00002.gguf", "model-of-00002"),
            ("model-00001-of-00000.gguf", "model-00001-of-00000"),
            ("model-00001-00002.gguf", "model-00001-00002"),
        ] {
            assert_eq!(display_name(id), (String::from(want), 1), "{id}");
        }
        // No .gguf at all (any case): shown exactly as-is.
        assert_eq!(
            display_name("model-00001-of-00002"),
            (String::from("model-00001-of-00002"), 1)
        );
        assert_eq!(
            display_name("model-00001-of-00002.GGUF"),
            (String::from("model-00001-of-00002.GGUF"), 1)
        );
    }

    #[test]
    fn composer_model_label_mirrors_the_status_pill() {
        // Issue #108: a resident model shows its display name; nothing
        // resident shows "No model loaded" (the status pill's residency rule).
        assert_eq!(composer_model_label(None), "No model loaded");
        assert_eq!(composer_model_label(Some("model.gguf")), "model");
        assert_eq!(
            composer_model_label(Some("stem-00001-of-00002.gguf")),
            "stem"
        );
    }

    #[test]
    fn composer_placeholder_carries_the_model_label() {
        // Issue #108 point 7 treatment: the input placeholder names the
        // loaded model, or hints explicitly when none is loaded.
        assert_eq!(
            composer_placeholder(None),
            "Message RustingStrata… (no model loaded)"
        );
        assert_eq!(
            composer_placeholder(Some("model.gguf")),
            "Message model…"
        );
    }

    #[test]
    fn enter_sends_only_plain_enter_with_text_and_no_generation() {
        // Issue #52 acceptance criteria as a pure predicate.
        assert!(enter_sends("hello", false, false));
        // Shift+Enter never sends (the newline stays).
        assert!(!enter_sends("hello", false, true));
        // Enter while generating does not send (Stop stays primary).
        assert!(!enter_sends("hello", true, false));
        // Enter on an empty (or whitespace-only) composer does nothing.
        assert!(!enter_sends("", false, false));
        assert!(!enter_sends("   ", false, false));
        assert!(!enter_sends("\n", false, false));
    }

    #[test]
    fn unload_button_enabled_only_when_nothing_is_in_flight() {
        // Issue #40 acceptance criterion 2 as a pure predicate: Unload is
        // disabled while a generation or another load is in flight (and while
        // an unload itself is in flight, so a double click cannot fire twice).
        assert!(unload_enabled(false, false, false));
        assert!(!unload_enabled(true, false, false)); // a load is in flight
        assert!(!unload_enabled(false, true, false)); // a generation is in flight
        assert!(!unload_enabled(false, false, true)); // an unload is in flight
        assert!(!unload_enabled(true, true, true));
    }

    #[test]
    fn unload_button_state_tracks_the_unload_lifecycle() {
        // Issue #40: idle → enabled; confirmed → the in-flight unload disables
        // it; failure → enabled again with the row unchanged (no refresh on
        // error, so the loaded badge stays); a generation locks it out again.
        let (mut loading, mut generating, mut unloading) = (false, false, false);
        assert!(unload_enabled(loading, generating, unloading));
        unloading = true; // DialogClosed Primary: POST /api/unload in flight
        assert!(!unload_enabled(loading, generating, unloading));
        unloading = false; // Msg::Unloaded(Err): row state unchanged, button live
        assert!(unload_enabled(loading, generating, unloading));
        generating = true; // a generation starts: unload locks out
        assert!(!unload_enabled(loading, generating, unloading));
        generating = false;
        loading = true; // another load starts: unload locks out
        assert!(!unload_enabled(loading, generating, unloading));
    }

    #[test]
    fn resident_excludes_remembered_but_asleep_models() {
        // Issue #40 (QA round 1): after an explicit unload the engine reports
        // loaded=true, unloaded=true — GET /api/models keeps the model
        // "selected" for the web page while marking it asleep. The UI must
        // treat only loaded && !unloaded as resident, so the row returns to a
        // Load button and the header shows "No model loaded" (criteria 1, 4).
        let model = |loaded: bool, unloaded: bool| ModelInfo {
            id: "m".into(),
            bytes: 0,
            loaded,
            unloaded,
            image: false,
        };
        assert!(model(true, false).resident()); // resident: badge + Unload
        assert!(!model(true, true).resident()); // remembered but asleep: Load
        assert!(!model(false, false).resident()); // merely offered
        assert!(!model(false, true).resident()); // degenerate combination
    }

    #[test]
    fn strip_trailing_line_break_removes_exactly_one_break() {
        // Issue #52: the newline Enter inserted is dropped before sending;
        // a newline the user added with Shift+Enter must survive.
        let mut text = String::from("hello\n");
        assert!(strip_trailing_line_break(&mut text));
        assert_eq!(text, "hello");

        // WinUI may report the break as \r or \r\n depending on the runtime.
        let mut text = String::from("hello\r\n");
        assert!(strip_trailing_line_break(&mut text));
        assert_eq!(text, "hello");
        let mut text = String::from("hello\r");
        assert!(strip_trailing_line_break(&mut text));
        assert_eq!(text, "hello");

        // Only one break comes off: "line one\nline two\n" keeps the first.
        let mut text = String::from("line one\nline two\n");
        assert!(strip_trailing_line_break(&mut text));
        assert_eq!(text, "line one\nline two");

        // No trailing break: nothing changes.
        let mut text = String::from("hello");
        assert!(!strip_trailing_line_break(&mut text));
        assert_eq!(text, "hello");

        // A composer holding only the inserted break empties out.
        let mut text = String::from("\n");
        assert!(strip_trailing_line_break(&mut text));
        assert_eq!(text, "");
    }

    /// Scroll metrics with a fixed 100px width; only the vertical values vary.
    fn metrics(offset: f64, viewport: f64, extent: f64) -> ScrollViewMetrics {
        ScrollViewMetrics {
            horizontal_offset: 0.0,
            vertical_offset: offset,
            viewport_width: 100.0,
            viewport_height: viewport,
            extent_width: 100.0,
            extent_height: extent,
        }
    }

    #[test]
    fn at_bottom_predicate() {
        // Short transcript: nothing to scroll, always at the bottom.
        assert!(at_bottom(&metrics(0.0, 500.0, 300.0)));
        // Exactly at the bottom, and within the epsilon above it.
        assert!(at_bottom(&metrics(300.0, 500.0, 800.0)));
        assert!(at_bottom(&metrics(298.5, 500.0, 800.0)));
        // Scrolled up: not at the bottom.
        assert!(!at_bottom(&metrics(0.0, 500.0, 800.0)));
        assert!(!at_bottom(&metrics(290.0, 500.0, 800.0)));
    }

    #[test]
    fn bottom_offset_clamps_at_zero() {
        assert_eq!(bottom_offset(&metrics(0.0, 500.0, 800.0)), 300.0);
        assert_eq!(bottom_offset(&metrics(0.0, 500.0, 300.0)), 0.0);
    }

    #[test]
    fn follow_scrolls_when_content_grows_at_the_bottom() {
        // Issue #53 criterion 1: streamed tokens keep pulling the view down
        // while the user stays at the bottom.
        let mut f = FollowState::new();
        // First measurement: short transcript, at the bottom, no scroll.
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 300.0)));
        // Tokens arrive: the extent grows past the viewport.
        assert!(f.on_metrics(&metrics(0.0, 500.0, 800.0)));
        // The scroll lands at the new bottom: no further scroll needed.
        assert!(!f.on_metrics(&metrics(300.0, 500.0, 800.0)));
        // More tokens: follow again.
        assert!(f.on_metrics(&metrics(300.0, 500.0, 950.0)));
        assert!(!f.on_metrics(&metrics(450.0, 500.0, 950.0)));
    }

    #[test]
    fn scroll_up_pins_and_bottom_resumes() {
        // Issue #53 criteria 2-3: scrolling up mid-stream pins the view; new
        // tokens must not yank it down; returning to the bottom resumes.
        let mut f = FollowState::new();
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 300.0)));
        assert!(f.on_metrics(&metrics(0.0, 500.0, 800.0)));
        assert!(!f.on_metrics(&metrics(300.0, 500.0, 800.0)));
        // The user scrolls up.
        assert!(!f.on_metrics(&metrics(120.0, 500.0, 800.0)));
        // Tokens keep arriving: the extent grows, but the pinned view stays.
        assert!(!f.on_metrics(&metrics(120.0, 500.0, 1000.0)));
        assert!(!f.on_metrics(&metrics(120.0, 500.0, 1200.0)));
        // The user scrolls back down, not yet at the bottom: still pinned.
        assert!(!f.on_metrics(&metrics(400.0, 500.0, 1200.0)));
        // Back at the bottom: following resumes, and the next growth scrolls.
        assert!(!f.on_metrics(&metrics(700.0, 500.0, 1200.0)));
        assert!(f.on_metrics(&metrics(700.0, 500.0, 1400.0)));
    }

    #[test]
    fn own_scrolls_landing_short_do_not_pin() {
        // Our scroll to the old bottom lands while the extent grew again: the
        // offset moved DOWN, so it must not read as the user scrolling up.
        let mut f = FollowState::new();
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 300.0)));
        assert!(f.on_metrics(&metrics(0.0, 500.0, 800.0)));
        // Scroll to 300 requested; the extent grew to 1000 before it landed.
        assert!(f.on_metrics(&metrics(300.0, 500.0, 1000.0)));
        assert!(!f.on_metrics(&metrics(500.0, 500.0, 1000.0)));
    }

    #[test]
    fn shrinking_extent_does_not_pin() {
        // A session switch clamps the offset down together with the extent;
        // that is not the user scrolling up.
        let mut f = FollowState::new();
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 300.0)));
        assert!(f.on_metrics(&metrics(0.0, 500.0, 2000.0)));
        assert!(!f.on_metrics(&metrics(1500.0, 500.0, 2000.0)));
        // Shorter session loaded: extent and offset both shrink.
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 600.0)));
        // ...and growth after that still follows.
        assert!(f.on_metrics(&metrics(0.0, 500.0, 900.0)));
    }

    #[test]
    fn reset_refollows_and_treats_next_metrics_as_fresh() {
        // Issue #53 criterion 4: opening a long session lands at the bottom,
        // even when the user had pinned the previous one.
        let mut f = FollowState::new();
        assert!(!f.on_metrics(&metrics(0.0, 500.0, 300.0)));
        assert!(f.on_metrics(&metrics(0.0, 500.0, 800.0)));
        assert!(!f.on_metrics(&metrics(300.0, 500.0, 800.0)));
        // The user scrolls up and pins...
        assert!(!f.on_metrics(&metrics(50.0, 500.0, 800.0)));
        // ...then opens another (long) session: reset() re-follows, and the
        // first metrics of the new content scroll to the bottom.
        f.reset();
        assert!(f.on_metrics(&metrics(50.0, 500.0, 1500.0)));
    }

    #[test]
    fn relative_time_buckets() {
        // Issue #54: just now / minutes / hours / yesterday / days.
        let now = 1_700_000_000u64;
        assert_eq!(relative_time(now, now), "just now");
        assert_eq!(relative_time(now - 59, now), "just now");
        // Clock skew: a future `at` still reads as "just now".
        assert_eq!(relative_time(now + 300, now), "just now");
        assert_eq!(relative_time(now - 60, now), "1m ago");
        assert_eq!(relative_time(now - 5 * 60, now), "5m ago");
        assert_eq!(relative_time(now - 59 * 60, now), "59m ago");
        assert_eq!(relative_time(now - 3600, now), "1h ago");
        assert_eq!(relative_time(now - 2 * 3600, now), "2h ago");
        assert_eq!(relative_time(now - 23 * 3600, now), "23h ago");
        assert_eq!(relative_time(now - 86_400, now), "yesterday");
        assert_eq!(relative_time(now - 172_799, now), "yesterday");
        assert_eq!(relative_time(now - 172_800, now), "2d ago");
        assert_eq!(relative_time(now - 6 * 86_400, now), "6d ago");
    }

    #[test]
    fn relative_time_falls_back_to_the_utc_date() {
        // Issue #54: a week or more old shows the date, not a day count.
        // 1_700_000_000 = 2023-11-14T22:13:20Z.
        let at = 1_700_000_000u64;
        assert_eq!(relative_time(at, at + 7 * 86_400), "2023-11-14");
        assert_eq!(relative_time(at, at + 365 * 86_400), "2023-11-14");
        // The civil-from-days math round-trips epoch and a leap day.
        assert_eq!(format_date_utc(0), "1970-01-01");
        assert_eq!(format_date_utc(1_582_934_400), "2020-02-29");
    }

    #[test]
    fn sort_by_recency_orders_most_recent_first() {
        // Issue #54: rows are ordered by `at` descending, client-side.
        let s = |id: &str, at: u64| SessionSummary {
            id: id.into(),
            title: id.into(),
            at,
            project: None,
        };
        fn ids(list: &[SessionSummary]) -> Vec<&str> {
            list.iter().map(|x| x.id.as_str()).collect()
        }
        let mut list = vec![s("a", 3), s("b", 1), s("c", 2)];
        sort_by_recency(&mut list);
        assert_eq!(ids(&list), vec!["a", "c", "b"]);
        // Stable: equal `at` keeps the incoming order.
        let mut list = vec![s("a", 1), s("b", 1), s("c", 2)];
        sort_by_recency(&mut list);
        assert_eq!(ids(&list), vec!["c", "a", "b"]);
        // Already sorted (the server's answer) stays untouched.
        let mut list = vec![s("a", 2), s("b", 1)];
        sort_by_recency(&mut list);
        assert_eq!(ids(&list), vec!["a", "b"]);
    }

    #[test]
    fn clock_time_formats_hh_mm_ss_utc() {
        // Issue #13: the recent-requests table's time column.
        assert_eq!(format_clock_utc(0), "00:00:00");
        assert_eq!(format_clock_utc(3_661), "01:01:01");
        assert_eq!(format_clock_utc(86_399), "23:59:59");
        assert_eq!(format_clock_utc(86_400), "00:00:00");
        // 1_700_000_000 = 2023-11-14T22:13:20Z.
        assert_eq!(format_clock_utc(1_700_000_000), "22:13:20");
    }

    #[test]
    fn decode_tok_s_is_completion_over_the_decode_window() {
        // Issue #13: implied decode rate, computed client-side.
        assert_eq!(decode_tok_s(20, 2000.0), Some(10.0));
        assert_eq!(decode_tok_s(100, 2500.0), Some(40.0));
        // Undefined without a decode window: the table shows a dash.
        assert_eq!(decode_tok_s(20, 0.0), None);
        assert_eq!(decode_tok_s(0, 0.0), None);
        // The table formats the rate to one decimal.
        assert_eq!(
            format!("{:.1}", decode_tok_s(20, 1500.0).unwrap()),
            "13.3"
        );
    }

    #[test]
    fn format_mean_ms_shows_one_decimal_or_a_dash() {
        // Issue #18: the per-chat totals card formats mean prefill/decode
        // ms to one decimal; no counted reply yet means a dash (the mean
        // helpers guard the divide-by-zero upstream).
        assert_eq!(format_mean_ms(Some(200.0)), "200.0");
        assert_eq!(format_mean_ms(Some(66.666)), "66.7");
        assert_eq!(format_mean_ms(None), "—");
    }

    fn recent_stats(entries: &[(u64, &str)]) -> serde_json::Value {
        serde_json::json!({ "recent": entries.iter().map(|(at, model)| serde_json::json!({
            "at": at,
            "model": model,
            "system_tokens": 0,
            "cached_tokens": 0,
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "prefill_ms": 100.0,
            "decode_ms": 500.0,
            "finish": "stop"
        })).collect::<Vec<_>>() })
    }

    #[test]
    fn recent_rows_are_newest_first_with_a_stable_tiebreak() {
        // Issue #13: the wire array is oldest first; the table newest first.
        // Equal `at` (second resolution) keeps arrival order, latest first.
        let stats = recent_stats(&[(1, "a"), (2, "b"), (2, "c"), (3, "d")]);
        let rows = recent_rows(&stats);
        let models: Vec<&str> = rows.iter().map(|r| r.model.as_str()).collect();
        assert_eq!(models, vec!["d", "c", "b", "a"]);
        // Re-parsing the same payload yields the same order: the 500 ms poll
        // never reshuffles existing rows.
        assert_eq!(rows, recent_rows(&stats));
        // Per-row fields come through unchanged.
        assert_eq!(rows[0].at, 3);
        assert_eq!(rows[0].prompt_tokens, 10);
        assert_eq!(rows[0].completion_tokens, 5);
        assert_eq!(rows[0].prefill_ms, 100.0);
        assert_eq!(rows[0].decode_ms, 500.0);
        assert_eq!(rows[0].finish, "stop");
        // Missing or empty `recent` parses to no rows (empty state).
        assert!(recent_rows(&serde_json::json!({})).is_empty());
        assert!(recent_rows(&serde_json::json!({ "recent": [] })).is_empty());
    }

    #[test]
    fn recent_rows_cap_at_fifteen_unless_show_all() {
        // Issue #13: cap displayed rows with a show-all toggle.
        let entries: Vec<(u64, String)> = (0..20).map(|i| (i, format!("m{i}"))).collect();
        let refs: Vec<(u64, &str)> = entries.iter().map(|(at, m)| (*at, m.as_str())).collect();
        let rows = recent_rows(&recent_stats(&refs));
        assert_eq!(rows.len(), 20);
        // Newest first, so the cap keeps the latest rows.
        assert_eq!(cap_recent(&rows, false).len(), RECENT_CAP);
        assert_eq!(cap_recent(&rows, false)[0].at, 19);
        assert_eq!(cap_recent(&rows, true).len(), 20);
        // At or under the cap, everything shows either way.
        let few = &rows[..RECENT_CAP];
        assert_eq!(cap_recent(few, false).len(), RECENT_CAP);
        assert_eq!(cap_recent(few, true).len(), RECENT_CAP);
    }

    #[test]
    fn slot_context_ratio_fills_proportionally_and_clamps() {
        // Issue #14: the bar fills proportionally to n_ctx_processed / n_ctx.
        assert_eq!(slot_context_ratio(0, 4096), 0.0);
        assert_eq!(slot_context_ratio(1024, 4096), 0.25);
        assert_eq!(slot_context_ratio(4096, 4096), 1.0);
        // Over-full and context-less records clamp instead of overflowing.
        assert_eq!(slot_context_ratio(8192, 4096), 1.0);
        assert_eq!(slot_context_ratio(100, 0), 0.0);
    }

    #[test]
    fn slot_row_parses_the_snapshot_fields() {
        // Issue #14: structured rows read the SlotSnapshot JSON fields.
        let v = serde_json::json!({
            "id": 1,
            "n_ctx": 4096,
            "is_processing": true,
            "n_prompt_tokens": 100,
            "n_prompt_tokens_processed": 40,
            "n_ctx_processed": 1024,
            "n_cache_tokens": 512,
            "owner": 7,
            "search_start": 0,
            "n_evaluated_tokens": 33
        });
        let row = SlotRow::from_json(&v);
        assert_eq!(row.id, 1);
        assert!(row.busy);
        assert_eq!(row.n_ctx, 4096);
        assert_eq!(row.n_ctx_processed, 1024);
        assert_eq!(row.n_cache_tokens, 512);
        assert_eq!(row.n_evaluated_tokens, 33);
        assert_eq!(row.context_ratio(), 0.25);
        // Missing fields fall back to idle/zero, never a panic.
        let empty = SlotRow::from_json(&serde_json::json!({}));
        assert_eq!(
            empty,
            SlotRow {
                id: 0,
                busy: false,
                n_ctx: 0,
                n_ctx_processed: 0,
                n_cache_tokens: 0,
                n_evaluated_tokens: 0
            }
        );
        assert_eq!(empty.context_ratio(), 0.0);
    }

    #[test]
    fn slots_empty_state_distinguishes_503_501_and_transport_failures() {
        // Issue #14 + #15: 503/501 are expected empty states from a reachable
        // engine; only a transport failure is the unreachable alarm.
        let mut h = PollHealth::default();
        assert_eq!(slots_empty_state(&h), SlotsEmptyState::Waiting);

        h.record_http(503, "no model loaded".into());
        assert_eq!(slots_empty_state(&h), SlotsEmptyState::NoModelLoaded);

        h.record_http(501, "slot state is not available for this model".into());
        assert_eq!(slots_empty_state(&h), SlotsEmptyState::NotAvailable);

        h.record_http(500, "boom".into());
        assert_eq!(
            slots_empty_state(&h),
            SlotsEmptyState::HttpMessage("boom".into())
        );

        // A transport failure overrides any earlier HTTP answer.
        h.record_unreachable();
        assert_eq!(slots_empty_state(&h), SlotsEmptyState::Unreachable);

        // An HTTP answer clears the unreachable count again (reachable).
        h.record_http(503, "no model loaded".into());
        assert_eq!(slots_empty_state(&h), SlotsEmptyState::NoModelLoaded);
    }

    #[test]
    fn slots_empty_messages_explain_each_state() {
        // Issue #14 acceptance: 503 renders a "no model loaded" explanation,
        // 501 renders "slot state not available for this backend".
        assert!(slots_empty_message(&SlotsEmptyState::NoModelLoaded).contains("no model loaded"));
        assert_eq!(
            slots_empty_message(&SlotsEmptyState::NotAvailable),
            "slot state not available for this backend"
        );
        assert!(slots_empty_message(&SlotsEmptyState::Unreachable).contains("failing"));
        assert!(slots_empty_message(&SlotsEmptyState::Waiting).contains("waiting"));
        assert_eq!(
            slots_empty_message(&SlotsEmptyState::HttpMessage("custom".into())),
            "custom"
        );
    }

    #[test]
    fn wake_status_reports_the_elapsed_wait() {
        // Issue #80: while the engine wake-loads a model the status line says
        // what is happening and how long the wait has run.
        let s = wake_status(Duration::from_secs(12));
        assert!(s.contains("waiting for the engine"), "{s}");
        assert!(s.contains("12s"), "{s}");
        assert!(wake_status(Duration::from_secs(0)).contains("0s"));
    }

    #[test]
    fn empty_reply_hint_shows_the_wake_state_only_while_waiting() {
        // Issue #80: a generating reply with no content yet shows a plain
        // ellipsis; once the engine is still answering the request head (model
        // loading) it shows the wake hint; idle shows nothing.
        assert_eq!(empty_reply_hint(true, false), "…");
        assert_eq!(
            empty_reply_hint(true, true),
            "waking the model — large models can take ~30 s…"
        );
        assert_eq!(empty_reply_hint(false, false), "");
        assert_eq!(empty_reply_hint(false, true), "");
    }

    #[test]
    fn save_failure_does_not_clobber_an_existing_error() {
        // Issue #80 (QA round 1): when the distinct chat error is on screen and
        // the follow-up session save also fails (dead engine), the chat error
        // stays primary; with no error displayed the save failure surfaces as
        // before.
        assert_eq!(
            save_failure_error(&None, "refused".into()),
            Some("saving session: refused".into())
        );
        assert_eq!(
            save_failure_error(&Some("connect: refused (os error 10061)".into()), "refused".into()),
            None
        );
    }

    #[test]
    fn fit_classification_boundaries() {
        // Issue #44: the pure classification, at every boundary.
        // Unknown: no limit reported, a zero limit, a zero-byte model.
        assert_eq!(classify_fit(4 * 1024 * 1024 * 1024, None), FitClass::Unknown);
        assert_eq!(classify_fit(4 * 1024 * 1024 * 1024, Some(0)), FitClass::Unknown);
        assert_eq!(classify_fit(0, Some(8 * 1024 * 1024 * 1024)), FitClass::Unknown);
        // Fits: at or under 85% of the limit (the tight boundary is inclusive
        // on the Fits side).
        assert_eq!(classify_fit(85, Some(100)), FitClass::Fits);
        assert_eq!(classify_fit(4 * 1024 * 1024 * 1024, Some(8 * 1024 * 1024 * 1024)), FitClass::Fits);
        // Tight: over 85% up to and including exactly the limit.
        assert_eq!(classify_fit(86, Some(100)), FitClass::Tight);
        assert_eq!(classify_fit(100, Some(100)), FitClass::Tight);
        assert_eq!(
            classify_fit(7 * 1024 * 1024 * 1024 + 512 * 1024 * 1024, Some(8 * 1024 * 1024 * 1024)),
            FitClass::Tight
        );
        // TooLarge: over the limit — the issue's 29.8 GiB model on an 8 GiB GPU.
        assert_eq!(classify_fit(101, Some(100)), FitClass::TooLarge);
        assert_eq!(classify_fit(32036540704, Some(8 * 1024 * 1024 * 1024)), FitClass::TooLarge);
    }

    #[test]
    fn fit_limit_prefers_vram_total_then_ram_cap() {
        // Issue #44: the limit comes from the last /api/stats answer.
        let gib = 1024u64 * 1024 * 1024;
        // VRAM total wins when both are reported.
        assert_eq!(
            fit_limit(&serde_json::json!({"vram": [1000, 8 * gib], "ram_cap": 16 * gib})),
            Some(("GPU VRAM total", 8 * gib))
        );
        // CPU/offload path: no VRAM total, the RAM cap binds.
        assert_eq!(
            fit_limit(&serde_json::json!({"vram": null, "ram_cap": 16 * gib})),
            Some(("host RAM cap", 16 * gib))
        );
        // A zero VRAM total is not a limit; fall back to the RAM cap.
        assert_eq!(
            fit_limit(&serde_json::json!({"vram": [0, 0], "ram_cap": 16 * gib})),
            Some(("host RAM cap", 16 * gib))
        );
        // Idle engine (verified by curl): both null — no limit, badge unknown.
        assert_eq!(fit_limit(&serde_json::json!({"vram": null, "ram_cap": null})), None);
        assert_eq!(fit_limit(&serde_json::json!({})), None);
        // Malformed vram does not panic and does not mask the RAM cap.
        assert_eq!(
            fit_limit(&serde_json::json!({"vram": "n/a", "ram_cap": 16 * gib})),
            Some(("host RAM cap", 16 * gib))
        );
    }

    // ----- issue #12: Monitor cards for the exposed-but-unused counters -----

    #[test]
    fn rss_card_shows_used_over_cap_when_a_cap_is_reported() {
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(
            rss_card(3 * gib, Some(16 * gib)),
            (
                "3.0 GiB / 16.0 GiB".to_string(),
                "RSS / host RAM cap".to_string()
            )
        );
        // Sub-GiB values keep the MiB formatting on both sides.
        assert_eq!(
            rss_card(512 * 1024 * 1024, Some(2 * gib)),
            (
                "512 MiB / 2.0 GiB".to_string(),
                "RSS / host RAM cap".to_string()
            )
        );
    }

    #[test]
    fn rss_card_falls_back_to_plain_rss_without_a_cap() {
        // No model loaded (verified by curl): ram_cap is null.
        assert_eq!(
            rss_card(512 * 1024 * 1024, None),
            ("512 MiB".to_string(), "engine RSS".to_string())
        );
        // A zero cap reads as absent, as in fit_limit.
        assert_eq!(
            rss_card(512 * 1024 * 1024, Some(0)),
            ("512 MiB".to_string(), "engine RSS".to_string())
        );
    }

    #[test]
    fn kv_cache_card_computes_the_hit_rate() {
        assert_eq!(
            kv_cache_card(75, 25),
            ("75 / 25".to_string(), "75% hit rate".to_string())
        );
        assert_eq!(
            kv_cache_card(1, 2),
            ("1 / 2".to_string(), "33% hit rate".to_string())
        );
        assert_eq!(
            kv_cache_card(0, 10),
            ("0 / 10".to_string(), "0% hit rate".to_string())
        );
    }

    #[test]
    fn kv_cache_card_guards_zero_lookups() {
        // Hits + misses == 0: the rate is undefined, no divide-by-zero.
        assert_eq!(
            kv_cache_card(0, 0),
            ("0 / 0".to_string(), "no lookups yet".to_string())
        );
    }

    #[test]
    fn busy_card_reads_zero_while_idle() {
        assert_eq!(
            busy_card(0, 0),
            ("0".to_string(), "0 live tokens".to_string())
        );
        assert_eq!(
            busy_card(2, 137),
            ("2".to_string(), "137 live tokens".to_string())
        );
    }

    #[test]
    fn prompt_progress_card_formats_read_over_total() {
        assert_eq!(
            prompt_progress_card(128, 512),
            (
                "128 / 512".to_string(),
                "prompt tokens read / total".to_string()
            )
        );
        assert_eq!(
            prompt_progress_card(0, 512),
            (
                "0 / 512".to_string(),
                "prompt tokens read / total".to_string()
            )
        );
    }

    // ----- issue #59: collapsible Thoughts section -----

    #[test]
    fn thoughts_expanded_while_streaming_by_default() {
        // Criterion: while the message streams, the section is expanded and
        // follows new reasoning tokens (the poll drain re-renders).
        let state = ThoughtsState::default();
        assert!(state.expanded(true));
    }

    #[test]
    fn thoughts_collapsed_after_done_by_default() {
        // Criterion: on ChatEvent::Done the section collapses. Done needs no
        // state write — it clears `generating`, so the streaming flag goes
        // false and the derived default collapses.
        let state = ThoughtsState::default();
        assert!(!state.expanded(false));
    }

    #[test]
    fn thoughts_user_pin_open_survives_done() {
        // Criterion: collapsed once Done arrives UNLESS the user pinned it
        // open. Pinning open happens by clicking a collapsed header (e.g.
        // after Done, or after pinning closed during streaming).
        let pinned_open = ThoughtsState::default().toggled(false);
        assert!(pinned_open.expanded(false));
        assert!(pinned_open.expanded(true));
    }

    #[test]
    fn thoughts_user_toggle_overrides_streaming_default() {
        // Criterion: a user toggle overrides at any time — clicking the
        // header of a streaming (expanded) message collapses it and keeps it
        // collapsed, before and after Done.
        let pinned_closed = ThoughtsState::default().toggled(true);
        assert!(!pinned_closed.expanded(true));
        assert!(!pinned_closed.expanded(false));
    }

    #[test]
    fn thoughts_toggle_roundtrip_restores_the_visual_state() {
        // Two clicks sampled at the same streaming flag return to the visual
        // state the section was in before — now as an explicit pin, which
        // therefore also wins at the other flag.
        let state = ThoughtsState::default();
        let twice = state.toggled(true).toggled(true);
        assert_eq!(twice.expanded(true), state.expanded(true));
        assert!(twice.expanded(false));
        let twice_collapsed = state.toggled(false).toggled(false);
        assert_eq!(twice_collapsed.expanded(false), state.expanded(false));
        assert!(!twice_collapsed.expanded(true));
    }

    #[test]
    fn thoughts_streaming_flag_only_for_the_last_assistant_message() {
        // The streaming default applies only to the in-flight reply: the
        // last message, an assistant message, while a generation runs.
        assert!(is_streaming_message(true, 3, 2, "assistant"));
        // Not the last message (an earlier reply): never streaming.
        assert!(!is_streaming_message(true, 3, 1, "assistant"));
        // A user message is never the streaming reply.
        assert!(!is_streaming_message(true, 3, 2, "user"));
        // Done arrived (generating cleared): nothing streams.
        assert!(!is_streaming_message(false, 3, 2, "assistant"));
        // Empty transcript edge: index 0 of 0 messages is out of range.
        assert!(!is_streaming_message(true, 0, 0, "assistant"));
    }

    fn session_with_reasoning() -> Session {
        Session {
            id: "chat0001".into(),
            title: "t".into(),
            at: 1,
            nodes: vec![
                SessionNode {
                    role: "user".into(),
                    content: "hi".into(),
                    reasoning: None,
                    incomplete: None,
                },
                SessionNode {
                    role: "assistant".into(),
                    content: "hello".into(),
                    reasoning: Some("let me think".into()),
                    incomplete: None,
                },
                SessionNode {
                    role: "assistant".into(),
                    content: "plain reply".into(),
                    reasoning: None,
                    incomplete: None,
                },
            ],
            project: None,
            stats: None,
        }
    }

    #[test]
    fn thoughts_reload_restores_everything_collapsed() {
        // Criterion: session reload (Msg::SessionLoaded) restores reasoning
        // collapsed. messages_from_session gives every message a fresh
        // unpinned state, so nothing is expanded (nothing streams after a
        // reload) — even if the previous view had pinned sections open.
        let messages = messages_from_session(&session_with_reasoning());
        assert_eq!(messages.len(), 3);
        for m in &messages {
            assert_eq!(m.thoughts, ThoughtsState::default());
            assert!(!m.thoughts.expanded(false));
        }
        // The persisted reasoning text survives the reload unchanged (no
        // store format change).
        assert_eq!(messages[1].reasoning, "let me think");
        assert_eq!(messages[1].content, "hello");
    }

    #[test]
    fn thoughts_reload_does_not_leak_state_between_sessions() {
        // A view where the user pinned a section open, then a reload: the
        // new messages carry no trace of the old pin.
        let mut messages = messages_from_session(&session_with_reasoning());
        messages[1].thoughts = messages[1].thoughts.toggled(false);
        assert!(messages[1].thoughts.expanded(false));
        let reloaded = messages_from_session(&session_with_reasoning());
        assert!(!reloaded[1].thoughts.expanded(false));
        assert_eq!(reloaded[1].thoughts, ThoughtsState::default());
    }

    #[test]
    fn thoughts_absent_reasoning_means_no_section() {
        // Criterion: replies without reasoning are unchanged — no Thoughts
        // header renders for them.
        let messages = messages_from_session(&session_with_reasoning());
        assert!(!messages[0].has_thoughts());
        assert!(messages[1].has_thoughts());
        assert!(!messages[2].has_thoughts());
        // A streaming placeholder with no reasoning yet shows no header
        // either (it appears when the first reasoning token arrives).
        let placeholder = UiMessage {
            role: "assistant".into(),
            content: String::new(),
            reasoning: String::new(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status: ReplyStatus::Normal,
        };
        assert!(!placeholder.has_thoughts());
    }

    #[test]
    fn elapsed_formats_seconds_minutes_hours() {
        // Issue #60: the live indicator's elapsed label.
        assert_eq!(format_elapsed(Duration::from_secs(0)), "0s");
        assert_eq!(format_elapsed(Duration::from_secs(7)), "7s");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59s");
        assert_eq!(format_elapsed(Duration::from_secs(60)), "1m 00s");
        assert_eq!(format_elapsed(Duration::from_secs(125)), "2m 05s");
        assert_eq!(format_elapsed(Duration::from_secs(3600)), "1h 00m");
        assert_eq!(format_elapsed(Duration::from_secs(3725)), "1h 02m");
    }

    #[test]
    fn token_estimate_is_chars_over_four() {
        // Issue #60: the documented ~4 chars/token heuristic.
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(3), 0);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(400), 100);
        assert_eq!(estimate_tokens(401), 100);
    }

    #[test]
    fn live_tok_s_needs_tokens_and_time() {
        // Issue #60: no rate before any tokens are estimated, and no
        // division by zero when no generation time has elapsed.
        assert_eq!(live_tok_s(0, Duration::from_secs(5)), None);
        assert_eq!(live_tok_s(100, Duration::ZERO), None);
        assert_eq!(live_tok_s(100, Duration::from_secs(5)), Some(20.0));
        assert_eq!(live_tok_s(50, Duration::from_millis(2000)), Some(25.0));
    }

    #[test]
    fn live_indicator_shows_elapsed_then_rate() {
        // Issue #60: during the #80 wake wait (no generation clock yet) the
        // indicator is elapsed-only; once pieces flow it gains the tok/s
        // rate, and it stays elapsed-only while the estimate is still zero.
        assert_eq!(live_indicator_text(Duration::from_secs(12), 0, None), "12s");
        assert_eq!(
            live_indicator_text(Duration::from_secs(12), 0, Some(Duration::from_secs(4))),
            "12s"
        );
        assert_eq!(
            live_indicator_text(Duration::from_secs(12), 80, Some(Duration::from_secs(4))),
            "12s · 20.0 tok/s"
        );
        assert_eq!(
            live_indicator_text(Duration::from_secs(125), 100, Some(Duration::from_secs(50))),
            "2m 05s · 2.0 tok/s"
        );
    }

    #[test]
    fn finish_labels_map_engine_reasons() {
        // Issue #60: caption wording per engine finish reason; unknown
        // reasons pass through raw, empty maps to "unknown".
        assert_eq!(finish_label("stop"), "stop");
        assert_eq!(finish_label("length"), "length (token limit)");
        assert_eq!(finish_label("tool_calls"), "tool calls");
        assert_eq!(finish_label("content_filter"), "content filtered");
        assert_eq!(finish_label(""), "unknown");
        assert_eq!(finish_label("custom"), "custom");
    }

    #[test]
    fn captions_read_done_and_stopped() {
        // Issue #60 acceptance: finish reason + token count on completion;
        // "stopped after N tokens" on Stop.
        assert_eq!(done_caption("stop", 123), "stop · 123 tokens");
        assert_eq!(
            done_caption("length", 512),
            "length (token limit) · 512 tokens"
        );
        assert_eq!(stopped_caption(57), "stopped after 57 tokens");
        assert_eq!(stopped_caption(0), "stopped after 0 tokens");
    }

    #[test]
    fn caption_tokens_prefers_exact_usage() {
        // Issue #60: the exact usage count wins; the live char estimate is
        // the fallback when usage never arrived (typical on Stop).
        assert_eq!(caption_tokens(Some(123), 100), 123);
        assert_eq!(caption_tokens(None, 100), 100);
        assert_eq!(caption_tokens(Some(0), 100), 0);
    }

    fn msg(role: &str, content: &str, status: ReplyStatus) -> UiMessage {
        UiMessage {
            role: role.into(),
            content: content.into(),
            reasoning: String::new(),
            thoughts: ThoughtsState::default(),
            caption: None,
            status,
        }
    }

    #[test]
    fn error_settles_the_transcript_per_edge_case() {
        // Issue #61 + #80 edge cases for ChatEvent::Error.
        // Mid-stream error with partial content: marked incomplete; any
        // caption is cleared (a failed reply never shows Done/Stop).
        let mut messages = vec![
            msg("user", "hi", ReplyStatus::Normal),
            msg("assistant", "half a reply", ReplyStatus::Normal),
        ];
        messages[1].caption = Some("stop · 5 tokens".into());
        settle_after_error(&mut messages);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].status, ReplyStatus::Incomplete);
        assert_eq!(messages[1].caption, None);

        // A reasoning-only partial is still partial work: marked incomplete.
        let mut messages = vec![
            msg("user", "hi", ReplyStatus::Normal),
            msg("assistant", "", ReplyStatus::Normal),
        ];
        messages[1].reasoning = "thinking…".into();
        settle_after_error(&mut messages);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].status, ReplyStatus::Incomplete);

        // Error before any content arrived (dead-engine send, error during
        // the wake wait): the empty placeholder is popped (#80) — nothing
        // partial to mark, and the user message stays.
        let mut messages = vec![
            msg("user", "hi", ReplyStatus::Normal),
            msg("assistant", "", ReplyStatus::Normal),
        ];
        settle_after_error(&mut messages);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");

        // A user message last (no placeholder) is left untouched.
        let mut messages = vec![msg("user", "hi", ReplyStatus::Normal)];
        settle_after_error(&mut messages);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].status, ReplyStatus::Normal);

        // An empty transcript must not panic.
        let mut messages: Vec<UiMessage> = Vec::new();
        settle_after_error(&mut messages);
        assert!(messages.is_empty());
    }

    #[test]
    fn retry_is_offered_only_on_the_last_incomplete_reply_when_idle() {
        // Issue #61 acceptance: Retry is not offered while another
        // generation is running (or while waking); only the transcript's
        // newest message can be retried (resending through the last user
        // message would truncate anything after it).
        let incomplete = msg("assistant", "partial", ReplyStatus::Incomplete);
        assert!(retry_offered(false, false, 2, 1, &incomplete));
        assert!(!retry_offered(true, false, 2, 1, &incomplete));
        assert!(!retry_offered(false, true, 2, 1, &incomplete));
        assert!(!retry_offered(true, true, 2, 1, &incomplete));
        let normal = msg("assistant", "done", ReplyStatus::Normal);
        assert!(!retry_offered(false, false, 2, 1, &normal));
        let user = msg("user", "hi", ReplyStatus::Incomplete);
        assert!(!retry_offered(false, false, 2, 1, &user));
        // Not the last message: no Retry (the user continued chatting).
        assert!(!retry_offered(false, false, 3, 1, &incomplete));
    }

    #[test]
    fn history_drops_failed_partials_and_placeholders() {
        // Issue #61: a failed partial is never fed back to the model as if
        // it were a complete turn; empty placeholders drop; user messages
        // always stay; the system prompt leads when set.
        let messages = vec![
            msg("user", "first", ReplyStatus::Normal),
            msg("assistant", "answer", ReplyStatus::Normal),
            msg("user", "second", ReplyStatus::Normal),
            msg("assistant", "half a reply", ReplyStatus::Incomplete),
        ];
        let history = history_from_messages(&messages, "be brief");
        let roles: Vec<&str> = history.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(history[0].content, "be brief");

        // Retry scenario: the failed partial is removed from the transcript
        // and a fresh empty placeholder appended; the resend rebuilds
        // history through the last user message only.
        let mut messages = vec![
            msg("user", "second", ReplyStatus::Normal),
            msg("assistant", "half a reply", ReplyStatus::Incomplete),
        ];
        messages.remove(1);
        messages.push(msg("assistant", "", ReplyStatus::Normal));
        let history = history_from_messages(&messages, "");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].role, "user");
        assert_eq!(history[0].content, "second");

        // A blank system prompt leads nothing.
        let history = history_from_messages(&messages, "   ");
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn footer_selection_prioritizes_stream_then_incomplete_then_caption() {
        // Issue #60/#61: the live indicator while streaming; a failed
        // partial shows the incomplete marker even when a caption exists
        // (so it cannot conflict with Done/Stop captions); else the stored
        // caption; else no footer.
        assert_eq!(
            reply_footer(true, ReplyStatus::Normal, false),
            ReplyFooter::Live
        );
        assert_eq!(
            reply_footer(true, ReplyStatus::Incomplete, true),
            ReplyFooter::Live
        );
        assert_eq!(
            reply_footer(false, ReplyStatus::Incomplete, false),
            ReplyFooter::Incomplete
        );
        assert_eq!(
            reply_footer(false, ReplyStatus::Incomplete, true),
            ReplyFooter::Incomplete
        );
        assert_eq!(
            reply_footer(false, ReplyStatus::Normal, true),
            ReplyFooter::Caption
        );
        assert_eq!(
            reply_footer(false, ReplyStatus::Normal, false),
            ReplyFooter::None
        );
        assert!(incomplete_caption().contains("incomplete"));
    }

    #[test]
    fn save_persists_the_errored_partial_with_an_additive_marker() {
        // Issue #61 auto-save decision: the errored partial is PERSISTED
        // with an additive "incomplete": true node marker, not skipped — no
        // streamed work is lost, and #80's user-message guarantee is
        // unchanged (the user node is saved exactly as before).
        let partial = msg("assistant", "half a reply", ReplyStatus::Incomplete);
        let node = node_from_message(&partial);
        assert_eq!(node.incomplete, Some(true));
        let json = serde_json::to_string(&node).unwrap();
        assert!(json.contains("\"incomplete\":true"));

        // A normal reply carries no marker — the key is absent, not false.
        let normal = node_from_message(&msg("assistant", "full reply", ReplyStatus::Normal));
        assert_eq!(normal.incomplete, None);
        let json = serde_json::to_string(&normal).unwrap();
        assert!(!json.contains("incomplete"));

        // Reasoning still round-trips alongside the marker.
        let mut m = msg("assistant", "reply", ReplyStatus::Incomplete);
        m.reasoning = "think".into();
        let node = node_from_message(&m);
        assert_eq!(node.reasoning, Some("think".into()));
        assert_eq!(node.incomplete, Some(true));

        // The web UI writes nodes without the key; they load as normal
        // (the marker is additive and ignored by unknown-key readers).
        let web: SessionNode =
            serde_json::from_str("{\"role\":\"assistant\",\"content\":\"hi\"}").unwrap();
        assert_eq!(web.incomplete, None);
        assert_eq!(web.reasoning, None);
    }

    #[test]
    fn reload_restores_incomplete_status_from_the_marker() {
        // Issue #61: a session saved after a mid-stream error reloads with
        // the incomplete treatment (and Retry, when it is the last message)
        // intact, so the transcript never shows a failed reply as complete.
        let mut session = session_with_reasoning();
        session.nodes[2].incomplete = Some(true);
        let messages = messages_from_session(&session);
        assert_eq!(messages[0].status, ReplyStatus::Normal);
        assert_eq!(messages[1].status, ReplyStatus::Normal);
        assert_eq!(messages[2].status, ReplyStatus::Incomplete);
        // …and the reloaded incomplete last message offers Retry when idle.
        assert!(retry_offered(false, false, messages.len(), 2, &messages[2]));
    }

    #[test]
    fn engine_ready_heals_the_store_only_with_an_open_idle_session() {
        // Issue #61 (QA round 1, Finding 1): the heal re-save fires when a
        // session is open, the transcript is non-empty and no generation
        // runs; it must not fire on a fresh launch (no session), with an
        // empty transcript, or mid-generation (placeholder persistence).
        assert!(heal_save_on_engine_ready(true, 2, false));
        assert!(!heal_save_on_engine_ready(false, 2, false));
        assert!(!heal_save_on_engine_ready(true, 0, false));
        assert!(!heal_save_on_engine_ready(true, 2, true));
        assert!(!heal_save_on_engine_ready(false, 0, true));
    }

    // ----- issue #64: rename a chat from the sidebar -----

    fn summary(id: &str, title: &str, at: u64) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            title: title.into(),
            at,
            project: None,
        }
    }

    #[test]
    fn rename_title_is_trimmed_and_non_empty() {
        assert_eq!(
            validate_rename_title("  Brass chat  "),
            Ok("Brass chat".to_string())
        );
        assert_eq!(validate_rename_title("x"), Ok("x".to_string()));
        assert!(validate_rename_title("").is_err());
        assert!(validate_rename_title("   ").is_err());
        assert!(validate_rename_title("\t\n ").is_err());
    }

    #[test]
    fn rename_is_refused_only_while_that_chat_is_generating() {
        // The New chat guard, per session (issue #64).
        assert!(rename_refused(true, Some("chat0001"), "chat0001"));
        // A different chat may be renamed mid-generation.
        assert!(!rename_refused(true, Some("chat0001"), "chat0002"));
        // Nothing generating: nothing refused.
        assert!(!rename_refused(false, Some("chat0001"), "chat0001"));
        assert!(!rename_refused(true, None, "chat0001"));
    }

    #[test]
    fn rename_preserves_at_and_nodes() {
        // Decision (issue #64): a rename is not new activity, so `at` is
        // preserved and #54's recency order is undisturbed.
        let mut session = Session::new("old");
        session.at = 42;
        session.project = Some("proj0001".into());
        session.nodes.push(SessionNode {
            role: "user".into(),
            content: "hi".into(),
            reasoning: None,
            incomplete: None,
        });
        let renamed = retitled(&session, "new");
        assert_eq!(renamed.title, "new");
        assert_eq!(renamed.at, 42);
        assert_eq!(renamed.id, session.id);
        assert_eq!(renamed.project, session.project);
        assert_eq!(renamed.nodes, session.nodes);
        // The original is untouched.
        assert_eq!(session.title, "old");
    }

    #[test]
    fn rename_updates_the_open_session_title_for_the_header() {
        let mut current = Some(Session::new("old"));
        let id = current.as_ref().unwrap().id.clone();
        assert_eq!(
            rename_current(&mut current, &id, "new"),
            Some("old".to_string())
        );
        assert_eq!(current.as_ref().unwrap().title, "new");
        // A different id is left alone.
        assert_eq!(rename_current(&mut current, "chat9999", "x"), None);
        assert_eq!(current.as_ref().unwrap().title, "new");
        // No open session: nothing to update.
        let mut none: Option<Session> = None;
        assert_eq!(rename_current(&mut none, &id, "x"), None);
    }

    #[test]
    fn rename_in_list_is_keyed_by_id_not_position() {
        // #54's recency sort and the search filter can move a row anywhere;
        // the rename must still land on the right session.
        let mut list = vec![
            summary("chat0001", "a", 3),
            summary("chat0002", "b", 2),
            summary("chat0003", "c", 1),
        ];
        assert_eq!(
            rename_in_list(&mut list, "chat0002", "B"),
            Some("b".to_string())
        );
        assert_eq!(list[1].title, "B");
        assert_eq!(list[0].title, "a");
        assert_eq!(list[2].title, "c");
        assert_eq!(rename_in_list(&mut list, "chat9999", "x"), None);
    }

    #[test]
    fn delete_reveals_on_the_hovered_row_and_the_current_row() {
        // Issue #9: hover-reveal for the pointer, plus the current (open)
        // chat's row always reveals so the action stays reachable without
        // a pointer and even if hover events were lost.
        assert!(delete_revealed(Some("chat0001"), false, "chat0001"));
        assert!(delete_revealed(None, true, "chat0001"));
        assert!(delete_revealed(Some("chat0001"), true, "chat0001"));
        // Not hovered and not current: hidden.
        assert!(!delete_revealed(None, false, "chat0001"));
        assert!(!delete_revealed(Some("chat0002"), false, "chat0001"));
    }

    #[test]
    fn hover_leave_clears_only_the_matching_row() {
        // Issue #9: pointer callbacks are queued, so a leave for row A
        // delivered after row B's enter must not clear B's hover.
        let mut hovered = Some("chat0002".to_string());
        clear_hover_if_matching(&mut hovered, "chat0001");
        assert_eq!(hovered.as_deref(), Some("chat0002"));
        clear_hover_if_matching(&mut hovered, "chat0002");
        assert_eq!(hovered, None);
        // A leave with nothing hovered is a no-op.
        clear_hover_if_matching(&mut hovered, "chat0001");
        assert_eq!(hovered, None);
    }

    #[test]
    fn rename_keeps_the_recency_order_stable() {
        // #54 sorts most-recent-first on every list refresh; a rename
        // changes only the title, so the refreshed order is identical.
        let mut list = vec![
            summary("chat0001", "a", 1),
            summary("chat0002", "b", 3),
            summary("chat0003", "c", 2),
        ];
        sort_by_recency(&mut list);
        let before: Vec<String> = list.iter().map(|s| s.id.clone()).collect();
        assert_eq!(before, vec!["chat0002", "chat0003", "chat0001"]);
        // The rename itself, then the post-save refresh (same `at`s, new
        // title) re-sorted exactly like Msg::Sessions does.
        rename_in_list(&mut list, "chat0003", "renamed");
        let mut refreshed = vec![
            summary("chat0001", "a", 1),
            summary("chat0002", "b", 3),
            summary("chat0003", "renamed", 2),
        ];
        sort_by_recency(&mut refreshed);
        let after: Vec<String> = refreshed.iter().map(|s| s.id.clone()).collect();
        assert_eq!(before, after);
        assert_eq!(refreshed[1].title, "renamed");
    }

    // ----- issue #65: message actions — Copy and Regenerate -----

    #[test]
    fn copy_text_is_the_raw_content_per_role() {
        // Issue #65 decision: Copy puts the RAW message content on the
        // clipboard — the user's text as typed, the assistant's reply as
        // raw markdown source, byte-exact against the stored message.
        let user = msg("user", "  hi there  ", ReplyStatus::Normal);
        assert_eq!(copy_text_for(&user), "  hi there  ");

        // Assistant: the reply content only — reasoning (#59 Thoughts) is
        // a separate field and is NEVER copied.
        let mut assistant = msg("assistant", "reply text", ReplyStatus::Normal);
        assistant.reasoning = "secret thinking".into();
        assert_eq!(copy_text_for(&assistant), "reply text");

        // Raw markdown source is preserved byte-for-byte: no marker
        // stripping (fences, table pipes, headers stay as stored).
        let markdown = "## Title\n\n```rust\nlet x = 1;\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |";
        let m = msg("assistant", markdown, ReplyStatus::Normal);
        assert_eq!(copy_text_for(&m), markdown);

        // An empty placeholder copies empty text (harmless no-op).
        let empty = msg("assistant", "", ReplyStatus::Normal);
        assert_eq!(copy_text_for(&empty), "");
    }

    #[test]
    fn regenerate_is_offered_only_on_the_last_complete_assistant_reply_when_idle() {
        // Issue #65 acceptance: Regenerate appears only on the last
        // assistant message and only when not generating (and not waking,
        // #80). DECISION: an incomplete last reply keeps #61's Retry
        // instead (identical drop-and-resend), so Regenerate requires a
        // complete (Normal) reply.
        let normal = msg("assistant", "done", ReplyStatus::Normal);
        assert!(regenerate_offered(false, false, 2, 1, &normal));
        assert!(!regenerate_offered(true, false, 2, 1, &normal));
        assert!(!regenerate_offered(false, true, 2, 1, &normal));
        assert!(!regenerate_offered(true, true, 2, 1, &normal));
        // Not the last message: no Regenerate.
        assert!(!regenerate_offered(false, false, 3, 1, &normal));
        // A user message last: no button.
        let user = msg("user", "hi", ReplyStatus::Normal);
        assert!(!regenerate_offered(false, false, 1, 0, &user));
        // Incomplete last reply: Retry covers it, not Regenerate.
        let incomplete = msg("assistant", "partial", ReplyStatus::Incomplete);
        assert!(!regenerate_offered(false, false, 2, 1, &incomplete));
        assert!(retry_offered(false, false, 2, 1, &incomplete));
    }

    #[test]
    fn regenerate_replaces_the_last_reply_and_rebuilds_history_through_the_last_user_message() {
        // Issue #65: linear store, NO branching (epic OQ6) — the old reply
        // is REMOVED, and the fresh placeholder carries none of the
        // replaced reply's thoughts state, caption or status (#59/#60/#61
        // leak check).
        let mut messages = vec![
            msg("user", "first question", ReplyStatus::Normal),
            msg("assistant", "first answer", ReplyStatus::Normal),
            msg("user", "second question", ReplyStatus::Normal),
        ];
        let mut old = msg("assistant", "old reply", ReplyStatus::Normal);
        old.reasoning = "old thinking".into();
        old.caption = Some("stop · 5 tokens".into());
        old.thoughts = ThoughtsState { pin: Some(true) };
        messages.push(old);

        assert!(replace_last_reply(&mut messages, 3));
        assert_eq!(messages.len(), 4);
        // The old reply is gone; the new placeholder is pristine.
        let fresh = &messages[3];
        assert_eq!(fresh.role, "assistant");
        assert_eq!(fresh.content, "");
        assert_eq!(fresh.reasoning, "");
        assert_eq!(fresh.caption, None);
        assert_eq!(fresh.status, ReplyStatus::Normal);
        assert_eq!(fresh.thoughts, ThoughtsState::default());

        // The rebuilt history (what begin_generation sends) ends at the
        // last user message — the empty placeholder drops out; the system
        // prompt leads when set.
        let history = history_from_messages(&messages, "be brief");
        let roles: Vec<&str> = history.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(history[3].content, "second question");

        // The surgery refuses what the predicate refuses — non-assistant,
        // not last, out of bounds — leaving the transcript untouched.
        let mut messages = vec![
            msg("user", "hi", ReplyStatus::Normal),
            msg("assistant", "answer", ReplyStatus::Normal),
        ];
        assert!(!replace_last_reply(&mut messages, 0));
        assert!(!replace_last_reply(&mut messages, 5));
        assert_eq!(messages.len(), 2);
        let mut three = vec![
            msg("user", "a", ReplyStatus::Normal),
            msg("assistant", "b", ReplyStatus::Normal),
            msg("user", "c", ReplyStatus::Normal),
        ];
        assert!(!replace_last_reply(&mut three, 1));
        assert_eq!(three.len(), 3);
    }

    #[test]
    fn empty_state_visible_only_on_a_fresh_empty_new_chat() {
        // Issue #66 acceptance: a new chat shows the suggestion block.
        assert!(empty_state_visible(0, "", false));
        // Typing text hides it (the composer is no longer empty).
        assert!(!empty_state_visible(0, "hello", false));
        // A whitespace-only composer still counts as empty (documented
        // decision: the same trim enter_sends/send apply, so typing spaces
        // cannot strand the user on an empty transcript with no hint).
        assert!(empty_state_visible(0, "   ", false));
        // A sent message hides it (the transcript is no longer empty).
        assert!(!empty_state_visible(2, "", false));
        assert!(!empty_state_visible(1, "draft", false));
    }

    #[test]
    fn empty_state_never_shows_for_an_open_session() {
        // Issue #66 acceptance: opening an existing session never shows the
        // block — Msg::SessionLoaded populates messages AND opens the session.
        assert!(!empty_state_visible(3, "", true));
        // Documented edge case: even if every message of an open session
        // were deleted, the block stays hidden — it exists for fresh new
        // chats only.
        assert!(!empty_state_visible(0, "", true));
        assert!(!empty_state_visible(0, "typed", true));
    }

    #[test]
    fn suggestion_prefill_maps_cards_and_rejects_out_of_range() {
        // Issue #66: every card prefills a non-empty prompt; an out-of-range
        // index prefills nothing (the update handler then changes nothing).
        for i in 0..SUGGESTIONS.len() {
            let prefill = suggestion_prefill(i).expect("in-range card");
            assert!(!prefill.trim().is_empty());
        }
        assert_eq!(suggestion_prefill(0), Some(SUGGESTIONS[0].1));
        assert_eq!(suggestion_prefill(SUGGESTIONS.len()), None);
        assert_eq!(suggestion_prefill(usize::MAX), None);
        // Card labels are distinct so the cards are distinguishable.
        let mut labels: Vec<&str> = SUGGESTIONS.iter().map(|(l, _)| *l).collect();
        let count = labels.len();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), count);
    }

    #[test]
    fn suggestion_cards_cover_the_issue_examples() {
        // Issue #66 names these example cards; keep the labels recognizable.
        let labels: Vec<&str> = SUGGESTIONS.iter().map(|(l, _)| *l).collect();
        assert!(labels.contains(&"Explain a Rust concept"));
        assert!(labels.contains(&"Write an HTML page I can preview"));
        assert!(labels.contains(&"Help me debug an error"));
    }

    // ----- issue #22: Monitor view formatting, poll health, history -----

    #[test]
    fn gi_formats_mib_below_and_gib_at_the_threshold() {
        // Issue #22: the Monitor's byte formatting thresholds (the gi()
        // helper extracted from monitor_view's inline closure).
        let mib = 1024u64 * 1024;
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(gi(&serde_json::json!(0)), "0 MiB");
        assert_eq!(gi(&serde_json::json!(512 * mib)), "512 MiB");
        // Just under 1 GiB still reads MiB (rounds up to 1024 MiB).
        assert_eq!(gi(&serde_json::json!(gib - 1)), "1024 MiB");
        // At the threshold it flips to GiB with one decimal.
        assert_eq!(gi(&serde_json::json!(gib)), "1.0 GiB");
        assert_eq!(gi(&serde_json::json!(gib + gib / 2)), "1.5 GiB");
        assert_eq!(gi(&serde_json::json!(3 * gib)), "3.0 GiB");
        assert_eq!(gi(&serde_json::json!(16 * gib)), "16.0 GiB");
    }

    #[test]
    fn gi_renders_a_dash_for_missing_or_non_integer_values() {
        // Issue #22: missing → "—" (null, wrong type, non-integer, negative).
        assert_eq!(gi(&serde_json::Value::Null), "—");
        assert_eq!(gi(&serde_json::json!("n/a")), "—");
        assert_eq!(gi(&serde_json::json!(1.5)), "—");
        assert_eq!(gi(&serde_json::json!(-5)), "—");
        assert_eq!(gi(&serde_json::json!(true)), "—");
        assert_eq!(gi(&serde_json::json!([1024])), "—");
    }

    #[test]
    fn gib_label_boundaries_match_the_monitor_thresholds() {
        // Issue #22: gib_label (the fit-tooltip / rss_card formatter) shares
        // the gi() thresholds — direct boundary coverage.
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(gib_label(0), "0 MiB");
        assert_eq!(gib_label(512 * 1024 * 1024), "512 MiB");
        assert_eq!(gib_label(gib - 1), "1024 MiB");
        assert_eq!(gib_label(gib), "1.0 GiB");
        assert_eq!(gib_label(16 * gib), "16.0 GiB");
    }

    /// The canned `GET /api/stats` payload the mock-engine test
    /// (engine::process::tests) serves; kept in sync with it.
    fn canned_stats() -> serde_json::Value {
        let gib = 1024u64 * 1024 * 1024;
        serde_json::json!({
            "model": "qwen4",
            "state": "idle",
            "vram": [3 * gib, 8 * gib],
            "ram_cap": 16 * gib,
            "system": { "cpu_pct": 42.4, "rss": 512 * 1024 * 1024u64 },
            "ctx": 4096,
            "prompt_tokens": 1200,
            "cached_tokens": 300,
            "completion_tokens": 800,
            "requests": 7,
            "live_prefill_tok_s": 600.0,
            "busy": 0,
            "live_tokens": 0,
            "kv_host_bytes": 2 * gib,
            "kv_cache": [75, 25],
            "experts": [10, 2],
            "drafts": [5, 4],
        })
    }

    #[test]
    fn metric_cards_format_every_field_of_a_full_stats_payload() {
        // Issue #22: each card's (label, value, sub, history tag) for a
        // fully-populated payload, in display order — exact strings.
        let cards = metric_cards(&canned_stats());
        let expected: Vec<(String, String, String, Option<Metric>)> = vec![
            ("VRAM".into(), "3.0 GiB / 8.0 GiB".into(), "used / total".into(), Some(Metric::VramUsed)),
            ("Process memory".into(), "512 MiB / 16.0 GiB".into(), "RSS / host RAM cap".into(), Some(Metric::Rss)),
            ("CPU".into(), "42%".into(), "engine process".into(), Some(Metric::Cpu)),
            ("Context".into(), "4096".into(), "tokens".into(), None),
            ("Prompt tokens".into(), "1200".into(), "300 cached".into(), None),
            ("Completion tokens".into(), "800".into(), "7 requests".into(), None),
            ("Live prefill".into(), "600 tok/s".into(), "current generation".into(), Some(Metric::PrefillTokS)),
            ("Busy replies".into(), "0".into(), "0 live tokens".into(), None),
            ("KV in host RAM".into(), "2.0 GiB".into(), "offloaded cache".into(), None),
            ("KV block cache".into(), "75 / 25".into(), "75% hit rate".into(), None),
            ("Expert cache".into(), "10 / 2".into(), "hits / misses".into(), None),
            ("Speculative drafts".into(), "5 / 4".into(), "tried / accepted".into(), None),
        ];
        assert_eq!(cards, expected);
    }

    #[test]
    fn metric_cards_omit_null_optionals_and_zero_default_the_counters() {
        // Issue #22: null/missing optional fields drop their cards; the
        // always-rendered counters fall back to zero defaults. An empty
        // object behaves identically.
        let nulls = serde_json::json!({
            "model": null,
            "state": "idle",
            "vram": null,
            "ram_cap": null,
            "system": null,
            "live_prefill_tok_s": null,
            "kv_host_bytes": null,
            "kv_cache": null,
            "experts": null,
            "drafts": null,
        });
        let expected: Vec<(String, String, String, Option<Metric>)> = vec![
            ("Context".into(), "0".into(), "tokens".into(), None),
            ("Prompt tokens".into(), "0".into(), "0 cached".into(), None),
            ("Completion tokens".into(), "0".into(), "0 requests".into(), None),
            ("Busy replies".into(), "0".into(), "0 live tokens".into(), None),
        ];
        assert_eq!(metric_cards(&nulls), expected);
        assert_eq!(metric_cards(&serde_json::json!({})), expected);
    }

    #[test]
    fn metric_cards_show_prompt_progress_only_while_reading() {
        // Issue #22/#12: the Prompt progress card appears only in the
        // "reading" state, formatted read / total, between Live prefill and
        // Busy replies; any other state hides it.
        let mut stats = canned_stats();
        stats["state"] = serde_json::json!("reading");
        stats["live_prompt_read"] = serde_json::json!(128);
        stats["live_prompt"] = serde_json::json!(512);
        let cards = metric_cards(&stats);
        let labels: Vec<&str> = cards.iter().map(|c| c.0.as_str()).collect();
        let i = labels.iter().position(|l| *l == "Prompt progress").expect("reading state shows the card");
        assert_eq!(labels[i - 1], "Live prefill");
        assert_eq!(labels[i + 1], "Busy replies");
        assert_eq!(cards[i].1, "128 / 512");
        assert_eq!(cards[i].2, "prompt tokens read / total");
        assert_eq!(cards[i].3, None);
        // Back to idle: the card is gone again.
        stats["state"] = serde_json::json!("idle");
        assert!(metric_cards(&stats).iter().all(|c| c.0 != "Prompt progress"));
    }

    #[test]
    fn metric_cards_tolerate_a_short_kv_cache_array() {
        // Issue #22: a kv_cache array with one element reads misses as 0
        // (the assembly's .first()/.get(1) unwrap_or(0) behavior).
        let cards = metric_cards(&serde_json::json!({ "kv_cache": [75] }));
        let kv = cards.iter().find(|c| c.0 == "KV block cache").expect("kv_cache present");
        assert_eq!(kv.1, "75 / 0");
        assert_eq!(kv.2, "100% hit rate");
    }

    #[test]
    fn metric_cards_omit_the_vram_card_for_a_short_array() {
        // Issue #91: vram[0]/vram[1] direct-indexed the optional array, so a
        // 1-element or empty array panicked the UI. The card now renders only
        // when both elements (used, total) are present; a short array omits
        // it, exactly like a null/missing field.
        let gib = 1024u64 * 1024 * 1024;
        for stats in [
            serde_json::json!({ "vram": [3 * gib] }),
            serde_json::json!({ "vram": [] }),
        ] {
            let cards = metric_cards(&stats);
            assert!(cards.iter().all(|c| c.0 != "VRAM"), "stats={stats}");
        }
        // A short vram in an otherwise full payload drops only the VRAM card.
        let mut full = canned_stats();
        full["vram"] = serde_json::json!([3 * gib]);
        let cards = metric_cards(&full);
        assert_eq!(cards.len(), 11);
        assert!(cards.iter().all(|c| c.0 != "VRAM"));
        // A full array still renders, unchanged.
        let cards = metric_cards(&serde_json::json!({ "vram": [3 * gib, 8 * gib] }));
        let vram = cards.iter().find(|c| c.0 == "VRAM").expect("full vram renders");
        assert_eq!(vram.1, "3.0 GiB / 8.0 GiB");
        assert_eq!(vram.2, "used / total");
        assert_eq!(vram.3, Some(Metric::VramUsed));
    }

    #[test]
    fn metric_cards_omit_the_expert_cache_card_for_a_short_array() {
        // Issue #91: experts[0]/experts[1] — the same bug class as vram.
        for stats in [
            serde_json::json!({ "experts": [10] }),
            serde_json::json!({ "experts": [] }),
        ] {
            let cards = metric_cards(&stats);
            assert!(
                cards.iter().all(|c| c.0 != "Expert cache"),
                "stats={stats}"
            );
        }
        let cards = metric_cards(&serde_json::json!({ "experts": [10, 2] }));
        let e = cards
            .iter()
            .find(|c| c.0 == "Expert cache")
            .expect("full experts renders");
        assert_eq!(e.1, "10 / 2");
        assert_eq!(e.2, "hits / misses");
        assert_eq!(e.3, None);
    }

    #[test]
    fn metric_cards_omit_the_speculative_drafts_card_for_a_short_array() {
        // Issue #91: drafts[0]/drafts[1] — the same bug class as vram.
        for stats in [
            serde_json::json!({ "drafts": [5] }),
            serde_json::json!({ "drafts": [] }),
        ] {
            let cards = metric_cards(&stats);
            assert!(
                cards.iter().all(|c| c.0 != "Speculative drafts"),
                "stats={stats}"
            );
        }
        let cards = metric_cards(&serde_json::json!({ "drafts": [5, 4] }));
        let d = cards
            .iter()
            .find(|c| c.0 == "Speculative drafts")
            .expect("full drafts renders");
        assert_eq!(d.1, "5 / 4");
        assert_eq!(d.2, "tried / accepted");
        assert_eq!(d.3, None);
    }

    #[test]
    fn metric_cards_process_memory_without_ram_cap_reads_plain_rss() {
        // Issue #22: ram_cap absent (no model loaded) → the Process memory
        // card falls back to plain RSS, at the assembly level.
        let cards = metric_cards(&serde_json::json!({
            "system": { "cpu_pct": 10.0, "rss": 512 * 1024 * 1024u64 },
            "ram_cap": null,
        }));
        let mem = cards.iter().find(|c| c.0 == "Process memory").expect("rss present");
        assert_eq!(mem.1, "512 MiB");
        assert_eq!(mem.2, "engine RSS");
        assert_eq!(mem.3, Some(Metric::Rss));
        let cpu = cards.iter().find(|c| c.0 == "CPU").expect("cpu_pct present");
        assert_eq!(cpu.1, "10%");
    }

    #[test]
    fn metric_cards_show_the_live_decode_card_next_to_the_prefill_card() {
        // Issue #92: a payload carrying live_decode_tok_s renders the Live
        // decode card immediately after Live prefill, formatted like it
        // ("{rate:.0} tok/s", "current generation") and tagged with the
        // previously-unused Metric::DecodeTokS history slot (#17).
        let mut stats = canned_stats();
        stats["live_decode_tok_s"] = serde_json::json!(83.0);
        let cards = metric_cards(&stats);
        let labels: Vec<&str> = cards.iter().map(|c| c.0.as_str()).collect();
        let i = labels
            .iter()
            .position(|l| *l == "Live decode")
            .expect("decode field shows the card");
        assert_eq!(labels[i - 1], "Live prefill");
        assert_eq!(cards[i].1, "83 tok/s");
        assert_eq!(cards[i].2, "current generation");
        assert_eq!(cards[i].3, Some(Metric::DecodeTokS));
    }

    #[test]
    fn metric_cards_render_the_live_decode_card_at_zero_while_idle() {
        // Issue #92/#20: the engine always serializes live_decode_tok_s,
        // 0.0 while not generating — the card stays present and reads
        // "0 tok/s", the same idle rendering as the Live prefill card. A
        // fractional live rate rounds like the prefill card's formatting.
        let mut stats = canned_stats();
        stats["live_decode_tok_s"] = serde_json::json!(0.0);
        let cards = metric_cards(&stats);
        let decode = cards
            .iter()
            .find(|c| c.0 == "Live decode")
            .expect("idle payload still carries the field");
        assert_eq!(decode.1, "0 tok/s");
        assert_eq!(decode.3, Some(Metric::DecodeTokS));
        stats["live_decode_tok_s"] = serde_json::json!(12.6);
        let cards = metric_cards(&stats);
        let decode = cards
            .iter()
            .find(|c| c.0 == "Live decode")
            .expect("live rate shows the card");
        assert_eq!(decode.1, "13 tok/s");
    }

    #[test]
    fn metric_cards_omit_the_live_decode_card_when_the_field_is_absent() {
        // Issue #92: missing-field tolerance per the #91 conventions — a
        // payload without live_decode_tok_s (older engine, partial mock)
        // drops only the Live decode card; null behaves identically, and
        // the other cards are unaffected.
        for stats in [
            canned_stats(),
            serde_json::json!({ "live_decode_tok_s": null, "live_prefill_tok_s": 600.0 }),
        ] {
            let cards = metric_cards(&stats);
            assert!(
                cards.iter().all(|c| c.0 != "Live decode"),
                "stats={stats}"
            );
        }
        // A payload carrying the field alongside nothing else still renders it.
        let cards = metric_cards(&serde_json::json!({ "live_decode_tok_s": 5.0 }));
        let decode = cards
            .iter()
            .find(|c| c.0 == "Live decode")
            .expect("field present renders the card");
        assert_eq!(decode.1, "5 tok/s");
        assert_eq!(decode.3, Some(Metric::DecodeTokS));
    }

    #[test]
    fn metric_cards_show_the_gpu_util_card_next_to_the_cpu_card() {
        // Issue #93: a payload carrying a numeric gpu_util_pct renders the
        // GPU card immediately after CPU (both are hardware utilization
        // readings), formatted like the CPU card ("{util:.0}%") with the
        // sampling cadence in the subtitle and no history tag (no sparkline).
        let mut stats = canned_stats();
        stats["gpu_util_pct"] = serde_json::json!(87.5);
        let cards = metric_cards(&stats);
        let labels: Vec<&str> = cards.iter().map(|c| c.0.as_str()).collect();
        let i = labels
            .iter()
            .position(|l| *l == "GPU")
            .expect("gpu_util_pct shows the card");
        assert_eq!(labels[i - 1], "CPU");
        assert_eq!(labels[i + 1], "Context");
        assert_eq!(cards[i].1, "88%");
        assert_eq!(cards[i].2, "sampled after each request");
        assert_eq!(cards[i].3, None);
    }

    #[test]
    fn metric_cards_render_the_gpu_util_dash_card_when_the_field_is_null() {
        // Issue #93 (orchestrator/user ruling): gpu_util_pct is null when
        // unmeasured (CPU backend, Slot runner, non-Windows, no model) — a
        // first-class contract state distinct from missing. A present-but-null
        // field renders the card with the em dash (the value-level dash
        // convention of gi()/format_mean_ms()), keeping the card stable across
        // model load/unload. Only a field entirely MISSING from the payload
        // (#91 missing-field convention) omits the card.
        // Null renders the dash card.
        let cards = metric_cards(&serde_json::json!({
            "gpu_util_pct": null,
            "system": { "cpu_pct": 42.4 },
        }));
        let gpu = cards
            .iter()
            .find(|c| c.0 == "GPU")
            .expect("null gpu_util_pct renders the dash card");
        assert_eq!(gpu.1, "—");
        assert_eq!(gpu.2, "sampled after each request");
        assert_eq!(gpu.3, None);
        // Missing field omits the card.
        let cards = metric_cards(&canned_stats());
        assert!(cards.iter().all(|c| c.0 != "GPU"), "missing field omits");
        // A null gpu_util_pct in an otherwise full payload renders the dash
        // card; every other card is unchanged.
        let mut full = canned_stats();
        full["gpu_util_pct"] = serde_json::json!(null);
        let cards = metric_cards(&full);
        let gpu = cards
            .iter()
            .find(|c| c.0 == "GPU")
            .expect("null in full payload renders the dash card");
        assert_eq!(gpu.1, "—");
        assert!(cards.iter().any(|c| c.0 == "CPU"));
        assert!(cards.iter().any(|c| c.0 == "VRAM"));
    }

    #[test]
    fn metric_cards_format_the_gpu_util_card_like_the_cpu_card() {
        // Issue #93: the GPU card rounds to an integer percent exactly
        // like the CPU card ("{:.0}%"), so 87.5 reads "88%" and 0.4
        // reads "0%". Rust's {:.0} rounds half-to-even (0.5→"0",
        // 2.5→"2"), matching the CPU card's formatting.
        for (input, expected) in [
            (87.5f64, "88%"),
            (0.4, "0%"),
            (100.0, "100%"),
            (42.0, "42%"),
            (12.6, "13%"),
        ] {
            let cards = metric_cards(&serde_json::json!({ "gpu_util_pct": input }));
            let gpu = cards
                .iter()
                .find(|c| c.0 == "GPU")
                .expect("gpu_util_pct present renders the card");
            assert_eq!(gpu.1, expected, "input={input}");
            assert_eq!(gpu.2, "sampled after each request");
            assert_eq!(gpu.3, None);
        }
    }

    #[test]
    fn metric_cards_tolerate_a_non_numeric_gpu_util_field() {
        // Issue #93/#91: bounds-safe field access — a wrong-typed
        // gpu_util_pct (string, array, bool) is present but unparseable,
        // so it renders the dash like null (the gi() convention: any
        // non-number value reads "—") instead of panicking. Only a
        // missing field omits the card.
        for stats in [
            serde_json::json!({ "gpu_util_pct": "87.5" }),
            serde_json::json!({ "gpu_util_pct": [87.5] }),
            serde_json::json!({ "gpu_util_pct": true }),
        ] {
            let cards = metric_cards(&stats);
            let gpu = cards
                .iter()
                .find(|c| c.0 == "GPU")
                .unwrap_or_else(|| panic!("wrong-typed field renders dash card: stats={stats}"));
            assert_eq!(gpu.1, "—", "stats={stats}");
            assert_eq!(gpu.2, "sampled after each request");
        }
    }

    #[test]
    fn slot_row_text_formats_busy_and_idle_rows() {
        // Issue #22: the Monitor slot row's display strings (extracted from
        // slot_row_view): title, busy/idle label, ctx / cache / eval counts.
        let busy = SlotRow {
            id: 3,
            busy: true,
            n_ctx: 4096,
            n_ctx_processed: 1024,
            n_cache_tokens: 512,
            n_evaluated_tokens: 33,
        };
        let t = slot_row_text(&busy);
        assert_eq!(t.title, "slot 3");
        assert_eq!(t.state, "busy");
        assert_eq!(t.ctx, "1024/4096 ctx");
        assert_eq!(t.cache, "cache 512");
        assert_eq!(t.eval, "eval 33");

        let idle = SlotRow {
            id: 0,
            busy: false,
            n_ctx: 0,
            n_ctx_processed: 0,
            n_cache_tokens: 0,
            n_evaluated_tokens: 0,
        };
        let t = slot_row_text(&idle);
        assert_eq!(t.title, "slot 0");
        assert_eq!(t.state, "idle");
        assert_eq!(t.ctx, "0/0 ctx");
        assert_eq!(t.cache, "cache 0");
        assert_eq!(t.eval, "eval 0");
    }

    /// The canned `GET /slots` payload the mock-engine test
    /// (engine::process::tests) serves; kept in sync with it.
    fn canned_slots() -> serde_json::Value {
        serde_json::json!({
            "slots": [
                { "id": 0, "is_processing": true, "n_ctx": 4096, "n_ctx_processed": 1024, "n_cache_tokens": 512, "n_evaluated_tokens": 33 },
                { "id": 1, "is_processing": false, "n_ctx": 4096, "n_ctx_processed": 0, "n_cache_tokens": 0, "n_evaluated_tokens": 0 },
            ]
        })
    }

    #[test]
    fn canned_slots_payload_parses_into_monitor_slot_rows() {
        // Issue #22: the mock engine's canned /slots answer parses into the
        // rows the Monitor renders, with their display strings and ratios.
        let list = canned_slots();
        let rows: Vec<SlotRow> = list["slots"].as_array().unwrap().iter().map(SlotRow::from_json).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            SlotRow { id: 0, busy: true, n_ctx: 4096, n_ctx_processed: 1024, n_cache_tokens: 512, n_evaluated_tokens: 33 }
        );
        assert_eq!(rows[0].context_ratio(), 0.25);
        let t0 = slot_row_text(&rows[0]);
        assert_eq!(
            (t0.title.as_str(), t0.state, t0.ctx.as_str(), t0.cache.as_str(), t0.eval.as_str()),
            ("slot 0", "busy", "1024/4096 ctx", "cache 512", "eval 33")
        );
        assert_eq!(
            rows[1],
            SlotRow { id: 1, busy: false, n_ctx: 4096, n_ctx_processed: 0, n_cache_tokens: 0, n_evaluated_tokens: 0 }
        );
        assert_eq!(rows[1].context_ratio(), 0.0);
        let t1 = slot_row_text(&rows[1]);
        assert_eq!((t1.title.as_str(), t1.state, t1.ctx.as_str()), ("slot 1", "idle", "0/4096 ctx"));
    }

    #[test]
    fn poll_health_on_screen_sequence_ok_failures_stale_recovery() {
        // Issue #22 acceptance: the user-visible stale mark across the full
        // sequence ok → 1..3 failures → stale → recovery. The existing
        // poll_health tests assert is_stale/fields from a default state;
        // this walks stale_marked — the predicate the Monitor view gates
        // on — starting from a healthy ok.
        let mut h = PollHealth::default();
        let ok_at = Instant::now();
        h.record_ok(ok_at);
        assert!(!stale_marked(&h, false)); // ok: fresh
        assert_eq!(h.last_ok, Some(ok_at));

        h.record_unreachable();
        assert!(!stale_marked(&h, false)); // 1 failure: still fresh
        h.record_unreachable();
        assert!(!stale_marked(&h, false)); // 2 failures: still fresh
        h.record_unreachable();
        assert!(stale_marked(&h, false)); // 3rd consecutive: stale
        assert!(h.is_stale());
        // The last success stamp survives the failures (banner aging).
        assert_eq!(h.last_ok, Some(ok_at));

        // Recovery: the next success clears the mark and restamps last_ok.
        let recovered_at = Instant::now();
        h.record_ok(recovered_at);
        assert!(!stale_marked(&h, false));
        assert!(!h.is_stale());
        assert_eq!(h.failures, 0);
        assert_eq!(h.unreachable, 0);
        assert_eq!(h.last_ok, Some(recovered_at));
        assert_eq!(h.last_http, None);
    }

    // ----- issue #90: Monitor engine-log drawer -----

    #[test]
    fn log_tail_keeps_the_newest_lines() {
        let lines: Vec<String> = (0..30).map(|i| format!("line {i}")).collect();
        let tail = log_tail(&lines, LOG_TAIL);
        assert_eq!(tail.len(), LOG_TAIL);
        assert_eq!(tail[0], "line 12");
        assert_eq!(tail[LOG_TAIL - 1], "line 29");
        // Fewer lines than the cap: all of them.
        let few = vec!["a".to_string(), "b".to_string()];
        assert_eq!(log_tail(&few, LOG_TAIL), &few[..]);
        // Empty stays empty.
        assert!(log_tail(&[], LOG_TAIL).is_empty());
    }

    #[test]
    fn log_line_error_markers_are_detected_case_insensitively() {
        assert!(log_line_is_error("2025-01-01T00:00:00Z ERROR something failed"));
        assert!(log_line_is_error("error: connect refused"));
        assert!(log_line_is_error("Fatal: out of memory"));
        assert!(log_line_is_error("thread 'main' panicked at src/main.rs:1:1"));
        assert!(!log_line_is_error("2025-01-01T00:00:00Z INFO serving on 127.0.0.1:8080"));
        assert!(!log_line_is_error(""));
    }

    #[test]
    fn log_placeholder_distinguishes_stopped_from_silent() {
        assert_eq!(
            log_placeholder(false, 0),
            Some("engine not running — restart it to see its log")
        );
        assert_eq!(log_placeholder(true, 0), Some("engine running — no output yet"));
        assert_eq!(log_placeholder(true, 3), None);
        assert_eq!(log_placeholder(false, 3), None);
    }
}
