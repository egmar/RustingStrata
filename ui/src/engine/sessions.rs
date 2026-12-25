//! Session persistence through the engine server's shared chat store
//! (`GET /api/chats`, `GET /api/chat?id=`, `POST /api/chat`, `POST /api/chat/delete`).
//! Sessions are the same files the embedded web chat page uses
//! (`chats/<id>.json` beside the models folder), so a conversation started in
//! this app opens in the web page and vice versa.

use serde::{Deserialize, Serialize};

/// One stored message (`nodes[]` of a chat file). `reasoning` is this app's
/// extension; the web page ignores unknown keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionNode {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Issue #61: additive marker for a reply that failed mid-stream
    /// (auto-save decision: the errored partial is persisted, not
    /// skipped, so no streamed work is lost). Unknown key to the web
    /// page, which ignores it exactly like `reasoning`; the engine
    /// server stores chat files as raw JSON, so the key round-trips.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incomplete: Option<bool>,
}

/// Issue #18: per-chat accumulated usage totals, recorded by this app from
/// the SSE `usage` block (and its sibling `timings` block) of completed
/// replies and persisted as an additive optional `stats` key on the chat
/// JSON. Unknown key to the embedded web page, which ignores it exactly
/// like `reasoning`/`incomplete`; the engine server stores chat files as
/// raw JSON, so the key round-trips. Absent on chats with no recorded
/// replies, so old files keep their exact shape when re-saved. Every field
/// defaults, so a partially-written `stats` object still loads.
///
/// SCHEMA STATUS — PROVISIONAL (epic #3 open question 1, answered): the user
/// assigned ownership of the chat-JSON schema extension to epic #4 (Chat
/// view — the session/chat-store domain), NOT to the Monitoring epic #3,
/// which owns only the Monitor display. The `stats` key name and its field
/// names below are therefore PROVISIONAL pending epic-#4 ratification; the
/// orchestrator holds the merge of #18 until that is resolved. The
/// additive/optional shape itself (Option + serde defaults, the #59/#61
/// precedent) is the agreed contract with the other consumers of the shared
/// store and is not expected to change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatStats {
    /// Completed replies that carried a usage block.
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    /// Summed prefill (prompt processing) milliseconds of the counted replies.
    #[serde(default)]
    pub prefill_ms: f64,
    /// Summed decode milliseconds of the counted replies.
    #[serde(default)]
    pub decode_ms: f64,
}

impl ChatStats {
    /// Issue #18: fold one completed reply's `usage` object and its sibling
    /// `timings` block (when the server sent one) into the accumulators.
    /// Missing keys count as zero — a usage block without
    /// `prompt_tokens_details`, or a reply whose timings never arrived,
    /// still counts its request and tokens. Called only for a
    /// `ChatEvent::Done` that carries usage (see [`Session::add_reply_usage`]
    /// for the counting semantics).
    pub fn add_reply(&mut self, usage: &serde_json::Value, timings: Option<&serde_json::Value>) {
        self.requests += 1;
        self.prompt_tokens += usage["prompt_tokens"].as_u64().unwrap_or(0);
        self.cached_tokens += usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        self.completion_tokens += usage["completion_tokens"].as_u64().unwrap_or(0);
        if let Some(t) = timings {
            // The engine's llama-server-shaped timings block: `prompt_ms` is
            // the prefill window, `predicted_ms` the decode window
            // (src/serve.rs `timings`).
            self.prefill_ms += t["prompt_ms"].as_f64().unwrap_or(0.0);
            self.decode_ms += t["predicted_ms"].as_f64().unwrap_or(0.0);
        }
    }

    /// Mean prefill ms per counted reply; `None` while no reply is counted
    /// (divide-by-zero guard — the Monitor shows a dash then). A reply whose
    /// usage arrived without a timings block contributes its request but
    /// 0 ms, so the mean is over all counted replies.
    pub fn mean_prefill_ms(&self) -> Option<f64> {
        (self.requests > 0).then(|| self.prefill_ms / self.requests as f64)
    }

    /// Mean decode ms per counted reply; `None` while no reply is counted.
    pub fn mean_decode_ms(&self) -> Option<f64> {
        (self.requests > 0).then(|| self.decode_ms / self.requests as f64)
    }
}

