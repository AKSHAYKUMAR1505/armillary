//! Two live files hold the same session, and one of them is read again with other content.

mod common;

use common::*;
use orrery_archive::*;

fn from_file(mut b: ImportBatch, path: &str, version: &str) -> ImportBatch {
    b.source.source_path = path.into();
    b.source.file_identity = format!("synthetic:{path}");
    b.source.adapter_version = version.into();
    for s in &mut b.sessions {
        s.session.provenance = b.source.clone();
    }
    b
}

fn say(b: &mut ImportBatch, index: usize, text: &str) {
    b.sessions[0].messages[index].blocks = vec![ContentBlock::Text { text: text.into() }];
}

fn found(a: &Archive, word: &str) -> usize {
    a.search(word, &Default::default()).unwrap().len()
}

#[test]
fn a_message_that_was_still_growing_is_updated_next_to_an_old_copy() {
    let archive = archive();
    let mut a = from_file(batch(3, 1, "p"), "a.jsonl", "1");
    say(&mut a, 2, "halfword");
    let mut b = from_file(batch(3, 1, "p"), "b.jsonl", "1");
    say(&mut b, 2, "halfword");
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();
    let mut next = from_file(batch(4, 2, "p"), "a.jsonl", "1");
    say(&mut next, 2, "halfword and the rest");
    let result = archive.import_batch(&next);
    assert!(result.as_ref().is_ok_and(|r| r.applied), "{result:?}");
    assert_eq!(archive.stats().unwrap().messages, 4);
    assert_eq!(found(&archive, "rest"), 1);
}

/// `b` as it is read from a file: message ids name the file and its generation.
fn nameless(mut b: ImportBatch) -> ImportBatch {
    for s in &mut b.sessions {
        for m in &mut s.messages {
            m.native_id = None;
            m.id = normalized_message_id(&s.session.id, None, &b.source.key(), b.source.generation, m.seq);
        }
    }
    b
}
/// The next read of the same file, with the first `n` messages of a session of `of`.
fn first(n: usize, of: usize, revision: u64, path: &str, ids: bool) -> ImportBatch {
    let mut b = from_file(batch(of as u32, revision, "p"), path, "1");
    b.sessions[0].messages.truncate(n);
    b.sessions[0].session.turns = n.div_ceil(2) as u32;
    if ids { b } else { nameless(b) }
}
fn words(a: &Archive) -> Vec<usize> {
    (1..=6).map(|n| found(a, &format!("canary{n}"))).collect()
}

#[test]
fn a_live_copy_brings_back_what_a_rewritten_file_lost() {
    for ids in [true, false] {
        let archive = archive();
        let b = first(5, 5, 1, "b.jsonl", ids);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        let short = first(2, 6, 2, "a.jsonl", ids);
        assert!(archive.import_batch(&short).unwrap().applied);
        assert!(archive.needs_reading(&b.source.key()).unwrap());
        assert!(archive.import_batch(&b).unwrap().applied, "b is accepted once more");
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        assert!(!archive.needs_reading(&b.source.key()).unwrap());
        let before = archive.stats().unwrap();
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.stats().unwrap(), before);
        // The rewritten file goes on.
        assert!(archive.import_batch(&first(6, 6, 7, "a.jsonl", ids)).unwrap().applied);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 1]);
    }
}

#[test]
fn a_rewritten_file_can_be_replaced_afterwards() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", false);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&first(2, 6, 2, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    let mut new = from_file(batch(6, 1, "p"), "a.jsonl", "1");
    new.source.generation = 2;
    new.source.file_identity = "synthetic:new".into();
    new.sessions[0].session.provenance = new.source.clone();
    let result = archive.import_batch(&nameless(new));
    assert!(result.as_ref().is_ok_and(|r| r.applied), "{result:?}");
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 1]);
}

#[test]
fn a_deleted_copy_brings_nothing_back() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", true);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", true)).unwrap();
    archive.import_batch(&b).unwrap();
    archive
        .confirm_source_deleted(&ConfirmedSourceDeletion {
            source: b.source.clone(),
            evidence: evidence("confirmed_source_deletion"),
        })
        .unwrap();
    archive.import_batch(&first(2, 6, 2, "a.jsonl", true)).unwrap();
    assert!(!archive.needs_reading(&b.source.key()).unwrap());
    assert_eq!(words(&archive), [1, 1, 0, 0, 0, 0]);
}

