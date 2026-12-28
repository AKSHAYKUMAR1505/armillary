//! Archive level: a fork child read without its parent history (the frozen
//! boundary does not fit a readable parent copy) says so with a "fork_boundary"
//! diagnostic, and that shortened reading must never replace a longer reading
//! already stored for the same conversation.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ImportBatch, ImportDiagnostic};
use orrery_archive::{Archive, Agent, SessionFilter};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn make_archive() -> Archive {
    let a = Archive::in_memory().unwrap();
    a.register_agent(&Agent {
        id: "codex-cli".into(),
        name: "codex-cli".into(),
        vendor: "Synthetic".into(),
        family: "other".into(),
        kind: "cli".into(),
    })
    .unwrap();
    a
}

fn header(id: &str, ordinal: u64, parent: Option<&str>, hb: Option<(String, u64, usize)>) -> String {
    let mut payload = json!({
        "id": id, "session_id": id, "timestamp": "2026-12-01T12:00:00.000Z",
        "cwd": "/work", "originator": "codex_cli_rs", "cli_version": "0.180.0",
        "source": "cli", "model_provider": "openai", "history_mode": "paginated"
    });
    if let Some(p) = parent {
        payload["forked_from_id"] = json!(p);
    }
    if let Some((tid, end, off)) = hb {
        payload["history_base"] = json!({
            "thread_id": tid, "end_ordinal_exclusive": end, "end_byte_offset": off
        });
    }
    json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal,
        "type": "session_meta", "payload": payload
    })
    .to_string()
}

fn said(id: &str, ordinal: u64, text: &str) -> String {
    json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal, "type": "event_msg",
        "payload": {"type": "item_completed", "thread_id": id, "turn_id": "t",
            "item": {"type": "UserMessage", "id": format!("m{ordinal}"),
                "content": [{"type": "text", "text": text, "text_elements": []}]}}
    })
    .to_string()
}

fn rollout_name(id: &str) -> String {
    format!("rollout-2026-12-01T12-00-00-{}.jsonl", id)
}

const PARENT: &str = "12345678-1234-4123-8123-123456789abc";
const FORK: &str = "12345678-1234-4123-8123-123456789def";

/// Parent and child rollouts whose frozen boundary fits, in a fresh folder.
fn fitting_fixture(root: &Path) -> (String, std::path::PathBuf, std::path::PathBuf) {
    let sessions = root.join("sessions/2026/12/01");
    fs::create_dir_all(&sessions).unwrap();
    let prefix = format!("{}\n{}\n", header(PARENT, 0, None, None), said(PARENT, 1, "Shared"));
    let parent_path = sessions.join(rollout_name(PARENT));
    fs::write(&parent_path, &prefix).unwrap();
    let child_header = header(FORK, 2, Some(PARENT), Some((PARENT.to_string(), 2, prefix.len())));
    let child_path = sessions.join(rollout_name(FORK));
    fs::write(&child_path, format!("{child_header}\n{}\n", said(FORK, 3, "Only fork"))).unwrap();
    (prefix, parent_path, child_path)
}

/// Read every batch of the folder, stamped the way the importer stamps a scan.
fn batches(root: &Path, revision: u64, generation: u64) -> Vec<ImportBatch> {
    let def = get_builtin_adapter("codex-cli").unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        b.source.checkpoint.revision = revision;
        b.source.generation = generation;
        for s in &mut b.sessions {
            s.session.provenance = b.source.clone();
        }
    }
    batches
}

fn fork_batch(batches: &[ImportBatch]) -> ImportBatch {
    batches
        .iter()
        .find(|b| b.sessions.iter().any(|s| s.session.native_id.as_deref() == Some(FORK)))
        .expect("child batch")
        .clone()
}

fn fork_texts(archive: &Archive) -> Vec<String> {
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    let fork = sessions
        .iter()
        .find(|s| s.native_id.as_deref() == Some(FORK))
        .expect("fork session stored");
    archive
        .session_messages(&fork.id)
        .unwrap()
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            orrery_adapters::model::ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn shortened_fork_reading_never_replaces_a_longer_stored_reading() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let archive = make_archive();
    let (prefix, parent_path, _child_path) = fitting_fixture(root);

    // First scan: the boundary fits, the full reading is stored.
    for b in batches(root, 1, 1) {
        archive.import_batch(&b).unwrap();
    }
    let mut before = fork_texts(&archive);
    before.sort();
    assert_eq!(before, vec!["Only fork".to_string(), "Shared".to_string()]);

    // The parent copy is cut to its first line: the frozen boundary no longer fits it.
    let first_line = prefix.lines().next().unwrap().to_string();
    fs::write(&parent_path, format!("{first_line}\n")).unwrap();

    // Second scan: the child is read alone and says so with one diagnostic.
    let batch = fork_batch(&batches(root, 1, 2));
    assert_eq!(batch.sessions[0].messages.len(), 1, "the child's own rows still come in");
    assert!(
        batch.diagnostics.iter().any(|d| d.code == "fork_boundary"),
        "the shortened reading must be named: {:?}",
        batch.diagnostics
    );

    // The importer treats the smaller checkpoint as a truncation and reads again
    // under a new generation; the archive must refuse the shortened reading.
    let outcome = archive.import_batch(&batch).unwrap();
    assert!(!outcome.applied, "a shortened fork reading must not be applied");
    assert_eq!(outcome.reason.as_deref(), Some("shorter_fork_reading"));

    // The stored conversation is untouched and the notice is stored once.
    let mut after = fork_texts(&archive);
    after.sort();
    assert_eq!(after, before, "the longer stored reading must be preserved");
    let key = batch.source.key();
    let notices = archive.diagnostics(&key).unwrap();
    assert_eq!(
        notices.iter().filter(|d| d.code == "fork_boundary").count(),
        1,
        "the notice is named once: {notices:?}"
    );
}

#[test]
fn archive_refuses_a_fork_boundary_batch_that_drops_accepted_messages() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let archive = make_archive();
    let (_prefix, parent_path, _child_path) = fitting_fixture(root);

    // Store the full reading first.
    for b in batches(root, 1, 1) {
        archive.import_batch(&b).unwrap();
    }
    let mut before = fork_texts(&archive);
    before.sort();

    // Build the shortened reading the way the reader would produce it when a
    // readable parent copy no longer fits the boundary: the child alone, under
    // the new generation the importer would use, carrying the diagnostic.
    fs::remove_file(&parent_path).unwrap();
    let mut batch = fork_batch(&batches(root, 1, 2));
    assert!(batch.diagnostics.is_empty(), "an absent parent stays silent");
    batch.diagnostics.push(ImportDiagnostic {
        source_key: batch.source.key(),
        code: "fork_boundary".into(),
        message: "Read without the parent history".into(),
        retryable: true,
    });

    let outcome = archive.import_batch(&batch).unwrap();
    assert!(!outcome.applied, "the shortened reading must be refused");
    assert_eq!(outcome.reason.as_deref(), Some("shorter_fork_reading"));
    let mut after = fork_texts(&archive);
    after.sort();
    assert_eq!(after, before, "accepted data is preserved");
}
