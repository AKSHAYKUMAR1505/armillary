//! Goose and OpenCode databases with the tables and values these agents write themselves.
//!
//! Evidence, read 2026-12-24:
//! - block/goose, crates/goose/src/session/session_manager.rs (`create_schema`, and the INSERT into messages) and
//!   crates/oi-kit-provider-types/src/conversation/message.rs (`MessageContentBlock`), tool_result_serde.rs.
//! - anomalyco/opencode v2.6.7, packages/core/src/session/sql.ts, packages/schema/src/session-message.ts, and
//!   packages/schema/src/v1/session.ts (`ToolPart`) for the databases of version 1.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};
use serde_json::{json, Value};

fn read(agent: &str, file: &str, sql: &str) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter(agent).unwrap(), home.path()).unwrap()
}

/// Role, time and blocks of each message, a block as "text", (name, input) or (call, output, is_error).
fn transcript(session: &NormalizedSession) -> Vec<(String, Option<i64>, Value)> {
    session
        .messages
        .iter()
        .map(|m| {
            let blocks = m.blocks.iter().map(|b| match b {
                ContentBlock::Text { text } => json!(text),
                ContentBlock::ToolCall { call_id, name, input, .. } => json!([call_id, name, input]),
                ContentBlock::ToolResult { call_id, output, is_error } => json!([call_id, output, is_error]),
                ContentBlock::Attachment { reference, .. } => json!({"file": reference}),
                ContentBlock::Error { message, code } => json!({"error": message, "code": code}),
                other => panic!("unexpected {other:?}"),
            });
            (m.role.clone(), m.at, blocks.collect())
        })
        .collect()
}

/// 2026-12-24T15:00:00Z
const START: i64 = 1_798_124_400_000;

#[test]
fn goose_messages_have_their_times_and_tools() {
    let sessions = read("goose", "sessions/sessions.sqlite", r#"
        CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', description TEXT NOT NULL DEFAULT '',
            user_set_name BOOLEAN DEFAULT FALSE, session_type TEXT NOT NULL DEFAULT 'user', working_dir TEXT NOT NULL,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            accumulated_input_tokens INTEGER, accumulated_output_tokens INTEGER, model_config_json TEXT);
        CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT, session_id TEXT NOT NULL,
            role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
            timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, tokens INTEGER, metadata_json TEXT);
        INSERT INTO sessions VALUES ('20261224_1', 'Fix login', '', 0, 'user', '/work/app', '2026-12-24 15:00:00',
            '2026-12-24 15:01:00', 100, 20, '{"model_name":"gpt-5"}');
        INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) VALUES
            ('m1', '20261224_1', 'user', '[{"type":"text","text":"fix the login"}]', 1798124401),
            ('m2', '20261224_1', 'assistant', '[{"type":"thinking","thinking":"hm","signature":""},{"type":"toolRequest","id":"t1","toolCall":{"status":"success","value":{"name":"developer__shell","arguments":{"command":"ls"}}}},{"type":"toolRequest","id":"t2","toolCall":{"status":"success","value":{"name":"developer__shell","arguments":{"command":"no"}}}}]', 1798124402),
            ('m3', '20261224_1', 'user', '[{"type":"toolResponse","id":"t1","toolResult":{"status":"success","value":{"content":[{"type":"text","text":"src"}],"isError":false}}},{"type":"toolResponse","id":"t2","toolResult":{"status":"error","error":"-32603: not found"}}]', 1798124403),
            ('m4', '20261224_1', 'assistant', '[{"type":"text","text":"Done."}]', 1798124404);
    "#);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session.started_at, Some(START), "SQLite's CURRENT_TIMESTAMP is UTC");
    assert_eq!(sessions[0].session.model.as_deref(), Some("gpt-5"));
    let at = |seconds: i64| Some(START + seconds * 1000);
    assert_eq!(transcript(&sessions[0]), [
        ("user".into(), at(1), json!(["fix the login"])),
        ("assistant".into(), at(2), json!([["t1", "developer__shell", {"command": "ls"}], ["t2", "developer__shell", {"command": "no"}]])),
        ("user".into(), at(3), json!([["t1", [{"type": "text", "text": "src"}], false], ["t2", "-32603: not found", true]])),
        ("assistant".into(), at(4), json!(["Done."])),
    ]);
}

