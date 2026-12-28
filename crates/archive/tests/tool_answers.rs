//! A reader that knows more, or a tool that answered since, adds to a message. The file is still the same history.

mod common;

use common::*;
use orrery_archive::*;

/// The file at `path`, about one call of a tool. An earlier reader did not know its id nor its answer.
fn read(path: &str, (generation, revision): (u64, u64), answered: bool, last: &str) -> ImportBatch {
    let mut b = batch(4, revision, "p");
    b.source.source_path = path.into();
    b.source.file_identity = format!("synthetic:{path}:{generation}");
    b.source.generation = generation;
    b.source.adapter_version = if answered { "2" } else { "1" }.into();
    let s = &mut b.sessions[0];
    s.session.provenance = b.source.clone();
    s.messages[1].blocks.push(ContentBlock::ToolCall {
        call_id: if answered { "c".into() } else { format!("{path} 2") },
        native_id: answered.then(|| "c".into()),
        name: "look".into(),
        input: "sky".into(),
        files: vec![],
    });
    let answer = ContentBlock::ToolResult { call_id: "c".into(), output: "cerulean".into(), is_error: None };
    s.messages[2].role = "tool".into();
    s.messages[2].blocks = vec![answer.clone()];
    if answered {
        s.messages[1].blocks.push(answer);
    } else {
        s.messages.remove(2);
    }
    s.messages.last_mut().unwrap().blocks = vec![ContentBlock::Text { text: last.into() }];
    for m in &mut s.messages {
        m.native_id = None;
        m.id = normalized_message_id(&s.session.id, None, &b.source.key(), generation, m.seq);
    }
    s.session.turns = s.messages.iter().filter(|m| m.role == "user").count() as u32;
    b
}
fn stored(archive: &Archive) -> Vec<Vec<ContentBlock>> {
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    assert_eq!(sessions.len(), 1);
    archive.session_messages(&sessions[0].id).unwrap().into_iter().map(|m| m.blocks).collect()
}
fn blocks(b: &ImportBatch) -> Vec<Vec<ContentBlock>> {
    b.sessions[0].messages.iter().map(|m| m.blocks.clone()).collect()
}

#[test]
fn the_reading_with_the_answer_takes_over() {
    // From the file itself, from one that took its place, and from where it was moved to.
    for (path, place) in [("a", (1, 2)), ("a", (2, 1)), ("moved", (1, 1))] {
        let archive = archive();
        archive.import_batch(&read("a", (1, 1), false, "end")).unwrap();
        let now = read(path, place, true, "end");
        for applied in [true, false] {
            assert_eq!(archive.import_batch(&now).unwrap().applied, applied, "{path} {place:?}");
            assert_eq!(stored(&archive), blocks(&now), "{path} {place:?}");
        }
        assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
    }
}

#[test]
fn a_copy_without_the_answer_adds_nothing() {
    let archive = archive();
    let now = read("a", (1, 1), true, "end");
    archive.import_batch(&now).unwrap();
    archive.import_batch(&read("older", (1, 1), false, "end")).unwrap();
    assert_eq!(stored(&archive), blocks(&now));
    assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
}

#[test]
fn other_words_are_still_refused() {
    for (path, place) in [("a", (2, 1)), ("moved", (1, 1))] {
        let archive = archive();
        let before = read("a", (1, 1), false, "end");
        archive.import_batch(&before).unwrap();
        assert!(!archive.import_batch(&read(path, place, true, "another end")).unwrap().applied);
        assert_eq!(stored(&archive), blocks(&before));
        assert_eq!(archive.recent_diagnostics(9).unwrap()[0].code, "conflict");
    }
}
