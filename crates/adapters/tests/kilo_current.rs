//! Invented rows following Kilo v7.11.3, packages/core/src/session/{sql,projector}.ts.
//! Only columns read here and required writer data are included.
use orrery_adapters::{get_builtin_adapter, AdapterEngine, ContentBlock, ReadStatus};
use rusqlite::Connection;
use std::path::Path;

fn database(root: &Path) -> Connection {
    let db = Connection::open(root.join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_a','global',NULL,'blue','/work','Sky','7.11.3',
            '{"id":"test","providerID":"lab"}',1796126400000,1796126403000,1796126404000,121,7);
        INSERT INTO message VALUES ('msg_a','ses_a',1796126400000,1796126400000,
            '{"role":"user","time":{"created":1796126400000},"agent":"code","model":{"id":"test","providerID":"lab"}}');
        INSERT INTO part VALUES ('prt_a','msg_a','ses_a',1796126400000,1796126400000,'{"type":"text","text":"Read blue"}');
        INSERT INTO message VALUES ('msg_b','ses_a',1796126401000,1796126401000,
            '{"role":"assistant","parentID":"msg_a","agent":"code","modelID":"test","providerID":"lab","time":{"created":1796126401000}}');
        INSERT INTO part VALUES ('prt_b','msg_b','ses_a',1796126401000,1796126401000,
            '{"type":"tool","tool":"read","callID":"call_a","state":{"status":"completed","input":{"filePath":"/work/blue"},"output":"Sky","title":"blue","metadata":{},"time":{"start":1796126401000,"end":1796126402000}}}');
        INSERT INTO session VALUES ('ses_b','global','ses_a','child','/work','Child','7.11.3',NULL,
            1796126400000,1796126403000,NULL,12,3);
        INSERT INTO session_message VALUES ('msg_d','ses_b','assistant',2,1796126401000,1796126401000,
            '{"agent":"code","model":{"id":"test","providerID":"lab"},"time":{"created":1796126401000},"content":[{"type":"text","id":"txt_a","text":"Blue"}]}');
        INSERT INTO session_message VALUES ('msg_c','ses_b','user',1,1796126400000,1796126400000,
            '{"time":{"created":1796126400000},"text":"Which color?","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('msg_e','ses_b','compaction',3,1796126402000,1796126402000,
            '{"time":{"created":1796126402000},"reason":"manual","summary":"Found blue","recent":""}');
    "#).unwrap();
    db
}

#[test]
fn current_kilo_reads_both_session_formats_and_keeps_tasks() {
    let root = tempfile::tempdir().unwrap();
    let db = database(root.path());
    db.execute_batch(r#"
        INSERT INTO session_message VALUES ('msg_a','ses_a','user',1,1796126400000,1796126400000,
            '{"time":{"created":1796126400000},"text":"Read blue","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('msg_stale','ses_a','user',NULL,1796126400000,1796126400000,
            '{"time":{"created":1796126400000},"text":"stale","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('msg_f','ses_b','shell',4,1796126403000,1796126403000,
            '{"time":{"created":1796126403000,"completed":1796126404000},"callID":"sh_a","command":"pwd","output":"/work"}');
    "#).unwrap();
    drop(db);
    let task = root.path().join("tasks/old");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("api_conversation_history.json"), r#"[{"role":"user","content":"Old task"}]"#).unwrap();
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    assert_eq!(all.len(), 3);
    let find = |id: &str| all.iter().find(|n| n.session.native_id.as_deref() == Some(id)).unwrap();
    assert_eq!(find("old").messages.len(), 1);
    let parent = find("ses_a");
    assert_eq!(parent.session.model.as_deref(), Some("test"));
    assert_eq!(parent.session.usage.input_tokens, Some(121));
    assert_eq!(parent.session.usage.output_tokens, Some(7));
    assert_eq!(parent.messages.len(), 2);
    assert!(matches!(&parent.messages[1].blocks[..], [ContentBlock::ToolCall { call_id, .. }, ContentBlock::ToolResult { output, .. }] if call_id == "call_a" && output == "Sky"));
    let child = find("ses_b");
    assert_eq!(child.session.parent_id.as_ref(), Some(&parent.session.id));
    assert_eq!(child.messages.len(), 4);
    assert!(matches!(&child.messages[3].blocks[1], ContentBlock::ToolResult { output, .. } if output == "/work"));
    assert_eq!(child.messages[0].role, "user");
    assert_eq!(child.messages[1].role, "assistant");
    assert!(matches!(&child.messages[2].blocks[0], ContentBlock::Text { text } if text == "Found blue"));
}

#[test]
fn current_kilo_damaged_database_is_reported() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("kilo.db"), b"damaged").unwrap();
    let batches = AdapterEngine::fixture_batches(&get_builtin_adapter("kilo-code").unwrap(), root.path()).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].read_status, ReadStatus::Failed);
}

