//! Archive level: a fork child whose parent copy is cut or gone reads without the inherited
//! history. While the child only grows, the archive keeps what is stored and takes the new
//! messages in after them, instead of refusing the child for ever. A reading that drops or
//! changes the child's own stored messages is still refused, and a shortened reading that adds
//! nothing still never replaces a longer one.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{normalized_message_id, ContentBlock, ImportBatch, Session};
use orrery_archive::{Agent, Archive, ImportOutcome, SearchFilter, SessionFilter};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

const PARENT: &str = "12345678-1234-4123-8123-123456789abc";
const FORK: &str = "12345678-1234-4123-8123-123456789def";
const FORK2: &str = "12345678-1234-4123-8123-123456789fed";

fn at(ordinal: u64) -> String {
    format!("2026-12-01T12:{:02}:{:02}.000Z", (ordinal / 60) % 60, ordinal % 60)
}

fn header(id: &str, ordinal: u64, parent: Option<&str>, hb: Option<(String, u64, usize)>) -> String {
    let mut payload = json!({
        "id": id, "session_id": id, "timestamp": at(ordinal),
        "cwd": "/work", "originator": "codex_cli_rs", "cli_version": "0.180.0",
        "source": "cli", "model_provider": "openai", "history_mode": "paginated"
    });
    if let Some(p) = parent {
        payload["forked_from_id"] = json!(p);
    }
    if let Some((tid, end, off)) = hb {
        payload["history_base"] =
            json!({"thread_id": tid, "end_ordinal_exclusive": end, "end_byte_offset": off});
    }
    json!({"timestamp": at(ordinal), "ordinal": ordinal, "type": "session_meta", "payload": payload})
        .to_string()
}

fn said(id: &str, ordinal: u64, text: &str) -> String {
    json!({
        "timestamp": at(ordinal), "ordinal": ordinal, "type": "event_msg",
        "payload": {"type": "item_completed", "thread_id": id, "turn_id": "t",
            "item": {"type": "UserMessage", "id": format!("m{ordinal}"),
                "content": [{"type": "text", "text": text, "text_elements": []}]}}
    })
    .to_string()
}

fn used(ordinal: u64, input: u64) -> String {
    json!({
        "timestamp": at(ordinal), "ordinal": ordinal, "type": "event_msg",
        "payload": {"type": "token_count", "info": {"total_token_usage":
            {"input_tokens": input, "cached_input_tokens": 0, "output_tokens": input / 10,
             "reasoning_output_tokens": 0, "total_tokens": input + input / 10}}}
    })
    .to_string()
}

