//! Invented sessions as charmbracelet/crush v1.2.1 (1cda8eb5ca) saves them:
//! internal/db/migrations/20250424200609_initial.sql (sessions, messages) and
//! internal/message/message.go:793-840 (the part types, including shell_command and sub_agent_report).

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};

fn read(sql: &str) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".crush");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("crush.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("crush").unwrap(), home.path())
        .unwrap()
}

fn blocks(session: &NormalizedSession) -> Vec<String> {
    session
        .messages
        .iter()
        .flat_map(|m| {
            m.blocks.iter().map(|b| match b {
                ContentBlock::Text { text } => format!("text:{text}"),
                ContentBlock::Code { code, language } => format!("code:{code}:{language:?}"),
                ContentBlock::ToolCall { call_id, name, .. } => format!("call:{call_id}:{name}"),
                ContentBlock::ToolResult { call_id, output, is_error } => {
                    format!("result:{call_id}:{output}:{is_error:?}")
                }
                other => format!("other:{other:?}"),
            })
        })
        .collect()
}

/// The schema the released writer creates (internal/db/migrations/20250424200609_initial.sql).
const SCHEMA: &str = r#"
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        parent_session_id TEXT,
        title TEXT NOT NULL,
        message_count INTEGER NOT NULL DEFAULT 0,
        prompt_tokens INTEGER NOT NULL DEFAULT 0,
        completion_tokens INTEGER NOT NULL DEFAULT 0,
        cost REAL NOT NULL DEFAULT 0.0,
        updated_at INTEGER NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE messages (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        role TEXT NOT NULL,
        parts TEXT NOT NULL DEFAULT '[]',
        model TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        finished_at INTEGER,
        FOREIGN KEY (session_id) REFERENCES sessions (id) ON DELETE CASCADE
    );
"#;

/// A bang-mode shell command and a subagent report are parts of a message.
/// The old reader ignored both (message.go:793-840, content.go:172-176,210-219).
#[test]
fn shell_commands_and_subagent_reports_are_read() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'Fix', 3, 100, 50, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('m1', 's1', 'user', '[{"type":"text","data":{"text":"hello"}}]', NULL, 1001, 1001),
            ('m2', 's1', 'user', '[{"type":"shell_command","data":{"command":"pwd","output":"/blue","exit_code":0}}]', NULL, 1002, 1002),
            ('m3', 's1', 'assistant', '[{"type":"text","data":{"text":"working"}},
                {"type":"sub_agent_report","data":{"label":"scout","output":"found it","failed":false}}]', NULL, 1003, 1003);
    "#;
    let sessions = read(&sql);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:hello",
            "code:pwd:Some(\"shell\")",
            "text:/blue",
            "text:working",
            "text:scout: found it",
        ]
    );
}

/// A shell command with no output shows only the command. A subagent report with no label shows
/// only the output. Empty parts add nothing.
#[test]
fn empty_fields_add_nothing() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'T', 2, 0, 0, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('m1', 's1', 'user', '[{"type":"shell_command","data":{"command":"ls","output":"","exit_code":0}}]', NULL, 1001, 1001),
            ('m2', 's1', 'assistant', '[{"type":"sub_agent_report","data":{"label":"","output":"report text"}}]', NULL, 1002, 1002);
    "#;
    let sessions = read(&sql);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "code:ls:Some(\"shell\")",
            "text:report text",
        ]
    );
}

/// A message with only parts the old reader ignored had an empty text block. The new reader
/// shows the actual content.
#[test]
fn a_message_of_only_shell_command_is_not_empty() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'T', 1, 0, 0, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('m1', 's1', 'user', '[{"type":"shell_command","data":{"command":"echo hi","output":"hi","exit_code":0}}]', NULL, 1001, 1001);
    "#;
    let sessions = read(&sql);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "code:echo hi:Some(\"shell\")",
            "text:hi",
        ]
    );
}

