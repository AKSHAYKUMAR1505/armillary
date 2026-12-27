//! T3 Code threads, on copies of the invented fixture (fixtures/t3-code/make_fixture.py).

use orrery_adapters::boundary::ReadBoundary;
use orrery_adapters::engine::{AdapterEngine, SourceContext};
use orrery_adapters::env::{MockEnvironment, TargetOs};
use orrery_adapters::model::{ContentBlock, ImportBatch, NormalizedSession, ReadStatus, StoreIdentity};
use orrery_adapters::modules::t3_code::{self, Limits};
use orrery_adapters::AdapterDef;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

const MIB: usize = 1024 * 1024;

fn adapter() -> AdapterDef {
    orrery_adapters::builtin_adapters().into_iter().find(|a| a.id == "t3-code").unwrap()
}

struct Home {
    dir: TempDir,
}

impl Home {
    /// The fixture as T3 Code has it on disk, in WAL mode.
    fn new() -> Self {
        let home = Self { dir: tempfile::tempdir().unwrap() };
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/t3-code/userdata");
        std::fs::create_dir(home.userdata()).unwrap();
        for file in ["statev2.sqlite", "settings.json"] {
            std::fs::copy(fixture.join(file), home.userdata().join(file)).unwrap();
        }
        home.open().query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
        home
    }
    fn userdata(&self) -> PathBuf {
        self.dir.path().join("userdata")
    }
    fn db(&self) -> PathBuf {
        self.userdata().join("statev2.sqlite")
    }
    fn open(&self) -> Connection {
        let conn = Connection::open(self.db()).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
        conn
    }
    fn settings(&self, instances: Value) {
        let all = json!({ "providerInstances": instances });
        std::fs::write(self.userdata().join("settings.json"), all.to_string()).unwrap();
    }
    fn batches(&self) -> Vec<ImportBatch> {
        let root = self.userdata().canonicalize().unwrap();
        let context = SourceContext {
            store: StoreIdentity::new("t3-code", &root.to_string_lossy(), "test"),
            approved_roots: vec![root],
            installation_id: None,
            generation: 1,
            revision: 1,
        };
        let adapter = adapter();
        AdapterEngine::source_batches(&adapter, &adapter.history_sources[0], &context, &MockEnvironment::new(TargetOs::Macos, "/nowhere"))
            .unwrap()
    }
    fn sessions(&self) -> Vec<NormalizedSession> {
        let batches = self.batches();
        for b in &batches {
            assert_eq!(b.read_status, ReadStatus::Complete, "{:?}", b.diagnostics);
        }
        batches.into_iter().flat_map(|b| b.sessions).collect()
    }
    fn threads(&self) -> Vec<String> {
        self.sessions().iter().map(|s| s.session.native_id.clone().unwrap()).collect()
    }
    /// The one message about a problem.
    fn problem(&self) -> String {
        let found: Vec<_> = self.batches().into_iter().flat_map(|b| b.diagnostics).collect();
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].message.clone()
    }
}

fn add_thread(conn: &Connection, id: &str, driver: &str, instance: &str) {
    let payload = json!({
        "id": id, "projectId": "proj-1", "title": id, "providerInstanceId": instance,
        "modelSelection": {"instanceId": instance, "model": "m"}, "historyOrigin": "native",
        "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": id},
    });
    let at = "2026-10-20T09:00:00.000Z";
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES
         (?1,'proj-1',?1,?2,'full-access','default',NULL,?3,?3,NULL,NULL,?4,?5)",
        params![id, driver, at, payload.to_string(), instance],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES
         ('pt-'||?1,?1,NULL,?2,NULL,'idle',1,1,?3,'{}',?2,?4)",
        params![id, driver, at, instance],
    )
    .unwrap();
    add_run(conn, id, instance, "completed");
}

fn add_run(conn: &Connection, thread: &str, instance: &str, status: &str) -> String {
    let n: i64 = conn
        .query_row("SELECT count(*) FROM orchestration_v2_projection_runs WHERE thread_id=?1", [thread], |r| r.get(0))
        .unwrap();
    let id = format!("run-{thread}-{n}");
    conn.execute(
        "INSERT INTO orchestration_v2_projection_runs VALUES
         (?1,?2,?3,'x',NULL,?4,'2026-10-20T09:00:00.000Z',NULL,'{}',?5)",
        params![id, thread, n, status, instance],
    )
    .unwrap();
    id
}