fn log(lines: &[String]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn rollout_name(id: &str) -> String {
    format!("rollout-2026-12-01T12-00-00-{id}.jsonl")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentState {
    Readable,
    Cut,
    Missing,
}

/// A parent rollout and a fork child on disk. The child's frozen boundary is the whole parent
/// file as it was at fork time; records appended to the parent later lie beyond it.
struct ForkFiles {
    _temp: tempfile::TempDir,
    root: PathBuf,
    adapter: &'static str,
    dir: PathBuf,
    parent_path: PathBuf,
    child_path: PathBuf,
    parent_prefix: Vec<String>,
    parent_extra: Vec<String>,
    parent_state: ParentState,
    child_header: String,
    child_records: Vec<String>,
    ordinal: u64,
    tokens: u64,
}

impl ForkFiles {
    fn new(adapter: &'static str, parent_texts: &[&str]) -> Self {
        let temp = tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let dir = match adapter {
            "open-interpreter" => root.join(".openinterpreter/sessions/2026/12/01"),
            _ => root.join("sessions/2026/12/01"),
        };
        fs::create_dir_all(&dir).unwrap();
        let mut ordinal = 0u64;
        let mut tokens = 0u64;
        let mut parent_prefix = vec![header(PARENT, ordinal, None, None)];
        ordinal += 1;
        for text in parent_texts {
            parent_prefix.push(said(PARENT, ordinal, text));
            ordinal += 1;
            tokens += 100;
            parent_prefix.push(used(ordinal, tokens));
            ordinal += 1;
        }
        let boundary_end = parent_prefix.len() as u64;
        let boundary_offset = log(&parent_prefix).len();
        let child_header = header(
            FORK,
            boundary_end,
            Some(PARENT),
            Some((PARENT.to_string(), boundary_end, boundary_offset)),
        );
        // Child records take the ordinals after the header, as Codex writes them.
        ordinal = boundary_end + 1;
        let parent_path = dir.join(rollout_name(PARENT));
        let child_path = dir.join(rollout_name(FORK));
        let mut f = Self {
            _temp: temp,
            root,
            adapter,
            dir,
            parent_path,
            child_path,
            parent_prefix,
            parent_extra: Vec::new(),
            parent_state: ParentState::Readable,
            child_header,
            child_records: Vec::new(),
            ordinal,
            tokens,
        };
        f.write_parent();
        f.write_child();
        f
    }

    fn write_parent(&self) {
        match self.parent_state {
            ParentState::Readable => {
                let mut lines = self.parent_prefix.clone();
                lines.extend(self.parent_extra.iter().cloned());
                fs::write(&self.parent_path, log(&lines)).unwrap();
            }
            ParentState::Cut => {
                fs::write(&self.parent_path, log(&self.parent_prefix[..1])).unwrap();
            }
            ParentState::Missing => {
                let _ = fs::remove_file(&self.parent_path);
            }
        }
    }

    fn write_child(&self) {
        let mut lines = vec![self.child_header.clone()];
        lines.extend(self.child_records.iter().cloned());
        fs::write(&self.child_path, log(&lines)).unwrap();
    }

    fn set_parent(&mut self, state: ParentState) {
        self.parent_state = state;
        self.write_parent();
    }

    /// Appends one own message and one usage record to the child file.
    fn grow(&mut self, text: &str) {
        self.child_records.push(said(FORK, self.ordinal, text));
        self.ordinal += 1;
        self.tokens += 100;
        self.child_records.push(used(self.ordinal, self.tokens));
        self.ordinal += 1;
        self.write_child();
    }

    /// Appends a record to the parent beyond the frozen boundary.
    fn add_parent_extra(&mut self, text: &str) {
        self.parent_extra.push(said(PARENT, self.ordinal, text));
        self.ordinal += 1;
        if self.parent_state == ParentState::Readable {
            self.write_parent();
        }
    }
}

fn make_archive(adapter: &str) -> Archive {
    let a = Archive::in_memory().unwrap();
    register(&a, adapter);
    a
}

fn register(archive: &Archive, adapter: &str) {
    archive
        .register_agent(&Agent {
            id: adapter.into(),
            name: adapter.into(),
            vendor: "Synthetic".into(),
            family: "other".into(),
            kind: "cli".into(),
        })
        .unwrap();
}

/// Reads every batch of the folder and stamps it the way the app importer stamps a scan: an
/// unchanged file replays at its accepted generation and revision, a shorter or replaced file
/// starts the next generation, and a grown file advances the revision inside its generation.
/// Message ids and session provenance follow the batch generation, as the importer aligns them.
fn scan(archive: &Archive, root: &Path, adapter: &str) -> Vec<ImportBatch> {
    let def = get_builtin_adapter(adapter).unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        let key = b.source.key();
        if let Some(old) = archive.source_checkpoint(&key).unwrap() {
            let p = &mut b.source;
            let unchanged = p.adapter_version == old.adapter_version
                && p.checkpoint.offset == old.checkpoint.offset
                && p.checkpoint.records == old.checkpoint.records
                && p.checkpoint.digest == old.checkpoint.digest
                && p.file_identity == old.file_identity;
            if unchanged {
                p.generation = old.generation;
                p.checkpoint.revision = old.checkpoint.revision;
            } else if p.checkpoint.offset < old.checkpoint.offset
                || p.checkpoint.records < old.checkpoint.records
                || p.file_identity != old.file_identity
            {
                p.generation = old.generation + 1;
                p.checkpoint.revision = 1;
            } else {
                p.generation = old.generation;
                p.checkpoint.revision = old.checkpoint.revision + 1;
            }
        }
        for s in &mut b.sessions {
            s.session.provenance = b.source.clone();
            for m in &mut s.messages {
                m.id = normalized_message_id(
                    &s.session.id,
                    m.native_id.as_deref(),
                    &key,
                    b.source.generation,
                    m.seq,
                );
            }
        }
    }
    batches
}

fn run_scan(archive: &Archive, root: &Path, adapter: &str) -> Vec<(ImportBatch, ImportOutcome)> {
    scan(archive, root, adapter)
        .into_iter()
        .map(|b| {
            let outcome = archive.import_batch(&b).unwrap();
            (b, outcome)
        })
        .collect()
}

fn outcome_for<'a>(pairs: &'a [(ImportBatch, ImportOutcome)], native: &str) -> &'a ImportOutcome {
    &pairs
        .iter()
        .find(|(b, _)| b.sessions.iter().any(|s| s.session.native_id.as_deref() == Some(native)))
        .unwrap_or_else(|| panic!("no batch for {native}"))
        .1
}