/// Crush writes created_at with one-second resolution and random UUID message ids. Upstream
/// breaks ties by rowid (internal/db/sql/messages.sql:14-20), the insertion order. The old reader
/// used the random id as the tiebreak, so a message written later in the same second could show
/// first when its UUID sorts earlier.
#[test]
fn equal_times_are_ordered_by_insertion_not_random_id() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'T', 2, 0, 0, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz', 's1', 'user', '[{"type":"text","data":{"text":"written first"}}]', NULL, 1001, 1001),
            ('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa', 's1', 'assistant', '[{"type":"text","data":{"text":"written second"}}]', NULL, 1001, 1001);
    "#;
    let sessions = read(&sql);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:written first",
            "text:written second",
        ]
    );
}

/// Text, tool calls, tool results and code parts read the same as before.
#[test]
fn the_known_part_types_are_unchanged() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'T', 2, 0, 0, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('m1', 's1', 'user', '[{"type":"text","data":{"text":"read a.txt"}}]', NULL, 1001, 1001),
            ('m2', 's1', 'assistant', '[
                {"type":"text","data":{"text":"I will read it."}},
                {"type":"tool_call","data":{"id":"c1","name":"read","input":{"path":"a.txt"}}},
                {"type":"tool_result","data":{"tool_call_id":"c1","content":"contents","is_error":false}},
                {"type":"code","data":{"code":"fn main {}","language":"rust"}}
            ]', NULL, 1002, 1002);
    "#;
    let sessions = read(&sql);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:read a.txt",
            "text:I will read it.",
            "call:c1:read",
            "result:c1:\"contents\":Some(false)",
            "code:fn main {}:Some(\"rust\")",
        ]
    );
}

/// Why an answer failed (`Finish`), an attached file (`BinaryContent`, whose fields have no JSON names) and a prompt
/// that Crush wrote to go on (`TextContent.Hidden`), all in internal/message/content.go. A prompt has an empty model.
#[test]
fn failed_answers_attached_files_hidden_prompts_and_the_model_are_read() {
    let sql = SCHEMA.to_string() + r#"
        INSERT INTO sessions VALUES ('s1', NULL, 'Fix', 5, 100, 50, 0.0, 2000, 1000);
        INSERT INTO messages (id, session_id, role, parts, model, created_at, updated_at) VALUES
            ('m1', 's1', 'user', '[{"type":"text","data":{"text":"look"}},{"type":"binary","data":{"Path":"/blue/shot.png","MIMEType":"image/png","Data":"aGVsbG8="}}]', '', 1001, 1001),
            ('m2', 's1', 'assistant', '[{"type":"finish","data":{"reason":"error","time":1002,"message":"Request timed out","details":"No answer in 60s."}}]', 'gpt-5', 1002, 1002),
            ('m3', 's1', 'user', '[{"type":"text","data":{"text":"Go on.","hidden":true}}]', NULL, 1003, 1003),
            ('m4', 's1', 'assistant', '[{"type":"finish","data":{"reason":"content_filter","time":1004}}]', NULL, 1004, 1004),
            ('m5', 's1', 'assistant', '[{"type":"text","data":{"text":"Done."}},{"type":"finish","data":{"reason":"end_turn","time":1005}}]', NULL, 1005, 1005);
    "#;
    let sessions = read(&sql);
    let error = |message: &str, code: &str| ContentBlock::Error { message: message.into(), code: Some(code.into()) };
    let text = |text: &str| ContentBlock::Text { text: text.into() };
    let file = ContentBlock::Attachment { reference: "/blue/shot.png".into(), mime_type: Some("image/png".into()), label: None };
    let got: Vec<_> = sessions[0].messages.iter().map(|m| (m.role.as_str(), m.blocks.clone())).collect();
    assert_eq!(got, [
        ("user", vec![text("look"), file]),
        ("assistant", vec![error("Request timed out: No answer in 60s.", "error")]),
        ("system", vec![text("Go on.")]),
        ("assistant", vec![error("content_filter", "content_filter")]),
        ("assistant", vec![text("Done.")]),
    ]);
    assert_eq!(sessions[0].session.turns, 1);
    assert_eq!(sessions[0].session.model.as_deref(), Some("gpt-5"));
}
