//! Token counts of a session that several files, or several states of one file, have in part.

mod common;

use common::*;
use orrery_archive::*;
use rusqlite::params;

fn input(event: &str, tokens: u64, at: i64) -> UsageObservation {
    UsageObservation {
        event_id: event.into(),
        semantics: UsageSemantics::Delta,
        input_tokens: Some(tokens),
        output_tokens: None,
        at: Some(1_700_000_000_000 + at),
    }
}

fn cumulative_input(event: &str, tokens: u64, at: i64) -> UsageObservation {
    UsageObservation {
        semantics: UsageSemantics::Cumulative,
        ..input(event, tokens, at)
    }
}

fn set_usage(b: &mut ImportBatch, observations: Vec<UsageObservation>) {
    b.sessions[0].session.usage = Usage::from_observations(observations).unwrap();
}

fn input_total(archive: &Archive, b: &ImportBatch) -> Option<u64> {
    let id = &b.sessions[0].session.id;
    archive.get_session(id).unwrap().unwrap().usage.input_tokens
}

/// Archives written while schema 4 was current could have one `earlier_usage` row per copy. A later
/// ordinary read must use all of them; picking one row and forgetting the others loses accepted counts.
#[test]
fn every_earlier_usage_row_of_a_schema_4_archive_still_counts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let mut first = batch(3, 1, "p");
    set_usage(
        &mut first,
        vec![
            input("copy-a", 5, 1),
            input("copy-z", 6, 2),
            input("current", 7, 3),
        ],
    );
    let session_id = first.sessions[0].session.id.clone();
    {
        let archive = Archive::open(&path).unwrap();
        archive.register_agent(&agent("test")).unwrap();
        assert!(archive.import_batch(&first).unwrap().applied);
    }

    let row = |event: &str, tokens: u64, at: i64| {
        serde_json::json!({
            "adapter_version": "1",
            "observations": [{
                "event_id": event,
                "semantics": "delta",
                "input_tokens": tokens,
                "output_tokens": null,
                "at": 1_700_000_000_000_i64 + at
            }]
        })
        .to_string()
    };
    let conn = rusqlite::Connection::open(&path).unwrap();
    // Give the rows real source/session links, as the composite foreign key of schema 4 required.
    let mut copy_a = first.source.clone();
    copy_a.source_path = "copy-a.jsonl".into();
    let mut copy_z = first.source.clone();
    copy_z.source_path = "copy-z.jsonl".into();
    for (source, event, tokens, at) in [(&copy_a, "copy-a", 5, 1), (&copy_z, "copy-z", 6, 2)] {
        conn.execute(
            "INSERT INTO sources(source_key,store_id,source_path,provenance,tombstoned) VALUES(?1,?2,?3,?4,0)",
            params![
                source.key(),
                source.store.id,
                source.source_path,
                serde_json::to_string(source).unwrap()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_sessions(source_key,session_id) VALUES(?1,?2)",
            params![source.key(), session_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earlier_usage(source_key,session_id,payload) VALUES(?1,?2,?3)",
            params![source.key(), session_id, row(event, tokens, at)],
        )
        .unwrap();
    }
    drop(conn);

    let archive = Archive::open(&path).unwrap();
    let mut next = first.clone();
    revision(&mut next, 2);
    // The next complete read of the live file has only its own count. The two counts kept apart
    // from the copies must be added to it, as they were before schema 5.
    set_usage(&mut next, vec![input("current", 7, 3)]);
    assert!(archive.import_batch(&next).unwrap().applied);
    assert_eq!(input_total(&archive, &next), Some(18));
}

/// A backup generation can miss the last running total. An append to that backup is later in its own
/// file, but it does not contain the missing total, so it must not make that older total disappear.
#[test]
fn an_append_after_a_replacement_does_not_lower_a_running_total() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    set_usage(
        &mut first,
        vec![
            cumulative_input("u100", 100, 9_000),
            cumulative_input("u200", 200, 10_000),
        ],
    );
    assert!(archive.import_batch(&first).unwrap().applied);

    let mut backup = first.clone();
    backup.source.generation = 2;
    backup.source.file_identity = "synthetic:inode:2".into();
    revision(&mut backup, 1);
    set_usage(&mut backup, vec![cumulative_input("u100", 100, 9_000)]);
    assert!(archive.import_batch(&backup).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(200));

    let mut append = batch(4, 2, "p");
    append.source.generation = 2;
    append.source.file_identity = "synthetic:inode:2".into();
    append.sessions[0].session.provenance = append.source.clone();
    append.mode = ImportMode::Append {
        from: backup.source.checkpoint.clone(),
    };
    append.sessions[0].messages.drain(..3);
    // The clock was set back before this append. Order, not the clock, makes it later in generation 2;
    // generation 1 still has the later time and the higher running total.
    set_usage(&mut append, vec![cumulative_input("u150", 150, 5_000)]);
    assert!(archive.import_batch(&append).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(200));
    assert_eq!(
        archive.import_batch(&append).unwrap().reason.as_deref(),
        Some("replay")
    );
}