/// Add an item and give its id. `more` goes into the payload.
fn add_item(conn: &Connection, thread: &str, run: &str, kind: &str, status: &str, more: Value) -> String {
    let n: i64 = conn
        .query_row("SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1", [thread], |r| r.get(0))
        .unwrap();
    let id = format!("{thread}-{n}");
    let mut payload = json!({"id": id, "threadId": thread, "type": kind, "status": status, "startedAt": null});
    payload.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES
         (?1,?2,?3,NULL,NULL,NULL,NULL,?4,?5,?6,'2026-10-20T09:00:01.000Z',?7)",
        params![id, thread, run, n, kind, status, payload.to_string()],
    )
    .unwrap();
    id
}

fn talk(conn: &Connection, thread: &str, text: &str) {
    add_item(conn, thread, "ended", "user_message", "completed", json!({"text": text, "attachments": []}));
}

/// Reasoning is not read, but it is in the file: a quick way to a large database.
fn fill(conn: &Connection, thread: &str, mib: usize) {
    let text = "x".repeat(MIB);
    conn.execute_batch("BEGIN").unwrap();
    for _ in 0..mib {
        add_item(conn, thread, "ended", "reasoning", "completed", json!({"text": text}));
    }
    conn.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

fn texts(s: &NormalizedSession) -> Vec<&str> {
    s.messages
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_devin_thread_is_read_and_filed_under_devin() {
    let sessions = Home::new().sessions();
    assert_eq!(sessions.len(), 1, "not Claude Code, not Factory Droid, not the deleted one");
    let s = &sessions[0];
    assert_eq!(s.session.agent_id, "devin");
    assert_eq!(s.session.provenance.adapter_id, "t3-code");
    assert_eq!(s.session.provenance.source_path, "statev2.sqlite#thread-1");
    assert_eq!(s.session.title.as_deref(), Some("Fix the login redirect"));
    assert_eq!(s.session.project_root.as_deref(), Some("/Users/developer/code/web-app"));
    assert_eq!(s.session.model.as_deref(), Some("devin-2.0"));
    assert_eq!((s.session.status.as_str(), s.session.turns), ("unknown", 1), "a run that ended is no end");
    let roles: Vec<_> = s.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "assistant", "assistant", "assistant"], "no reasoning");
    assert!(matches!(&s.messages[2].blocks[..],
        [ContentBlock::ToolCall { name, .. }, ContentBlock::ToolResult { is_error: Some(false), .. }]
            if name == "command_execution"));
    assert!(matches!(&s.messages[3].blocks[..],
        [ContentBlock::ToolCall { files, .. }, ContentBlock::Edit { path, before: Some(_), after: Some(_), .. }]
            if files == &["src/auth/callback.ts"] && path == "src/auth/callback.ts"));
}

