//! Archive acceptance tests migrated to the frozen contract without losing the original query/search gates.
mod common;
use common::*;
use orrery_adapters::{engine::AdapterEngine, get_builtin_adapter};
use orrery_archive::*;
#[test]
fn model_serde_roundtrip() {
    let b = batch(4, 1, "p");
    assert_eq!(
        b,
        serde_json::from_str::<ImportBatch>(&serde_json::to_string(&b).unwrap()).unwrap()
    );
    let l = live(&b.sessions[0].session.id, LiveState::Waiting);
    assert_eq!(
        l,
        serde_json::from_str::<Live>(&serde_json::to_string(&l).unwrap()).unwrap()
    );
}
#[test]
fn times_are_unix_milliseconds() {
    let a = archive();
    let b = batch(1, 1, "p");
    a.import_batch(&b).unwrap();
    assert_eq!(
        a.get_session(&b.sessions[0].session.id)
            .unwrap()
            .unwrap()
            .started_at,
        Some(1_700_000_000_000)
    );
    assert_eq!(
        a.session_messages(&b.sessions[0].session.id).unwrap()[0].at,
        Some(1_700_000_001_000)
    );
}
#[test]
fn migrations_create_schema_and_are_versioned() {
    let a = archive();
    assert_eq!(a.schema_version().unwrap(), 5);
    assert_eq!(a.stats().unwrap().messages, 0);
}
#[test]
fn migrations_are_idempotent_and_data_persists_across_reopen() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("archive.db");
    let b = batch(4, 1, "p");
    {
        let a = Archive::open(&p).unwrap();
        a.register_agent(&agent("test")).unwrap();
        a.import_batch(&b).unwrap();
    }
    let a = Archive::open(&p).unwrap();
    assert_eq!(a.schema_version().unwrap(), 5);
    assert_eq!(a.stats().unwrap().messages, 4);
    assert!(!a.import_batch(&b).unwrap().applied);
    assert_eq!(a.stats().unwrap().search_rows, 4);
}
#[test]
fn session_id_is_stable_hash_of_store_and_native_id() {
    let a = archive();
    let b = batch(2, 1, "p");
    a.import_batch(&b).unwrap();
    assert!(a
        .get_session(&stable_session_id(&b.source.store.id, "1"))
        .unwrap()
        .is_some());
}
#[test]
fn reimport_is_idempotent() {
    let a = archive();
    let b = batch(4, 1, "p");
    a.import_batch(&b).unwrap();
    let before = a.stats().unwrap();
    a.import_batch(&b).unwrap();
    assert_eq!(a.stats().unwrap(), before);
}
#[test]
fn reimport_updates_changed_fields_and_content() {
    let a = archive();
    let mut b = batch(3, 1, "p");
    a.import_batch(&b).unwrap();
    revision(&mut b, 2);
    b.sessions[0].session.title = Some("Changed title".into());
    b.sessions[0].messages[0].blocks = vec![ContentBlock::Text {
        text: "replacement keyword".into(),
    }];
    a.import_batch(&b).unwrap();
    assert_eq!(
        a.get_session(&b.sessions[0].session.id)
            .unwrap()
            .unwrap()
            .title,
        Some("Changed title".into())
    );
    assert!(a
        .search("canary1", &SearchFilter::default())
        .unwrap()
        .is_empty());
    assert_eq!(
        a.search("replacement", &SearchFilter::default())
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn import_rejects_bad_input() {
    let a = archive();
    let mut b = batch(1, 1, "p");
    b.sessions[0].session.native_id = Some(String::new());
    assert!(a.import_batch(&b).is_err());
    assert_eq!(a.stats().unwrap().sessions, 0);
    assert_eq!(a.diagnostics(&b.source.key()).unwrap().len(), 1);
}
#[test]
fn import_reads_back_in_order() {
    let a = archive();
    let b = batch(5, 1, "p");
    a.import_batch(&b).unwrap();
    assert_eq!(
        a.session_messages(&b.sessions[0].session.id).unwrap(),
        b.sessions[0].messages
    );
}
#[test]
fn live_state_roundtrip_and_update() {
    let a = archive();
    let b = batch(1, 1, "p");
    a.import_batch(&b).unwrap();
    let id = &b.sessions[0].session.id;
    let l = live(id, LiveState::Waiting);
    a.live_update(&LiveMutation {
        session_id: id.clone(),
        action: LiveAction::Update { value: l.clone() },
    })
    .unwrap();
    assert_eq!(a.live_list().unwrap(), vec![l]);
    a.live_update(&LiveMutation {
        session_id: id.clone(),
        action: LiveAction::Preserve,
    })
    .unwrap();
    assert_eq!(a.live_list().unwrap().len(), 1);
}
fn seed(a: &Archive) -> Vec<String> {
    (0..5)
        .map(|i| {
            let mut b = batch(3, 1, &format!("p{i}"));
            b.sessions[0].session.project_root =
                Some(if i % 2 == 0 { "/even" } else { "/odd" }.into());
            b.sessions[0].session.started_at = Some(1_700_000_000_000 + i * 1000);
            let id = b.sessions[0].session.id.clone();
            a.import_batch(&b).unwrap();
            id
        })
        .collect()
}
#[test]
fn sessions_query_filters() {
    let a = archive();
    seed(&a);
    assert_eq!(
        a.sessions_query(&SessionFilter {
            project: Some("/even".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        3
    );
    assert_eq!(
        a.sessions_query(&SessionFilter {
            agent: Some("missing".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        0
    );
    assert_eq!(
        a.sessions_query(&SessionFilter {
            from: Some(1_700_000_003_000),
            to: Some(1_700_000_004_000),
            status: Some("unknown".into()),
            model: Some("test-model".into()),
            ..Default::default()
        })
        .unwrap()
        .total,
        2
    );
}
#[test]
fn sessions_query_paging() {
    let a = archive();
    seed(&a);
    let p = a
        .sessions_query(&SessionFilter {
            limit: Some(2),
            offset: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert_eq!((p.items.len(), p.total, p.limit, p.offset), (2, 5, 2, 2));
    let id = &p.items[0].id;
    let m = a.messages_page(id, 1, 1).unwrap();
    assert_eq!((m.items[0].seq, m.total), (2, 3));
}
#[test]
fn sessions_come_newest_first_then_by_id_then_those_without_a_time_on_any_page_size() {
    let a = archive();
    let mut want = Vec::new();
    for i in 0..23 {
        let mut b = batch(1, 1, &format!("p{i}"));
        // Several share a start, and some have none.
        b.sessions[0].session.started_at = (i % 5 != 0).then_some(1_700_000_000_000 + i % 4);
        a.import_batch(&b).unwrap();
        want.push((std::cmp::Reverse(b.sessions[0].session.started_at), b.sessions[0].session.id.clone()));
    }
    want.sort();
    for size in [1, 4, 23, 200] {
        let mut got = Vec::new();
        for offset in (0..23).step_by(size as usize) {
            let filter = SessionFilter { limit: Some(size), offset: Some(offset), ..Default::default() };
            got.extend(a.sessions_query(&filter).unwrap().items.into_iter().map(|s| s.id));
        }
        assert_eq!(got, want.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(), "pages of {size}");
    }
}
#[test]
fn an_older_archive_gets_the_indexes_of_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let b = batch(3, 1, "p");
    let id = b.sessions[0].session.id.clone();
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    a.import_batch(&b).unwrap();
    let before = (a.session_activity(&[&id]).unwrap(), a.session_messages(&id).unwrap());
    drop(a);
    let made = |db: &rusqlite::Connection| {
        db.query_row("SELECT count(*) FROM sqlite_master WHERE name IN ('idx_sessions_list','idx_messages_time')", [], |r| r.get::<_, i64>(0)).unwrap()
    };
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP INDEX IF EXISTS idx_messages_time; DROP INDEX IF EXISTS idx_sessions_list").unwrap();

    // Another copy of the app writes just then: the archive opens all the same, and the next start makes them.
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let a = Archive::open(&path).unwrap();
    assert_eq!(before.0, a.session_activity(&[&id]).unwrap());
    drop(a);
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(made(&db), 0);
    let a = Archive::open(&path).unwrap();
    assert_eq!(made(&db), 2);
    assert_eq!(before, (a.session_activity(&[&id]).unwrap(), a.session_messages(&id).unwrap()));
    let plan = |sql: &str| {
        let mut s = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let unset = vec![rusqlite::types::Null; s.parameter_count()];
        s.query_row(rusqlite::params_from_iter(unset), |r| r.get::<_, String>(3)).unwrap()
    };
    let times = plan("SELECT MIN(at),MAX(at) FROM messages WHERE session_id='x'");
    assert!(times.contains("COVERING INDEX idx_messages_time"), "{times}");
    for what in ["count(*)", "id"] {
        let list = plan(&format!(
            "SELECT {what} FROM sessions WHERE (?1 IS NULL OR agent_id=?1) AND (?2 IS NULL OR project_root=?2) AND (?3 IS NULL OR started_at>=?3) AND (?4 IS NULL OR status=?4) AND (?5 IS NULL OR model=?5) ORDER BY started_at DESC,id LIMIT 200"
        ));
        assert!(list.contains("COVERING INDEX idx_sessions_list"), "{list}");
    }
    assert_eq!(a.schema_version().unwrap(), 5, "released versions still open it");
}
#[test]
fn search_ranks_messages_with_snippets_and_position() {
    let a = archive();
    let b = batch(2, 1, "p");
    a.import_batch(&b).unwrap();
    let r = a.search("canary1", &SearchFilter::default()).unwrap();
    assert_eq!(r.len(), 1);
    assert!(r[0]
        .snippet
        .contains(&format!("{HIT_START}canary1{HIT_END}")));
    assert!(!r[0].snippet.contains("<mark>"));
    assert_eq!((r[0].seq, r[0].block_index), (1, 0));
    assert_eq!(r[0].message_id, b.sessions[0].messages[0].id);
}
#[test]
fn search_finds_tool_names_and_file_paths() {
    let a = archive();
    let mut b = batch(2, 1, "p");
    b.sessions[0].messages[1]
        .blocks
        .push(ContentBlock::ToolCall {
            call_id: "c".into(),
            native_id: Some("c".into()),
            name: "read_file".into(),
            input: serde_json::json!({"path":"src/main.rs"}),
            files: vec!["src/main.rs".into()],
        });
    a.import_batch(&b).unwrap();
    for q in ["read_file", "main.rs"] {
        let r = a.search(q, &SearchFilter::default()).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].seq, r[0].block_index, r[0].at),
            (2, 1, b.sessions[0].messages[1].at)
        );
        assert_eq!(r[0].kind, HitKind::Tool);
    }
}
#[test]
fn search_filters_and_empty_query() {
    let a = archive();
    seed(&a);
    assert!(a.search(" ", &SearchFilter::default()).unwrap().is_empty());
    assert_eq!(
        a.search(
            "canary1",
            &SearchFilter {
                project: Some("/even".into()),
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        3
    );
    assert!(a
        .search(
            "canary1",
            &SearchFilter {
                from: Some(1_800_000_000_000),
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty());
    assert_eq!(
        a.search(
            "canary1",
            &SearchFilter {
                limit: Some(2),
                offset: Some(2),
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        2
    );
}
#[test]
fn search_survives_reimport_without_duplicates() {
    let a = archive();
    let mut b = batch(2, 1, "p");
    a.import_batch(&b).unwrap();
    revision(&mut b, 2);
    a.import_batch(&b).unwrap();
    assert_eq!(
        a.search("canary1", &SearchFilter::default()).unwrap().len(),
        1
    );
    assert_eq!(a.stats().unwrap().search_rows, 2);
}
#[test]
fn compact_preserves_data_and_search() {
    let a = archive();
    let b = batch(3, 1, "p");
    a.import_batch(&b).unwrap();
    let before = a.search("canary2", &SearchFilter::default()).unwrap();
    a.compact().unwrap();
    assert_eq!(
        a.search("canary2", &SearchFilter::default()).unwrap(),
        before
    );
    assert_eq!(a.stats().unwrap().messages, 3);
}
#[test]
#[ignore = "performance gate; run in release with --ignored"]
fn bench_100k_messages_search_under_200ms() {
    let a = archive();
    let b = batch(100_000, 1, "p");
    a.import_batch(&b).unwrap();
    let start = std::time::Instant::now();
    assert_eq!(
        a.search("canary50000", &SearchFilter::default())
            .unwrap()
            .len(),
        1
    );
    assert!(start.elapsed() < std::time::Duration::from_millis(200));
}
#[test]
fn hit_markers_are_private_use_sentinels() {
    assert_eq!(HIT_START, '\u{E000}');
    assert_eq!(HIT_END, '\u{E001}');
}
#[test]
fn literal_mark_text_is_not_confused_with_hit_markers() {
    let a = archive();
    let mut b = batch(1, 1, "p");
    b.sessions[0].messages[0].blocks = vec![ContentBlock::Text {
        text: "use the <mark>tag</mark> sparingly".into(),
    }];
    a.import_batch(&b).unwrap();
    let r = a.search("sparingly", &SearchFilter::default()).unwrap();
    assert_eq!(r.len(), 1);
    assert!(r[0].snippet.contains("<mark>tag</mark>"));
    assert!(r[0]
        .snippet
        .contains(&format!("{HIT_START}sparingly{HIT_END}")));
}
#[test]
fn recent_diagnostics_are_newest_first_and_limited() {
    let a = archive();
    let mut first = batch(1, 1, "p");
    first.sessions[0].session.native_id = Some(String::new());
    let mut second = batch(1, 1, "q");
    second.sessions[0].session.native_id = Some(String::new());
    assert!(a.recent_diagnostics(10).unwrap().is_empty());
    assert!(a.import_batch(&first).is_err());
    assert!(a.import_batch(&second).is_err());
    let all = a.recent_diagnostics(10).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].source_key, second.source.key(), "newest first");
    assert_eq!(all[1].source_key, first.source.key());
    assert_eq!(a.recent_diagnostics(1).unwrap().len(), 1);
    assert_eq!(a.recent_diagnostics(0).unwrap().len(), 1, "limit clamps to at least 1");
    assert_eq!(a.recent_diagnostics(u32::MAX).unwrap().len(), 2, "limit clamps to at most 500");
}

/// A batch whose messages have no native ids, so their ids come from the
/// message-path fallback and therefore include the source generation.
fn fallback_batch(seqs: &[u32], generation: u64, revision: u64) -> ImportBatch {
    let mut b = batch(*seqs.last().unwrap(), revision, "p");
    b.source.generation = generation;
    b.source.file_identity = format!("synthetic:inode:{generation}");
    let key = b.source.key();
    let session_id = b.sessions[0].session.id.clone();
    b.sessions[0].session.provenance = b.source.clone();
    b.sessions[0].messages.retain(|m| seqs.contains(&m.seq));
    for m in &mut b.sessions[0].messages {
        m.native_id = None;
        m.id = normalized_message_id(&session_id, None, &key, generation, m.seq);
    }
    b
}

/// An agent that saves by writing a new file and renaming it, or a copy brought back by a backup, gives
/// the same transcript a new file identity. Its messages have not changed, so it goes on where it was.
#[test]
fn a_replaced_file_with_the_same_messages_goes_on() {
    let a = archive();
    let mut gen1 = fallback_batch(&[1, 2, 3], 1, 1);
    let usage = |generation: u64, n: u32| {
        let key = gen1.source.key();
        let id = &gen1.sessions[0].session.id;
        Usage::from_observations(
            (1..=n)
                .map(|record| UsageObservation {
                    event_id: normalized_usage_id(id, None, &key, generation, record),
                    semantics: UsageSemantics::Delta,
                    input_tokens: Some(10),
                    output_tokens: Some(1),
                    at: None,
                })
                .collect(),
        )
        .unwrap()
    };
    let (first, second) = (usage(1, 3), usage(2, 4));
    gen1.sessions[0].session.usage = first;
    a.import_batch(&gen1).unwrap();
    let mut gen2 = fallback_batch(&[1, 2, 3, 4], 2, 1);
    gen2.sessions[0].session.usage = second;

    let outcome = a.import_batch(&gen2).unwrap();
    assert!(outcome.applied, "{outcome:?}");
    let session_id = &gen2.sessions[0].session.id;
    assert_eq!(a.session_messages(session_id).unwrap(), gen2.sessions[0].messages);
    assert_eq!(a.search("canary2", &SearchFilter::default()).unwrap().len(), 1);
    assert_eq!(a.get_session(session_id).unwrap().unwrap().usage.input_tokens, Some(40), "each count once");
    assert_eq!(a.diagnostics(&gen2.source.key()).unwrap(), vec![]);
    // The same file once more changes nothing and is not an error.
    assert_eq!(a.import_batch(&gen2).unwrap().reason.as_deref(), Some("replay"));
}

#[test]
fn new_generation_with_conflicting_fallback_ids_is_refused_cleanly() {
    let a = archive();
    let gen1 = fallback_batch(&[1, 2, 3], 1, 1);
    a.import_batch(&gen1).unwrap();
    let key = gen1.source.key();
    let session_id = gen1.sessions[0].session.id.clone();
    let messages_before = a.session_messages(&session_id).unwrap();
    let session_before = a.get_session(&session_id).unwrap();
    let stats_before = a.stats().unwrap();
    let search_before = a.search("canary2", &SearchFilter::default()).unwrap();
    assert_eq!(search_before.len(), 1);

    // Another message at the first seq, new generation: every fallback id changes but the seqs repeat.
    let mut gen2 = fallback_batch(&[1, 2, 3], 2, 1);
    gen2.sessions[0].messages[0].role = "tool".into();
    assert_ne!(gen2.sessions[0].messages[0].id, gen1.sessions[0].messages[0].id);
    let outcome = a
        .import_batch(&gen2)
        .expect("a conflicting new generation is a clean refusal, not a raw error");
    assert!(!outcome.applied);
    assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"));

    let diagnostics = a.diagnostics(&key).unwrap();
    assert_eq!(diagnostics.len(), 2, "technical detail and file notice: {diagnostics:?}");
    assert_eq!(diagnostics[1].code, "conflict");
    assert!(diagnostics[1].message.ends_with(&gen2.source.source_path));
    assert_eq!(diagnostics[0].code, "conflicting_sequence");
    assert!(
        !diagnostics[0].message.contains("UNIQUE") && !diagnostics[0].message.contains("sqlite"),
        "{}",
        diagnostics[0].message
    );
    assert!(diagnostics[0].message.contains(&session_id), "{}", diagnostics[0].message);
    assert!(diagnostics[0].message.contains("seq 1"), "{}", diagnostics[0].message);

    assert_eq!(a.source_checkpoint(&key).unwrap().unwrap(), gen1.source);
    assert_eq!(a.session_messages(&session_id).unwrap(), messages_before);
    assert_eq!(a.get_session(&session_id).unwrap(), session_before);
    assert_eq!(a.stats().unwrap(), stats_before);
    assert_eq!(
        a.search("canary2", &SearchFilter::default()).unwrap(),
        search_before
    );
}

#[test]
fn conflict_names_the_first_conflicting_seq() {
    let a = archive();
    let gen1 = fallback_batch(&[1, 2, 3], 1, 1);
    a.import_batch(&gen1).unwrap();
    // Generation 2 omits seq 1, so the first collision is at seq 2.
    let gen2 = fallback_batch(&[2, 3, 4], 2, 1);
    let outcome = a.import_batch(&gen2).unwrap();
    assert_eq!(outcome.reason.as_deref(), Some("conflicting_sequence"));
    let d = a.diagnostics(&gen1.source.key()).unwrap();
    assert_eq!(d.len(), 2);
    assert_eq!(d[1].code, "conflict");
    assert!(d[0].message.contains("seq 2"), "{}", d[0].message);
    assert_eq!(a.stats().unwrap().messages, 3);
}

#[test]
fn new_generation_adding_only_new_seqs_with_fallback_ids_is_accepted() {
    let a = archive();
    let gen1 = fallback_batch(&[1, 2, 3], 1, 1);
    a.import_batch(&gen1).unwrap();
    let gen2 = fallback_batch(&[4, 5], 2, 1);
    let outcome = a.import_batch(&gen2).unwrap();
    assert!(outcome.applied, "{outcome:?}");
    assert_eq!(a.stats().unwrap().messages, 5);
    assert_eq!(
        a.source_checkpoint(&gen2.source.key()).unwrap().unwrap(),
        gen2.source
    );
    assert!(a.diagnostics(&gen2.source.key()).unwrap().is_empty());
    assert_eq!(a.search("canary5", &SearchFilter::default()).unwrap().len(), 1);
}

#[test]
fn new_generation_repeating_native_id_messages_plus_new_seqs_is_accepted() {
    let a = archive();
    let gen1 = batch(3, 1, "p");
    a.import_batch(&gen1).unwrap();
    let mut gen2 = batch(5, 1, "p");
    gen2.source.generation = 2;
    gen2.source.file_identity = "synthetic:inode:2".into();
    gen2.sessions[0].session.provenance = gen2.source.clone();
    let outcome = a.import_batch(&gen2).unwrap();
    assert!(outcome.applied, "{outcome:?}");
    let session_id = &gen1.sessions[0].session.id;
    let seqs: Vec<u32> = a
        .session_messages(session_id)
        .unwrap()
        .iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    assert_eq!(a.stats().unwrap().messages, 5);
    assert_eq!(a.stats().unwrap().search_rows, 5);
    assert!(a.diagnostics(&gen2.source.key()).unwrap().is_empty());
}

// ---------- activity span and first prompt (read-only helpers) ----------

fn text(t: &str) -> ContentBlock {
    ContentBlock::Text { text: t.into() }
}

/// A one-session batch whose messages are (role, time, blocks), imported into a fresh archive.
fn custom(profile: &str, msgs: Vec<(&str, Option<i64>, Vec<ContentBlock>)>) -> ImportBatch {
    let mut b = batch(msgs.len() as u32, 1, profile);
    for (m, (role, at, blocks)) in b.sessions[0].messages.iter_mut().zip(msgs) {
        m.role = role.into();
        m.at = at;
        m.blocks = blocks;
    }
    b
}

#[test]
fn session_activity_is_min_and_max_message_time_not_first_and_last_row() {
    let a = archive();
    let b = custom(
        "p",
        vec![
            ("user", Some(5_000), vec![text("a")]),
            ("assistant", Some(2_000), vec![text("b")]),
            ("user", Some(9_000), vec![text("c")]),
            ("assistant", Some(7_000), vec![text("d")]),
        ],
    );
    a.import_batch(&b).unwrap();
    let id = b.sessions[0].session.id.clone();
    let act = a.session_activity(&[id.clone()]).unwrap();
    assert_eq!(act[&id], SessionActivity { first_at: Some(2_000), last_at: Some(9_000) });
}

#[test]
fn session_activity_ignores_unknown_times_and_stays_unknown_when_all_are() {
    let a = archive();
    let some = custom(
        "p1",
        vec![
            ("user", None, vec![text("a")]),
            ("assistant", Some(4_000), vec![text("b")]),
            ("user", None, vec![text("c")]),
        ],
    );
    let none = custom("p2", vec![("user", None, vec![text("a")]), ("assistant", None, vec![text("b")])]);
    a.import_batch(&some).unwrap();
    a.import_batch(&none).unwrap();
    let (s, n) = (some.sessions[0].session.id.clone(), none.sessions[0].session.id.clone());
    let act = a.session_activity(&[s.clone(), n.clone(), "missing".to_string()]).unwrap();
    assert_eq!(act[&s], SessionActivity { first_at: Some(4_000), last_at: Some(4_000) });
    assert_eq!(act[&n], SessionActivity { first_at: None, last_at: None }, "unknown is never zero");
    assert_eq!(act["missing"], SessionActivity::default(), "an unknown session id still gets an entry");
}

#[test]
fn first_user_text_skips_assistant_tool_only_and_blank_messages() {
    let a = archive();
    let b = custom(
        "p",
        vec![
            ("assistant", Some(1_000), vec![text("assistant opens")]),
            (
                "user",
                Some(2_000),
                vec![ContentBlock::ToolResult {
                    call_id: "c1".into(),
                    output: serde_json::json!("tool only"),
                    is_error: None,
                }],
            ),
            ("user", Some(3_000), vec![text("   \n ")]),
            (
                "user",
                Some(4_000),
                vec![ContentBlock::Code { code: "let x = 1;".into(), language: None }, text("the real prompt")],
            ),
            ("user", Some(5_000), vec![text("a later prompt")]),
        ],
    );
    let no_user = custom("p2", vec![("assistant", Some(1_000), vec![text("only assistant")])]);
    a.import_batch(&b).unwrap();
    a.import_batch(&no_user).unwrap();
    let (id, other) = (b.sessions[0].session.id.clone(), no_user.sessions[0].session.id.clone());
    let texts = a.first_user_texts(&[id.clone(), other.clone()]).unwrap();
    assert_eq!(texts.get(&id).map(String::as_str), Some("the real prompt"));
    assert!(!texts.contains_key(&other), "no user text means no entry");
}

#[test]
fn first_user_text_is_capped() {
    let a = archive();
    let long = "x".repeat(FIRST_TEXT_MAX_CHARS + 500);
    let b = custom("p", vec![("user", Some(1_000), vec![text(&long)])]);
    a.import_batch(&b).unwrap();
    let id = b.sessions[0].session.id.clone();
    let got = &a.first_user_texts(&[id.clone()]).unwrap()[&id];
    assert_eq!(got.chars().count(), FIRST_TEXT_MAX_CHARS);
}

#[test]
fn get_message_returns_one_stored_message_by_id() {
    let a = archive();
    let b = batch(3, 1, "p");
    a.import_batch(&b).unwrap();
    let want = &b.sessions[0].messages[1];
    assert_eq!(a.get_message(&want.id).unwrap().as_ref(), Some(want));
    assert_eq!(a.get_message("nope").unwrap(), None);
}

const WITH_NUL: &str = "before\0middle after tail\0end";

fn import_nul(a: &Archive) -> ImportBatch {
    let mut b = batch(1, 1, "p");
    b.sessions[0].messages[0].blocks = vec![
        text(WITH_NUL),
        ContentBlock::ToolResult {
            call_id: "c".into(),
            output: serde_json::json!(WITH_NUL),
            is_error: None,
        },
    ];
    a.import_batch(&b).unwrap();
    b
}

fn check_nul(a: &Archive, b: &ImportBatch) {
    let rows = a.search("after", &SearchFilter::default()).unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.snippet, format!("before middle {HIT_START}after{HIT_END} tail end"));
    }
    assert_eq!(a.session_messages(&b.sessions[0].session.id).unwrap(), b.sessions[0].messages);
}

#[test]
fn search_snippets_keep_words_across_nul() {
    let a = archive();
    let b = import_nul(&a);
    check_nul(&a, &b);
}

#[test]
fn search_upgrade_marks_version_two_without_rewriting_clean_hits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    a.refresh_search(|| false).unwrap();
    a.import_batch(&multiline_tool()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    // Both ordinary and tool hits already have the right text. FTS5 replaces
    // a content row even when an UPDATE writes back the very same text.
    db.execute_batch(
        "UPDATE search_rows SET text_version=2;
         CREATE TRIGGER keep_content BEFORE INSERT ON search_index_content
         BEGIN SELECT RAISE(ABORT,'unexpected FTS rewrite'); END;",
    ).unwrap();
    a.refresh_search(|| false).unwrap();
    let marked: i64 = db.query_row(
        "SELECT count(*) FROM search_rows WHERE text_version=4", [], |r| r.get(0)
    ).unwrap();
    assert_eq!(marked, 4);
    assert_eq!((hits(&a, "zebraflag"), hits(&a, "nestedword")), (1, 1));
}

#[test]
fn search_upgrade_repairs_nul_in_old_snippets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    a.refresh_search(|| false).unwrap();
    let b = import_nul(&a);
    let db = rusqlite::Connection::open(&path).unwrap();
    for version in [2, 1] {
        db.execute("UPDATE search_index SET text=?1", [WITH_NUL]).unwrap();
        db.execute("UPDATE search_rows SET text_version=?1", [version]).unwrap();
        a.refresh_search(|| false).unwrap();
        check_nul(&a, &b);
    }
}

#[test]
fn search_tool_line_start() {
    let a = archive();
    a.import_batch(&multiline_tool()).unwrap();
    let count = |q: &str| a.search(q, &SearchFilter::default()).unwrap().len();
    assert_eq!((count("zebraflag"), count("nzebraflag")), (1, 0));
    assert_eq!((count("nestedword"), count("tnestedword")), (1, 0));
}

fn hits(a: &Archive, word: &str) -> usize {
    a.search(word, &SearchFilter::default()).unwrap().len()
}

#[test]
fn search_codex_string_arguments() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("sessions/2026/12/24/rollout-2026-12-24T09-00-00-0193.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, r#"{"timestamp":"2026-12-24T15:00:00.000Z","type":"session_meta","payload":{"session_id":"0193","id":"0193","cwd":"/work/app"}}
{"timestamp":"2026-12-24T15:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"run a command"}}
{"timestamp":"2026-12-24T15:00:03.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"echo first\\nzebraflag --help\"}","call_id":"call_1"}}
"#).unwrap();
    let a = archive();
    a.register_agent(&agent("codex-cli")).unwrap();
    let def = get_builtin_adapter("codex-cli").unwrap();
    for batch in AdapterEngine::fixture_batches(&def, home.path()).unwrap() {
        a.import_batch(&batch).unwrap();
    }
    assert_eq!((hits(&a, "zebraflag"), hits(&a, "nzebraflag")), (1, 0));
}

#[test]
fn search_takes_the_words_out_of_one_bounded_argument_container() {
    let rendered = |s: &str| ContentBlock::ToolCall {
        call_id: "c".into(),
        native_id: None,
        name: "run".into(),
        input: serde_json::json!(s),
        files: vec![],
    }.search_text();
    for (input, words) in [
        (r#" ["a\nb", "{\"x\":1}"] "#, "a\nb {\"x\":1}"),
        (r#"{"price": 19.90, "id":123456789012345678901234567890,"rate":1.5E+3}"#, "price 19.90 id 123456789012345678901234567890 rate 1.5E+3"),
        (r#"{"cmd": "echo \"a\\\\\" b", "cwd":"C:\\x\\"}"#, "cmd echo \"a\\\\\" b cwd C:\\x\\"),
        (r#"["caf\u00e9", "\u6771\u4eac", "\ud83d\ude00", "naïve", "[1,2]:{}", ""]"#, "café 東京 😀 naïve [1,2]:{} "),
        (r#"{"a":[true,null,{"b":-0.10}],"":{}}"#, "a true null b -0.10 "),
    ] {
        assert_eq!(rendered(input), format!("run {words} "), "{input}");
    }
    for s in [
        r#"echo a\nb"#.to_string(),
        r#""a\nb""#.to_string(),
        "{not json}".to_string(),
        format!("[\"{}\"]", "x".repeat(1024 * 1024)),
        format!("{}1{}", "[".repeat(150), "]".repeat(150)),
    ] {
        assert_eq!(rendered(&s), format!("run {s} "));
    }
}

#[test]
fn search_finds_number_words_in_tool_input_strings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    a.refresh_search(|| false).unwrap();
    let mut b = batch(1, 1, "p");
    b.sessions[0].messages[0].blocks = vec![
        ContentBlock::ToolCall {
            call_id: "c1".into(),
            native_id: None,
            name: "shop".into(),
            input: serde_json::json!(r#"{"price": 19.90, "tag": "tea"}"#),
            files: vec![],
        },
        ContentBlock::ToolCall {
            call_id: "c2".into(),
            native_id: None,
            name: "lookup".into(),
            input: serde_json::json!(r#"{"id": 123456789012345678901234567890}"#),
            files: vec![],
        },
        ContentBlock::ToolCall {
            call_id: "c3".into(),
            native_id: None,
            name: "version".into(),
            input: serde_json::json!(r#"{"release": 1.10}"#),
            files: vec![],
        },
    ];
    a.import_batch(&b).unwrap();
    let check = || {
        for word in ["19.90", "123456789012345678901234567890", "1.10", "tea"] {
            assert_eq!(hits(&a, word), 1, "{word}");
        }
        assert_eq!(hits(&a, "19.9"), 0);
    };
    check();
    // What the last release saved is repaired in the background.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE search_index SET text='price 19.9 tag tea'; UPDATE search_rows SET text_version=3;").unwrap();
    assert_eq!(hits(&a, "19.90"), 0);
    a.refresh_search(|| false).unwrap();
    check();
}

#[test]
fn search_decodes_only_one_bounded_result_list() {
    let rendered = |s: &str| ContentBlock::ToolResult {
        call_id: "c".into(),
        output: serde_json::json!(s),
        is_error: None,
    }
    .search_text();
    // A list that is not content parts keeps its text exactly as it is.
    assert_eq!(rendered(r#"["a\nb", "c"]"#), r#"["a\nb", "c"]"#);
    // A list of content parts as Cline writes it is indexed as the parts' own text, taken
    // straight from the parsed strings: the line break becomes a real one, and a picture part
    // gives no words.
    let parts = rendered(
        r#"[{"type":"text","text":"a\nb"},{"type":"image","source":{"type":"base64","data":"AA=="}}]"#,
    );
    assert_eq!(parts, "a\nb");
    assert_eq!(
        rendered(r#"[{"type":"image","source":{"type":"base64","data":"AA=="}}]"#),
        ""
    );
    // A large picture result above 1 MiB still decodes, so the word after the line break is found.
    let large = format!(
        r#"[{{"type":"text","text":"firstline\nscreenshotword"}},{{"type":"image","source":{{"type":"base64","data":"{}"}}}}]"#,
        "A".repeat(2 * 1024 * 1024)
    );
    assert!(rendered(&large).contains("firstline\nscreenshotword"));
    // Every other string keeps its text exactly as it is, so no word is found less than on main:
    // numbers and ids in any other JSON list, a list with one element that is not a content part,
    // a text part with another key or a non-string text, an empty list, and anything not parseable
    // or above either limit, where even a decodable shape keeps its text.
    let mut over_bytes = String::from(r#"[{"type":"text","text":""#);
    over_bytes.push_str(&"x".repeat(16 * 1024 * 1024 + 1));
    over_bytes.push_str(r#""}]"#);
    let mut over_structure = String::from(r#"[{"type":"text","text":""#);
    over_structure.push_str(&"{".repeat(1_000_001));
    over_structure.push_str(r#""}]"#);
    for s in [
        r#"[{"item":"tea","price":19.90}]"#.to_string(),
        r#"[{"v":1.50}]"#.to_string(),
        r#"[{"id":123456789012345678901234567890}]"#.to_string(),
        r#"[{"type":"text","text":"a\nb"},"not a part"]"#.to_string(),
        r#"[{"type":"text","text":"a\nb","extra":1}]"#.to_string(),
        r#"[{"type":"text","text":42}]"#.to_string(),
        r#"[{"type":"image","title":"Sunset","url":"https://example.com/a.png"}]"#.to_string(),
        r#"[{"type":"image","source":{"type":"url","url":"https://example.com/a.png"}}]"#.to_string(),
        r#"[{"type":"image","source":{"type":"base64","data":"AA==","title":"Sunset"}}]"#.to_string(),
        r#"[]"#.to_string(),
        r#"echo a\nb"#.to_string(),
        r#"{"a": "b\nc"}"#.to_string(),
        r#"[1, 2"#.to_string(),
        format!("{}1{}", "[".repeat(150), "]".repeat(150)),
        over_bytes,
        over_structure,
    ] {
        assert_eq!(rendered(&s), s);
    }
}

/// Numbers and ids in a tool result that is JSON text but not a list of content parts stay
/// findable in Search exactly as on main, word for word.
#[test]
fn search_finds_number_words_in_plain_json_results() {
    let a = archive();
    let mut b = batch(2, 1, "p");
    for (call, output) in [
        ("c1", r#"[{"item":"tea","price":19.90}]"#),
        ("c2", r#"[{"v":1.50}]"#),
        ("c3", r#"[{"id":123456789012345678901234567890}]"#),
    ] {
        b.sessions[0].messages[1].blocks.push(ContentBlock::ToolResult {
            call_id: call.into(),
            output: serde_json::json!(output),
            is_error: None,
        });
    }
    a.import_batch(&b).unwrap();
    for word in ["19.90", "1.50", "123456789012345678901234567890", "tea"] {
        assert_eq!(hits(&a, word), 1, "{word}");
    }
}

fn multiline_tool() -> ImportBatch {
    tool_batch("p")
}

fn tool_batch(profile: &str) -> ImportBatch {
    let mut b = batch(2, 1, profile);
    b.sessions[0].messages[1].blocks.push(ContentBlock::ToolCall {
        call_id: "c".into(),
        native_id: Some("c".into()),
        name: "Bash".into(),
        input: serde_json::json!({"command": "echo first\nzebraflag --help"}),
        files: vec![],
    });
    b.sessions[0].messages[1].blocks.push(ContentBlock::ToolResult {
        call_id: "c".into(),
        output: serde_json::json!({"lines": ["first\tnestedword"]}),
        is_error: None,
    });
    b
}

fn old_search(profiles: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    for profile in profiles {
        a.import_batch(&tool_batch(profile)).unwrap();
    }
    drop(a);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE old_rows(rowid INTEGER PRIMARY KEY, session_id TEXT NOT NULL, message_id TEXT NOT NULL);
         INSERT INTO old_rows SELECT rowid,session_id,message_id FROM search_rows;
         DROP TABLE search_rows;
         ALTER TABLE old_rows RENAME TO search_rows;
         CREATE INDEX idx_cf_search_session ON search_rows(session_id);
         UPDATE search_index SET text='nzebraflag' WHERE block_index=1;",
    ).unwrap();
    (dir, path)
}

#[test]
fn search_upgrade_skips_unreadable_session() {
    let (_dir, path) = old_search(&["p", "q"]);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE messages SET payload=json_set(payload,'$.unknown',42)
                      WHERE session_id=(SELECT min(id) FROM sessions);").unwrap();
    let a = Archive::open(&path).unwrap();
    assert_eq!(hits(&a, "nzebraflag"), 2);
    a.refresh_search(|| false).unwrap();
    assert_eq!((hits(&a, "nzebraflag"), hits(&a, "zebraflag")), (1, 1));
    db.execute_batch("UPDATE messages SET payload=json_remove(payload,'$.unknown');").unwrap();
    Archive::open(&path).unwrap().refresh_search(|| false).unwrap();
    assert_eq!(hits(&a, "zebraflag"), 2);
}

#[test]
fn search_upgrade_stops_inside_one_session_and_resumes_only_unfinished_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    let mut b = batch(48, 1, "large");
    for m in &mut b.sessions[0].messages {
        m.blocks = vec![ContentBlock::ToolResult {
            call_id: m.id.clone(),
            output: serde_json::json!({"line": "shared\nnewword"}),
            is_error: None,
        }];
    }
    a.import_batch(&b).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE search_index SET text='shared oldword';").unwrap();
    let count = |word| a.search(word, &SearchFilter { limit: Some(100), ..Default::default() }).unwrap().len();
    a.refresh_search(|| count("newword") > 0).unwrap();
    let done = count("newword");
    assert!((1..48).contains(&done), "stopped after {done} of 48 rows");
    assert_eq!(count("oldword"), 48 - done);
    assert_eq!(count("shared"), 48);
    db.execute_batch("CREATE TRIGGER keep_done BEFORE UPDATE ON search_rows WHEN OLD.text_version=4
                      BEGIN SELECT RAISE(ABORT,'already done'); END;
                      CREATE TRIGGER keep_row BEFORE DELETE ON search_rows
                      BEGIN SELECT RAISE(ABORT,'whole session rewrite'); END;").unwrap();
    Archive::open(&path).unwrap().refresh_search(|| false).unwrap();
    assert_eq!((count("newword"), count("oldword"), count("shared")), (48, 0, 48));
}

#[test]
fn search_upgrade_gives_an_oversized_hit_its_own_step() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = Archive::open(&path).unwrap();
    a.register_agent(&agent("test")).unwrap();
    let mut b = batch(3, 1, "large");
    for m in &mut b.sessions[0].messages {
        m.blocks = vec![ContentBlock::ToolResult {
            call_id: m.id.clone(),
            output: serde_json::json!(format!("newword {}", "abc ".repeat(20_000))),
            is_error: None,
        }];
    }
    a.import_batch(&b).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("UPDATE search_index SET text='oldword';").unwrap();
    a.refresh_search(|| hits(&a, "newword") > 0).unwrap();
    assert_eq!((hits(&a, "newword"), hits(&a, "oldword")), (1, 2));
    a.refresh_search(|| false).unwrap();
    assert_eq!(hits(&a, "newword"), 3);
}

#[test]
fn search_upgrade_stops_and_resumes_between_sessions() {
    let (_dir, path) = old_search(&["p", "q", "r"]);
    let a = Archive::open(&path).unwrap();
    assert_eq!(hits(&a, "nzebraflag"), 3);
    a.refresh_search(|| hits(&a, "zebraflag") == 1).unwrap();
    assert_eq!((hits(&a, "zebraflag"), hits(&a, "nzebraflag")), (1, 2));
    drop(a);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER no_repeat BEFORE UPDATE ON search_rows WHEN OLD.text_version=4
                      BEGIN SELECT RAISE(ABORT, 'repeated session'); END;").unwrap();
    let reopened = Archive::open(&path).unwrap();
    reopened.refresh_search(|| false).unwrap();
    assert_eq!(hits(&reopened, "zebraflag"), 3);
}

#[test]
fn search_upgrade_allows_another_copy_to_open_search_and_import_between_sessions() {
    let (_dir, path) = old_search(&["p", "q"]);
    let a = Archive::open(&path).unwrap();
    assert_eq!(hits(&a, "nzebraflag"), 2);
    let mut imported = false;
    a.refresh_search(|| {
        if !imported && hits(&a, "zebraflag") == 1 {
            // The worker cannot resume until the other copy has finished. Even a
            // zero busy timeout must work, irrespective of the machine's speed.
            let writer = rusqlite::Connection::open(&path).unwrap();
            writer.busy_timeout(std::time::Duration::ZERO).unwrap();
            writer.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
            let other = Archive::open(&path).unwrap();
            assert_eq!((hits(&other, "zebraflag"), hits(&other, "nzebraflag")), (1, 1));
            other.import_batch(&batch(1, 1, "late")).unwrap();
            imported = true;
        }
        false
    }).unwrap();
    assert!(imported);
    assert_eq!(hits(&a, "zebraflag"), 2);
    assert_eq!(hits(&a, "canary1"), 3);
}

#[test]
fn search_upgrade_locked_schema_does_not_block_open_or_require_a_marker_for_import() {
    let (_dir, path) = old_search(&["p"]);
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let a = Archive::open(&path).unwrap();
    assert_eq!(hits(&a, "nzebraflag"), 1);
    writer.execute_batch("ROLLBACK;").unwrap();
    a.import_batch(&batch(1, 1, "ordinary")).unwrap();
    writer.execute_batch("CREATE TRIGGER keep_ordinary BEFORE DELETE ON search_rows
        WHEN OLD.session_id=(SELECT session_id FROM messages GROUP BY session_id HAVING count(*)=1)
        BEGIN SELECT RAISE(ABORT, 'rewriting an ordinary session'); END;").unwrap();
    a.refresh_search(|| false).unwrap();
    assert_eq!(hits(&a, "zebraflag"), 1);
    assert_eq!(writer.query_row("SELECT count(*) FROM search_rows WHERE text_version=4",
                               [], |r| r.get::<_, i64>(0)).unwrap(), 5);
}

#[test]
fn search_upgrade_retries_once_and_accepts_older_writers() {
    let (_dir, path) = old_search(&["p"]);
    let b = multiline_tool();

    // Fail the marker write after the new text has been written.
    let sql = |s: &str| rusqlite::Connection::open(&path).unwrap().execute_batch(s).unwrap();
    let interrupt = "CREATE TRIGGER interrupt_build BEFORE UPDATE ON search_rows WHEN OLD.rowid IN
                     (SELECT rowid FROM search_index WHERE search_index MATCH 'zebraflag')
                     BEGIN SELECT RAISE(ABORT, 'interrupted'); END;";
    sql(interrupt);
    let a = Archive::open(&path).unwrap();
    assert_eq!(hits(&a, "nzebraflag"), 1);
    assert!(a.refresh_search(|| false).unwrap_err().to_string().contains("interrupted"));
    drop(a);
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db.query_row(
        "SELECT count(*) FROM search_index WHERE search_index MATCH 'nzebraflag'", [], |r| r.get(0)
    ).unwrap();
    assert_eq!(count, 1, "the previous index survived the interruption");
    drop(db);
    sql("DROP TRIGGER interrupt_build;");

    let check = || {
        let a = Archive::open(&path).unwrap();
        a.refresh_search(|| false).unwrap();
        assert_eq!(a.schema_version().unwrap(), 5);
        assert_eq!(a.stats().unwrap().search_rows, 4);
        assert_eq!(a.search("zebraflag", &SearchFilter::default()).unwrap().len(), 1);
        assert!(a.search("nzebraflag", &SearchFilter::default()).unwrap().is_empty());
        assert_eq!(a.session_messages(&b.sessions[0].session.id).unwrap(), b.sessions[0].messages);
        assert!(!a.import_batch(&b).unwrap().applied);
    };
    check();
    sql(interrupt);
    check(); // A second pass must not reindex a second time.
    sql("DROP TRIGGER interrupt_build;
         UPDATE search_index SET text='nzebraflag' WHERE block_index=1;
         INSERT OR REPLACE INTO search_rows(rowid,session_id,message_id)
         SELECT rowid,session_id,message_id FROM search_index WHERE block_index=1;");
    check();
    sql("UPDATE search_index SET text='nzebraflag' WHERE block_index=1;
         UPDATE search_rows SET text_version=1;");
    check(); // A build that indexed JSON string arguments before decoding them.
}

#[test]
fn projects_of_an_agent_are_listed_once() {
    let a = archive();
    for (profile, root) in [("p", Some("/x/one")), ("q", Some("/x/one")), ("r", Some("/x/two")), ("s", None)] {
        let mut b = batch(1, 1, profile);
        b.sessions[0].session.project_root = root.map(Into::into);
        a.import_batch(&b).unwrap();
    }
    let mut projects = a.projects_of_agent("test").unwrap();
    projects.sort();
    assert_eq!(projects, ["/x/one", "/x/two"]);
    assert!(a.projects_of_agent("nobody").unwrap().is_empty());
}

/// Sessions of two agents in two projects. Many hits are equal, so that their order comes from the session, message and block.
fn many_hits(path: &std::path::Path) -> Archive {
    let a = Archive::open(path).unwrap();
    for (n, name) in ["one", "two"].into_iter().enumerate() {
        a.register_agent(&agent(name)).unwrap();
        for s in 0..6i64 {
            let mut b = batch(8, 1, &format!("/{name}/{s}"));
            b.source.adapter_id = name.into();
            let session = &mut b.sessions[0].session;
            session.agent_id = name.into();
            session.project_root = Some(if s % 2 == 0 { "/even" } else { "/odd" }.into());
            // Two sessions begin at the same time and one has no time.
            session.started_at = (s > 0).then_some(1_700_000_000_000 + s / 2 * 1_000_000);
            session.provenance = b.source.clone();
            for (m, message) in b.sessions[0].messages.iter_mut().enumerate() {
                let m = m as i64;
                message.at = (m != 3).then_some(1_700_000_000_000 + s / 2 * 1_000_000 + m * 300_000);
                let text = format!("lantern {}{}", "lantern ".repeat((m % 3) as usize), if m == n as i64 { "rare" } else { "fixture" });
                message.blocks = vec![ContentBlock::Text { text: text.clone() }, ContentBlock::Text { text }];
            }
            assert!(a.import_batch(&b).unwrap().applied);
        }
    }
    a
}

/// Every filter alone and together. The dates cut through sessions, and hits without a time are in the archive.
fn filters() -> Vec<SearchFilter> {
    let (from, to) = (1_700_001_000_000 + 600_000, 1_700_002_000_000 + 900_000);
    let mut all = vec![];
    for agent in [None, Some("one".to_string())] {
        for project in [None, Some("/odd".to_string()), Some("/none".to_string())] {
            for (from, to) in [(None, None), (Some(from), None), (None, Some(to)), (Some(from), Some(to))] {
                all.push(SearchFilter { agent: agent.clone(), project: project.clone(), from, to, ..Default::default() });
            }
        }
    }
    all
}

#[test]
fn search_gives_the_same_pages_as_sorting_every_hit() {
    let dir = tempfile::tempdir().unwrap();
    let a = many_hits(&dir.path().join("archive.db"));
    let db = rusqlite::Connection::open(dir.path().join("archive.db")).unwrap();
    let mut sorted = db.prepare(&format!(
        "SELECT session_id,seq,block_index,at,snippet(search_index,0,'{HIT_START}','{HIT_END}',' ... ',12),-bm25(search_index)
         FROM search_index WHERE search_index MATCH ?1 AND (?2 IS NULL OR agent_id=?2) AND (?3 IS NULL OR project_root=?3)
           AND (?4 IS NULL OR at>=?4) AND (?5 IS NULL OR at<=?5)
         ORDER BY bm25(search_index),session_id,seq,block_index")).unwrap();
    for query in ["lantern", "rare", "lantern fixture", "missing"] {
        for f in filters() {
            let want: Vec<(String, u32, u32, Option<i64>, String, f64)> = sorted
                .query_map(rusqlite::params![query, f.agent, f.project, f.from, f.to], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                }).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            for (limit, offset) in [(201, 0), (7, 0), (7, 5), (1, 500)] {
                let page = SearchFilter { limit: Some(limit), offset: Some(offset), ..f.clone() };
                let found = a.search_hits(query, &page).unwrap();
                let got: Vec<_> = found.hits.into_iter()
                    .map(|h| (h.session_id, h.seq, h.block_index, h.at, h.snippet, h.score)).collect();
                let want: Vec<_> = want.iter().skip(offset as usize).take(limit as usize).cloned().collect();
                assert!(!found.newest_first);
                assert_eq!(got, want, "{query} {page:?}");
            }
        }
    }
}

#[test]
fn too_many_hits_to_rank_come_newest_first_and_are_the_same_hits() {
    let dir = tempfile::tempdir().unwrap();
    let a = many_hits(&dir.path().join("archive.db"));
    for f in filters() {
        let all = SearchFilter { limit: Some(201), ..f.clone() };
        let ranked = a.search_ranking("lantern", &all, 192).unwrap();
        assert!(!ranked.newest_first, "all 192 hits are ranked");
        let listed = a.search_ranking("lantern", &all, 191).unwrap();
        assert!(listed.newest_first);
        let place = |h: &SearchResult| {
            let started = a.get_session(&h.session_id).unwrap().unwrap().started_at;
            (std::cmp::Reverse(started), h.session_id.clone(), std::cmp::Reverse((h.seq, h.block_index)))
        };
        let mut same = ranked.hits;
        same.sort_by_key(place);
        assert_eq!(listed.hits.iter().map(place).collect::<Vec<_>>(), same.iter().map(place).collect::<Vec<_>>(), "{f:?}");
        for (listed, ranked) in listed.hits.iter().zip(&same) {
            assert_eq!((&listed.message_id, listed.at, &listed.snippet), (&ranked.message_id, ranked.at, &ranked.snippet));
        }
        let page = SearchFilter { limit: Some(5), offset: Some(3), ..f };
        let want: Vec<_> = listed.hits.into_iter().skip(3).take(5).collect();
        assert_eq!(a.search_ranking("lantern", &page, 191).unwrap().hits, want);
    }
}

#[test]
fn a_search_reads_only_the_rows_of_its_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.db");
    let a = many_hits(&path);
    let page = SearchFilter { limit: Some(5), ..Default::default() };
    let first = a.search("lantern", &page).unwrap();
    a.read_lengths().unwrap();
    let newest = a.search_ranking("lantern", &page, 0).unwrap().hits;
    // Reading any other row is an error now.
    let shown: Vec<String> = first.iter().chain(&newest).map(|h| format!("'{}'", h.message_id)).collect();
    rusqlite::Connection::open(&path).unwrap().execute(&format!(
        "DELETE FROM search_index_content WHERE id IN (SELECT rowid FROM search_rows WHERE message_id NOT IN ({}))",
        shown.join(",")), []).unwrap();
    assert_eq!(a.search("lantern", &page).unwrap(), first);
    assert_eq!(a.search_ranking("lantern", &page, 0).unwrap().hits, newest);
}

#[test]
fn projects_are_every_known_root_with_its_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let a = many_hits(&dir.path().join("archive.db"));
    let mut without = batch(1, 1, "/one/none");
    without.sessions[0].session.project_root = None;
    without.sessions[0].session.agent_id = "one".into();
    without.source.adapter_id = "one".into();
    without.sessions[0].session.provenance = without.source.clone();
    assert!(a.import_batch(&without).unwrap().applied);
    let found: Vec<_> = a.projects().unwrap().into_iter().map(|p| (p.root, p.sessions)).collect();
    assert_eq!(found, [("/even".to_string(), 6), ("/odd".to_string(), 6)]);
}

#[test]
fn session_heads_are_what_the_records_say() {
    let dir = tempfile::tempdir().unwrap();
    let a = many_hits(&dir.path().join("archive.db"));
    let sessions = a.sessions_query(&SessionFilter::default()).unwrap().items;
    let mut ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    ids.push("missing");
    let heads = a.session_heads(&ids).unwrap();
    assert_eq!((sessions.len(), heads.len()), (12, 12));
    for s in sessions {
        let head = &heads[&s.id];
        assert_eq!((&head.agent_id, &head.project_root, &head.title, head.started_at),
            (&s.agent_id, &s.project_root, &s.title, s.started_at));
    }
}
