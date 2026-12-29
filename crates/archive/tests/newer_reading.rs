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

/// Two sessions of one database of Hermes, before and after a smaller file took its place: generation 1 or 2. The
/// messages of the first session are the test's.
fn two_sessions(generation: u64, messages: Vec<Message>) -> ImportBatch {
    let mut b = batch(3, 1, "p");
    b.source.generation = generation;
    b.source.file_identity = format!("synthetic:inode:{generation}");
    b.source.adapter_version = if generation == 1 { "old" } else { "new" }.into();
    let mut other = b.sessions[0].clone();
    b.sessions[0].messages = messages;
    other.session.native_id = Some("2".into());
    other.session.id = stable_session_id(&b.source.store.id, "2");
    b.sessions.push(other);
    for s in &mut b.sessions {
        s.session.provenance = b.source.clone();
        s.session.agent_id = "hermes-agent-cli".into();
        s.session.turns = s.messages.iter().filter(|m| m.role == "user").count() as u32;
        for (m, seq) in s.messages.iter_mut().zip(1..) {
            m.seq = seq;
            m.session_id = s.session.id.clone();
            m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
        }
    }
    b
}
fn said(id: &str, second: i64, role: &str, block: ContentBlock) -> Message {
    Message {
        id: String::new(), session_id: String::new(), native_id: Some(id.into()), seq: 0, role: role.into(),
        at: Some(1_700_000_000_000 + second * 1000), blocks: vec![block],
    }
}
fn hermes() -> Archive {
    let archive = archive();
    archive.register_agent(&agent("hermes-agent-cli")).unwrap();
    archive
}
/// Whether a new reading takes the place of what is stored. If not, that session stays and the other one comes in.
fn takes_the_place(old: Vec<Message>, new: Vec<Message>, copies: &[(&str, &str)]) -> bool {
    let archive = hermes();
    let old = two_sessions(1, old);
    archive.import_batch(&old).unwrap();
    let mut new = two_sessions(2, new);
    let last = said("event-4", 9, "user", text("goes on"));
    let two = &mut new.sessions[1];
    two.messages.push(Message { id: stable_message_id(&two.session.id, "event-4"), session_id: two.session.id.clone(), seq: 4, ..last });
    two.session.turns += 1;
    if !copies.is_empty() {
        let copies: std::collections::BTreeMap<_, _> = copies.iter().copied().collect();
        new.diagnostics.push(ImportDiagnostic {
            source_key: new.source.key(), code: "copies_shown".into(),
            message: serde_json::json!({ "1": copies }).to_string(), retryable: false,
        });
    }
    let first = archive.import_batch(&new).unwrap();
    let stored = |n: usize| archive.session_messages(&new.sessions[n].session.id).unwrap();
    assert_eq!(stored(1), new.sessions[1].messages, "the other session waits for nothing");
    assert!(archive.recent_diagnostics(9).unwrap().iter().all(|d| d.code != "copies_shown"));
    if first.reason.is_none() {
        assert_eq!(stored(0), new.sessions[0].messages);
        return true;
    }
    assert_eq!(first.reason.as_deref(), Some("conflicting_sequence"));
    assert_eq!(stored(0), old.sessions[0].messages);
    false
}

/// The same words said twice are two messages. Only the file can say that one of them is a copy.
#[test]
fn one_message_does_not_stand_for_two_with_equal_words() {
    let go_on = |id: &str, second: i64| said(id, second, "user", text("continue"));
    let ask = || said("1", 0, "user", text("ask"));
    // At two times, and two at one time.
    for (a, b) in [(1, 2), (1, 1)] {
        let old = || vec![ask(), go_on("2", a), go_on("3", b)];
        assert!(!takes_the_place(old(), vec![ask(), go_on("9", a)], &[]), "{a} {b}");
        assert!(!takes_the_place(old(), vec![ask(), go_on("3", b)], &[]), "{a} {b}");
        assert!(takes_the_place(old(), vec![ask(), go_on("8", a), go_on("9", b)], &[]), "{a} {b}");
        // One is a copy that the file names, the other is not there.
        assert!(!takes_the_place(old(), vec![ask(), go_on("9", 5)], &[("2", "9")]), "{a} {b}");
        assert!(takes_the_place(old(), vec![ask(), go_on("9", 5)], &[("2", "9"), ("3", "9")]), "{a} {b}");
    }
    // The file is wrong about a copy that says something else.
    let old = vec![ask(), said("2", 1, "user", text("stop"))];
    assert!(!takes_the_place(old, vec![ask(), go_on("9", 1)], &[("2", "9")]));
}

