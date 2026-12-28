//! A legacy $set.messages checkpoint must never cost the archive words it already holds.
//!
//! Gemini CLI v0.44.0 to v0.63.0 writes checkpoints from its in-memory history
//! (updateMessagesFromHistory in chatRecordingService.ts), and that history can hold a masked
//! copy of a message: a long old tool output replaced by a short stand-in to save room. The full
//! output stands earlier in the same file, in the message's own records. A checkpoint therefore
//! gives the ORDER and says WHICH messages are in the conversation, and it brings NEW messages,
//! but an entry for a message that already has rows must not overwrite them. These tests pin
//! that: the full tool output stays once and the stand-in nowhere (a), the first words of a user
//! message stay when a checkpoint changes them (c), and an id first seen in a checkpoint keeps
//! the first checkpoint's version when a later one masks it (d). Test (b) runs the same fault
//! through an on-disk archive that the released v0.1.8 crates wrote, built by the proof workflow.

mod common;

use common::*;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_archive::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn iso(t: i64) -> String {
    format!("2026-12-01T00:{:02}:{:02}.000Z", (t / 60) % 60, t % 60)
}

fn header(sid: &str) -> Value {
    json!({
        "sessionId": sid, "projectHash": "abc",
        "startTime": iso(0), "lastUpdated": iso(0), "kind": "main"
    })
}

fn user(id: &str, t: i64, text: &str) -> Value {
    json!({"id": id, "timestamp": iso(t), "type": "user", "content": [{"text": text}]})
}

fn reply(id: &str, t: i64, text: &str, tin: u64, tout: u64) -> Value {
    json!({
        "id": id, "timestamp": iso(t), "type": "gemini", "content": text, "thoughts": [],
        "tokens": {"input": tin, "output": tout, "cached": 0, "thoughts": 0, "tool": 0, "total": tin + tout},
        "model": "gemini-3-pro"
    })
}

fn write_lines(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let content: String = lines.iter().map(|l| format!("{l}\n")).collect();
    fs::write(path, content).unwrap();
}

fn gemini_archive() -> Archive {
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("gemini-cli")).unwrap();
    a
}

fn import_all(archive: &Archive, root: &Path, rev: u64) -> Vec<ImportOutcome> {
    let def = get_builtin_adapter("gemini-cli").unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        revision(b, rev);
    }
    batches.iter().map(|b| archive.import_batch(b).unwrap()).collect()
}

fn chat(root: &Path, sid: &str, lines: &[Value]) {
    write_lines(&root.join(format!("tmp/work/chats/session-{sid}.jsonl")), lines);
}

type Held = (String, Option<String>, String, Vec<String>, u64, u64);

fn read_held(archive: &Archive) -> Vec<Held> {
    let mut out = vec![];
    for s in archive.sessions_query(&SessionFilter::default()).unwrap().items {
        let mut words = vec![];
        for m in archive.session_messages(&s.id).unwrap() {
            for b in m.blocks {
                if let ContentBlock::Text { text } = b {
                    words.push(text);
                }
            }
        }
        out.push((
            s.native_id.unwrap_or_default(),
            s.native_parent_id,
            s.title.unwrap_or_default(),
            words,
            s.usage.input_tokens.unwrap_or(0),
            s.usage.output_tokens.unwrap_or(0),
        ));
    }
    out.sort();
    out
}

fn words_of(held: &[Held], native: &str) -> Vec<String> {
    held.iter().find(|h| h.0 == native).map(|h| h.3.clone()).unwrap_or_default()
}

/// Every tool result block in the archive, as (call id, serialized output).
fn tool_results(archive: &Archive) -> Vec<(String, String)> {
    let mut out = vec![];
    for s in archive.sessions_query(&SessionFilter::default()).unwrap().items {
        for m in archive.session_messages(&s.id).unwrap() {
            for b in m.blocks {
                if let ContentBlock::ToolResult { call_id, output, .. } = b {
                    out.push((call_id, output.to_string()));
                }
            }
        }
    }
    out
}

/// The chat of tests (a) and (b): a user message, a reply whose tool result holds three lines,
/// then a checkpoint that restates both ids with the masked stand-in in the tool result. The
/// full output stands in the reply's own record, earlier in the same file.
fn masked_chat(sid: &str) -> Vec<Value> {
    let mut called = reply("a1", 1, "", 10, 1);
    called["toolCalls"] = json!([{
        "id": "t1", "name": "read_file", "args": {"file_path": "a.rs"},
        "status": "success", "timestamp": iso(1),
        "result": [{"output": "alpha first line\nbeta second line\ngamma third line"}]
    }]);
    vec![
        header(sid),
        user("u1", 1, "mask_keep"),
        called,
        json!({"$set": {"messages": [
            user("u1", 1, "mask_keep"),
            json!({
                "id": "a1", "timestamp": iso(2), "type": "gemini", "content": "",
                "toolCalls": [{
                    "id": "t1", "name": "read_file", "args": {"file_path": "a.rs"},
                    "status": "success", "timestamp": iso(2),
                    "result": [{"output": "standin short note"}]
                }]
            })
        ]}}),
    ]
}

