//! Legacy $set.messages full-history checkpoints in Gemini CLI chats, through the real reader and archive.
//!
//! Gemini CLI v0.44.0 to v0.63.0 (2026-05-27 to 2026-10-06) wrote $set checkpoints of the whole
//! history: updateMessagesFromHistory in packages/core/src/services/chatRecordingService.ts appends
//! `{ "$set": { "messages": [...], "lastUpdated": ... } }` whenever the synced history changed (after a
//! cancelled prompt, after compression through setHistory, on initialize). The writer's own loader
//! clears the message list at such a record and rebuilds it from the checkpoint
//! (chatRecordingService.ts, "Checkpoint: clear and rebuild"); v0.64.0 replaced the write with
//! append-only $patch records and kept the legacy read, marked deprecated in chatRecordingTypes.ts.
//!
//! Invariant from the writer: the conversation is the checkpoint's list plus what was appended after
//! it, each message once; what the checkpoint does not restate has left the conversation. Nothing is
//! lost: turns that left are kept apart as taken back, like a rewind.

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

/// Import every batch the gemini-cli adapter finds under root, at the given revision of the same
/// generation, the way the app importer advances a source whose file grew.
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

/// native id -> (parent, title, words in order, input tokens, output tokens)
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

fn tokens_of(held: &[Held], native: &str) -> (u64, u64) {
    held.iter().find(|h| h.0 == native).map(|h| (h.4, h.5)).unwrap_or((0, 0))
}

/// The writer's own shape (chatRecordingService.test.ts, "should support legacy $set: { messages }
/// checkpoints alongside new $patch and $rewindTo records"): header, then the checkpoint holding the
/// whole conversation so far, then an appended message. The conversation is m1, m2, m3, each once.
#[test]
fn set_checkpoint_after_header_holds_its_messages() {
    let sid = "setchkA";
    let lines = vec![
        header(sid),
        json!({"$set": {"messages": [user("m1", 1, "ckA_m1"), reply("m2", 2, "ckA_m2", 10, 1)]}}),
        user("m3", 3, "ckA_m3"),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "no turn left the conversation: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckA_m1", "ckA_m2", "ckA_m3"]);
    assert_eq!(tokens_of(&held, sid), (10, 1), "the checkpoint's tokens count once");
    for w in ["ckA_m1", "ckA_m2", "ckA_m3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
    // A second read of the same bytes changes nothing.
    let again = import_all(&archive, dir.path(), 1);
    assert_eq!(again[0].reason.as_deref(), Some("replay"));
    assert_eq!(read_held(&archive), held);
}

/// A checkpoint mid-file: the writer clears the messages before it and rebuilds from the checkpoint.
/// What it does not restate has left the conversation and is kept apart as taken back, not lost.
#[test]
fn set_checkpoint_mid_file_moves_cleared_turns_apart() {
    let sid = "setchkB";
    let lines = vec![
        header(sid),
        user("u1", 1, "ckB_u1"),
        reply("a1", 2, "ckB_a1", 10, 1),
        json!({"$set": {"messages": [user("u2", 3, "ckB_u2"), reply("a2", 4, "ckB_a2", 20, 2)]}}),
        user("u3", 5, "ckB_u3"),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 2, "the conversation and the turns that left it: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckB_u2", "ckB_a2", "ckB_u3"]);
    assert_eq!(tokens_of(&held, sid), (20, 2));
    let back = format!("{sid}#taken-back");
    assert_eq!(words_of(&held, &back), vec!["ckB_u1", "ckB_a1"]);
    assert_eq!(tokens_of(&held, &back), (10, 1), "the cleared turn's tokens stay with it");
    let (_, parent, title, _, _, _) = held.iter().find(|h| h.0 == back).unwrap();
    assert_eq!(parent.as_deref(), Some(sid));
    assert_eq!(title.as_str(), "Taken back: ckB_u1");
    for w in ["ckB_u1", "ckB_a1", "ckB_u2", "ckB_a2", "ckB_u3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
}

/// Repeated checkpoints: each clears and rebuilds, so the last one plus what follows is the conversation.
#[test]
fn repeated_checkpoints_keep_the_last_list() {
    let sid = "setchkC";
    let lines = vec![
        header(sid),
        user("m1", 1, "ckC_m1"),
        reply("m2", 2, "ckC_m2", 10, 1),
        json!({"$set": {"messages": [user("m1", 1, "ckC_m1"), reply("m2", 2, "ckC_m2", 10, 1)]}}),
        user("m3", 3, "ckC_m3"),
        json!({"$set": {"messages": [
            user("m1", 1, "ckC_m1"), reply("m2", 2, "ckC_m2", 10, 1), user("m3", 3, "ckC_m3")
        ]}}),
        user("m4", 4, "ckC_m4"),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "nothing left the conversation: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckC_m1", "ckC_m2", "ckC_m3", "ckC_m4"]);
    assert_eq!(tokens_of(&held, sid), (10, 1), "restated tokens count once, not per checkpoint");
    for w in ["ckC_m1", "ckC_m2", "ckC_m3", "ckC_m4"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
}

