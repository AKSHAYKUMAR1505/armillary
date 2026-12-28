//! Invented sessions as NousResearch/hermes-agent v1.1.1 (4f19896848) saves them:
//! persistence/sqlite/_schema_ddl.py (sessions, messages) and
//! persistence/sqlite/conversation/_store/messages_sql.py (the insert with tool_call_id).

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};

fn read(sql: &str) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("hermes-agent-cli").unwrap(), home.path())
        .unwrap()
}

fn blocks(session: &NormalizedSession) -> Vec<String> {
    session
        .messages
        .iter()
        .flat_map(|m| {
            m.blocks.iter().map(|b| match b {
                ContentBlock::Text { text } => format!("text:{text}"),
                ContentBlock::ToolCall { call_id, name, .. } => format!("call:{call_id}:{name}"),
                ContentBlock::ToolResult { call_id, output, is_error } => {
                    format!("result:{call_id}:{output}:{is_error:?}")
                }
                other => format!("other:{other:?}"),
            })
        })
        .collect()
}

/// The schema the released writer creates (persistence/sqlite/_schema_ddl.py:192,264).
const SCHEMA: &str = r#"
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        started_at REAL NOT NULL,
        ended_at REAL,
        model TEXT,
        cwd TEXT,
        title TEXT,
        input_tokens INTEGER DEFAULT 0,
        output_tokens INTEGER DEFAULT 0,
        status TEXT
    );
    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL REFERENCES sessions(id),
        role TEXT NOT NULL,
        content TEXT,
        tool_call_id TEXT,
        tool_calls TEXT,
        tool_name TEXT,
        timestamp REAL NOT NULL
    );
"#;

/// A tool answer is its own message with the id of the call in tool_call_id. It belongs next to the
/// call, not as loose text (messages_sql.py:22-24, hermes_state.py:422-437).
#[test]
fn a_tool_answer_is_linked_to_its_call() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp) VALUES
            ('s1', 'user', 'Read the file', NULL, NULL, NULL, 1001.0),
            ('s1', 'assistant', 'I will read it.', NULL,
             '[{{"id":"c1","name":"read_file","args":{{"path":"a.txt"}}}}]', NULL, 1002.0),
            ('s1', 'tool', 'file contents here', 'c1', NULL, 'read_file', 1003.0),
            ('s1', 'assistant', 'Done.', NULL, NULL, NULL, 1004.0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:Read the file",
            "text:I will read it.",
            "call:c1:read_file",
            "result:c1:\"file contents here\":None",
            "text:Done.",
        ]
    );
}

/// A tool message without a tool_call_id stays text, as before. An old database without the column
/// reads the same as before.
#[test]
fn a_tool_message_without_a_call_id_stays_text() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, NULL, NULL, '/work', NULL, 0, 0, NULL);
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp) VALUES
            ('s1', 'user', 'hello', NULL, NULL, NULL, 1001.0),
            ('s1', 'tool', 'loose output', NULL, NULL, NULL, 1002.0),
            ('s1', 'tool', '', 'c1', NULL, NULL, 1003.0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:hello",
            "text:loose output",
            "result:c1:\"\":None",
        ]
    );
}

/// The released writer v1.1.2 stores tool calls in the OpenAI shape
/// {"id","type":"function","function":{"name","arguments"}} with arguments as a JSON text
/// (agent/chat_completion_helpers_tool_calls.py:87-99, persistence/sqlite/conversation/_store/messages.py:212).
/// The old reader read only top-level name, args or input, so a normal archived call showed as
/// unknown with null input.
#[test]
fn a_tool_call_in_the_openai_function_shape_is_read() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp) VALUES
            ('s1', 'user', 'Read the file', NULL, NULL, NULL, 1001.0),
            ('s1', 'assistant', NULL, NULL,
             '[{{"id":"c1","type":"function","function":{{"name":"read_file","arguments":"{{\"path\":\"a.txt\"}}"}}}}]', NULL, 1002.0),
            ('s1', 'tool', 'file contents here', 'c1', NULL, 'read_file', 1003.0),
            ('s1', 'assistant', 'Done.', NULL, NULL, NULL, 1004.0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:Read the file",
            "call:c1:read_file",
            "result:c1:\"file contents here\":None",
            "text:Done.",
        ]
    );
    // The input is the parsed arguments JSON, not null.
    let call = sessions[0].messages[1].blocks.iter().find_map(|b| match b {
        ContentBlock::ToolCall { input, .. } => Some(input),
        _ => None,
    });
    assert_eq!(call, Some(&serde_json::json!({"path": "a.txt"})));
}

/// A database without the tool_call_id column (an older layout) reads exactly as before.
#[test]
fn an_older_layout_without_the_column_reads_the_same() {
    let sessions = read(
        r#"
        CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            started_at REAL NOT NULL,
            ended_at REAL,
            model TEXT,
            cwd TEXT,
            title TEXT
        );
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT,
            tool_calls TEXT,
            tool_name TEXT,
            timestamp REAL NOT NULL
        );
        INSERT INTO sessions VALUES ('s1', 1000.0, NULL, NULL, '/work', NULL);
        INSERT INTO messages (session_id, role, content, tool_calls, tool_name, timestamp) VALUES
            ('s1', 'user', 'hello', NULL, NULL, 1001.0),
            ('s1', 'assistant', 'reading', '[{"id":"c1","name":"read","args":{}}]', NULL, 1002.0),
            ('s1', 'tool', 'the output', NULL, NULL, 1003.0);
        "#,
    );
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:hello",
            "text:reading",
            "call:c1:read",
            "text:the output",
        ]
    );
}