#[test]
fn nothing_else_of_the_settings_is_kept() {
    let home = Home::new();
    let all = serde_json::to_string(&home.batches()).unwrap();
    assert!(!all.contains("invented-secret") && !all.contains("INVENTED_API_KEY") && !all.contains("acpRegistry"));
    // Nor is it quoted when the file cannot be understood.
    std::fs::write(home.userdata().join("settings.json"), r#"{"providerInstances": "invented-secret-value"}"#).unwrap();
    let why = home.problem();
    assert!(why.contains("settings.json cannot be understood") && !why.contains("secret"), "{why}");
}

/// Every driver, and every registry agent that Armillary reads itself.
#[test]
fn threads_of_agents_that_armillary_reads_are_left_out() {
    let home = Home::new();
    let conn = home.open();
    for driver in ["claudeAgent", "codex", "cursor", "opencode", "githubCopilot", "antigravity"] {
        add_thread(&conn, driver, driver, driver);
        talk(&conn, driver, "hello");
    }
    let mut instances = serde_json::Map::new();
    let read = [
        "amp-acp", "antigravity-acp", "claude-acp", "cline", "codex-acp", "cursor", "factory-droid", "gemini",
        "github-copilot-cli", "goose", "kilo", "kimi", "kimi-code", "opencode", "opencode-v2", "qoder", "qwen-code",
    ];
    for agent in read {
        let instance = format!("work-{agent}");
        add_thread(&conn, &instance, "acpRegistry", &instance);
        talk(&conn, &instance, "hello");
        instances.insert(instance, json!({"driver": "acpRegistry", "config": {"agentId": agent}}));
    }
    home.settings(Value::Object(instances));
    assert_eq!(home.threads(), Vec::<String>::new());
}

#[test]
fn threads_of_unknown_agents_are_left_out() {
    let home = Home::new();
    let conn = home.open();
    for (id, driver) in [
        ("not-in-settings", "acpRegistry"),
        ("own-command", "acpRegistry"),
        ("new-agent", "acpRegistry"),
        ("no-agent", "acpRegistry"),
        ("acpRegistry_kimi_code", "acpRegistry"),
        ("new-driver", "somethingNew"),
        ("known", "acpRegistry"),
        ("kiro", "kiro"),
    ] {
        add_thread(&conn, id, driver, id);
        talk(&conn, id, "hello");
    }
    // Nothing says which agent this was.
    add_thread(&conn, "no-provider", "acpRegistry", "known");
    talk(&conn, "no-provider", "hello");
    conn.execute_batch(
        "DELETE FROM orchestration_v2_projection_provider_threads WHERE thread_id='no-provider';
         DELETE FROM orchestration_v2_projection_runs WHERE thread_id='no-provider';",
    )
    .unwrap();
    home.settings(json!({
        "own-command": {"driver": "acpRegistry", "config": {"source": "local", "agentId": "devin", "commandPath": "/x"}},
        "new-agent": {"driver": "acpRegistry", "config": {"agentId": "brand-new"}},
        "no-agent": {"driver": "acpRegistry"},
        // Made for Kimi Code, whose files Armillary reads, and changed to Devin later.
        "acpRegistry_kimi_code": {"driver": "acpRegistry", "config": {"agentId": "devin"}},
        "known": {"driver": "acpRegistry", "config": {"agentId": "nova"}},
    }));
    let found: Vec<_> = home
        .sessions()
        .into_iter()
        .map(|s| (s.session.native_id.unwrap(), s.session.agent_id))
        .collect();
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(found, [pair("kiro", "kiro-cli"), pair("known", "t3-code")]);

    std::fs::remove_file(home.userdata().join("settings.json")).unwrap();
    assert_eq!(home.threads(), ["kiro"], "without settings no registry agent is known");
}

#[test]
fn a_thread_that_also_used_an_agent_armillary_reads_is_left_out() {
    let home = Home::new();
    let conn = home.open();
    // The switch is only in the run: its agent never started.
    add_run(&conn, "thread-1", "claudeAgent", "failed");
    assert_eq!(home.threads(), Vec::<String>::new());
}

#[test]
fn a_thread_moved_from_the_first_version_is_left_out() {
    let home = Home::new();
    home.open()
        .execute_batch(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json = json_set(payload_json, '$.historyOrigin', 'v1_import') WHERE thread_id='thread-1'",
        )
        .unwrap();
    assert_eq!(home.threads(), Vec::<String>::new());
}

#[cfg(target_os = "macos")]
#[test]
fn a_database_above_64_mib_is_read() {
    let home = Home::new();
    fill(&home.open(), "thread-2", 70);
    assert!(std::fs::metadata(home.db()).unwrap().len() > 64 * MIB as u64);
    assert_eq!(home.threads(), ["thread-1"]);
}

/// The writer changes two tables in one commit, and checkpoints often. Every copy must have both or
/// none of each commit, and the files of T3 Code must stay as the writer leaves them.
#[cfg(target_os = "macos")]
#[test]
fn a_database_that_is_written_to_is_read_consistently() {
    let home = Home::new();
    let conn = home.open();
    fill(&conn, "thread-2", 70);
    add_thread(&conn, "busy", "acpRegistry", "acpRegistry_devin");
    talk(&conn, "busy", "0");
    conn.execute_batch("UPDATE orchestration_v2_projection_threads SET title='1' WHERE thread_id='busy'").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (stop, db) = (stop.clone(), home.db());
        std::thread::spawn(move || {
            let conn = Connection::open(db).unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 40).unwrap();
            let mut count = 1;
            while !stop.load(Ordering::SeqCst) {
                conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                talk(&conn, "busy", &count.to_string());
                count += 1;
                conn.execute("UPDATE orchestration_v2_projection_threads SET title=?1 WHERE thread_id='busy'", [count.to_string()])
                    .unwrap();
                conn.execute_batch("COMMIT").unwrap();
            }
            count
        })
    };
    let mut last = 0;
    for _ in 0..12 {
        let sessions = home.sessions();
        let busy = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("busy")).unwrap();
        let count = busy.messages.len();
        assert_eq!(busy.session.title.as_deref(), Some(count.to_string().as_str()), "one commit, whole");
        assert!(count >= last);
        last = count;
    }
    stop.store(true, Ordering::SeqCst);
    let written = writer.join().unwrap();
    assert!(last > 1 && written >= last, "the writer was active: {last} of {written}");
    let check: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(check, "ok");
}