#[test]
fn a_tool_answer_stands_only_for_an_answer_to_the_same_call() {
    let answer = |id: &str, call: &str, words: &str| {
        let output = serde_json::Value::String(words.into());
        said(id, 1, "tool", ContentBlock::ToolResult { call_id: call.into(), output, is_error: Some(false) })
    };
    let ask = || said("1", 0, "user", text("ask"));
    for (call, takes) in [("a", true), ("b", false)] {
        for (words, copies) in [("done", &[][..]), ("done", &[("2", "9")]), ("cleared", &[("2", "9")])] {
            let new = vec![ask(), answer("9", call, if words == "done" { "done" } else { "the whole answer" })];
            assert_eq!(takes_the_place(vec![ask(), answer("2", "a", words)], new, copies), takes, "{call} {words} {copies:?}");
        }
    }
    // An older version kept the data of a picture in an answer.
    let picture = |id: &str, data: bool| {
        let mut source = serde_json::json!({"type": "base64", "media_type": "image/png"});
        if data {
            source["data"] = "AAAA".into();
        }
        let output = serde_json::json!([{"type": "image", "source": source}]);
        said(id, 1, "tool", ContentBlock::ToolResult { call_id: "a".into(), output, is_error: Some(false) })
    };
    assert!(takes_the_place(vec![ask(), picture("2", true)], vec![ask(), picture("9", false)], &[]));
    // Hermes left only a note in one answer. This is no reason to take it for any other answer of that time.
    let new = || vec![ask(), answer("9", "a", "the whole answer")];
    assert!(!takes_the_place(vec![ask(), answer("2", "a", "cleared")], new(), &[]));
    // 0.1.8 stored the answer as text.
    let old = || vec![ask(), said("2", 1, "tool", text("cleared"))];
    assert!(takes_the_place(old(), new(), &[("2", "9")]));
    assert!(!takes_the_place(old(), new(), &[]));
}

#[test]
fn a_call_that_an_older_reader_did_not_understand_needs_the_same_id() {
    let calls = |id: &str, call: &str, name: &str, files: &[&str]| {
        said(id, 1, "assistant", ContentBlock::ToolCall {
            call_id: call.into(), native_id: Some(call.into()), name: name.into(),
            input: if name == "unknown" { serde_json::Value::Null } else { serde_json::json!({"path": "a.txt"}) },
            files: files.iter().map(|f| f.to_string()).collect(),
        })
    };
    let ask = || said("1", 0, "user", text("ask"));
    for (call, files, takes) in [("a", &[][..], true), ("a", &["a.txt"], true), ("b", &[], false), ("a", &["b.txt"], false)] {
        for id in ["2", "9"] {
            let old = vec![ask(), calls("2", "a", "unknown", files)];
            // An answer that comes first makes sure that the places differ.
            let new = vec![ask(), said("0", 0, "user", text("more")), calls(id, call, "read", &["a.txt"])];
            assert_eq!(takes_the_place(old, new, &[]), takes, "{call} {files:?} {id}");
        }
    }
}

