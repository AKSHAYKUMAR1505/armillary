//! Invented sessions as anomalyco/opencode v2.6.7 (e78283a221) saves them:
//! packages/core/src/session/sql.ts:31-79 (session_v2 with parent_id and fork_session_id) and
//! packages/core/src/session/info.ts:14-24 (parentID and fork are separate fields).

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::NormalizedSession;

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

/// The session_v2 columns the reader queries (packages/core/src/session/sql.ts:31-79).
const SESSION_V2: &str = r#"
    CREATE TABLE session_v2 (
        id TEXT PRIMARY KEY,
        project_id TEXT NOT NULL,
        parent_id TEXT,
        fork_session_id TEXT,
        slug TEXT NOT NULL,
        directory TEXT NOT NULL,
        title TEXT,
        version TEXT NOT NULL,
        tokens_input INTEGER DEFAULT 0 NOT NULL,
        tokens_output INTEGER DEFAULT 0 NOT NULL,
        model TEXT,
        time_created INTEGER NOT NULL,
        time_updated INTEGER NOT NULL
    );
    CREATE TABLE session_message (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        type TEXT NOT NULL,
        seq INTEGER NOT NULL,
        time_created INTEGER NOT NULL,
        time_updated INTEGER NOT NULL,
        data TEXT NOT NULL
    );
"#;

/// A fork names the session it came from in fork_session_id, which is separate from parent_id
/// (info.ts:14-24). The old reader only looked at parent_id, so a fork had no parent.
#[test]
fn a_fork_names_its_origin() {
    let sessions = read(&format!(
        r#"{SESSION_V2}
        INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, slug, directory, title, version, time_created, time_updated) VALUES
            ('ses_root', 'p', NULL, NULL, 'root', '/work', 'Root', '2.6.7', 1000, 1000),
            ('ses_fork', 'p', NULL, 'ses_root', 'fork', '/work', 'Fork', '2.6.7', 2000, 2000);
        INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES
            ('m1', 'ses_root', 'user', 0, 1001, 1001, '{{"text":"hello"}}'),
            ('m2', 'ses_fork', 'user', 0, 2001, 2001, '{{"text":"continue"}}');
        "#
    ));
    assert_eq!(sessions.len(), 2);
    let root = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("ses_root")).unwrap();
    let fork = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("ses_fork")).unwrap();
    assert_eq!(root.session.parent_id, None);
    assert_eq!(root.session.native_parent_id, None);
    assert!(fork.session.parent_id.is_some(), "the fork should name its origin");
    assert_eq!(fork.session.native_parent_id.as_deref(), Some("ses_root"));
}

/// parent_id is for a child session (a subagent). When both are set, parent_id wins.
#[test]
fn parent_id_wins_over_fork_session_id() {
    let sessions = read(&format!(
        r#"{SESSION_V2}
        INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, slug, directory, title, version, time_created, time_updated) VALUES
            ('ses_a', 'p', NULL, NULL, 'a', '/work', 'A', '2.6.7', 1000, 1000),
            ('ses_b', 'p', NULL, NULL, 'b', '/work', 'B', '2.6.7', 1000, 1000),
            ('ses_c', 'p', 'ses_a', 'ses_b', 'c', '/work', 'C', '2.6.7', 2000, 2000);
        "#
    ));
    assert_eq!(sessions.len(), 3);
    let c = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("ses_c")).unwrap();
    assert_eq!(c.session.native_parent_id.as_deref(), Some("ses_a"), "parent_id wins");
}

/// A session with neither parent_id nor fork_session_id has no parent, as before.
#[test]
fn a_session_without_either_has_no_parent() {
    let sessions = read(&format!(
        r#"{SESSION_V2}
        INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, slug, directory, title, version, time_created, time_updated) VALUES
            ('ses_1', 'p', NULL, NULL, 'one', '/work', 'One', '2.6.7', 1000, 1000);
        "#
    ));
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session.parent_id, None);
    assert_eq!(sessions[0].session.native_parent_id, None);
}

/// The version 1 session table has no fork_session_id column. It reads the same as before.
#[test]
fn the_version_1_table_reads_the_same() {
    let sessions = read(
        r#"
        CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_1', '/work', 'One', 1000, 1000, NULL),
            ('ses_2', '/work', 'Two', 2000, 2000, 'ses_1');
        INSERT INTO message VALUES ('m1', 'ses_1', 1001, 1001, '{"role":"user"}'),
            ('m2', 'ses_2', 2001, 2001, '{"role":"user"}');
        "#,
    );
    assert_eq!(sessions.len(), 2);
    let one = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("ses_1")).unwrap();
    let two = sessions.iter().find(|s| s.session.native_id.as_deref() == Some("ses_2")).unwrap();
    assert_eq!(one.session.parent_id, None);
    assert!(two.session.parent_id.is_some());
    assert_eq!(two.session.native_parent_id.as_deref(), Some("ses_1"));
}