#[test]
fn the_files_of_t3_code_are_not_touched() {
    let home = Home::new();
    let conn = home.open();
    talk(&conn, "thread-1", "only in the log");
    let state = || {
        let mut all: Vec<_> = std::fs::read_dir(home.userdata())
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), std::fs::read(e.path()).unwrap(), e.metadata().unwrap().modified().unwrap())
            })
            .collect();
        all.sort();
        all
    };
    let before = state();
    assert!(texts(&home.sessions()[0]).contains(&"only in the log"));
    assert!(before == state());
}

#[test]
fn an_oversized_thread_is_reported_and_the_others_are_read() {
    let home = Home::new();
    let conn = home.open();
    add_thread(&conn, "huge", "acpRegistry", "acpRegistry_devin");
    // Keep the database and WAL below the snapshot limit on filesystems without clones.
    // Only the sum of the two messages should exceed the thread limit.
    assert_eq!(Limits::default().thread_bytes, (64 * MIB) as u64);
    let limits = Limits { thread_bytes: 64 * 1024, ..Default::default() };
    let text = "x".repeat(40 * 1024);
    talk(&conn, "huge", &text);
    talk(&conn, "huge", &text);
    let batches: Vec<_> = parts(&home, limits, &[]).into_iter().flatten().collect();
    let failed: Vec<_> = batches.iter().filter(|b| b.read_status == ReadStatus::Failed).collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].source.source_path, "statev2.sqlite#huge");
    assert_eq!(failed[0].diagnostics[0].code, "limit");
    let read: Vec<_> = batches.iter().flat_map(|b| &b.sessions).collect();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].session.native_id.as_deref(), Some("thread-1"));
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_the_database_or_its_log_is_refused() {
    for name in ["statev2.sqlite", "statev2.sqlite-wal", "settings.json"] {
        let home = Home::new();
        let outside = Home::new();
        let (path, target) = (home.userdata().join(name), outside.userdata().join("settings.json"));
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink(target, &path).unwrap();
        let batches = home.batches();
        assert!(batches.iter().all(|b| b.sessions.is_empty()), "{name}");
        assert!(batches.iter().any(|b| b.read_status == ReadStatus::Failed), "{name}");
    }
}

#[test]
fn a_checkpoint_depends_on_its_thread_only() {
    let home = Home::new();
    let conn = home.open();
    add_thread(&conn, "other", "acpRegistry", "acpRegistry_devin");
    talk(&conn, "other", "hello");
    let digests = || -> Vec<(String, String)> {
        let batches = home.batches();
        batches.into_iter().map(|b| (b.source.source_path, b.source.checkpoint.digest)).collect()
    };
    let before = digests();
    assert_eq!(before.len(), 3, "two threads and the database");
    talk(&conn, "other", "more");
    let after = digests();
    let changed: Vec<_> = before.iter().zip(&after).filter(|(a, b)| a != b).map(|(a, _)| a.0.as_str()).collect();
    assert_eq!(changed, ["statev2.sqlite#other"]);
}

#[test]
fn a_thread_that_grows_keeps_its_ids() {
    let home = Home::new();
    let first = home.sessions().remove(0);
    talk(&home.open(), "thread-1", "one more thing");
    let second = home.sessions().remove(0);
    assert_eq!(second.messages.len(), first.messages.len() + 1);
    assert_eq!(second.messages[..first.messages.len()], first.messages[..]);
    assert_eq!(second.session.id, first.session.id);
}