/// Up to 0.1.8 Goose and Crush messages with only a picture or an error were stored with an empty text, hidden notes of
/// Goose as words of the user, and commands and errors of OpenCode not at all, so what follows has another number now.
#[test]
fn what_a_newer_reader_finds_in_a_replaced_database_is_no_other_chat() {
    let say = |id: &str, role: &str, words: &str| said(id, id.parse().unwrap(), role, text(words));
    let old = || vec![say("1", "user", "ask"), say("2", "assistant", ""), say("3", "user", "<turn-context>"), say("5", "assistant", "answer")];
    let error = || ContentBlock::Error { message: "timed out".into(), code: None };
    let picture = || ContentBlock::Attachment { reference: "/w/a.png".into(), mime_type: Some("image/png".into()), label: None };
    let command = || ContentBlock::ToolCall {
        call_id: "sh".into(), native_id: Some("sh".into()), name: "shell".into(), input: serde_json::json!({"command": "pwd"}), files: vec![],
    };
    let new = |found: ContentBlock| vec![
        say("1", "user", "ask"), said("2", 2, "assistant", found), say("3", "system", "<turn-context>"),
        said("4", 4, "assistant", command()), say("5", "assistant", "answer"), say("6", "user", "go on"),
    ];
    for found in [error(), picture(), text("some words")] {
        assert!(takes_the_place(old(), new(found.clone()), &[]), "{found:?}");
        // Another history has another time or other words, or a message is missing.
        let mut other_time = new(found.clone());
        other_time[1].at = Some(1);
        let mut other_words = new(found.clone());
        other_words[2].blocks = vec![text("<other>")];
        let mut other_role = new(found.clone());
        other_role[4].role = "system".into();
        let mut one_less = new(found);
        one_less.remove(4);
        for other in [other_time, other_words, other_role, one_less] {
            assert!(!takes_the_place(old(), other.clone(), &[]), "{other:?}");
        }
    }
}

/// What was taken back in a conversation is a session of its own since 0.1.9. It is kept out together with the
/// conversation, and then nothing is stored of it. The same file is tried again until it fits, and says so each time.
#[test]
fn a_part_that_never_came_in_does_not_stop_the_next_reading() {
    let archive = hermes();
    let ask = |words: &str| vec![said("1", 0, "user", text(words))];
    let old = two_sessions(1, ask("mine"));
    archive.import_batch(&old).unwrap();
    let with_back = |generation: u64, words: &str| {
        let mut b = two_sessions(generation, ask(words));
        let mut back = b.sessions[0].clone();
        let id = armillary_model::taken_back_id("1");
        back.session.id = stable_session_id(&b.source.store.id, &id);
        back.session.native_id = Some(id);
        back.session.parent_id = Some(b.sessions[0].session.id.clone());
        back.session.native_parent_id = Some("1".into());
        back.messages = vec![said("7", 3, "user", text("taken back"))];
        back.messages[0].seq = 1;
        back.messages[0].session_id = back.session.id.clone();
        back.messages[0].id = stable_message_id(&back.session.id, "7");
        b.sessions.push(back);
        b
    };
    let new = with_back(2, "theirs");
    for round in 0..4 {
        let outcome = archive.import_batch(&new).unwrap_or_else(|e| panic!("round {round}: {e}"));
        assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"), "round {round}");
        assert_eq!(outcome.refused.len(), 2, "round {round}");
        assert_eq!(archive.session_messages(&old.sessions[0].session.id).unwrap(), old.sessions[0].messages);
        assert_eq!(archive.stats().unwrap().sessions, 2, "round {round}");
        assert!(archive.needs_reading(&new.source.key()).unwrap(), "round {round}");
    }
    // A session that nobody left out is still no replay.
    let mut smuggled = new.clone();
    smuggled.sessions[2].session.native_parent_id = Some("2".into());
    assert!(archive.import_batch(&smuggled).is_err());
    // The own file is back.
    assert_eq!(archive.import_batch(&with_back(3, "mine")).unwrap().reason, None);
    assert_eq!(archive.stats().unwrap().sessions, 3);
}

