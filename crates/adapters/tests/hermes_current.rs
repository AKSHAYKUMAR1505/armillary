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

/// The current schema with the display and per-occurrence id columns
/// (persistence/sqlite/_schema_ddl.py:295-305): display_identity, display_order, message_uid,
/// tool_call_uids and tool_call_uid beside active and compacted.
const SCHEMA_UID: &str = r#"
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
        compacted INTEGER NOT NULL DEFAULT 0,
        display_identity BLOB,
        display_order INTEGER,
        message_uid TEXT,
        tool_call_uids TEXT,
        tool_call_uid TEXT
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

/// When Hermes makes room in a long chat it rewinds the original rows (active = 0, compacted = 0)
/// and clones the live tail rows (persistence/sqlite/conversation/_store/messages.py:796-820).
/// The copies share the message_uid, and its display shows the logical message once, the live
/// row first (_store/messages.py:1144-1216). The rewound original is a superseded generation,
/// not a turn the user took back: it must not be stored a second time or misfiled as taken back.
#[test]
fn a_compaction_original_with_a_live_copy_is_not_archived_twice() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'the carried question', 1001.0, 0, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'the carried question', 1002.0, 1, 0, X'01', 1, 'uid-1'),
            ('s1', 'assistant', 'the answer', 1003.0, 1, 0, X'02', 3, 'uid-2');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("2"), Some("3")]);
    assert_eq!(
        blocks(&sessions[0]),
        ["text:the carried question", "text:the answer"]
    );
}

/// A compaction carrier keeps its message's message_uid but not its content; the original is
/// archived as compacted and the carrier is live (_store/messages.py:1128-1142). The carrier
/// has OTHER words, so it is a message of its own: the original stays in the conversation at
/// its own place and the carrier follows at its own place. No stored words are lost.
#[test]
fn a_summary_carrier_with_other_words_keeps_the_original_beside_it() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'the full original question', 1001.0, 0, 1, X'01', 1, 'uid-1'),
            ('s1', 'assistant', 'a summary that carries it', 1002.0, 1, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'next question', 1003.0, 1, 0, X'02', 3, 'uid-2');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("1"), Some("2"), Some("3")]);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:the full original question",
            "text:a summary that carries it",
            "text:next question"
        ]
    );
}

/// Copies share the display_order of their first copy (the insert trigger,
/// _schema_ddl.py:698-707), and the display orders the logical messages by it
/// (_store/messages.py:1208-1215), not by the id of the copy that happens to show.
#[test]
fn copies_are_ordered_by_their_shared_display_order() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'first logical message', 1001.0, 0, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'second logical message', 1002.0, 1, 0, X'02', 2, 'uid-2'),
            ('s1', 'user', 'first logical message', 1001.0, 1, 0, X'01', 1, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("3"), Some("2")]);
    assert_eq!(
        blocks(&sessions[0]),
        ["text:first logical message", "text:second logical message"]
    );
}

/// A compaction removes the originals of the messages it carries over, writes its summary and then
/// the live copies, each with a place of its own. A removed row has no place in the display
/// (_store/messages.py:1174-1191), so the summary stays in front of the copies.
#[test]
fn what_a_compaction_carries_over_stays_behind_its_summary() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'old question', 1001.0, 0, 1, X'01', 1, 'uid-1'),
            ('s1', 'assistant', 'old answer', 1002.0, 0, 1, X'02', 2, 'uid-2'),
            ('s1', 'user', 'late question', 1003.0, 0, 0, X'03', 3, 'uid-3'),
            ('s1', 'assistant', 'late answer', 1004.0, 0, 0, X'04', 4, 'uid-4'),
            ('s1', 'user', 'a summary of the start', 1005.0, 1, 0, X'05', 5, 'uid-5'),
            ('s1', 'user', 'late question', 1003.0, 1, 0, X'03', 6, 'uid-3'),
            ('s1', 'assistant', 'late answer', 1004.0, 1, 0, X'04', 7, 'uid-4');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:old question",
            "text:old answer",
            "text:a summary of the start",
            "text:late question",
            "text:late answer"
        ]
    );
}

