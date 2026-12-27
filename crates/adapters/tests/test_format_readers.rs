mod common_readers;
use common_readers::read_json;
use common_readers::read_jsonl;
use common_readers::read_markdown;
use common_readers::read_sqlite;
use orrery_adapters::readers::jsonl::ReaderError;
use rusqlite::Connection;
use std::fs::File;
use std::io::Write;
use tempfile::tempdir;

#[test]
fn test_jsonl_reader_skips_only_a_cut_off_last_line() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("session.jsonl");
    let read = |bytes: &[u8]| {
        File::create(&file_path).unwrap().write_all(bytes).unwrap();
        read_jsonl(&file_path)
    };
    let whole = "{\"type\":\"user\",\"content\":\"hello\"}\n   \n{\"type\":\"assistant\",\"content\":\"world\"}\n";

    // An agent that was killed while it wrote its last line: the lines before it are kept.
    let cut = format!("{whole}{{\"type\":\"assistant\",\"content\":\"caf\u{e9}");
    assert_eq!(read(cut.as_bytes()).unwrap().len(), 2);
    // Also when the cut is in the middle of a letter that takes two bytes.
    assert_eq!(read(&cut.as_bytes()[..cut.len() - 1]).unwrap().len(), 2);
    // A whole last line without a line break counts.
    assert_eq!(read(format!("{whole}{{\"type\":\"user\"}}").as_bytes()).unwrap().len(), 3);

    // Everything else that cannot be read still fails the file.
    let fails = |bytes: &[u8]| assert!(matches!(read(bytes), Err(ReaderError::DamagedLine(_))));
    fails(format!("{whole}{{\"type\":\"cut\n{whole}").as_bytes()); // in the middle
    fails(format!("{whole}{{\"type\":\"cut\n").as_bytes()); // last, but the line was finished
    fails(format!("{whole}not json").as_bytes()); // unfinished, but not the start of a record
    fails(b"{\"type\":\"cut"); // nothing was read at all
    // A last line with bytes that can never be UTF-8 is damaged, not only cut off.
    let damaged = [whole.as_bytes(), b"{\"type\":\"\xffcut"].concat();
    assert!(matches!(read(&damaged), Err(ReaderError::Io(_))));
}

#[test]
fn test_json_reader_normal_and_malformed() {
    let dir = tempdir().unwrap();
    let valid_path = dir.path().join("data.json");
    let broken_path = dir.path().join("broken.json");

    {
        let mut f = File::create(&valid_path).unwrap();
        write!(f, r#"{{"id":"test-1","status":"done"}}"#).unwrap();
    }
    {
        let mut f = File::create(&broken_path).unwrap();
        write!(f, r#"{{"id":"test-1", incomplete"#).unwrap();
    }

    let val = read_json(&valid_path).unwrap();
    assert_eq!(val["id"], "test-1");

    let err = read_json(&broken_path);
    assert!(err.is_err());
    match err {
        Err(ReaderError::Parse(_)) => {}
        _ => panic!("Expected Parse error on broken JSON"),
    }
}

#[test]
fn test_sqlite_reader_readonly_and_query() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("history.sqlite");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, tokens INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, title, tokens) VALUES ('t1', 'First Thread', 150)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, title, tokens) VALUES ('t2', 'Second Thread', 300)",
            [],
        )
        .unwrap();
    }

    let query = "SELECT id, title, tokens FROM threads ORDER BY id ASC";
    let rows = read_sqlite(&db_path, query).unwrap();

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "t1");
    assert_eq!(rows[0]["title"], "First Thread");
    assert_eq!(rows[0]["tokens"], 150);
    assert_eq!(rows[1]["id"], "t2");
}

