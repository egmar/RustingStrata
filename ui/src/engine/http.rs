//! Minimal blocking HTTP/1.1 client over `TcpStream`, tuned for the RustingStrata
//! server: `Connection: close` responses, JSON bodies, and SSE chat streams.
//! No async runtime; every call runs on a caller-provided thread.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// One HTTP response. The body is read from `reader` (Content-Length framed, or
/// until EOF when the server closes the connection, which is how SSE streams end).
pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    reader: BufReader<TcpStream>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The whole body as a string (JSON answers). Errors on a non-2xx status are
    /// the caller's to make; this only fails on IO.
    pub fn body_string(&mut self) -> std::io::Result<String> {
        let mut s = String::new();
        match self.header("Content-Length").and_then(|v| v.trim().parse::<usize>().ok()) {
            Some(n) => {
                let mut buf = vec![0u8; n];
                self.reader.read_exact(&mut buf)?;
                s = String::from_utf8_lossy(&buf).into_owned();
            }
            None => {
                self.reader.read_to_string(&mut s)?;
            }
        }
        Ok(s)
    }

    /// Read one raw body chunk (for SSE streams fed to [`SseParser`], which
    /// handles events split across chunk boundaries). Ok(0) is EOF.
    pub fn read_chunk(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(buf)
    }
}

/// One request, answer complete: connect, send, read the response head.
/// `addr` is `host:port` and is sent verbatim as the `Host` header: the engine
/// refuses requests whose Host does not match its bound address when no API key
/// is set, so the app must name the host exactly as it bound it. The head must
/// complete within `timeout` in total (a dead engine fails fast at the
/// connect); use [`send_request`] + [`read_head_patient`] directly when the
/// head may take far longer than one read timeout (issue #80).
pub fn request(
    addr: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> std::io::Result<Response> {
    let reader = send_request(addr, method, path, body, timeout)?;
    read_head_patient(reader, Instant::now() + timeout, &|| false, &mut |_| {})
}

/// Connect and put one request on the wire; answers with the socket before the
/// response head is read. The socket keeps `timeout` as its read/write timeout.
/// A dead engine fails here, fast: the connect is refused immediately.
pub fn send_request(
    addr: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> std::io::Result<BufReader<TcpStream>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_nodelay(true)?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(b) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }
    stream.flush()?;
    Ok(BufReader::new(stream))
}

/// WouldBlock/TimedOut: the socket's read timeout fired, not a real failure.
fn is_read_timeout(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Read the response head (status line + headers), tolerating a slow engine
/// (issue #80): when the engine must wake/load a model before answering, the
/// first bytes can take ~26 s, far beyond the normal read timeout. Timed-out
/// reads are retried on the same connection — the request is never re-sent —
/// until `deadline`; `cancelled` is polled between attempts and `on_wait` runs
/// after each timed-out attempt with the elapsed wait, so the caller can
/// surface a waiting state. Retries are safe because `read_until` keeps a
/// partial line in the buffer across a timeout. A dead engine never reaches
/// here (its connect is refused in [`send_request`]); a closed connection
/// surfaces as an error.
pub fn read_head_patient(
    mut reader: BufReader<TcpStream>,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    on_wait: &mut dyn FnMut(Duration),
) -> std::io::Result<Response> {
    let started = Instant::now();
    // Between attempts: cancellation wins, then the deadline, else keep waiting.
    let mut retry = || -> std::io::Result<()> {
        if cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cancelled while waiting for the engine",
            ));
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("no response within {}s", (deadline - started).as_secs()),
            ));
        }
        on_wait(started.elapsed());
        Ok(())
    };
    let mut status_buf: Vec<u8> = Vec::new();
    loop {
        match reader.read_until(b'\n', &mut status_buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed before the response head",
                ))
            }
            Ok(_) => break,
            Err(e) if is_read_timeout(&e) => retry()?,
            Err(e) => return Err(e),
        }
    }
    let status_line = String::from_utf8_lossy(&status_buf);
    let mut parts = status_line.trim_end().splitn(3, ' ');
    let _version = parts.next().unwrap_or_default();
    let status: u16 = parts
        .next()
        .unwrap_or_default()
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad status line"))?;
    let _reason = parts.next().unwrap_or_default();
    let mut headers = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    loop {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line).into_owned();
                let text = text.trim_end_matches(['\r', '\n']);
                line.clear();
                if text.is_empty() {
                    break;
                }
                if let Some((k, v)) = text.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            Err(e) if is_read_timeout(&e) => retry()?,
            Err(e) => return Err(e),
        }
    }
    Ok(Response { status, headers, reader })
}

