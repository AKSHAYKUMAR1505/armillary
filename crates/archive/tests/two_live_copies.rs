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
fn an_older_archive_with_an_emptied_copy_reads_live_copies_again() {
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
            conn.execute_batch("DROP TABLE read_again").unwrap();
        }
        let archive = Archive::open(&path).unwrap();
        assert_eq!(archive.schema_version().unwrap(), 5);
        assert!(archive.needs_reading(&b.source.key()).unwrap());
        assert!(archive.import_batch(&b).unwrap().applied);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        let before = archive.stats().unwrap();
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.stats().unwrap(), before);
    }
}

/// The old writer advances the checkpoint and replaces a session with an
/// empty snapshot. It knows nothing about the existing read_again table.
fn old_write(path: &std::path::Path, a: &ImportBatch, short: &ImportBatch) {
    let mut db = rusqlite::Connection::open(path).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "INSERT INTO sources(source_key,store_id,source_path,provenance,tombstoned)
         VALUES(?1,?2,?3,?4,0) ON CONFLICT(source_key) DO UPDATE SET provenance=excluded.provenance,tombstoned=0",
        rusqlite::params![a.source.key(), a.source.store.id, a.source.source_path,
                          serde_json::to_string(&short.source).unwrap()],
    ).unwrap();
    tx.execute("UPDATE sessions SET payload=?1",
        [serde_json::to_string(&short.sessions[0].session).unwrap()]).unwrap();
    tx.execute_batch("DELETE FROM messages; DELETE FROM search_index; DELETE FROM search_rows;").unwrap();
    tx.commit().unwrap();
}

#[test]
fn a_rewrite_by_an_older_build_is_noticed_while_this_one_stays_open() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive.db");
    let a = first(5, 5, 1, "a.jsonl", true);
    let b = first(5, 5, 1, "b.jsonl", true);
    let archive = Archive::open(&path).unwrap();
    archive.register_agent(&agent("test")).unwrap();
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();

    old_write(&path, &a, &first(0, 6, 2, "a.jsonl", true));
    assert_eq!(archive.stats().unwrap().messages, 0);

    // This version imports the next revision of the same file and replaces the checkpoint.
    assert!(archive.import_batch(&first(0, 7, 3, "a.jsonl", true)).unwrap().applied);
    assert!(archive.needs_reading(&b.source.key()).unwrap());
    assert!(archive.import_batch(&b).unwrap().applied);
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
    assert!(!archive.needs_reading(&b.source.key()).unwrap());
}

#[test]
fn a_rewrite_by_an_older_build_queues_the_copy_again_once() {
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
        }
        assert!(!Archive::open(&path).unwrap().needs_reading(&b.source.key()).unwrap());

        old_write(&path, &a, &short);
        {
            let archive = Archive::open(&path).unwrap();
            assert_eq!(archive.schema_version().unwrap(), 5);
            assert_eq!(archive.stats().unwrap().messages, 0);
            assert!(!archive.needs_reading(&a.source.key()).unwrap());
            assert!(archive.needs_reading(&b.source.key()).unwrap());
            assert!(archive.import_batch(&b).unwrap().applied);
            assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
            assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
        }
        let archive = Archive::open(&path).unwrap();
        assert!(!archive.needs_reading(&b.source.key()).unwrap());
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
    }
}

#[test]
fn an_archive_with_an_existing_empty_reread_list_is_checked_on_upgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive.db");
    let b = first(5, 5, 1, "b.jsonl", false);
    {
        let archive = Archive::open(&path).unwrap();
        archive.register_agent(&agent("test")).unwrap();
        archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
        archive.import_batch(&b).unwrap();
        archive.import_batch(&first(2, 6, 2, "a.jsonl", false)).unwrap();
    }
    // State left when an older writer shortened a session after 0.1.6 had run.
    rusqlite::Connection::open(&path).unwrap().execute_batch(
        "DROP TRIGGER remember_source_update; DROP TABLE unchecked_sources; DELETE FROM read_again;"
    ).unwrap();
    let archive = Archive::open(&path).unwrap();
    assert!(archive.needs_reading(&b.source.key()).unwrap());
    assert!(archive.import_batch(&b).unwrap().applied);
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
    drop(archive);
    assert!(!Archive::open(&path).unwrap().needs_reading(&b.source.key()).unwrap());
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

fn continued(n: usize, ids: bool) -> ImportBatch {
    let mut next = first(n, n + 4, n as u64, "a.jsonl", ids);
    for i in 2..n {
        say(&mut next, i, &format!("fresh{}", i + 1));
        if ids {
            let m = &mut next.sessions[0].messages[i];
            let native = format!("new-{}", m.seq);
            m.id = stable_message_id(&m.session_id, &native);
            m.native_id = Some(native);
        }
    }
    next
}

