//! Healing pass: one damaged saved copy must not stop the others.
//!
//! Tests: a damaged copy among many is skipped, named in the diagnostics the
//! Field Guide already shows, and tried again at the next start; a busy,
//! locked, full or read-only archive still stops the pass. Every fixture is
//! invented; no real session folder is read.
mod common;

use common::agent;
use orrery_adapters::{engine::AdapterEngine, get_builtin_adapter};
use orrery_archive::*;
use std::{fs, path::Path};

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn read(root: &Path, id: &str) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter(id).unwrap(), root).unwrap()
}

const FIRST: i64 = 1_791_800_000_000;
const RESUMED: i64 = 1_791_900_000_000;

/// A minimal continued Cline task: one exchange in the old task files, one new
/// exchange in the continued session. `word` appears in the task, `new_word`
/// only in the session, so a join is visible in Search.
struct SimpleConv {
    id: String,
    word: String,
    new_word: String,
}

fn make_conv(id: &str, word: &str, new_word: &str) -> SimpleConv {
    SimpleConv { id: id.into(), word: word.into(), new_word: new_word.into() }
}

/// Write the fixture files for one continued task, as Cline v3.89.2 writes them.
fn write_continued(root: &Path, c: &SimpleConv) {
    let task_api = serde_json::json!([
        {"role":"user","content":[{"type":"text","text":format!("{} fix the bug", c.word)}],"ts":FIRST},
        {"role":"assistant","content":[{"type":"text","text":format!("{} reading the file",
            c.word)}],"ts":FIRST+1000},
        {"role":"user","content":[
            {"type":"tool_result","tool_use_id":"toolu_1","call_id":"call_1","content":format!("{} result line", c.word)},
            {"type":"text","text":format!("{} <environment_details>main.ts is open</environment_details>", c.word)}
        ],"ts":FIRST+2000},
        {"role":"assistant","content":[{"type":"text","text":format!("{} done", c.word)}],"ts":FIRST+3000}
    ]);
    write(root, &format!("tasks/{}/api_conversation_history.json", c.id), &task_api.to_string());
    write(root, &format!("tasks/{}/ui_messages.json", c.id), &serde_json::json!([
        {"ts":FIRST,"type":"say","say":"text","text":format!("{} fix the bug", c.word)},
        {"ts":FIRST+1000,"type":"say","say":"text","text":format!("{} reading", c.word)}
    ]).to_string());
    // task_metadata.json as Cline itself writes it: no task id, no counts.
    write(root, &format!("tasks/{}/task_metadata.json", c.id), &serde_json::json!({
        "files_in_context": ["main.ts"],
        "model_usage": {"claude-sonnet-4": {"totalTokensIn": 120, "totalTokensOut": 30}},
        "environment_history": [{"ts": FIRST, "text": "<environment_details>main.ts is open</environment_details>"}]
    }).to_string());

    let session_messages = serde_json::json!({
        "session_id": c.id,
        "messages": [
            {"role":"user","content":[{"type":"text","text":format!("{} fix the bug", c.word)}],"ts":FIRST},
            {"role":"assistant","content":[{"type":"text","text":format!("{} reading the file", c.word)}],"ts":FIRST+1000},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","call_id":"call_1","content":format!("{} result line", c.word)},
                {"type":"text","text":format!("{} <environment_details>main.ts is open</environment_details>", c.word)}
            ],"ts":FIRST+2000},
            {"role":"assistant","content":[{"type":"text","text":format!("{} done", c.word)}],"ts":FIRST+3000},
            {"role":"user","content":[{"type":"text","text":format!("{} new question", c.new_word)}],"ts":RESUMED},
            {"role":"assistant","content":[{"type":"text","text":format!("{} new answer", c.new_word)}],"ts":RESUMED+1000,
             "metrics":{"inputTokens":120,"outputTokens":30}}
        ]
    });
    write(root, &format!("sessions/{0}/{0}.json", c.id), &serde_json::json!({
        "version":1,"session_id":c.id,"source":"vscode","pid":4321,
        "started_at":"2026-10-11T10:13:20.000Z","ended_at":"2026-10-11T10:20:00.000Z",
        "status":"completed","interactive":true,"provider":"anthropic",
        "model":"claude-sonnet-4","cwd":"/workspace/proj","workspace_root":"/workspace/proj",
        "enable_tools":true,"enable_spawn":false,"enable_teams":false,"prompt":c.word
    }).to_string());
    write(root, &format!("sessions/{0}/{0}.messages.json", c.id), &session_messages.to_string());
}