#[test]
fn broken_kilo_part_cannot_replace_a_complete_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let db = database(root.path());
    db.execute("UPDATE part SET data = '{' WHERE id = 'prt_b'", []).unwrap();
    drop(db);
    let batches = AdapterEngine::fixture_batches(&get_builtin_adapter("kilo-code").unwrap(), root.path()).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].read_status, ReadStatus::Failed);
    assert!(batches[0].sessions.is_empty());
}

/// SWE review fixture: interleaved durable rows (compaction, shell) keep their
/// causal place in the merged transcript instead of landing behind it.
#[test]
fn interleaved_projection_rows_keep_causal_order() {
    let root = tempfile::tempdir().unwrap();
    let db = database(root.path());
    // Session ses_a has V1 messages msg_a/msg_b and V2 rows at seq 1,2,5,6
    // matching them, plus a compaction at seq 3 and a shell at seq 4 that
    // exist only in session_message.
    db.execute_batch(r#"
        INSERT INTO session_message VALUES ('msg_a','ses_a','user',1,1796126400000,1796126400000,
            '{"time":{"created":1796126400000},"text":"First","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('msg_b','ses_a','assistant',2,1796126401000,1796126401000,
            '{"time":{"created":1796126401000},"content":[{"type":"text","text":"Second"}]}');
        INSERT INTO session_message VALUES ('msg_compact','ses_a','compaction',3,1796126402000,1796126402000,
            '{"time":{"created":1796126402000},"reason":"manual","summary":"Summary so far"}');
        INSERT INTO session_message VALUES ('msg_shell','ses_a','shell',4,1796126403000,1796126403000,
            '{"time":{"created":1796126403000,"completed":1796126404000},"callID":"sh_1","command":"pwd","output":"/work"}');
        INSERT INTO session_message VALUES ('msg_c','ses_a','user',5,1796126405000,1796126405000,
            '{"time":{"created":1796126405000},"text":"Third","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('msg_d','ses_a','assistant',6,1796126406000,1796126406000,
            '{"time":{"created":1796126406000},"content":[{"type":"text","text":"Fourth"}]}');
    "#).unwrap();
    // V1 counterparts for msg_a and msg_b (same IDs, so the merge matches them).
    db.execute_batch(r#"
        INSERT INTO message VALUES ('msg_c','ses_a',1796126405000,1796126405000,'{"role":"user"}');
        INSERT INTO part VALUES ('prt_c','msg_c','ses_a',1796126405000,1796126405000,'{"type":"text","text":"Third"}');
        INSERT INTO message VALUES ('msg_d','ses_a',1796126406000,1796126406000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_d','msg_d','ses_a',1796126406000,1796126406000,'{"type":"text","text":"Fourth"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_a")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    // Causal order: First, Second, Summary so far, Third, Fourth.
    // The shell row produces a ToolCall/ToolResult, not a Text block.
    assert!(texts.contains(&"First"), "First missing: {:?}", texts);
    assert!(texts.contains(&"Second"), "Second missing: {:?}", texts);
    assert!(texts.contains(&"Summary so far"), "Summary missing: {:?}", texts);
    assert!(texts.contains(&"Third"), "Third missing: {:?}", texts);
    assert!(texts.contains(&"Fourth"), "Fourth missing: {:?}", texts);
    // The summary must come before Third, not after Fourth.
    let summary_pos = texts.iter().position(|t| *t == "Summary so far").unwrap();
    let third_pos = texts.iter().position(|t| *t == "Third").unwrap();
    let fourth_pos = texts.iter().position(|t| *t == "Fourth").unwrap();
    assert!(summary_pos < third_pos, "Summary at {} should be before Third at {}", summary_pos, third_pos);
    assert!(third_pos < fourth_pos, "Third at {} should be before Fourth at {}", third_pos, fourth_pos);
    // The shell tool call must also appear before Third.
    let shell_pos = ses.messages.iter().position(|m| {
        m.blocks.iter().any(|b| matches!(b, ContentBlock::ToolCall { name, .. } if name == "shell"))
    });
    assert!(shell_pos.is_some(), "shell tool call missing");
    let shell_msg_pos = shell_pos.unwrap();
    let third_msg_pos = ses.messages.iter().position(|m| {
        m.blocks.iter().any(|b| matches!(b, ContentBlock::Text { text } if text == "Third"))
    }).unwrap();
    assert!(shell_msg_pos < third_msg_pos, "shell at msg {} should be before Third at msg {}", shell_msg_pos, third_msg_pos);
}
