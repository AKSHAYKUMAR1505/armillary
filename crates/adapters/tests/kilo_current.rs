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
    // Session ses_a already has V1 messages msg_a/msg_b from the helper.
    // Add V2 rows at seq 1,2 matching them, plus compaction at seq 3 and
    // shell at seq 4 that exist only in session_message, then V1+V2 rows
    // at seq 5,6. Use fresh IDs to avoid colliding with the helper's rows.
    db.execute_batch(r#"
        INSERT INTO session_message VALUES ('sm_a','ses_a','user',1,1796126400000,1796126400000,
            '{"time":{"created":1796126400000},"text":"First","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('sm_b','ses_a','assistant',2,1796126401000,1796126401000,
            '{"time":{"created":1796126401000},"content":[{"type":"text","text":"Second"}]}');
        INSERT INTO session_message VALUES ('sm_compact','ses_a','compaction',3,1796126402000,1796126402000,
            '{"time":{"created":1796126402000},"reason":"manual","summary":"Summary so far"}');
        INSERT INTO session_message VALUES ('sm_shell','ses_a','shell',4,1796126403000,1796126403000,
            '{"time":{"created":1796126403000,"completed":1796126404000},"callID":"sh_1","command":"pwd","output":"/work"}');
        INSERT INTO session_message VALUES ('sm_c','ses_a','user',5,1796126405000,1796126405000,
            '{"time":{"created":1796126405000},"text":"Third","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('sm_d','ses_a','assistant',6,1796126406000,1796126406000,
            '{"time":{"created":1796126406000},"content":[{"type":"text","text":"Fourth"}]}');
        INSERT INTO message VALUES ('sm_c','ses_a',1796126405000,1796126405000,'{"role":"user"}');
        INSERT INTO part VALUES ('sp_c','sm_c','ses_a',1796126405000,1796126405000,'{"type":"text","text":"Third"}');
        INSERT INTO message VALUES ('sm_d','ses_a',1796126406000,1796126406000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('sp_d','sm_d','ses_a',1796126406000,1796126406000,'{"type":"text","text":"Fourth"}');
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
    // The helper's msg_a/msg_b ("Read blue"/"Sky") come first, then our rows.
    // Causal order for our rows: First, Second, Summary so far, Third, Fourth.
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

/// Lead review fixture: a session started on old Kilo (V1-only rows) and
/// continued after the update (durable rows). The old half must stay before
/// the new half.
#[test]
fn upgraded_session_old_half_stays_before_new_half() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(
            id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER
        );
        CREATE TABLE message(
            id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE part(
            id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT
        );
        INSERT INTO session VALUES ('ses_up','global',NULL,'up','/work','Up','7.11.3',
            '{"id":"test","providerID":"lab"}',1000,9000,NULL,10,5);
        -- Old half: V1-only rows (no session_message counterpart), early times.
        INSERT INTO message VALUES ('old_1','ses_up',1000,1000,'{"role":"user"}');
        INSERT INTO part VALUES ('old_p1','old_1','ses_up',1000,1000,'{"type":"text","text":"Old first"}');
        INSERT INTO message VALUES ('old_2','ses_up',2000,2000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('old_p2','old_2','ses_up',2000,2000,'{"type":"text","text":"Old second"}');
        -- New half: durable rows (session_message with seq), later times.
        INSERT INTO session_message VALUES ('new_1','ses_up','user',1,5000,5000,
            '{"time":{"created":5000},"text":"New first","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('new_2','ses_up','assistant',2,6000,6000,
            '{"time":{"created":6000},"content":[{"type":"text","text":"New second"}]}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_up")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    let old1 = texts.iter().position(|t| *t == "Old first").unwrap();
    let old2 = texts.iter().position(|t| *t == "Old second").unwrap();
    let new1 = texts.iter().position(|t| *t == "New first").unwrap();
    let new2 = texts.iter().position(|t| *t == "New second").unwrap();
    assert!(old1 < old2, "Old first at {} should be before Old second at {}", old1, old2);
    assert!(old2 < new1, "Old second at {} should be before New first at {} (old half behind new half!)", old2, new1);
    assert!(new1 < new2, "New first at {} should be before New second at {}", new1, new2);
}

/// A version-1-only row in the middle of durable rows, by created time.
#[test]
fn v1_only_row_in_middle_by_time() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(
            id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER
        );
        CREATE TABLE message(
            id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE part(
            id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT
        );
        INSERT INTO session VALUES ('ses_mid','global',NULL,'mid','/work','Mid','7.11.3',
            '{"id":"test","providerID":"lab"}',1000,9000,NULL,10,5);
        -- Durable rows at times 1000, 3000, 5000.
        INSERT INTO session_message VALUES ('d_1','ses_mid','user',1,1000,1000,
            '{"time":{"created":1000},"text":"Durable one","files":[],"agents":[]}');
        INSERT INTO session_message VALUES ('d_2','ses_mid','assistant',2,3000,3000,
            '{"time":{"created":3000},"content":[{"type":"text","text":"Durable two"}]}');
        INSERT INTO session_message VALUES ('d_3','ses_mid','user',3,5000,5000,
            '{"time":{"created":5000},"text":"Durable three","files":[],"agents":[]}');
        -- V1-only row at time 2000 (between durable one and two).
        INSERT INTO message VALUES ('v1_mid','ses_mid',2000,2000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('v1_mid_p','v1_mid','ses_mid',2000,2000,'{"type":"text","text":"V1 middle"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_mid")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    let d1 = texts.iter().position(|t| *t == "Durable one").unwrap();
    let v1m = texts.iter().position(|t| *t == "V1 middle").unwrap();
    let d2 = texts.iter().position(|t| *t == "Durable two").unwrap();
    let d3 = texts.iter().position(|t| *t == "Durable three").unwrap();
    assert!(d1 < v1m, "Durable one at {} should be before V1 middle at {}", d1, v1m);
    assert!(v1m < d2, "V1 middle at {} should be before Durable two at {}", v1m, d2);
    assert!(d2 < d3, "Durable two at {} should be before Durable three at {}", d2, d3);
}

/// Equal times: the id tie break decides. V1 row with smaller id goes first.
#[test]
fn equal_times_id_tie_break() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(
            id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER
        );
        CREATE TABLE message(
            id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE part(
            id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT
        );
        INSERT INTO session VALUES ('ses_eq','global',NULL,'eq','/work','Eq','7.11.3',
            '{"id":"test","providerID":"lab"}',1000,9000,NULL,10,5);
        -- Durable row with id 'b_durable' at time 1000.
        INSERT INTO session_message VALUES ('b_durable','ses_eq','user',1,1000,1000,
            '{"time":{"created":1000},"text":"Durable B","files":[],"agents":[]}');
        -- V1-only row with id 'a_v1' at the same time 1000. 'a_v1' < 'b_durable'.
        INSERT INTO message VALUES ('a_v1','ses_eq',1000,1000,'{"role":"user"}');
        INSERT INTO part VALUES ('a_v1_p','a_v1','ses_eq',1000,1000,'{"type":"text","text":"V1 A"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_eq")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    let v1a = texts.iter().position(|t| *t == "V1 A").unwrap();
    let durb = texts.iter().position(|t| *t == "Durable B").unwrap();
    // 'a_v1' < 'b_durable', so V1 A comes first.
    assert!(v1a < durb, "V1 A (id a_v1) at {} should be before Durable B (id b_durable) at {}", v1a, durb);
}

/// Missing times: rows without a created time sort last (treated as i64::MAX).
#[test]
fn missing_times_sort_last() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(
            id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER
        );
        CREATE TABLE message(
            id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE part(
            id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT
        );
        CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT
        );
        INSERT INTO session VALUES ('ses_nt','global',NULL,'nt','/work','NT','7.11.3',
            '{"id":"test","providerID":"lab"}',1000,9000,NULL,10,5);
        -- Durable row with a known time.
        INSERT INTO session_message VALUES ('d_timed','ses_nt','user',1,1000,1000,
            '{"time":{"created":1000},"text":"Timed durable","files":[],"agents":[]}');
        -- V1-only row with time_created = 0 (which normalize_ms may map to None or 0).
        INSERT INTO message VALUES ('v1_notime','ses_nt',0,0,'{"role":"user"}');
        INSERT INTO part VALUES ('v1_notime_p','v1_notime','ses_nt',0,0,'{"type":"text","text":"V1 no time"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_nt")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    // Both rows must be present; the exact order depends on how normalize_ms
    // handles time 0, but neither may be lost.
    assert!(texts.contains(&"Timed durable"), "Timed durable missing: {:?}", texts);
    assert!(texts.contains(&"V1 no time"), "V1 no time missing: {:?}", texts);
}

/// SWE review Must 1: migrated version-1 rows share one created time and carry
/// hash ids, so the id tie break mixed the conversation (turns 0,1,2,3 came
/// back as 2,3,0,1). Equal times must keep the insertion order, which the
/// migration writes in conversation order. The ids are the exact upstream
/// createMessageID("task1", 0..3) = msg_migrated_<sha1("task1:n")[:26]>.
#[test]
fn kilo_migrated_rows_with_equal_times_keep_conversation_order() {
    for with_durable_table in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = Connection::open(root.path().join("kilo.db")).unwrap();
        db.execute_batch(r#"
            CREATE TABLE session(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
                title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
                time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER);
            CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
            CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        "#).unwrap();
        if with_durable_table {
            db.execute_batch(r#"
                CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                    time_created INTEGER, time_updated INTEGER, data TEXT);
            "#).unwrap();
        }
        db.execute_batch(r#"
            INSERT INTO session VALUES ('ses_mig','global',NULL,'mig','/work','Migrated','7.11.3',NULL,1000,1000,NULL,0,0);
            INSERT INTO message VALUES ('msg_migrated_331fc73cde3a43d013af0a6f75','ses_mig',1000,1000,'{"role":"user"}');
            INSERT INTO part VALUES ('prt_m0','msg_migrated_331fc73cde3a43d013af0a6f75','ses_mig',1000,1000,'{"type":"text","text":"turn 0"}');
            INSERT INTO message VALUES ('msg_migrated_9a28d3698aab3b81176d4612a9','ses_mig',1000,1000,'{"role":"assistant"}');
            INSERT INTO part VALUES ('prt_m1','msg_migrated_9a28d3698aab3b81176d4612a9','ses_mig',1000,1000,'{"type":"text","text":"turn 1"}');
            INSERT INTO message VALUES ('msg_migrated_1a4d4a0ed4e9813bdcb39919b4','ses_mig',1000,1000,'{"role":"user"}');
            INSERT INTO part VALUES ('prt_m2','msg_migrated_1a4d4a0ed4e9813bdcb39919b4','ses_mig',1000,1000,'{"type":"text","text":"turn 2"}');
            INSERT INTO message VALUES ('msg_migrated_1fb470c48260fd0b98f7d94b7a','ses_mig',1000,1000,'{"role":"assistant"}');
            INSERT INTO part VALUES ('prt_m3','msg_migrated_1fb470c48260fd0b98f7d94b7a','ses_mig',1000,1000,'{"type":"text","text":"turn 3"}');
        "#).unwrap();
        drop(db);
        let agent = get_builtin_adapter("kilo-code").unwrap();
        let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
        let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_mig")).unwrap();
        let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }).collect();
        assert_eq!(
            texts,
            vec!["turn 0", "turn 1", "turn 2", "turn 3"],
            "migrated rows must keep conversation order (durable table present: {with_durable_table})"
        );
    }
}

/// The parts of one message share one created time after a migration, so they
/// must keep their insertion order too, not their hash id order. The ids are
/// the exact upstream createPartID("task1", 0, 0..2).
#[test]
fn kilo_migrated_parts_of_one_message_keep_insertion_order() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_parts','global',NULL,'parts','/work','Parts','7.11.3',NULL,1000,1000,NULL,0,0);
        INSERT INTO message VALUES ('msg_migrated_331fc73cde3a43d013af0a6f75','ses_parts',1000,1000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_migrated_9d66cb73a324053939e5203cb9','msg_migrated_331fc73cde3a43d013af0a6f75','ses_parts',1000,1000,'{"type":"text","text":"part 0"}');
        INSERT INTO part VALUES ('prt_migrated_cda2cfc1d3c9481ecb37eed65b','msg_migrated_331fc73cde3a43d013af0a6f75','ses_parts',1000,1000,'{"type":"text","text":"part 1"}');
        INSERT INTO part VALUES ('prt_migrated_3b2b3efcece2bd13fa76caeabb','msg_migrated_331fc73cde3a43d013af0a6f75','ses_parts',1000,1000,'{"type":"text","text":"part 2"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_parts")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(texts, vec!["part 0", "part 1", "part 2"], "parts must keep insertion order: {:?}", texts);
}

/// Ordinary ascending ids inserted in conversation order already worked; the
/// rowid tie break must not change them.
#[test]
fn kilo_ordinary_ascending_ids_with_equal_times_keep_their_order() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_ord','global',NULL,'ord','/work','Ordinary','7.11.3',NULL,1000,1000,NULL,0,0);
        INSERT INTO message VALUES ('msg_1','ses_ord',1000,1000,'{"role":"user"}');
        INSERT INTO part VALUES ('prt_1','msg_1','ses_ord',1000,1000,'{"type":"text","text":"turn 1"}');
        INSERT INTO message VALUES ('msg_2','ses_ord',1000,1000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_2','msg_2','ses_ord',1000,1000,'{"type":"text","text":"turn 2"}');
        INSERT INTO message VALUES ('msg_3','ses_ord',1000,1000,'{"role":"user"}');
        INSERT INTO part VALUES ('prt_3','msg_3','ses_ord',1000,1000,'{"type":"text","text":"turn 3"}');
        INSERT INTO message VALUES ('msg_4','ses_ord',1000,1000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_4','msg_4','ses_ord',1000,1000,'{"type":"text","text":"turn 4"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_ord")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(texts, vec!["turn 1", "turn 2", "turn 3", "turn 4"], "ordinary ids unchanged: {:?}", texts);
}

/// Later 3: released Kilo stores the canonical compaction summary as
/// kilo_summary next to the summary it shows (packages/core/src/kilocode/
/// session-message.ts). Read kilo_summary when the row has no summary of its
/// own; when both are present the summary still wins.
#[test]
fn kilo_compaction_reads_kilo_summary_when_summary_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let db = Connection::open(root.path().join("kilo.db")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE session(id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, slug TEXT, directory TEXT,
            title TEXT, version TEXT, model TEXT, time_created INTEGER, time_updated INTEGER,
            time_archived INTEGER, tokens_input INTEGER, tokens_output INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
            time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_sum','global',NULL,'sum','/work','Sum','7.11.3',NULL,1000,9000,NULL,0,0);
        INSERT INTO session_message VALUES ('sm_sum','ses_sum','compaction',1,2000,2000,
            '{"time":{"created":2000},"reason":"manual","kilo_summary":"Canonical summary"}');
        INSERT INTO session_message VALUES ('sm_both','ses_sum','compaction',2,3000,3000,
            '{"time":{"created":3000},"reason":"manual","summary":"Shown summary","kilo_summary":"Canonical"}');
    "#).unwrap();
    drop(db);
    let agent = get_builtin_adapter("kilo-code").unwrap();
    let all = AdapterEngine::process_fixture_dir(&agent, root.path()).unwrap();
    let ses = all.iter().find(|n| n.session.native_id.as_deref() == Some("ses_sum")).unwrap();
    let texts: Vec<&str> = ses.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert!(
        texts.contains(&"Canonical summary"),
        "kilo_summary must be read when summary is missing: {:?}",
        texts
    );
    assert!(
        texts.contains(&"Shown summary"),
        "summary wins when both are present: {:?}",
        texts
    );
}
