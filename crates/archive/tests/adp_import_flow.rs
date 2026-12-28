//! RV-ADP: the directory-style adapters (Amp, Aider) through the real archive.
mod common;
use common::*;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_archive::*;
use std::fs;
use std::path::Path;

fn import_all(a: &Archive, id: &str, root: &Path) -> Vec<ImportOutcome> {
    let def = get_builtin_adapter(id).unwrap();
    AdapterEngine::fixture_batches(&def, root)
        .unwrap()
        .iter()
        .map(|b| a.import_batch(b).unwrap())
        .collect()
}

fn thread(id: &str, text: &str) -> String {
    format!(
        r#"{{"id":"{id}","created":1791800000000,"messages":[{{"role":"user","content":"{text}"}},{{"role":"assistant","content":[{{"type":"text","text":"ok"}}]}}]}}"#
    )
}

#[test]
fn amp_reimport_after_a_thread_file_is_deleted_keeps_history_and_is_not_refused() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("threads")).unwrap();
    fs::write(d.path().join("threads/T-a.json"), thread("T-a", "alphacanary")).unwrap();
    fs::write(d.path().join("threads/T-b.json"), thread("T-b", "betacanary")).unwrap();
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("amp")).unwrap();
    assert!(import_all(&a, "amp", d.path()).iter().all(|o| o.applied));
    assert_eq!(a.stats().unwrap().sessions, 2);

    fs::remove_file(d.path().join("threads/T-a.json")).unwrap();
    // The importer reuses generation and revision for an unchanged source; an unchanged thread must
    // replay cleanly, and the deleted thread's history must stay in the archive.
    let again = import_all(&a, "amp", d.path());
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].reason.as_deref(), Some("replay"));
    assert_eq!(a.stats().unwrap().sessions, 2, "a missing file never deletes archive history");
    assert_eq!(a.search("alphacanary", &SearchFilter::default()).unwrap().len(), 1);
}

#[test]
fn aider_histories_from_two_repos_import_without_overwriting_each_other() {
    let d = tempfile::tempdir().unwrap();
    let body = "\n# aider chat started at 2026-10-12 15:04:22\n\n#### repo question  \n\nreply text\n";
    for repo in ["alpha", "beta"] {
        fs::create_dir_all(d.path().join(repo)).unwrap();
        fs::write(d.path().join(repo).join(".aider.chat.history.md"), body).unwrap();
    }
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("aider")).unwrap();
    assert!(import_all(&a, "aider", d.path()).iter().all(|o| o.applied));
    assert_eq!(a.stats().unwrap().sessions, 2, "same start second in two repos must not collapse into one session");
}

#[test]
fn aider_history_that_grows_imports_as_a_new_revision_of_the_same_source() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join(".aider.chat.history.md");
    fs::write(&p, "\n# aider chat started at 2026-10-12 15:04:22\n\n#### first  \n\nreply one\n").unwrap();
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("aider")).unwrap();
    let def = get_builtin_adapter("aider").unwrap();
    let first = AdapterEngine::fixture_batches(&def, d.path()).unwrap();
    assert!(a.import_batch(&first[0]).unwrap().applied);
    fs::write(&p, "\n# aider chat started at 2026-10-12 15:04:22\n\n#### first  \n\nreply one\n\n#### second  \n\nreply two\n").unwrap();
    let mut second = AdapterEngine::fixture_batches(&def, d.path()).unwrap().remove(0);
    assert_eq!(second.source.key(), first[0].source.key());
    second.source.checkpoint.revision = 2;
    second.sessions[0].session.provenance = second.source.clone();
    assert!(a.import_batch(&second).unwrap().applied);
    assert_eq!(a.search("second", &SearchFilter::default()).unwrap().len(), 1);
}

#[test]
fn a_short_backup_cannot_hide_the_rest_of_an_extension_session() {
    let mut missing = Vec::new();
    for id in ["continue", "cline", "roo-code", "kilo-code", "cline-cli"] {
        let dir = tempfile::tempdir().unwrap();
        let adapter = if id == "cline-cli" { "cline" } else { id };
        let write = |folder: &str, long: bool| {
            let base = dir.path().join(folder);
            let mut messages = vec![serde_json::json!({"role":"user", "content":"firstprompt"})];
            if long {
                messages.push(serde_json::json!({"role":"assistant", "content":"lastreply"}));
            }
            let (path, body) = match id {
                "continue" => {
                    let history = messages.iter().map(|m| serde_json::json!({"message":m})).collect::<Vec<_>>();
                    ("sessions/s.json", serde_json::json!({"sessionId":"s", "history":history}))
                }
                "cline-cli" => {
                    fs::create_dir_all(base.join("sessions/s")).unwrap();
                    fs::write(base.join("sessions/s/s.json"), r#"{"session_id":"s"}"#).unwrap();
                    ("sessions/s/s.messages.json", serde_json::json!({"messages":messages}))
                }
                _ => ("tasks/s/api_conversation_history.json", serde_json::json!(messages)),
            };
            let path = base.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body.to_string()).unwrap();
        };
        // Exercise both directory orders without assuming how the filesystem enumerates them.
        for long_first in [false, true] {
            write("one", long_first);
            write("two", !long_first);
            let a = Archive::in_memory().unwrap();
            a.register_agent(&agent(adapter)).unwrap();
            for _ in 0..2 {
                import_all(&a, adapter, dir.path());
                assert_eq!(a.stats().unwrap().sessions, 1, "{id}");
                assert_eq!(a.search("firstprompt", &Default::default()).unwrap().len(), 1, "{id}");
                if a.search("lastreply", &Default::default()).unwrap().len() != 1 {
                    missing.push(id);
                    break;
                }
                assert_eq!(a.stats().unwrap().messages, 2, "{id}");
            }
        }
    }
    assert!(missing.is_empty(), "missing the reply in {missing:?}");
}