/// Convenience: one JSON answer, status and body.
pub fn json(addr: &str, method: &str, path: &str, body: Option<&[u8]>, timeout: Duration) -> Result<(u16, String), String> {
    let mut r = request(addr, method, path, body, timeout).map_err(|e| format!("{addr}{path}: {e}"))?;
    let text = r.body_string().map_err(|e| format!("{addr}{path}: {e}"))?;
    Ok((r.status, text))
}

/// Incremental SSE parser: feed text chunks, get whole `data:` payloads back.
/// Events are separated by a blank line; `data: [DONE]` maps to `SseEvent::Done`.
#[derive(Default)]
pub struct SseParser {
    buf: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SseEvent {
    Data(String),
    Done,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(i) = self.buf.find("\n\n") {
            let event = self.buf[..i].to_string();
            self.buf.drain(..i + 2);
            for line in event.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let data = data.strip_prefix(' ').unwrap_or(data);
                    if data == "[DONE]" {
                        out.push(SseEvent::Done);
                    } else if !data.is_empty() {
                        out.push(SseEvent::Data(data.to_string()));
                    }
                }
            }
        }
        out
    }
}

/// One streamed chat chunk, decoded from an SSE `data:` payload of
/// `POST /v1/chat/completions` (OpenAI shape).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ChatDelta {
    pub content: String,
    pub reasoning: String,
    pub finish: Option<String>,
    pub usage: Option<serde_json::Value>,
    /// Issue #18: the llama-server-shaped `timings` block (`prompt_ms`
    /// prefill, `predicted_ms` decode). The engine sends it as a SIBLING of
    /// `usage` in the final chunk, not inside it, so it is parsed
    /// separately; the per-chat accounting (#18) reads its milliseconds.
    pub timings: Option<serde_json::Value>,
}