fn session(archive: &Archive, native: &str) -> Session {
    archive
        .sessions_query(&SessionFilter::default())
        .unwrap()
        .items
        .into_iter()
        .find(|s| s.native_id.as_deref() == Some(native))
        .unwrap_or_else(|| panic!("no session {native}"))
}

/// The stored conversation of a session, in display order, as its text blocks.
fn texts(archive: &Archive, native: &str) -> Vec<String> {
    let s = session(archive, native);
    archive
        .session_messages(&s.id)
        .unwrap()
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn parent_cut_child_grows_once() {
    let mut f = ForkFiles::new("codex-cli", &["Shared", "parent two"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "parent two", "Only fork"]);

    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    let outcome = outcome_for(&pairs, FORK);
    assert!(outcome.applied, "the grown child must be taken in: {outcome:?}");
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "parent two", "Only fork", "Fork continues"]
    );
    let s = session(&archive, FORK);
    assert_eq!(archive.session_message_count(&s.id).unwrap(), 4);
    assert_eq!(
        archive.search("Fork continues", &SearchFilter::default()).unwrap().len(),
        1,
        "the new words are searchable"
    );
    assert_eq!(s.usage.input_tokens, Some(400), "tokens count the whole conversation");
}

#[test]
fn parent_cut_child_grows_twice_and_ten_times() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    f.set_parent(ParentState::Cut);
    let mut expected = vec!["Shared".to_string(), "Only fork".to_string()];
    for i in 0..10 {
        let text = format!("growth {i}");
        f.grow(&text);
        expected.push(text);
        let pairs = run_scan(&archive, &f.root, f.adapter);
        assert!(outcome_for(&pairs, FORK).applied, "growth {i} must be taken in");
        assert_eq!(texts(&archive, FORK), expected, "after growth {i}");
    }
    let s = session(&archive, FORK);
    assert_eq!(archive.session_message_count(&s.id).unwrap(), 12);
}

#[test]
fn parent_returns_full_reading_without_second_copy() {
    let mut f = ForkFiles::new("codex-cli", &["Shared", "parent two"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    run_scan(&archive, &f.root, f.adapter);
    f.grow("And more");
    run_scan(&archive, &f.root, f.adapter);
    let grown = vec!["Shared", "parent two", "Only fork", "Fork continues", "And more"];
    assert_eq!(texts(&archive, FORK), grown);

    // The parent comes back: the full reading fits and replaces what is stored, once.
    f.set_parent(ParentState::Readable);
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(texts(&archive, FORK), grown);
    let s = session(&archive, FORK);
    assert_eq!(archive.session_message_count(&s.id).unwrap(), 5);

    // The parent grew beyond the frozen boundary; those records are not the child's.
    f.add_parent_extra("parent later");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), grown);
    assert_eq!(archive.session_message_count(&session(&archive, FORK).id).unwrap(), 5);

    // An unchanged scan changes nothing.
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), grown);
}

#[test]
fn parent_missing_child_grows() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    f.set_parent(ParentState::Missing);
    f.grow("Fork continues");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(
        outcome_for(&pairs, FORK).applied,
        "the grown child of a missing parent must still be taken in"
    );
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);
    f.grow("And more");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "Only fork", "Fork continues", "And more"]
    );
}

