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
        // Timestamps can go back (a rewind gives a later row an earlier time), but every row
        // gets a unique timestamp: two rows with the same role, content and timestamp are copies
        // of one logical message by their display key, and this generator makes no copies.
        let ts = if rng.chance(1, 5) {
            1000.0 + row_id as f64 * 2.0 - 1.0
        } else {
            1000.0 + row_id as f64 * 2.0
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

/// A row as the generator wrote it, with the current-schema columns. The independent reference
/// below reads these rows, not the reader's code.
#[derive(Clone, Debug)]
struct GenRow {
    id: i64,
    role: &'static str,
    content: String,
    uid: Option<String>,
    identity: Option<u32>,
    display_order: Option<i64>,
    active: i64,
    compacted: i64,
    ts: f64,
    calls: Vec<GenCall>,
    result: Option<GenResult>,
}

#[derive(Clone, Debug)]
struct GenCall {
    provider_id: String,
    uid: Option<String>,
    name: String,
    input: String,
}

#[derive(Clone, Debug)]
struct GenResult {
    provider_id: String,
    uid: Option<String>,
}

/// The tool_call_uids JSON of one row, as the released writer packs it
/// (session_rules/turns.py:1193-1203): a provider id maps to its uid, or to a list of uids, one
/// per occurrence, when the row repeats the id. Ids without any uid are left out.
fn tool_call_uids_json(calls: &[GenCall], rng: &mut Rng) -> Option<String> {
    if calls.iter().all(|c| c.uid.is_none()) {
        return None;
    }
    let mut order: Vec<&str> = Vec::new();
    let mut grouped: std::collections::HashMap<&str, Vec<Option<&str>>> = std::collections::HashMap::new();
    for c in calls {
        if !grouped.contains_key(c.provider_id.as_str()) {
            order.push(c.provider_id.as_str());
        }
        grouped.entry(c.provider_id.as_str()).or_default().push(c.uid.as_deref());
    }
    let mut map = serde_json::Map::new();
    for pid in order {
        let uids = &grouped[pid];
        if uids.iter().all(|u| u.is_none()) {
            continue;
        }
        if uids.len() == 1 && rng.chance(1, 2) {
            map.insert(pid.to_string(), serde_json::Value::String(uids[0].unwrap().to_string()));
        } else {
            map.insert(
                pid.to_string(),
                serde_json::Value::Array(
                    uids.iter()
                        .map(|u| match u {
                            Some(u) => serde_json::Value::String(u.to_string()),
                            None => serde_json::Value::Null,
                        })
                        .collect(),
                ),
            );
        }
    }
    Some(serde_json::Value::Object(map).to_string())
}

/// Append one row to the database and the generator's list.
fn push_row(sql: &mut String, rows: &mut Vec<GenRow>, mut r: GenRow, uids_json: Option<String>) {
    r.id = rows.len() as i64 + 1;
    let esc = |s: &str| s.replace('\'', "''");
    let tool_calls = if r.calls.is_empty() {
        "NULL".to_string()
    } else {
        let arr: Vec<serde_json::Value> = r
            .calls
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.provider_id,
                    "type": "function",
                    "function": {"name": c.name, "arguments": c.input}
                })
            })
            .collect();
        format!("'{}'", esc(&serde_json::Value::Array(arr).to_string()))
    };
    let _ = write!(
        sql,
        "INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, active, compacted, display_identity, display_order, message_uid, tool_call_uids, tool_call_uid) VALUES ('s', '{}', '{}', {}, {}, NULL, {}, {}, {}, {}, {}, {}, {}, {});\n",
        r.role,
        esc(&r.content),
        r.result.as_ref().map(|res| format!("'{}'", res.provider_id)).unwrap_or("NULL".into()),
        tool_calls,
        r.ts,
        r.active,
        r.compacted,
        r.identity.map(|k| format!("X'{:04X}'", k)).unwrap_or("NULL".into()),
        r.display_order.map(|d| d.to_string()).unwrap_or("NULL".into()),
        r.uid.as_ref().map(|u| format!("'{}'", u)).unwrap_or("NULL".into()),
        uids_json.map(|j| format!("'{}'", esc(&j))).unwrap_or("NULL".into()),
        r.result.as_ref().and_then(|res| res.uid.as_ref()).map(|u| format!("'{}'", u)).unwrap_or("NULL".into()),
    );
    rows.push(r);
}