/// A running total can be written again with another time after the clock is set back. When the new
/// file reaches the other file's last total and goes past it, the new file is the later one.
#[test]
fn a_total_that_reappears_with_another_time_still_orders_two_files() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    set_usage(
        &mut first,
        vec![
            cumulative_input("old-100", 100, 9_000),
            cumulative_input("old-200", 200, 10_000),
        ],
    );
    assert!(archive.import_batch(&first).unwrap().applied);

    let mut backup = first.clone();
    backup.source.generation = 2;
    backup.source.file_identity = "synthetic:inode:2".into();
    revision(&mut backup, 1);
    set_usage(&mut backup, vec![cumulative_input("new-100", 100, 9_000)]);
    assert!(archive.import_batch(&backup).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(200));

    let mut grown = backup.clone();
    revision(&mut grown, 2);
    // The clock was set back before the file went on. The total 200 is the same point in the
    // cumulative stream even though its time is not the one the first file wrote.
    set_usage(
        &mut grown,
        vec![
            cumulative_input("new-100", 100, 9_000),
            cumulative_input("new-200", 200, 100),
            cumulative_input("new-250", 250, 200),
        ],
    );
    assert!(archive.import_batch(&grown).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(250));
    assert_eq!(
        archive.import_batch(&grown).unwrap().reason.as_deref(),
        Some("replay")
    );
}

fn new_generation(first: &ImportBatch, observations: Vec<UsageObservation>) -> ImportBatch {
    let mut next = first.clone();
    next.source.generation = 2;
    next.source.file_identity = "synthetic:inode:2".into();
    revision(&mut next, 1);
    set_usage(&mut next, observations);
    next
}

fn appended(to: &ImportBatch, count: u32, revision: u64, observations: Vec<UsageObservation>) -> ImportBatch {
    let mut append = batch(count, revision, "p");
    append.source.generation = to.source.generation;
    append.source.file_identity = to.source.file_identity.clone();
    append.sessions[0].session.provenance = append.source.clone();
    append.mode = ImportMode::Append { from: to.source.checkpoint.clone() };
    append.sessions[0].messages.drain(..count as usize - 1);
    set_usage(&mut append, observations);
    append
}

fn untimed(o: UsageObservation) -> UsageObservation {
    UsageObservation { at: None, ..o }
}

/// What the replacing file wrote itself is never taken for a count of the file before it.
#[test]
fn an_append_keeps_every_count_of_the_file_it_belongs_to() {
    let total = cumulative_input;
    let (a, b) = (total("a", 100, 900), total("b", 200, 1_000));
    let cases = [
        (vec![a.clone(), b.clone()], vec![a.clone(), b.clone(), total("e", 250, 3)], total("f", 260, 4), 260),
        (vec![a.clone(), b.clone()], vec![a.clone(), b.clone(), untimed(total("e", 250, 0))], untimed(total("f", 260, 0)), 260),
        (vec![a.clone(), b.clone()], vec![a.clone(), b.clone()], total("f", 260, 4), 260),
        (vec![a.clone(), b.clone()], vec![a], total("f", 260, 4), 260),
        (vec![untimed(input("a", 5, 0)), untimed(input("b", 6, 0))], vec![untimed(input("a", 5, 0))], untimed(input("c", 5, 0)), 16),
    ];
    for (index, (first_usage, second_usage, part, expected)) in cases.into_iter().enumerate() {
        let archive = archive();
        let mut first = batch(3, 1, "p");
        set_usage(&mut first, first_usage);
        assert!(archive.import_batch(&first).unwrap().applied);
        let second = new_generation(&first, second_usage);
        assert!(archive.import_batch(&second).unwrap().applied);
        let append = appended(&second, 4, 2, vec![part]);
        assert!(archive.import_batch(&append).unwrap().applied);
        assert_eq!(input_total(&archive, &first), Some(expected), "case {index}");
        assert_eq!(archive.import_batch(&append).unwrap().reason.as_deref(), Some("replay"), "case {index}");
    }
}