#[test]
fn test_markdown_reader_sections() {
    let dir = tempdir().unwrap();
    let md_path = dir.path().join("transcript.md");

    {
        let mut f = File::create(&md_path).unwrap();
        writeln!(f, "# Session 101").unwrap();
        writeln!(f, "## User").unwrap();
        writeln!(f, "Please write a test.").unwrap();
        writeln!(f, "## Assistant").unwrap();
        writeln!(f, "Here is your test.").unwrap();
    }

    let val = read_markdown(&md_path).unwrap();
    assert_eq!(val["title"], "Session 101");
    let msgs = val["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["text"], "Please write a test.");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["text"], "Here is your test.");
}

#[test]
fn test_sqlite_readonly_prevents_write() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("readonly.sqlite");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE items (id TEXT PRIMARY KEY)", [])
            .unwrap();
    }

    // Attempting a write statement like INSERT or DROP via read_sqlite should fail
    let write_query = "INSERT INTO items (id) VALUES ('evil')";
    let result = read_sqlite(&db_path, write_query);
    assert!(
        result.is_err(),
        "Write query must fail on read-only sqlite reader"
    );
}

#[test]
fn a_utf8_bom_is_only_an_encoding_marker_at_the_start_of_the_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let line = "{\"text\":\"a\u{feff}b\"}";
    std::fs::write(&path, format!("\u{feff}{line}\r\n\r\n{line}\r\n{{\"text\":")).unwrap();
    let rows = read_jsonl(&path).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["text"], "a\u{feff}b");
    std::fs::write(&path, format!("{line}\n\u{feff}{line}\n")).unwrap();
    assert!(matches!(read_jsonl(&path), Err(ReaderError::DamagedLine(_))));
    std::fs::write(&path, format!("\u{feff}{line}")).unwrap();
    assert_eq!(read_json(&path).unwrap()["text"], "a\u{feff}b");
}

#[test]
fn histories_saved_with_a_utf8_bom_keep_the_first_session() {
    use orrery_adapters::{engine::AdapterEngine, get_builtin_adapter};

    let mut missing = Vec::new();
    for (id, relative, body) in [
        ("claude-code", "projects/p/s.jsonl", r#"{"sessionId":"s","type":"user","message":{"role":"user","content":"hello"}}"#),
        ("continue", "sessions/s.json", r#"{"sessionId":"s","history":[{"message":{"role":"user","content":"hello"}}]}"#),
        ("amp", "threads/T-s.json", r#"{"id":"T-s","messages":[{"role":"user","content":"hello"}]}"#),
        ("aider", "app/.aider.chat.history.md", "# aider chat started at 2026-10-12 15:04:22\r\n\r\n#### hello"),
        ("kimi-code-cli", "sessions/s/state.json", r#"{"id":"s"}"#),
        ("antigravity-cli", "history.jsonl", r#"{"conversationId":"s","display":"hello"}"#),
    ] {
        let dir = tempdir().unwrap();
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if id == "antigravity-cli" {
            let logs = dir.path().join("brain/s/.system_generated/logs");
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(logs.join("transcript.jsonl"), r#"{"type":"USER_INPUT","content":"hello"}"#).unwrap();
        }
        let adapter = get_builtin_adapter(id).unwrap();
        let read = |prefix: &str| {
            std::fs::write(&path, format!("{prefix}{body}\r\n")).unwrap();
            AdapterEngine::process_fixture_dir(&adapter, dir.path())
        };
        let plain = read("").unwrap();
        assert_eq!(plain.len(), 1, "{id}");
        let Ok(marked) = read("\u{feff}") else {
            missing.push(id);
            continue;
        };
        if marked.len() != 1 || marked[0].session.id != plain[0].session.id
            || marked[0].session.title != plain[0].session.title || marked[0].messages != plain[0].messages
        {
            missing.push(id);
            continue;
        }
        if id == "antigravity-cli" { continue; } // Only parsed metadata feeds the transcript checkpoint.
        assert_ne!(marked[0].session.provenance.checkpoint.digest, plain[0].session.provenance.checkpoint.digest,
            "checkpoint still covers original bytes for {id}");
    }
    assert!(missing.is_empty(), "lost history or metadata for {missing:?}");
}
