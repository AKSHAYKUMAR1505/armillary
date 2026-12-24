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