pub fn parse_chat_delta(data: &str) -> Option<ChatDelta> {
    let v: serde_json::Value = serde_json::from_str(data).ok()?;
    let mut d = ChatDelta::default();
    if let Some(u) = v.get("usage") {
        d.usage = Some(u.clone());
    }
    if let Some(t) = v.get("timings") {
        d.timings = Some(t.clone());
    }
    let choice = v.get("choices")?.as_array()?.first()?;
    if let Some(f) = choice.get("finish_reason").and_then(|f| f.as_str()) {
        d.finish = Some(f.to_string());
    }
    let delta = choice.get("delta")?;
    if let Some(c) = delta.get("content").and_then(|c| c.as_str()) {
        d.content = c.to_string();
    }
    if let Some(r) = delta.get("reasoning_content").and_then(|r| r.as_str()) {
        d.reasoning = r.to_string();
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn sse_parser_splits_events_across_chunks() {
        let mut p = SseParser::new();
        // A partial event stays buffered.
        assert!(p.push("data: {\"a").is_empty());
        assert!(p.push("1\"}\n").is_empty());
        // The blank line completes the first event and starts the second.
        let ev = p.push("\ndata: [DONE]\n\n");
        assert_eq!(ev, vec![SseEvent::Data("{\"a1\"}".into()), SseEvent::Done]);
        assert_eq!(p.push("data: x\n\n"), vec![SseEvent::Data("x".into())]);
        // A trailing partial event stays buffered until its blank line arrives.
        assert!(p.push("data: tail").is_empty());
        assert_eq!(p.push("\n\n"), vec![SseEvent::Data("tail".into())]);
    }

    #[test]
    fn sse_parser_ignores_comments_and_empty_data() {
        let mut p = SseParser::new();
        let ev = p.push(": keep-alive\n\ndata:\n\ndata:  spaced\n\n");
        assert_eq!(ev, vec![SseEvent::Data(" spaced".into())]);
    }

    #[test]
    fn chat_delta_decodes_content_reasoning_finish_usage() {
        let d = parse_chat_delta(
            r#"{"choices":[{"delta":{"content":"hi","reasoning_content":"think"}}]}"#,
        )
        .unwrap();
        assert_eq!(d.content, "hi");
        assert_eq!(d.reasoning, "think");
        assert_eq!(d.finish, None);

        let d = parse_chat_delta(r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3}}"#).unwrap();
        assert_eq!(d.finish.as_deref(), Some("stop"));
        assert_eq!(d.usage.unwrap()["prompt_tokens"], 3);

        // Issue #18: the final chunk carries `timings` as a sibling of
        // `usage`; both are captured for the per-chat accounting.
        let d = parse_chat_delta(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2},"timings":{"prompt_ms":12.5,"predicted_ms":40.0}}"#,
        )
        .unwrap();
        assert_eq!(d.usage.unwrap()["completion_tokens"], 2);
        let t = d.timings.unwrap();
        assert_eq!(t["prompt_ms"].as_f64(), Some(12.5));
        assert_eq!(t["predicted_ms"].as_f64(), Some(40.0));

        assert!(parse_chat_delta("not json").is_none());
        assert!(parse_chat_delta(r#"{"choices":[]}"#).is_none());
    }

    /// A mock RustingStrata-shaped server: one canned JSON answer, one SSE stream.
    fn mock_server(handle: impl Fn(std::net::TcpStream) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(s) => handle(s),
                    Err(_) => break,
                }
            }
        });
        addr
    }

    /// Read the request head byte by byte (no BufReader: a buffered reader would
    /// swallow body bytes the test wants to read afterwards).
    fn read_request_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    #[test]
    fn request_sends_host_and_reads_content_length_body() {
        let addr = mock_server(|mut s| {
            let head = read_request_head(&mut s);
            assert!(head.contains("GET /api/stats HTTP/1.1"), "{head}");
            assert!(head.contains("Host: "), "{head}");
            let body = r#"{"state":"idle"}"#;
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let (status, body) = json(&addr, "GET", "/api/stats", None, Duration::from_secs(5)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"state":"idle"}"#);
    }

    #[test]
    fn request_posts_json_body() {
        let addr = mock_server(|mut s| {
            let head = read_request_head(&mut s);
            assert!(head.contains("POST /v1/chat/completions HTTP/1.1"), "{head}");
            assert!(head.contains("Content-Type: application/json"), "{head}");
            // Read the body per Content-Length, straight from the socket (the head
            // was read byte by byte, so no bytes are lost).
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.trim().parse().ok())
                .unwrap();
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).unwrap();
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                String::from_utf8_lossy(&body)
            )
            .unwrap();
        });
        let payload = br#"{"messages":[]}"#;
        let (status, body) = json(&addr, "POST", "/v1/chat/completions", Some(payload), Duration::from_secs(5)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"messages":[]}"#);
    }

    #[test]
    fn sse_stream_reads_chunks_until_eof() {
        let addr = mock_server(|mut s| {
            let head = read_request_head(&mut s);
            // Consume the request body like a real server; unread received bytes
            // would make the close arrive as a RST instead of a clean EOF.
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).unwrap();
            write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"a\"}}}}]}}\n\ndata: [DONE]\n\n"
            )
            .unwrap();
        });
        let mut r = request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_secs(5)).unwrap();
        assert_eq!(r.status, 200);
        // The production read path: raw chunks into the SSE parser until EOF.
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        let mut buf = [0u8; 7]; // deliberately small: events span chunk boundaries
        loop {
            match r.read_chunk(&mut buf) {
                Ok(0) => break,
                Ok(n) => events.extend(parser.push(&String::from_utf8_lossy(&buf[..n]))),
                Err(e) => panic!("read: {e}"),
            }
        }
        assert_eq!(events.len(), 2);
        let SseEvent::Data(d) = &events[0] else { panic!("expected data") };
        assert_eq!(parse_chat_delta(d).unwrap().content, "a");
        assert_eq!(events[1], SseEvent::Done);
    }

    /// Read a full request (head + body) off an accepted socket.
    fn read_full_request(stream: &mut TcpStream) -> String {
        let head = read_request_head(stream);
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).unwrap();
        head
    }

    #[test]
    fn read_head_patient_reassembles_a_partial_status_line_across_timeouts() {
        // Issue #80: a timed-out read may have consumed half a line; the retry
        // must continue from those bytes (read_until keeps them), not lose them.
        let addr = mock_server(|mut s| {
            read_full_request(&mut s);
            write!(s, "HTTP/1.1 20").unwrap();
            s.flush().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            write!(s, "0 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        });
        let reader =
            send_request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_millis(100)).unwrap();
        let mut waits = 0;
        let r = read_head_patient(
            reader,
            Instant::now() + Duration::from_secs(5),
            &|| false,
            &mut |_| waits += 1,
        )
        .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Content-Length"), Some("2"));
        assert!(waits >= 1, "expected at least one read timeout, got {waits}");
    }

    #[test]
    fn read_head_patient_waits_through_a_slow_head() {
        // Issue #80: the engine answers only after a wake-load (~26 s live);
        // the head read must keep retrying past many read timeouts.
        let addr = mock_server(|mut s| {
            read_full_request(&mut s);
            std::thread::sleep(Duration::from_millis(500));
            write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        });
        let reader =
            send_request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_millis(100)).unwrap();
        let mut waits = 0;
        let r = read_head_patient(
            reader,
            Instant::now() + Duration::from_secs(5),
            &|| false,
            &mut |_| waits += 1,
        )
        .unwrap();
        assert_eq!(r.status, 200);
        assert!(waits >= 3, "expected several read timeouts while waiting, got {waits}");
    }

    #[test]
    fn read_head_patient_deadline_fails_with_a_timeout() {
        // Issue #80 criterion 3: an engine that never answers still fails — on
        // the deadline, not at the first read timeout and not never.
        let addr = mock_server(|mut s| {
            read_full_request(&mut s);
            std::thread::sleep(Duration::from_secs(3)); // never answers in time
        });
        let reader =
            send_request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_millis(100)).unwrap();
        let start = Instant::now();
        let err = match read_head_patient(
            reader,
            Instant::now() + Duration::from_millis(400),
            &|| false,
            &mut |_| {},
        ) {
            Ok(_) => panic!("expected a timeout error"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("no response within"), "{err}");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "deadline took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn read_head_patient_cancel_interrupts_the_wait() {
        // Issue #80: Stop during the wake-load wait must interrupt it.
        let addr = mock_server(|mut s| {
            read_full_request(&mut s);
            std::thread::sleep(Duration::from_secs(3));
        });
        let reader =
            send_request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_millis(100)).unwrap();
        let cancel = AtomicBool::new(false);
        let err = match read_head_patient(
            reader,
            Instant::now() + Duration::from_secs(10),
            &|| cancel.load(Ordering::Relaxed),
            &mut |_| cancel.store(true, Ordering::Relaxed),
        ) {
            Ok(_) => panic!("expected a cancellation error"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    }

    #[test]
    fn read_head_patient_eof_before_the_head_is_an_error() {
        // The engine accepted the connection but closed it without answering:
        // a real failure, surfaced as such (not retried forever).
        let addr = mock_server(|mut s| {
            read_full_request(&mut s);
            // drop the socket without writing a response
        });
        let reader =
            send_request(&addr, "POST", "/v1/chat/completions", Some(b"{}"), Duration::from_millis(100)).unwrap();
        let err = match read_head_patient(reader, Instant::now() + Duration::from_secs(5), &|| false, &mut |_| {}) {
            Ok(_) => panic!("expected an EOF error"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