#[test]
fn what_is_still_written_comes_when_it_is_done() {
    let home = Home::new();
    let conn = home.open();
    add_thread(&conn, "live", "acpRegistry", "acpRegistry_devin");
    let run = add_run(&conn, "live", "acpRegistry_devin", "running");
    let queued = add_run(&conn, "live", "acpRegistry_devin", "queued");
    add_item(&conn, "live", &run, "user_message", "completed", json!({"text": "question"}));
    let answer = add_item(&conn, "live", &run, "assistant_message", "running", json!({"text": "ans", "streaming": true}));
    add_item(&conn, "live", &run, "command_execution", "pending", json!({"input": "ls"}));
    add_item(&conn, "live", &queued, "user_message", "pending", json!({"text": "not sent yet"}));
    let live = || home.sessions().into_iter().find(|s| s.session.native_id.as_deref() == Some("live")).unwrap();
    let digest = || live().session.provenance.checkpoint.digest;
    assert_eq!(texts(&live()), ["question"]);
    let before = digest();
    conn.execute(
        "UPDATE orchestration_v2_projection_turn_items SET updated_at='2026-10-20T09:00:02.000Z',
         payload_json=json_set(payload_json,'$.text','answer') WHERE turn_item_id=?1",
        [&answer],
    )
    .unwrap();
    assert_eq!(digest(), before, "a half written answer changes nothing");
    conn.execute(
        "UPDATE orchestration_v2_projection_turn_items SET status='completed',
         payload_json=json_set(payload_json,'$.streaming',json('false')) WHERE turn_item_id=?1",
        [&answer],
    )
    .unwrap();
    assert_eq!(texts(&live()), ["question", "answer"]);
    // The app was closed in the middle: the run ended, the command never did.
    conn.execute("UPDATE orchestration_v2_projection_runs SET status='interrupted' WHERE run_id=?1", [&run]).unwrap();
    assert_eq!(live().messages.len(), 3);
}

#[test]
fn an_archived_thread_is_over_and_a_deleted_one_is_not_read() {
    let home = Home::new();
    let conn = home.open();
    conn.execute_batch("UPDATE orchestration_v2_projection_threads SET archived_at='2026-10-12T08:00:00.000Z' WHERE thread_id='thread-1'")
        .unwrap();
    let s = home.sessions().remove(0).session;
    assert_eq!(s.status, "completed");
    assert_eq!(s.ended_at, Some(1_791_792_000_000));
    assert!(s.completion.is_some());
    conn.execute_batch("UPDATE orchestration_v2_projection_threads SET deleted_at='2026-10-13T08:00:00.000Z'").unwrap();
    assert_eq!(home.threads(), Vec::<String>::new());
}

#[test]
fn a_subagent_thread_names_its_parent_and_a_fork_does_not() {
    let home = Home::new();
    let conn = home.open();
    for (id, relation) in [("child", "subagent"), ("copy", "fork")] {
        add_thread(&conn, id, "acpRegistry", "acpRegistry_devin");
        talk(&conn, id, "hello");
        conn.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,
             '$.lineage.parentThreadId','thread-1','$.lineage.relationshipToParent',?2) WHERE thread_id=?1",
            [id, relation],
        )
        .unwrap();
    }
    let sessions = home.sessions();
    let get = |id: &str| &sessions.iter().find(|s| s.session.native_id.as_deref() == Some(id)).unwrap().session;
    assert_eq!(get("child").native_parent_id.as_deref(), Some("thread-1"));
    assert_eq!(get("child").parent_id.as_ref(), Some(&get("thread-1").id));
    assert_eq!((&get("copy").native_parent_id, &get("copy").parent_id), (&None, &None));
}