/// Goose v1.64.0: who started a session decides its type (session_type_from_meta in acp/server/new_session.rs,
/// gateway/handler.rs, scheduler/full.rs, commands/term.rs), and a message can hold more than text and tools.
#[test]
fn goose_chats_from_every_place_are_read_with_their_files_and_errors() {
    let mut sessions = read("goose", "sessions/sessions.sqlite", r#"
        CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', user_set_name BOOLEAN DEFAULT FALSE,
            session_type TEXT NOT NULL DEFAULT 'user', working_dir TEXT NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT, session_id TEXT NOT NULL,
            role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL, metadata_json TEXT);
        INSERT INTO sessions (id, session_type, working_dir) VALUES ('1', 'user', '/w'), ('2', 'acp', '/w'), ('3', 'scheduled', '/w'),
            ('4', 'terminal', '/w'), ('5', 'gateway', '/w'), ('6', 'sub_agent', '/w'), ('7', 'hidden', '/w');
        INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) VALUES
            ('m1', '2', 'user', '[{"type":"image","data":"aGVsbG8=","mimeType":"image/png"}]', 1798124401),
            ('m2', '2', 'user', '[{"type":"text","text":"Sum it up"},{"type":"document","data":"cGRmLWJ5dGVz","mimeType":"application/pdf","name":"q3-report.pdf"}]', 1798124402),
            ('m3', '2', 'assistant', '[{"type":"error","kind":"contextLengthExceeded","message":"The chat is too long."}]', 1798124403);
    "#);
    sessions.sort_by(|a, b| a.session.native_id.cmp(&b.session.native_id));
    assert_eq!(sessions.iter().map(|s| s.session.native_id.as_deref().unwrap()).collect::<Vec<_>>(), ["1", "2", "3", "4", "5"]);
    let at = |seconds: i64| Some(START + seconds * 1000);
    assert_eq!(transcript(&sessions[1]), [
        ("user".into(), at(1), json!([{"file": "inline image"}])),
        ("user".into(), at(2), json!(["Sum it up", {"file": "q3-report.pdf"}])),
        ("assistant".into(), at(3), json!([{"error": "The chat is too long.", "code": "contextLengthExceeded"}])),
    ]);
}

/// Goose writes messages by "user" that the person neither typed nor sees: the time and folder of each turn
/// (`turn_context_event` in agents/moim.rs, since v1.46.0) and the summary of a long chat (context_mgmt/mod.rs).
#[test]
fn goose_notes_to_the_model_are_not_the_persons_words() {
    let sessions = read("goose", "sessions/sessions.sqlite", r#"
        CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', session_type TEXT NOT NULL DEFAULT 'user',
            working_dir TEXT NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
        CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT, session_id TEXT NOT NULL,
            role TEXT NOT NULL, content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL, metadata_json TEXT);
        INSERT INTO sessions (id, working_dir) VALUES ('1', '/w');
        INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp, metadata_json) VALUES
            ('m1', '1', 'user', '[{"type":"text","text":"fix the login"}]', 1798124401, '{"userVisible":true,"agentVisible":true}'),
            ('m2', '1', 'user', '[{"type":"text","text":"<turn-context>\n<current-time>2026-12-24 15:00:00 +00:00</current-time>\n</turn-context>"}]', 1798124401, '{"userVisible":false,"agentVisible":true,"turnContext":true}'),
            ('m3', '1', 'assistant', '[{"type":"text","text":"Done."}]', 1798124402, '{"userVisible":true,"agentVisible":true}'),
            ('m4', '1', 'user', '[{"type":"text","text":"thanks"}]', 1798124403, NULL);
    "#);
    assert_eq!(sessions[0].messages.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["user", "system", "assistant", "user"]);
    assert_eq!(sessions[0].session.turns, 2);
}

