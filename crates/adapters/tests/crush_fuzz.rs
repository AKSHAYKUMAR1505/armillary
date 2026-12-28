//! Seeded random histories for the Crush reader. The generator keeps its own list of what each
//! message should become, and the test compares the reader with that list. All data is invented.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};
use std::fmt::Write as _;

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

#[derive(Debug, PartialEq)]
enum Expected {
    Text(String),
    Code(String, Option<String>),
    Call(String, String),
    Result(String, String),
    Empty,
}

fn text(rng: &mut Rng) -> String {
    // Never empty: the generator and the reader represent an empty text block differently,
    // and empty fields are covered by the unit tests in crush_current.rs.
    let len = 1 + rng.below(30) as usize;
    let mut s = String::new();
    for _ in 0..len {
        s.push((b'a' + rng.below(26) as u8) as char);
    }
    if rng.chance(1, 20) {
        for _ in 0..500 {
            s.push('x');
        }
    }
    s
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "''").replace('"', "\\\"")
}

fn build(rng: &mut Rng) -> (String, Vec<Expected>) {
    let mut sql = String::new();
    let mut expected = Vec::new();
    let _ = write!(
        sql,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,\
         message_count INTEGER NOT NULL DEFAULT 0, prompt_tokens INTEGER NOT NULL DEFAULT 0,\
         completion_tokens INTEGER NOT NULL DEFAULT 0, cost REAL NOT NULL DEFAULT 0.0,\
         updated_at INTEGER NOT NULL, created_at INTEGER NOT NULL);\
         CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL,\
         parts TEXT NOT NULL DEFAULT '[]', model TEXT, created_at INTEGER NOT NULL,\
         updated_at INTEGER NOT NULL, finished_at INTEGER);\
         INSERT INTO sessions VALUES ('s', NULL, 't', 0, 0, 0, 0.0, 2000, 1000);"
    );

    let message_count = 1 + rng.below(25);
    let mut call_counter = 0u64;

    for i in 0..message_count {
        let id = format!("m{i}");
        let ts = 1000 + i as i64;
        let kind = rng.below(12);
        let mut parts: Vec<String> = Vec::new();
        let role = if rng.chance(1, 2) { "user" } else { "assistant" };

        match kind {
            0..=2 => {
                // Text part.
                let t = text(rng);
                parts.push(format!("{{\"type\":\"text\",\"data\":{{\"text\":\"{}\"}}}}", esc(&t)));
                if t.is_empty() {
                    expected.push(Expected::Empty);
                } else {
                    expected.push(Expected::Text(t));
                }
            }
            3..=4 => {
                // Tool call part.
                call_counter += 1;
                let call_id = format!("c{call_counter}");
                let name = if rng.chance(1, 2) { "read" } else { "bash" };
                parts.push(format!(
                    "{{\"type\":\"tool_call\",\"data\":{{\"id\":\"{call_id}\",\"name\":\"{name}\",\"input\":{{\"path\":\"{}\"}}}}}}",
                    esc(&text(rng))
                ));
                expected.push(Expected::Call(call_id, name.to_string()));
            }
            5..=6 => {
                // Tool result part.
                call_counter += 1;
                let call_id = format!("c{call_counter}");
                let output = text(rng);
                parts.push(format!(
                    "{{\"type\":\"tool_result\",\"data\":{{\"tool_call_id\":\"{call_id}\",\"content\":\"{}\"}}}}",
                    esc(&output)
                ));
                expected.push(Expected::Result(call_id, output));
            }
            7..=8 => {
                // Shell command part.
                let command = text(rng);
                let output = text(rng);
                parts.push(format!(
                    "{{\"type\":\"shell_command\",\"data\":{{\"command\":\"{}\",\"output\":\"{}\",\"exit_code\":0}}}}",
                    esc(&command),
                    esc(&output)
                ));
                let command_empty = command.is_empty();
                let output_empty = output.is_empty();
                if !command_empty {
                    expected.push(Expected::Code(command, Some("shell".into())));
                }
                if !output_empty {
                    expected.push(Expected::Text(output));
                }
                if command_empty && output_empty {
                    expected.push(Expected::Empty);
                }
            }
            9..=10 => {
                // Subagent report part.
                let label = text(rng);
                let output = text(rng);
                parts.push(format!(
                    "{{\"type\":\"sub_agent_report\",\"data\":{{\"label\":\"{}\",\"output\":\"{}\"}}}}",
                    esc(&label),
                    esc(&output)
                ));
                let combined = if label.is_empty() {
                    output.clone()
                } else if output.is_empty() {
                    label.clone()
                } else {
                    format!("{label}: {output}")
                };
                if combined.is_empty() {
                    expected.push(Expected::Empty);
                } else {
                    expected.push(Expected::Text(combined));
                }
            }
            _ => {
                // Code part.
                let code = text(rng);
                let lang = if rng.chance(1, 2) { "rust" } else { "python" };
                parts.push(format!(
                    "{{\"type\":\"code\",\"data\":{{\"code\":\"{}\",\"language\":\"{lang}\"}}}}",
                    esc(&code)
                ));
                expected.push(Expected::Code(code, Some(lang.into())));
            }
        }

        // Sometimes add a second part to the same message.
        if rng.chance(1, 3) {
            let t = text(rng);
            parts.push(format!("{{\"type\":\"text\",\"data\":{{\"text\":\"{}\"}}}}", esc(&t)));
            if !t.is_empty() {
                expected.push(Expected::Text(t));
            }
        }

        let parts_json = format!("[{}]", parts.join(","));
        let parts_esc = parts_json.replace('\'', "''");
        let _ = write!(
            sql,
            "INSERT INTO messages (id, session_id, role, parts, created_at, updated_at) VALUES ('{id}', 's', '{role}', '{parts_esc}', {ts}, {ts});"
        );
    }
    (sql, expected)
}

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
                ContentBlock::Code { code, language } => {
                    out.push(Expected::Code(code.clone(), language.clone()))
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
    let mut rng = Rng(0xDEADBEEFCAFEBABE);
    let mut checked = 0usize;
    for i in 0..2000 {
        let (sql, expected) = build(&mut rng);
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".crush");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crush.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
        let sessions = AdapterEngine::process_fixture_dir(
            &get_builtin_adapter("crush").unwrap(),
            home.path(),
        )
        .unwrap();
        assert_eq!(sessions.len(), 1, "history {i}: expected one session");
        let got = flatten(&sessions[0]);
        assert_eq!(got, expected, "history {i}");
        checked += 1;
    }
    assert_eq!(checked, 2000);
}