#[test]
fn an_old_cline_task_that_was_continued_is_not_a_conflicting_copy() {
    let dir = tempfile::tempdir().unwrap();
    let messages = |reply: &str| serde_json::json!([
        {"role":"user", "content":"firstprompt"}, {"role":"assistant", "content":reply},
    ]);
    fs::create_dir_all(dir.path().join("tasks/s")).unwrap();
    fs::create_dir_all(dir.path().join("sessions/s")).unwrap();
    fs::write(dir.path().join("tasks/s/api_conversation_history.json"), messages("halfreply").to_string()).unwrap();
    fs::write(dir.path().join("sessions/s/s.json"), r#"{"session_id":"s"}"#).unwrap();
    let body = serde_json::json!({"messages": messages("wholereply")});
    fs::write(dir.path().join("sessions/s/s.messages.json"), body.to_string()).unwrap();

    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("cline")).unwrap();
    for _ in 0..2 {
        let outcomes = import_all(&a, "cline", dir.path());
        // The task has another reply, so it comes in too, as a saved copy. The second scan finds nothing new.
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| matches!(o.reason.as_deref(), None | Some("replay"))), "{outcomes:?}");
        assert_eq!(a.stats().unwrap().sessions, 2);
        assert_eq!(a.search("wholereply", &Default::default()).unwrap().len(), 1);
        assert_eq!(a.search("halfreply", &Default::default()).unwrap().len(), 1);
    }
    // With only the start of the session's reply, the task has nothing of its own.
    fs::write(dir.path().join("tasks/s/api_conversation_history.json"), messages("whole").to_string()).unwrap();
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("cline")).unwrap();
    assert_eq!(import_all(&a, "cline", dir.path()).len(), 1);
    assert_eq!(a.stats().unwrap().sessions, 1);
}