#[test]
fn child_without_own_messages_at_first_reading() {
    let mut f = ForkFiles::new("codex-cli", &["Shared", "parent two"]);
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "parent two"]);

    f.set_parent(ParentState::Cut);
    f.grow("First own");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "parent two", "First own"]);
    f.grow("Second own");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "parent two", "First own", "Second own"]
    );
}

#[test]
fn two_forks_of_one_parent_grow_independently() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let boundary_end = f.parent_prefix.len() as u64;
    let boundary_offset = log(&f.parent_prefix).len();
    let child2_path = f.dir.join(rollout_name(FORK2));
    let mut child2_records = vec![said(FORK2, boundary_end + 1, "Second fork")];
    let write2 = |records: &[String]| {
        let mut lines = vec![header(
            FORK2,
            boundary_end,
            Some(PARENT),
            Some((PARENT.to_string(), boundary_end, boundary_offset)),
        )];
        lines.extend(records.iter().cloned());
        fs::write(&child2_path, log(&lines)).unwrap();
    };
    write2(&child2_records);
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);
    assert_eq!(texts(&archive, FORK2), vec!["Shared", "Second fork"]);

    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    child2_records.push(said(FORK2, boundary_end + 2, "Second grows"));
    write2(&child2_records);
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert!(outcome_for(&pairs, FORK2).applied);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);
    assert_eq!(texts(&archive, FORK2), vec!["Shared", "Second fork", "Second grows"]);
    // The parent session itself keeps what it had.
    assert_eq!(texts(&archive, PARENT), vec!["Shared"]);
}

#[test]
fn same_words_twice_in_the_child_stay_two_messages() {
    let mut f = ForkFiles::new("codex-cli", &["hello"]);
    f.grow("hello");
    f.grow("hello");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["hello", "hello", "hello"]);

    f.set_parent(ParentState::Cut);
    f.grow("hello");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(texts(&archive, FORK), vec!["hello", "hello", "hello", "hello"]);
    assert_eq!(archive.session_message_count(&session(&archive, FORK).id).unwrap(), 4);

    // The parent comes back: still exactly one copy of each message.
    f.set_parent(ParentState::Readable);
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["hello", "hello", "hello", "hello"]);
    assert_eq!(archive.session_message_count(&session(&archive, FORK).id).unwrap(), 4);
}

#[test]
fn restart_between_the_steps() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let db = tempdir().unwrap();
    let dbpath = db.path().join("archive.db");
    let archive = Archive::open(&dbpath).unwrap();
    register(&archive, "codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    drop(archive);

    let archive = Archive::open(&dbpath).unwrap();
    register(&archive, "codex-cli");
    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    run_scan(&archive, &f.root, f.adapter);
    drop(archive);

    let archive = Archive::open(&dbpath).unwrap();
    register(&archive, "codex-cli");
    f.grow("And more");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "Only fork", "Fork continues", "And more"]
    );
}

#[test]
fn changed_own_messages_are_refused_and_nothing_is_overwritten() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    let own_ordinal = f.ordinal;
    f.child_records.push(said(FORK, own_ordinal, "Only fork"));
    f.ordinal += 1;
    f.write_child();
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);

    f.set_parent(ParentState::Cut);
    // The same record now says something else, and a new message is appended.
    f.child_records[0] = said(FORK, own_ordinal, "Changed words");
    f.grow("New message");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    let outcome = outcome_for(&pairs, FORK);
    assert!(!outcome.applied, "a changed own history must be refused: {outcome:?}");
    assert_eq!(outcome.reason.as_deref(), Some("fork_own_messages_changed"));
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "Only fork"],
        "nothing stored is overwritten"
    );
}

#[test]
fn archive_written_by_the_old_reader_line_takes_the_growth() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    // The first scan is stored as the released 0.1.8 reader line wrote it.
    for mut b in scan(&archive, &f.root, f.adapter) {
        b.source.adapter_version = "1.1.0".into();
        for s in &mut b.sessions {
            s.session.provenance.adapter_version = "1.1.0".into();
        }
        archive.import_batch(&b).unwrap();
    }
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);

    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(
        outcome_for(&pairs, FORK).applied,
        "an archive the old reader filled takes the growth too"
    );
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);
}

