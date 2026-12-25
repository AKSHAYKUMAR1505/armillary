use orrery_adapters::adapter_spec::{AdapterDef, HistorySourceDef};
use orrery_adapters::model::ContentBlock;
use orrery_adapters::modules::dispatch;
use rusqlite::Connection;
use std::fs::File;
use std::io::Write;
use tempfile::tempdir;

fn make_t3_adapter() -> (AdapterDef, HistorySourceDef) {
    let source = HistorySourceDef {
        id: Some("t3-code-source".to_string()),
        format: "sqlite".to_string(),
        source_unit: Some("shared_database".to_string()),
        paths: std::collections::HashMap::new(),
        fixture_paths: vec!["userdata/statev2.sqlite".to_string()],
        query: None,
        mapping: None,
        module: Some("t3-code".to_string()),
    };
    let adapter = AdapterDef {
        id: "t3-code".to_string(),
        name: "T3 Code".to_string(),
        vendor: "T3 Tools".to_string(),
        family: "agent orchestrators".to_string(),
        kind: "desktop".to_string(),
        homepage: None,
        docs_url: None,
        coverage: Some("history".to_string()),
        detection: Default::default(),
        adapter_version: "0.1.0-unverified".to_string(),
        store_namespace: Some("t3-code".to_string()),
        history_sources: vec![source.clone()],
    };
    (adapter, source)
}