/// Build one random current-schema history: logical messages whose copies follow the shapes
/// Hermes leaves behind (a live row, a compaction clone, a summary carrier, a rewind, a rewind
/// after a clone, a compacted original whose carrier was rewound, two live rows behind an archived
/// copy, the same words twice at one time, a message carried over a compaction behind its summary,
/// a text stored with and without the space around it and then edited), some copies with an id of their own as a backfill gives them, with repeated provider tool-call ids and per-occurrence uids. A copy has the calls of the
/// message it was made from, now and then with shortened arguments, as a prune leaves them.
fn build_display_history(rng: &mut Rng) -> (String, Vec<GenRow>) {
    let mut sql = String::new();
    let _ = write!(sql, "CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL, ended_at REAL, model TEXT, cwd TEXT, title TEXT, input_tokens INTEGER, output_tokens INTEGER, status TEXT);\n");
    let _ = write!(sql, "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL, active INTEGER NOT NULL DEFAULT 1, compacted INTEGER NOT NULL DEFAULT 0, display_identity BLOB, display_order INTEGER, message_uid TEXT, tool_call_uids TEXT, tool_call_uid TEXT);\n");
    let _ = write!(sql, "INSERT INTO sessions VALUES ('s', 1000.0, NULL, 'm', '/w', 't', 0, 0, NULL);\n");

    let mut rows: Vec<GenRow> = Vec::new();
    let group_count = 1 + rng.below(12);
    for g in 0..group_count {
        let uid = if rng.chance(4, 5) {
            Some(format!("u{g}"))
        } else {
            None
        };
        let identity = if rng.chance(4, 5) { Some(g as u32 + 1) } else { None };
        // The generations of this logical message, in id order: (active, compacted) per copy.
        let shape = rng.below(11);
        let copies: Vec<(i64, i64)> = match shape {
            0 => vec![(1, 0)],
            1 => vec![(0, 0), (1, 0)],
            2 => vec![(0, 1), (1, 0)],
            3 => vec![(0, 0)],
            4 => vec![(0, 0), (0, 0)],
            5 => vec![(0, 1), (0, 0)],
            6 => vec![(0, 1), (1, 0), (1, 0)],
            7 => vec![(1, 0), (1, 0)],
            // Carried over a compaction: the original is removed, a summary follows, then the live copy.
            9 => vec![(0, 0), (1, 0)],
            // One text archived with and without the space around it, then edited.
            10 => vec![(0, 1), (0, 1), (1, 0)],
            _ => vec![(0, 1), (1, 0)],
        };
        // Clones are byte-exact copies and share the timestamp (the protected tail is copied
        // into each generation: same role/content/timestamp); a carrier has a content and a
        // timestamp of its own.
        let shared = text(rng);
        let own_ids = shape == 8 || (matches!(shape, 1 | 4 | 7) && rng.chance(1, 2));
        let first_id = rows.len() as i64 + 1;
        let shared_ts = 1000.0 + first_id as f64;
        let display_order = match rng.below(10) {
            0..=7 => Some(first_id),
            _ => None,
        };
        let role: &'static str = if rng.chance(1, 2) { "user" } else { "assistant" };
        let mut first_calls: Vec<GenCall> = Vec::new();
        // An exact copy from before the ids: the archived row points forward to the row that stands for it.
        let linked = shape == 8 || (shape == 6 && rng.chance(1, 2));
        let mut copy_ids: Vec<i64> = Vec::new();
        for (copy_index, (active, compacted)) in copies.iter().enumerate() {
            let is_clone = matches!(shape, 1 | 4 | 6 | 7 | 8 | 9);
            let content = if copies.len() > 1 && !is_clone {
                match (shape, copy_index) {
                    (10, 0) => format!("{shared}\n"),
                    (10, 1) => shared.clone(),
                    _ => text(rng),
                }
            } else {
                shared.clone()
            };
            let ts = if is_clone {
                shared_ts
            } else {
                1000.0 + (first_id + copy_index as i64) as f64
            };
            // Tool calls on assistant rows, with provider ids from a small pool so they repeat.
            let mut calls = Vec::new();
            if is_clone && copy_index > 0 {
                calls.clone_from(&first_calls);
                for call in &mut calls {
                    if !linked && rng.chance(1, 3) {
                        call.input = "{}".into();
                    }
                }
            } else if role == "assistant" && rng.chance(1, 4) {
                let n = 1 + rng.below(2);
                for k in 0..n {
                    calls.push(GenCall {
                        provider_id: format!("c{}", 1 + rng.below(2)),
                        uid: if rng.chance(1, 2) {
                            Some(format!("cu{g}_{copy_index}_{k}"))
                        } else {
                            None
                        },
                        name: if rng.chance(1, 2) { "read".into() } else { "bash".into() },
                        input: format!("{{\"path\":\"{}\"}}", text(rng)),
                    });
                }
            }
            if copy_index == 0 {
                first_calls.clone_from(&calls);
            }
            let uids_json = tool_call_uids_json(&calls, rng);
            // A compaction gives each row it writes a place of its own.
            let own_place = rows.len() as i64 + 1;
            let display_order = display_order.map(|first| if shape == 9 { own_place } else { first });
            push_row(
                &mut sql,
                &mut rows,
                GenRow {
                    id: 0,
                    role,
                    content,
                    uid: match &uid {
                        Some(uid) if own_ids => Some(format!("{uid}_{copy_index}")),
                        _ => uid.clone(),
                    },
                    identity,
                    display_order,
                    active: *active,
                    compacted: *compacted,
                    ts,
                    calls: calls.clone(),
                    result: None,
                },
                uids_json,
            );
            copy_ids.push(rows.len() as i64);
            if copy_index == 0 && (shape == 9 || linked && rng.chance(1, 2)) {
                let id = rows.len() as i64 + 1;
                push_row(
                    &mut sql,
                    &mut rows,
                    GenRow {
                        id: 0,
                        role: "user",
                        content: format!("between {id}"),
                        uid: Some(format!("b{id}")),
                        identity: None,
                        display_order: Some(id),
                        active: 1,
                        compacted: 0,
                        ts: 1000.0 + id as f64,
                        calls: Vec::new(),
                        result: None,
                    },
                    None,
                );
            }
            // Each call may get its answer right after, as its own row and logical message.
            for call in &calls {
                if rng.chance(1, 3) {
                    let removed = rng.chance(1, 5);
                    let result_uid = format!("r{}_{}", rows.len(), call.provider_id);
                    let result_ts = 1000.0 + (rows.len() as i64 + 1) as f64;
                    push_row(
                        &mut sql,
                        &mut rows,
                        GenRow {
                            id: 0,
                            role: "tool",
                            content: text(rng),
                            uid: Some(result_uid),
                            identity: None,
                            display_order: None,
                            active: if removed { 0 } else { 1 },
                            compacted: 0,
                            ts: result_ts,
                            calls: Vec::new(),
                            result: Some(GenResult {
                                provider_id: call.provider_id.clone(),
                                uid: if rng.chance(7, 10) { call.uid.clone() } else { None },
                            }),
                        },
                        None,
                    );
                }
            }
        }
        if linked {
            let target = copy_ids[1];
            for id in copy_ids {
                rows[id as usize - 1].display_order = Some(target);
                let _ = write!(sql, "UPDATE messages SET display_order = {target} WHERE id = {id};\n");
            }
        }
    }
    (sql, rows)
}