#[test]
fn every_kind_of_item_is_read() {
    let home = Home::new();
    let conn = home.open();
    add_thread(&conn, "all", "acpRegistry", "acpRegistry_devin");
    let image = format!("data:image/png;base64,{}", "A".repeat(5000));
    for (kind, status, more) in [
        ("user_message", "completed", json!({"text": "", "attachments": [{"type": "image", "name": "a.png"}]})),
        ("todo_list", "completed", json!({"steps": [{"text": "one", "status": "completed"}, {"text": "two", "status": "pending"}]})),
        ("proposed_plan", "completed", json!({"markdown": "the plan"})),
        ("dynamic_tool", "failed", json!({"toolName": "shot", "input": {"path": "a.html"}, "output": [{"type": "image", "url": image}]})),
        ("subagent", "completed", json!({"prompt": "look", "result": "found", "childThreadId": "c"})),
        ("file_search", "completed", json!({"pattern": "x", "results": [{"fileName": "a.rs"}]})),
        ("web_search", "completed", json!({"patterns": ["y"]})),
        ("error", "failed", json!({"failure": {"class": "usage_limit", "message": "limit reached", "code": null}})),
        ("something_new", "completed", json!({})),
    ] {
        add_item(&conn, "all", "ended", kind, status, more);
    }
    let sessions = home.sessions();
    let all = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("all")).unwrap();
    assert_eq!(all.messages.len(), 8);
    assert_eq!(texts(all), ["[attachment: a.png]", "the plan"]);
    let has = |f: &dyn Fn(&ContentBlock) -> bool| all.messages.iter().flat_map(|m| &m.blocks).any(f);
    assert!(has(&|b| matches!(b, ContentBlock::Checklist { items } if items[0].checked && !items[1].checked)));
    assert!(has(&|b| matches!(b, ContentBlock::ToolCall { name, files, .. } if name == "shot" && files == &["a.html"])));
    assert!(has(&|b| matches!(b, ContentBlock::ToolResult { is_error: Some(true), output, .. }
        if output[0]["url"] == "[image omitted]")));
    assert!(has(&|b| matches!(b, ContentBlock::Error { message, code: Some(c) } if message == "limit reached" && c == "usage_limit")));
    assert!(has(&|b| matches!(b, ContentBlock::ToolResult { output, .. } if output == "found")));
}

#[test]
fn another_version_of_the_database_is_reported() {
    for (change, said) in [
        ("DROP TABLE orchestration_v2_projection_runs", "no table orchestration_v2_projection_runs"),
        ("ALTER TABLE orchestration_v2_projection_turn_items RENAME COLUMN payload_json TO body", "no column payload_json"),
    ] {
        let home = Home::new();
        home.open().execute_batch(change).unwrap();
        let why = home.problem();
        assert!(why.contains("this version of the T3 Code database is not supported") && why.contains(said), "{why}");
    }
    // Made a moment ago and still empty.
    let home = Home::new();
    std::fs::remove_file(home.db()).unwrap();
    home.open().execute_batch("VACUUM").unwrap();
    assert_eq!(home.threads(), Vec::<String>::new());
}

#[test]
fn damage_is_reported() {
    // One row: the thread is reported alone.
    let home = Home::new();
    let conn = home.open();
    add_thread(&conn, "bad", "acpRegistry", "acpRegistry_devin");
    talk(&conn, "bad", "hello");
    conn.execute_batch("UPDATE orchestration_v2_projection_turn_items SET payload_json='{' WHERE thread_id='bad'").unwrap();
    let batches = home.batches();
    let failed: Vec<_> = batches.iter().filter(|b| b.read_status == ReadStatus::Failed).collect();
    assert_eq!((failed.len(), failed[0].source.source_path.as_str()), (1, "statev2.sqlite#bad"));
    assert_eq!(batches.iter().flat_map(|b| &b.sessions).count(), 1);

    // No database at all.
    let home = Home::new();
    std::fs::write(home.db(), b"NOT A SQLITE DATABASE").unwrap();
    assert!(!home.problem().is_empty());
}

/// Pages of a large database are overwritten. It is not checked whole, so the reading must notice.
#[cfg(target_os = "macos")]
#[test]
fn damage_in_a_large_database_is_reported() {
    let home = Home::new();
    let conn = home.open();
    fill(&conn, "thread-2", 66);
    add_thread(&conn, "late", "acpRegistry", "acpRegistry_devin");
    conn.execute_batch("BEGIN").unwrap();
    for _ in 0..200 {
        talk(&conn, "late", &"word ".repeat(300));
    }
    conn.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    drop(conn);
    let mut bytes = std::fs::read(home.db()).unwrap();
    let from = bytes.len() - 200 * 1024;
    bytes[from..from + 100 * 1024].fill(0xA5);
    std::fs::write(home.db(), bytes).unwrap();
    let batches = home.batches();
    assert!(batches.iter().any(|b| b.read_status == ReadStatus::Failed), "nothing was reported");
    assert!(batches.iter().flat_map(|b| &b.sessions).all(|s| s.session.native_id.as_deref() != Some("late")));
}