/// Create a synthetic T3 Code statev2.sqlite with the V2 projection tables.
/// `driver` is the provider driver kind for the single thread.
fn create_t3_db(dir: &tempfile::TempDir, driver: &str, deleted: bool) -> std::path::PathBuf {
    let userdata = dir.path().join("userdata");
    std::fs::create_dir_all(&userdata).unwrap();
    let db_path = userdata.join("statev2.sqlite");
    let conn = Connection::open(&db_path).unwrap();

    let deleted_sql = if deleted {
        "'2026-10-10T12:00:00Z'"
    } else {
        "NULL"
    };
    let deleted_json = if deleted {
        "\"2026-10-10T12:00:00Z\""
    } else {
        "null"
    };

    let sql = format!(
        r#"
        CREATE TABLE projection_projects (
            project_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            workspace_root TEXT NOT NULL,
            default_model TEXT,
            scripts_json TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            deleted_at TEXT
        );
        CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            title TEXT NOT NULL,
            default_provider TEXT NOT NULL,
            runtime_mode TEXT NOT NULL,
            interaction_mode TEXT NOT NULL,
            active_provider_thread_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            archived_at TEXT,
            deleted_at TEXT,
            payload_json TEXT NOT NULL,
            provider_instance_id TEXT
        );
        CREATE TABLE orchestration_v2_projection_provider_threads (
            provider_thread_id TEXT PRIMARY KEY,
            thread_id TEXT,
            owner_node_id TEXT,
            provider TEXT NOT NULL,
            provider_session_id TEXT,
            status TEXT NOT NULL,
            first_run_ordinal INTEGER,
            last_run_ordinal INTEGER,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            driver TEXT,
            provider_instance_id TEXT
        );
        CREATE TABLE orchestration_v2_projection_runs (
            run_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            ordinal INTEGER NOT NULL,
            provider TEXT NOT NULL,
            provider_thread_id TEXT,
            status TEXT NOT NULL,
            requested_at TEXT NOT NULL,
            completed_at TEXT,
            payload_json TEXT NOT NULL,
            provider_instance_id TEXT
        );
        CREATE TABLE orchestration_v2_projection_turn_items (
            turn_item_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            node_id TEXT,
            provider_thread_id TEXT,
            provider_turn_id TEXT,
            parent_item_id TEXT,
            ordinal INTEGER NOT NULL,
            type TEXT NOT NULL,
            status TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );

        INSERT INTO projection_projects VALUES (
            'proj-1', 'web-app', '/Users/developer/code/web-app', NULL, '[]',
            '2026-10-01T00:00:00Z', '2026-10-12T10:30:00Z', NULL
        );

        INSERT INTO orchestration_v2_projection_threads VALUES (
            'thread-1', 'proj-1', 'Fix the login redirect', '{driver}',
            'full-access', 'default', 'pt-1',
            '2026-10-12T09:00:00Z', '2026-10-12T10:30:00Z', NULL,
            {deleted_sql},
            '{{"id":"thread-1","projectId":"proj-1","title":"Fix the login redirect","providerInstanceId":"{driver}","modelSelection":"test-model","runtimeMode":"full-access","interactionMode":"default","createdAt":"2026-10-12T09:00:00Z","updatedAt":"2026-10-12T10:30:00Z","deletedAt":{deleted_json}}}',
            '{driver}'
        );

        INSERT INTO orchestration_v2_projection_provider_threads VALUES (
            'pt-1', 'thread-1', NULL, '{driver}', NULL, 'idle', 1, 1,
            '2026-10-12T10:30:00Z',
            '{{"id":"pt-1","driver":"{driver}","providerInstanceId":"{driver}","providerSessionId":null,"appThreadId":"thread-1","ownerNodeId":null,"nativeThreadRef":{{"driver":"{driver}","nativeId":"native-123","strength":"strong"}},"nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[],"forkedFrom":null,"createdAt":"2026-10-12T09:00:00Z","updatedAt":"2026-10-12T10:30:00Z"}}',
            '{driver}', '{driver}'
        );

        INSERT INTO orchestration_v2_projection_runs VALUES (
            'run-1', 'thread-1', 1, '{driver}', 'pt-1', 'completed',
            '2026-10-12T09:00:00Z', '2026-10-12T10:30:00Z',
            '{{"id":"run-1","threadId":"thread-1","ordinal":1,"providerInstanceId":"{driver}","modelSelection":"test-model","providerThreadId":"pt-1","userMessageId":"msg-1","rootNodeId":"node-1","activeAttemptId":null,"status":"completed","requestedAt":"2026-10-12T09:00:00Z","startedAt":"2026-10-12T09:00:05Z","completedAt":"2026-10-12T10:30:00Z","checkpointId":null,"contextHandoffId":null}}',
            '{driver}'
        );

        INSERT INTO orchestration_v2_projection_turn_items VALUES (
            'item-1', 'thread-1', 'run-1', 'node-1', 'pt-1', NULL, NULL, 1,
            'user_message', 'completed', '2026-10-12T09:00:00Z',
            '{{"id":"item-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1","ordinal":1,"status":"completed","type":"user_message","messageId":"msg-1","text":"Fix the login redirect","inputIntent":"turn_start","attachments":[]}}'
        );
        INSERT INTO orchestration_v2_projection_turn_items VALUES (
            'item-2', 'thread-1', 'run-1', 'node-2', 'pt-1', NULL, 'item-1', 2,
            'assistant_message', 'completed', '2026-10-12T09:05:00Z',
            '{{"id":"item-2","threadId":"thread-1","runId":"run-1","nodeId":"node-2","ordinal":2,"status":"completed","type":"assistant_message","messageId":"msg-2","text":"I will check the auth callback.","streaming":false}}'
        );
        INSERT INTO orchestration_v2_projection_turn_items VALUES (
            'item-3', 'thread-1', 'run-1', 'node-3', 'pt-1', NULL, 'item-2', 3,
            'reasoning', 'completed', '2026-10-12T09:06:00Z',
            '{{"id":"item-3","threadId":"thread-1","runId":"run-1","nodeId":"node-3","ordinal":3,"status":"completed","type":"reasoning","text":"The callback URL might be wrong.","streaming":false}}'
        );
        INSERT INTO orchestration_v2_projection_turn_items VALUES (
            'item-4', 'thread-1', 'run-1', 'node-4', 'pt-1', NULL, 'item-2', 4,
            'command_execution', 'completed', '2026-10-12T09:10:00Z',
            '{{"id":"item-4","threadId":"thread-1","runId":"run-1","nodeId":"node-4","ordinal":4,"status":"completed","type":"command_execution","input":"cat src/auth/callback.ts","description":"Read the callback","output":"export function callback() {{}}","exitCode":0}}'
        );
        "#,
        driver = driver,
        deleted_sql = deleted_sql,
        deleted_json = deleted_json,
    );

    conn.execute_batch(&sql).unwrap();
    db_path
}

