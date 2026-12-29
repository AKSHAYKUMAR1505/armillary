//! A restore between the last scan by 0.1.8 and the first scan by the updated reader.
use super::*;

/// Read the actual database for its file identity and checkpoint. Put only what the old reader
/// understood into the archive. Then replace the file, add a message and let the importer take over.
fn restored(agent: &'static str, setup: &str, older: impl FnOnce(&mut Vec<Message>), change: &str, append: &str) {
    let lab = Lab::new(agent);
    let path = lab.db();
    Connection::open(&path).unwrap().execute_batch(setup).unwrap();
    let scratch = Arc::new(Archive::in_memory().unwrap());
    assert_eq!(lab.import_into(&scratch), [""; 0]);
    let mut read = sessions(&scratch);
    if !change.is_empty() {
        assert_eq!(read["two"].1.len(), 1);
    }
    let (chat, rows) = read.get_mut("one").unwrap();
    let mut source = chat.provenance.clone();
    source.adapter_version = if agent == "crush" { OLD_READER } else { "0.2.0-unverified" }.into();
    older(rows);
    chat.turns = rows.iter().filter(|m| m.role == "user").count() as u32;
    let old = read.into_values().map(|(mut session, messages)| {
        session.provenance = source.clone();
        NormalizedSession { session, messages }
    }).collect();
    assert!(lab.store_old(source, old));
    let before = sessions(&lab.archive);

    let copy = path.with_extension("copy");
    fs::copy(&path, &copy).unwrap();
    fs::rename(copy, &path).unwrap();
    if !change.is_empty() {
        Connection::open(&path).unwrap().execute_batch(change).unwrap();
    }
    for word in ["later", "latest"] {
        Connection::open(&path).unwrap().execute(append, [word]).unwrap();
        for _ in 0..2 {
            assert_eq!(lab.import(), [""; 0]);
            lab.holds_all_of_the_file(&before, word);
            assert_eq!(lab.archive.search(word, &Default::default()).unwrap().len(), 1);
        }
    }
}

/// An unrecognized block left an empty text in Goose and Crush.
fn empty(rows: &mut Vec<Message>) {
    assert!(matches!(rows[1].blocks.as_slice(), [ContentBlock::Attachment { .. } | ContentBlock::Error { .. }]));
    rows[1].blocks = vec![ContentBlock::Text { text: String::new() }];
}

fn goose(role: &str, content: &str, hidden: bool) {
    let setup = r#"
        CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT, working_dir TEXT);
        CREATE TABLE messages (id INTEGER PRIMARY KEY, message_id TEXT, session_id TEXT, role TEXT,
            content_json TEXT, created_timestamp INTEGER, metadata_json TEXT);
        INSERT INTO sessions VALUES ('one','Chat','/w');
        INSERT INTO messages VALUES (1,'m1','one','user','[{"type":"text","text":"hello"}]',1798124400,NULL);
        INSERT INTO messages VALUES (2,'m2','one','ROLE','CONTENT',1798124401,'{"userVisible":VISIBLE}');
    "#.replace("ROLE", role).replace("CONTENT", content).replace("VISIBLE", &(!hidden).to_string());
    let other = r#"
        INSERT INTO sessions VALUES ('two','Old','/w');
        INSERT INTO messages VALUES (3,'old','two','user','[{"type":"text","text":"earlier"}]',1798124402,NULL);
    "#;
    restored("goose", &(setup + if hidden { other } else { "" }), |rows| {
        if hidden {
            assert_eq!(rows[1].role, "system");
            rows[1].role = "user".into();
        } else {
            empty(rows);
        }
    }, if hidden { "DELETE FROM messages WHERE session_id='two'; DELETE FROM sessions WHERE id='two';" } else { "" },
    "INSERT INTO messages VALUES (NULL,?1,'one','user',json_array(json_object('type','text','text',?1)),1798124500,NULL)");
}

#[test]
fn goose_picture() {
    goose("user", r#"[{"type":"image","data":"aGVsbG8=","mimeType":"image/png"}]"#, false);
}

#[test]
fn goose_error() {
    goose("assistant", r#"[{"type":"error","kind":"other","message":"boom"}]"#, false);
}

#[test]
fn goose_hidden_note_and_deleted_chat() {
    goose("user", r#"[{"type":"text","text":"context"}]"#, true);
}

#[test]
fn crush_failed_answer() {
    restored("crush", r#"
        CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, created_at INTEGER, updated_at INTEGER);
        CREATE TABLE messages (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, parts TEXT, created_at INTEGER);
        INSERT INTO sessions VALUES ('one','Chat',1798124400,1798124401);
        INSERT INTO messages VALUES ('m1','one','user','[{"type":"text","data":{"text":"hello"}}]',1798124400);
        INSERT INTO messages VALUES ('m2','one','assistant','[{"type":"finish","data":{"reason":"error","message":"timed out"}}]',1798124401);
    "#, empty, "", "INSERT INTO messages VALUES (?1,'one','user',json_array(json_object('type','text','data',json_object('text',?1))),1798124500)");
}

fn opencode(kind: &str, data: &str) {
    let setup = r#"
        CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session_v2 VALUES ('one','/w','Chat',1798124400000,0), ('two','/w','Old',1798124400000,0);
        INSERT INTO session_message VALUES
            ('m1','one','user',0,1798124400000,0,'{"text":"hello"}'),
            ('m2','one','KIND',1,1798124401000,0,'DATA'),
            ('m3','one','assistant',2,1798124402000,0,'{"content":[{"type":"text","text":"answer"}]}'),
            ('old','two','user',0,1798124400000,0,'{"text":"earlier"}');
    "#.replace("KIND", kind).replace("DATA", data);
    restored("opencode", &setup, |rows| {
        // 0.1.8 skipped this row altogether, so the reply had the previous number.
        assert_eq!(rows.remove(1).native_id.as_deref(), Some("m2"));
        rows[1].seq = 2;
    }, "DELETE FROM session_message WHERE session_id='two'; DELETE FROM session_v2 WHERE id='two';",
    "INSERT INTO session_message SELECT ?1,'one','user',max(seq)+1,1798124500000,0,json_object('text',?1) FROM session_message");
}

#[test]
fn opencode_command_and_deleted_chat() {
    opencode("shell", r#"{"shellID":"sh_1","command":"pwd","status":"exited","output":{"output":"/w"}}"#);
}

#[test]
fn opencode_failed_answer_and_deleted_chat() {
    opencode("assistant", r#"{"content":[],"finish":"error","error":{"type":"provider.auth","message":"bad key"}}"#);
}