const OPENCODE_1: &str = r#"
    CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT, title TEXT,
        time_created INTEGER, time_updated INTEGER, tokens_input INTEGER, tokens_output INTEGER);
    CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
    CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
    INSERT INTO session VALUES ('ses_1', 'p', NULL, 'a', '/work/app', 'Old', 1798124400000, 1798124400000, 1, 1);
    INSERT INTO message VALUES ('msg_1', 'ses_1', 1798124401000, 0, '{"role":"user"}'), ('msg_2', 'ses_1', 1798124402000, 0, '{"role":"assistant"}');
    INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_1', 1, 1, '{"type":"text","text":"fix the login"}'),
        ('prt_2', 'msg_2', 'ses_1', 2, 2, '{"type":"tool","callID":"t1","tool":"bash","state":{"status":"completed","input":{"command":"ls"},"output":"src","title":"ls","metadata":{},"time":{"start":1,"end":2}}}'),
        ('prt_3', 'msg_2', 'ses_1', 3, 3, '{"type":"tool","callID":"t2","tool":"bash","state":{"status":"error","input":{"command":"no"},"error":"not found","time":{"start":1,"end":2}}}');
"#;

fn opencode_transcript() -> Vec<(String, Option<i64>, Value)> {
    vec![
        ("user".into(), Some(START + 1000), json!(["fix the login"])),
        ("assistant".into(), Some(START + 2000), json!([
            ["t1", "bash", {"command": "ls"}], ["t1", "src", false],
            ["t2", "bash", {"command": "no"}], ["t2", "not found", true],
        ])),
    ]
}

#[test]
fn opencode_1_tools_have_their_names_inputs_and_results() {
    let sessions = read("opencode", "opencode.db", OPENCODE_1);
    assert_eq!(sessions.len(), 1);
    assert_eq!(transcript(&sessions[0]), opencode_transcript());
}