#[test]
fn test_t3_code_imports_acp_registry_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "acpRegistry", false);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(sessions.len(), 1, "acpRegistry thread should be imported");
    let s = &sessions[0];
    assert_eq!(s.session.native_id.as_deref(), Some("thread-1"));
    assert_eq!(s.session.agent_id, "t3-code");
    assert_eq!(s.session.title.as_deref(), Some("Fix the login redirect"));
    assert_eq!(
        s.session.project_root.as_deref(),
        Some("/Users/developer/code/web-app")
    );
    assert_eq!(s.session.model.as_deref(), Some("test-model"));
    assert_eq!(s.session.turns, 1);

    // Messages: user message, assistant message with tool call. Reasoning is skipped.
    assert_eq!(s.messages.len(), 2, "reasoning item must not become a message");

    let m1 = &s.messages[0];
    assert_eq!(m1.role, "user");
    assert_eq!(m1.blocks.len(), 1);
    match &m1.blocks[0] {
        ContentBlock::Text { text } => assert_eq!(text, "Fix the login redirect"),
        other => panic!("Expected Text block, got {:?}", other),
    }

    let m2 = &s.messages[1];
    assert_eq!(m2.role, "assistant");
    let has_text = m2
        .blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("auth callback")));
    assert!(has_text, "assistant text should be present");
    let has_tool = m2
        .blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolCall { name, .. } if name == "command_execution"));
    assert!(has_tool, "command_execution tool call should be present");
}

#[test]
fn test_t3_code_skips_claude_agent_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "claudeAgent", false);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(
        sessions.len(),
        0,
        "claudeAgent thread must be skipped: Armillary imports claude-code itself"
    );
}

#[test]
fn test_t3_code_skips_codex_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "codex", false);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(sessions.len(), 0, "codex thread must be skipped");
}

#[test]
fn test_t3_code_skips_cursor_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "cursor", false);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(sessions.len(), 0, "cursor thread must be skipped");
}

#[test]
fn test_t3_code_skips_opencode_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "opencode", false);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(sessions.len(), 0, "opencode thread must be skipped");
}

#[test]
fn test_t3_code_skips_deleted_thread() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "acpRegistry", true);

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(sessions.len(), 0, "deleted thread must not be imported");
}

#[test]
fn test_t3_code_missing_tables_returns_empty() {
    let dir = tempdir().unwrap();
    let userdata = dir.path().join("userdata");
    std::fs::create_dir_all(&userdata).unwrap();
    let db_path = userdata.join("statev2.sqlite");
    let _conn = Connection::open(&db_path).unwrap();

    let (adapter, source) = make_t3_adapter();
    let sessions = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(
        sessions.len(),
        0,
        "missing V2 tables must give an empty result, not a crash"
    );
}

#[test]
fn test_t3_code_second_import_is_idempotent() {
    let dir = tempdir().unwrap();
    create_t3_db(&dir, "acpRegistry", false);

    let (adapter, source) = make_t3_adapter();
    let first = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();
    let second = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();

    assert_eq!(first.len(), second.len());
    if first.is_empty() {
        return;
    }
    assert_eq!(first[0].session.id, second[0].session.id);
    assert_eq!(first[0].messages.len(), second[0].messages.len());
    for (a, b) in first[0].messages.iter().zip(second[0].messages.iter()) {
        assert_eq!(a.id, b.id);
    }
}

#[test]
fn test_t3_code_growing_thread() {
    let dir = tempdir().unwrap();
    let db_path = create_t3_db(&dir, "acpRegistry", false);

    let (adapter, source) = make_t3_adapter();
    let first = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();
    if first.is_empty() {
        panic!("expected at least one session");
    }
    let first_count = first[0].messages.len();

    // Add another message to the thread.
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO orchestration_v2_projection_turn_items VALUES (
            'item-5', 'thread-1', 'run-1', 'node-5', 'pt-1', NULL, 'item-2', 5,
            'assistant_message', 'completed', '2026-10-12T11:00:00Z',
            '{"id":"item-5","threadId":"thread-1","runId":"run-1","nodeId":"node-5","ordinal":5,"status":"completed","type":"assistant_message","messageId":"msg-3","text":"All done.","streaming":false}'
        );
        "#,
    )
    .unwrap();
    drop(conn);

    let second = dispatch("t3-code", &adapter, &source, dir.path()).unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(
        second[0].messages.len(),
        first_count + 1,
        "growing thread should pick up the new message"
    );
    // The first messages keep their ids.
    for (a, b) in first[0].messages.iter().zip(second[0].messages.iter()) {
        assert_eq!(a.id, b.id);
    }
}

#[test]
fn test_t3_code_corrupt_file_does_not_panic() {
    let dir = tempdir().unwrap();
    let userdata = dir.path().join("userdata");
    std::fs::create_dir_all(&userdata).unwrap();
    let db_path = userdata.join("statev2.sqlite");
    let mut f = File::create(&db_path).unwrap();
    f.write_all(b"NOT A SQLITE DATABASE GARBAGE").unwrap();
    drop(f);

    let (adapter, source) = make_t3_adapter();
    let result = dispatch("t3-code", &adapter, &source, dir.path());
    assert!(result.is_ok() || result.is_err());
}