/// Old stores hold one text with and without the space around it under one message_uid. That is
/// one message. An edited copy with other words stands beside it, at the place of the message.
#[test]
fn copies_that_differ_in_outer_space_are_one_message() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'check' || char(10), 1001.0, 0, 1, X'01', 1, 'uid-1'),
            ('s1', 'assistant', 'checked', 1002.0, 0, 1, X'02', 2, 'uid-2'),
            ('s1', 'user', 'check', 1001.0, 0, 1, X'03', 3, 'uid-1'),
            ('s1', 'user', 'check again', 1003.0, 0, 1, X'04', 4, 'uid-3'),
            ('s1', 'user', 'edited', 1001.0, 1, 0, X'05', 5, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("1"), Some("5"), Some("2"), Some("4")]);
}

/// Provider tool-call ids repeat: Hermes mints deterministic ids for identical calls and models
/// reuse ids, so it stores per-occurrence uids (session_rules/turns.py:1062-1067). The assistant
/// row carries tool_call_uids, a map whose value is a list read positionally when one row repeats
/// a provider id (turns.py:1179-1190), and each result row carries its tool_call_uid. Each call
/// stays paired with its own result.
#[test]
fn repeated_provider_tool_call_ids_keep_their_result_pairing() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, active, compacted, message_uid, tool_call_uids, tool_call_uid) VALUES
            ('s1', 'user', 'read both files', NULL, NULL, NULL, 1001.0, 1, 0, 'uid-1', NULL, NULL),
            ('s1', 'assistant', NULL, NULL,
             '[{{"id":"c1","type":"function","function":{{"name":"read_file","arguments":"{{\"path\":\"a.txt\"}}"}}}},{{"id":"c1","type":"function","function":{{"name":"read_file","arguments":"{{\"path\":\"b.txt\"}}"}}}}]',
             NULL, 1002.0, 1, 0, 'uid-2', '{{"c1":["uid-a","uid-b"]}}', NULL),
            ('s1', 'tool', 'alpha contents', 'c1', NULL, 'read_file', 1003.0, 1, 0, 'uid-3', NULL, 'uid-a'),
            ('s1', 'tool', 'beta contents', 'c1', NULL, 'read_file', 1004.0, 1, 0, 'uid-4', NULL, 'uid-b');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "text:read both files",
            "call:uid-a:read_file",
            "call:uid-b:read_file",
            "result:uid-a:\"alpha contents\":None",
            "result:uid-b:\"beta contents\":None",
        ]
    );
}

/// With the uid columns present but NULL, the provider id is the correlation id, as before.
#[test]
fn tool_call_pairing_falls_back_to_the_provider_id_without_uids() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, active, compacted, message_uid, tool_call_uids, tool_call_uid) VALUES
            ('s1', 'assistant', NULL, NULL,
             '[{{"id":"c1","name":"read_file","args":{{"path":"a.txt"}}}},{{"id":"c1","name":"read_file","args":{{"path":"b.txt"}}}}]',
             NULL, 1002.0, 1, 0, 'uid-2', NULL, NULL),
            ('s1', 'tool', 'alpha contents', 'c1', NULL, 'read_file', 1003.0, 1, 0, 'uid-3', NULL, NULL),
            ('s1', 'tool', 'beta contents', 'c1', NULL, 'read_file', 1004.0, 1, 0, 'uid-4', NULL, NULL);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        blocks(&sessions[0]),
        [
            "call:c1:read_file",
            "call:c1:read_file",
            "result:c1:\"alpha contents\":None",
            "result:c1:\"beta contents\":None",
        ]
    );
}

/// A rewind after a compaction removes every copy (active = 0, compacted = 0). The logical
/// message is gone from the display, so it is taken back, once: one message per logical message,
/// not one per physical copy.
#[test]
fn a_message_whose_newest_copy_is_removed_is_taken_back_once() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'taken back question', 1001.0, 0, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'taken back question', 1002.0, 0, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'live question', 1003.0, 1, 0, X'02', 3, 'uid-2');
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let conversation = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(blocks(conversation), ["text:live question"]);
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(blocks(back), ["text:taken back question"]);
    let back_native_ids: Vec<_> = back.messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(back_native_ids, [Some("2")]);
    assert_eq!(back.session.title.as_deref(), Some("Taken back: taken back question"));
}