/// A live state belongs to one session, so it comes in or stays out with it.
#[test]
fn a_live_state_goes_with_its_session() {
    let archive = hermes();
    let ask = |words: &str| vec![said("1", 0, "user", text(words))];
    archive.import_batch(&two_sessions(1, ask("mine"))).unwrap();
    let mut new = two_sessions(2, ask("theirs"));
    for s in &new.sessions {
        let id = s.session.id.clone();
        new.live_updates.push(LiveMutation { action: LiveAction::Update { value: live(&id, LiveState::Working) }, session_id: id });
    }
    assert_eq!(archive.import_batch(&new).unwrap().refused, [new.sessions[0].session.id.clone()]);
    assert_eq!(archive.live_list().unwrap().iter().map(|l| &l.session_id).collect::<Vec<_>>(), [&new.sessions[1].session.id]);
}

/// The archive asks for one more reading of a file when a session did not fit. When then none fits, the request stays.
#[test]
fn a_reading_that_no_session_fits_is_asked_for_again() {
    let archive = hermes();
    let reading = |generation: u64, one: &str, two: &str| {
        let mut b = two_sessions(generation, vec![said("1", 0, "user", text(one))]);
        b.sessions[1].messages[0].blocks = vec![text(two)];
        b
    };
    archive.import_batch(&reading(1, "mine", "mine")).unwrap();
    let key = reading(1, "", "").source.key();
    assert!(!archive.needs_reading(&key).unwrap());
    assert!(archive.import_batch(&reading(2, "theirs", "mine")).unwrap().applied);
    assert!(archive.needs_reading(&key).unwrap());
    for round in 0..3 {
        let outcome = archive.import_batch(&reading(3, "theirs", "theirs")).unwrap();
        assert_eq!((outcome.applied, outcome.reason.as_deref()), (false, Some("conflicting_sequence")), "round {round}");
        assert_eq!(outcome.refused.len(), 2, "round {round}");
        assert!(archive.needs_reading(&key).unwrap(), "round {round}");
        let notices = archive.recent_diagnostics(9).unwrap();
        assert!(notices.iter().any(|d| d.code == "conflict" && d.message.ends_with(": \"Test\", \"Test\"")), "{notices:?}");
    }
    assert_eq!(archive.search("mine", &Default::default()).unwrap().len(), 2);
    assert_eq!(archive.import_batch(&reading(4, "mine", "mine")).unwrap().reason, None);
    assert!(!archive.needs_reading(&key).unwrap());
}

/// One session of a file did not fit. Another file that has it changes, and then it fits, although its own file is the
/// same as before. Its live state comes with it, once, and never takes the place of a newer one.
#[test]
fn a_session_that_fits_later_gets_its_live_state() {
    let state = |b: &ImportBatch, n: usize, state: LiveState, observed_at: i64| {
        let id = b.sessions[n].session.id.clone();
        let value = Live { observed_at, ..live(&id, state) };
        LiveMutation { action: LiveAction::Update { value }, session_id: id }
    };
    const EARLIER: i64 = 1_700_000_000_100;
    for newer in [false, true] {
        let archive = hermes();
        let words = |words: &str| vec![said("1", 0, "user", text(words))];
        let other_file = |revision: u64, now: &str| {
            let mut b = two_sessions(1, words(now));
            b.sessions.truncate(1);
            b.source.source_path = "another".into();
            b.source.checkpoint.revision = revision;
            b.sessions[0].session.provenance = b.source.clone();
            b
        };
        archive.import_batch(&other_file(1, "old words")).unwrap();
        let mut file = two_sessions(1, words("new words"));
        file.live_updates = vec![state(&file, 0, LiveState::Working, EARLIER), state(&file, 1, LiveState::Working, EARLIER)];
        assert_eq!(archive.import_batch(&file).unwrap().refused, [file.sessions[0].session.id.clone()]);
        assert_eq!(archive.live_list().unwrap().len(), 1);

        let mut agrees = other_file(2, "new words");
        if newer {
            agrees.live_updates = vec![state(&agrees, 0, LiveState::Idle, EARLIER + 5)];
        }
        assert!(archive.import_batch(&agrees).unwrap().applied);
        assert!(archive.import_batch(&file).unwrap().applied);
        let now = || {
            let mut list: Vec<_> = archive.live_list().unwrap().into_iter().map(|l| (l.session_id, l.state)).collect();
            list.sort_by_key(|(id, _)| *id != file.sessions[0].session.id);
            list.into_iter().map(|(_, state)| state).collect::<Vec<_>>()
        };
        assert_eq!(now(), [if newer { LiveState::Idle } else { LiveState::Working }, LiveState::Working]);

        // What ends later does not come back with the same reading.
        let ended = Evidence { at: Some(EARLIER + 9), ..evidence("ended") };
        for s in &file.sessions {
            archive.live_update(&LiveMutation { session_id: s.session.id.clone(), action: LiveAction::Remove { evidence: ended.clone() } }).unwrap();
        }
        assert!(!archive.import_batch(&file).unwrap().applied);
        assert!(archive.live_list().unwrap().is_empty());
    }
}