fn check_continuation(ids: bool) {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", ids);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
    archive.import_batch(&b).unwrap();
    let short = first(2, 6, 2, "a.jsonl", ids);
    archive.import_batch(&short).unwrap();
    archive.import_batch(&b).unwrap();
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
    for n in [3, 4] {
        let next = continued(n, ids);
        let result = archive.import_batch(&next).unwrap();
        assert!(result.applied, "{result:?}");
        let id = &next.sessions[0].session.id;
        assert_eq!(archive.get_session(id).unwrap().unwrap().provenance, next.source);
        assert_eq!(archive.source_totals(&next.source.key()).unwrap(), (1, n as u32));
        assert_eq!(archive.source_totals(&b.source.key()).unwrap(), (1, 5 - n as u32));
        let mut expected = next.sessions[0].messages.clone();
        expected.extend_from_slice(&b.sessions[0].messages[n..]);
        assert_eq!(archive.session_messages(id).unwrap(), expected);
        assert_eq!(found(&archive, &format!("fresh{n}")), 1);
        assert_eq!(found(&archive, &format!("canary{n}")), 0);
        for replay in [&next, &b] {
            assert_eq!(archive.import_batch(replay).unwrap().reason.as_deref(), Some("replay"));
        }
    }
    // A new file contains the four messages the agent actually wrote, plus a fifth.
    let mut replacement = continued(5, ids);
    replacement.source.generation = 2;
    replacement.source.file_identity = "synthetic:replacement".into();
    revision(&mut replacement, 1);
    if !ids {
        replacement = nameless(replacement);
    }
    assert!(archive.import_batch(&replacement).unwrap().applied);
    assert_eq!(found(&archive, "fresh5"), 1);
    assert_eq!(found(&archive, "canary5"), 0);
    assert_eq!(archive.session_messages(&replacement.sessions[0].session.id).unwrap(), replacement.sessions[0].messages);
    assert_eq!(archive.import_batch(&replacement).unwrap().reason.as_deref(), Some("replay"));
    assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
}

#[test]
fn the_short_file_keeps_writing_without_message_ids() {
    check_continuation(false);
}

#[test]
fn the_short_file_keeps_writing_with_message_ids() {
    check_continuation(true);
}

#[test]
fn both_copies_get_shorter_in_either_order() {
    for ids in [true, false] {
        for lengths in [(2, 3), (3, 2), (2, 2)] {
            for backup_first in [true, false] {
                let archive = archive();
                let old = first(5, 5, 1, "b.jsonl", ids);
                archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
                archive.import_batch(&old).unwrap();
                let a = first(lengths.0, 6, 2, "a.jsonl", ids);
                let b = first(lengths.1, 6, 2, "b.jsonl", ids);
                if backup_first {
                    archive.import_batch(&b).unwrap();
                }
                archive.import_batch(&a).unwrap();
                assert!(archive.needs_reading(&b.source.key()).unwrap());
                archive.import_batch(&b).unwrap();
                assert!(!archive.needs_reading(&b.source.key()).unwrap());
                assert!(!archive.needs_reading(&a.source.key()).unwrap());
                let id = &a.sessions[0].session.id;
                // When the longer copy changed since its last read it takes over.
                // An unchanged, requested replay supplies only the missing messages.
                let moved = !backup_first && lengths.1 > lengths.0;
                let owner = if moved { &b } else { &a };
                assert_eq!(archive.get_session(id).unwrap().unwrap().provenance, owner.source);
                let mut expected = owner.sessions[0].messages.clone();
                expected.extend(b.sessions[0].messages.iter().skip(expected.len()).cloned());
                assert_eq!(archive.session_messages(id).unwrap(), expected);
                assert_eq!(archive.import_batch(&a).unwrap().reason.as_deref(), Some("replay"));
                assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
            }
        }
    }
}

#[test]
fn a_backup_shortened_after_recovery_replaces_only_its_own_tail() {
    for ids in [true, false] {
        let archive = archive();
        let b = first(5, 5, 1, "b.jsonl", ids);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        let a = first(2, 6, 2, "a.jsonl", ids);
        archive.import_batch(&a).unwrap();
        archive.import_batch(&b).unwrap();
        for n in [3, 1] {
            let backup = first(n, 9 - n, (6 - n) as u64, "b.jsonl", ids);
            assert!(archive.import_batch(&backup).unwrap().applied);
            let id = &a.sessions[0].session.id;
            assert_eq!(archive.get_session(id).unwrap().unwrap().provenance, a.source);
            assert_eq!(archive.session_messages(id).unwrap().len(), n.max(2));
            assert_eq!(archive.import_batch(&a).unwrap().reason.as_deref(), Some("replay"));
            assert_eq!(archive.import_batch(&backup).unwrap().reason.as_deref(), Some("replay"));
        }
        assert!(archive.import_batch(&continued(3, ids)).unwrap().applied);
    }
}