/// An older version can have stored other words for the same messages. When a newer one reads the
/// whole fork again, its reading replaces the old one. It is not put behind it.
#[test]
fn a_newer_reader_with_other_words_does_not_double_a_fork_without_own_messages() {
    let mut f = ForkFiles::new("codex-cli", &["Shared", "parent two"]);
    let archive = make_archive("codex-cli");
    store_as_old_reader(&archive, &f);
    assert_eq!(texts(&archive, FORK), vec!["old Shared", "old parent two"]);

    f.grow("First own");
    // The child is read before its parent, whose stored messages still have the old words.
    let child: Vec<_> = scan(&archive, &f.root, f.adapter)
        .into_iter()
        .filter(|b| b.sessions.iter().any(|s| s.session.native_id.as_deref() == Some(FORK)))
        .collect();
    assert_eq!(child.len(), 1);
    assert!(archive.import_batch(&child[0]).unwrap().applied);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "parent two", "First own"]);
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "parent two", "First own"]);
}

/// Stores what a scan reads as an older reader with other words wrote it.
fn store_as_old_reader(archive: &Archive, f: &ForkFiles) {
    for mut b in scan(archive, &f.root, f.adapter) {
        b.source.adapter_version = "1.1.0".into();
        for s in &mut b.sessions {
            s.session.provenance.adapter_version = "1.1.0".into();
            for block in s.messages.iter_mut().flat_map(|m| &mut m.blocks) {
                if let ContentBlock::Text { text } = block {
                    *text = format!("old {text}");
                }
            }
        }
        archive.import_batch(&b).unwrap();
    }
}

/// The child file gets longer than the first whole reading, but says nothing new.
#[test]
fn a_child_that_only_counts_tokens_keeps_the_messages_of_a_missing_parent() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    f.set_parent(ParentState::Missing);
    for _ in 0..20 {
        f.tokens += 100;
        f.child_records.push(used(f.ordinal, f.tokens));
        f.ordinal += 1;
        f.write_child();
        run_scan(&archive, &f.root, f.adapter);
        assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);
    }
    f.grow("Fork continues");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);
}

#[test]
fn a_copy_that_is_gone_does_not_stop_the_growing_child() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    run_scan(&archive, &f.root, f.adapter);
    // Codex puts the finished chat away in compressed form, and takes it out again to go on with it.
    let away = f.root.join("archived_sessions");
    fs::create_dir_all(&away).unwrap();
    let packed = away.join(format!("{}.zst", rollout_name(FORK)));
    fs::write(&packed, zstd::stream::encode_all(&fs::read(&f.child_path).unwrap()[..], 0).unwrap()).unwrap();
    fs::remove_file(&f.child_path).unwrap();
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);
    fs::remove_file(&packed).unwrap();
    f.write_child();
    run_scan(&archive, &f.root, f.adapter);
    for state in [ParentState::Cut, ParentState::Missing] {
        f.set_parent(state);
        f.grow("Fork continues");
        run_scan(&archive, &f.root, f.adapter);
    }
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues", "Fork continues"]);
}

/// The first version of the chat that comes in is the compressed one. Then the user goes on with it.
#[test]
fn a_compressed_child_grows_as_a_plain_file() {
    for state in [ParentState::Readable, ParentState::Cut, ParentState::Missing] {
        let mut f = ForkFiles::new("codex-cli", &["Shared"]);
        f.grow("Only fork");
        let archive = make_archive("codex-cli");
        let packed = f.dir.join(format!("{}.zst", rollout_name(FORK)));
        fs::write(&packed, zstd::stream::encode_all(&fs::read(&f.child_path).unwrap()[..], 0).unwrap()).unwrap();
        fs::remove_file(&f.child_path).unwrap();
        run_scan(&archive, &f.root, f.adapter);
        assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);
        fs::remove_file(&packed).unwrap();
        f.set_parent(state);
        // Unpacked, but nothing said yet.
        f.write_child();
        run_scan(&archive, &f.root, f.adapter);
        let mut expected = vec!["Shared", "Only fork"];
        assert_eq!(texts(&archive, FORK), expected);
        for text in ["Fork continues", "And more"] {
            f.grow(text);
            run_scan(&archive, &f.root, f.adapter);
            expected.push(text);
            assert_eq!(texts(&archive, FORK), expected);
        }
        f.set_parent(ParentState::Readable);
        run_scan(&archive, &f.root, f.adapter);
        assert_eq!(texts(&archive, FORK), expected);
    }
}