/// A whole conversation as stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// Unix seconds of the last update.
    pub at: u64,
    pub nodes: Vec<SessionNode>,
    /// The workspace (project) this chat belongs to, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Issue #18: this chat's accumulated token/timing totals. Additive and
    /// optional like `reasoning`/`incomplete`: old chats load with `None`,
    /// and a chat with no recorded reply re-saves without the key, so the
    /// shared store's other consumers see their own shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<ChatStats>,
}

/// The list entry (`GET /api/chats` returns id, title, at, project).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub at: u64,
    #[serde(default)]
    pub project: Option<String>,
}

impl Session {
    /// A new empty session with a valid store id (6-40 lowercase alnum).
    pub fn new(title: impl Into<String>) -> Self {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        Self {
            id: format!("chat{millis:013x}"),
            title: title.into(),
            at: 0,
            nodes: Vec::new(),
            project: None,
            stats: None,
        }
    }

    pub fn touch(&mut self) {
        self.at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
    }

    /// Issue #18: fold one completed reply's usage/timings into this chat's
    /// accumulators, creating the `stats` object on first use. Counting
    /// semantics (agreed on the issue): every `ChatEvent::Done` that
    /// carries a usage block counts — plain sends, #61 retries, #65
    /// regenerations and #80 wake-load sends all funnel through the same
    /// handler, and a regenerated reply ADDS its usage on top of the
    /// replaced one: the accumulators are append-only consumption counters,
    /// and regenerate's replace-last-reply surgery does not subtract. A
    /// Done without usage (Stop before the final chunk, errored streams)
    /// adds nothing — only completed replies with usage count.
    pub fn add_reply_usage(
        &mut self,
        usage: &serde_json::Value,
        timings: Option<&serde_json::Value>,
    ) {
        self.stats
            .get_or_insert_with(ChatStats::default)
            .add_reply(usage, timings);
    }
}