/// The independent copy of Hermes' display rules, written from
/// persistence/sqlite/conversation/_store/messages.py (_dedupe_display_generations, 1144-1216;
/// _display_dedupe_key, 1052-1069; display set in messages_sql.py:53) and not from the reader.
/// Rows in id order; copies of one logical message share the display key inputs (role, content,
/// timestamp, tool_call_id, tool_calls, tool_name) or a message_uid with equal content (role,
/// content, and the ids of the tool calls, because a prune shortens their arguments); a summary
/// carrier with other words is a message of its own. A removed
/// row (active = 0, compacted = 0) never shows and hides its logical message when it is the
/// newest copy; a message shows once, the live row first, then the newest, at the first place
/// a row of its id still has in the display (uid_projection.py). A removed row has no place, except
/// that a copy with an id takes the place of the first removed row it equals and names in
/// display_order. Several live rows of one message all show, each where it was
/// written, and the first stands for the archived copies. Different ids are different messages. Beyond Hermes: when the copies differ, the longest one that is
/// not another live row shows, because it has what was really said. Returns the native ids of the conversation and of the taken
/// back turns, in display order.
fn reference(rows: &[GenRow]) -> (Vec<String>, Vec<String>) {
    let removed = |r: &GenRow| r.active == 0 && r.compacted == 0;
    let in_display = |r: &GenRow| r.active == 1 || r.compacted == 1;

    // The display key inputs, as upstream `_display_dedupe_key` computes them. The generator
    // always writes tool_calls in the OpenAI function shape with an id per call, so an assistant
    // row whose calls all carry an id uses the stable tool key (identity.py:97-109).
    let display_key = |r: &GenRow| -> String {
        let tool_call_id = r.result.as_ref().map(|res| res.provider_id.clone());
        if r.role == "assistant" && !r.calls.is_empty() {
            let ids: Vec<&str> = r.calls.iter().map(|c| c.provider_id.as_str()).collect();
            return format!(
                "stable:{:?}:{:?}:{:?}",
                r.ts.to_bits(),
                tool_call_id,
                ids
            );
        }
        let tool_calls_json = if r.calls.is_empty() {
            None
        } else {
            Some(
                r.calls
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "id": c.provider_id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.input}
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        };
        format!(
            "full:{}:{}:{:?}:{:?}:{:?}:{}",
            r.role,
            r.content,
            r.ts.to_bits(),
            tool_call_id,
            tool_calls_json,
            "null"
        )
    };

    // The content key: rows that share a uid are copies when role, content and the ids of the tool
    // calls are equal. A summary carrier with other words is not folded onto the original.
    let content_key = |r: &GenRow| -> String {
        let ids: Vec<&str> = r.calls.iter().map(|c| c.provider_id.as_str()).collect();
        format!("{}:{}:{:?}", r.role, r.content.trim(), ids)
    };

    // What a row says, and the copy of a message that says the most (the first of equals).
    let said = |i: usize| -> String {
        let calls: Vec<(&str, &str, &str)> =
            rows[i].calls.iter().map(|c| (c.provider_id.as_str(), c.name.as_str(), c.input.as_str())).collect();
        format!("{}:{calls:?}", rows[i].content)
    };
    let size = |i: usize| -> usize {
        rows[i].content.len() + rows[i].calls.iter().map(|c| c.name.len() + c.input.replace('"', "??").len()).sum::<usize>()
    };
    let most = |group: &[usize], shown: usize| -> usize {
        if group.iter().all(|&i| said(i) == said(shown) || (rows[i].active == 1 && i != shown)) {
            return shown;
        }
        let mut best: Option<usize> = None;
        for &i in group.iter().filter(|&&i| i == shown || rows[i].active == 0) {
            if best.is_none_or(|b| size(i) > size(b)) {
                best = Some(i);
            }
        }
        best.unwrap()
    };

    // Union-find: rows that share a message_uid with equal content are copies of one message.
    let n = rows.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], x: usize) -> usize {
        if parent[x] != x {
            parent[x] = find(parent, parent[x]);
        }
        parent[x]
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let (ra, rb) = (find(parent, a), find(parent, b));
        if ra != rb {
            parent[ra] = rb;
        }
    }

    let mut by_uid: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(uid) = r.uid.as_deref().filter(|u| !u.is_empty()) {
            let k = (uid.to_string(), content_key(r));
            match by_uid.get(&k) {
                Some(&j) => union(&mut parent, i, j),
                None => {
                    by_uid.insert(k, i);
                }
            }
        }
    }

    // An archived row that points forward says which row is the same message, whatever the ids say.
    let points_to = |i: usize| -> Option<usize> {
        let order = rows[i].display_order?;
        (rows[i].active == 0 && rows[i].compacted == 1 && order > rows[i].id)
            .then(|| rows.iter().position(|r| r.id == order))
            .flatten()
            .filter(|&target| rows[i].role == rows[target].role && said(i) == said(target))
    };
    for i in 0..n {
        if let Some(target) = points_to(i) {
            union(&mut parent, i, target);
        }
    }

    // Equal words at one time are copies too, but never when both messages have an id and the ids
    // differ, except that a newer row replaces an older one that is removed as a whole.
    let keys: Vec<String> = rows.iter().map(display_key).collect();
    for i in 0..n {
        let Some(j) = (0..i).rev().find(|&j| keys[j] == keys[i]) else { continue };
        let (older, newer) = (find(&mut parent, j), find(&mut parent, i));
        let all = |parent: &mut Vec<usize>, root: usize| -> Vec<usize> {
            (0..n).filter(|&k| find(parent, k) == root).collect()
        };
        let (older_rows, newer_rows) = (all(&mut parent, older), all(&mut parent, newer));
        let has_id = |group: &[usize]| group.iter().any(|&k| rows[k].uid.is_some());
        let replaced = older_rows.iter().all(|&k| removed(&rows[k]) && k < i);
        if !has_id(&older_rows) || !has_id(&newer_rows) || replaced {
            union(&mut parent, j, i);
        }
    }

    let mut order: Vec<usize> = Vec::new();
    let mut members: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for (i, _) in rows.iter().enumerate() {
        let root = find(&mut parent, i);
        if !members.contains_key(&root) {
            order.push(root);
        }
        members.entry(root).or_default().push(i);
    }

    // Where each row of the display stands; None for a removed row.
    let places: Vec<Option<i64>> = (0..n)
        .map(|i| {
            if removed(&rows[i]) {
                return None;
            }
            let gone = (0..i).find(|&k| removed(&rows[k]) && keys[k] == keys[i]).map(|k| rows[k].id);
            if rows[i].uid.is_some() && gone.is_some() && gone == rows[i].display_order {
                return gone;
            }
            Some(rows[(0..n).find(|&k| points_to(k) == Some(i)).unwrap_or(i)].id)
        })
        .collect();
    let slot = |i: usize| -> Option<i64> {
        let same: Vec<usize> = (0..n).filter(|&k| rows[k].uid.is_some() && rows[k].uid == rows[i].uid).collect();
        if same.iter().filter(|&&k| rows[k].active == 1).count() > 1 {
            return places[i];
        }
        places[i].and_then(|own| same.iter().filter_map(|&k| places[k]).chain([own]).min())
    };

    let mut conv: Vec<(i64, i64, String)> = Vec::new();
    let mut back: Vec<(i64, i64, String)> = Vec::new();
    for root in order {
        let g = &members[&root];
        let first_id = rows[g[0]].id;
        let position = g.iter().filter_map(|&i| slot(i)).min().unwrap_or(first_id);
        let newest = *g.iter().max_by_key(|&&i| rows[i].id).unwrap();
        if removed(&rows[newest]) {
            let pick = *g
                .iter()
                .max_by_key(|&&i| (in_display(&rows[i]), rows[i].active == 1, rows[i].id))
                .unwrap();
            back.push((position, first_id, rows[most(g, pick)].id.to_string()));
        } else {
            let shown = *g
                .iter()
                .filter(|&&i| !removed(&rows[i]))
                .max_by_key(|&&i| (rows[i].active == 1, rows[i].id))
                .unwrap();
            let lives: Vec<usize> = g.iter().copied().filter(|&i| rows[i].active == 1).collect();
            let id_is_live_again = |i: usize| {
                rows[i].uid.is_some()
                    && rows.iter().any(|r| r.active == 1 && r.id != rows[i].id && r.uid == rows[i].uid)
            };
            if lives.len() < 2 && !lives.iter().any(|&i| id_is_live_again(i)) {
                conv.push((position, first_id, rows[most(g, shown)].id.to_string()));
                continue;
            }
            // Every live row keeps a place of its own.
            let place = |i: usize| places[i].unwrap();
            conv.push((place(lives[0]), rows[lives[0]].id, rows[most(g, lives[0])].id.to_string()));
            for &i in &lives[1..] {
                conv.push((place(i), rows[i].id, rows[i].id.to_string()));
            }
        }
    }
    conv.sort();
    back.sort();
    (
        conv.into_iter().map(|(_, _, id)| id).collect(),
        back.into_iter().map(|(_, _, id)| id).collect(),
    )
}

