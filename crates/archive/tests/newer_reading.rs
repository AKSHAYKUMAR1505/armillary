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

/// The same file read by a newer importer, whose checkpoint is smaller than the accepted one.
fn shorter_reading(messages: u32) -> ImportBatch {
    let mut new = batch(messages, 2, "p");
    new.source.adapter_version = "2".into();
    new.source.checkpoint.offset = 1;
    new.sessions[0].session.provenance = new.source.clone();
    new
}

#[test]
fn a_newer_reading_with_smaller_numbers_comes_in_when_it_has_every_message() {
    let archive = archive();
    archive.import_batch(&batch(3, 1, "p")).unwrap();
    assert!(archive.import_batch(&shorter_reading(4)).unwrap().applied);
    for text in ["canary1", "canary2", "canary3", "canary4"] {
        assert_eq!(archive.search(text, &Default::default()).unwrap().len(), 1, "{text}");
    }
}

#[test]
fn a_newer_reading_with_smaller_numbers_is_refused_when_a_message_is_gone() {
    let archive = archive();
    archive.import_batch(&batch(3, 1, "p")).unwrap();
    let mut other_order = shorter_reading(3);
    let messages = &mut other_order.sessions[0].messages;
    let first = messages[0].blocks.clone();
    messages[0].blocks = messages[2].blocks.clone();
    messages[2].blocks = first;
    let mut other_session = shorter_reading(3);
    other_session.sessions.clear();
    for new in [shorter_reading(2), other_order, other_session] {
        assert!(archive.import_batch(&new).is_err());
        for text in ["canary1", "canary2", "canary3"] {
            assert_eq!(archive.search(text, &Default::default()).unwrap().len(), 1, "{text}");
        }
    }
}

/// Two equal messages are two messages: one that is left does not stand for both.
#[test]
fn a_newer_reading_with_smaller_numbers_needs_equal_messages_as_often_as_before() {
    let archive = archive();
    let mut old = batch(3, 1, "p");
    let same = old.sessions[0].messages[0].clone();
    for m in &mut old.sessions[0].messages {
        m.blocks = same.blocks.clone();
        m.role = same.role.clone();
    }
    archive.import_batch(&old).unwrap();
    let mut new = shorter_reading(2);
    for m in &mut new.sessions[0].messages {
        m.blocks = same.blocks.clone();
        m.role = same.role.clone();
    }
    assert!(archive.import_batch(&new).is_err());
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 3);
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

#[test]
fn a_newer_reading_with_smaller_numbers_needs_every_block_in_its_place() {
    for blocks in [vec![text("a")], vec![text("a"), text("b")], vec![text("b"), text("a"), text("c")]] {
        let archive = archive();
        let mut old = batch(1, 1, "p");
        old.sessions[0].messages[0].blocks = vec![text("a"), text("b"), text("a")];
        archive.import_batch(&old).unwrap();
        let mut new = shorter_reading(1);
        new.sessions[0].messages[0].blocks = blocks;
        assert!(archive.import_batch(&new).is_err());
        let mut new = shorter_reading(1);
        new.sessions[0].messages[0].blocks = vec![text("a"), text("new"), text("b"), text("a")];
        assert!(archive.import_batch(&new).unwrap().applied);
    }
}

#[test]
fn a_newer_reading_with_smaller_numbers_never_lowers_the_token_counts() {
    let count = |input: Option<u64>, output: Option<u64>| {
        Usage::from_observations(vec![UsageObservation {
            event_id: "total".into(),
            semantics: UsageSemantics::Delta,
            input_tokens: input,
            output_tokens: output,
            at: Some(1_700_000_000_000),
        }])
        .unwrap()
    };
    let archive = archive();
    let mut old = batch(3, 1, "p");
    old.sessions[0].session.usage = count(Some(100), Some(10));
    archive.import_batch(&old).unwrap();
    let id = &old.sessions[0].session.id;
    let stored = || {
        let usage = archive.get_session(id).unwrap().unwrap().usage;
        (usage.input_tokens, usage.output_tokens)
    };
    for lower in [count(Some(5), Some(10)), count(Some(100), Some(9)), count(None, Some(10)), Usage::default()] {
        let mut new = shorter_reading(4);
        new.sessions[0].session.usage = lower;
        assert!(archive.import_batch(&new).is_err());
        assert_eq!(stored(), (Some(100), Some(10)));
    }
    let mut new = shorter_reading(4);
    new.sessions[0].session.usage = count(Some(120), Some(10));
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(stored(), (Some(120), Some(10)));
}

#[test]
fn a_newer_reading_with_smaller_numbers_keeps_the_details_of_the_session() {
    let detailed = |mut batch: ImportBatch| {
        let s = &mut batch.sessions[0].session;
        s.ended_at = Some(1_700_000_009_000);
        s.completion = Some(Evidence {
            kind: "native_status".into(),
            detail: "synthetic".into(),
            native_event_id: None,
            at: None,
        });
        s.installation_id = Some("install".into());
        s.parent_id = Some("parent".into());
        s.native_parent_id = Some("native-parent".into());
        batch
    };
    let archive = archive();
    archive.import_batch(&detailed(batch(3, 1, "p"))).unwrap();
    let without: [fn(&mut NormalizedSession); 10] = [
        |s| s.session.title = None,
        |s| s.session.project_root = None,
        |s| s.session.model = None,
        |s| s.session.started_at = None,
        |s| s.session.ended_at = None,
        |s| (s.session.ended_at, s.session.completion) = (None, None),
        |s| s.session.installation_id = None,
        |s| s.session.parent_id = None,
        |s| s.session.native_parent_id = None,
        |s| s.messages[1].at = None,
    ];
    for (i, remove) in without.into_iter().enumerate() {
        let mut new = detailed(shorter_reading(3));
        remove(&mut new.sessions[0]);
        let refused = archive.import_batch(&new);
        assert!(
            matches!(&refused, Err(ArchiveError::Invalid(why)) if why.contains("rotation or truncation")),
            "{i}: {refused:?}"
        );
    }
    assert!(archive.import_batch(&detailed(shorter_reading(3))).unwrap().applied);
}

