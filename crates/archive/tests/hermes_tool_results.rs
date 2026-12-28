//! An archive written by the old Hermes reader takes the tool result links the new reader finds,
//! without doubles.

mod common;

use common::*;
use orrery_archive::*;

/// The old reading: the tool answer is a text block. The new reading: it is a ToolResult linked
/// to its call. Both readings use the same session id; only the blocks of one message change.
#[test]
fn an_old_archive_takes_the_tool_result_links_without_doubles() {
    let archive = archive();
    let mut old = batch(4, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    old.sessions[0].messages[1].blocks = vec![
        ContentBlock::Text { text: "I will read it.".into() },
        ContentBlock::ToolCall {
            call_id: "c1".into(),
            native_id: Some("c1".into()),
            name: "read_file".into(),
            input: serde_json::json!({"path": "a.txt"}),
            files: vec!["a.txt".into()],
        },
    ];
    old.sessions[0].messages[2].blocks = vec![ContentBlock::Text { text: "file contents here".into() }];
    archive.import_batch(&old).unwrap();
    assert_eq!(archive.search("file contents here", &Default::default()).unwrap().len(), 1);

    // The new reader sees the same file: the answer is linked to its call.
    let mut new = batch(4, 2, "p");
    new.source.adapter_version = "0.2.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages[1].blocks = old.sessions[0].messages[1].blocks.clone();
    new.sessions[0].messages[2].blocks = vec![ContentBlock::ToolResult {
        call_id: "c1".into(),
        output: serde_json::Value::String("file contents here".into()),
        is_error: None,
    }];
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.search("file contents here", &Default::default()).unwrap().len(), 1);

    // Every message is still there, exactly once, in one session.
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 4);
}

/// The old reader showed a tool call in the OpenAI function shape as unknown with null input.
/// The new reader reads its name and arguments. The archive takes the better reading at the next
/// import of the same file, with nothing lost, mixed or doubled.
#[test]
fn an_old_archive_takes_the_function_shape_tool_call_without_doubles() {
    let archive = archive();
    // The old reading: the call is unknown with null input (the old reader read only top-level
    // name, args or input, and the writer stores the OpenAI function shape).
    let mut old = batch(3, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    old.sessions[0].messages[1].blocks = vec![ContentBlock::ToolCall {
        call_id: "c1".into(),
        native_id: Some("c1".into()),
        name: "unknown".into(),
        input: serde_json::Value::Null,
        files: vec![],
    }];
    archive.import_batch(&old).unwrap();

    // The new reading: the same file, the call has its name and parsed arguments.
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "0.2.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages[1].blocks = vec![ContentBlock::ToolCall {
        call_id: "c1".into(),
        native_id: Some("c1".into()),
        name: "read_file".into(),
        input: serde_json::json!({"path": "a.txt"}),
        files: vec!["a.txt".into()],
    }];
    assert!(archive.import_batch(&new).unwrap().applied);

    // One session, three messages, the call read correctly exactly once.
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 3);
    let calls: Vec<_> = messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::ToolCall { name, input, .. } => Some((name, input)),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "read_file");
    assert_eq!(calls[0].1, &serde_json::json!({"path": "a.txt"}));
}

/// The old reader included rows that were taken back (active = 0 and not compacted) in the
/// conversation. The new reader leaves them out. The archive takes the better reading at the next
/// import of the same file. The taken back rows stay in the source database and in the older
/// generation of the archive; the accepted reading shows the conversation as Hermes itself shows
/// it.
#[test]
fn an_old_archive_takes_the_reading_without_taken_back_rows() {
    let archive = archive();
    // The old reading: four messages, two of them taken back.
    let mut old = batch(4, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    old.sessions[0].messages[1].blocks = vec![ContentBlock::Text { text: "taken back question".into() }];
    old.sessions[0].messages[2].blocks = vec![ContentBlock::Text { text: "taken back answer".into() }];
    archive.import_batch(&old).unwrap();
    assert_eq!(archive.search("taken back", &Default::default()).unwrap().len(), 2);

    // The new reading: the same file (same checkpoint records and digest), but the two taken back
    // rows are not in the conversation. The checkpoint still counts the file's rows; the reader
    // simply does not return the taken back ones.
    let mut new = batch(4, 2, "p");
    new.source.adapter_version = "0.2.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    // Keep only the first and last message (the live ones).
    new.sessions[0].messages = vec![
        new.sessions[0].messages[0].clone(),
        new.sessions[0].messages[3].clone(),
    ];
    // Renumber seq so the messages are sequential.
    for (i, m) in new.sessions[0].messages.iter_mut().enumerate() {
        m.seq = (i + 1) as u32;
    }
    assert!(archive.import_batch(&new).unwrap().applied);

    // The accepted reading has the two live messages, not the taken back ones.
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 2);
    assert!(archive.search("taken back", &Default::default()).unwrap().is_empty());
}