#[test]
fn cline_family_tool_results_without_ids_import() {
    let mut failures = Vec::new();
    for (id, cli) in [
        ("cline", false),
        ("roo-code", false),
        ("kilo-code", false),
        ("cline", true),
    ] {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let messages = serde_json::json!([
            {"role": "user", "content": "Synthetic question"},
            {"role": "user", "content": [{"type": "tool_result", "content": "synthetic output"}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": null, "call_id": "fallback"}]}
        ]);
        if cli {
            let session = root.join("sessions/invented-cli");
            fs::create_dir_all(&session).unwrap();
            fs::write(
                session.join("invented-cli.json"),
                r#"{"session_id":"invented-cli","started_at":1791816000000}"#,
            )
            .unwrap();
            fs::write(
                session.join("invented-cli.messages.json"),
                serde_json::json!({"messages": messages}).to_string(),
            )
            .unwrap();
        } else {
            let task = root.join("tasks/invented-task");
            fs::create_dir_all(&task).unwrap();
            fs::write(
                task.join("api_conversation_history.json"),
                messages.to_string(),
            )
            .unwrap();
        }
        let a = Archive::in_memory().unwrap();
        a.register_agent(&agent(id)).unwrap();
        let def = get_builtin_adapter(id).unwrap();
        let batches = AdapterEngine::fixture_batches(&def, root).unwrap();
        assert_eq!(batches.len(), 1);
        match a.import_batch(&batches[0]) {
            Ok(outcome) => {
                assert!(outcome.applied);
                assert_eq!(a.stats().unwrap().sessions, 1);
                let session_id = &batches[0].sessions[0].session.id;
                let saved = a.session_messages(session_id).unwrap();
                assert_eq!(saved.len(), 3);
                assert_eq!(
                    saved[1].blocks,
                    vec![ContentBlock::ToolResult {
                        call_id: "call_1".into(),
                        output: serde_json::json!("synthetic output"),
                        is_error: None,
                    }]
                );
                assert_eq!(
                    saved[2].blocks,
                    vec![ContentBlock::ToolResult {
                        call_id: "fallback".into(),
                        output: serde_json::Value::Null,
                        is_error: None,
                    }]
                );
            }
            Err(err) => failures.push(format!("{id} (cli={cli}): {err}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn cline_imports_every_database_session_at_one_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, cwd TEXT, prompt TEXT,
                               started_at TEXT, ended_at TEXT, model TEXT);
         INSERT INTO sessions(session_id, prompt) VALUES
             ('cli', 'summary'), ('one', 'first'), ('two', 'second');",
    )
    .unwrap();
    drop(db);

    // The CLI transcript takes precedence over its summary in the database.
    fs::write(dir.path().join("cli.json"), r#"{"session_id":"cli"}"#).unwrap();
    fs::write(
        dir.path().join("cli.messages.json"),
        r#"{"messages":[{"role":"user","content":"transcriptcanary"}]}"#,
    )
    .unwrap();
    let archive = Archive::in_memory().unwrap();
    archive.register_agent(&agent("cline")).unwrap();
    let first = import_all(&archive, "cline", dir.path());
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|o| o.applied));
    assert_eq!(first.iter().map(|o| o.sessions).sum::<u64>(), 3);
    let again = import_all(&archive, "cline", dir.path());
    assert!(again.iter().all(|o| o.reason.as_deref() == Some("replay")));
    assert_eq!(archive.stats().unwrap().sessions, 3);
    assert_eq!(archive.search("transcriptcanary", &SearchFilter::default()).unwrap().len(), 1);
}

#[test]
fn a_broken_line_cannot_replace_a_complete_kimi_or_antigravity_transcript() {
    for (id, path, line) in [
        (
            "kimi-code-cli",
            "sessions/example/agents/main/wire.jsonl",
            r#"{"type":"context.append_message","message":{"role":"user","content":"WORD"}}"#,
        ),
        (
            "antigravity-cli",
            "brain/example/.system_generated/logs/transcript.jsonl",
            r#"{"type":"USER_INPUT","created_at":"2026-10-12T12:00:00Z","content":"WORD"}"#,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        if id == "kimi-code-cli" {
            fs::write(
                dir.path().join("sessions/example/state.json"),
                r#"{"id":"example","updatedAt":"2026-10-12T12:00:00Z"}"#,
            )
            .unwrap();
        }
        let adapter = get_builtin_adapter(id).unwrap();
        let read = |words: &[&str]| {
            let lines = words.iter().map(|word| line.replace("WORD", word)).collect::<Vec<_>>();
            fs::write(&file, lines.join("\n") + "\n").unwrap();
            AdapterEngine::fixture_batches(&adapter, dir.path()).unwrap().remove(0)
        };
        let a = Archive::in_memory().unwrap();
        a.register_agent(&agent(id)).unwrap();
        let first = read(&["first", "acceptedcanary"]);
        assert!(a.import_batch(&first).unwrap().applied);

        let mut broken = read(&["first", "acceptedcanary\"", "later"]);
        revision(&mut broken, 2);
        assert!(!a.import_batch(&broken).unwrap().applied, "{id} accepted a partial transcript");
        assert_eq!(broken.read_status, ReadStatus::Failed);
        assert_eq!(broken.diagnostics[0].code, "damaged_line");
        assert_eq!(a.source_checkpoint(&first.source.key()).unwrap().unwrap(), first.source);
        assert_eq!(a.search("acceptedcanary", &SearchFilter::default()).unwrap().len(), 1);

        let mut repaired = read(&["first", "acceptedcanary", "later"]);
        revision(&mut repaired, 2);
        assert!(a.import_batch(&repaired).unwrap().applied);
        assert_eq!(a.stats().unwrap().messages, 3);
    }
}

#[test]
fn a_cline_database_row_without_an_id_does_not_hide_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, cwd TEXT, prompt TEXT,
                               started_at TEXT, ended_at TEXT, model TEXT);
         INSERT INTO sessions(session_id, prompt) VALUES ('one', 'first'), ('', 'no id'), ('two', 'second');",
    )
    .unwrap();
    drop(db);
    let archive = Archive::in_memory().unwrap();
    archive.register_agent(&agent("cline")).unwrap();
    import_all(&archive, "cline", dir.path());
    assert_eq!(archive.stats().unwrap().sessions, 2);
}

#[test]
fn cline_database_sessions_missing_from_a_1_1_0_archive_come_in_after_the_update() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, cwd TEXT, prompt TEXT,
                               started_at TEXT, ended_at TEXT, model TEXT);
         INSERT INTO sessions(session_id, prompt) VALUES ('one', '1'), ('two', '2'), ('three', '3');",
    )
    .unwrap();
    drop(db);
    let adapter = get_builtin_adapter("cline").unwrap();
    let mut now = AdapterEngine::fixture_batches(&adapter, dir.path()).unwrap().remove(0);
    // 1.1.0 stored the first session of the database and was refused the others.
    let mut before = now.clone();
    before.source.adapter_version = "1.1.0".into();
    before.sessions.truncate(1);
    revision(&mut before, 1);
    assert_ne!(now.source.adapter_version, before.source.adapter_version, "the version makes the importer read it again");
    let archive = Archive::in_memory().unwrap();
    archive.register_agent(&agent("cline")).unwrap();
    assert!(archive.import_batch(&before).unwrap().applied);
    // The importer gives another adapter version of the same bytes the next revision.
    revision(&mut now, 2);
    assert!(archive.import_batch(&now).unwrap().applied);
    assert_eq!(archive.stats().unwrap().sessions, 3);
    assert_eq!(archive.import_batch(&now).unwrap().reason.as_deref(), Some("replay"));
}
