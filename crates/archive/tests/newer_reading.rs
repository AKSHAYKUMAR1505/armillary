//! A newer importer can find that a file is about another session than the older one took it for.

mod common;

use common::*;
use orrery_archive::*;

#[test]
fn a_newer_reading_of_the_same_file_drops_the_session_it_does_not_find() {
    let archive = archive();
    let old = batch(2, 1, "p");
    archive.import_batch(&old).unwrap();
    let mut new = old.clone();
    new.source.adapter_version = "2".into();
    new.source.checkpoint.revision = 2;
    let session = &mut new.sessions[0];
    session.session.provenance = new.source.clone();
    session.session.native_id = Some("other".into());
    session.session.id = stable_session_id(&new.source.store.id, "other");
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    assert!(archive.import_batch(&new).unwrap().applied);
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items.iter().map(|s| s.native_id.as_deref()).collect::<Vec<_>>(), [Some("other")]);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

#[test]
fn a_file_that_changed_keeps_the_sessions_it_had() {
    let archive = archive();
    let old = batch(2, 1, "p");
    archive.import_batch(&old).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions.clear();
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 1);
}

#[test]
fn a_newer_reading_keeps_a_session_that_the_agent_deleted_before() {
    let archive = archive();
    archive.import_batch(&batch(2, 1, "p")).unwrap();
    let mut deleted = batch(3, 2, "p");
    deleted.sessions.clear();
    archive.import_batch(&deleted).unwrap();
    let mut new = deleted.clone();
    new.source.adapter_version = "2".into();
    new.source.checkpoint.revision = 3;
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 1);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

/// What an importer stores that does not find the session's own id: the id is made from the file's path.
fn nameless(mut batch: ImportBatch) -> ImportBatch {
    let session = &mut batch.sessions[0];
    session.session.native_id = None;
    session.session.id = normalized_session_id(&batch.source.store.id, None, &batch.source.source_path);
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    batch
}

#[test]
fn a_session_gets_its_name_from_a_newer_importer_when_its_file_grew() {
    let archive = archive();
    archive.import_batch(&nameless(batch(2, 1, "p"))).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions[0].session.provenance = new.source.clone();
    assert!(archive.import_batch(&new).unwrap().applied);
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items.iter().map(|s| s.native_id.as_deref()).collect::<Vec<_>>(), [Some("1")]);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

#[test]
fn a_session_without_a_name_stays_when_its_file_was_replaced() {
    let archive = archive();
    archive.import_batch(&nameless(batch(2, 1, "p"))).unwrap();
    let mut new = batch(3, 1, "p");
    new.source.adapter_version = "2".into();
    new.source.generation = 2;
    new.source.file_identity = "synthetic:inode:2".into();
    new.sessions[0].session.provenance = new.source.clone();
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 2);
}

/// The file was rewritten in place, and the newer importer names the one session it has now. The old
/// messages are nowhere else, so the session without a name stays.
#[test]
fn a_session_without_a_name_stays_when_the_named_one_does_not_have_its_messages() {
    let archive = archive();
    archive.import_batch(&nameless(batch(2, 1, "p"))).unwrap();
    let mut new = batch(5, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions[0].session.provenance = new.source.clone();
    for m in &mut new.sessions[0].messages {
        m.blocks = vec![ContentBlock::Text { text: format!("rewritten{}", m.seq) }];
    }
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 2);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("rewritten5", &Default::default()).unwrap().len(), 1);
}

/// The same bytes, but the newer importer leaves a message out: the older reading is the only one that has it.
#[test]
fn a_newer_reading_that_finds_less_takes_nothing_away() {
    let archive = archive();
    let old = nameless(batch(3, 1, "p"));
    archive.import_batch(&old).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages.remove(1);
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.search("canary2", &Default::default()).unwrap().len(), 1);
}

fn call(name: &str, input: serde_json::Value) -> Vec<ContentBlock> {
    vec![ContentBlock::ToolCall { call_id: format!("{name}-id"), native_id: Some(format!("{name}-id")), name: name.into(), input, files: vec![] }]
}

/// Armillary 0.1.2 found neither the name of a GitHub Copilot CLI session nor what its tool calls did.
#[test]
fn a_named_session_takes_the_place_of_one_with_empty_copilot_tool_calls() {
    for (before, sessions) in [("tool.execution_start", 1), ("list_tabs", 2)] {
        let archive = archive();
        let mut old = nameless(batch(3, 1, "p"));
        old.sessions[0].messages.remove(0);
        old.sessions[0].messages[0].blocks = call(before, serde_json::Value::Null);
        archive.import_batch(&old).unwrap();
        let mut new = batch(3, 2, "p");
        new.source.adapter_version = "2".into();
        new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
        new.sessions[0].session.provenance = new.source.clone();
        new.sessions[0].messages[1].blocks = call("grep", serde_json::json!({"command": "rg canary"}));
        assert!(archive.import_batch(&new).unwrap().applied);
        let page = archive.sessions_query(&SessionFilter::default()).unwrap();
        assert_eq!(page.total, sessions, "{before}");
        assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
        // And the same file once more changes nothing.
        assert!(!archive.import_batch(&new).unwrap().applied);
        assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, sessions, "{before}");
    }
}

/// An empty tool call does not stand for a message that is no tool call.
#[test]
fn an_empty_copilot_tool_call_needs_a_tool_call_in_the_new_reading() {
    let archive = archive();
    let mut old = nameless(batch(2, 1, "p"));
    old.sessions[0].messages[1].blocks = call("tool.execution_start", serde_json::Value::Null);
    archive.import_batch(&old).unwrap();
    let mut new = batch(2, 2, "p");
    new.source.adapter_version = "2".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 2);
}

/// Cline's database has one session per row and no messages. Another row is no reason to drop one.
#[test]
fn a_named_session_without_messages_stays_when_another_one_is_read_from_its_file() {
    for (named, sessions) in [(true, 2), (false, 1)] {
        let archive = archive();
        let mut old = batch(1, 1, "p");
        old.sessions[0].messages.clear();
        old.sessions[0].session.turns = 0;
        if !named {
            old = nameless(old);
        }
        archive.import_batch(&old).unwrap();
        let mut new = batch(1, 2, "p");
        new.source.adapter_version = "2".into();
        new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
        let session = &mut new.sessions[0];
        session.session.provenance = new.source.clone();
        session.session.native_id = Some("other".into());
        session.session.id = stable_session_id(&new.source.store.id, "other");
        session.session.turns = 0;
        session.messages.clear();
        assert!(archive.import_batch(&new).unwrap().applied);
        assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, sessions, "named {named}");
    }
}
