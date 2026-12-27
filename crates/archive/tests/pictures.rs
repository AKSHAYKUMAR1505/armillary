//! Up to 0.1.4 the data of pictures and documents in tool results was stored. Now it is left out, and that is the only
//! difference to an accepted message that a new reading may have.

mod common;

use common::*;
use orrery_archive::*;
use serde_json::{json, Value};

const DATA: &str = "PICTUREDATACANARY";

fn picture(data: Option<&str>) -> Value {
    let mut source = json!({"type": "base64", "media_type": "image/png"});
    if let Some(data) = data {
        source["data"] = data.into();
    }
    json!([
        {"type": "text", "text": "taken"},
        {"type": "image", "source": source},
        {"type": "document", "source": {"type": "content", "content": [{"type": "image", "source": source}]}}
    ])
}

/// Three messages, the second one with this tool result.
fn reading(output: Value, generation: u64) -> ImportBatch {
    let mut b = batch(3, 1, "p");
    b.sessions[0].messages[1].blocks = vec![
        ContentBlock::ToolCall { call_id: "c".into(), native_id: None, name: "Look".into(), input: json!({}), files: vec![] },
        ContentBlock::ToolResult { call_id: "c".into(), output, is_error: Some(false) },
    ];
    b.source.generation = generation;
    b.source.file_identity = format!("synthetic:inode:{generation}");
    b.source.adapter_version = generation.to_string();
    b.sessions[0].session.provenance = b.source.clone();
    b
}

fn moved(mut b: ImportBatch) -> ImportBatch {
    b.source.source_path = "renamed/session.jsonl".into();
    b.sessions[0].session.provenance = b.source.clone();
    b
}

fn hits(a: &Archive) -> usize {
    a.search(DATA, &SearchFilter::default()).unwrap().len()
}

/// Changes that are more than the missing data, each on a reading without it.
fn other_differences() -> Vec<(&'static str, ImportBatch)> {
    let change = |name, f: &dyn Fn(&mut Message)| {
        let mut b = reading(picture(None), 2);
        f(&mut b.sessions[0].messages[1]);
        (name, b)
    };
    let output = |name, f: &dyn Fn(&mut Value)| {
        change(name, &|m| {
            let ContentBlock::ToolResult { output, .. } = &mut m.blocks[1] else { unreachable!() };
            f(output);
        })
    };
    vec![
        output("another text", &|o| o[0]["text"] = "something else".into()),
        output("another type of picture", &|o| o[1]["source"]["media_type"] = "image/gif".into()),
        output("other data", &|o| o[1]["source"]["data"] = "OTHER".into()),
        output("the data of one picture only", &|o| o[1]["source"]["data"] = DATA.into()),
        output("no picture", &|o| drop(o.as_array_mut().unwrap().remove(1))),
        change("another role", &|m| m.role = "user".into()),
        change("another time", &|m| m.at = Some(1)),
        change("an error", &|m| {
            let ContentBlock::ToolResult { is_error, .. } = &mut m.blocks[1] else { unreachable!() };
            *is_error = Some(true);
        }),
        change("one block less", &|m| drop(m.blocks.remove(0))),
    ]
}

#[test]
fn a_replaced_file_takes_the_data_out() {
    let a = archive();
    a.import_batch(&reading(picture(Some(DATA)), 1)).unwrap();
    assert_eq!(hits(&a), 1, "control");
    let now = reading(picture(None), 2);
    assert!(a.import_batch(&now).unwrap().applied);
    assert_eq!(a.session_messages(&now.sessions[0].session.id).unwrap(), now.sessions[0].messages);
    assert_eq!((hits(&a), a.stats().unwrap().search_rows), (0, 4));
    assert_eq!(a.import_batch(&now).unwrap().reason.as_deref(), Some("replay"));
}

#[test]
fn any_other_difference_is_still_refused() {
    for (name, now) in other_differences() {
        for now in [now.clone(), moved(now)] {
            let a = archive();
            let before = reading(picture(Some(DATA)), 1);
            a.import_batch(&before).unwrap();
            let stats = a.stats().unwrap();
            let refused = a.import_batch(&now);
            assert!(matches!(&refused, Err(ArchiveError::Invalid(why)) if why.contains("accepted native event")), "{name}: {refused:?}");
            assert_eq!(a.session_messages(&before.sessions[0].session.id).unwrap(), before.sessions[0].messages, "{name}");
            assert_eq!((a.stats().unwrap(), hits(&a)), (stats, 1), "{name}");
        }
    }
}