/// Readers get a new version because they read something better, so the text can differ from the older one.
/// Only a reading with smaller numbers has to hold everything.
#[test]
fn a_newer_reading_can_correct_what_the_older_one_stored() {
    let archive = archive();
    archive.import_batch(&batch(3, 1, "p")).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages[1].blocks = vec![ContentBlock::Text { text: "corrected".into() }];
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.search("corrected", &Default::default()).unwrap().len(), 1);
    assert!(archive.search("canary2", &Default::default()).unwrap().is_empty());
}

/// A newer reader can go by another file of the same source, so the identity alone says nothing. Its reading takes the
/// place of the older one when it has all of it, also a note of the program that was taken for the user's words.
#[test]
fn a_newer_reading_can_go_by_another_file_when_it_holds_every_message() {
    let archive = archive();
    let old = batch(3, 1, "p");
    let user = old.sessions[0].messages.iter().position(|m| m.role == "user").unwrap();
    archive.import_batch(&old).unwrap();
    let newer = |change: &dyn Fn(&mut Vec<Message>)| {
        let mut new = batch(4, 2, "p");
        new.source.adapter_version = "2".into();
        new.source.file_identity = "another file".into();
        new.sessions[0].session.provenance = new.source.clone();
        change(&mut new.sessions[0].messages);
        new
    };
    for refused in [
        newer(&|m| m[1].blocks = vec![ContentBlock::Text { text: "other words".into() }]),
        newer(&|m| m[user].role = "assistant".into()),
        newer(&|m| m.truncate(2)),
    ] {
        assert!(archive.import_batch(&refused).is_err());
        assert_eq!(archive.stats().unwrap().messages, 3);
    }
    let mut same_reader = newer(&|_| {});
    same_reader.source.adapter_version = old.source.adapter_version.clone();
    same_reader.sessions[0].session.provenance = same_reader.source.clone();
    assert!(archive.import_batch(&same_reader).is_err(), "for the same reader it is a replaced file");

    assert!(archive.import_batch(&newer(&|m| m[user].role = "system".into())).unwrap().applied);
    assert_eq!(archive.stats().unwrap().messages, 4);
}

/// Gemini CLI and Codex, one session in a file. The old reader read the file again after a copy had taken its place.
/// The messages have ids of their own, so they stayed what the first file had said, under a source that had moved
/// on. The new reader finds one more message before them, and all of them count anew.
#[test]
fn a_reading_that_finds_more_replaces_what_an_earlier_file_said() {
    let reading = |generation: u64, revision: u64, reader: &str, from: u32| {
        let mut b = batch(4, revision, "p");
        b.source.generation = generation;
        b.source.file_identity = format!("synthetic:inode:{generation}");
        b.source.adapter_version = reader.into();
        let s = &mut b.sessions[0];
        s.session.provenance = b.source.clone();
        s.messages.retain(|m| m.seq >= from);
        for (m, seq) in s.messages.iter_mut().zip(1..) {
            m.seq = seq;
        }
        s.session.turns = s.messages.iter().filter(|m| m.role == "user").count() as u32;
        b
    };
    let archive = archive();
    for generation in [1, 2] {
        assert!(archive.import_batch(&reading(generation, 1, "old", 2)).unwrap().applied);
    }
    let now = reading(2, 2, "new", 1);
    for applied in [true, false] {
        assert_eq!(archive.import_batch(&now).unwrap().applied, applied);
        assert_eq!(archive.session_messages(&now.sessions[0].session.id).unwrap(), now.sessions[0].messages);
    }
    assert!(archive.recent_diagnostics(9).unwrap().is_empty());
}

/// OpenCode and Kilo Code, many sessions in a database that got smaller. The new reader sorts the messages of one
/// time, and the parts of one message, as they were written.
#[test]
fn a_better_order_does_not_count_as_another_session() {
    let reading = |generation: u64, sorted: bool, last: &str| {
        let mut b = batch(4, 1, "p");
        b.source.generation = generation;
        b.source.adapter_version = if sorted { "new" } else { "old" }.into();
        let s = &mut b.sessions[0];
        s.session.provenance = b.source.clone();
        s.messages[3].blocks = vec![text(last)];
        s.messages[2].blocks = vec![text("cerulean"), text("umber")];
        if !sorted {
            s.messages[2].blocks.reverse();
            s.messages.swap(1, 2);
            (s.messages[1].seq, s.messages[2].seq) = (2, 3);
        }
        s.session.turns = s.messages.iter().filter(|m| m.role == "user").count() as u32;
        b
    };
    let archive = archive();
    let before = reading(1, false, "end");
    archive.import_batch(&before).unwrap();
    let id = &before.sessions[0].session.id;
    // With other words it is another session, whatever the order.
    assert!(!archive.import_batch(&reading(2, true, "another end")).unwrap().applied);
    assert_eq!(archive.session_messages(id).unwrap(), before.sessions[0].messages);
    let now = reading(2, true, "end");
    assert!(archive.import_batch(&now).unwrap().applied);
    assert_eq!(archive.session_messages(id).unwrap(), now.sessions[0].messages);
}
