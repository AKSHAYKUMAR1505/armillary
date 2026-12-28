//! Seeded random histories for the OpenCode reader. The generator keeps its own list of what
//! each session's parent should be, and the test compares the reader with that list.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::NormalizedSession;
use std::fmt::Write as _;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, numerator: u64, denominator: u64) -> bool {
        self.below(denominator) < numerator
    }
}

fn build(rng: &mut Rng) -> (String, Vec<(String, Option<String>)>) {
    let mut sql = String::new();
    let mut expected = Vec::new();
    let _ = write!(
        sql,
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT,\
         fork_session_id TEXT, slug TEXT NOT NULL, directory TEXT NOT NULL, title TEXT,\
         version TEXT NOT NULL, tokens_input INTEGER DEFAULT 0 NOT NULL,\
         tokens_output INTEGER DEFAULT 0 NOT NULL, model TEXT, time_created INTEGER NOT NULL,\
         time_updated INTEGER NOT NULL);\
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,\
         seq INTEGER NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);"
    );

    let session_count = 1 + rng.below(10);
    let mut ids: Vec<String> = Vec::new();

    for i in 0..session_count {
        let id = format!("ses_{i}");
        ids.push(id.clone());

        // Randomly set parent_id and/or fork_session_id to a earlier session.
        let parent_id = if !ids[..ids.len() - 1].is_empty() && rng.chance(1, 3) {
            let idx = rng.below((ids.len() - 1) as u64) as usize;
            Some(ids[idx].clone())
        } else {
            None
        };
        let fork_id = if !ids[..ids.len() - 1].is_empty() && rng.chance(1, 3) {
            let idx = rng.below((ids.len() - 1) as u64) as usize;
            Some(ids[idx].clone())
        } else {
            None
        };

        // The effective parent: parent_id wins over fork_session_id.
        let effective = parent_id.clone().or(fork_id.clone());
        expected.push((id.clone(), effective));

        let parent_sql = parent_id.as_deref().map(|p| format!("'{p}'")).unwrap_or("NULL".into());
        let fork_sql = fork_id.as_deref().map(|f| format!("'{f}'")).unwrap_or("NULL".into());
        let ts = 1000 + i as i64 * 100;
        let _ = write!(
            sql,
            "INSERT INTO session_v2 (id, project_id, parent_id, fork_session_id, slug, directory, title, version, time_created, time_updated) VALUES ('{id}', 'p', {parent_sql}, {fork_sql}, 's{i}', '/w', 'T{i}', '2.6.7', {ts}, {ts});"
        );

        // Add a message to some sessions.
        if rng.chance(2, 3) {
            let _ = write!(
                sql,
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('m{i}', '{id}', 'user', 0, {}, {}, '{{\"text\":\"hi\"}}');",
                ts + 1,
                ts + 1
            );
        }
    }
    (sql, expected)
}

#[test]
fn two_thousand_seeded_histories_match_the_generators_list() {
    let mut rng = Rng(0x1234567890ABCDEF);
    let mut checked = 0usize;
    for i in 0..2000 {
        let (sql, expected) = build(&mut rng);
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("opencode.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
        let sessions = AdapterEngine::process_fixture_dir(
            &get_builtin_adapter("opencode").unwrap(),
            home.path(),
        )
        .unwrap();
        assert_eq!(sessions.len(), expected.len(), "history {i}: session count");
        for (id, expected_parent) in &expected {
            let s = sessions
                .iter()
                .find(|s| s.session.native_id.as_deref() == Some(id.as_str()))
                .unwrap_or_else(|| panic!("history {i}: session {id} not found"));
            assert_eq!(
                s.session.native_parent_id.as_deref(),
                expected_parent.as_deref(),
                "history {i}: session {id} parent"
            );
        }
        checked += 1;
    }
    assert_eq!(checked, 2000);
}
