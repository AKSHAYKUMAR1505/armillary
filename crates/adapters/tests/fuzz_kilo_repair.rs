//! Random fuzz: Kilo sessions with compaction and shell rows at random seq
//! positions. The merged transcript must keep causal order.

use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::ContentBlock;
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Rng(seed.max(1)) }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        self.0 = x; x
    }
    fn range(&mut self, n: u64) -> u64 { self.next() % n }
    fn bool(&mut self) -> bool { self.next() % 2 == 0 }
}

const WORDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "blue", "red", "green", "cerulean",
    "foo", "bar", "baz", "qux", "corge", "grault",
];

fn word(rng: &mut Rng) -> String {
    WORDS[rng.range(WORDS.len() as u64) as usize].to_string()
}

#[derive(Clone, Debug)]
enum Row {
    User(String),
    Assistant(String),
    Compaction(String),
    Shell { call_id: String, command: String, output: String },
}

fn run_one_seed(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let tmp = tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let db_path = root.join("kilo.db");

    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(r#"
        CREATE TABLE session(
            id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER
        );
        CREATE TABLE message(
            id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE part(
            id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT
        );
    "#).unwrap();

    let base = 1796126400000i64;
    let session_id = "ses_fuzz";
    conn.execute(
        "INSERT INTO session VALUES (?1, 'global', NULL, 'fuzz', '/work', 'Fuzz', '7.11.3', ?2, ?3, ?4, NULL, 100, 50)",
        rusqlite::params![
            session_id,
            serde_json::json!({"id":"test","providerID":"lab"}).to_string(),
            base, base + 10000,
        ],
    ).unwrap();

    // Generate 3-10 rows at sequential seq positions. Each row is randomly:
    // - V1-only (in message/part, not in session_message)
    // - Both (in message/part AND session_message with the same id)
    // - Durable-only (in session_message, not in message/part)
    // Times are monotonically increasing so the expected order is insertion order.
    let num_rows = 3 + rng.range(8) as usize;
    let mut rows: Vec<Row> = Vec::new();
    let mut expected_order: Vec<String> = Vec::new();

    for i in 0..num_rows {
        let seq = i as i64 + 1;
        let mid = format!("m{}", i);
        let mt = base + i as i64 * 1000;
        // 0=V1-only user, 1=V1-only assistant, 2=both user, 3=both assistant,
        // 4=durable-only compaction, 5=durable-only shell
        let choice = rng.range(6);
        match choice {
            0 | 1 => {
                // V1-only: in message/part, NOT in session_message.
                let text = word(&mut rng);
                let is_user = choice == 0;
                let role = if is_user { "user" } else { "assistant" };
                rows.push(if is_user { Row::User(text.clone()) } else { Row::Assistant(text.clone()) });
                expected_order.push(text.clone());
                conn.execute(
                    "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                    rusqlite::params![mid, session_id, mt,
                        serde_json::json!({"role":role,"time":{"created":mt}}).to_string()],
                ).unwrap();
                conn.execute(
                    "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                    rusqlite::params![format!("p{}", i), mid, session_id, mt,
                        serde_json::json!({"type":"text","text":text}).to_string()],
                ).unwrap();
            }
            2 | 3 => {
                // Both: in message/part AND session_message with the same id.
                let text = word(&mut rng);
                let is_user = choice == 2;
                let role = if is_user { "user" } else { "assistant" };
                rows.push(if is_user { Row::User(text.clone()) } else { Row::Assistant(text.clone()) });
                expected_order.push(text.clone());
                // V2 row.
                let data = if is_user {
                    serde_json::json!({"time":{"created":mt},"text":text,"files":[],"agents":[]})
                } else {
                    serde_json::json!({"time":{"created":mt},"content":[{"type":"text","text":text}]})
                };
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                    rusqlite::params![mid, session_id, role, seq, mt, data.to_string()],
                ).unwrap();
                // V1 counterpart.
                conn.execute(
                    "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                    rusqlite::params![mid, session_id, mt,
                        serde_json::json!({"role":role,"time":{"created":mt}}).to_string()],
                ).unwrap();
                conn.execute(
                    "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                    rusqlite::params![format!("p{}", i), mid, session_id, mt,
                        serde_json::json!({"type":"text","text":text}).to_string()],
                ).unwrap();
            }
            4 => {
                // Compaction: durable-only (V2 only).
                let summary = word(&mut rng);
                rows.push(Row::Compaction(summary.clone()));
                expected_order.push(summary.clone());
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, 'compaction', ?3, ?4, ?4, ?5)",
                    rusqlite::params![mid, session_id, seq, mt,
                        serde_json::json!({"time":{"created":mt},"reason":"manual","summary":summary}).to_string()],
                ).unwrap();
            }
            _ => {
                // Shell: durable-only (V2 only).
                let call_id = format!("sh{}", i);
                let cmd = word(&mut rng);
                let output = word(&mut rng);
                rows.push(Row::Shell { call_id: call_id.clone(), command: cmd.clone(), output: output.clone() });
                expected_order.push(output.clone());
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, 'shell', ?3, ?4, ?4, ?5)",
                    rusqlite::params![mid, session_id, seq, mt,
                        serde_json::json!({"time":{"created":mt,"completed":mt+50},
                            "callID":call_id,"command":cmd,"output":output}).to_string()],
                ).unwrap();
            }
        }
    }
    drop(conn);

    // Read and verify causal order.
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, &root).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some(session_id))
        .ok_or_else(|| format!("seed={}: session not found", seed))?;

    // Extract text blocks in order.
    let texts: Vec<String> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::ToolResult { output, .. } => {
                if let serde_json::Value::String(s) = output {
                    Some(s.clone())
                } else {
                    None
                }
            }
            _ => None,
        }
    }).collect();

    // Every expected text must appear, in the same relative order.
    let mut pos = 0;
    for expected in &expected_order {
        let found = texts[pos..].iter().position(|t| t == expected);
        match found {
            Some(p) => pos += p + 1,
            None => {
                return Err(format!(
                    "seed={}: expected '{}' not found after position {} in {:?}",
                    seed, expected, pos, texts
                ));
            }
        }
    }

    Ok(())
}

#[test]
fn fuzz_kilo_interleaved_rows_keep_causal_order() {
    let start: u64 = std::env::var("FUZZ_START").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let end: u64 = std::env::var("FUZZ_END").ok().and_then(|s| s.parse().ok()).unwrap_or(100);
    let mut failures = Vec::new();
    for seed in start..end {
        if let Err(e) = run_one_seed(seed) {
            failures.push(e);
        }
    }
    if !failures.is_empty() {
        panic!("FAILURES ({}/{}):\n{}", failures.len(), end - start, failures.join("\n"));
    }
    eprintln!("OK: {} seeds passed", end - start);
}
