//! Competing transcripts, read through the built-in adapters.
mod common;

use common::agent;
use orrery_adapters::{engine::AdapterEngine, get_builtin_adapter};
use orrery_archive::*;
use std::{fs, path::Path};

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn read(root: &Path, id: &str) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter(id).unwrap(), root).unwrap()
}

fn scan(a: &Archive, root: &Path, id: &str) {
    scan_as(a, root, id, None);
}

/// `records`: the count for every file, as from a reader that does not count messages.
fn scan_as(a: &Archive, root: &Path, id: &str, records: Option<u64>) {
    a.register_agent(&agent(id)).unwrap();
    for mut b in read(root, id) {
        let key = b.source.key();
        if let Some(records) = records {
            b.source.checkpoint.records = records;
            b.sessions.iter_mut().for_each(|n| n.session.provenance = b.source.clone());
        }
        // As the app does: a changed file is the next revision, a shorter one the next generation.
        if let Some(old) = a.source_checkpoint(&key).unwrap() {
            let (now, before) = (&mut b.source.checkpoint, &old.checkpoint);
            b.source.generation = old.generation;
            now.revision = before.revision;
            if *now != *before {
                now.revision += 1;
            }
            if now.offset < before.offset || now.records < before.records {
                b.source.generation += 1;
                now.revision = 1;
            }
            for n in &mut b.sessions {
                n.session.provenance = b.source.clone();
                for m in &mut n.messages {
                    m.id = normalized_message_id(&n.session.id, m.native_id.as_deref(), &key, b.source.generation, m.seq);
                }
            }
        }
        a.clear_diagnostics(&key).unwrap();
        a.import_batch(&b).unwrap();
    }
}

fn hits(a: &Archive, word: &str) -> usize {
    a.search(word, &Default::default()).unwrap().len()
}

const TASK: &str = "tasks/s/api_conversation_history.json";
const MANIFEST: &str = "sessions/s/s.json";
const MESSAGES: &str = "sessions/s/s.messages.json";
const OLD: &str = r#"[{"role":"user","content":"question"},{"role":"assistant","content":"part"}]"#;
const CONTINUED: &str = r#"{"messages":[
    {"id":"q","role":"user","content":"question","ts":1791800000000},
    {"id":"a","role":"assistant","content":"part finished"},
    {"id":"b","role":"user","content":"followup"}]}"#;

#[test]
fn live_task_precedes_a_divergent_backup() {
    for id in ["cline", "roo-code", "kilo-code", "continue"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (suffix, answer) in [("-backup", "discarded"), ("", "current")] {
            if id == "continue" {
                write(root, &format!("sessions{suffix}/s.json"), &format!(
                    r#"{{"sessionId":"s","history":[{{"message":{{"role":"assistant","content":"{answer}"}}}}]}}"#
                ));
            } else {
                write(root, &TASK.replace("tasks", &format!("tasks{suffix}")), &OLD.replace("part", answer));
            }
        }
        let a = Archive::in_memory().unwrap();
        for _ in 0..2 {
            scan(&a, root, id);
            assert_eq!((hits(&a, "current"), hits(&a, "discarded")), (1, 1), "{id}");
            assert_eq!(a.stats().unwrap().sessions, 2);
            for (word, native) in [("current", Some("s")), ("discarded", None)] {
                let hit = a.search(word, &Default::default()).unwrap().remove(0);
                let found = a.get_session(&hit.session_id).unwrap().unwrap();
                assert_eq!(found.native_id.as_deref(), native, "{id}");
                assert_eq!(found.title.unwrap_or_default().contains("Saved copy"), native.is_none(), "{id}");
            }
            assert!(a.recent_diagnostics(10).unwrap().iter().all(|d| d.code != "conflict"));
        }
    }
}