/// A checkpoint plus a rewind: the rewind takes back the checkpoint's turns from the message it names.
#[test]
fn checkpoint_then_rewind_takes_back_from_the_checkpoint() {
    let sid = "setchkD";
    let lines = vec![
        header(sid),
        user("m1", 1, "ckD_m1"),
        reply("m2", 2, "ckD_m2", 10, 1),
        json!({"$set": {"messages": [user("m1", 1, "ckD_m1"), reply("m2", 2, "ckD_m2", 10, 1)]}}),
        user("m3", 3, "ckD_m3"),
        json!({"$rewindTo": "m2"}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckD_m1"]);
    assert_eq!(tokens_of(&held, sid), (0, 0));
    let back = format!("{sid}#taken-back");
    assert_eq!(words_of(&held, &back), vec!["ckD_m2", "ckD_m3"]);
    assert_eq!(tokens_of(&held, &back), (10, 1));
    for w in ["ckD_m1", "ckD_m2", "ckD_m3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
}

/// A $set record without a messages array (the writer appends $set {lastUpdated} after every message
/// in those versions) is metadata, not a checkpoint: it clears nothing.
#[test]
fn set_with_other_keys_only_is_not_a_checkpoint() {
    let sid = "setchkE";
    let lines = vec![
        header(sid),
        user("m1", 1, "ckE_m1"),
        json!({"$set": {"lastUpdated": iso(2)}}),
        reply("m2", 2, "ckE_m2", 10, 1),
        json!({"$set": {"memoryScratchpad": {"note": "x"}}}),
        user("m3", 3, "ckE_m3"),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "no checkpoint, nothing taken back: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckE_m1", "ckE_m2", "ckE_m3"]);
    assert_eq!(tokens_of(&held, sid), (10, 1));
}

/// A checkpoint line cut in the middle of a write is not read yet; once the line is completed and the
/// chat goes on, the next read applies it and adds what follows, each word once.
#[test]
fn cut_checkpoint_line_applies_when_completed() {
    let sid = "setchkF";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("tmp/work/chats/session-{sid}.jsonl"));
    let whole = [
        header(sid),
        user("m1", 1, "ckF_m1"),
        reply("m2", 2, "ckF_m2", 10, 1),
        json!({"$set": {"messages": [user("m1", 1, "ckF_m1"), reply("m2", 2, "ckF_m2", 10, 1)]}}),
        user("m3", 3, "ckF_m3"),
    ];
    // The checkpoint line cut before its end, as an interrupted write leaves it.
    let mut cut: String = whole[..3].iter().map(|l| format!("{l}\n")).collect();
    cut.push_str(&whole[3].to_string()[..20]);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, cut).unwrap();
    let archive = gemini_archive();
    import_all(&archive, dir.path(), 1);
    assert_eq!(
        words_of(&read_held(&archive), sid),
        vec!["ckF_m1", "ckF_m2"],
        "the cut line is not read yet"
    );

    write_lines(&path, &whole);
    assert!(import_all(&archive, dir.path(), 2).iter().all(|o| o.applied));
    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["ckF_m1", "ckF_m2", "ckF_m3"]);
    assert_eq!(tokens_of(&held, sid), (10, 1));
    for w in ["ckF_m1", "ckF_m2", "ckF_m3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
}

/// An archive that already holds only the later messages (read before this fix, which ignored the
/// checkpoint row) gains the missing messages on the next read: once, in their place, nothing doubled.
/// The first read here is of the same chat with the checkpoint row left out, which is what the old
/// reader made of the file; the cross-version proof with the real old reader lives in the reviewer's
/// lab. The app importer advances a changed reading as the next revision of the same generation.
#[test]
fn reimport_adds_the_messages_an_old_reading_missed() {
    let sid = "setchkG";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("tmp/work/chats/session-{sid}.jsonl"));
    // What the pre-fix reader archived from the file below: the header and m3, nothing of the checkpoint.
    write_lines(&path, &[header(sid), user("m3", 3, "ckG_m3")]);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));
    assert_eq!(words_of(&read_held(&archive), sid), vec!["ckG_m3"]);

    // The real file, read now: the checkpoint holds m1 and m2, then m3 was appended.
    write_lines(
        &path,
        &[
            header(sid),
            json!({"$set": {"messages": [user("m1", 1, "ckG_m1"), reply("m2", 2, "ckG_m2", 10, 1)]}}),
            user("m3", 3, "ckG_m3"),
        ],
    );
    assert!(import_all(&archive, dir.path(), 2).iter().all(|o| o.applied));
    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        words_of(&held, sid),
        vec!["ckG_m1", "ckG_m2", "ckG_m3"],
        "missing messages added in place"
    );
    assert_eq!(tokens_of(&held, sid), (10, 1));
    for w in ["ckG_m1", "ckG_m2", "ckG_m3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once, not doubled");
    }
    // And a further read of the same bytes changes nothing.
    let again = import_all(&archive, dir.path(), 2);
    assert_eq!(again[0].reason.as_deref(), Some("replay"));
    assert_eq!(read_held(&archive), held);
}