/// A backup that goes on past the last total of the file before it is the later one, also when it never wrote
/// that total itself and the clock was set back.
#[test]
fn a_file_that_goes_past_the_last_total_is_later_than_the_clock_says() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    let a = cumulative_input("a", 100, 900);
    set_usage(&mut first, vec![a.clone(), cumulative_input("b", 200, 1_000)]);
    assert!(archive.import_batch(&first).unwrap().applied);
    let mut second = new_generation(&first, vec![a.clone()]);
    assert!(archive.import_batch(&second).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(200));
    revision(&mut second, 2);
    set_usage(&mut second, vec![a, cumulative_input("c", 250, 3)]);
    assert!(archive.import_batch(&second).unwrap().applied);
    assert_eq!(input_total(&archive, &first), Some(250));
}

/// Repeating an earlier observation must not change its position or the last running total.
#[test]
fn an_append_repeating_an_earlier_alias_can_be_replayed() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    let earlier = cumulative_input("earlier-200", 200, 200);
    let low = cumulative_input("current-100", 100, 100);
    let high = cumulative_input("current-200", 200, 200);
    set_usage(&mut first, vec![earlier.clone()]);
    assert!(archive.import_batch(&first).unwrap().applied);
    let second = new_generation(&first, vec![low.clone(), high.clone()]);
    assert!(archive.import_batch(&second).unwrap().applied);
    let append = appended(&second, 4, 2, vec![earlier.clone(), low.clone()]);
    assert!(archive.import_batch(&append).unwrap().applied);

    let id = &first.sessions[0].session.id;
    let accepted = archive.get_session(id).unwrap().unwrap();
    assert_eq!(accepted.usage.observations, vec![low, high, earlier]);
    assert_eq!(accepted.usage.input_tokens, Some(200));
    assert_unchanged_replay(&archive, &append);
}

fn assert_unchanged_replay(archive: &Archive, append: &ImportBatch) {
    let id = &append.sessions[0].session.id;
    let accepted = archive.get_session(id).unwrap().unwrap();
    let checkpoint = archive.source_checkpoint(&append.source.key()).unwrap();
    let messages = archive.session_messages(id).unwrap();
    let search = archive.search("synthetic", &Default::default()).unwrap();

    let replay = archive.import_batch(append).unwrap();
    assert!(!replay.applied);
    assert_eq!(replay.reason.as_deref(), Some("replay"));
    assert_eq!(archive.get_session(id).unwrap().unwrap(), accepted);
    assert_eq!(
        archive.source_checkpoint(&append.source.key()).unwrap(),
        checkpoint
    );
    assert_eq!(archive.session_messages(id).unwrap(), messages);
    assert_eq!(
        archive.search("synthetic", &Default::default()).unwrap(),
        search
    );
}

fn append_after_importer_change(
    archive: &Archive,
) -> (ImportBatch, UsageObservation, UsageObservation) {
    let mut first = batch(3, 1, "p");
    let low = cumulative_input("a", 10, 10);
    let high = cumulative_input("b", 20, 20);
    set_usage(&mut first, vec![high.clone()]);
    assert!(archive.import_batch(&first).unwrap().applied);
    let mut second = new_generation(&first, vec![low.clone()]);
    second.source.adapter_version = "2".into();
    revision(&mut second, 1);
    assert!(archive.import_batch(&second).unwrap().applied);

    let mut append = appended(&second, 4, 2, vec![high.clone(), low.clone()]);
    append.source.adapter_version = "2".into();
    revision(&mut append, 2);
    assert!(archive.import_batch(&append).unwrap().applied);
    let accepted = archive
        .get_session(&append.sessions[0].session.id)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.usage.observations, vec![low.clone(), high.clone()]);
    assert_eq!(accepted.usage.input_tokens, Some(20));
    assert_eq!(archive.session_messages(&accepted.id).unwrap().len(), 4);
    (append, low, high)
}

#[test]
fn an_append_repeating_an_older_importers_event_can_be_replayed() {
    let archive = archive();
    let (append, _, _) = append_after_importer_change(&archive);
    assert_unchanged_replay(&archive, &append);
}

