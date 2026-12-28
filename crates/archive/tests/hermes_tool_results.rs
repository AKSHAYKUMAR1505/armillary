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