#[test]
fn a_parent_that_never_came_in_does_not_stop_the_growing_child() {
    for own in [&["Only fork"][..], &[]] {
        let mut f = ForkFiles::new("codex-cli", &["Shared", "parent two"]);
        for &text in own {
            f.grow(text);
        }
        let archive = make_archive("codex-cli");
        for b in scan(&archive, &f.root, f.adapter) {
            if b.sessions.iter().any(|s| s.session.native_id.as_deref() == Some(FORK)) {
                archive.import_batch(&b).unwrap();
            }
        }
        let mut expected = vec!["Shared", "parent two"];
        expected.extend(own);
        assert_eq!(texts(&archive, FORK), expected);
        f.set_parent(ParentState::Missing);
        for text in ["Fork continues", "And more"] {
            f.grow(text);
            run_scan(&archive, &f.root, f.adapter);
            expected.push(text);
            assert_eq!(texts(&archive, FORK), expected);
        }
    }
}

/// The parent of the parent is gone. The reading still starts with what the parent said.
#[test]
fn a_fork_of_a_fork_grows_without_the_first_chat() {
    for own in [&["Only grandchild"][..], &[]] {
        let mut f = ForkFiles::new("codex-cli", &["Shared"]);
        f.grow("Only fork");
        let child = fs::read(&f.child_path).unwrap();
        let end = f.ordinal;
        let path = f.dir.join(rollout_name(FORK2));
        let mut lines = vec![header(FORK2, end, Some(FORK), Some((FORK.into(), end, child.len())))];
        let mut ordinal = end + 1;
        let mut say = |text: &str| {
            lines.push(said(FORK2, ordinal, text));
            ordinal += 1;
            fs::write(&path, log(&lines)).unwrap();
        };
        let mut expected = vec!["Shared", "Only fork"];
        say("First");
        expected.push("First");
        for &text in own {
            say(text);
            expected.push(text);
        }
        let archive = make_archive("codex-cli");
        run_scan(&archive, &f.root, f.adapter);
        assert_eq!(texts(&archive, FORK2), expected);
        f.set_parent(ParentState::Missing);
        for text in ["Goes on", "And on"] {
            say(text);
            run_scan(&archive, &f.root, f.adapter);
            expected.push(text);
            assert_eq!(texts(&archive, FORK2), expected);
        }
    }
}

#[test]
fn a_newer_reader_with_other_words_keeps_the_messages_of_a_missing_parent() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    store_as_old_reader(&archive, &f);
    assert_eq!(texts(&archive, FORK), vec!["old Shared", "old Only fork"]);
    f.set_parent(ParentState::Missing);
    f.grow("Fork continues");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["old Shared", "Only fork", "Fork continues"]);
}

/// Up to 0.1.8 no inherited message was stored, so there is none to keep.
#[test]
fn a_newer_reader_replaces_a_fork_that_was_never_read_whole() {
    let mut f = ForkFiles::new("codex-cli", &["Shared"]);
    f.set_parent(ParentState::Missing);
    f.grow("Only fork");
    let archive = make_archive("codex-cli");
    store_as_old_reader(&archive, &f);
    assert_eq!(texts(&archive, FORK), vec!["old Only fork"]);
    f.grow("Fork continues");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Only fork", "Fork continues"]);
    f.set_parent(ParentState::Readable);
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);
}