#[test]
fn upgrading_after_the_owner_went_on_does_not_retry_a_divergent_backup() {
    for ids in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("archive.db");
        let b = first(5, 5, 1, "b.jsonl", ids);
        let next = continued(3, ids);
        {
            let archive = Archive::open(&path).unwrap();
            archive.register_agent(&agent("test")).unwrap();
            archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
            archive.import_batch(&b).unwrap();
            archive.import_batch(&first(2, 6, 2, "a.jsonl", ids)).unwrap();
            archive.import_batch(&next).unwrap();
        }
        rusqlite::Connection::open(&path).unwrap().execute_batch(
            "DROP TABLE read_again; DROP INDEX idx_restored; ALTER TABLE messages DROP COLUMN restored;"
        ).unwrap();
        let archive = Archive::open(&path).unwrap();
        assert!(archive.needs_reading(&b.source.key()).unwrap());
        archive.import_batch(&b).unwrap();
        assert!(!archive.needs_reading(&b.source.key()).unwrap());
        assert_eq!(archive.session_messages(&next.sessions[0].session.id).unwrap(), next.sessions[0].messages);
        assert_eq!(archive.import_batch(&next).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        assert!(archive.import_batch(&continued(4, ids)).unwrap().applied);
        assert_eq!(found(&archive, "fresh4"), 1);
    }
}

/// A middle message can disappear or a summary can replace the beginning.
fn nonprefix_rewrite(ids: bool, summary: bool, fewer: bool) -> ImportBatch {
    let mut changed = first(5, 6, 2, "a.jsonl", ids);
    if summary {
        say(&mut changed, 0, "summary");
        if fewer {
            changed.sessions[0].messages.remove(1);
        }
    } else {
        changed.sessions[0].messages.remove(2);
    }
    let session = &mut changed.sessions[0];
    session.session.turns = session.messages.iter().filter(|m| m.role == "user").count() as u32;
    let n = session.messages.len();
    count(changed, n)
}

fn refused_rewrite_preserves_live_copy(ids: bool, changed: ImportBatch) {
    let archive = archive();
    let a = count(first(5, 5, 1, "a.jsonl", ids), 5);
    let b = count(first(5, 5, 1, "b.jsonl", ids), 5);
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();
    let id = &a.sessions[0].session.id;
    let before = archive.get_session(id).unwrap();
    let stats = archive.stats().unwrap();
    for _ in 0..2 {
        let outcome = archive.import_batch(&changed).unwrap();
        assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"), "{outcome:?}");
        assert!(!outcome.applied);
        assert_eq!(outcome.refused, [id.clone()]);
        assert!(archive.diagnostics(&a.source.key()).unwrap().iter().any(|d| d.code == "conflicting_sequence"));
        assert_eq!(archive.source_checkpoint(&a.source.key()).unwrap(), Some(a.source.clone()));
        assert_eq!(archive.source_checkpoint(&b.source.key()).unwrap(), Some(b.source.clone()));
        assert_eq!(archive.get_session(id).unwrap(), before);
        assert_eq!(archive.session_messages(id).unwrap(), a.sessions[0].messages);
        assert_eq!(archive.stats().unwrap(), stats);
        assert_eq!(tokens(&archive), 50);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        assert_eq!(found(&archive, "summary"), 0);
        assert!(!archive.needs_reading(&b.source.key()).unwrap());
        for old in [&b, &a] {
            assert_eq!(archive.import_batch(old).unwrap().reason.as_deref(), Some("replay"));
        }
        assert_eq!(archive.session_messages(id).unwrap(), a.sessions[0].messages);
        assert_eq!(tokens(&archive), 50);
    }
}

#[test]
fn dropping_a_middle_message_is_not_a_prefix_rewrite() {
    for ids in [true, false] {
        refused_rewrite_preserves_live_copy(ids, nonprefix_rewrite(ids, false, true));
    }
}

#[test]
fn a_summary_with_fewer_or_as_many_messages_cannot_replace_a_live_copy() {
    for ids in [true, false] {
        for fewer in [true, false] {
            refused_rewrite_preserves_live_copy(ids, nonprefix_rewrite(ids, true, fewer));
        }
    }
}

