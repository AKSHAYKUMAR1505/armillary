//! Seeded random histories for the Hermes reader. The generator keeps its own list of what each
//! message should become, and the test compares the reader with that list. All data is invented.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{taken_back_id, ContentBlock, NormalizedSession};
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

/// Which layout the generated database uses.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Layout {
    /// No tool_call_id, no active, no compacted (oldest).
    Old,
    /// Has tool_call_id, no active, no compacted.
    Mid,
    /// Has tool_call_id, active and compacted (current).
    Current,
    /// Has tool_call_id and compacted but no active.
    CompactedOnly,
}

/// Build one random database and the lists of what the conversation and the taken back session
/// should hold.
fn build(rng: &mut Rng, layout: Layout) -> (String, Vec<Expected>, Vec<Expected>) {
    let mut sql = String::new();
    let mut expected = Vec::new();
    let mut expected_back = Vec::new();

    let _ = write!(
        sql,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL, ended_at REAL, model TEXT, cwd TEXT, title TEXT, input_tokens INTEGER, output_tokens INTEGER, status TEXT);\n"
    );
    match layout {
        Layout::Old => {
            let _ = write!(sql, "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL);\n");
        }
        Layout::Mid => {
            let _ = write!(sql, "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL);\n");
        }
        Layout::Current => {
            let _ = write!(sql, "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL, active INTEGER NOT NULL DEFAULT 1, compacted INTEGER NOT NULL DEFAULT 0);\n");
        }
        Layout::CompactedOnly => {
            let _ = write!(sql, "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL, compacted INTEGER NOT NULL DEFAULT 0);\n");
        }
    }
    let _ = write!(sql, "INSERT INTO sessions VALUES ('s', 1000.0, NULL, 'm', '/w', 't', 0, 0, NULL);\n");

    let message_count = 1 + rng.below(30);
    let mut call_counter = 0u64;
    let mut open_calls: Vec<String> = Vec::new();
    let mut open_calls_back: Vec<String> = Vec::new();
    // Row ids are assigned by AUTOINCREMENT in insertion order. We track the id of each row
    // so the expected order can follow id even when timestamps go back.
    let mut row_id = 0i64;

    for _i in 0..message_count {
        row_id += 1;
        // Timestamps can go back (a rewind gives a later row an earlier time).
        let ts = if rng.chance(1, 5) {
            1000.0 + rng.below(5) as f64
        } else {
            1000.0 + row_id as f64
        };
        // Whether this row is taken back (only in the current layout, which has active).
        let taken_back = layout == Layout::Current && rng.chance(1, 4);
        let compacted = match layout {
            Layout::Current => !taken_back && rng.chance(1, 8),
            Layout::CompactedOnly => rng.chance(1, 8),
            _ => false,
        };
        let active = if taken_back { 0 } else { 1 };
        let ac_values = match layout {
            Layout::Current => format!(", {active}, {}", if compacted { 1 } else { 0 }),
            Layout::CompactedOnly => format!(", {}", if compacted { 1 } else { 0 }),
            _ => String::new(),
        };
        let ac_cols = match layout {
            Layout::Current => ", active, compacted",
            Layout::CompactedOnly => ", compacted",
            _ => "",
        };

        // The list this message goes into: the conversation, or the taken back session.
        let (target, open) = if taken_back {
            (&mut expected_back, &mut open_calls_back)
        } else {
            (&mut expected, &mut open_calls)
        };

        let kind = rng.below(10);
        match kind {
            // User text message.
            0..=2 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp{ac_cols}) VALUES ('s', 'user', '{esc}', {ts}{ac_values});\n");
                if t.is_empty() {
                    target.push(Expected::Empty);
                } else {
                    target.push(Expected::Text(t));
                }
            }
            // Assistant text message.
            3..=4 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp{ac_cols}) VALUES ('s', 'assistant', '{esc}', {ts}{ac_values});\n");
                if t.is_empty() {
                    target.push(Expected::Empty);
                } else {
                    target.push(Expected::Text(t));
                }
            }
            // Assistant message with a tool call.
            5..=6 => {
                call_counter += 1;
                let call_id = format!("call_{call_counter}");
                let name = if rng.chance(1, 2) { "read" } else { "bash" };
                let input = format!("{{\"path\":\"{}\"}}", text(rng));
                // Sometimes use the OpenAI function shape, sometimes the flat shape.
                // Sometimes the arguments are not valid JSON; they stay as text.
                let tc_json = if rng.chance(1, 2) {
                    if rng.chance(1, 10) {
                        format!("[{{\"id\":\"{call_id}\",\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":\"not json\"}}}}]")
                    } else {
                        format!("[{{\"id\":\"{call_id}\",\"type\":\"function\",\"function\":{{\"name\":\"{name}\",\"arguments\":\"{}\"}}}}]", input.replace('\\', "\\\\").replace('"', "\\\""))
                    }
                } else {
                    format!("[{{\"id\":\"{call_id}\",\"name\":\"{name}\",\"args\":{input}}}]")
                };
                let tc_esc = tc_json.replace('\'', "''");
                let t = text(rng);
                let esc = t.replace('\'', "''");
                if layout == Layout::Old {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_calls, timestamp{ac_cols}) VALUES ('s', 'assistant', '{esc}', '{tc_esc}', {ts}{ac_values});\n");
                } else {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, timestamp{ac_cols}) VALUES ('s', 'assistant', '{esc}', NULL, '{tc_esc}', {ts}{ac_values});\n");
                }
                if !t.is_empty() {
                    target.push(Expected::Text(t));
                }
                target.push(Expected::Call(call_id.clone(), name.to_string()));
                // The call may get its answer later, or never.
                if rng.chance(3, 4) {
                    open.push(call_id);
                }
            }
            // Tool result message.
            7..=8 => {
                let t = text(rng);
                let esc = t.replace('\'', "''");
                if layout != Layout::Old && !open.is_empty() && rng.chance(4, 5) {
                    // Answer one of the open calls in the same session.
                    let idx = rng.below(open.len() as u64) as usize;
                    let call_id = open.remove(idx);
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp{ac_cols}) VALUES ('s', 'tool', '{esc}', '{call_id}', {ts}{ac_values});\n");
                    target.push(Expected::Result(call_id, t));
                } else if layout != Layout::Old && rng.chance(1, 3) {
                    // A result without a matching call (orphaned).
                    let orphan = format!("orphan_{}", rng.below(1000));
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp{ac_cols}) VALUES ('s', 'tool', '{esc}', '{orphan}', {ts}{ac_values});\n");
                    target.push(Expected::Result(orphan, t));
                } else {
                    // A tool message without a call id: stays text.
                    if layout == Layout::Old {
                        let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp{ac_cols}) VALUES ('s', 'tool', '{esc}', {ts}{ac_values});\n");
                    } else {
                        let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp{ac_cols}) VALUES ('s', 'tool', '{esc}', NULL, {ts}{ac_values});\n");
                    }
                    if t.is_empty() {
                        target.push(Expected::Empty);
                    } else {
                        target.push(Expected::Text(t));
                    }
                }
            }
            // Empty message.
            _ => {
                if layout == Layout::Old {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, timestamp{ac_cols}) VALUES ('s', 'assistant', '', {ts}{ac_values});\n");
                } else {
                    let _ = write!(sql, "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp{ac_cols}) VALUES ('s', 'assistant', '', NULL, {ts}{ac_values});\n");
                }
                target.push(Expected::Empty);
            }
        }
    }
    (sql, expected, expected_back)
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
fn four_thousand_seeded_histories_match_the_generators_list() {
    let mut rng = Rng(0xDEADBEEFCAFEF00D);
    let mut checked = 0usize;
    for i in 0..4000 {
        // Cycle through the four layouts.
        let layout = match i % 4 {
            0 => Layout::Old,
            1 => Layout::Mid,
            2 => Layout::Current,
            _ => Layout::CompactedOnly,
        };
        let (sql, expected, expected_back) = build(&mut rng, layout);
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

        let conversation = sessions
            .iter()
            .find(|s| s.session.native_parent_id.is_none())
            .unwrap_or_else(|| panic!("history {i}: no conversation session"));
        let got = flatten(conversation);
        assert_eq!(got, expected, "history {i} conversation (layout={layout:?})");

        if expected_back.is_empty() {
            assert_eq!(sessions.len(), 1, "history {i}: expected one session (layout={layout:?})");
        } else {
            assert_eq!(sessions.len(), 2, "history {i}: expected two sessions (layout={layout:?})");
            let back = sessions
                .iter()
                .find(|s| s.session.native_parent_id.is_some())
                .unwrap_or_else(|| panic!("history {i}: no taken back session"));
            assert_eq!(
                back.session.native_id.as_deref(),
                Some(taken_back_id("s").as_str()),
                "history {i}: taken back native id"
            );
            assert_eq!(
                back.session.native_parent_id.as_deref(),
                Some("s"),
                "history {i}: taken back parent"
            );
            let got_back = flatten(back);
            assert_eq!(got_back, expected_back, "history {i} taken back (layout={layout:?})");
        }
        checked += 1;
    }
    assert_eq!(checked, 4000);
}