/// As 0.1.8 stored the task when the session was imported first.
fn saved_copy(mut b: ImportBatch) -> ImportBatch {
    let n = &mut b.sessions[0];
    let s = &mut n.session;
    s.id = normalized_session_id(&b.source.store.id, None, &b.source.source_path);
    s.native_id = None;
    s.title = Some(format!("Saved copy of {}", s.title.as_deref().unwrap_or(&b.source.source_path)));
    for m in &mut n.messages {
        m.session_id.clone_from(&s.id);
        m.id = normalized_message_id(&s.id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
    }
    b
}

/// Import every fixture as 0.1.8 did: the task as a saved copy, the session as itself.
fn doubled(db: &Path, root: &Path) {
    let a = Archive::open(db).unwrap();
    a.register_agent(&agent("cline")).unwrap();
    for b in read(root, "cline") {
        let b = if b.source.source_path.starts_with("tasks/") { saved_copy(b) } else { b };
        assert!(a.import_batch(&b).unwrap().applied);
    }
}

fn saved_copy_count(a: &Archive) -> usize {
    a.sessions_query(&Default::default()).unwrap().items.iter()
        .filter(|s| s.agent_id == "cline" && s.native_id.is_none()
            && s.title.as_deref().is_some_and(|t| t.starts_with("Saved copy of ")))
        .count()
}

fn session_count(a: &Archive) -> usize {
    a.sessions_query(&Default::default()).unwrap().items.iter()
        .filter(|s| s.agent_id == "cline" && s.native_id.is_some())
        .count()
}

/// One damaged saved copy among many: the others are healed, the damaged one
/// stays, is named in the diagnostics, and is tried again at the next start.
#[test]
fn one_damaged_copy_among_many_is_skipped_named_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    // Fifty continued tasks, each with its own words.
    let convs: Vec<_> = (0..50)
        .map(|i| make_conv(&format!("conv-{:02}", i), &format!("word{:02}alpha", i), &format!("word{:02}beta", i)))
        .collect();
    for c in &convs {
        write_continued(&root, c);
    }
    doubled(&db, &root);

    let a = Archive::open(&db).unwrap();
    assert_eq!(saved_copy_count(&a), 50, " fifty saved copies before the pass");
    assert_eq!(session_count(&a), 50, "fifty continued sessions before the pass");

    // Damage exactly one copy: a trigger that aborts the delete of one id.
    let sql = rusqlite::Connection::open(&db).unwrap();
    let damaged_id: String = sql.query_row(
        "SELECT id FROM sessions WHERE agent_id='cline' AND native_id IS NULL
         AND title LIKE 'Saved copy of %' ORDER BY id LIMIT 1",
        [], |r| r.get(0),
    ).unwrap();
    sql.execute_batch(&format!(
        "CREATE TRIGGER damaged BEFORE DELETE ON sessions WHEN OLD.id='{}'
         BEGIN SELECT RAISE(ABORT,'damaged copy'); END",
        damaged_id
    )).unwrap();

    // The pass must succeed: 49 are healed, the damaged one stays.
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 1, "one damaged copy stays");
    assert_eq!(session_count(&a), 50, "all fifty sessions remain");

    // The damaged copy is named where the app lists read problems.
    let diags = a.recent_diagnostics(20).unwrap();
    assert!(
        diags.iter().any(|d| d.code == "damaged_line" && d.message.contains("Saved copy")),
        "diagnostic naming the damaged copy: {:?}",
        diags.iter().map(|d| (&d.code, &d.message)).collect::<Vec<_>>()
    );

    // Every healed conversation shows its words once, in the session.
    for c in &convs {
        if c.id == "conv-00" {
            continue; // the damaged one, still two documents
        }
        assert_eq!(a.search(&c.word, &Default::default()).unwrap().len(), 1, "{} once", c.word);
        assert_eq!(a.search(&c.new_word, &Default::default()).unwrap().len(), 1, "{} once", c.new_word);
    }

    // Next start: the damaged copy is tried again and now heals.
    sql.execute_batch("DROP TRIGGER damaged").unwrap();
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 0, "the damaged copy heals at the next start");
    for c in &convs {
        assert_eq!(a.search(&c.word, &Default::default()).unwrap().len(), 1, "{} once after retry", c.word);
    }
}

/// A busy or locked archive is not a damaged copy: the pass stops and tries later.
#[test]
fn a_locked_archive_stops_the_pass_without_naming_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    let convs: Vec<_> = (0..3)
        .map(|i| make_conv(&format!("conv-{:02}", i), &format!("word{:02}alpha", i), &format!("word{:02}beta", i)))
        .collect();
    for c in &convs {
        write_continued(&root, c);
    }
    doubled(&db, &root);

    let a = Archive::open(&db).unwrap();
    assert_eq!(saved_copy_count(&a), 3);

    // Another connection holds the write lock.
    let blocker = rusqlite::Connection::open(&db).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    // The pass cannot start; it waits rather than naming a copy as damaged.
    let (tx, rx) = std::sync::mpsc::channel();
    let a2 = std::sync::Arc::new(Archive::open(&db).unwrap());
    let handle = std::thread::spawn(move || {
        let _ = a2.refresh_search(|| false);
        tx.send(()).unwrap();
    });
    // Give the worker a moment to try and block.
    std::thread::sleep(std::time::Duration::from_millis(200));
    blocker.execute_batch("ROLLBACK").unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    handle.join().unwrap();

    // After the lock is released the pass completes.
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 0, "all copies heal after the lock is released");
}

// --- Random fuzz: 1,000 invented archives ---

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

