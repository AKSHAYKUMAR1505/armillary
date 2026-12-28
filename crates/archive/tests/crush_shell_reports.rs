//! An archive written by the old Crush reader takes the shell commands and subagent reports the
//! new reader finds, without doubles.

mod common;

use common::*;
use orrery_archive::*;

/// The old reading ignored shell_command and sub_agent_report parts. The new reading shows them.
/// Both readings use the same session id; only the blocks of one message change.
#[test]
fn an_old_archive_takes_the_shell_commands_and_reports_without_doubles() {
    let archive = archive();
    let mut old = batch(3, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    // Message 2 (seq 2): the old reader ignored the shell command, so empty text.
    old.sessions[0].messages[1].blocks = vec![ContentBlock::Text { text: String::new() }];
    archive.import_batch(&old).unwrap();
    assert!(archive.search("pwd", &Default::default()).unwrap().is_empty());

    // The new reader sees the same file and finds the shell command.
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "0.2.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages[1].blocks = vec![
        ContentBlock::Code { code: "pwd".into(), language: Some("shell".into()) },
        ContentBlock::Text { text: "/blue".into() },
    ];
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.search("pwd", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("/blue", &Default::default()).unwrap().len(), 1);

    // Every message is still there, exactly once, in one session.
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 3);
}

/// The old reader broke ties on created_at by the random message id, so a message written later
/// in the same second could show first. The new reader breaks ties by rowid, the insertion order.
/// The archive takes the better reading at the next import of the same file.
#[test]
fn an_old_archive_takes_the_rowid_order_without_doubles() {
    let archive = archive();
    // The old reading: the message written second (smaller random UUID) shows before the one
    // written first (larger random UUID), because the old reader ordered by the random id.
    let mut old = batch(3, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    old.sessions[0].messages[0].blocks = vec![ContentBlock::Text { text: "written second".into() }];
    old.sessions[0].messages[1].blocks = vec![ContentBlock::Text { text: "written first".into() }];
    archive.import_batch(&old).unwrap();

    // The new reading: the same file, the messages in insertion order (rowid order).
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "0.2.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    new.sessions[0].messages[0].blocks = vec![ContentBlock::Text { text: "written first".into() }];
    new.sessions[0].messages[1].blocks = vec![ContentBlock::Text { text: "written second".into() }];
    assert!(archive.import_batch(&new).unwrap().applied);

    // The accepted reading has the messages in insertion order, each exactly once.
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 3);
    let texts: Vec<_> = messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let first = texts.iter().position(|t| *t == "written first");
    let second = texts.iter().position(|t| *t == "written second");
    assert!(first.is_some() && second.is_some());
    assert!(first.unwrap() < second.unwrap());
}