/// `n` counts of ten tokens in, one out, each with an id of the agent and no time.
fn count(mut b: ImportBatch, n: usize) -> ImportBatch {
    let source = b.source.clone();
    let session = &mut b.sessions[0].session;
    let observations = (0..n).map(|i| UsageObservation {
        event_id: normalized_usage_id(&session.id, Some(&format!("u{i}")), &source.key(), source.generation, i as u32 + 1),
        semantics: UsageSemantics::Delta,
        input_tokens: Some(10),
        output_tokens: Some(1),
        at: None,
    });
    session.usage = Usage::from_observations(observations.collect()).unwrap();
    b
}
fn tokens(a: &Archive) -> u64 {
    let page = a.sessions_query(&SessionFilter::default()).unwrap();
    page.items.iter().map(|s| s.usage.input_tokens.unwrap_or(0)).sum()
}

#[test]
fn the_tokens_come_back_with_the_messages() {
    let archive = archive();
    let b = count(first(5, 5, 1, "b.jsonl", true), 5);
    archive.import_batch(&count(first(5, 5, 1, "a.jsonl", true), 5)).unwrap();
    archive.import_batch(&b).unwrap();
    let short = count(first(2, 6, 2, "a.jsonl", true), 2);
    archive.import_batch(&short).unwrap();
    assert_eq!(tokens(&archive), 20);
    for _ in 0..3 {
        archive.import_batch(&b).unwrap();
        archive.import_batch(&short).unwrap();
        assert_eq!(tokens(&archive), 50);
    }
}

#[test]
fn a_copy_that_is_deleted_later_protects_nothing_for_good() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", false);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&first(2, 6, 2, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    archive
        .confirm_source_deleted(&ConfirmedSourceDeletion {
            source: b.source.clone(),
            evidence: evidence("confirmed_source_deletion"),
        })
        .unwrap();
    archive.import_batch(&first(6, 6, 3, "a.jsonl", false)).unwrap();
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 1]);
    archive.import_batch(&first(2, 7, 4, "a.jsonl", false)).unwrap();
    assert_eq!(words(&archive), [1, 1, 0, 0, 0, 0]);
}

#[test]
fn a_file_that_was_emptied_gets_its_messages_back_from_the_copy() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", true);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", true)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&first(0, 6, 2, "a.jsonl", true)).unwrap();
    archive.import_batch(&b).unwrap();
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
}

#[test]
fn a_schema_five_archive_with_an_emptied_copy_reads_live_copies_again() {
    for ids in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("archive.db");
        let a = first(5, 5, 1, "a.jsonl", ids);
        let b = first(5, 5, 1, "b.jsonl", ids);
        let short = first(0, 6, 2, "a.jsonl", ids);
        {
            let archive = Archive::open(&path).unwrap();
            archive.register_agent(&agent("test")).unwrap();
            archive.import_batch(&a).unwrap();
            archive.import_batch(&b).unwrap();
            archive.import_batch(&short).unwrap();
            assert_eq!(archive.stats().unwrap().messages, 0);
        }
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("DROP TABLE read_again; PRAGMA user_version=5").unwrap();
        }
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.schema_version().unwrap(), 6);
        assert!(archive.needs_reading(&b.source.key()).unwrap());
        assert!(archive.import_batch(&b).unwrap().applied);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        let before = archive.stats().unwrap();
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.stats().unwrap(), before);
    }
}

#[test]
fn deleting_a_noted_source_clears_its_reread_request() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", true);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", true)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&first(2, 6, 2, "a.jsonl", true)).unwrap();
    assert!(archive.needs_reading(&b.source.key()).unwrap());
    archive.confirm_source_deleted(&ConfirmedSourceDeletion {
        source: b.source.clone(),
        evidence: evidence("confirmed_source_deletion"),
    }).unwrap();
    assert!(!archive.needs_reading(&b.source.key()).unwrap());
    assert_eq!(words(&archive), [1, 1, 0, 0, 0, 0]);
    assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("stale"));
}