#[test]
fn changing_an_accepted_append_is_still_refused() {
    let archive = archive();
    let (append, low, _) = append_after_importer_change(&archive);
    let id = &append.sessions[0].session.id;
    let accepted = archive.get_session(id).unwrap().unwrap();
    let checkpoint = archive.source_checkpoint(&append.source.key()).unwrap();
    let messages = archive.session_messages(id).unwrap();
    let search = archive.search("synthetic", &Default::default()).unwrap();

    let mut altered = append.clone();
    set_usage(&mut altered, vec![cumulative_input("b", 21, 20), low]);
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "conflicting usage event b")
    );

    altered = append.clone();
    altered.sessions[0].session.title = Some("Different title".into());
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "checkpoint replay changes session metadata")
    );

    altered = append.clone();
    altered.sessions[0].messages[0].blocks = vec![ContentBlock::Text {
        text: "different message".into(),
    }];
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "checkpoint replay changes accepted message")
    );

    assert_eq!(archive.get_session(id).unwrap().unwrap(), accepted);
    assert_eq!(
        archive.source_checkpoint(&append.source.key()).unwrap(),
        checkpoint
    );
    assert_eq!(archive.session_messages(id).unwrap(), messages);
    assert_eq!(
        archive.search("synthetic", &Default::default()).unwrap(),
        search
    );
}

#[test]
fn a_new_append_with_only_known_events_preserves_their_order() {
    let archive = archive();
    let (append, low, high) = append_after_importer_change(&archive);
    let mut next = appended(&append, 5, 3, vec![high.clone(), low.clone()]);
    next.source.adapter_version = "2".into();
    revision(&mut next, 3);
    assert!(archive.import_batch(&next).unwrap().applied);
    let accepted = archive
        .get_session(&next.sessions[0].session.id)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.usage.observations, vec![low, high]);
    assert_eq!(accepted.usage.input_tokens, Some(20));
    assert_eq!(archive.session_messages(&accepted.id).unwrap().len(), 5);
    assert_unchanged_replay(&archive, &next);
}

#[test]
fn a_lower_append_with_a_new_event_keeps_the_earlier_higher_total() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    let low = cumulative_input("a", 100, 10);
    let high = cumulative_input("b", 200, 20);
    let middle = cumulative_input("c", 150, 5);
    set_usage(&mut first, vec![low.clone(), high.clone()]);
    assert!(archive.import_batch(&first).unwrap().applied);
    let second = new_generation(&first, vec![low.clone()]);
    assert!(archive.import_batch(&second).unwrap().applied);
    let append = appended(&second, 4, 2, vec![low.clone(), middle.clone()]);
    assert!(archive.import_batch(&append).unwrap().applied);
    let accepted = archive
        .get_session(&append.sessions[0].session.id)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.usage.observations, vec![low, middle, high]);
    assert_eq!(accepted.usage.input_tokens, Some(200));
    assert_unchanged_replay(&archive, &append);
}