/// The assertions of tests (a) and (b): the full three line output is in the conversation once,
/// the stand-in is nowhere, and the message stands in one place.
fn assert_full_output_kept(archive: &Archive, sid: &str) {
    let held = read_held(archive);
    assert_eq!(held.len(), 1, "nothing left the conversation: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["mask_keep"]);
    let results = tool_results(archive);
    assert_eq!(results.len(), 1, "one tool result archive-wide: {results:?}");
    let output = &results[0].1;
    for line in ["alpha first line", "beta second line", "gamma third line"] {
        assert!(output.contains(line), "the full output lost a line: {output}");
        assert_eq!(archive.search(line, &SearchFilter::default()).unwrap().len(), 1, "{line} once");
    }
    assert!(!output.contains("standin"), "the stand-in replaced the full output: {output}");
    assert_eq!(archive.search("standin", &SearchFilter::default()).unwrap().len(), 0, "the stand-in is nowhere");
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    let messages = archive.session_messages(&sessions[0].id).unwrap();
    assert_eq!(messages.iter().filter(|m| m.native_id.as_deref() == Some("a1")).count(), 1, "a1 once");
}

// (a) A tool result of three lines, then a checkpoint with the masked stand-in for it. The whole
// entry replacement this corrects overwrote the reply's row with the entry, so the full output
// was gone from the archive after the import and only the stand-in stayed.
#[test]
fn checkpoint_stand_in_does_not_replace_a_full_tool_result() {
    let sid = "maskA";
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &masked_chat(sid));
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));
    assert_full_output_kept(&archive, sid);
}

// (c) Words changed in the content of a user message in a checkpoint: the first words stay. The
// checkpoint gives the order and the membership; it does not rewrite what a message already said.
#[test]
fn checkpoint_changed_user_words_keep_the_first_writing() {
    let sid = "maskC";
    let lines = vec![
        header(sid),
        user("u1", 1, "first_words"),
        json!({"$set": {"messages": [user("u1", 2, "changed_words")]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["first_words"], "the first words stay");
    assert_eq!(archive.search("first_words", &SearchFilter::default()).unwrap().len(), 1);
    assert_eq!(archive.search("changed_words", &SearchFilter::default()).unwrap().len(), 0, "the checkpoint's words are not archived");
}

// (d) An id first seen in checkpoint 1 with full text and in checkpoint 2 masked: the first
// version stays. A message a checkpoint brings new gets the entry as its row, and a later
// checkpoint restating it keeps that row like any other.
#[test]
fn later_checkpoint_keeps_the_first_version_of_an_id_it_brought() {
    let sid = "maskD";
    let lines = vec![
        header(sid),
        json!({"$set": {"messages": [user("u1", 1, "full_text")]}}),
        json!({"$set": {"messages": [user("u1", 2, "masked_text")]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["full_text"], "the first checkpoint's version stays");
    assert_eq!(archive.search("full_text", &SearchFilter::default()).unwrap().len(), 1);
    assert_eq!(archive.search("masked_text", &SearchFilter::default()).unwrap().len(), 0);
}

// (b) The same fault as (a), through an on-disk archive that the released v0.1.8 crates wrote.
// The proof workflow builds the v0.1.8 crates from the tag, imports masked_chat("maskB") into
// ARMILLARY_B_V018_ARCHIVE with them (that reader ignores $set rows, so the archive holds the
// full output from the reply's own record), and runs this test with ARMILLARY_B_V018_ROOT pointing
// at the same chat root. The test first checks the handoff archive holds the full output, then
// re-imports at the next revision and checks it is still there once. Without the env vars there
// is no handoff archive and the test has nothing to run.
#[test]
fn reimport_of_a_v018_archive_keeps_the_full_tool_result() {
    let (Ok(archive_path), Ok(root)) = (std::env::var("ARMILLARY_B_V018_ARCHIVE"), std::env::var("ARMILLARY_B_V018_ROOT")) else {
        eprintln!("ARMILLARY_B_V018_ARCHIVE and ARMILLARY_B_V018_ROOT are not set: the v0.1.8 handoff runs in the proof workflow");
        return;
    };
    let sid = "maskB";
    let root = Path::new(&root);
    // The same bytes the workflow gave the v0.1.8 writer, so the re-import reads the same file.
    chat(root, sid, &masked_chat(sid));

    let archive = Archive::open(Path::new(&archive_path)).unwrap();
    archive.register_agent(&agent("gemini-cli")).unwrap();
    // What the released reader archived: the direct records only, with the full tool output.
    assert_full_output_kept(&archive, sid);

    // The next import with this reader: the checkpoint restates both ids and changes nothing.
    assert!(import_all(&archive, root, 2).iter().all(|o| o.applied));
    assert_full_output_kept(&archive, sid);
}