#[test]
fn worktrees_are_not_searched() {
    let home = Home::new();
    let stray = home.userdata().join("worktrees/project");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::rename(home.db(), stray.join("statev2.sqlite")).unwrap();
    assert!(home.batches().is_empty());
}

/// Read in parts with small limits; gives the batches of each part.
fn parts(home: &Home, limits: Limits, known: &[ImportBatch]) -> Vec<Vec<ImportBatch>> {
    let root = home.userdata().canonicalize().unwrap();
    let context = SourceContext {
        store: StoreIdentity::new("t3-code", &root.to_string_lossy(), "test"),
        approved_roots: vec![root.clone()],
        installation_id: None,
        generation: 1,
        revision: 1,
    };
    let adapter = adapter();
    let boundary = ReadBoundary::new(&context.approved_roots).unwrap();
    let known = |key: &str| known.iter().map(|b| &b.source).find(|s| s.key() == key).cloned();
    let mut all = Vec::new();
    t3_code::read_with(limits, &adapter, &adapter.history_sources[0], &context, &boundary, &root, &known, &mut |part| {
        all.push(part);
        true
    });
    all
}

fn many(count: usize) -> Home {
    let home = Home::new();
    let conn = home.open();
    conn.execute_batch("BEGIN").unwrap();
    for n in 0..count {
        let id = format!("many-{n:04}");
        add_thread(&conn, &id, "acpRegistry", "acpRegistry_devin");
        talk(&conn, &id, "hello");
    }
    conn.execute_batch("COMMIT").unwrap();
    home
}

#[test]
fn threads_come_in_parts() {
    let home = many(24);
    let sizes = |limits| parts(&home, limits, &[]).iter().map(Vec::len).collect::<Vec<_>>();
    assert_eq!(sizes(Limits { part_threads: 10, ..Default::default() }), [10, 10, 5, 1]);
    assert_eq!(sizes(Limits { part_bytes: 1, ..Default::default() }).len(), 26);
    assert_eq!(sizes(Limits::default()), [25, 1]);
}

#[test]
fn what_is_over_the_limits_of_a_run_comes_with_the_next_one() {
    let home = many(9);
    let limits = Limits { run_bytes: 400, ..Default::default() };
    let mut have: Vec<ImportBatch> = Vec::new();
    for run in 0.. {
        assert!(run < 10);
        let got: Vec<_> = parts(&home, limits, &have).into_iter().flatten().collect();
        let last = got.last().unwrap();
        let done = last.read_status == ReadStatus::Complete;
        assert!(done || last.diagnostics[0].message.contains("left for the next import"));
        have.extend(got.into_iter().filter(|b| !b.sessions.is_empty()));
        if done {
            break;
        }
    }
    assert_eq!(have.len(), 10, "each thread was read once");
}

/// What is known by its checkpoint is not read: its content can even be damaged.
#[test]
fn the_content_of_an_unchanged_thread_is_not_read() {
    let home = many(3);
    let first: Vec<_> = parts(&home, Limits::default(), &[]).into_iter().flatten().collect();
    home.open()
        .execute_batch("UPDATE orchestration_v2_projection_turn_items SET payload_json=replace(payload_json,'{','!')")
        .unwrap();
    let second: Vec<_> = parts(&home, Limits::default(), &first).into_iter().flatten().collect();
    assert_eq!(second.len(), first.len());
    assert!(second.iter().all(|b| b.read_status == ReadStatus::Complete && b.sessions.is_empty()));
}

#[test]
fn a_thread_with_too_many_messages_is_reported_alone() {
    let limits = Limits { thread_rows: 3, ..Default::default() };
    let batches: Vec<_> = parts(&many(2), limits, &[]).into_iter().flatten().collect();
    let failed: Vec<_> = batches.iter().filter(|b| b.read_status == ReadStatus::Failed).collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].source.source_path, "statev2.sqlite#thread-1");
    assert_eq!(failed[0].diagnostics[0].message, "Skipped, too large (over 250,000 records): statev2.sqlite#thread-1");
    assert_eq!(batches.iter().filter(|b| !b.sessions.is_empty()).count(), 2);
}
