//! Invented sessions as NousResearch/hermes-agent v1.1.1 (4f19896848) saves them:
//! persistence/sqlite/_schema_ddl.py (sessions, messages) and
//! persistence/sqlite/conversation/_store/messages_sql.py (the insert with tool_call_id).

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{taken_back_id, ContentBlock, NormalizedSession};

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

/// The schema the released writer creates (persistence/sqlite/_schema_ddl.py:192,264,295-296).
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
        timestamp REAL NOT NULL,
        active INTEGER NOT NULL DEFAULT 1,
        compacted INTEGER NOT NULL DEFAULT 0
    );
"#;

/// The schema before the active and compacted columns were added.
const SCHEMA_OLD: &str = r#"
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

/// A schema with the compacted column but no active column. Without active there is no way to
/// tell what was taken back, so every row reads in the conversation.
const SCHEMA_COMPACTED_ONLY: &str = r#"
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
        timestamp REAL NOT NULL,
        compacted INTEGER NOT NULL DEFAULT 0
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

/// Arguments that are not valid JSON stay as the text they are, not null. A model can send
/// arguments that are not JSON (a partial stream, a hand-written call); the archive must not
/// lose them.
#[test]
fn arguments_that_are_not_json_stay_as_text() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp) VALUES
            ('s1', 'user', 'Read the file', NULL, NULL, NULL, 1001.0),
            ('s1', 'assistant', NULL, NULL,
             '[{{"id":"c1","type":"function","function":{{"name":"read_file","arguments":"not json at all"}}}}]', NULL, 1002.0),
            ('s1', 'tool', 'file contents here', 'c1', NULL, 'read_file', 1003.0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let call = sessions[0].messages[1].blocks.iter().find_map(|b| match b {
        ContentBlock::ToolCall { input, .. } => Some(input),
        _ => None,
    });
    assert_eq!(call, Some(&serde_json::Value::String("not json at all".into())));
}

/// Rows that were taken back (active = 0 and not compacted) are not part of the conversation.
/// They are kept in a session of their own beside it, as the engine does for Qwen and Gemini
/// (normalize_apart in crates/adapters/src/engine.rs). Hermes rewind soft-deletes with active = 0
/// (_store/messages.py:1811-1817) and display reads use the active or compacted set
/// (_store/messages_sql.py:53).
#[test]
fn taken_back_rows_are_kept_in_a_session_of_their_own() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted) VALUES
            ('s1', 'user', 'first question', 1001.0, 1, 0),
            ('s1', 'assistant', 'first answer', 1002.0, 1, 0),
            ('s1', 'user', 'taken back question', 1003.0, 0, 0),
            ('s1', 'assistant', 'taken back answer', 1004.0, 0, 0),
            ('s1', 'user', 'second question', 1005.0, 1, 0),
            ('s1', 'assistant', 'second answer', 1006.0, 1, 0);
        "#
    ));
    assert_eq!(sessions.len(), 2);

    // The conversation has the live rows only.
    let conversation = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(
        blocks(conversation),
        [
            "text:first question",
            "text:first answer",
            "text:second question",
            "text:second answer",
        ]
    );

    // The taken back session has the taken back rows, named after its first user line.
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(
        blocks(back),
        [
            "text:taken back question",
            "text:taken back answer",
        ]
    );
    assert_eq!(back.session.native_id.as_deref(), Some(taken_back_id("s1").as_str()));
    assert_eq!(back.session.native_parent_id.as_deref(), Some("s1"));
    assert_eq!(back.session.title.as_deref(), Some("Taken back: taken back question"));
    assert_eq!(back.session.parent_id, Some(conversation.session.id.clone()));

    // The taken back messages keep their native ids (the row ids), so the archive can match
    // them against what the conversation already holds.
    let back_native_ids: Vec<_> = back.messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(back_native_ids, [Some("3"), Some("4")]);
}

/// A taken back session without a user line is called "Taken back turns", as the engine does.
#[test]
fn a_taken_back_session_without_a_user_line_is_called_taken_back_turns() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted) VALUES
            ('s1', 'user', 'question', 1001.0, 1, 0),
            ('s1', 'assistant', 'taken back answer only', 1002.0, 0, 0);
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(back.session.title.as_deref(), Some("Taken back turns"));
}

/// A compacted row (active = 0 but compacted = 1) stays in the conversation. It is part of the
/// active or compacted set that display reads use.
#[test]
fn a_compacted_row_stays_in_the_conversation() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted) VALUES
            ('s1', 'user', 'question', 1001.0, 1, 0),
            ('s1', 'assistant', 'summary of earlier turns', 1002.0, 0, 1),
            ('s1', 'assistant', 'answer', 1003.0, 1, 0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:question",
            "text:summary of earlier turns",
            "text:answer",
        ]
    );
}

/// A database with the compacted column but no active column reads every row in the conversation.
/// Without active there is no way to tell what was taken back; filtering on compacted alone
/// would hide nearly all rows.
#[test]
fn a_database_with_compacted_but_no_active_reads_every_row() {
    let sessions = read(&format!(
        r#"{SCHEMA_COMPACTED_ONLY}
        INSERT INTO sessions VALUES ('s1', 1000.0, NULL, NULL, '/work', NULL, 0, 0, NULL);
        INSERT INTO messages (session_id, role, content, timestamp, compacted) VALUES
            ('s1', 'user', 'hello', 1001.0, 0),
            ('s1', 'assistant', 'reading', 1002.0, 0),
            ('s1', 'tool', 'the output', 1003.0, 0),
            ('s1', 'assistant', 'summary', 1004.0, 1);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:hello",
            "text:reading",
            "text:the output",
            "text:summary",
        ]
    );
}

/// Hermes reads conversation rows by id because its timestamps are not monotonic
/// (_store/messages.py:1466-1473). A rewind can give a later row an earlier timestamp.
#[test]
fn rows_are_ordered_by_id_not_timestamp() {
    let sessions = read(&format!(
        r#"{SCHEMA}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted) VALUES
            ('s1', 'user', 'first by id', 5000.0, 1, 0),
            ('s1', 'assistant', 'second by id but earlier time', 1000.0, 1, 0),
            ('s1', 'user', 'third by id', 3000.0, 1, 0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:first by id",
            "text:second by id but earlier time",
            "text:third by id",
        ]
    );
}

/// A database without the active and compacted columns (an older layout) reads every row, as before.
#[test]
fn an_older_layout_without_active_and_compacted_reads_every_row() {
    let sessions = read(&format!(
        r#"{SCHEMA_OLD}
        INSERT INTO sessions VALUES ('s1', 1000.0, NULL, NULL, '/work', NULL, 0, 0, NULL);
        INSERT INTO messages (session_id, role, content, timestamp) VALUES
            ('s1', 'user', 'hello', 1001.0),
            ('s1', 'assistant', 'reading', 1002.0),
            ('s1', 'tool', 'the output', 1003.0);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:hello",
            "text:reading",
            "text:the output",
        ]
    );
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