/// Nothing of a smaller file came in. The importer notes it, so a later, longer reading is held against what is
/// stored, and does not pass for the first file that went on.
#[test]
fn a_smaller_reading_that_was_refused_is_remembered() {
    let ids = ["alpha", "beta", "epsilon"];
    let rows = |words: &[&str]| words.iter().enumerate().map(|(i, w)| said(&format!("{i}"), i as i64, "user", text(w))).collect::<Vec<_>>();
    for sessions in [1, 2] {
        let archive = hermes();
        let reading = |generation: u64, revision: u64, words: &[&str]| {
            let mut b = two_sessions(generation, rows(words));
            b.source.checkpoint.revision = revision;
            b.source.checkpoint.offset = words.len() as u64;
            b.source.file_identity = "the same file".into();
            b.sessions[1].messages[0].blocks = vec![text(words[1])];
            b.sessions.truncate(sessions);
            for s in &mut b.sessions {
                s.session.provenance = b.source.clone();
            }
            b
        };
        let first = reading(1, 1, &ids);
        archive.import_batch(&first).unwrap();
        let stays = |b: &ImportBatch| {
            let outcome = archive.import_batch(b);
            assert!(outcome.as_ref().is_ok_and(|o| !o.applied && o.refused.len() == sessions), "{outcome:?}");
            for s in &first.sessions {
                assert_eq!(archive.session_messages(&s.session.id).unwrap(), s.messages);
            }
        };
        let smaller = reading(2, 1, &["alpha", "other beta"]);
        // The second message is another one, not the same one with other words.
        let mut other_id = smaller.clone();
        for s in &mut other_id.sessions {
            let m = if s.messages.len() > 2 { &mut s.messages[0] } else { &mut s.messages[1] };
            m.native_id = Some("another".into());
            m.id = stable_message_id(&s.session.id, "another");
        }
        stays(&other_id);
        archive.remember_refused(&other_id.source).unwrap();
        assert!(archive.needs_reading(&first.source.key()).unwrap());
        stays(&other_id);
        stays(&other_id);
        let accepted = archive.source_checkpoint(&first.source.key()).unwrap().unwrap();
        assert_eq!((accepted.generation, accepted.checkpoint.revision), (2, 1));
        let mut grown = reading(2, 2, &["alpha", "other beta", "gamma", "delta"]);
        for s in &mut grown.sessions {
            s.messages[0].native_id = Some("another".into());
            s.messages[0].id = stable_message_id(&s.session.id, "another");
        }
        stays(&grown);
        // An older note changes nothing, and the first file is taken again.
        archive.remember_refused(&first.source).unwrap();
        let back = reading(3, 1, &["alpha", "beta", "epsilon", "zeta"]);
        assert!(archive.import_batch(&back).unwrap().applied);
        assert_eq!(archive.session_messages(&back.sessions[0].session.id).unwrap(), back.sessions[0].messages);
        assert!(!archive.needs_reading(&back.source.key()).unwrap());
    }
}
