//! The app's engine abstraction. Two implementations sit behind [`Engine`]:
//! [`process`](process) — spawns the `rustingstrata` CLI as a child process and
//! speaks its HTTP API (zero engine-crate changes, the bring-up path) — and
//! `embedded` (plan phase 0/5) — calls the engine library in-process. The UI
//! only ever sees this module's types, so flipping implementations is a
//! one-line change in `app.rs`.

pub mod http;
pub mod process;
pub mod sessions;

pub use sessions::{ChatStats, Session, SessionNode, SessionSummary};

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One model the server offers (`GET /api/models`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub bytes: u64,
    pub loaded: bool,
    pub unloaded: bool,
    pub image: bool,
}

impl ModelInfo {
    pub fn size_label(&self) -> String {
        let gib = self.bytes as f64 / 1024.0 / 1024.0 / 1024.0;
        if gib >= 1.0 {
            format!("{gib:.1} GiB")
        } else {
            format!("{:.0} MiB", self.bytes as f64 / 1024.0 / 1024.0)
        }
    }

    /// Whether the model is actually resident in the engine (issue #40). The
    /// engine's `loaded` flag also covers a remembered-but-asleep model —
    /// `GET /api/models` reports `loaded = runner_present || asleep` and marks
    /// the asleep state with `unloaded` (it keeps the model "selected" for the
    /// web page, which wakes it on the next chat). The UI drives its Load /
    /// Unload button, header pill and model picker from residency, so both
    /// flags must be read together: `loaded && !unloaded`.
    pub fn resident(&self) -> bool {
        self.loaded && !self.unloaded
    }
}

/// One message of the conversation the app sends to the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self { role: "system".into(), content: content.into() }
    }
}

/// Events a generation pushes into the shared [`Bus`] while it streams.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// A piece of reply text.
    Content(String),
    /// A piece of reasoning (think) text.
    Reasoning(String),
    /// The reply finished; `finish` is the engine's finish reason, `usage` the
    /// OpenAI usage object when the server sent it. Issue #18: `timings` is
    /// the sibling llama-server timings block of the same final chunk
    /// (`prompt_ms` prefill / `predicted_ms` decode), carried alongside
    /// `usage` for the per-chat token/timing accounting.
    Done {
        finish: String,
        usage: Option<serde_json::Value>,
        timings: Option<serde_json::Value>,
        aborted: bool,
    },
    /// Issue #80: the engine has not answered the request head yet and the
    /// wait has grown past the announce threshold — typically it is
    /// wake-loading a model. Carries the elapsed wait; the UI shows a loading
    /// state. The message is still in flight, not lost.
    Waiting(Duration),
    /// The request failed before or during the stream.
    Error(String),
}

/// Cross-thread event queue between a generation thread and the UI. The UI
/// drains it on a timer tick ([`crate::app`]); reactor 0.101 exposes no public
/// cross-thread message sender, so this bus plus `set_local_timeout` polling is
/// the streaming channel.
#[derive(Default)]
pub struct Bus {
    pub events: VecDeque<ChatEvent>,
}

pub type SharedBus = Arc<Mutex<Bus>>;

pub fn new_bus() -> SharedBus {
    Arc::new(Mutex::new(Bus::default()))
}

impl Bus {
    pub fn push(bus: &SharedBus, event: ChatEvent) {
        if let Ok(mut b) = bus.lock() {
            b.events.push_back(event);
        }
    }

    pub fn drain(bus: &SharedBus) -> Vec<ChatEvent> {
        match bus.lock() {
            Ok(mut b) => b.events.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// A cancel flag shared with a generation thread; the UI flips it to stop.
pub type Cancel = Arc<AtomicBool>;

pub fn new_cancel() -> Cancel {
    Arc::new(AtomicBool::new(false))
}

pub fn cancelled(c: &Cancel) -> bool {
    c.load(Ordering::Relaxed)
}

/// Handle to one in-flight generation, so the UI can stop it.
pub struct Generation {
    pub cancel: Cancel,
    stop: Box<dyn Fn() + Send>,
}

impl Generation {
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        (self.stop)();
    }
}

/// Why an engine poll failed (issue #15). The distinction matters for the
/// Monitor page: a transport failure means the engine is unreachable (warning
/// banner, stale marking, restart offered), while an HTTP error status means
/// the engine answered — reachable — and the endpoint's own message is
/// surfaced instead (e.g. `GET /slots` answers 503 "no model loaded" while
/// idle, which is an expected empty state, not an outage).
#[derive(Debug, Clone, PartialEq)]
pub enum PollError {
    /// Connect/timeout/IO: the engine did not answer at all.
    Unreachable(String),
    /// The engine answered with an HTTP error status (or unreadable body).
    Http { status: u16, message: String },
}

impl std::fmt::Display for PollError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PollError::Unreachable(e) => write!(f, "{e}"),
            PollError::Http { status, message } => write!(f, "HTTP {status}: {message}"),
        }
    }
}

/// The engine, as the UI sees it. All methods are thin: the UI calls them from
/// background tasks (`spawn_background`) or dedicated threads, never on the UI
/// thread.
pub trait Engine: Send + Sync {
    /// The models the server offers, and the folder they live in.
    fn models(&self) -> Result<(Vec<ModelInfo>, String), String>;
    /// Load a model by id; answers once the load finished (minutes for big models).
    fn load_model(&self, id: &str) -> Result<(), String>;
    /// Unload the loaded model; answers once the engine freed it (issue #40).
    fn unload_model(&self) -> Result<(), String>;
    /// The server's stats object (`GET /api/stats`), verbatim JSON.
    fn stats(&self) -> Result<serde_json::Value, PollError>;
    /// The slot list (`GET /slots`), verbatim JSON.
    fn slots(&self) -> Result<serde_json::Value, PollError>;
    /// Start a streamed chat reply. Events go to `bus`; the returned handle stops it.
    fn start_chat(
        &self,
        model: &str,
        messages: &[ChatMessage],
        options: &serde_json::Value,
        bus: SharedBus,
    ) -> Result<Generation, String>;
    /// List the stored sessions (shared with the web chat page).
    fn sessions(&self) -> Result<Vec<SessionSummary>, String>;
    /// Load one stored session.
    fn session(&self, id: &str) -> Result<Session, String>;
    /// Save (create or overwrite) a session.
    fn save_session(&self, session: &Session) -> Result<(), String>;
    /// Delete a session.
    fn delete_session(&self, id: &str) -> Result<(), String>;
    /// Stop the child process (process engine) / the engine (embedded).
    fn shutdown(&self);
}
