//! The subprocess engine: spawns `rustingstrata serve` as a child process and
//! speaks its existing HTTP API. Zero engine-crate changes; the bring-up path
//! until the in-process facade (plan phase 0) lands.

use super::http;
use super::{Bus, Cancel, ChatEvent, ChatMessage, Engine, Generation, ModelInfo, PollError, SharedBus, cancelled, new_cancel};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, Read};
use std::net::TcpListener;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_millis(250);
const START_TIMEOUT: Duration = Duration::from_secs(60);
const LOAD_TIMEOUT: Duration = Duration::from_secs(900);
const UNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Issue #90: the live log ring buffer's cap in lines — once reached, the
/// oldest line drops off the front on every push.
const LOG_CAP: usize = 200;

/// Issue #89: CREATE_NO_WINDOW — spawn the console-subsystem engine child
/// without allocating a visible console window. Safe here because stdin is
/// nulled and stdout/stderr are piped (the UI reads the child's log through
/// the pipes), so the child never needs a console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Issue #80: after this long without a response head, tell the UI the send
/// is still waiting on the engine (typically wake-loading a model), then
/// re-announce every WAIT_REANNOUNCE so the wait stays visible.
const WAIT_ANNOUNCE: Duration = Duration::from_secs(2);
const WAIT_REANNOUNCE: Duration = Duration::from_secs(5);

/// Where the `rustingstrata` CLI lives: `$STRATA_CLI`, else next to the app
/// exe, else the engine repo's own target directory (this crate sits in
/// `<repo>/ui`, so `<repo>/target/{release,debug}/rustingstrata.exe`).
pub fn cli_path() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("STRATA_CLI") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!("$STRATA_CLI does not name a file: {}", p.display()));
    }
    if let Ok(exe) = std::env::current_exe() {
        let beside = exe.with_file_name(if cfg!(windows) { "rustingstrata.exe" } else { "rustingstrata" });
        if beside.is_file() {
            return Ok(beside);
        }
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new(".."));
    for profile in ["release", "debug"] {
        let p = repo.join("target").join(profile).join(if cfg!(windows) { "rustingstrata.exe" } else { "rustingstrata" });
        if p.is_file() {
            return Ok(p);
        }
    }
    Err("rustingstrata CLI not found: set $STRATA_CLI, put it next to the app exe, or build the engine repo".into())
}

/// A free localhost port (bind port 0, read it, release). The small race before
/// the child binds is retried by `start`.
fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Issue #90: push one line into the log ring buffer, dropping the oldest
/// line once [`LOG_CAP`] is reached. Extracted from the stdout/stderr reader
/// threads so the cap behavior is unit-testable.
fn push_log_line(log: &Mutex<VecDeque<String>>, line: String) {
    if let Ok(mut l) = log.lock() {
        if l.len() >= LOG_CAP {
            l.pop_front();
        }
        l.push_back(line);
    }
}

pub struct ProcessEngine {
    addr: String,
    child: Mutex<Option<Child>>,
    /// Last lines of the child's stdout/stderr, for error display.
    log: Arc<Mutex<VecDeque<String>>>,
}

impl ProcessEngine {
    /// Spawn `rustingstrata serve --addr 127.0.0.1:<port> --models-dir <dir>` and
    /// wait until it answers HTTP. `extra_args` are engine flags (`--gpu`, `--ctx`, ...);
    /// `env` overrides are set on the child (e.g. `STRATA_HIPRTC` for the HIP compiler).
    pub fn start(cli: &Path, models_dir: &Path, extra_args: &[String], env: &[(String, String)]) -> Result<Arc<Self>, String> {
        let mut last_err = String::new();
        for _attempt in 0..5 {
            let port = free_port().map_err(|e| format!("no free port: {e}"))?;
            let addr = format!("127.0.0.1:{port}");
            let mut cmd = Command::new(cli);
            cmd.arg("serve")
                .arg("--addr")
                .arg(&addr)
                .arg("--models-dir")
                .arg(models_dir)
                .args(extra_args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            // Issue #89: no visible console window for the engine child.
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            for (k, v) in env {
                cmd.env(k, v);
            }
            let mut child = cmd.spawn().map_err(|e| format!("spawning {}: {e}", cli.display()))?;
            let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
            for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)].into_iter().flatten() {
                let log = Arc::clone(&log);
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(pipe);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                push_log_line(&log, line.trim_end().to_string());
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            let engine = Arc::new(Self { addr: addr.clone(), child: Mutex::new(Some(child)), log });
            match engine.wait_ready() {
                Ok(()) => return Ok(engine),
                Err(e) => {
                    last_err = e;
                    engine.shutdown();
                }
            }
        }
        Err(format!("engine did not start: {last_err}"))
    }