/// The original was archived as compacted (still in the display set), then the carrier was
/// rewound. The carrier has other words, so it is a message of its own: the original stays in
/// the conversation (compacted rows are in the display set), and the removed carrier goes to
/// the taken back session. No stored words are lost.
#[test]
fn a_rewound_summary_carrier_goes_to_taken_back_the_original_stays() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'assistant', 'the full original answer', 1001.0, 0, 1, X'01', 1, 'uid-1'),
            ('s1', 'assistant', 'a summary carrier', 1002.0, 0, 0, X'01', 1, 'uid-1'),
            ('s1', 'user', 'live question', 1003.0, 1, 0, X'02', 3, 'uid-2');
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let conversation = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(
        blocks(conversation),
        ["text:the full original answer", "text:live question"]
    );
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(blocks(back), ["text:a summary carrier"]);
    let back_native_ids: Vec<_> = back.messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(back_native_ids, [Some("2")]);
}

/// Rows with different content are messages of their own, with or without a uid: the display
/// key inputs differ, so they are not copies.
#[test]
fn rows_with_different_content_are_their_own_message() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'taken back question', 1001.0, 0, 0, NULL, NULL, NULL),
            ('s1', 'user', 'live question', 1002.0, 1, 0, NULL, NULL, NULL);
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let conversation = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(blocks(conversation), ["text:live question"]);
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(blocks(back), ["text:taken back question"]);
}

/// Rows without a message_uid are found as copies by their display key inputs (role, content,
/// timestamp, tool_call_id, tool_calls, tool_name), as upstream `_display_dedupe_key` computes
/// them (_store/messages.py:1052-1069): a removed copy with a live copy is not taken back.
/// Compaction copies share the same timestamp (the protected tail is copied into each
/// generation: same role/content/timestamp, different active/id).
#[test]
fn display_key_groups_copies_when_the_uid_is_absent() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'same words', 1001.0, 0, 0, X'01', 1, NULL),
            ('s1', 'user', 'same words', 1001.0, 1, 0, X'01', 1, NULL),
            ('s1', 'user', 'other words', 1003.0, 1, 0, X'02', 3, NULL);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("2"), Some("3")]);
    assert_eq!(blocks(&sessions[0]), ["text:same words", "text:other words"]);
}

/// Legacy rows with a NULL uid and no stored identity are found as copies by their display key
/// inputs alone: same role, content and timestamp means copies of one logical message, shown
/// once, the live row first. This is the normal state of a database Hermes has not backfilled
/// yet (_schema.py:1321-1350).
#[test]
fn null_uid_pair_with_equal_display_key_inputs_is_one_logical_message() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'legacy question', 1001.0, 0, 0, NULL, NULL, NULL),
            ('s1', 'user', 'legacy question', 1001.0, 1, 0, NULL, NULL, NULL),
            ('s1', 'user', 'live question', 1002.0, 1, 0, NULL, NULL, NULL);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("2"), Some("3")]);
    assert_eq!(blocks(&sessions[0]), ["text:legacy question", "text:live question"]);
}

/// The uid backfill mints a random uid per row (_schema.py:1342-1344), so exact pre-uid copies
/// can end up with different uids. They are still found as copies by their display key inputs:
/// same role, content and timestamp, shown once, the live row first.
#[test]
fn copies_with_different_backfilled_uids_are_found_by_their_display_key() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'backfilled question', 1001.0, 0, 0, NULL, NULL, 'uid-a'),
            ('s1', 'user', 'backfilled question', 1001.0, 1, 0, NULL, NULL, 'uid-b'),
            ('s1', 'user', 'live question', 1002.0, 1, 0, NULL, NULL, 'uid-c');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("2"), Some("3")]);
    assert_eq!(blocks(&sessions[0]), ["text:backfilled question", "text:live question"]);
}

/// Hermes shortens the arguments of old calls in the copy it makes. The archive keeps the full call.
#[test]
fn a_copy_with_shortened_arguments_does_not_replace_the_call() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_calls, timestamp, active, compacted, message_uid) VALUES
            ('s1', 'assistant', '', '[{{"id":"c1","type":"function","function":{{"name":"write","arguments":"{{\"text\":\"the whole letter\"}}"}}}}]', 1001.0, 0, 1, 'uid-1'),
            ('s1', 'assistant', '', '[{{"id":"c1","type":"function","function":{{"name":"write","arguments":"{{\"text\":\"the...\"}}"}}}}]', 1001.0, 1, 0, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(blocks(&sessions[0]), ["call:c1:write"]);
    let ContentBlock::ToolCall { input, .. } = &sessions[0].messages[0].blocks[0] else { panic!("a tool call") };
    assert_eq!(input["text"], "the whole letter");
}