/// The number of messages can stay the same while the last one is still being written.
#[test]
fn a_last_message_that_grows_is_no_rewrite() {
    for ids in [true, false] {
        let archive = archive();
        let a = count(first(5, 5, 1, "a.jsonl", ids), 5);
        let b = count(first(5, 5, 1, "b.jsonl", ids), 5);
        archive.import_batch(&a).unwrap();
        archive.import_batch(&b).unwrap();
        let mut next = count(first(5, 6, 2, "a.jsonl", ids), 5);
        let ContentBlock::Text { text } = &mut next.sessions[0].messages[4].blocks[0] else { panic!("text") };
        text.push_str(" and the rest");
        let id = &next.sessions[0].session.id;
        let outcome = archive.import_batch(&next).unwrap();
        assert!(outcome.applied, "ids {ids}: {outcome:?}");
        assert_eq!(archive.session_messages(id).unwrap(), next.sessions[0].messages);
        assert_eq!(found(&archive, "rest"), 1);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        assert_eq!(tokens(&archive), 50);
        assert_eq!(archive.import_batch(&next).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn a_shorter_or_differently_timed_last_message_is_still_refused() {
    for ids in [true, false] {
        let mut shorter = count(first(5, 6, 2, "a.jsonl", ids), 5);
        say(&mut shorter, 4, "canary5");
        refused_rewrite_preserves_live_copy(ids, shorter);
        let mut different_time = count(first(5, 6, 2, "a.jsonl", ids), 5);
        say(&mut different_time, 4, "canary5 synthetic message and the rest");
        different_time.sessions[0].messages[4].at = Some(1_700_000_100_000);
        refused_rewrite_preserves_live_copy(ids, different_time);
    }
}

/// A newer reader of the same file can sort all the old messages differently.
fn reordered_reading(ids: bool) -> ImportBatch {
    let mut next = count(first(5, 6, 2, "a.jsonl", ids), 5);
    next.source.adapter_version = "2".into();
    next.sessions[0].session.provenance = next.source.clone();
    let messages = &mut next.sessions[0].messages;
    messages.swap(1, 2);
    (messages[1].seq, messages[2].seq) = (2, 3);
    if ids { next } else { nameless(next) }
}

#[test]
fn a_new_reader_can_reorder_the_messages_of_a_live_copy() {
    for ids in [true, false] {
        let archive = archive();
        let a = count(first(5, 5, 1, "a.jsonl", ids), 5);
        let b = count(first(5, 5, 1, "b.jsonl", ids), 5);
        archive.import_batch(&a).unwrap();
        archive.import_batch(&b).unwrap();
        let next = reordered_reading(ids);
        let id = &next.sessions[0].session.id;
        let outcome = archive.import_batch(&next).unwrap();
        assert!(outcome.applied, "ids {ids}: {outcome:?}");
        assert_eq!(archive.session_messages(id).unwrap(), next.sessions[0].messages);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        assert_eq!(tokens(&archive), 50);
        assert_eq!(archive.import_batch(&next).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn a_reordered_reading_that_loses_words_is_still_refused() {
    for ids in [true, false] {
        let mut changed = reordered_reading(ids);
        say(&mut changed, 4, "summary");
        refused_rewrite_preserves_live_copy(ids, changed);
    }
}

#[test]
fn a_file_alone_can_still_replace_its_messages() {
    for ids in [true, false] {
        for deleted in [true, false] {
            for (summary, fewer) in [(false, true), (true, true), (true, false)] {
                let archive = archive();
                let a = count(first(5, 5, 1, "a.jsonl", ids), 5);
                archive.import_batch(&a).unwrap();
                if deleted {
                    let b = count(first(5, 5, 1, "b.jsonl", ids), 5);
                    archive.import_batch(&b).unwrap();
                    archive.confirm_source_deleted(&ConfirmedSourceDeletion {
                        source: b.source,
                        evidence: evidence("confirmed_source_deletion"),
                    }).unwrap();
                }
                let changed = nonprefix_rewrite(ids, summary, fewer);
                let id = &a.sessions[0].session.id;
                assert!(archive.import_batch(&changed).unwrap().applied);
                assert_eq!(archive.source_checkpoint(&a.source.key()).unwrap(), Some(changed.source.clone()));
                assert_eq!(archive.session_messages(id).unwrap(), changed.sessions[0].messages);
                let n = changed.sessions[0].messages.len();
                assert_eq!(archive.stats().unwrap().messages, n as u64);
                // Deleting a previously shared copy retains its accepted token counts.
                assert_eq!(tokens(&archive), if deleted { 50 } else { n as u64 * 10 });
                assert_eq!(found(&archive, "summary"), usize::from(summary));
                assert_eq!(archive.import_batch(&changed).unwrap().reason.as_deref(), Some("replay"));
            }
        }
    }
}

#[test]
fn a_shared_file_can_be_read_again_with_the_same_messages() {
    let archive = archive();
    let a = count(first(5, 5, 1, "a.jsonl", false), 5);
    let b = count(first(5, 5, 1, "b.jsonl", false), 5);
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();
    let next = count(first(5, 6, 2, "a.jsonl", false), 5);
    assert!(archive.import_batch(&next).unwrap().applied);
    assert_eq!(archive.source_checkpoint(&a.source.key()).unwrap(), Some(next.source));
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
}

#[test]
fn only_the_rewritten_session_is_refused() {
    let archive = archive();
    let a = count(first(5, 5, 1, "a.jsonl", true), 5);
    let b = count(first(5, 5, 1, "b.jsonl", true), 5);
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();
    let mut changed = nonprefix_rewrite(true, false, true);
    let mut other = first(1, 6, 2, "a.jsonl", true).sessions.remove(0);
    other.session.provenance = changed.source.clone();
    other.session.native_id = Some("other".into());
    other.session.id = stable_session_id(&changed.source.store.id, "other");
    for m in &mut other.messages {
        m.session_id = other.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
        m.blocks = vec![ContentBlock::Text { text: "unrelated".into() }];
    }
    changed.sessions.push(other.clone());
    let outcome = archive.import_batch(&changed).unwrap();
    assert!(outcome.applied);
    assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"));
    assert_eq!(outcome.refused, [a.sessions[0].session.id.clone()]);
    assert_eq!(archive.session_messages(&a.sessions[0].session.id).unwrap(), a.sessions[0].messages);
    assert_eq!(archive.session_messages(&other.session.id).unwrap(), other.messages);
    assert_eq!(archive.stats().unwrap().messages, 6);
    assert_eq!(tokens(&archive), 50);
    assert_eq!(found(&archive, "unrelated"), 1);
}

#[test]
fn only_a_complete_reread_consumes_the_request_even_if_refused() {
    for status in [ReadStatus::Failed, ReadStatus::Incomplete, ReadStatus::Complete] {
        let archive = archive();
        let mut b = first(5, 5, 1, "b.jsonl", false);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
        archive.import_batch(&b).unwrap();
        archive.import_batch(&first(2, 6, 2, "a.jsonl", false)).unwrap();
        assert!(archive.needs_reading(&b.source.key()).unwrap());
        let accepted = b.source.clone();
        let incomplete = status != ReadStatus::Complete;
        if incomplete {
            b.read_status = status;
            assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("incomplete"));
        } else {
            b.source.checkpoint.digest = stable_id("checkpoint", &["different"]);
            revision(&mut b, 1);
            assert!(matches!(archive.import_batch(&b), Err(ArchiveError::Invalid(_))));
        }
        assert_eq!(archive.needs_reading(&b.source.key()).unwrap(), incomplete);
        assert_eq!(archive.source_checkpoint(&b.source.key()).unwrap(), Some(accepted));
        assert_eq!(words(&archive), [1, 1, 0, 0, 0, 0]);
        if incomplete {
            b.read_status = ReadStatus::Complete;
            assert!(archive.import_batch(&b).unwrap().applied);
            assert!(!archive.needs_reading(&b.source.key()).unwrap());
            assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        }
    }
}

#[test]
fn a_released_build_can_tombstone_a_noted_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive.db");
    let b = first(5, 5, 1, "b.jsonl", false);
    {
        let archive = Archive::open(&path).unwrap();
        archive.register_agent(&agent("test")).unwrap();
        archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
        archive.import_batch(&b).unwrap();
        archive.import_batch(&first(2, 6, 2, "a.jsonl", false)).unwrap();
        assert!(archive.needs_reading(&b.source.key()).unwrap());
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DELETE FROM source_sessions WHERE source_key=?1", [b.source.key()]).unwrap();
    db.execute("UPDATE sources SET tombstoned=1 WHERE source_key=?1", [b.source.key()]).unwrap();
    drop(db);
    let archive = Archive::open(&path).unwrap();
    assert!(!archive.needs_reading(&b.source.key()).unwrap());
    assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("stale"));
}

#[test]
fn restored_rows_do_not_set_the_append_checkpoint() {
    for ids in [true, false] {
        let archive = archive();
        let b = first(5, 5, 1, "b.jsonl", ids);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        let short = first(2, 6, 2, "a.jsonl", ids);
        archive.import_batch(&short).unwrap();
        archive.import_batch(&b).unwrap();
        let mut append = continued(3, ids);
        append.mode = ImportMode::Append { from: short.source.checkpoint };
        append.sessions[0].messages.drain(..2);
        assert!(archive.import_batch(&append).unwrap().applied);
        assert_eq!(found(&archive, "fresh3"), 1);
        assert_eq!(words(&archive), [1, 1, 0, 1, 1, 0]);
        assert_eq!(archive.import_batch(&append).unwrap().reason.as_deref(), Some("replay"));
        assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn repeated_recovery_counts_each_usage_record_once() {
    for ids in [true, false] {
        let counted = |batch: ImportBatch, n: usize| {
            let mut batch = count(batch, n);
            if !ids {
                let s = &mut batch.sessions[0].session;
                for (i, o) in s.usage.observations.iter_mut().enumerate() {
                    o.event_id = normalized_usage_id(&s.id, None, &batch.source.key(), 1, i as u32 + 1);
                }
            }
            batch
        };
        let archive = archive();
        let b = counted(first(5, 5, 1, "b.jsonl", ids), 5);
        archive.import_batch(&counted(first(5, 5, 1, "a.jsonl", ids), 5)).unwrap();
        archive.import_batch(&b).unwrap();
        for n in [3, 2] {
            let a = counted(first(n, 9 - n, (5 - n) as u64, "a.jsonl", ids), n);
            assert!(archive.import_batch(&a).unwrap().applied);
            assert!(archive.import_batch(&b).unwrap().applied);
            assert_eq!(tokens(&archive), 50);
            assert_eq!(archive.import_batch(&a).unwrap().reason.as_deref(), Some("replay"));
            assert_eq!(archive.import_batch(&b).unwrap().reason.as_deref(), Some("replay"));
        }
        let mut next = counted(continued(4, ids), 4);
        let s = &mut next.sessions[0].session;
        for o in &mut s.usage.observations[2..] {
            o.event_id = stable_id("new-usage", &[&o.event_id]);
            o.input_tokens = Some(7);
        }
        s.usage = Usage::from_observations(s.usage.observations.clone()).unwrap();
        assert!(archive.import_batch(&next).unwrap().applied);
        assert_eq!(tokens(&archive), 64);
        assert_eq!(archive.import_batch(&next).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn a_backup_from_another_importer_cannot_erase_an_earlier_generations_counts() {
    let archive = archive();
    let a = |n, size, generation, rev, tokens| {
        let mut b = from_file(first(n, size, rev, "a.jsonl", false), "a.jsonl", "2");
        b.source.generation = generation;
        revision(&mut b, rev);
        let mut b = nameless(count(b, tokens));
        let usage = &mut b.sessions[0].session.usage;
        for (i, o) in usage.observations.iter_mut().enumerate() {
            o.at = Some(1_700_000_000_000 + i as i64);
        }
        b
    };
    let backup = count(first(5, 5, 1, "b.jsonl", false), 5);
    archive.import_batch(&a(5, 5, 1, 1, 5)).unwrap();
    archive.import_batch(&backup).unwrap();
    // The replacement has all the messages but only two usage records.
    archive.import_batch(&a(5, 5, 2, 1, 2)).unwrap();
    let short = a(2, 6, 2, 2, 2);
    archive.import_batch(&short).unwrap();
    assert_eq!(tokens(&archive), 50);
    assert!(archive.import_batch(&backup).unwrap().applied);
    assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
    assert!(archive.import_batch(&a(3, 7, 2, 3, 2)).unwrap().applied);
    assert_eq!(tokens(&archive), 50);
}

fn cumulative(mut b: ImportBatch) -> ImportBatch {
    let s = &mut b.sessions[0];
    let observations = s.messages.iter().map(|m| UsageObservation {
        event_id: normalized_usage_id(&s.session.id, None, &b.source.key(), b.source.generation, m.seq),
        semantics: UsageSemantics::Cumulative,
        input_tokens: Some(10 * u64::from(m.seq)),
        output_tokens: Some(u64::from(m.seq)),
        at: m.at,
    });
    s.session.usage = Usage::from_observations(observations.collect()).unwrap();
    b
}

#[test]
fn two_copies_with_running_totals_allow_the_owner_to_replay() {
    let archive = archive();
    let a = cumulative(first(5, 5, 1, "a.jsonl", false));
    let b = cumulative(first(5, 5, 1, "b.jsonl", false));
    let c = cumulative(first(5, 5, 1, "c.jsonl", false));
    let short = cumulative(first(2, 6, 2, "a.jsonl", false));
    for reading in [&a, &b, &c, &short, &b, &c] {
        assert!(archive.import_batch(reading).unwrap().applied);
    }
    for _ in 0..2 {
        assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
        let session = archive.get_session(&a.sessions[0].session.id).unwrap().unwrap();
        assert_eq!(session.usage.observations.len(), 5);
        assert_eq!(session.usage.input_tokens, Some(50));
        assert_eq!(session.usage.output_tokens, Some(5));
    }
}

#[test]
fn a_second_restore_repairs_a_missing_source_link() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive.db");
    let archive = Archive::open(&path).unwrap();
    archive.register_agent(&agent("test")).unwrap();
    let b = first(5, 5, 1, "b.jsonl", false);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&first(3, 6, 2, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    let short = first(2, 7, 3, "a.jsonl", false);
    archive.import_batch(&short).unwrap();
    // The request and the two recovered rows still identify the copy.
    rusqlite::Connection::open(&path).unwrap().execute(
        "DELETE FROM source_sessions WHERE source_key=?1", [b.source.key()],
    ).unwrap();
    assert!(archive.import_batch(&b).unwrap().applied);
    assert_eq!(archive.source_totals(&b.source.key()).unwrap(), (1, 3));
    archive.confirm_source_deleted(&ConfirmedSourceDeletion {
        source: short.source,
        evidence: evidence("confirmed_source_deletion"),
    }).unwrap();
    assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
}

#[test]
fn two_requested_copies_cannot_mix_different_messages_at_one_position() {
    let archive = archive();
    let b = first(4, 4, 1, "b.jsonl", false);
    archive.import_batch(&first(4, 4, 1, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    let mut revised = first(5, 5, 2, "a.jsonl", false);
    say(&mut revised, 3, "otherfour");
    archive.import_batch(&revised).unwrap();
    let mut c = first(5, 5, 1, "c.jsonl", false);
    say(&mut c, 3, "otherfour");
    archive.import_batch(&c).unwrap();
    let short = first(2, 6, 3, "a.jsonl", false);
    archive.import_batch(&short).unwrap();
    archive.import_batch(&b).unwrap();
    assert!(archive.needs_reading(&c.source.key()).unwrap());
    let outcome = archive.import_batch(&c).unwrap();
    assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"));
    assert_eq!(outcome.refused, [c.sessions[0].session.id.clone()]);
    assert_eq!(archive.diagnostics(&c.source.key()).unwrap()[0].code, "conflicting_sequence");
    assert!(!archive.needs_reading(&c.source.key()).unwrap());
    assert_eq!(words(&archive), [1, 1, 1, 1, 0, 0]);
    assert_eq!(found(&archive, "otherfour"), 0);
    assert_eq!(archive.import_batch(&short).unwrap().reason.as_deref(), Some("replay"));
}

fn grown_copy(ids: bool) -> ImportBatch {
    let mut b = cumulative(first(6, 7, 2, "b.jsonl", ids));
    let session = &mut b.sessions[0].session;
    session.title = Some("Continued elsewhere".into());
    session.status = "done".into();
    session.completion = Some(evidence("finished"));
    session.ended_at = Some(1_700_000_008_000);
    b
}

fn check_takeover(archive: &Archive, b: &ImportBatch) {
    let expected = &b.sessions[0];
    assert!(archive.import_batch(b).unwrap().applied);
    let session = archive.get_session(&expected.session.id).unwrap().unwrap();
    assert_eq!(session.provenance, b.source);
    assert_eq!(session, expected.session);
    assert_eq!(archive.session_messages(&session.id).unwrap(), expected.messages);
    assert_eq!(archive.source_totals(&b.source.key()).unwrap(), (1, 6));
    assert_eq!(words(archive), [1; 6]);
    assert_eq!(archive.import_batch(b).unwrap().reason.as_deref(), Some("replay"));
}

#[test]
fn a_growing_copy_takes_over_after_restoring_even_if_the_owner_was_deleted() {
    for ids in [true, false] {
        for deleted in [false, true] {
            let archive = archive();
            let b = cumulative(first(5, 5, 1, "b.jsonl", ids));
            let short = cumulative(first(2, 6, 2, "a.jsonl", ids));
            archive.import_batch(&cumulative(first(5, 5, 1, "a.jsonl", ids))).unwrap();
            archive.import_batch(&b).unwrap();
            archive.import_batch(&short).unwrap();
            archive.import_batch(&b).unwrap();
            if deleted {
                archive.confirm_source_deleted(&ConfirmedSourceDeletion {
                    source: short.source.clone(),
                    evidence: evidence("confirmed_source_deletion"),
                }).unwrap();
            }
            check_takeover(&archive, &grown_copy(ids));
        }
    }
}

#[test]
fn a_requested_copy_can_take_over_when_the_owner_is_already_deleted() {
    let archive = archive();
    let b = first(5, 5, 1, "b.jsonl", false);
    let short = first(2, 6, 2, "a.jsonl", false);
    archive.import_batch(&first(5, 5, 1, "a.jsonl", false)).unwrap();
    archive.import_batch(&b).unwrap();
    archive.import_batch(&short).unwrap();
    archive.confirm_source_deleted(&ConfirmedSourceDeletion {
        source: short.source,
        evidence: evidence("confirmed_source_deletion"),
    }).unwrap();
    assert!(archive.needs_reading(&b.source.key()).unwrap());
    assert!(archive.import_batch(&b).unwrap().applied);
    let id = &b.sessions[0].session.id;
    assert_eq!(archive.get_session(id).unwrap().unwrap().provenance, b.source);
    assert_eq!(archive.session_messages(id).unwrap(), b.sessions[0].messages);
}

#[test]
fn the_upgrade_request_does_not_hide_a_move_to_a_growing_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("archive.db");
    {
        let archive = Archive::open(&path).unwrap();
        archive.register_agent(&agent("test")).unwrap();
        for file in ["a.jsonl", "b.jsonl"] {
            archive.import_batch(&cumulative(first(5, 5, 1, file, false))).unwrap();
        }
    }
    rusqlite::Connection::open(&path).unwrap().execute_batch(
        "DROP TABLE read_again; DROP INDEX idx_restored; ALTER TABLE messages DROP COLUMN restored;"
    ).unwrap();
    let archive = Archive::open(&path).unwrap();
    let b = grown_copy(false);
    assert!(archive.needs_reading(&b.source.key()).unwrap());
    check_takeover(&archive, &b);
    assert!(!archive.needs_reading(&b.source.key()).unwrap());
}

#[test]
fn when_both_go_on_the_second_branch_is_refused_whole() {
    for ids in [true, false] {
        for copy_first in [true, false] {
            let archive = archive();
            let b = cumulative(first(5, 5, 1, "b.jsonl", ids));
            let short = cumulative(first(2, 6, 2, "a.jsonl", ids));
            archive.import_batch(&cumulative(first(5, 5, 1, "a.jsonl", ids))).unwrap();
            archive.import_batch(&b).unwrap();
            archive.import_batch(&short).unwrap();
            archive.import_batch(&b).unwrap();
            let a = cumulative(continued(3, ids));
            let b = grown_copy(ids);
            let (first, second) = if copy_first { (&b, &a) } else { (&a, &b) };
            assert!(archive.import_batch(first).unwrap().applied);
            let id = &a.sessions[0].session.id;
            let before = archive.get_session(id).unwrap();
            let messages = archive.session_messages(id).unwrap();
            let result = archive.import_batch(second).unwrap();
            assert_eq!(result.reason.as_deref(), Some("conflicting_sequence"));
            assert_eq!(archive.get_session(id).unwrap(), before);
            assert_eq!(archive.session_messages(id).unwrap(), messages);
            assert_eq!(found(&archive, "fresh3"), usize::from(!copy_first));
            assert_eq!(found(&archive, "canary6"), usize::from(copy_first));
            assert_eq!(archive.import_batch(first).unwrap().reason.as_deref(), Some("replay"));
        }
    }
}

#[test]
fn a_copy_that_goes_on_after_a_second_shortening_loses_nothing() {
    for ids in [true, false] {
        let archive = archive();
        let b = first(5, 5, 1, "b.jsonl", ids);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        archive.import_batch(&first(4, 6, 2, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        // Only the fifth message is left of the copy when it goes on.
        archive.import_batch(&first(1, 7, 3, "a.jsonl", ids)).unwrap();
        assert_eq!(words(&archive), [1, 0, 0, 0, 1, 0]);
        let more = first(6, 6, 2, "b.jsonl", ids);
        let result = archive.import_batch(&more).unwrap();
        assert!(result.applied, "{result:?}");
        assert_eq!(words(&archive), [1; 6]);
        let messages = archive.session_messages(&more.sessions[0].session.id).unwrap();
        assert_eq!(messages, more.sessions[0].messages);
        assert_eq!(archive.import_batch(&more).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn a_copy_can_finish_a_recovered_message_and_go_on() {
    for (ids, third) in [(true, false), (false, false), (true, true), (false, true)] {
        let archive = archive();
        let b = first(5, 5, 1, "b.jsonl", ids);
        let short = first(2, 6, 2, "a.jsonl", ids);
        archive.import_batch(&first(5, 5, 1, "a.jsonl", ids)).unwrap();
        archive.import_batch(&b).unwrap();
        if third {
            archive.import_batch(&first(5, 5, 1, "c.jsonl", ids)).unwrap();
        }
        archive.import_batch(&short).unwrap();
        archive.import_batch(&b).unwrap();
        let mut changed = first(6, 6, 2, "b.jsonl", ids);
        say(&mut changed, 4, "finishedfive");
        assert!(archive.import_batch(&changed).unwrap().applied);
        assert_eq!(words(&archive), [1, 1, 1, 1, 0, 1]);
        assert_eq!(found(&archive, "finishedfive"), 1);
        assert_eq!(archive.source_checkpoint(&b.source.key()).unwrap(), Some(changed.source.clone()));
        let messages = archive.session_messages(&changed.sessions[0].session.id).unwrap();
        assert_eq!(messages, changed.sessions[0].messages);
        // The older copies change nothing and are not asked for again.
        for path in ["a.jsonl", "c.jsonl"].into_iter().take(1 + usize::from(third)) {
            let old = if path == "a.jsonl" { short.clone() } else { first(5, 5, 1, path, ids) };
            assert!(!archive.import_batch(&old).unwrap().applied);
            assert!(!archive.needs_reading(&old.source.key()).unwrap());
        }
        assert_eq!(archive.session_messages(&changed.sessions[0].session.id).unwrap(), messages);
        assert_eq!(archive.import_batch(&changed).unwrap().reason.as_deref(), Some("replay"));
    }
}

#[test]
fn a_third_copy_keeps_what_the_restoring_copy_drops_later() {
    for ids in [true, false] {
        let archive = archive();
        let c = first(5, 5, 1, "c.jsonl", ids);
        for path in ["a.jsonl", "b.jsonl", "c.jsonl"] {
            archive.import_batch(&first(5, 5, 1, path, ids)).unwrap();
        }
        archive.import_batch(&first(2, 6, 2, "a.jsonl", ids)).unwrap();
        archive.import_batch(&first(5, 5, 1, "b.jsonl", ids)).unwrap();
        archive.import_batch(&c).unwrap();
        archive.import_batch(&first(4, 6, 2, "b.jsonl", ids)).unwrap();
        assert!(archive.needs_reading(&c.source.key()).unwrap());
        assert!(archive.import_batch(&c).unwrap().applied);
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
        for replay in [first(2, 6, 2, "a.jsonl", ids), first(4, 6, 2, "b.jsonl", ids), c.clone()] {
            assert_eq!(archive.import_batch(&replay).unwrap().reason.as_deref(), Some("replay"));
        }
        assert_eq!(words(&archive), [1, 1, 1, 1, 1, 0]);
    }
}
