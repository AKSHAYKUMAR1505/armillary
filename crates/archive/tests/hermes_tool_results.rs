//! An archive written by the old Hermes reader takes the tool result links the new reader finds,
//! without doubles. Taken back rows move to a session of their own, and nothing already stored
//! is lost.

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

/// Build a reading of one Hermes session the way the reader now produces it: the conversation
/// without the taken back rows, and a second session with them. `back` lists the 1-based seq
/// numbers of the taken back messages.
fn hermes_reading(
    n: u32,
    back: &[u32],
    revision: u64,
    digest: &str,
) -> ImportBatch {
    let mut b = batch(n, revision, "p");
    b.source.adapter_version = "0.2.0-unverified".into();
    b.source.checkpoint.digest = digest.into();
    let whole = b.sessions.remove(0);
    let native = whole.session.native_id.clone().unwrap();
    let conv_id = whole.session.id.clone();

    // The conversation: messages not taken back.
    let mut conv = whole.clone();
    conv.session.provenance = b.source.clone();
    conv.messages.retain(|m| !back.contains(&m.seq));
    for (i, m) in conv.messages.iter_mut().enumerate() {
        m.seq = (i + 1) as u32;
        m.id = normalized_message_id(&conv_id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
    }
    conv.session.turns = conv.messages.iter().filter(|m| m.role == "user").count() as u32;

    // The taken back session: messages that were taken back.
    let mut back_session = whole.clone();
    let back_native = taken_back_id(&native);
    let back_id = stable_session_id(&b.source.store.id, &back_native);
    back_session.session.id = back_id.clone();
    back_session.session.native_id = Some(back_native);
    back_session.session.native_parent_id = Some(native.clone());
    back_session.session.parent_id = Some(conv_id.clone());
    back_session.session.provenance = b.source.clone();
    back_session.session.title = Some("Taken back turns".into());
    back_session.session.usage = Usage::default();
    back_session.messages.retain(|m| back.contains(&m.seq));
    for (i, m) in back_session.messages.iter_mut().enumerate() {
        m.seq = (i + 1) as u32;
        m.session_id = back_id.clone();
        m.id = normalized_message_id(&back_id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
    }
    back_session.session.turns = back_session.messages.iter().filter(|m| m.role == "user").count() as u32;

    b.sessions = vec![conv];
    if !back_session.messages.is_empty() {
        b.sessions.push(back_session);
    }
    b
}

/// What the archive holds: for each session, whether it is a taken back session, the native ids
/// of its messages, and its title.
fn held(archive: &Archive) -> Vec<(bool, Vec<String>, Option<String>)> {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut held: Vec<_> = page
        .items
        .iter()
        .map(|s| {
            let messages = archive.session_messages(&s.id).unwrap();
            let natives: Vec<String> = messages
                .iter()
                .map(|m| m.native_id.clone().unwrap_or_default())
                .collect();
            (s.native_parent_id.is_some(), natives, s.title.clone())
        })
        .collect();
    held.sort();
    held
}

/// The old reader (0.1.8) put the taken back rows in the conversation. The new reader keeps them
/// in a session of their own beside it. The archive takes the better reading at the next import:
/// the conversation without the taken back rows, the second session with them, every stored word
/// still there once. A second import changes nothing. A later rewind moves more rows over.
#[test]
fn an_old_archive_moves_taken_back_rows_to_a_session_of_their_own() {
    let archive = archive();

    // The old reading (0.1.8): all six messages in one conversation, two of them taken back.
    let mut old = batch(6, 1, "p");
    old.source.adapter_version = "0.1.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    let digest = old.source.checkpoint.digest.clone();
    archive.import_batch(&old).unwrap();
    for n in 1..=6 {
        assert_eq!(
            archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(),
            1,
            "canary{n} after old import"
        );
    }

    // The new reading: the same file, the conversation without rows 3 and 4, a second session
    // with them.
    let new = hermes_reading(6, &[3, 4], 2, &digest);
    assert!(archive.import_batch(&new).unwrap().applied);

    // Two sessions: the conversation with 4 messages, the taken back session with 2.
    let h = held(&archive);
    assert_eq!(h.len(), 2);
    let conv = h.iter().find(|(is_back, _, _)| !is_back).unwrap();
    let back = h.iter().find(|(is_back, _, _)| *is_back).unwrap();
    assert_eq!(conv.1.len(), 4);
    assert_eq!(back.1.len(), 2);

    // Every stored word is still there exactly once.
    for n in 1..=6 {
        assert_eq!(
            archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(),
            1,
            "canary{n}"
        );
    }

    // A second import of the same reading changes nothing.
    assert!(!archive.import_batch(&new).unwrap().applied);
    assert_eq!(held(&archive), h);

    // A later rewind moves more rows over: now rows 5 and 6 are also taken back.
    let newer = hermes_reading(6, &[3, 4, 5, 6], 3, &digest);
    assert!(archive.import_batch(&newer).unwrap().applied);
    let h2 = held(&archive);
    let conv2 = h2.iter().find(|(is_back, _, _)| !is_back).unwrap();
    let back2 = h2.iter().find(|(is_back, _, _)| *is_back).unwrap();
    assert_eq!(conv2.1.len(), 2);
    assert_eq!(back2.1.len(), 4);
    for n in 1..=6 {
        assert_eq!(
            archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(),
            1,
            "canary{n} after rewind"
        );
    }
}

/// A reading of one Hermes session with rows 1 to `n` as its messages, the way the reader
/// emits it: `conv` lists the row ids in the conversation, `back` the row ids in the taken back
/// session. Rows 1 and 2 are two copies of one logical message and share their words.
fn display_reading(
    n: u32,
    conv: &[u32],
    back: &[u32],
    revision: u64,
    digest: &str,
    adapter: &str,
) -> ImportBatch {
    let mut b = batch(n, revision, "p");
    b.source.adapter_version = adapter.into();
    b.source.checkpoint.digest = digest.into();
    let whole = b.sessions.remove(0);
    let native = whole.session.native_id.clone().unwrap();
    let conv_id = whole.session.id.clone();
    let message = |row: u32| {
        let mut m = whole.messages[(row - 1) as usize].clone();
        m.native_id = Some(row.to_string());
        // Copies of one logical message carry the same words: rows 1 and 2 share canary1.
        let words = if row == 2 { 1 } else { row };
        m.blocks = vec![ContentBlock::Text {
            text: format!("canary{words}"),
        }];
        m
    };

    let mut c = whole.clone();
    c.session.provenance = b.source.clone();
    c.messages = conv.iter().map(|&row| message(row)).collect();
    for (i, m) in c.messages.iter_mut().enumerate() {
        m.seq = (i + 1) as u32;
        m.id = normalized_message_id(&conv_id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
    }
    c.session.turns = c.messages.iter().filter(|m| m.role == "user").count() as u32;

    let mut sessions = vec![c];
    if !back.is_empty() {
        let mut t = whole.clone();
        let back_native = taken_back_id(&native);
        let back_id = stable_session_id(&b.source.store.id, &back_native);
        t.session.id = back_id.clone();
        t.session.native_id = Some(back_native);
        t.session.native_parent_id = Some(native.clone());
        t.session.parent_id = Some(conv_id.clone());
        t.session.provenance = b.source.clone();
        t.session.title = Some("Taken back turns".into());
        t.session.usage = Usage::default();
        t.messages = back.iter().map(|&row| message(row)).collect();
        for (i, m) in t.messages.iter_mut().enumerate() {
            m.seq = (i + 1) as u32;
            m.session_id = back_id.clone();
            m.id = normalized_message_id(&back_id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
        }
        t.session.turns = t.messages.iter().filter(|m| m.role == "user").count() as u32;
        sessions.push(t);
    }
    b.sessions = sessions;
    b
}

/// The first taken back reading put every removed row in the taken back session, including a
/// compaction original that has a live copy: the logical message was stored twice, in two
/// sessions. The display reading emits the logical message once, the live row, in the
/// conversation, and only what is really gone from the display in the taken back session. An
/// archive the first reading filled takes the better reading at the next import, with nothing
/// lost, mixed or doubled.
#[test]
fn an_archive_the_first_taken_back_reading_filled_takes_the_display_reading() {
    let archive = archive();
    let digest = stable_id("checkpoint", &["display-reading-a"]);

    // The first reading: conversation rows 2 and 4, taken back rows 1 and 3. Row 1 is the
    // compaction original of row 2 (same words), row 3 a turn really taken back.
    let old = display_reading(4, &[2, 4], &[1, 3], 1, &digest, "0.2.0-unverified");
    archive.import_batch(&old).unwrap();
    // The fault the review found: canary1 is stored twice, in two sessions.
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 2);

    // The display reading of the same file: the logical message of rows 1 and 2 shows once, the
    // live row 2, in the conversation; only row 3 is taken back.
    let new = display_reading(4, &[2, 4], &[3], 2, &digest, "0.3.0-unverified");
    assert!(archive.import_batch(&new).unwrap().applied);

    // Two sessions: the conversation with rows 2 and 4, the taken back session with row 3 only.
    let h = held(&archive);
    assert_eq!(h.len(), 2);
    let conv = h.iter().find(|(is_back, _, _)| !is_back).unwrap();
    let back = h.iter().find(|(is_back, _, _)| *is_back).unwrap();
    assert_eq!(conv.1, vec!["2".to_string(), "4".to_string()]);
    assert_eq!(back.1, vec!["3".to_string()]);

    // Every stored word is still there exactly once (rows 1 and 2 share canary1).
    for n in [1, 3, 4] {
        assert_eq!(
            archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(),
            1,
            "canary{n}"
        );
    }

    // A second import of the same reading changes nothing.
    assert!(!archive.import_batch(&new).unwrap().applied);
    assert_eq!(held(&archive), h);
}