/// Hermes writes the short form of an old tool result over the live row and puts the full one in an
/// archived copy behind it (prune_rewrite.py, rewrite_pruned_rows). It is one answer, with all its words.
#[test]
fn a_shortened_tool_result_is_shown_once_and_in_full() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, active, compacted, display_order, message_uid) VALUES
            ('s1', 'assistant', '', NULL, '[{{"id":"c1","type":"function","function":{{"name":"write","arguments":"{{\"text\":\"the...\"}}"}}}}]', NULL, 1001.0, 1, 0, 1, 'uid-1'),
            ('s1', 'tool', '[cleared]', 'c1', NULL, 'write', 1002.0, 1, 0, 2, 'uid-2'),
            ('s1', 'user', 'thanks', NULL, NULL, NULL, 1003.0, 1, 0, 3, 'uid-3'),
            ('s1', 'tool', 'line one, line two', 'c1', NULL, 'write', 1002.0, 0, 1, 2, 'uid-2'),
            ('s1', 'assistant', '', NULL, '[{{"id":"c1","type":"function","function":{{"name":"write","arguments":"{{\"text\":\"the whole letter\"}}"}}}}]', NULL, 1001.0, 0, 1, 1, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(blocks(&sessions[0]), ["call:c1:write", "result:c1:\"line one, line two\":None", "text:thanks"]);
    let ContentBlock::ToolCall { input, .. } = &sessions[0].messages[0].blocks[0] else { panic!("a tool call") };
    assert_eq!(input["text"], "the whole letter");
}

/// Hermes shows every live row, also when several have one message_uid (uid_projection.py, choose).
#[test]
fn live_rows_with_one_uid_all_stay() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, message_uid) VALUES
            ('s1', 'user', 'again', 1001.0, 0, 1, 'uid-1'),
            ('s1', 'user', 'again', 1001.0, 1, 0, 'uid-1'),
            ('s1', 'user', 'again', 1002.0, 1, 0, 'uid-1'),
            ('s1', 'user', 'something else', 1003.0, 1, 0, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(blocks(&sessions[0]), ["text:again", "text:again", "text:something else"]);
}

/// Different ids are different messages, also with the same words at the same time.
#[test]
fn equal_words_at_one_time_with_two_ids_stay_two_messages() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, message_uid) VALUES
            ('s1', 'assistant', 'tick', 1001.0, 1, 0, 'uid-a'),
            ('s1', 'assistant', 'tick', 1001.0, 1, 0, 'uid-b'),
            ('s1', 'assistant', 'tock', 1002.0, 0, 1, 'uid-c'),
            ('s1', 'assistant', 'tock', 1002.0, 1, 0, 'uid-d');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(blocks(&sessions[0]), ["text:tick", "text:tick", "text:tock", "text:tock"]);
}

/// Several live rows with one id each stay where they were written, with a shared display_order too
/// (uid_projection.py, slot, and _store/messages.py, _dedupe_display_generations).
#[test]
fn live_rows_with_one_uid_keep_their_own_places() {
    for orders in [[2, 2, 3, 4], [9, 9, 3, 9], [1, 1, 3, 1]] {
        let [archived, first, between, second] = orders;
        let sessions = read(&format!(
            r#"{SCHEMA_UID}
            INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
            INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_order, message_uid) VALUES
                ('s1', 'user', 'again', 1001.0, 0, 1, {archived}, 'uid-1'),
                ('s1', 'user', 'again', 1001.0, 1, 0, {first}, 'uid-1'),
                ('s1', 'user', 'between', 1002.0, 1, 0, {between}, 'uid-2'),
                ('s1', 'user', 'again, once more', 1003.0, 1, 0, {second}, 'uid-1');
            "#
        ));
        assert_eq!(sessions.len(), 1);
        assert_eq!(blocks(&sessions[0]), ["text:again", "text:between", "text:again, once more"]);
    }
}