    fn wait_ready(&self) -> Result<(), String> {
        let start = Instant::now();
        loop {
            if start.elapsed() > START_TIMEOUT {
                return Err(format!("no answer within {}s", START_TIMEOUT.as_secs()));
            }
            if let Ok(mut child) = self.child.lock()
                && let Some(c) = child.as_mut()
                && let Ok(Some(status)) = c.try_wait()
            {
                return Err(format!("engine exited early ({status}): {}", self.last_log()));
            }
            match http::json(&self.addr, "GET", "/api/stats", None, READ_TIMEOUT) {
                Ok((status, _)) if status < 500 => return Ok(()),
                _ => std::thread::sleep(Duration::from_millis(250)),
            }
        }
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    pub fn last_log(&self) -> String {
        self.log
            .lock()
            .map(|l| l.iter().rev().take(5).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "))
            .unwrap_or_default()
    }

    /// Issue #90: a snapshot of the live log ring buffer for the Monitor
    /// drawer's engine-log pane. The mutex is taken only for the clone —
    /// never held across a render — and a poisoned lock reads as empty.
    pub fn log_lines(&self) -> Vec<String> {
        self.log
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn get_json(&self, path: &str) -> Result<Value, String> {
        let (status, body) = http::json(&self.addr, "GET", path, None, Duration::from_secs(30))?;
        let v: Value = serde_json::from_str(&body).map_err(|e| format!("{path}: bad JSON: {e}"))?;
        if status >= 400 {
            return Err(format!(
                "{path}: HTTP {status}: {}",
                v["error"]["message"].as_str().unwrap_or(&body)
            ));
        }
        Ok(v)
    }

    /// Same GET as [`ProcessEngine::get_json`] but with the failure classified
    /// for poll-health tracking (issue #15): transport errors mean the engine
    /// is unreachable; HTTP error statuses mean it answered (reachable) and
    /// carry the endpoint's own message.
    fn get_json_poll(&self, path: &str) -> Result<Value, PollError> {
        let (status, body) = http::json(&self.addr, "GET", path, None, Duration::from_secs(30))
            .map_err(PollError::Unreachable)?;
        let v: Value = serde_json::from_str(&body).map_err(|e| PollError::Http {
            status,
            message: format!("bad JSON: {e}"),
        })?;
        if status >= 400 {
            return Err(PollError::Http {
                status,
                message: v["error"]["message"].as_str().unwrap_or(&body).to_string(),
            });
        }
        Ok(v)
    }
}

impl Engine for ProcessEngine {
    fn models(&self) -> Result<(Vec<ModelInfo>, String), String> {
        let v = self.get_json("/api/models")?;
        let dir = v["dir"].as_str().unwrap_or_default().to_string();
        let models = v["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|m| ModelInfo {
                        id: m["id"].as_str().unwrap_or_default().to_string(),
                        bytes: m["bytes"].as_u64().unwrap_or(0),
                        loaded: m["loaded"].as_bool().unwrap_or(false),
                        unloaded: m["unloaded"].as_bool().unwrap_or(false),
                        image: m["image"].as_bool().unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok((models, dir))
    }

    fn load_model(&self, id: &str) -> Result<(), String> {
        let body = json!({"model": id}).to_string();
        let (status, text) = http::json(&self.addr, "POST", "/api/load", Some(body.as_bytes()), LOAD_TIMEOUT)?;
        if status >= 400 {
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(v["error"]["message"].as_str().unwrap_or(&text).to_string());
        }
        Ok(())
    }

    fn unload_model(&self) -> Result<(), String> {
        // Issue #40: the engine takes an empty JSON object (or {"model": name}).
        let body = json!({}).to_string();
        let (status, text) = http::json(&self.addr, "POST", "/api/unload", Some(body.as_bytes()), UNLOAD_TIMEOUT)?;
        if status >= 400 {
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(v["error"]["message"].as_str().unwrap_or(&text).to_string());
        }
        Ok(())
    }

    fn stats(&self) -> Result<Value, PollError> {
        self.get_json_poll("/api/stats")
    }

    fn slots(&self) -> Result<Value, PollError> {
        self.get_json_poll("/slots")
    }

    fn sessions(&self) -> Result<Vec<super::SessionSummary>, String> {
        let v = self.get_json("/api/chats")?;
        let list = v["chats"].as_array().cloned().unwrap_or_default();
        list.iter()
            .map(|c| {
                Ok(super::SessionSummary {
                    id: c["id"].as_str().unwrap_or_default().to_string(),
                    title: c["title"].as_str().unwrap_or_default().to_string(),
                    at: c["at"].as_u64().unwrap_or(0),
                    project: c["project"].as_str().map(str::to_string),
                })
            })
            .collect()
    }

    fn session(&self, id: &str) -> Result<super::Session, String> {
        let v = self.get_json(&format!("/api/chat?id={id}"))?;
        serde_json::from_value(v).map_err(|e| format!("session {id}: {e}"))
    }

    fn save_session(&self, session: &super::Session) -> Result<(), String> {
        if !super::sessions::valid_id(&session.id) {
            return Err(format!("invalid session id {:?}: 6-40 lowercase letters/digits", session.id));
        }
        let body = serde_json::to_string(session).map_err(|e| e.to_string())?;
        let (status, text) = http::json(&self.addr, "POST", "/api/chat", Some(body.as_bytes()), Duration::from_secs(30))?;
        if status >= 400 {
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(v["error"]["message"].as_str().unwrap_or(&text).to_string());
        }
        Ok(())
    }

    fn delete_session(&self, id: &str) -> Result<(), String> {
        let body = serde_json::json!({"id": id}).to_string();
        let (status, text) = http::json(&self.addr, "POST", "/api/chat/delete", Some(body.as_bytes()), Duration::from_secs(30))?;
        if status >= 400 {
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            return Err(v["error"]["message"].as_str().unwrap_or(&text).to_string());
        }
        Ok(())
    }

    fn start_chat(
        &self,
        model: &str,
        messages: &[ChatMessage],
        options: &Value,
        bus: SharedBus,
    ) -> Result<Generation, String> {
        let mut request = options.clone();
        if !request.is_object() {
            request = json!({});
        }
        request["model"] = json!(model);
        request["messages"] = json!(
            messages
                .iter()
                .map(|m| json!({"role": m.role, "content": m.content}))
                .collect::<Vec<_>>()
        );
        request["stream"] = json!(true);
        request["stream_options"] = json!({"include_usage": true});
        let body = request.to_string();
        let addr = self.addr.clone();
        let cancel = new_cancel();
        let cancel2 = Arc::clone(&cancel);
        // The stream handle the stop closure shuts down to interrupt a read.
        let stream_handle: Arc<Mutex<Option<std::net::TcpStream>>> = Arc::new(Mutex::new(None));
        let stream_handle2 = Arc::clone(&stream_handle);

        std::thread::spawn(move || {
            let result = run_stream(&addr, &body, &cancel2, &stream_handle2, &bus);
            if let Err(e) = result {
                Bus::push(&bus, ChatEvent::Error(e));
            }
        });

        Ok(Generation {
            cancel,
            stop: Box::new(move || {
                if let Ok(h) = stream_handle.lock()
                    && let Some(s) = h.as_ref()
                {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
            }),
        })
    }

    fn shutdown(&self) {
        if let Ok(mut child) = self.child.lock()
            && let Some(mut c) = child.take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for ProcessEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One streamed chat request on a dedicated thread. Pushes [`ChatEvent`]s into
/// `bus`; returns Err only for failures before the stream started (those are
/// pushed as `ChatEvent::Error` by the caller).
fn run_stream(
    addr: &str,
    body: &str,
    cancel: &Cancel,
    stream_handle: &Arc<Mutex<Option<std::net::TcpStream>>>,
    bus: &SharedBus,
) -> Result<(), String> {
    // Issue #80: connect and send with the short timeout — a dead engine
    // refuses the connect immediately, so real connection failures still
    // surface fast and distinctly.
    let reader = http::send_request(addr, "POST", "/v1/chat/completions", Some(body.as_bytes()), READ_TIMEOUT)
        .map_err(|e| format!("connect: {e}"))?;
    // Register the socket before the head read so Stop can interrupt the
    // wake-load wait (shutting the socket down fails the blocked read).
    if let Ok(stream) = reader.get_ref().try_clone() {
        if let Ok(mut h) = stream_handle.lock() {
            *h = Some(stream);
        }
    }
    // The engine may have to wake/load the model before it answers (~26 s
    // here): retry the timed-out head reads on the same connection — the
    // request is never re-sent — until the wake deadline (LOAD_TIMEOUT, the
    // same scale an explicit load may take), and tell the UI it is waiting
    // once the wait grows past WAIT_ANNOUNCE.
    let head_start = Instant::now();
    let mut next_announce = WAIT_ANNOUNCE;
    let mut response = match http::read_head_patient(
        reader,
        head_start + LOAD_TIMEOUT,
        &|| cancelled(cancel),
        &mut |elapsed| {
            if elapsed >= next_announce {
                next_announce = elapsed + WAIT_REANNOUNCE;
                Bus::push(bus, ChatEvent::Waiting(elapsed));
            }
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            if cancelled(cancel) {
                // Stopped while waiting for the engine: an aborted done, not an error.
                Bus::push(bus, ChatEvent::Done {
                    finish: String::from("stop"),
                    usage: None,
                    timings: None,
                    aborted: true,
                });
                return Ok(());
            }
            return Err(format!("waiting for the engine: {e}"));
        }
    };
    if response.status >= 400 {
        let text = response.body_string().unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        return Err(v["error"]["message"].as_str().unwrap_or(&text).to_string());
    }

    let mut parser = http::SseParser::new();
    let mut buf = [0u8; 8192];
    let mut finish = String::from("stop");
    let mut usage = None;
    // Issue #18: the timings block arrives as a sibling of usage in the
    // final chunk; tracked the same way for the per-chat accounting.
    let mut timings = None;
    loop {
        if cancelled(cancel) {
            Bus::push(bus, ChatEvent::Done { finish, usage, timings, aborted: true });
            return Ok(());
        }
        match response.read_chunk(&mut buf) {
            Ok(0) => break, // EOF: the server closed the stream
            Ok(n) => {
                let chunk = String::from_utf8_lossy(&buf[..n]);
                for event in parser.push(&chunk) {
                    match event {
                        http::SseEvent::Done => {
                            Bus::push(bus, ChatEvent::Done { finish, usage, timings, aborted: false });
                            return Ok(());
                        }
                        http::SseEvent::Data(data) => {
                            if let Some(d) = http::parse_chat_delta(&data) {
                                if !d.content.is_empty() {
                                    Bus::push(bus, ChatEvent::Content(d.content));
                                }
                                if !d.reasoning.is_empty() {
                                    Bus::push(bus, ChatEvent::Reasoning(d.reasoning));
                                }
                                if let Some(f) = d.finish {
                                    finish = f;
                                }
                                if d.usage.is_some() {
                                    usage = d.usage;
                                }
                                if d.timings.is_some() {
                                    timings = d.timings;
                                }
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                continue // read timeout: check the cancel flag and read again
            }
            Err(e) => {
                if cancelled(cancel) {
                    Bus::push(bus, ChatEvent::Done { finish, usage, timings, aborted: true });
                    return Ok(());
                }
                return Err(format!("stream: {e}"));
            }
        }
    }
    Bus::push(bus, ChatEvent::Done { finish, usage, timings, aborted: cancelled(cancel) });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};

    #[test]
    fn get_json_poll_classifies_http_answers_vs_transport_failures() {
        // Issue #15: an HTTP error answer means the engine is reachable and
        // carries the endpoint's own message; a transport failure means it is
        // unreachable. The Monitor page frames these differently.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim_end().is_empty() {
                        break;
                    }
                }
                let body = r#"{"error":{"message":"no model loaded"}}"#;
                write!(
                    s,
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let engine = ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        match engine.get_json_poll("/slots") {
            Err(PollError::Http { status, message }) => {
                assert_eq!(status, 503);
                assert_eq!(message, "no model loaded");
            }
            other => panic!("expected an HTTP error answer, got {other:?}"),
        }

        // Nothing listens on port 1: connect fails, engine unreachable.
        let engine = ProcessEngine {
            addr: "127.0.0.1:1".into(),
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        assert!(matches!(
            engine.get_json_poll("/slots"),
            Err(PollError::Unreachable(_))
        ));
    }

    #[test]
    fn unload_model_posts_an_empty_object_and_surfaces_engine_errors() {
        // Issue #40: POST /api/unload with an empty JSON object body.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim_end().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                assert!(head.contains("POST /api/unload HTTP/1.1"), "{head}");
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(String::from_utf8_lossy(&body), "{}");
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
            }
        });
        let engine = ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        engine.unload_model().unwrap();
        handle.join().unwrap();

        // An HTTP error answer carries the endpoint's own message (the UI
        // surfaces it inline and leaves the row state unchanged).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim_end().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                // Consume the request body so the close is a clean FIN.
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                let body = r#"{"error":{"message":"no model loaded"}}"#;
                write!(
                    s,
                    "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });
        let engine = ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        assert_eq!(engine.unload_model().unwrap_err(), "no model loaded");
    }

    #[test]
    fn free_port_returns_a_bindable_port() {
        let port = free_port().unwrap();
        assert!(port > 0);
        // Usually still bindable (the listener was dropped).
        let _ = TcpListener::bind(("127.0.0.1", port));
    }

    /// Issue #89: the engine child spawns with CREATE_NO_WINDOW on Windows so
    /// no console window pops up on the desktop; the flag must not break the
    /// piped stdio the UI reads the engine log through. Spawn a
    /// console-subsystem child with the same flag and stdio setup and check
    /// its output still arrives through the pipes.
    #[cfg(windows)]
    #[test]
    fn create_no_window_child_still_pipes_output() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "echo issue-89-flag-check"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.creation_flags(CREATE_NO_WINDOW);
        let out = cmd.output().expect("spawn with CREATE_NO_WINDOW");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "issue-89-flag-check");
    }

    #[test]
    fn cli_path_respects_env_override() {
        // SAFETY: single test thread touching this var in this process.
        unsafe { std::env::set_var("STRATA_CLI", "C:/definitely/missing/rustingstrata.exe") };
        assert!(cli_path().is_err());
        unsafe { std::env::remove_var("STRATA_CLI") };
        // Falls back to the engine repo's target directory (present on dev machines).
        let _ = cli_path();
    }

    /// A mock engine speaking just enough HTTP for `start_chat`.
    fn mock_engine_stream() -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim_end().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                let request: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(request["stream"], true);
                assert_eq!(request["model"], "test-model");
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                for piece in ["Hel", "lo", "!"] {
                    write!(
                        s,
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{piece}\"}}}}]}}\n\n"
                    )
                    .unwrap();
                    s.flush().unwrap();
                    std::thread::sleep(Duration::from_millis(150));
                }
                write!(s, "data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"completion_tokens\":3}}}}\n\ndata: [DONE]\n\n").unwrap();
            }
        });
        (addr, handle)
    }

    #[test]
    fn start_chat_streams_events_into_the_bus() {
        let (addr, handle) = mock_engine_stream();
        let engine = ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        let bus = super::super::new_bus();
        let generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        // Wait for the stream to finish (Done event arrives).
        let start = Instant::now();
        let mut events = Vec::new();
        while start.elapsed() < Duration::from_secs(10) {
            events.extend(Bus::drain(&bus));
            if events.iter().any(|e| matches!(e, ChatEvent::Done { .. })) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(generation);
        handle.join().unwrap();
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Content(c) => Some(c.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello!");
        let done = events.iter().find_map(|e| match e {
            ChatEvent::Done { finish, usage, aborted, .. } => Some((finish.clone(), usage.clone(), *aborted)),
            _ => None,
        });
        let (finish, usage, aborted) = done.expect("a Done event");
        assert_eq!(finish, "stop");
        assert!(!aborted);
        assert_eq!(usage.unwrap()["completion_tokens"], 3);
    }

    #[test]
    fn start_chat_posts_the_full_request_shape() {
        // Issue #67: send(), #61's retry() and #65's regenerate() all share
        // begin_generation -> start_chat, so one wire shape covers all
        // three — retry/regenerate changed the history CONTENT (unit-tested
        // in app.rs via history_from_messages), not the request shape. Pin
        // the shape here: model, stream, stream_options.include_usage,
        // options merged through, and the messages array as ordered
        // {role, content} pairs — exactly what a retry/regenerate resend
        // posts.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim_end().is_empty() {
                    break;
                }
                head.push_str(&line);
            }
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            // Minimal SSE answer so the stream finishes cleanly.
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            write!(s, "data: [DONE]\n\n").unwrap();
            s.flush().unwrap();
            request
        });
        let engine = test_engine(addr);
        let bus = super::super::new_bus();
        // The retry/regenerate resend shape: system prompt + history through
        // the last user message (a failed partial is already dropped by
        // history_from_messages, unit-tested in app.rs).
        let history = vec![
            ChatMessage {
                role: "system".into(),
                content: "be brief".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "second question".into(),
            },
        ];
        let generation = engine
            .start_chat("test-model", &history, &json!({ "temperature": 0.7 }), bus.clone())
            .unwrap();
        let events = drain_until(
            &bus,
            |e| e.iter().any(|e| matches!(e, ChatEvent::Done { .. })),
            Duration::from_secs(10),
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::Done { aborted: false, .. })),
            "expected a clean Done event, got {events:?}"
        );
        drop(generation);
        let request = handle.join().unwrap();
        assert_eq!(request["model"], "test-model");
        assert_eq!(request["stream"], true);
        assert_eq!(request["stream_options"]["include_usage"], true);
        // Chat options merge through alongside the fixed fields.
        assert_eq!(request["temperature"], 0.7);
        let messages = request["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "be brief");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "second question");
    }

    #[test]
    fn stop_aborts_the_stream() {
        let (addr, handle) = mock_engine_stream();
        let engine = ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        };
        let bus = super::super::new_bus();
        let generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        // Stop only once the stream is visibly under way (first content event),
        // so the abort lands mid-stream and not after a normal finish.
        let start = Instant::now();
        loop {
            if Bus::drain(&bus).iter().any(|e| matches!(e, ChatEvent::Content(_))) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no content event");
            std::thread::sleep(Duration::from_millis(10));
        }
        generation.stop();
        assert!(cancelled(&generation.cancel));
        let start = Instant::now();
        let mut saw_done = false;
        while start.elapsed() < Duration::from_secs(10) {
            if Bus::drain(&bus).iter().any(|e| matches!(e, ChatEvent::Done { aborted: true, .. })) {
                saw_done = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = handle.join();
        assert!(saw_done, "expected an aborted Done event");
    }

    /// Read a full request (head + body) off an accepted socket.
    fn read_full_request(s: &std::net::TcpStream) -> String {
        let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim_end().is_empty() {
                break;
            }
            head.push_str(&line);
        }
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).unwrap();
        head
    }

    fn test_engine(addr: String) -> ProcessEngine {
        ProcessEngine {
            addr,
            child: Mutex::new(None),
            log: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn drain_until(bus: &SharedBus, done: impl Fn(&[ChatEvent]) -> bool, timeout: Duration) -> Vec<ChatEvent> {
        let start = Instant::now();
        let mut events = Vec::new();
        while start.elapsed() < timeout {
            events.extend(Bus::drain(bus));
            if done(&events) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        events
    }

    #[test]
    fn start_chat_waits_through_a_slow_head_without_resending() {
        // Issue #80: the engine answers the head only after a wake-load; the
        // send must keep waiting on the SAME connection (never re-POST the
        // message) and still deliver the reply. A 700 ms head is under the
        // WAIT_ANNOUNCE threshold, so no Waiting event may fire.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let head = read_full_request(&s);
            assert!(head.contains("POST /v1/chat/completions HTTP/1.1"), "{head}");
            std::thread::sleep(Duration::from_millis(700));
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            write!(
                s,
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Hi\"}}}}]}}\n\ndata: [DONE]\n\n"
            )
            .unwrap();
            s.flush().unwrap();
            // No second connection may arrive: the wait must not re-send.
            listener.set_nonblocking(true).unwrap();
            std::thread::sleep(Duration::from_millis(400));
            assert!(
                listener.accept().is_err(),
                "the request was re-sent on a new connection"
            );
        });
        let engine = test_engine(addr);
        let bus = super::super::new_bus();
        let _generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        let events = drain_until(&bus, |e| e.iter().any(|e| matches!(e, ChatEvent::Done { .. })), Duration::from_secs(10));
        handle.join().unwrap();
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Content(c) => Some(c.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hi");
        assert!(
            !events.iter().any(|e| matches!(e, ChatEvent::Waiting(_))),
            "a 700 ms head must not announce a wait: {events:?}"
        );
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))), "{events:?}");
    }

    #[test]
    fn start_chat_announces_waiting_when_the_head_takes_long() {
        // Issue #80 criterion 1: a head slower than WAIT_ANNOUNCE (a real
        // wake-load) produces Waiting events before the reply arrives, so the
        // UI can show a loading state; the message is still delivered.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            read_full_request(&s);
            std::thread::sleep(Duration::from_millis(2600));
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            write!(
                s,
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Hi\"}}}}]}}\n\ndata: [DONE]\n\n"
            )
            .unwrap();
            s.flush().unwrap();
        });
        let engine = test_engine(addr);
        let bus = super::super::new_bus();
        let _generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        let events = drain_until(&bus, |e| e.iter().any(|e| matches!(e, ChatEvent::Done { .. })), Duration::from_secs(15));
        let _ = handle.join();
        let waiting_at = events.iter().position(|e| matches!(e, ChatEvent::Waiting(_)));
        let content_at = events.iter().position(|e| matches!(e, ChatEvent::Content(_)));
        assert!(waiting_at.is_some(), "expected a Waiting event: {events:?}");
        assert!(
            waiting_at.unwrap() < content_at.expect("content after the wait"),
            "Waiting must precede the content: {events:?}"
        );
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))), "{events:?}");
    }

    #[test]
    fn start_chat_dead_engine_fails_fast_and_distinctly() {
        // Issue #80 criterion 3: nothing listening → the connect is refused
        // immediately, with a "connect:" error distinct from the wake wait.
        let engine = test_engine("127.0.0.1:1".into());
        let bus = super::super::new_bus();
        let start = Instant::now();
        let _generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        let events = drain_until(&bus, |e| e.iter().any(|e| matches!(e, ChatEvent::Error(_))), Duration::from_secs(5));
        let err = events
            .iter()
            .find_map(|e| match e {
                ChatEvent::Error(m) => Some(m.clone()),
                _ => None,
            })
            .expect("an Error event");
        assert!(err.starts_with("connect:"), "{err}");
        // This machine's TCP stack delivers the refusal after ~2 s (measured);
        // the point is the dead engine fails in seconds, not at the 900 s wake
        // deadline, and with a "connect:" error distinct from the wake wait.
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "a dead engine took {:?} to fail",
            start.elapsed()
        );
    }

    #[test]
    fn stop_during_the_head_wait_aborts_the_send() {
        // Issue #80: Stop while the engine is still wake-loading must abort
        // cleanly instead of hanging until the wake deadline.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            if let Ok((s, _)) = listener.accept() {
                read_full_request(&s);
                std::thread::sleep(Duration::from_secs(3)); // never answers in time
            }
        });
        let engine = test_engine(addr);
        let bus = super::super::new_bus();
        let generation = engine
            .start_chat("test-model", &[ChatMessage { role: "user".into(), content: "hi".into() }], &json!({}), bus.clone())
            .unwrap();
        std::thread::sleep(Duration::from_millis(600)); // the head wait is in flight
        generation.stop();
        let events = drain_until(
            &bus,
            |e| e.iter().any(|e| matches!(e, ChatEvent::Done { aborted: true, .. })),
            Duration::from_secs(3),
        );
        assert!(
            events.iter().any(|e| matches!(e, ChatEvent::Done { aborted: true, .. })),
            "expected an aborted Done event: {events:?}"
        );
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))), "{events:?}");
    }

    /// Issue #22: a mock engine serving canned `GET /api/stats` and
    /// `GET /slots` answers from one listener, dispatching on the request
    /// path (the http.rs mock-server pattern). Asserts the parsed state the
    /// Monitor derives from the payloads. The canned payloads are kept in
    /// sync with app.rs's canned_stats() / canned_slots() test helpers.
    #[test]
    fn mock_engine_serves_canned_stats_and_slots_and_they_parse() {
        const STATS: &str = r#"{"model":"qwen4","state":"idle","vram":[3221225472,8589934592],"ram_cap":17179869184,"system":{"cpu_pct":42.4,"rss":536870912},"ctx":4096,"prompt_tokens":1200,"cached_tokens":300,"completion_tokens":800,"requests":7,"live_prefill_tok_s":600.0,"busy":0,"live_tokens":0,"kv_host_bytes":2147483648,"kv_cache":[75,25],"experts":[10,2],"drafts":[5,4]}"#;
        const SLOTS: &str = r#"{"slots":[{"id":0,"is_processing":true,"n_ctx":4096,"n_ctx_processed":1024,"n_cache_tokens":512,"n_evaluated_tokens":33},{"id":1,"is_processing":false,"n_ctx":4096,"n_ctx_processed":0,"n_cache_tokens":0,"n_evaluated_tokens":0}]}"#;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                // Read the request head byte by byte (the http.rs mock
                // pattern: a buffered reader would swallow body bytes).
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    if s.read_exact(&mut byte).is_err() {
                        break;
                    }
                    head.push(byte[0]);
                    if head.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let (status, body) = if head.contains("GET /api/stats HTTP/1.1") {
                    ("200 OK", STATS)
                } else if head.contains("GET /slots HTTP/1.1") {
                    ("200 OK", SLOTS)
                } else {
                    ("404 Not Found", r#"{"error":{"message":"unknown path"}}"#)
                };
                write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        let engine = test_engine(addr);
        // The Engine trait's poll methods, as the Monitor's poll spawns call them.
        let stats = engine.stats().expect("canned /api/stats answers 200");
        assert_eq!(stats["model"].as_str(), Some("qwen4"));
        assert_eq!(stats["state"].as_str(), Some("idle"));
        assert_eq!(stats["vram"][0].as_u64(), Some(3221225472)); // 3 GiB used
        assert_eq!(stats["vram"][1].as_u64(), Some(8589934592)); // 8 GiB total
        assert_eq!(stats["ram_cap"].as_u64(), Some(17179869184)); // 16 GiB cap
        assert_eq!(stats["system"]["cpu_pct"].as_f64(), Some(42.4));
        assert_eq!(stats["system"]["rss"].as_u64(), Some(536870912)); // 512 MiB
        assert_eq!(stats["kv_cache"][0].as_u64(), Some(75));
        assert_eq!(stats["kv_cache"][1].as_u64(), Some(25));
        assert_eq!(stats["kv_host_bytes"].as_u64(), Some(2147483648)); // 2 GiB

        // The parsed state the Monitor derives from the stats payload: the
        // issue #17 history sample.
        let sample = crate::history::Sample::from_stats(&stats, 7);
        assert_eq!(sample.at_ms, 7);
        assert_eq!(sample.vram_used_bytes, Some(3221225472));
        assert_eq!(sample.cpu_pct, Some(42.4));
        assert_eq!(sample.rss_bytes, Some(536870912));
        assert_eq!(sample.prefill_tok_s, Some(600.0));
        assert_eq!(sample.decode_tok_s, None);

        let slots = engine.slots().expect("canned /slots answers 200");
        let list = slots["slots"].as_array().expect("slots array");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["id"].as_u64(), Some(0));
        assert_eq!(list[0]["is_processing"].as_bool(), Some(true));
        assert_eq!(list[0]["n_ctx"].as_u64(), Some(4096));
        assert_eq!(list[0]["n_ctx_processed"].as_u64(), Some(1024));
        assert_eq!(list[0]["n_cache_tokens"].as_u64(), Some(512));
        assert_eq!(list[0]["n_evaluated_tokens"].as_u64(), Some(33));
        assert_eq!(list[1]["id"].as_u64(), Some(1));
        assert_eq!(list[1]["is_processing"].as_bool(), Some(false));
    }

    /// Issue #90: the drawer's snapshot plumbing — log_lines returns the
    /// buffer's lines in order as a clone (later pushes and snapshot
    /// mutations leave the other side untouched), and empty when the engine
    /// has emitted nothing.
    #[test]
    fn log_lines_snapshots_the_ring_buffer_in_order() {
        let engine = test_engine("127.0.0.1:1".into());
        assert!(engine.log_lines().is_empty());
        {
            let mut l = engine.log.lock().unwrap();
            l.push_back("first".into());
            l.push_back("second".into());
        }
        let snap = engine.log_lines();
        assert_eq!(snap, vec!["first".to_string(), "second".to_string()]);
        // A clone, not a live view: later buffer pushes don't change it...
        engine.log.lock().unwrap().push_back("third".into());
        assert_eq!(snap.len(), 2);
        // ...and mutating a snapshot doesn't touch the buffer.
        let mut snap2 = engine.log_lines();
        snap2.clear();
        assert_eq!(engine.log_lines().len(), 3);
    }

    /// Issue #90: the ring buffer caps at LOG_CAP lines, dropping the oldest
    /// (the reader threads push through this same helper).
    #[test]
    fn push_log_line_caps_the_buffer_and_drops_the_oldest() {
        let log = Mutex::new(VecDeque::new());
        for i in 0..(LOG_CAP + 5) {
            push_log_line(&log, format!("line {i}"));
        }
        let l = log.lock().unwrap();
        assert_eq!(l.len(), LOG_CAP);
        assert_eq!(l.front().map(String::as_str), Some("line 5"));
        assert_eq!(l.back().map(String::as_str), Some("line 204"));
    }
}