/// Store id rule enforced by the engine (`sandbox::chat_ok`): 6-40 chars of
/// a-z and 0-9. Used to validate ids coming back from the store in tests.
pub fn valid_id(id: &str) -> bool {
    (6..=40).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_has_a_valid_id() {
        let s = Session::new("hello");
        assert!(valid_id(&s.id), "{}", s.id);
        assert_eq!(s.title, "hello");
        assert!(s.nodes.is_empty());
    }

    #[test]
    fn id_rule_matches_the_store() {
        assert!(valid_id("chat0001"));
        assert!(valid_id("abcdef"));
        assert!(!valid_id("short"));
        assert!(!valid_id("UPPER01"));
        assert!(!valid_id("with-dash"));
        assert!(!valid_id(&"a".repeat(41)));
    }

    #[test]
    fn session_json_round_trip_keeps_web_page_shape() {
        // The shape the web page writes: id, title, at, nodes[{role, content}].
        let json = r#"{"id":"chat0001","title":"Old","at":1,"nodes":[{"role":"user","content":"Hello Brass"}]}"#;
        let s: Session = serde_json::from_str(json).unwrap();
        assert_eq!(s.id, "chat0001");
        assert_eq!(s.nodes[0].content, "Hello Brass");
        assert_eq!(s.nodes[0].reasoning, None);
        // Reasoning is skipped when absent, so the web page sees its own shape.
        let out = serde_json::to_string(&s).unwrap();
        assert!(!out.contains("reasoning"));
        let mut s2 = s.clone();
        s2.nodes[0].reasoning = Some("thinking".into());
        let out = serde_json::to_string(&s2).unwrap();
        assert!(out.contains("\"reasoning\":\"thinking\""));
    }

    #[test]
    fn stats_absent_loads_as_none_and_resaves_without_the_key() {
        // Issue #18, criterion 4: a pre-existing chat file (no stats key)
        // loads with zero accumulators and re-saves in its exact old shape.
        let json = r#"{"id":"chat0001","title":"Old","at":1,"nodes":[{"role":"user","content":"hi"}]}"#;
        let s: Session = serde_json::from_str(json).unwrap();
        assert_eq!(s.stats, None);
        let out = serde_json::to_string(&s).unwrap();
        assert!(!out.contains("stats"));
        // Unknown keys elsewhere in the file are ignored gracefully.
        let with_unknown = r#"{"id":"chat0001","title":"Old","at":1,"nodes":[],"future_field":{"x":1}}"#;
        let s: Session = serde_json::from_str(with_unknown).unwrap();
        assert_eq!(s.stats, None);
    }

    #[test]
    fn stats_round_trip_and_partial_objects_load_with_defaults() {
        // Issue #18, criteria 2/4: the additive key round-trips through the
        // store's raw-JSON save path, and a partial stats object still loads.
        let json = r#"{"id":"chat0001","title":"Old","at":1,"nodes":[],"stats":{"requests":2,"prompt_tokens":10,"cached_tokens":4,"completion_tokens":6,"prefill_ms":100.0,"decode_ms":50.0}}"#;
        let s: Session = serde_json::from_str(json).unwrap();
        let stats = s.stats.clone().unwrap();
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.prompt_tokens, 10);
        assert_eq!(stats.cached_tokens, 4);
        assert_eq!(stats.completion_tokens, 6);
        assert_eq!(stats.prefill_ms, 100.0);
        assert_eq!(stats.decode_ms, 50.0);
        let out = serde_json::to_string(&s).unwrap();
        let back: Session = serde_json::from_str(&out).unwrap();
        assert_eq!(back.stats, s.stats);
        // Partial object: missing fields default, unknown fields ignored.
        let partial = r#"{"id":"chat0001","title":"Old","at":1,"nodes":[],"stats":{"requests":3,"future":true}}"#;
        let s: Session = serde_json::from_str(partial).unwrap();
        let stats = s.stats.unwrap();
        assert_eq!(stats.requests, 3);
        assert_eq!(stats.prompt_tokens, 0);
        assert_eq!(stats.prefill_ms, 0.0);
    }

    #[test]
    fn add_reply_usage_accumulates_tokens_and_timings() {
        // Issue #18, criterion 1 (math): two completed replies fold into one
        // stats object; the first use creates it.
        let mut s = Session::new("t");
        assert_eq!(s.stats, None);
        let usage1 = serde_json::json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "prompt_tokens_details": {"cached_tokens": 4}});
        let timings1 = serde_json::json!({"prompt_ms": 100.0, "predicted_ms": 50.0});
        s.add_reply_usage(&usage1, Some(&timings1));
        let usage2 = serde_json::json!({"prompt_tokens": 20, "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 6}});
        let timings2 = serde_json::json!({"prompt_ms": 300.0, "predicted_ms": 90.0});
        s.add_reply_usage(&usage2, Some(&timings2));
        let stats = s.stats.unwrap();
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.prompt_tokens, 30);
        assert_eq!(stats.cached_tokens, 10);
        assert_eq!(stats.completion_tokens, 12);
        assert_eq!(stats.prefill_ms, 400.0);
        assert_eq!(stats.decode_ms, 140.0);
    }

    #[test]
    fn add_reply_usage_tolerates_missing_keys() {
        // A usage block without prompt_tokens_details, and a reply whose
        // timings never arrived, still count their request and tokens.
        let mut s = Session::new("t");
        let usage = serde_json::json!({"prompt_tokens": 3, "completion_tokens": 2});
        s.add_reply_usage(&usage, None);
        let stats = s.stats.unwrap();
        assert_eq!(stats.requests, 1);
        assert_eq!(stats.prompt_tokens, 3);
        assert_eq!(stats.cached_tokens, 0);
        assert_eq!(stats.completion_tokens, 2);
        assert_eq!(stats.prefill_ms, 0.0);
        assert_eq!(stats.decode_ms, 0.0);
    }

    #[test]
    fn mean_ms_guards_divide_by_zero() {
        // Issue #18, criterion 3: means are totals over counted requests;
        // no requests yet means no mean (the Monitor shows a dash).
        let empty = ChatStats::default();
        assert_eq!(empty.mean_prefill_ms(), None);
        assert_eq!(empty.mean_decode_ms(), None);
        let stats = ChatStats {
            requests: 2,
            prefill_ms: 400.0,
            decode_ms: 140.0,
            ..ChatStats::default()
        };
        assert_eq!(stats.mean_prefill_ms(), Some(200.0));
        assert_eq!(stats.mean_decode_ms(), Some(70.0));
    }
}