/// Hermes links an archived row forward to its exact copy (uid_carry.py): one message, at the place of
/// the archived row, also when both rows got ids of their own later or the copy is live twice.
#[test]
fn an_archived_row_that_points_to_its_copy_is_the_same_message() {
    for (second_live, expected, ids) in [
        ("", vec!["text:asked", "text:answer"], vec!["3", "2"]),
        (", ('s1', 'user', 'asked', 1004.0, 1, 0, 3, 'uid-copy')", vec!["text:asked", "text:answer", "text:asked"], vec!["3", "2", "4"]),
    ] {
        let sessions = read(&format!(
            r#"{SCHEMA_UID}
            INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
            INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_order, message_uid) VALUES
                ('s1', 'user', 'asked', 1001.0, 0, 1, 3, 'uid-first'),
                ('s1', 'assistant', 'answer', 1002.0, 1, 0, 2, 'uid-answer'),
                ('s1', 'user', 'asked', 1003.0, 1, 0, 3, 'uid-copy'){second_live};
            "#
        ));
        assert_eq!(sessions.len(), 1);
        assert_eq!(blocks(&sessions[0]), expected);
        let native: Vec<_> = sessions[0].messages.iter().filter_map(|m| m.native_id.clone()).collect();
        assert_eq!(native, ids);
    }
}

/// A forward link to a row with other words is not believed: both stay.
#[test]
fn a_link_to_other_words_folds_nothing() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_order, message_uid) VALUES
            ('s1', 'user', 'asked', 1001.0, 0, 1, 2, 'uid-first'),
            ('s1', 'user', 'something else', 1002.0, 1, 0, 2, 'uid-copy');
        "#
    ));
    assert_eq!(blocks(&sessions[0]), ["text:asked", "text:something else"]);
}

/// A summary written into a copy of a message with tool calls does not replace that message.
#[test]
fn a_summary_in_a_copy_of_a_tool_call_keeps_both() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, tool_calls, timestamp, active, compacted, message_uid) VALUES
            ('s1', 'assistant', 'I look first', '[{{"id":"c1","type":"function","function":{{"name":"read","arguments":"{{}}"}}}}]', 1001.0, 0, 1, 'uid-1'),
            ('s1', 'assistant', 'Summary of before', '[{{"id":"c1","type":"function","function":{{"name":"read","arguments":"{{}}"}}}}]', 1001.0, 1, 0, 'uid-1');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let blocks = blocks(&sessions[0]);
    assert!(blocks.contains(&"text:I look first".to_string()) && blocks.contains(&"text:Summary of before".to_string()));
}

/// A layout without the time of a message cannot tell a copy from the same words said twice.
#[test]
fn equal_texts_without_a_time_stay_two_messages() {
    let sessions = read(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, started_at REAL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT);
         INSERT INTO sessions VALUES ('s1', 1000.0);
         INSERT INTO messages (session_id, role, content) VALUES ('s1', 'user', 'yes'), ('s1', 'assistant', 'done'), ('s1', 'user', 'yes');",
    );
    assert_eq!(blocks(&sessions[0]), ["text:yes", "text:done", "text:yes"]);
}

/// Identical texts the user sent twice on purpose at different times are two messages, not
/// copies: the display key includes the timestamp, so different times mean different keys.
#[test]
fn identical_texts_at_different_times_stay_two_messages() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'hello again', 1001.0, 1, 0, NULL, NULL, 'uid-a'),
            ('s1', 'user', 'hello again', 1002.0, 1, 0, NULL, NULL, 'uid-b');
        "#
    ));
    assert_eq!(sessions.len(), 1);
    let native_ids: Vec<_> = sessions[0].messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(native_ids, [Some("1"), Some("2")]);
    assert_eq!(blocks(&sessions[0]), ["text:hello again", "text:hello again"]);
}

/// Undo after a NULL-uid copy pair: both copies are rewound (active = 0, compacted = 0). The
/// logical message is gone from the display, so it is taken back once, not once per physical
/// copy.
#[test]
fn undo_after_a_null_uid_copy_pair_is_taken_back_once() {
    let sessions = read(&format!(
        r#"{SCHEMA_UID}
        INSERT INTO sessions VALUES ('s1', 1000.0, 2000.0, 'model-x', '/work', 'Fix', 100, 50, 'completed');
        INSERT INTO messages (session_id, role, content, timestamp, active, compacted, display_identity, display_order, message_uid) VALUES
            ('s1', 'user', 'undo this', 1001.0, 0, 0, NULL, NULL, NULL),
            ('s1', 'user', 'undo this', 1001.0, 0, 0, NULL, NULL, NULL),
            ('s1', 'user', 'live question', 1002.0, 1, 0, NULL, NULL, NULL);
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let conversation = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(blocks(conversation), ["text:live question"]);
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    assert_eq!(blocks(back), ["text:undo this"]);
    let back_native_ids: Vec<_> = back.messages.iter().map(|m| m.native_id.as_deref()).collect();
    assert_eq!(back_native_ids, [Some("2")]);
}
