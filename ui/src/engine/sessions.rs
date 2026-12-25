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
        }
    }

    pub fn touch(&mut self) {
        self.at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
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
}