/// Prepending a lower append must not move the earlier file's highest total
/// to the front simply because the part repeats its event ID.
#[test]
fn a_lower_append_repeating_the_earlier_highest_total_keeps_it_last() {
    let archive = archive();
    let mut first = batch(3, 1, "p");
    let low = cumulative_input("a", 100, 10);
    let high = cumulative_input("b", 200, 20);
    let middle = cumulative_input("c", 150, 5);
    set_usage(&mut first, vec![low.clone(), high.clone()]);
    assert!(archive.import_batch(&first).unwrap().applied);
    let second = new_generation(&first, vec![low.clone()]);
    assert!(archive.import_batch(&second).unwrap().applied);

    let id = &first.sessions[0].session.id;
    let before = archive.get_session(id).unwrap().unwrap();
    let checkpoint = archive.source_checkpoint(&second.source.key()).unwrap();
    let messages = archive.session_messages(id).unwrap();
    let search = archive.search("synthetic", &Default::default()).unwrap();
    assert_eq!(before.usage.observations, vec![low.clone(), high.clone()]);

    let append = appended(&second, 4, 2, vec![high.clone(), middle.clone()]);
    // Both the terminal repeated event and any other repeated event must
    // still have their full payload checked before the append is accepted.
    for (event, changed) in [
        ("b", cumulative_input("b", 201, 20)),
        ("a", cumulative_input("a", 101, 10)),
    ] {
        let mut altered = append.clone();
        let repeated = if event == "b" {
            vec![changed, middle.clone()]
        } else {
            vec![high.clone(), changed, middle.clone()]
        };
        set_usage(&mut altered, repeated);
        assert!(
            matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == format!("conflicting usage event {event}"))
        );
        assert_eq!(archive.get_session(id).unwrap().unwrap(), before);
        assert_eq!(
            archive.source_checkpoint(&second.source.key()).unwrap(),
            checkpoint
        );
        assert_eq!(archive.session_messages(id).unwrap(), messages);
        assert_eq!(
            archive.search("synthetic", &Default::default()).unwrap(),
            search
        );
    }

    assert!(archive.import_batch(&append).unwrap().applied);
    let accepted = archive.get_session(id).unwrap().unwrap();
    assert_eq!(accepted.usage.input_tokens, Some(200));
    assert_eq!(accepted.usage.observations, vec![middle.clone(), low, high]);
    assert_eq!(archive.session_messages(id).unwrap().len(), 4);
    assert_unchanged_replay(&archive, &append);

    let checkpoint = archive.source_checkpoint(&append.source.key()).unwrap();
    let messages = archive.session_messages(id).unwrap();
    let search = archive.search("synthetic", &Default::default()).unwrap();
    let mut altered = append.clone();
    set_usage(&mut altered, vec![cumulative_input("b", 201, 20), middle]);
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "conflicting usage event b")
    );
    altered = append.clone();
    altered.sessions[0].session.title = Some("Different title".into());
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "checkpoint replay changes session metadata")
    );
    altered = append.clone();
    altered.sessions[0].messages[0].blocks = vec![ContentBlock::Text {
        text: "different message".into(),
    }];
    assert!(
        matches!(archive.import_batch(&altered), Err(ArchiveError::Invalid(reason)) if reason == "checkpoint replay changes accepted message")
    );
    assert_eq!(archive.get_session(id).unwrap().unwrap(), accepted);
    assert_eq!(
        archive.source_checkpoint(&append.source.key()).unwrap(),
        checkpoint
    );
    assert_eq!(archive.session_messages(id).unwrap(), messages);
    assert_eq!(
        archive.search("synthetic", &Default::default()).unwrap(),
        search
    );
}

#[test]
fn a_lower_append_repeating_the_older_importers_highest_total_keeps_it_last() {
    let archive = archive();
    let (append, low, high) = append_after_importer_change(&archive);
    let middle = cumulative_input("c", 15, 5);
    let mut next = appended(&append, 5, 3, vec![high.clone(), middle.clone()]);
    next.source.adapter_version = "2".into();
    revision(&mut next, 3);
    assert!(archive.import_batch(&next).unwrap().applied);
    let accepted = archive
        .get_session(&next.sessions[0].session.id)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.usage.input_tokens, Some(20));
    assert_eq!(accepted.usage.observations, vec![middle, low, high]);
    assert_eq!(archive.session_messages(&accepted.id).unwrap().len(), 5);
    assert_unchanged_replay(&archive, &next);
}

#[test]
fn lower_novel_and_higher_repeated_appends_keep_their_order() {
    let low = cumulative_input("a", 100, 10);
    let high = cumulative_input("b", 200, 20);
    let middle = cumulative_input("c", 150, 5);
    let higher = cumulative_input("d", 250, 6);
    let cases = [
        (
            vec![middle.clone()],
            vec![middle, low.clone(), high.clone()],
            200,
        ),
        (
            vec![high.clone(), higher.clone()],
            vec![low.clone(), high.clone(), higher],
            250,
        ),
    ];
    for (part, expected, tokens) in cases {
        let archive = archive();
        let mut first = batch(3, 1, "p");
        set_usage(&mut first, vec![low.clone(), high.clone()]);
        assert!(archive.import_batch(&first).unwrap().applied);
        let second = new_generation(&first, vec![low.clone()]);
        assert!(archive.import_batch(&second).unwrap().applied);
        let append = appended(&second, 4, 2, part);
        assert!(archive.import_batch(&append).unwrap().applied);
        let accepted = archive
            .get_session(&append.sessions[0].session.id)
            .unwrap()
            .unwrap();
        assert_eq!(accepted.usage.observations, expected);
        assert_eq!(accepted.usage.input_tokens, Some(tokens));
        assert_unchanged_replay(&archive, &append);
    }
}