#[test]
fn open_interpreter_fork_grows_the_same_way() {
    let mut f = ForkFiles::new("open-interpreter", &["Shared"]);
    f.grow("Only fork");
    let archive = make_archive("open-interpreter");
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork"]);

    f.set_parent(ParentState::Cut);
    f.grow("Fork continues");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(texts(&archive, FORK), vec!["Shared", "Only fork", "Fork continues"]);

    f.set_parent(ParentState::Missing);
    f.grow("And more");
    let pairs = run_scan(&archive, &f.root, f.adapter);
    assert!(outcome_for(&pairs, FORK).applied);
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "Only fork", "Fork continues", "And more"]
    );

    f.set_parent(ParentState::Readable);
    run_scan(&archive, &f.root, f.adapter);
    assert_eq!(
        texts(&archive, FORK),
        vec!["Shared", "Only fork", "Fork continues", "And more"]
    );
    assert_eq!(archive.session_message_count(&session(&archive, FORK).id).unwrap(), 4);
}

/// A small deterministic generator, so every history can be replayed by its seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E3779B97F4A7C15)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
    fn chance(&mut self, n: u64, d: u64) -> bool {
        self.range(1, d) <= n
    }
}

/// The independent model: the conversation is the frozen inherited prefix, once a full reading
/// has been accepted, plus every own message the child has written, in the order they were
/// written. A readable parent means the full reading is accepted from that scan on.
#[test]
fn growing_fork_matches_an_independent_model() {
    const HISTORIES: u64 = 2000;
    const WORDS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
    for seed in 0..HISTORIES {
        let mut rng = Rng::new(seed);
        let db = tempdir().unwrap();
        let dbpath = db.path().join("archive.db");
        let mut archive = Archive::open(&dbpath).unwrap();
        register(&archive, "codex-cli");

        let parent_count = rng.range(1, 3);
        let parent_texts: Vec<String> =
            (0..parent_count).map(|_| WORDS[rng.range(0, 3) as usize].to_string()).collect();
        let refs: Vec<&str> = parent_texts.iter().map(|s| s.as_str()).collect();
        let mut f = ForkFiles::new("codex-cli", &refs);
        // Sometimes the parent is gone before the child is ever read whole.
        let mut parent_state = if rng.chance(1, 4) {
            ParentState::Missing
        } else {
            ParentState::Readable
        };
        f.set_parent(parent_state);

        let scans = rng.range(3, 7);
        let mut own: Vec<String> = Vec::new();
        let mut prefix_accepted = parent_state == ParentState::Readable;
        let mut last_tokens: Option<u64> = None;
        for step in 0..scans {
            if step > 0 {
                match rng.range(0, 5) {
                    0 => parent_state = ParentState::Cut,
                    1 => parent_state = ParentState::Missing,
                    2 => parent_state = ParentState::Readable,
                    _ => {}
                }
                f.set_parent(parent_state);
                if parent_state == ParentState::Readable && rng.chance(1, 3) {
                    f.add_parent_extra("parent later");
                }
            }
            for _ in 0..rng.range(0, 2) {
                let text = WORDS[rng.range(0, 3) as usize].to_string();
                f.grow(&text);
                own.push(text);
            }
            if step > 0 && rng.chance(1, 4) {
                drop(archive);
                archive = Archive::open(&dbpath).unwrap();
                register(&archive, "codex-cli");
            }
            let batches = scan(&archive, &f.root, f.adapter);
            for b in &batches {
                // A refused or failed batch must leave the display untouched; the equality
                // below checks that. An error is only acceptable where nothing grew.
                let _ = archive.import_batch(b);
            }
            if parent_state == ParentState::Readable {
                prefix_accepted = true;
            }
            let mut expected = own.clone();
            if prefix_accepted {
                let mut with_prefix = parent_texts.clone();
                with_prefix.extend(own.iter().cloned());
                expected = with_prefix;
            }
            assert_eq!(texts(&archive, FORK), expected, "seed {seed} step {step}");
            let s = session(&archive, FORK);
            assert_eq!(
                archive.session_message_count(&s.id).unwrap() as usize,
                expected.len(),
                "seed {seed} step {step} count"
            );
            if let (Some(now), Some(before)) = (s.usage.input_tokens, last_tokens) {
                assert!(now >= before, "seed {seed} step {step}: tokens fell {before} -> {now}");
            }
            last_tokens = s.usage.input_tokens;
        }
    }
}
