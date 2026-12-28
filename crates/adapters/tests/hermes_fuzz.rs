//! Seeded random histories for the Hermes reader. The generator keeps its own list of what each
//! message should become, and the test compares the reader with that list. All data is invented.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};
use std::fmt::Write as _;

/// A small deterministic generator (xorshift64).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, numerator: u64, denominator: u64) -> bool {
        self.below(denominator) < numerator
    }
}

/// What the generator expects one message to become.
#[derive(Debug, PartialEq)]
enum Expected {
    Text(String),
    Call(String, String),
    Result(String, String),
    Empty,
}

fn text(rng: &mut Rng) -> String {
    let len = rng.below(40) as usize;
    let mut s = String::new();
    for _ in 0..len {
        let c = (b'a' + rng.below(26) as u8) as char;
        s.push(c);
    }
    if rng.chance(1, 20) {
        // Every so often a long text.
        for _ in 0..500 {
            s.push('x');
        }
    }
    s
}

/// Build one random database and the list of what each message should become.
fn build(rng: &mut Rng, with_column: bool) -> (String, Vec<Expected>) {
    let mut sql = String::new();
    let mut expected = Vec::new();

    let col = if with_column {
        "tool_call_id TEXT,"
    } else {
        ""
    };
    let _ = write!(
        sql,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL, ended_at REAL, model TEXT, cwd TEXT, title TEXT, input_tokens INTEGER, output_tokens INTEGER, status TEXT);\
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, {col} tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL);\
         INSERT INTO sessions VALUES ('s', 1000.0, NULL, 'm', '/w', 't', 0, 0, NULL);"
    );

    let message_count = 1 + rng.below(30);
    let mut call_counter = 0u64;
    let mut open_calls: Vec<String> = Vec::new();

    for i in 0..message_count {
        let ts = 1000.0 + i as f64;
        let kind = rng.below(10);
        match kind {
            // User text message.
            0..=2 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('s', 'user', '{esc}', {ts});");
                if t.is_empty() {
                    expected.push(Expected::Empty);
                } else {
                    expected.push(Expected::Text(t));
                }
            }
            // Assistant text message.
            3..=4 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('s', 'assistant', '{esc}', {ts});");
                if t.is_empty() {
                    expected.push(Expected::Empty);
                } else {
                    expected.push(Expected::Text(t));
                }
            }
            // Assistant message with a tool call.
            5..=6 => {
                call_counter += 1;
                let call_id = format!("call_{call_counter}");
                let name = if rng.chance(1, 2) { "read" } else { "bash" };
                let input = format!("{{\"path\":\"{}\"}}", text(rng));
                let tc_json = format!("[{{\"id\":\"{call_id}\",\"name\":\"{name}\",\"args\":{input}}}]");
                let tc_esc = tc_json.replace('\'', "''");
                let t = text(rng);
                let esc = t.replace('\'', "''");
                if with_column {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, timestamp) VALUES ('s', 'assistant', '{esc}', NULL, '{tc_esc}', {ts});");
                } else {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_calls, timestamp) VALUES ('s', 'assistant', '{esc}', '{tc_esc}', {ts});");
                }
                if !t.is_empty() {
                    expected.push(Expected::Text(t));
                }
                expected.push(Expected::Call(call_id.clone(), name.to_string()));
                // The call may get its answer later, or never.
                if rng.chance(3, 4) {
                    open_calls.push(call_id);
                }
            }
            // Tool result message.
            7..=8 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                if with_column && !open_calls.is_empty() && rng.chance(4, 5) {
                    // Answer one of the open calls.
                    let idx = rng.below(open_calls.len() as u64) as usize;
                    let call_id = open_calls.remove(idx);
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp) VALUES ('s', 'tool', '{esc}', '{call_id}', {ts});");
                    expected.push(Expected::Result(call_id, t));
                } else if with_column && rng.chance(1, 3) {
                    // A result without a matching call (orphaned).
                    let orphan = format!("orphan_{}", rng.below(1000));
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp) VALUES ('s', 'tool', '{esc}', '{orphan}', {ts});");
                    expected.push(Expected::Result(orphan, t));
                } else {
                    // A tool message without a call id: stays text.
                    if with_column {
                        let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp) VALUES ('s', 'tool', '{esc}', NULL, {ts});");
                    } else {
                        let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('s', 'tool', '{esc}', {ts});");
                    }
                    if t.is_empty() {
                        expected.push(Expected::Empty);
                    } else {
                        expected.push(Expected::Text(t));
                    }
                }
            }
            // Empty message.
            _ => {
                if with_column {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp) VALUES ('s', 'assistant', '', NULL, {ts});");
                } else {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('s', 'assistant', '', {ts});");
                }
                expected.push(Expected::Empty);
            }
        }
    }
    (sql, expected)
}

/// Flatten the reader output into the same shape as the generator's list.
fn flatten(session: &NormalizedSession) -> Vec<Expected> {
    let mut out = Vec::new();
    for m in &session.messages {
        if m.blocks.is_empty() {
            out.push(Expected::Empty);
            continue;
        }
        for b in &m.blocks {
            match b {
                ContentBlock::Text { text } => {
                    if text.is_empty() && m.blocks.len() == 1 {
                        out.push(Expected::Empty);
                    } else {
                        out.push(Expected::Text(text.clone()));
                    }
                }
                ContentBlock::ToolCall { call_id, name, .. } => {
                    out.push(Expected::Call(call_id.clone(), name.clone()))
                }
                ContentBlock::ToolResult { call_id, output, .. } => {
                    let text = match output {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    out.push(Expected::Result(call_id.clone(), text));
                }
                _ => out.push(Expected::Empty),
            }
        }
    }
    out
}

#[test]
fn two_thousand_seeded_histories_match_the_generators_list() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut checked = 0usize;
    for i in 0..2000 {
        // Alternate between the current layout (with tool_call_id) and the old one (without).
        let with_column = i % 2 == 0;
        let (sql, expected) = build(&mut rng, with_column);
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("state.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
        let sessions = AdapterEngine::process_fixture_dir(
            &get_builtin_adapter("hermes-agent-cli").unwrap(),
            home.path(),
        )
        .unwrap();
        assert_eq!(sessions.len(), 1, "history {i}: expected one session");
        let got = flatten(&sessions[0]);
        assert_eq!(got, expected, "history {i} (with_column={with_column})");
        checked += 1;
    }
    assert_eq!(checked, 2000);
}