/// The blocks one generated row should become, in the shape flatten() produces.
fn expected_blocks(r: &GenRow) -> Vec<Expected> {
    let mut out = Vec::new();
    let is_result = r.role == "tool"
        && r.result.as_ref().is_some_and(|res| !res.provider_id.is_empty());
    if is_result {
        let res = r.result.as_ref().unwrap();
        let call_id = res
            .uid
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| res.provider_id.clone());
        out.push(Expected::Result(call_id, r.content.clone()));
    } else if !r.content.is_empty() {
        out.push(Expected::Text(r.content.clone()));
    }
    for c in &r.calls {
        let call_id = c
            .uid
            .clone()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| c.provider_id.clone());
        out.push(Expected::Call(call_id, c.name.clone()));
    }
    if out.is_empty() {
        out.push(Expected::Empty);
    }
    out
}

/// 4,000 new random current-schema histories, checked against the independent reference above:
/// which physical row shows for each logical message, in which order, which are taken back, and
/// how repeated provider tool-call ids pair with their results.
#[test]
fn four_thousand_seeded_display_histories_match_the_independent_reference() {
    let mut rng = Rng(0x5EED5EED1234ABCD);
    for i in 0..4000 {
        let (sql, rows) = build_display_history(&mut rng);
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

        let (want_conv, want_back) = reference(&rows);
        let by_id = |id: &str| rows.iter().find(|r| r.id.to_string() == id).unwrap();

        let conversation = sessions
            .iter()
            .find(|s| s.session.native_parent_id.is_none())
            .unwrap_or_else(|| panic!("history {i}: no conversation session"));
        let got_conv: Vec<String> = conversation
            .messages
            .iter()
            .map(|m| m.native_id.clone().unwrap())
            .collect();
        assert_eq!(got_conv, want_conv, "history {i} conversation ids");
        let want_blocks: Vec<Expected> = want_conv
            .iter()
            .flat_map(|id| expected_blocks(by_id(id)))
            .collect();
        assert_eq!(flatten(conversation), want_blocks, "history {i} conversation blocks");

        if want_back.is_empty() {
            assert_eq!(sessions.len(), 1, "history {i}: expected one session");
        } else {
            assert_eq!(sessions.len(), 2, "history {i}: expected two sessions");
            let back = sessions
                .iter()
                .find(|s| s.session.native_parent_id.is_some())
                .unwrap_or_else(|| panic!("history {i}: no taken back session"));
            let got_back: Vec<String> = back
                .messages
                .iter()
                .map(|m| m.native_id.clone().unwrap())
                .collect();
            assert_eq!(got_back, want_back, "history {i} taken back ids");
            let want_back_blocks: Vec<Expected> = want_back
                .iter()
                .flat_map(|id| expected_blocks(by_id(id)))
                .collect();
            assert_eq!(flatten(back), want_back_blocks, "history {i} taken back blocks");
        }
    }
}
