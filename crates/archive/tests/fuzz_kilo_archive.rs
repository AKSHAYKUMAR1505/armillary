//! Archive-level fuzz: Kilo sessions with interleaved compaction and shell rows,
//! imported step by step into a real Archive. Verifies causal order is kept,
//! no message is lost or doubled, and a second import changes nothing.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_archive::{Archive, Agent, SessionFilter};
use rusqlite::Connection;
use std::fs;
use tempfile::tempdir;

fn make_archive() -> Archive {
    let a = Archive::in_memory().unwrap();
    a.register_agent(&Agent {
        id: "kilo-code".into(),
        name: "kilo-code".into(),
        vendor: "Synthetic".into(),
        family: "other".into(),
        kind: "cli".into(),
    }).unwrap();
    a
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Rng(seed.max(1)) }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        self.0 = x; x
    }
    fn range(&mut self, n: u64) -> u64 { self.next() % n }
}

const WORDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "blue", "red", "green", "cerulean",
    "foo", "bar", "baz", "qux", "corge", "grault",
];

fn word(rng: &mut Rng, seed: u64, idx: usize) -> String {
    format!("w{:x}_{}_{}", seed, idx, WORDS[rng.range(WORDS.len() as u64) as usize])
}

fn import_all(archive: &Archive, root: &std::path::Path, revision: u64) {
    let def = get_builtin_adapter("kilo-code").unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        b.source.checkpoint.revision = revision;
        for s in &mut b.sessions {
            s.session.provenance.checkpoint.revision = revision;
        }
    }
    for b in &batches {
        archive.import_batch(b).unwrap();
    }
}

fn session_texts(archive: &Archive, native_id: &str) -> Vec<String> {
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    for s in &sessions {
        if s.native_id.as_deref() == Some(native_id) {
            let msgs = archive.session_messages(&s.id).unwrap();
            let mut texts = Vec::new();
            for m in &msgs {
                for b in &m.blocks {
                    match b {
                        armillary_model::ContentBlock::Text { text } => texts.push(text.clone()),
                        armillary_model::ContentBlock::ToolResult { output, .. } => {
                            if let serde_json::Value::String(v) = output {
                                texts.push(v.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            return texts;
        }
    }
    vec![]
}

fn run_one_seed(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let tmp = tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let db_path = root.join("kilo.db");

    let archive = make_archive();
    let session_id = "ses_fuzz";

    // Generate 3-10 rows at sequential seq positions. Each row is randomly:
    // - V1-only (in message/part, not in session_message)
    // - Both (in message/part AND session_message with the same id)
    // - Durable-only (in session_message, not in message/part)
    // Times are monotonically increasing so the expected order is insertion order.
    let num_rows = 3 + rng.range(8) as usize;
    let mut expected_order: Vec<String> = Vec::new();
    let base = 1796126400000i64;

    // Create the database with initial rows.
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

    conn.execute(
        "INSERT INTO session VALUES (?1, 'global', NULL, 'fuzz', '/work', 'Fuzz', '7.11.3', ?2, ?3, ?4, NULL, 100, 50)",
        rusqlite::params![
            session_id,
            serde_json::json!({"id":"test","providerID":"lab"}).to_string(),
            base, base + 100000,
        ],
    ).unwrap();

    // Import after each row is added, to test incremental imports.
    for i in 0..num_rows {
        let seq = i as i64 + 1;
        let mid = format!("m{}", i);
        let mt = base + i as i64 * 1000;
        let choice = rng.range(6);
        match choice {
            0 | 1 => {
                // V1-only: in message/part, NOT in session_message.
                let text = word(&mut rng, seed, i);
                let is_user = choice == 0;
                let role = if is_user { "user" } else { "assistant" };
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
                let text = word(&mut rng, seed, i);
                let is_user = choice == 2;
                let role = if is_user { "user" } else { "assistant" };
                expected_order.push(text.clone());
                let data = if is_user {
                    serde_json::json!({"time":{"created":mt},"text":text,"files":[],"agents":[]})
                } else {
                    serde_json::json!({"time":{"created":mt},"content":[{"type":"text","text":text}]})
                };
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                    rusqlite::params![mid, session_id, role, seq, mt, data.to_string()],
                ).unwrap();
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
                let summary = word(&mut rng, seed, i);
                expected_order.push(summary.clone());
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, 'compaction', ?3, ?4, ?4, ?5)",
                    rusqlite::params![mid, session_id, seq, mt,
                        serde_json::json!({"time":{"created":mt},"reason":"manual","summary":summary}).to_string()],
                ).unwrap();
            }
            _ => {
                let call_id = format!("sh{}", i);
                let cmd = word(&mut rng, seed, i * 1000);
                let output = word(&mut rng, seed, i);
                expected_order.push(output.clone());
                conn.execute(
                    "INSERT INTO session_message VALUES (?1, ?2, 'shell', ?3, ?4, ?4, ?5)",
                    rusqlite::params![mid, session_id, seq, mt,
                        serde_json::json!({"time":{"created":mt,"completed":mt+50},
                            "callID":call_id,"command":cmd,"output":output}).to_string()],
                ).unwrap();
            }
        }

        // Import after each row.
        import_all(&archive, &root, (i + 1) as u64);

        // Verify all words so far are present in order.
        let texts = session_texts(&archive, session_id);
        let mut pos = 0;
        for expected in &expected_order {
            let found = texts[pos..].iter().position(|t| t == expected);
            match found {
                Some(p) => pos += p + 1,
                None => {
                    return Err(format!(
                        "seed={}: after row {}: expected '{}' not found after position {} in {:?}",
                        seed, i, expected, pos, texts
                    ));
                }
            }
        }
    }
    drop(conn);

    // Second import must change nothing.
    let texts_before = session_texts(&archive, session_id);
    let sessions_before = archive.sessions_query(&SessionFilter::default()).unwrap().total;
    import_all(&archive, &root, 100);
    let texts_after = session_texts(&archive, session_id);
    let sessions_after = archive.sessions_query(&SessionFilter::default()).unwrap().total;
    if texts_before != texts_after {
        return Err(format!("seed={}: second import changed texts", seed));
    }
    if sessions_before != sessions_after {
        return Err(format!("seed={}: second import changed session count", seed));
    }

    // No word doubled in the session.
    let final_texts = session_texts(&archive, session_id);
    let mut sorted = final_texts.clone();
    sorted.sort();
    for w in &expected_order {
        let count = sorted.iter().filter(|x| *x == w).count();
        if count > 1 {
            return Err(format!("seed={}: word '{}' doubled ({} times)", seed, w, count));
        }
    }

    Ok(())
}

#[test]
fn fuzz_kilo_archive_interleaved_rows() {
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
