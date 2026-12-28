//! An archive written by the released 0.1.8 reader keeps every word at the next import, also
//! when a compaction summary carrier has other words than the original it replaced. The
//! original stays in the conversation at its own place and the carrier follows at its own
//! place; no stored words are lost.

mod common;

use common::*;
use orrery_archive::*;

/// Build a reading of one Hermes session the way the reader emits it: `conv` lists the row ids
/// in the conversation, `back` the row ids in the taken back session. Each row's words are
/// given in `words`, indexed by row id (1-based).
fn reading(
    words: &[(u32, &str)],
    conv: &[u32],
    back: &[u32],
    revision: u64,
    digest: &str,
    adapter: &str,
) -> ImportBatch {
    let n = words.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut b = batch(n, revision, "p");
    b.source.adapter_version = adapter.into();
    b.source.checkpoint.digest = digest.into();
    let whole = b.sessions.remove(0);
    let native = whole.session.native_id.clone().unwrap();
    let conv_id = whole.session.id.clone();
    let message = |row: u32| {
        let mut m = whole.messages[(row - 1) as usize].clone();
        m.native_id = Some(row.to_string());
        let text = words
            .iter()
            .find(|(id, _)| *id == row)
            .map(|(_, w)| *w)
            .unwrap_or("");
        m.blocks = vec![ContentBlock::Text {
            text: text.to_string(),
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

/// What the archive holds: for each session, whether it is a taken back session, the native ids
/// of its messages, and the text of each message.
fn held(archive: &Archive) -> Vec<(bool, Vec<(String, String)>)> {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut held: Vec<_> = page
        .items
        .iter()
        .map(|s| {
            let messages = archive.session_messages(&s.id).unwrap();
            let entries: Vec<(String, String)> = messages
                .iter()
                .map(|m| {
                    let native = m.native_id.clone().unwrap_or_default();
                    let text = m
                        .blocks
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    (native, text)
                })
                .collect();
            (s.native_parent_id.is_some(), entries)
        })
        .collect();
    held.sort();
    held
}

/// The released 0.1.8 reader stored every physical row in the conversation: the compaction
/// original (active = 0, compacted = 1), the summary carrier with other words (active = 1), and
/// a live later message. The reviewed reader grouped the original and the carrier by their
/// shared message_uid and emitted only the carrier; the complete snapshot replace then deleted
/// the original words the archive already held. The fixed reader keeps the original at its own
/// place and the carrier at its own place, so every word the 0.1.8 archive held is still there.
#[test]
fn a_summary_carrier_with_other_words_keeps_the_original_words_the_archive_held() {
    let archive = archive();
    let digest = stable_id("checkpoint", &["summary-carrier-a"]);

    // The 0.1.8 reading: all three rows in one conversation. Row 1 is the compaction original
    // with the full words, row 2 the summary carrier with other words, row 3 a live message.
    let old = reading(
        &[
            (1, "full original canary words"),
            (2, "compact carrier canary words"),
            (3, "live later canary words"),
        ],
        &[1, 2, 3],
        &[],
        1,
        &digest,
        "0.1.8",
    );
    archive.import_batch(&old).unwrap();
    assert_eq!(archive.search("full original canary words", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("compact carrier canary words", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("live later canary words", &Default::default()).unwrap().len(), 1);

    // The fixed reading of the same file: the original and the carrier have other words, so
    // they are messages of their own. The original stays in the conversation at its own place
    // (it is compacted, still in the display set), the carrier follows at its own place.
    let new = reading(
        &[
            (1, "full original canary words"),
            (2, "compact carrier canary words"),
            (3, "live later canary words"),
        ],
        &[1, 2, 3],
        &[],
        2,
        &digest,
        "0.2.0-unverified",
    );
    assert!(archive.import_batch(&new).unwrap().applied);

    // Every word the 0.1.8 archive held is still there exactly once.
    assert_eq!(archive.search("full original canary words", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("compact carrier canary words", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("live later canary words", &Default::default()).unwrap().len(), 1);

    // One conversation session with all three messages, in row order.
    let h = held(&archive);
    assert_eq!(h.len(), 1);
    assert!(!h[0].0);
    let natives: Vec<_> = h[0].1.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(natives, ["1", "2", "3"]);

    // A second import of the same reading changes nothing.
    assert!(!archive.import_batch(&new).unwrap().applied);
    assert_eq!(held(&archive), h);
}

/// A growing chat imported three times: the first import, then the chat grows by one row, then
/// the unchanged bytes again. No word is doubled and none is lost.
#[test]
fn a_growing_chat_imported_three_times_has_no_double_and_no_loss() {
    let archive = archive();
    let digest = stable_id("checkpoint", &["growing-chat-a"]);

    // First import: two messages.
    let first = reading(
        &[(1, "canary one"), (2, "canary two")],
        &[1, 2],
        &[],
        1,
        &digest,
        "0.2.0-unverified",
    );
    archive.import_batch(&first).unwrap();
    assert_eq!(archive.search("canary one", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("canary two", &Default::default()).unwrap().len(), 1);

    // The chat grows by one row; the same file is read again.
    let second = reading(
        &[(1, "canary one"), (2, "canary two"), (3, "canary three")],
        &[1, 2, 3],
        &[],
        2,
        &digest,
        "0.2.0-unverified",
    );
    assert!(archive.import_batch(&second).unwrap().applied);
    for w in ["canary one", "canary two", "canary three"] {
        assert_eq!(archive.search(w, &Default::default()).unwrap().len(), 1, "{w}");
    }

    // The unchanged bytes are read a third time: a replay, not a second copy.
    let third = reading(
        &[(1, "canary one"), (2, "canary two"), (3, "canary three")],
        &[1, 2, 3],
        &[],
        3,
        &digest,
        "0.2.0-unverified",
    );
    assert!(!archive.import_batch(&third).unwrap().applied);
    for w in ["canary one", "canary two", "canary three"] {
        assert_eq!(archive.search(w, &Default::default()).unwrap().len(), 1, "{w} after replay");
    }
}