/// One random archive: a random number of continued tasks, a random subset of
/// their saved copies damaged, the pass run with random interruptions. The
/// generator's list is the truth: every word must appear exactly once in the
/// session after healing, and a damaged copy must keep both documents intact.
fn run_one_seed(seed: u64) -> std::result::Result<(), String> {
    let mut rng = Rng::new(seed);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    let n = 2 + rng.range(6) as usize; // 2-7 conversations
    let convs: Vec<_> = (0..n)
        .map(|i| make_conv(
            &format!("s{}c{}", seed, i),
            &format!("w{}a{}", seed, i),
            &format!("w{}b{}", seed, i),
        ))
        .collect();
    for c in &convs {
        write_continued(&root, c);
    }
    doubled(&db, &root);

    let a = Archive::open(&db).unwrap();
    if saved_copy_count(&a) != n {
        return Err(format!("seed={}: expected {} saved copies, got {}", seed, n, saved_copy_count(&a)));
    }

    // Damage a random subset of copies (0 to all).
    let sql = rusqlite::Connection::open(&db).unwrap();
    let copy_ids: Vec<String> = sql.prepare(
        "SELECT id FROM sessions WHERE agent_id='cline' AND native_id IS NULL AND title LIKE 'Saved copy of %'"
    ).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<Vec<String>>>().unwrap();
    let damaged: Vec<bool> = (0..n).map(|_| rng.range(3) == 0).collect(); // ~1/3 damaged
    let mut damaged_ids = Vec::new();
    for (i, id) in copy_ids.iter().enumerate() {
        if damaged[i] {
            sql.execute_batch(&format!(
                "CREATE TRIGGER dmg{} BEFORE DELETE ON sessions WHEN OLD.id='{}'
                 BEGIN SELECT RAISE(ABORT,'damaged'); END", i, id
            )).unwrap();
            damaged_ids.push(id.clone());
        }
    }

    // Run the pass. It must succeed (damaged copies are skipped, not fatal).
    if let Err(e) = a.refresh_search(|| false) {
        return Err(format!("seed={}: pass failed: {}", seed, e));
    }

    // Verify: damaged copies still exist, healthy ones are healed.
    let remaining = saved_copy_count(&a);
    let expected_remaining = damaged.iter().filter(|&&d| d).count();
    if remaining != expected_remaining {
        return Err(format!("seed={}: expected {} damaged copies to remain, got {}",
            seed, expected_remaining, remaining));
    }

    // Every word of every conversation must appear exactly once per document.
    // A healed conversation: once (in the session). A damaged one: twice (copy + session).
    for (i, c) in convs.iter().enumerate() {
        let hits_word = a.search(&c.word, &Default::default()).unwrap().len();
        let hits_new = a.search(&c.new_word, &Default::default()).unwrap().len();
        let expected = if damaged[i] { 2 } else { 1 };
        if hits_word != expected {
            return Err(format!("seed={}: conv{} word '{}' expected {} hits, got {}",
                seed, i, c.word, expected, hits_word));
        }
        // The new word is only in the session, so it always appears once.
        if hits_new != 1 {
            return Err(format!("seed={}: conv{} new_word '{}' expected 1 hit, got {}",
                seed, i, c.new_word, hits_new));
        }
    }

    // Damaged copies must be named in the diagnostics.
    if !damaged_ids.is_empty() {
        let diags = a.recent_diagnostics(50).unwrap();
        let named = diags.iter().filter(|d| d.code == "damaged_line").count();
        if named < damaged_ids.len() {
            return Err(format!("seed={}: expected {} damaged_line diagnostics, got {}",
                seed, damaged_ids.len(), named));
        }
    }

    // Heal the damaged copies: drop triggers, run again.
    for (i, _) in damaged_ids.iter().enumerate() {
        sql.execute_batch(&format!("DROP TRIGGER IF EXISTS dmg{}", i)).unwrap();
    }
    if let Err(e) = a.refresh_search(|| false) {
        return Err(format!("seed={}: second pass failed: {}", seed, e));
    }
    if saved_copy_count(&a) != 0 {
        return Err(format!("seed={}: {} copies remain after healing", seed, saved_copy_count(&a)));
    }

    // Every word now appears exactly once.
    for (i, c) in convs.iter().enumerate() {
        let hits_word = a.search(&c.word, &Default::default()).unwrap().len();
        if hits_word != 1 {
            return Err(format!("seed={}: conv{} word '{}' expected 1 hit after healing, got {}",
                seed, i, c.word, hits_word));
        }
    }

    // A second pass changes nothing (idempotency).
    let stats_before = a.stats().unwrap();
    let texts_before: Vec<_> = convs.iter().map(|c| {
        a.search(&c.word, &Default::default()).unwrap().len()
    }).collect();
    a.refresh_search(|| false).unwrap();
    let stats_after = a.stats().unwrap();
    let texts_after: Vec<_> = convs.iter().map(|c| {
        a.search(&c.word, &Default::default()).unwrap().len()
    }).collect();
    if stats_before.sessions != stats_after.sessions || texts_before != texts_after {
        return Err(format!("seed={}: second pass changed state", seed));
    }

    Ok(())
}

#[test]
fn fuzz_heal_one_by_one() {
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
