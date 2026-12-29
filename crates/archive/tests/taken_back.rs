//! An agent leaves turns in its file that were taken back. They are kept next to the conversation, once.

mod common;

use common::*;
use orrery_archive::*;

/// The file at `path`: the messages 1 to `n`, each with a token, of which `back` were taken back. `named`: the
/// agent gives its messages an id.
fn read(path: &str, n: u32, back: &[u32], (generation, revision): (u64, u64), named: bool) -> ImportBatch {
    let mut b = batch(n, revision, "p");
    b.source.source_path = path.into();
    b.source.file_identity = format!("synthetic:{path}:{generation}");
    b.source.generation = generation;
    b.source.adapter_version = if back.is_empty() { "1" } else { "2" }.into();
    let whole = b.sessions.remove(0);
    let native = whole.session.native_id.clone().unwrap();
    for (id, parent, gone) in [(native.clone(), None, false), (taken_back_id(&native), Some(native), true)] {
        let mut part = whole.clone();
        let s = &mut part.session;
        s.provenance = b.source.clone();
        s.id = stable_session_id(&s.provenance.store.id, &id);
        s.native_id = Some(id);
        s.parent_id = parent.as_ref().map(|p| stable_session_id(&s.provenance.store.id, p));
        s.native_parent_id = parent;
        part.messages.retain(|m| back.contains(&m.seq) == gone);
        let mut counts = vec![];
        for m in &mut part.messages {
            m.session_id.clone_from(&s.id);
            m.native_id = m.native_id.take().filter(|_| named);
            m.id = normalized_message_id(&s.id, m.native_id.as_deref(), &b.source.key(), generation, m.seq);
            counts.push(UsageObservation {
                event_id: normalized_usage_id(&s.id, m.native_id.as_deref(), &b.source.key(), generation, m.seq),
                semantics: UsageSemantics::Delta,
                input_tokens: Some(1),
                output_tokens: Some(1),
                at: m.at,
            });
        }
        s.usage = Usage::from_observations(counts).unwrap();
        s.turns = part.messages.iter().filter(|m| m.role == "user").count() as u32;
        if !gone || !part.messages.is_empty() {
            b.sessions.push(part);
        }
    }
    b
}

/// What the conversation and the session next to it hold: the numbers of their messages, and their tokens.
fn held(archive: &Archive) -> Vec<(bool, Vec<u32>, Option<u64>)> {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut held: Vec<_> = page.items.iter()
        .map(|s| {
            let seqs = archive.session_messages(&s.id).unwrap().iter().map(|m| m.seq).collect();
            (s.native_parent_id.is_some(), seqs, s.usage.input_tokens)
        })
        .collect();
    held.sort();
    for n in 1..=archive.stats().unwrap().messages {
        assert_eq!(archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(), 1, "canary{n}");
    }
    held
}

#[test]
fn turns_the_archive_has_in_the_conversation_move_out_of_it() {
    for named in [true, false] {
        // The file goes on, is the same as before, or was replaced by one that says so.
        for (place, n) in [((1, 2), 7), ((1, 2), 6), ((2, 1), 7)] {
            let archive = archive();
            archive.import_batch(&read("a", 6, &[], (1, 1), named)).unwrap();
            let now = read("a", n, &[3, 4], place, named);
            assert!(archive.import_batch(&now).unwrap().applied, "{named} {place:?}");
            let left: Vec<u32> = (1..=n).filter(|i| ![3, 4].contains(i)).collect();
            let expected = [(false, left, Some(n as u64 - 2)), (true, vec![3, 4], Some(2))];
            assert_eq!(held(&archive), expected, "{named} {place:?}");
            assert!(!archive.import_batch(&now).unwrap().applied);
            assert_eq!(held(&archive), expected);
            assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
        }
    }
}

#[test]
fn an_older_copy_does_not_bring_them_back() {
    for named in [true, false] {
        for older_first in [true, false] {
            let archive = archive();
            let older = read("old", 4, &[], (1, 1), named);
            let now = read("new", 6, &[3, 4], (1, 1), named);
            for b in if older_first { [&older, &now] } else { [&now, &older] } {
                archive.import_batch(b).unwrap();
            }
            for _ in 0..2 {
                let expected = [(false, vec![1, 2, 5, 6], Some(4)), (true, vec![3, 4], Some(2))];
                assert_eq!(held(&archive), expected, "{named} {older_first}");
                archive.import_batch(&now).unwrap();
                archive.import_batch(&older).unwrap();
            }
            assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
        }
    }
}

#[test]
fn a_refused_file_moves_nothing() {
    let archive = archive();
    archive.import_batch(&read("a", 6, &[], (1, 1), false)).unwrap();
    let mut now = read("a", 6, &[3, 4], (2, 1), false);
    now.sessions[0].messages[0].blocks = vec![ContentBlock::Text { text: "another beginning".into() }];
    assert!(!archive.import_batch(&now).unwrap().applied);
    assert_eq!(held(&archive), [(false, vec![1, 2, 3, 4, 5, 6], Some(6))]);
    assert_eq!(archive.recent_diagnostics(9).unwrap()[0].code, "conflict");
}

/// Another computer's database can use the same number for another message. The words that are stored stay, and the
/// chat waits, also when the file is read again.
#[test]
fn a_taken_back_message_with_other_words_replaces_nothing() {
    for (role, at, words) in [(None, 0, "foreign3"), (Some("assistant"), 0, "canary3 synthetic message"), (None, 7, "canary3 synthetic message")] {
        let archive = archive();
        archive.import_batch(&read("a", 6, &[], (1, 1), true)).unwrap();
        let mut now = read("a", 6, &[3, 4], (2, 1), true);
        let m = &mut now.sessions[1].messages[0];
        m.blocks = vec![ContentBlock::Text { text: words.into() }];
        m.role = role.unwrap_or(&m.role).into();
        m.at = m.at.map(|t| t + at);
        now.sessions[1].session.turns = now.sessions[1].messages.iter().filter(|m| m.role == "user").count() as u32;
        for _ in 0..2 {
            let outcome = archive.import_batch(&now).unwrap();
            assert_eq!((outcome.applied, outcome.reason.as_deref()), (false, Some("conflicting_sequence")), "{words}");
            assert_eq!(outcome.refused.len(), 2);
            assert_eq!(held(&archive), [(false, vec![1, 2, 3, 4, 5, 6], Some(6))]);
        }
    }
    // The file that the words came from can write them anew.
    let archive = archive();
    archive.import_batch(&read("a", 6, &[], (1, 1), true)).unwrap();
    let mut now = read("a", 6, &[3, 4], (1, 2), true);
    now.sessions[1].messages[0].blocks = vec![ContentBlock::Text { text: "canary3 again".into() }];
    assert!(archive.import_batch(&now).unwrap().applied);
    assert_eq!(held(&archive), [(false, vec![1, 2, 5, 6], Some(4)), (true, vec![3, 4], Some(2))]);
}

/// Each message was once copied for every one that was taken back. The first import of the chat is the measure.
#[test]
fn a_long_chat_does_not_take_long() {
    let n = 5000;
    let archive = archive();
    let time = |b: &ImportBatch| {
        let start = std::time::Instant::now();
        assert!(archive.import_batch(b).unwrap().applied);
        start.elapsed()
    };
    let first = time(&read("a", n, &[], (1, 1), false));
    let back: Vec<u32> = (n / 2..n).collect();
    let second = time(&read("a", n, &back, (1, 2), false));
    assert!(second < first * 5, "{first:?}, then {second:?}");
}
