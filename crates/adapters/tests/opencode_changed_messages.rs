//! Messages that OpenCode 2 changed after it copied them from the tables of version 1.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};

fn read(sql: &str) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("opencode").unwrap(), home.path())
        .unwrap()
}

fn visible_text(session: &NormalizedSession) -> Vec<&str> {
    session
        .messages
        .iter()
        .flat_map(|m| {
            m.blocks.iter().filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
        })
        .collect()
}

/// Version 2 can change a row that migration copied. The frozen version 1 table keeps the old text,
/// but the live version 2 row is the one OpenCode shows and continues from.
#[test]
fn an_edit_in_opencode_2_is_not_hidden_by_the_frozen_version_1_row() {
    let sessions = read(
        r#"
        CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_1', '/work/app', 'Old', 1798124400000, 1798124400000);
        INSERT INTO message VALUES ('msg_1', 'ses_1', 1798124401000, 1798124401000, '{"role":"user"}'),
            ('msg_2', 'ses_1', 1798124402000, 1798124402000, '{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_1', 1, 1, '{"type":"text","text":"before the edit"}'),
            ('prt_2', 'msg_2', 'ses_1', 2, 2, '{"type":"text","text":"answer"}');
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session_v2 VALUES ('ses_1', '/work/app', 'New', 1798124400000, 1798124405000);
        INSERT INTO session_message VALUES
            ('msg_1', 'ses_1', 'user', 0, 1798124401000, 1798124404500, '{"text":"after the edit"}'),
            ('msg_2', 'ses_1', 'assistant', 1, 1798124402000, 1798124402000, '{"content":[{"type":"text","text":"answer"}]}'),
            ('msg_3', 'ses_1', 'user', 2, 1798124405000, 1798124405000, '{"text":"next prompt"}');
    "#,
    );
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        visible_text(&sessions[0]),
        ["after the edit", "answer", "next prompt"]
    );
}