fn continue_task(first: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = Archive::in_memory().unwrap();
    write(root, TASK, OLD);
    if let Some(text) = first {
        write(root, MANIFEST, r#"{"session_id":"s"}"#);
        write(root, MESSAGES, text);
    }
    scan(&a, root, "cline");
    assert_eq!(hits(&a, "part"), 1);
    write(root, MANIFEST, r#"{"session_id":"s"}"#);
    write(root, MESSAGES, CONTINUED);
    for _ in 0..2 {
        scan(&a, root, "cline");
        assert_eq!(hits(&a, "followup"), 1);
        assert_eq!(hits(&a, "finished"), 1);
        assert_eq!(hits(&a, "question"), 1);
        assert_eq!(a.stats().unwrap().messages, 3);
        let id = &read(root, "cline")[0].sessions[0].session.id;
        assert_eq!(a.get_session(id).unwrap().unwrap().provenance.source_path, MANIFEST);
    }
}

#[test]
fn previously_imported_task_can_continue_as_a_session() {
    continue_task(None);
}

#[test]
fn interrupted_session_can_continue_after_repair() {
    continue_task(Some(r#"{"messages":["#));
}

#[test]
fn empty_session_does_not_hide_a_task() {
    for empty in [r#"{"messages":[]}"#, "{}", r#"{"messages":[{"content":""}]}"#] {
        continue_task(Some(empty));
    }
}

#[test]
fn an_archived_fork_stays_searchable_when_the_live_task_returns() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = root.join("archive.sqlite");
    let backup = "tasks-backup/s/api_conversation_history.json";
    write(root, backup, &OLD.replace("part", "alternate"));
    let original = read(root, "cline").remove(0);
    let id = &original.sessions[0].session.id;
    scan(&Archive::open(&db).unwrap(), root, "cline");
    write(root, TASK, &OLD.replace("part", "current"));

    for _ in 0..2 {
        let a = Archive::open(&db).unwrap();
        scan(&a, root, "cline");
        assert_eq!(a.get_session(id).unwrap().unwrap().provenance.source_path, TASK);
        assert_eq!(hits(&a, "current"), 1);
        let saved = a.search("alternate", &Default::default()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_ne!(&saved[0].session_id, id);
        let copy = a.get_session(&saved[0].session_id).unwrap().unwrap();
        assert!(copy.title.unwrap().contains("Saved copy"));
        assert_eq!(a.session_messages(&copy.id).unwrap().len(), 2);
        assert_eq!(a.stats().unwrap().sessions, 2);
        assert_eq!(a.schema_version().unwrap(), 5);
    }
}

#[test]
fn failure_to_index_the_live_branch_rolls_back_the_saved_copy_too() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let db = root.join("archive.sqlite");
    let backup = "tasks-backup/s/api_conversation_history.json";
    write(root, backup, OLD);
    let a = Archive::open(&db).unwrap();
    scan(&a, root, "cline");
    let before = a.stats().unwrap();
    write(root, TASK, &OLD.replace("part", "current"));
    let live = read(root, "cline").remove(0);
    let id = &live.sessions[0].session.id;
    let stored = a.session_messages(id).unwrap();
    rusqlite::Connection::open(&db).unwrap().execute_batch(&format!(
        "CREATE TRIGGER no_live_index BEFORE INSERT ON search_rows WHEN NEW.session_id='{id}'
         BEGIN SELECT RAISE(ABORT,'no space'); END;"
    )).unwrap();
    assert!(matches!(a.import_batch(&live), Err(ArchiveError::Sqlite(_))));
    assert_eq!(a.stats().unwrap(), before);
    assert_eq!(a.source_checkpoint(&live.source.key()).unwrap(), None);
    assert_eq!(a.session_messages(id).unwrap(), stored);
    assert_eq!(hits(&a, "part"), 1);
    assert_eq!(hits(&a, "current"), 0);
}

#[test]
fn a_partial_session_does_not_hide_a_longer_task() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, TASK, OLD);
    write(root, MANIFEST, r#"{"session_id":"s"}"#);
    write(root, MESSAGES, r#"{"messages":[{"id":"q","role":"user","content":"question","ts":1791800000000}]}"#);
    let a = Archive::in_memory().unwrap();
    for _ in 0..2 {
        scan(&a, root, "cline");
        assert_eq!(hits(&a, "part"), 1);
        assert_eq!(a.stats().unwrap().messages, 2);
    }
}

#[test]
fn a_saved_copy_takes_its_own_tokens_along_and_no_others() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = Archive::in_memory().unwrap();
    let tokens = |word: &str| {
        let hit = a.search(word, &Default::default()).unwrap().remove(0);
        a.get_session(&hit.session_id).unwrap().unwrap().usage.input_tokens
    };
    let save = |folder: &str, tokens: u64, words: &str| {
        write(root, &format!("{folder}/s/task_metadata.json"), &format!(r#"{{"taskId":"s","tokensIn":{tokens}}}"#));
        let messages: Vec<_> = words.split(' ').map(|w| format!(r#"{{"role":"user","content":"{w}"}}"#)).collect();
        write(root, &format!("{folder}/s/api_conversation_history.json"), &format!("[{}]", messages.join(",")));
    };
    // The longer backup takes the session over from the shorter one, with its tokens.
    save("tasks-old", 100, "alpha beta");
    scan(&a, root, "cline");
    save("tasks-backup", 150, "alpha beta third");
    scan(&a, root, "cline");
    assert_eq!(tokens("third"), Some(150));
    // Then the usual folder has another branch, which grows.
    for (count, words) in [(120, "alpha other"), (130, "alpha other more")] {
        save("tasks", count, words);
        for _ in 0..2 {
            scan(&a, root, "cline");
            assert_eq!((tokens("other"), tokens("third"), tokens("beta")), (Some(count), Some(150), Some(100)));
        }
    }
}

#[test]
fn the_usual_folder_is_known_by_any_letter_case() {
    // By path alone, which breaks a tie, each of these backups would come before its live folder.
    for (live, backup) in [("Tasks", "Old"), ("TASKS", "Backup")] {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &TASK.replace("tasks", backup), &OLD.replace("part", "discarded"));
        write(dir.path(), &TASK.replace("tasks", live), &OLD.replace("part", "current"));
        let a = Archive::in_memory().unwrap();
        scan(&a, dir.path(), "roo-code");
        let hit = a.search("current", &Default::default()).unwrap().remove(0);
        assert_eq!(a.get_session(&hit.session_id).unwrap().unwrap().native_id.as_deref(), Some("s"), "{live}");
    }
}

#[test]
fn a_copy_that_went_another_way_does_not_keep_the_session_when_its_file_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = Archive::in_memory().unwrap();
    let backup = TASK.replace("tasks", "tasks-backup");
    write(root, TASK, OLD);
    write(root, &backup, OLD);
    scan(&a, root, "cline");
    write(root, &backup, &OLD.replace("part", "other"));
    scan(&a, root, "cline");
    assert_eq!((hits(&a, "part"), hits(&a, "other")), (1, 1));
    let sources = read(root, "cline").into_iter().map(|b| a.source_checkpoint(&b.source.key()).unwrap().unwrap());
    let (live, copy): (Vec<_>, Vec<_>) = sources.partition(|s| s.source_path == TASK);
    assert_eq!(a.source_totals(&copy[0].key()).unwrap(), (1, 2), "it has its own document and no other");
    a.confirm_source_deleted(&ConfirmedSourceDeletion {
        source: live[0].clone(),
        evidence: common::evidence("confirmed_source_deletion"),
    }).unwrap();
    assert_eq!((hits(&a, "part"), hits(&a, "other")), (0, 1));
    assert_eq!(a.stats().unwrap().sessions, 1);
}

#[test]
fn a_copy_that_goes_another_way_takes_its_recovered_messages_along() {
    for third in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = Archive::in_memory().unwrap();
        let save = |folder: &str, words: &str| {
            let messages: Vec<_> = words.split(' ').map(|w| format!(r#"{{"role":"user","content":"{w}"}}"#)).collect();
            write(root, &TASK.replace("tasks", folder), &format!("[{}]", messages.join(",")));
        };
        // A gap is only filled when the numbers of the file do not show that it got shorter.
        let scan = || for _ in 0..2 {
            scan_as(&a, root, "cline", Some(1));
        };
        let found = || {
            let hit = a.search("beta", &Default::default()).unwrap().remove(0);
            (a.session_messages(&hit.session_id).unwrap().len(), hits(&a, "gamma"))
        };
        let full = "alpha beta gamma delta";
        save("tasks", full);
        save("tasks-backup", full);
        scan();
        save("tasks", "alpha beta");
        scan();
        assert_eq!(found(), (4, 1));
        if third {
            save("tasks-old", full);
            scan();
        }
        save("tasks-backup", "alpha other");
        scan();
        // Now only the third file can still have them.
        assert_eq!(found(), if third { (4, 1) } else { (2, 0) }, "third file: {third}");
        assert_eq!(hits(&a, "other"), 1);
    }
}