/// Only what tool results held: the same shape in the input of a tool call was never left out.
#[test]
fn data_outside_a_tool_result_is_not_taken_for_a_picture() {
    let a = archive();
    let with_input = |input: Value, generation| {
        let mut b = reading(picture(None), generation);
        let ContentBlock::ToolCall { input: old, .. } = &mut b.sessions[0].messages[1].blocks[0] else { unreachable!() };
        *old = input;
        b
    };
    a.import_batch(&with_input(picture(Some(DATA)), 1)).unwrap();
    assert!(a.import_batch(&with_input(picture(None), 2)).is_err());
    assert_eq!(hits(&a), 1);
}

/// The accepted messages do not get data back either.
#[test]
fn a_reading_with_data_does_not_replace_one_without() {
    let a = archive();
    a.import_batch(&reading(picture(None), 1)).unwrap();
    assert!(a.import_batch(&reading(picture(Some(DATA)), 2)).is_err());
    assert_eq!(hits(&a), 0);
}

#[test]
fn the_file_that_was_moved_is_known_without_the_data() {
    let a = archive();
    let before = reading(picture(Some(DATA)), 1);
    a.import_batch(&before).unwrap();
    // Nothing new in it: the session stays with the old path, and the data goes all the same.
    let now = moved(reading(picture(None), 2));
    assert!(a.import_batch(&now).unwrap().applied);
    let id = &now.sessions[0].session.id;
    assert_eq!(a.get_session(id).unwrap().unwrap().provenance, before.source);
    assert_eq!(a.session_messages(id).unwrap(), now.sessions[0].messages);
    assert_eq!((hits(&a), a.stats().unwrap().search_rows), (0, 4));
}

/// Messages without an id of their own get new ids with every new file.
#[test]
fn messages_without_ids_are_known_without_the_data() {
    let without_ids = |mut b: ImportBatch| {
        let (key, generation) = (b.source.key(), b.source.generation);
        for m in &mut b.sessions[0].messages {
            m.native_id = None;
            m.id = normalized_message_id(&m.session_id, None, &key, generation, m.seq);
        }
        b
    };
    let now = without_ids(reading(picture(None), 2));
    for now in [now, without_ids(moved(reading(picture(None), 2)))] {
        let a = archive();
        a.import_batch(&without_ids(reading(picture(Some(DATA)), 1))).unwrap();
        assert!(a.import_batch(&now).unwrap().applied);
        assert_eq!((hits(&a), a.stats().unwrap().messages), (0, 3));
    }
}

/// A newer importer may count fewer records in the same file when it has every accepted message.
#[test]
fn a_smaller_count_without_the_data_is_no_truncation() {
    let newer = |b: ImportBatch| {
        let mut b = b;
        b.source.generation = 1;
        b.source.file_identity = "synthetic:inode:1".into();
        b.source.checkpoint.revision = 2;
        b.source.checkpoint.records = 1;
        b.sessions[0].session.provenance = b.source.clone();
        b
    };
    let a = archive();
    let before = reading(picture(Some(DATA)), 1);
    a.import_batch(&before).unwrap();
    let key = before.source.key();
    for (name, other) in other_differences().into_iter().filter(|(name, _)| *name != "another time") {
        assert!(!a.reading_holds_accepted(&key, 1, &newer(other.clone()).sessions).unwrap(), "{name}");
        assert!(a.import_batch(&newer(other)).is_err(), "{name}");
    }
    let now = newer(reading(picture(None), 2));
    assert!(a.reading_holds_accepted(&key, 1, &now.sessions).unwrap());
    assert!(a.import_batch(&now).unwrap().applied);
    assert_eq!(hits(&a), 0);
}

/// An older importer took a part of the session for one without an id. The session has all of it.
#[test]
fn a_misread_session_with_a_picture_is_taken_over() {
    let a = archive();
    let mut before = reading(picture(Some(DATA)), 1);
    let session = &mut before.sessions[0];
    session.session.native_id = None;
    session.session.id = normalized_session_id(&before.source.store.id, None, "session.jsonl");
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    a.import_batch(&before).unwrap();
    let mut now = reading(picture(None), 2);
    now.source.generation = 1;
    now.source.file_identity = before.source.file_identity.clone();
    now.source.checkpoint.revision = 2;
    now.sessions[0].session.provenance = now.source.clone();
    assert!(a.import_batch(&now).unwrap().applied);
    let stats = a.stats().unwrap();
    assert_eq!((stats.sessions, stats.messages, hits(&a)), (1, 3, 0));
}