/// Version 2 has tables of its own. After the update the ones of version 1 stay in the database as they were.
#[test]
fn opencode_2_sessions_are_read_from_the_new_tables() {
    let sessions = read("opencode", "opencode.db", &format!(r#"{OPENCODE_1}
        INSERT INTO session VALUES ('ses_0', 'p', NULL, 'z', '/work/old', 'Not taken over', 1798124300000, 1798124300000, 1, 1);
        INSERT INTO message VALUES ('msg_0', 'ses_0', 1798124301000, 0, '{{"role":"user"}}');
        INSERT INTO part VALUES ('prt_0', 'msg_0', 'ses_0', 1, 1, '{{"type":"text","text":"older"}}');
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT, title TEXT,
            tokens_input INTEGER, tokens_output INTEGER, model TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT, PRIMARY KEY (message_id, ordinal));
        INSERT INTO session_v2 VALUES ('ses_1', 'p', NULL, 'a', '/work/app', 'New', 100, 20, '{{"id":"gpt-5","providerID":"openai"}}', 1798124400000, 1798124400000);
        INSERT INTO session_message VALUES
            ('msg_2', 'ses_1', 'assistant', 3, 1798124402000, 0, '{{"time":{{"created":1798124402000}},"agent":"build","model":{{"id":"gpt-5","providerID":"openai"}},"content":[]}}'),
            ('msg_0a', 'ses_1', 'model-switched', 1, 1798124400000, 0, '{{"time":{{"created":1798124400000}},"model":{{"id":"gpt-5","providerID":"openai"}}}}'),
            ('msg_1', 'ses_1', 'user', 2, 1798124401000, 0, '{{"time":{{"created":1798124401000}},"text":"fix the login"}}'),
            ('msg_3', 'ses_1', 'assistant', 4, 1798124403000, 0, '{{"time":{{"created":1798124403000}},"content":[{{"type":"reasoning","text":"hm"}},{{"type":"text","text":"Done."}}]}}'),
            ('msg_4', 'ses_1', 'idle', 5, 1798124404000, 0, '{{"time":{{"created":1798124404000}},"outcome":"succeeded"}}');
        INSERT INTO session_part VALUES
            ('msg_2', 'ses_1', 1, 'tool', 't2', 0, 0, '{{"type":"tool","id":"t2","name":"bash","state":{{"status":"error","input":{{"command":"no"}},"error":{{"type":"unknown","message":"not found"}}}}}}'),
            ('msg_2', 'ses_1', 0, 'tool', 't1', 0, 0, '{{"type":"tool","id":"t1","name":"bash","state":{{"status":"completed","input":{{"command":"ls"}},"content":[{{"type":"text","text":"src"}}]}}}}');
    "#));
    let session = |id: &str| sessions.iter().find(|s| s.session.native_id.as_deref() == Some(id)).unwrap();
    assert_eq!(sessions.len(), 2, "one that version 2 did not take over is still there");
    assert_eq!(session("ses_0").messages.len(), 1);
    let new = session("ses_1");
    assert_eq!((new.session.title.as_deref(), new.session.model.as_deref()), (Some("New"), Some("gpt-5")));
    assert_eq!(new.session.usage.input_tokens, Some(100));
    let mut expected = opencode_transcript();
    expected.push(("assistant".into(), Some(START + 3000), json!(["Done."])));
    assert_eq!(transcript(new), expected);
}

/// A command run with "!" and a step that failed, as packages/core/src/session/message-updater.ts of v2.7.0 writes them
/// (session.shell.started, session.shell.ended, session.step.failed, and settleAssistant when the person stops it).
#[test]
fn opencode_2_commands_and_failed_answers_are_read() {
    let sessions = read("opencode", "opencode.db", r#"
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT, PRIMARY KEY (message_id, ordinal));
        INSERT INTO session_v2 VALUES ('ses_1', '/work/app', 'New', 1798124400000, 1798124400000);
        INSERT INTO session_message VALUES
            ('msg_1', 'ses_1', 'shell', 0, 1798124401000, 0, '{"metadata":{"background":true},"time":{"created":1798124401000,"completed":1798124401500},"shellID":"sh_1","command":"pwd","status":"exited","exit":0,"output":{"output":"/work/app\n","cursor":10,"size":10,"truncated":false}}'),
            ('msg_2', 'ses_1', 'shell', 1, 1798124402000, 0, '{"metadata":{"background":true},"time":{"created":1798124402000},"shellID":"sh_2","command":"sleep 9","status":"running"}'),
            ('msg_3', 'ses_1', 'user', 2, 1798124403000, 0, '{"time":{"created":1798124403000},"text":"go on"}'),
            ('msg_4', 'ses_1', 'assistant', 3, 1798124404000, 0, '{"time":{"created":1798124404000,"completed":1798124404000},"agent":"build","model":{"id":"gpt-5","providerID":"openai"},"content":[],"finish":"error","error":{"type":"provider.auth","message":"The key is not valid."}}'),
            ('msg_5', 'ses_1', 'assistant', 4, 1798124405000, 0, '{"time":{"created":1798124405000,"completed":1798124405000},"agent":"build","model":{"id":"gpt-5","providerID":"openai"},"content":[],"finish":"error","error":{"type":"aborted","message":"Step interrupted"}}');
        INSERT INTO session_part VALUES ('msg_5', 'ses_1', 0, 'text', NULL, 0, 0, '{"type":"text","text":"Half an ans"}');
    "#);
    let at = |seconds: i64| Some(START + seconds * 1000);
    assert_eq!(transcript(&sessions[0]), [
        ("assistant".into(), at(1), json!([["sh_1", "shell", {"command": "pwd"}], ["sh_1", "/work/app\n", null]])),
        ("assistant".into(), at(2), json!([["sh_2", "shell", {"command": "sleep 9"}]])),
        ("user".into(), at(3), json!(["go on"])),
        ("assistant".into(), at(4), json!([{"error": "The key is not valid.", "code": "provider.auth"}])),
        ("assistant".into(), at(5), json!(["Half an ans"])),
    ]);
    assert_eq!(sessions[0].session.model.as_deref(), Some("gpt-5"), "the person chose none");
}

/// OpenCode 2 copies an old session into its own tables (packages/core/src/database/v1-migration.bun.ts, v2.6.7).
/// A compaction and its summary become one record there, and a tool result that was cleared for the model
/// loses its text. The old tables still have both.
#[test]
fn opencode_2_keeps_what_its_migration_leaves_out() {
    let old = r#"
        CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_1', '/work/app', 'Old', 1798124400000, 1798124400000);
        INSERT INTO message VALUES ('msg_1', 'ses_1', 1798124401000, 0, '{"role":"user"}'),
            ('msg_2', 'ses_1', 1798124402000, 0, '{"role":"assistant","parentID":"msg_1"}'),
            ('msg_3', 'ses_1', 1798124403000, 0, '{"role":"user"}'),
            ('msg_4', 'ses_1', 1798124404000, 0, '{"role":"assistant","parentID":"msg_3","summary":true}');
        INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_1', 1, 1, '{"type":"text","text":"read it"}'),
            ('prt_2', 'msg_2', 'ses_1', 1, 1, '{"type":"tool","callID":"t1","tool":"read","state":{"status":"completed","input":{},"output":"the file","title":"","metadata":{},"time":{"start":1,"end":2,"compacted":3}}}'),
            ('prt_3', 'msg_3', 'ses_1', 1, 1, '{"type":"compaction","auto":true}'),
            ('prt_4', 'msg_4', 'ses_1', 1, 1, '{"type":"text","text":"first summary"}');
    "#;
    let before = read("opencode", "opencode.db", old).remove(0);
    let sessions = read("opencode", "opencode.db", &format!(r#"{old}
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session_v2 VALUES ('ses_1', '/work/app', 'New', 1798124400000, 1798124400000);
        INSERT INTO session_message VALUES
            ('msg_1', 'ses_1', 'user', 0, 1798124401000, 0, '{{"text":"read it"}}'),
            ('msg_2', 'ses_1', 'assistant', 1, 1798124402000, 0, '{{"content":[{{"type":"tool","id":"t1","name":"read","state":{{"status":"completed","input":{{}},"content":[{{"type":"text","text":"[Old tool result content cleared]"}}]}}}}]}}'),
            ('msg_3', 'ses_1', 'compaction', 2, 1798124403000, 0, '{{"status":"completed","reason":"auto","summary":"first summary"}}'),
            ('msg_5', 'ses_1', 'user', 3, 1798124405000, 0, '{{"text":"go on"}}'),
            ('msg_6', 'ses_1', 'compaction', 4, 1798124406000, 0, '{{"status":"completed","reason":"manual","summary":"second summary"}}'),
            ('msg_7', 'ses_1', 'compaction', 5, 1798124407000, 0, '{{"status":"running","reason":"auto","summary":"half a summ"}}');
    "#));
    assert_eq!(sessions.len(), 1);
    let new = &sessions[0];
    let mut expected = transcript(&before);
    assert_eq!(expected.len(), 4);
    expected.push(("user".into(), Some(START + 5000), json!(["go on"])));
    expected.push(("assistant".into(), Some(START + 6000), json!(["second summary"])));
    assert_eq!(transcript(new), expected);
    assert_eq!(new.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
    assert_eq!(new.session.turns, before.session.turns + 1);
    assert_eq!(new.session.title.as_deref(), Some("New"));
}
