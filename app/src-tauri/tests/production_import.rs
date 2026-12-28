#[path = "../src/importer.rs"]
mod importer;
#[path = "../src/archive_api.rs"]
mod archive_api;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::tempdir;

use armillary_model::stable_id;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::env::{MockEnvironment, MockFileSystem, SystemFileSystem, TargetOs};
use orrery_adapters::path_expansion::expand_path;
use orrery_archive::{Archive, SessionFilter};

use importer::{discover_targets, Importer};

fn repo_fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// Helper to stage real-layout HOME folders mimicking multiple agents:
/// - claude-code: ~/.claude/projects/my-web-app/session-001.jsonl
/// - codex-cli: ~/.codex/sessions/2026/10/12/rollout-2026-10-12T14-00-00-abc123.jsonl
/// - antigravity-cli: ~/.gemini/antigravity-cli/history.jsonl
/// - amp: ~/.local/share/amp/threads/T-0f3a9c2e-88d5-4c7f-9d21-7be3a1e5c4f9.json
/// - crush: ~/.local/share/crush/crush.db
fn setup_fake_home() -> (tempfile::TempDir, PathBuf, MockEnvironment) {
    let tmp = tempdir().unwrap();
    // Canonicalize home so glob matching matches canonicalized WalkDir paths
    let home = tmp.path().canonicalize().unwrap();
    let home_str = home.to_str().unwrap();

    // 1. Claude Code
    let claude_projects = home.join(".claude/projects/my-web-app");
    fs::create_dir_all(&claude_projects).unwrap();
    fs::copy(
        repo_fixtures().join("claude-code/projects/my-web-app/session-001.jsonl"),
        claude_projects.join("session-001.jsonl"),
    )
    .unwrap();

    // 2. Codex CLI
    let codex_sessions = home.join(".codex/sessions/2026/10/12");
    fs::create_dir_all(&codex_sessions).unwrap();
    fs::copy(
        repo_fixtures().join("codex-cli/sessions/2026/10/12/rollout-2026-10-12T14-00-00-abc123.jsonl"),
        codex_sessions.join("rollout-2026-10-12T14-00-00-abc123.jsonl"),
    )
    .unwrap();

    // 3. Antigravity CLI
    let antigravity_dir = home.join(".gemini/antigravity-cli");
    fs::create_dir_all(&antigravity_dir).unwrap();
    fs::copy(
        repo_fixtures().join("antigravity-cli/history.jsonl"),
        antigravity_dir.join("history.jsonl"),
    )
    .unwrap();
    let brain_dir = antigravity_dir.join("brain");
    importer::testutil::copy_dir_recursive(&repo_fixtures().join("antigravity-cli/brain"), &brain_dir);

    // 4. Amp
    let amp_threads = home.join(".local/share/amp/threads");
    fs::create_dir_all(&amp_threads).unwrap();
    fs::copy(
        repo_fixtures().join("amp/threads/T-0f3a9c2e-88d5-4c7f-9d21-7be3a1e5c4f9.json"),
        amp_threads.join("T-0f3a9c2e-88d5-4c7f-9d21-7be3a1e5c4f9.json"),
    )
    .unwrap();

    // 5. Crush
    let crush_dir = home.join(".local/share/crush");
    fs::create_dir_all(&crush_dir).unwrap();
    fs::copy(
        repo_fixtures().join("crush/.crush/crush.db"),
        crush_dir.join("crush.db"),
    )
    .unwrap();

    let env = MockEnvironment::new(TargetOs::current(), home_str);
    (tmp, home, env)
}

#[test]
fn test_all_23_history_adapters_are_wired() {
    let adapters = importer::builtin_adapters();
    let history_adapters: Vec<String> = adapters
        .iter()
        .filter(|a| !a.history_sources.is_empty())
        .map(|a| a.id.clone())
        .collect();

    // SPEC section 4/5: All 23 adapters with history must be wired
    assert_eq!(
        history_adapters.len(),
        23,
        "All 23 adapters with history must be wired in builtin_adapters, got {:?}",
        history_adapters
    );

    let expected_23 = [
        "aider", "amp", "antigravity-cli", "claude-code", "cline", "codex-cli",
        "continue", "crush", "cursor-cli", "factory-droid", "gemini-cli",
        "github-copilot-cli", "goose", "hermes-agent-cli", "iflow-cli",
        "kilo-code", "kimi-code-cli", "open-interpreter", "opencode",
        "qoder-cli", "qwen-code", "roo-code", "t3-code",
    ];

    for expected in &expected_23 {
        assert!(
            history_adapters.contains(&expected.to_string()),
            "Missing history adapter: {}",
            expected
        );
    }
}

#[test]
fn test_production_importer_real_store_identities_and_counts() {
    let (_tmp, _home, env) = setup_fake_home();
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    assert!(
        targets.len() >= 5,
        "discover_targets should find at least the 5 staged agents in fake home, found: {:?}",
        targets.iter().map(|t| &t.adapter.id).collect::<Vec<_>>()
    );

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());

    let summary = importer.run(&targets, None, &|_| {}).expect("importer run should succeed");
    assert!(summary.adapters >= 5, "at least 5 adapters should be imported");
    assert!(summary.sessions >= 5, "at least 5 sessions should be imported");
    assert!(summary.messages > 0, "messages should be imported");

    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert!(page.total >= 5, "archive should contain at least 5 sessions");

    for session in &page.items {
        let store = &session.provenance.store;

        // CRITICAL CONTRACT ASSERTION: Never use synthetic store identities in production
        assert!(
            !store.canonical_root.starts_with("fixture://"),
            "store canonical_root must be a real path, not fixture://: {}",
            store.canonical_root
        );
        assert_eq!(
            store.profile_id, "default",
            "store profile_id must be 'default' in production, not 'synthetic'"
        );
        assert!(
            !session.provenance.file_identity.starts_with("synthetic"),
            "file_identity must be a real device:inode identity, not synthetic: {}",
            session.provenance.file_identity
        );

        let expected_store_id = stable_id("store", &[&store.namespace, &store.canonical_root, &store.profile_id]);
        assert_eq!(store.id, expected_store_id, "store id must follow CONTRACT.md formula");
    }
}

#[test]
fn test_production_importer_idempotent_reimport() {
    let (_tmp, _home, env) = setup_fake_home();
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());

    // First import
    let sum1 = importer.run(&targets, None, &|_| {}).unwrap();
    let total_sessions_1 = archive.sessions_query(&SessionFilter::default()).unwrap().total;
    assert_eq!(sum1.sessions, total_sessions_1 as u32);

    // Second import (idempotent replay)
    let sum2 = importer.run(&targets, None, &|_| {}).unwrap();
    let total_sessions_2 = archive.sessions_query(&SessionFilter::default()).unwrap().total;

    assert_eq!(total_sessions_1, total_sessions_2, "idempotent import must not duplicate sessions");
    assert_eq!(sum2.sessions, sum1.sessions, "replay returns the count of verified sessions");
}

#[test]
fn test_production_importer_incremental_reimport_after_append() {
    let (_tmp, home, env) = setup_fake_home();
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());

    // First import
    importer.run(&targets, Some("claude-code"), &|_| {}).unwrap();

    let page1 = archive.sessions_query(&SessionFilter {
        agent: Some("claude-code".into()),
        ..Default::default()
    }).unwrap();
    assert_eq!(page1.items.len(), 1);
    let original_session = &page1.items[0];
    let original_messages = archive.session_messages(&original_session.id).unwrap().len();

    let checkpoint1 = archive.source_checkpoint(&original_session.provenance.key()).unwrap().unwrap();
    assert_eq!(checkpoint1.checkpoint.revision, 1);

    // Append new valid user turn to claude-code session-001.jsonl
    let session_file = home.join(".claude/projects/my-web-app/session-001.jsonl");
    let append_line = r#"{"type":"user","uuid":"u999","sessionId":"claude-sess-alpha-001","timestamp":"2026-10-12T14:15:00.000Z","cwd":"/Users/developer/code/my-web-app","message":{"role":"user","content":[{"type":"text","text":"incremental turn appended"}]}}"#;
    use std::io::Write;
    let mut f = fs::OpenOptions::new().append(true).open(&session_file).unwrap();
    f.write_all(append_line.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();
    f.flush().unwrap();

    // Re-run importer
    importer.run(&targets, Some("claude-code"), &|_| {}).unwrap();

    let page2 = archive.sessions_query(&SessionFilter {
        agent: Some("claude-code".into()),
        ..Default::default()
    }).unwrap();
    assert_eq!(page2.items.len(), 1, "session count must remain 1 (incremental upsert)");
    let updated_session = &page2.items[0];
    let new_messages = archive.session_messages(&updated_session.id).unwrap().len();
    assert_eq!(new_messages, original_messages + 1, "message count must increment by 1");

    let checkpoint2 = archive.source_checkpoint(&original_session.provenance.key()).unwrap().unwrap();
    assert_eq!(checkpoint2.checkpoint.revision, 2, "revision must advance on incremental append");
}

#[test]
fn test_production_importer_incomplete_read_keeps_old_data() {
    let (_tmp, home, env) = setup_fake_home();
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());

    // First import
    importer.run(&targets, Some("claude-code"), &|_| {}).unwrap();
    let page1 = archive.sessions_query(&SessionFilter {
        agent: Some("claude-code".into()),
        ..Default::default()
    }).unwrap();
    let original_session = &page1.items[0];
    let original_messages = archive.session_messages(&original_session.id).unwrap().len();

    // Append corrupted line to session file
    let session_file = home.join(".claude/projects/my-web-app/session-001.jsonl");
    use std::io::Write;
    let mut f = fs::OpenOptions::new().append(true).open(&session_file).unwrap();
    f.write_all(b"{\"type\":\"user\",corrupted_invalid_json\n").unwrap();
    f.flush().unwrap();

    // Re-run importer
    let _ = importer.run(&targets, Some("claude-code"), &|_| {});

    // Old data must be preserved in archive
    let page2 = archive.sessions_query(&SessionFilter {
        agent: Some("claude-code".into()),
        ..Default::default()
    }).unwrap();
    assert_eq!(page2.items.len(), 1);
    let after_messages = archive.session_messages(&original_session.id).unwrap().len();
    assert_eq!(after_messages, original_messages, "messages preserved on read failure");

    // Diagnostics recorded
    let diags = archive.diagnostics(&original_session.provenance.key()).unwrap();
    assert!(!diags.is_empty(), "diagnostic recorded for incomplete/failed read");
}

const ALL_23_HISTORY_ADAPTERS: &[(&str, u32, usize)] = &[
    ("aider", 2, 13),
    ("amp", 1, 2),
    ("antigravity-cli", 1, 2),
    ("claude-code", 1, 4),
    ("cline", 1, 2),
    ("codex-cli", 1, 3),
    ("continue", 1, 2),
    ("crush", 1, 2),
    ("cursor-cli", 1, 2),
    ("factory-droid", 1, 3),
    ("gemini-cli", 1, 3),
    ("github-copilot-cli", 1, 4),
    ("goose", 3, 6),
    ("hermes-agent-cli", 1, 2),
    ("iflow-cli", 2, 9),
    ("kilo-code", 1, 2),
    ("kimi-code-cli", 1, 5),
    ("open-interpreter", 1, 3),
    ("opencode", 1, 2),
    ("qoder-cli", 2, 6),
    ("qwen-code", 1, 2),
    ("roo-code", 1, 2),
    ("t3-code", 1, 5),
];

fn stage_adapter_real_layout(home: &Path, adapter_id: &str, os: TargetOs) {
    let fix = repo_fixtures().join(adapter_id);
    assert!(fix.is_dir(), "fixture directory must exist for {}", adapter_id);
    match adapter_id {
        "claude-code" => {
            let dir = home.join(".claude/projects/my-web-app");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(
                fix.join("projects/my-web-app/session-001.jsonl"),
                dir.join("session-001.jsonl"),
            )
            .unwrap();
        }
        "codex-cli" => {
            let dir = home.join(".codex/sessions/2026/10/12");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(
                fix.join("sessions/2026/10/12/rollout-2026-10-12T14-00-00-abc123.jsonl"),
                dir.join("rollout-2026-10-12T14-00-00-abc123.jsonl"),
            )
            .unwrap();
        }
        "antigravity-cli" => {
            let dir = home.join(".gemini/antigravity-cli");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(fix.join("history.jsonl"), dir.join("history.jsonl")).unwrap();
            let brain = fix.join("brain");
            if brain.is_dir() {
                importer::testutil::copy_dir_recursive(&brain, &dir.join("brain"));
            }
        }
        "amp" => {
            let dir = home.join(".local/share/amp/threads");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(
                fix.join("threads/T-0f3a9c2e-88d5-4c7f-9d21-7be3a1e5c4f9.json"),
                dir.join("T-0f3a9c2e-88d5-4c7f-9d21-7be3a1e5c4f9.json"),
            )
            .unwrap();
        }
        "crush" => {
            let dir = home.join(".local/share/crush");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(fix.join(".crush/crush.db"), dir.join("crush.db")).unwrap();
        }
        "aider" => {
            // aider writes its history into each project folder, so there is no fixed global
            // store to find; the adapter looks in ~/.aider (a configured history location).
            let dir = home.join(".aider");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("etl-sandbox"), &dir);
        }
        "kimi-code-cli" => {
            let dir = home.join(".kimi-code/sessions");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("sessions"), &dir);
        }
        "qoder-cli" => {
            let dir = home.join(".qoder/projects");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("projects"), &dir);
        }
        "hermes-agent-cli" => {
            let dir = home.join(".hermes");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(fix.join("state.db"), dir.join("state.db")).unwrap();
            if fix.join("config.yaml").exists() {
                fs::copy(fix.join("config.yaml"), dir.join("config.yaml")).unwrap();
            }
        }
        "cline" => {
            let dir = home.join(".cline/data/sessions");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("sessions"), &dir);
        }
        "roo-code" => {
            let rel = match os {
                TargetOs::Macos => "Library/Application Support/Code/User/globalStorage/rooveterinaryinc.roo-cline/tasks",
                TargetOs::Linux => ".config/Code/User/globalStorage/rooveterinaryinc.roo-cline/tasks",
                TargetOs::Windows => "AppData/Roaming/Code/User/globalStorage/rooveterinaryinc.roo-cline/tasks",
            };
            let dir = home.join(rel);
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("tasks"), &dir);
        }
        "kilo-code" => {
            let rel = match os {
                TargetOs::Macos => "Library/Application Support/Code/User/globalStorage/kilocode.kilo-code/tasks",
                TargetOs::Linux => ".config/Code/User/globalStorage/kilocode.kilo-code/tasks",
                TargetOs::Windows => "AppData/Roaming/Code/User/globalStorage/kilocode.kilo-code/tasks",
            };
            let dir = home.join(rel);
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("tasks"), &dir);
        }
        "continue" => {
            let dir = home.join(".continue/sessions");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("sessions"), &dir);
        }
        "opencode" => {
            let dir = home.join(".local/share/opencode");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(fix.join("opencode.db"), dir.join("opencode.db")).unwrap();
        }
        "goose" => {
            let dir = home.join(".local/share/goose/sessions");
            fs::create_dir_all(&dir).unwrap();
            fs::copy(fix.join("sessions/sessions.sqlite"), dir.join("sessions.sqlite")).unwrap();
        }
        "gemini-cli" => {
            let dir = home.join(".gemini/tmp");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("tmp"), &dir);
        }
        "github-copilot-cli" => {
            let dir = home.join(".copilot/session-state");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("session-state"), &dir);
        }
        "qwen-code" => {
            let dir = home.join(".qwen/tmp");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("tmp"), &dir);
        }
        "cursor-cli" => {
            let dir = home.join(".cursor/chats");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("chats"), &dir);
            if fix.join("cli-config.json").exists() {
                fs::copy(fix.join("cli-config.json"), home.join(".cursor/cli-config.json")).unwrap();
            }
        }
        "factory-droid" => {
            let dir = home.join(".factory/sessions");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join("sessions"), &dir);
        }
        "iflow-cli" => {
            let dir = home.join(".iflow/projects");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join(".iflow/projects"), &dir);
        }
        "open-interpreter" => {
            let dir = home.join(".openinterpreter/sessions");
            fs::create_dir_all(&dir).unwrap();
            importer::testutil::copy_dir_recursive(&fix.join(".openinterpreter/sessions"), &dir);
        }
        "t3-code" => {
            importer::testutil::copy_dir_recursive(&fix.join("userdata"), &home.join(".t3/userdata"));
        }
        other => panic!("unknown history adapter: {}", other),
    }
}

#[test]
fn test_real_layout_all_23_history_adapters_together() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let home_str = home.to_str().unwrap();

    let os = TargetOs::current();
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        stage_adapter_real_layout(&home, adapter_id, os);
    }

    let env = MockEnvironment::new(os, home_str);
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    let discovered_ids: Vec<String> = targets.iter().map(|t| t.adapter.id.clone()).collect();
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        assert!(
            discovered_ids.contains(&adapter_id.to_string()),
            "discover_targets must find adapter {} staged at real layout, discovered: {:?}",
            adapter_id,
            discovered_ids
        );
    }
    assert_eq!(
        targets.len(),
        23,
        "all 23 adapters must be discovered in full fake home"
    );

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());

    let summary = importer
        .run_with_env(&targets, None, &env, &|_| {})
        .expect("importer run should succeed for all 23 adapters");

    assert_eq!(summary.adapters, 23, "all 23 adapters must report import completion");
    assert_eq!(summary.sessions, 28, "total sessions must equal 28 (sum of all fixtures)");
    assert_eq!(summary.messages, 86, "total messages must equal 86 (sum of all fixtures)");

    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 28, "archive must contain all 28 sessions");

    for session in &page.items {
        let store = &session.provenance.store;

        assert!(
            !store.canonical_root.starts_with("fixture://"),
            "store canonical_root must be a real path, got: {}",
            store.canonical_root
        );
        assert_eq!(
            store.profile_id, "default",
            "store profile_id must be 'default' in production"
        );
        assert!(
            !session.provenance.file_identity.starts_with("synthetic"),
            "file_identity must be a real file identity: {}",
            session.provenance.file_identity
        );

        let expected_store_id =
            stable_id("store", &[&store.namespace, &store.canonical_root, &store.profile_id]);
        assert_eq!(
            store.id, expected_store_id,
            "store id must conform to CONTRACT.md for adapter {}",
            session.agent_id
        );
    }

    // Idempotent re-import check over all 23 adapters
    let sum2 = importer
        .run_with_env(&targets, None, &env, &|_| {})
        .expect("second import run should succeed");
    let page2 = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(
        page2.total, 28,
        "idempotent import must not duplicate sessions"
    );
    assert_eq!(
        sum2.sessions, summary.sessions,
        "replay returns the exact count of verified sessions"
    );
}

#[test]
fn test_real_layout_every_adapter_individually() {
    let os = TargetOs::current();
    for (adapter_id, expected_sessions, expected_messages) in ALL_23_HISTORY_ADAPTERS {
        let tmp = tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let home_str = home.to_str().unwrap();

        stage_adapter_real_layout(&home, adapter_id, os);

        let env = MockEnvironment::new(os, home_str);
        let fs = SystemFileSystem;
        let targets = discover_targets(&env, &fs);

        let target = targets
            .iter()
            .find(|t| t.adapter.id == *adapter_id)
            .unwrap_or_else(|| {
                panic!(
                    "discover_targets failed to find adapter '{}' at its real layout under {}",
                    adapter_id,
                    home.display()
                )
            });

        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        let summary = importer
            .run_with_env(&[target.clone()], None, &env, &|_| {})
            .unwrap_or_else(|e| {
                panic!("importer failed for adapter '{}': {}", adapter_id, e)
            });

        assert_eq!(
            summary.sessions, *expected_sessions,
            "adapter '{}' session count mismatch",
            adapter_id
        );
        assert_eq!(
            summary.messages as usize, *expected_messages,
            "adapter '{}' message count mismatch",
            adapter_id
        );

        let page = archive
            .sessions_query(&SessionFilter::default())
            .unwrap();
        assert_eq!(
            page.total, *expected_sessions as u64,
            "archive query count mismatch for '{}'",
            adapter_id
        );

        for session in &page.items {
            // T3 Code runs other agents, and its fixture has a thread of Devin.
            let agent = if *adapter_id == "t3-code" { "devin" } else { *adapter_id };
            assert_eq!(session.agent_id, agent);
            assert_eq!(session.provenance.adapter_id, *adapter_id);
            let store = &session.provenance.store;
            assert!(
                !store.canonical_root.starts_with("fixture://"),
                "store canonical_root must be a real path: {}",
                store.canonical_root
            );
            assert_eq!(store.profile_id, "default");
            assert!(!session.provenance.file_identity.starts_with("synthetic"));
            let expected_store_id =
                stable_id("store", &[&store.namespace, &store.canonical_root, &store.profile_id]);
            assert_eq!(store.id, expected_store_id);
        }

        // Idempotent re-import
        let sum2 = importer
            .run_with_env(&[target.clone()], None, &env, &|_| {})
            .unwrap();
        let page2 = archive
            .sessions_query(&SessionFilter::default())
            .unwrap();
        assert_eq!(page2.total, page.total);
        assert_eq!(sum2.sessions, summary.sessions);
    }
}

#[test]
fn test_real_layout_simulated_linux() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let home_str = home.to_str().unwrap();

    let os = TargetOs::Linux;
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        stage_adapter_real_layout(&home, adapter_id, os);
    }

    let env = MockEnvironment::new(os, home_str);
    let fs = SystemFileSystem;
    let targets = discover_targets(&env, &fs);

    let discovered_ids: Vec<String> = targets.iter().map(|t| t.adapter.id.clone()).collect();
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        assert!(
            discovered_ids.contains(&adapter_id.to_string()),
            "Linux simulation: discover_targets must find adapter {}, found: {:?}",
            adapter_id,
            discovered_ids
        );
    }

    let archive = Arc::new(Archive::in_memory().unwrap());
    let importer = Importer::new(archive.clone());
    let summary = importer
        .run_with_env(&targets, None, &env, &|_| {})
        .expect("Linux simulation import should succeed");

    assert_eq!(summary.adapters, 23);
    assert_eq!(summary.sessions, 28);
    assert_eq!(summary.messages, 86);
}

#[test]
fn test_real_layout_simulated_windows_discovery() {
    let env = MockEnvironment::new(TargetOs::Windows, "C:\\Users\\testuser");
    let mut fs = MockFileSystem::new();

    // Stage all 23 history adapters in the mock Windows environment
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        let adapter = importer::builtin_adapters()
            .into_iter()
            .find(|a| a.id == *adapter_id)
            .unwrap_or_else(|| panic!("builtin adapter {} must exist", adapter_id));

        // 1. Detection data folders and config files
        if let Some(paths) = adapter.detection.paths.get("windows") {
            for folder in &paths.data_folders {
                if let Ok(exp) = expand_path(folder, TargetOs::Windows, &env) {
                    fs.add_dir(exp);
                }
            }
            for file in &paths.config_files {
                if let Ok(exp) = expand_path(file, TargetOs::Windows, &env) {
                    fs.add_file(exp, b"{}");
                }
            }
        }

        // 2. History source paths base directories
        for hs in &adapter.history_sources {
            if let Some(paths) = hs.paths.get("windows").or_else(|| hs.paths.get("default")) {
                for pattern in paths {
                    let prefix = pattern.split(['*', '?', '[']).next().unwrap_or(pattern);
                    let base_dir_str = if prefix.ends_with('/') || prefix.ends_with('\\') {
                        prefix.trim_end_matches(['/', '\\'])
                    } else {
                        std::path::Path::new(prefix)
                            .parent()
                            .and_then(|p| p.to_str())
                            .unwrap_or(prefix)
                    };
                    if !base_dir_str.is_empty() {
                        if let Ok(exp) = expand_path(base_dir_str, TargetOs::Windows, &env) {
                            fs.add_dir(exp);
                        }
                    }
                }
            }
        }
    }

    let targets = discover_targets(&env, &fs);
    let discovered_ids: Vec<String> = targets.iter().map(|t| t.adapter.id.clone()).collect();
    for (adapter_id, _, _) in ALL_23_HISTORY_ADAPTERS {
        assert!(
            discovered_ids.contains(&adapter_id.to_string()),
            "Windows simulation: discover_targets must find adapter {}, found: {:?}",
            adapter_id,
            discovered_ids
        );
    }
    assert_eq!(
        targets.len(),
        23,
        "all 23 history adapters must be discovered in simulated Windows environment"
    );
}



/// Puts a new file with the same content in the place of every file under `dir`, as an agent does that
/// saves a new file and renames it, or a backup that is brought back.
fn replace_every_file(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            replace_every_file(&path);
        } else {
            let new = path.with_extension("replacing");
            fs::write(&new, fs::read(&path).unwrap()).unwrap();
            fs::rename(&new, &path).unwrap();
        }
    }
}

#[test]
fn a_replaced_history_file_is_imported_again_for_every_adapter() {
    let os = TargetOs::current();
    let mut refused = Vec::new();
    for (adapter_id, _, expected_messages) in ALL_23_HISTORY_ADAPTERS {
        let tmp = tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        stage_adapter_real_layout(&home, adapter_id, os);
        let env = MockEnvironment::new(os, home.to_str().unwrap());
        let targets = discover_targets(&env, &SystemFileSystem);
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        importer.run_with_env(&targets, Some(adapter_id), &env, &|_| {}).unwrap();
        let usage = |a: &Archive| {
            let page = a.sessions_query(&SessionFilter::default()).unwrap();
            page.items.into_iter().map(|s| (s.id, s.usage.input_tokens, s.usage.output_tokens)).collect::<Vec<_>>()
        };
        let before = usage(&archive);

        replace_every_file(&home);
        let again = importer.run_with_env(&targets, Some(adapter_id), &env, &|_| {}).unwrap();
        let problems = archive.recent_diagnostics(20).unwrap();
        if again.messages as usize != *expected_messages || !problems.is_empty() || usage(&archive) != before {
            refused.push(format!("{adapter_id}: {} messages, {problems:?}", again.messages));
        }
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

#[test]
fn a_codex_session_and_its_fork_are_both_imported() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let dir = home.join(".codex/sessions/2026/10/12");
    fs::create_dir_all(&dir).unwrap();
    let header = |id: &str| format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/work/app"}}}}"#);
    let said = |id: &str| format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"id":"{id}","type":"user_message","content":"{id}"}}}}}}"#);
    fs::write(dir.join("rollout-source.jsonl"), [header("source"), said("i1")].join("\n") + "\n").unwrap();
    // Codex writes the fork's own header first, then a copy of the source's history with its header.
    fs::write(dir.join("rollout-fork.jsonl"), [header("fork"), header("source"), said("i1"), said("i2")].join("\n") + "\n").unwrap();
    let env = MockEnvironment::new(TargetOs::current(), home.to_str().unwrap());
    let targets = discover_targets(&env, &SystemFileSystem);
    let archive = Arc::new(Archive::in_memory().unwrap());
    Importer::new(archive.clone()).run_with_env(&targets, Some("codex-cli"), &env, &|_| {}).unwrap();
    assert!(archive.recent_diagnostics(20).unwrap().is_empty());
    let mut found: Vec<_> = archive.sessions_query(&SessionFilter::default()).unwrap().items.iter()
        .map(|s| (s.native_id.clone().unwrap(), archive.session_messages(&s.id).unwrap().len())).collect();
    found.sort();
    assert_eq!(found, [("fork".to_string(), 2), ("source".to_string(), 1)]);
}

/// One made-up history in a home folder of its own, imported as often as a test asks for.
struct Lab {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    agent: &'static str,
    archive: Arc<Archive>,
}
impl Lab {
    fn empty(agent: &'static str) -> Self {
        let tmp = tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        Self { _tmp: tmp, home, agent, archive: Arc::new(Archive::in_memory().unwrap()) }
    }
    fn staged(agent: &'static str) -> Self {
        let lab = Self::empty(agent);
        stage_adapter_real_layout(&lab.home, agent, TargetOs::current());
        lab
    }
    fn write(&self, path: &str, lines: &[&str]) {
        let path = self.home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }
    /// Imports, and returns what the user would be told went wrong.
    fn import(&self) -> Vec<String> {
        let env = MockEnvironment::new(TargetOs::current(), self.home.to_str().unwrap());
        let targets = discover_targets(&env, &SystemFileSystem);
        let mut problems = Vec::new();
        if let Err(e) = Importer::new(self.archive.clone()).run_with_env(&targets, Some(self.agent), &env, &|_| {}) {
            problems.push(format!("the import stopped: {e}"));
        }
        problems.extend(self.archive.recent_diagnostics(20).unwrap().into_iter().map(|d| format!("{}: {}", d.code, d.message)));
        problems
    }
    /// Each session's native id, number of messages and tokens.
    fn sessions(&self) -> Vec<(String, usize, Option<u64>, Option<u64>)> {
        let page = self.archive.sessions_query(&SessionFilter::default()).unwrap();
        let mut found: Vec<_> = page.items.into_iter()
            .map(|s| {
                let messages = self.archive.session_messages(&s.id).unwrap().len();
                (s.native_id.unwrap_or(s.id), messages, s.usage.input_tokens, s.usage.output_tokens)
            })
            .collect();
        found.sort();
        found
    }
    /// What each `*` of the agent's history paths stands for first: a project, a session or a file.
    fn entries(&self) -> Vec<PathBuf> {
        let env = MockEnvironment::new(TargetOs::current(), self.home.to_str().unwrap());
        let adapter = importer::builtin_adapters().into_iter().find(|a| a.id == self.agent).unwrap();
        let mut found = Vec::new();
        for pattern in adapter.history_sources.iter().filter(|s| s.format != "sqlite").flat_map(|s| s.paths.get("macos").unwrap()) {
            let Some((before, _)) = pattern.split_once('*') else { continue };
            let Some((folder, _)) = before.rsplit_once('/') else { continue };
            let Ok(folder) = expand_path(folder, TargetOs::current(), &env) else { continue };
            found.extend(fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()));
        }
        found.sort();
        found.dedup();
        found
    }
}

fn beside(path: &Path) -> PathBuf {
    let extension = path.extension().map(|e| format!(".{}", e.to_str().unwrap())).unwrap_or_default();
    path.with_file_name(format!("{}-2{extension}", path.file_stem().unwrap().to_str().unwrap()))
}

#[test]
fn a_moved_history_stays_what_it_was_for_every_adapter() {
    let mut wrong = Vec::new();
    for (agent, _, _) in ALL_23_HISTORY_ADAPTERS {
        let lab = Lab::staged(agent);
        assert_eq!(lab.import(), [""; 0], "{agent}");
        let before = lab.sessions();
        for entry in lab.entries() {
            fs::rename(&entry, beside(&entry)).unwrap();
        }
        for run in 1..=2 {
            let problems = lab.import();
            if !problems.is_empty() || lab.sessions() != before {
                wrong.push(format!("{agent}, run {run}: {before:?} became {:?}, {problems:?}", lab.sessions()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_copied_history_adds_nothing_for_every_adapter() {
    let mut wrong = Vec::new();
    for (agent, _, _) in ALL_23_HISTORY_ADAPTERS {
        let lab = Lab::staged(agent);
        lab.import();
        let before = lab.sessions();
        for entry in lab.entries() {
            if entry.is_dir() {
                importer::testutil::copy_dir_recursive(&entry, &beside(&entry));
            } else {
                fs::copy(&entry, beside(&entry)).unwrap();
            }
        }
        for run in 1..=3 {
            let problems = lab.import();
            if !problems.is_empty() || lab.sessions() != before {
                wrong.push(format!("{agent}, run {run}: {before:?} became {:?}, {problems:?}", lab.sessions()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const CLAUDE_USER: &str = r#"{"type":"user","uuid":"ID","sessionId":"SESSION","timestamp":"2026-12-24T15:00:00.000Z","cwd":"/work/app","message":{"role":"user","content":"hello"}}"#;

#[test]
fn a_session_that_is_refused_does_not_keep_out_the_ones_after_it() {
    let lab = Lab::empty("claude-code");
    let line = |session: &str, id: &str| CLAUDE_USER.replace("SESSION", session).replace("ID", id);
    // Two different messages with one id: which of them is the real one cannot be told.
    lab.write(".claude/projects/app/a.jsonl", &[&line("a", "1"), &line("a", "1").replace("hello", "good bye")]);
    lab.write(".claude/projects/app/b.jsonl", &[&line("b", "2")]);
    let problems = lab.import();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("rejected"), "{problems:?}");
    assert_eq!(lab.sessions(), [("b".to_string(), 1, None, None)]);
}

/// A backup that is brought back under another name can be older than the archive, and one of the two files
/// goes on. The agents differ in whether a message has an id of its own.
#[test]
fn a_copy_that_goes_on_takes_the_session_with_it() {
    let start = ["1", "2"].map(|id| CLAUDE_USER.replace("SESSION", "s").replace("ID", id));
    let next = CLAUDE_USER.replace("SESSION", "s").replace("ID", "3");
    let claude = (".claude/projects/app/s.jsonl", ".claude/projects/app-2/s.jsonl");
    let header = r#"{"timestamp":"2026-12-24T15:00:00.000Z","type":"session_meta","payload":{"id":"s","cwd":"/work/app"}}"#;
    let said = |text: &str| format!(r#"{{"timestamp":"2026-12-24T15:00:01.000Z","type":"event_msg","payload":{{"type":"user_message","message":"{text}"}}}}"#);
    let codex = (".codex/sessions/2026/12/24/rollout-s.jsonl", ".codex/sessions/2026/12/25/rollout-s.jsonl");
    let histories = [
        ("claude-code", claude, start.to_vec(), next),
        ("codex-cli", codex, vec![header.to_string(), said("one"), said("two")], said("three")),
    ];
    for (agent, (old, new), lines, next) in histories {
        let lab = Lab::empty(agent);
        let mut lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        lab.write(old, &lines);
        assert_eq!(lab.import(), [""; 0], "{agent}");
        lab.write(new, &lines[..lines.len() - 1]);
        assert_eq!(lab.import(), [""; 0], "{agent}: the older copy");
        assert_eq!(lab.sessions(), [("s".to_string(), 2, None, None)], "{agent}: the older copy");
        lines.push(&next);
        lab.write(new, &lines);
        for run in 1..=2 {
            assert_eq!(lab.import(), [""; 0], "{agent}: the copy goes on, run {run}");
            assert_eq!(lab.sessions(), [("s".to_string(), 3, None, None)], "{agent}: the copy goes on, run {run}");
        }
        let hits = lab.archive.search(if agent == "codex-cli" { "three" } else { "hello" }, &Default::default()).unwrap();
        assert_eq!(hits.len(), if agent == "codex-cli" { 1 } else { 3 }, "{agent}: search finds each message once");
    }
}

/// The file whose name ends with `name`.
fn history_file(lab: &Lab, name: &str) -> PathBuf {
    let mut open = vec![lab.home.clone()];
    while let Some(path) = open.pop() {
        if path.is_dir() {
            open.extend(fs::read_dir(path).unwrap().flatten().map(|e| e.path()));
        } else if path.to_str().unwrap().ends_with(name) {
            return path;
        }
    }
    panic!("{}: no {name}", lab.agent)
}

/// An agent that is stopped, or read, while it writes leaves the first part of a file, or an empty one.
/// The session keeps every message it had, and is as before once the file is whole again.
#[test]
fn a_half_written_file_takes_nothing_from_the_session() {
    let mut wrong = Vec::new();
    for (agent, name) in [
        ("antigravity-cli", "transcript.jsonl"),
        ("cline", ".messages.json"),
        ("continue", ".json"),
        ("kilo-code", "api_conversation_history.json"),
        ("kimi-code-cli", "wire.jsonl"),
        ("roo-code", "api_conversation_history.json"),
        ("aider", ".md"),
        ("amp", ".json"),
        ("claude-code", ".jsonl"),
        ("codex-cli", ".jsonl"),
        ("factory-droid", ".jsonl"),
        ("gemini-cli", ".jsonl"),
        ("github-copilot-cli", ".jsonl"),
        ("iflow-cli", ".jsonl"),
        ("open-interpreter", ".jsonl"),
        ("qoder-cli", ".jsonl"),
        ("qwen-code", ".jsonl"),
    ] {
        // The interface's own log of a task has other messages than the conversation file.
        for cut in ["half", "inside a letter", "empty"] {
            let lab = Lab::staged(agent);
            let path = history_file(&lab, name);
            if agent == "roo-code" || agent == "kilo-code" {
                let ui = path.with_file_name("ui_messages.json");
                let mut log: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(&ui).unwrap()).unwrap();
                log.push(log[1].clone());
                fs::write(&ui, serde_json::to_vec(&log).unwrap()).unwrap();
            }
            assert_eq!(lab.import(), [""; 0], "{agent}");
            let before = lab.sessions();
            let whole = fs::read(&path).unwrap();
            fs::write(&path, match cut {
                "half" => whole[..whole.len() / 2].to_vec(),
                "inside a letter" => [&whole[..], &"🙂".as_bytes()[..2]].concat(),
                _ => Vec::new(),
            })
            .unwrap();
            lab.import();
            // The tokens can be those of an earlier line of the reply that was cut, until it is whole.
            let messages = |sessions: &[(String, usize, Option<u64>, Option<u64>)]| -> Vec<(String, usize)> {
                sessions.iter().map(|s| (s.0.clone(), s.1)).collect()
            };
            if messages(&lab.sessions()) != messages(&before) {
                wrong.push(format!("{agent}, {cut}: {before:?} became {:?}", lab.sessions()));
            }
            fs::write(&path, &whole).unwrap();
            let problems = lab.import();
            if !problems.is_empty() || lab.sessions() != before {
                wrong.push(format!("{agent}, whole after {cut}: {:?}, {problems:?}", lab.sessions()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const STEP: &str = r#"{"type":"USER_INPUT","created_at":"2026-12-24T15:00:0@Z","content":"<USER_REQUEST>step @</USER_REQUEST>"}"#;

#[test]
fn antigravity_reads_each_conversation_on_its_own() {
    let lab = Lab::empty("antigravity-cli");
    let step = |n: u8| STEP.replace('@', &n.to_string());
    let prompt = |id: &str, minute: u8, text: &str| format!(r#"{{"conversationId":"{id}","workspace":"/work/app","display":"{text}","timestamp":"2026-12-24T15:{minute:02}:00Z"}}"#);
    let log = |id: &str, name: &str| format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs/{name}");
    // history.jsonl has a line for every prompt, so also for the ones after the first.
    lab.write(".gemini/antigravity-cli/history.jsonl", &[&prompt("a", 0, "first"), &prompt("a", 30, "thanks"), &prompt("b", 1, "other")]);
    lab.write(&log("a", "transcript.jsonl"), &[&step(1)]);
    lab.write(&log("a", "transcript_full.jsonl"), &[&step(1)]);
    lab.write(&log("b", "transcript.jsonl"), &[&step(1)]);
    assert_eq!(lab.import(), [""; 0]);
    let page = lab.archive.sessions_query(&SessionFilter::default()).unwrap();
    let a = page.items.iter().find(|s| s.native_id.as_deref() == Some("a")).unwrap();
    assert_eq!((a.title.as_deref(), a.project_root.as_deref()), (Some("first"), Some("/work/app")));
    // Only the transcript grows.
    lab.write(&log("a", "transcript.jsonl"), &[&step(1), &step(2), &step(3)]);
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        let counts: Vec<_> = lab.sessions().into_iter().map(|s| (s.0, s.1)).collect();
        assert_eq!(counts, [("a".to_string(), 3), ("b".to_string(), 1)]);
    }
}

#[test]
fn kimi_keeps_the_order_of_several_tool_calls() {
    let lab = Lab::staged("kimi-code-cli");
    let mut lines: Vec<String> = (0..12).map(|i| format!(r#"{{"type":"tool.begin","call_id":"c{i}","name":"Read","args":{{"path":"/f{i}"}}}}"#)).collect();
    lines.push(r#"{"type":"context.append_message","message":{"role":"assistant","content":"ok"}}"#.into());
    fs::write(history_file(&lab, "wire.jsonl"), lines.join("\n") + "\n").unwrap();
    for _ in 0..3 {
        assert_eq!(lab.import(), [""; 0]);
    }
    let session = &lab.archive.sessions_query(&SessionFilter::default()).unwrap().items[0].id;
    let calls: Vec<_> = lab.archive.session_messages(session).unwrap()[0].blocks.iter()
        .filter_map(|b| match b {
            armillary_model::ContentBlock::ToolCall { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(calls, (0..12).map(|i| format!("c{i}")).collect::<Vec<_>>());
}

/// A session as Kimi Code 2 writes it: the log only grows, and state.json is a new file at every change.
struct KimiSession {
    folder: PathBuf,
}
impl KimiSession {
    fn new(lab: &Lab) -> Self {
        let folder = lab.home.join(".kimi-code/sessions/wd_app_0a1b2c3d4e5f/session_1");
        fs::create_dir_all(folder.join("agents/main")).unwrap();
        Self { folder }
    }
    fn log(&self) -> PathBuf {
        self.folder.join("agents/main/wire.jsonl")
    }
    fn replace(path: &Path, text: &str) {
        let new = path.with_extension("tmp");
        fs::write(&new, text).unwrap();
        fs::rename(&new, path).unwrap();
    }
    fn save_state(&self, updated: &serde_json::Value) {
        let state = serde_json::json!({"id": "session_1", "version": 2, "cwd": "/work/app", "createdAt": 1_798_000_000_000_i64,
            "updatedAt": updated, "agents": {}, "custom": {}, "title": "Sort the list"});
        Self::replace(&self.folder.join("state.json"), &state.to_string());
    }
    /// Two turns. The first is cut off while a call runs, and the user goes on.
    fn lines() -> Vec<String> {
        let line = |at: i64, mut v: serde_json::Value| {
            v["time"] = (1_798_000_000_000_i64 + at).into();
            v.to_string() + "\n"
        };
        let message = |at, origin: &str, text: &str| {
            line(at, serde_json::json!({"type": "context.append_message", "agentId": "main", "message": {"role": "user",
                "content": [{"type": "text", "text": text}], "toolCalls": [], "origin": {"kind": origin}}}))
        };
        let step = |at, event: serde_json::Value| line(at, serde_json::json!({"type": "context.append_loop_event", "event": event}));
        let usage = |at, n: u64| {
            line(at, serde_json::json!({"type": "usage.record", "model": "coding",
                "usage": {"inputOther": n, "output": 1, "inputCacheRead": 0, "inputCacheCreation": 0}}))
        };
        use serde_json::json;
        vec![
            line(0, json!({"type": "metadata", "protocol_version": "1.5"})),
            message(1, "user", "sort quillfern"),
            message(2, "injection", "todays date"),
            step(3, json!({"type": "step.begin", "uuid": "s1"})),
            usage(4, 100),
            step(5, json!({"type": "content.part", "stepUuid": "s1", "part": {"type": "text", "text": "I look at it"}})),
            step(6, json!({"type": "tool.call", "stepUuid": "s1", "toolCallId": "c1", "name": "Read", "args": {"path": "a"}})),
            step(7, json!({"type": "tool.call", "stepUuid": "s1", "toolCallId": "c2", "name": "Bash", "args": {"command": "sort a"}})),
            step(8, json!({"type": "tool.result", "toolCallId": "c1", "result": {"output": "b a"}})),
            message(9, "user", "go on"),
            step(10, json!({"type": "step.begin", "uuid": "s2"})),
            usage(11, 200),
            step(12, json!({"type": "tool.call", "stepUuid": "s2", "toolCallId": "c3", "name": "Bash", "args": {"command": "sort a"}})),
            step(13, json!({"type": "tool.result", "toolCallId": "c3", "result": {"output": "no", "isError": true}})),
            step(14, json!({"type": "step.end", "uuid": "s2"})),
            step(15, json!({"type": "step.begin", "uuid": "s3"})),
            step(16, json!({"type": "content.part", "stepUuid": "s3", "part": {"type": "text", "text": "zephyrwick"}})),
            step(17, json!({"type": "step.end", "uuid": "s3"})),
        ]
    }
}

/// What the archive has of the one session: all of it but what depends on the times that the file was read.
fn the_session(archive: &Archive) -> (String, Option<String>, u32, Option<u64>, Option<u64>, Vec<serde_json::Value>) {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items.len(), 1);
    let s = &page.items[0];
    let messages = archive.session_messages(&s.id).unwrap().into_iter()
        .map(|m| serde_json::json!([m.seq, m.role, m.at, m.blocks]))
        .collect();
    (s.id.clone(), s.title.clone(), s.turns, s.usage.input_tokens, s.usage.output_tokens, messages)
}

#[test]
fn a_kimi_session_that_runs_goes_on_at_every_import() {
    let lines = KimiSession::lines();
    // A backup or a repair by Kimi Code itself can also put a new log in the place of the old one.
    for replaced in [false, true] {
        let lab = Lab::empty("kimi-code-cli");
        let kimi = KimiSession::new(&lab);
        // The user has not written anything yet.
        kimi.save_state(&1_798_000_000_000_i64.into());
        assert_eq!(lab.import(), [""; 0]);
        for n in 2..=lines.len() {
            let text = lines[..n].concat();
            // The last line can be half written.
            for text in [&text[..text.len() - 9], &text[..]] {
                if replaced {
                    KimiSession::replace(&kimi.log(), text);
                } else {
                    fs::write(kimi.log(), text).unwrap();
                }
                kimi.save_state(&(1_798_000_000_000_i64 + n as i64).into());
                for _ in 0..2 {
                    assert_eq!(lab.import(), [""; 0], "{n} lines, replaced: {replaced}");
                }
            }
        }
        let grown = the_session(&lab.archive);
        assert_eq!((grown.2, grown.3, grown.4, grown.5.len()), (2, Some(300), Some(2), 10));
        let at_once = Archive::in_memory().map(Arc::new).unwrap();
        let once = Lab { archive: at_once, ..lab };
        assert_eq!(once.import(), [""; 0]);
        assert_eq!(the_session(&once.archive), grown, "replaced: {replaced}");
        assert_eq!(once.archive.search("quillfern", &Default::default()).unwrap().len(), 1);
    }
}

/// Puts into an empty archive what 0.1.8 stored of the session: `messages` with their numbers, read from a
/// state.json that is another file now.
fn import_with_0_1_8(lab: &mut Lab, messages: impl Fn(&armillary_model::Message) -> Option<armillary_model::Message>, usage: bool) {
    assert_eq!(lab.import(), [""; 0]);
    let now = lab.archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0);
    let batch = as_0_1_8_read_it(&lab.archive, now, messages, usage);
    lab.archive = archive_of_0_1_8(lab, &[batch]);
}

/// What 0.1.8 made of a session that `archive` has from this version. It took the last change for the end.
fn as_0_1_8_read_it(
    archive: &Archive,
    mut session: armillary_model::Session,
    messages: impl Fn(&armillary_model::Message) -> Option<armillary_model::Message>,
    usage: bool,
) -> armillary_model::ImportBatch {
    let read = archive.session_messages(&session.id).unwrap();
    session.provenance.adapter_version = "1.1.0".into();
    session.provenance.file_identity = "an earlier state.json".into();
    session.provenance.generation = 1;
    session.provenance.checkpoint.revision = 1;
    session.ended_at = Some(session.started_at.unwrap() + 100_000);
    session.status = "done".into();
    session.completion = Some(armillary_model::Evidence {
        kind: "native_completion".into(),
        detail: "session state updatedAt".into(),
        native_event_id: None,
        at: session.ended_at,
    });
    if !usage {
        session.usage = Default::default();
    }
    let key = session.provenance.key();
    let messages: Vec<_> = read.iter().filter_map(messages).enumerate()
        .map(|(i, mut m)| {
            m.seq = i as u32 + 1;
            m.id = armillary_model::normalized_message_id(&session.id, None, &key, 1, m.seq);
            m
        })
        .collect();
    assert!(!messages.is_empty());
    armillary_model::ImportBatch {
        source: session.provenance.clone(),
        mode: armillary_model::ImportMode::Snapshot,
        read_status: armillary_model::ReadStatus::Complete,
        sessions: vec![armillary_model::NormalizedSession { session, messages }],
        diagnostics: vec![],
        live_updates: vec![],
    }
}

fn archive_of_0_1_8(lab: &Lab, batches: &[armillary_model::ImportBatch]) -> Arc<Archive> {
    let archive = Archive::in_memory().unwrap();
    let agent = importer::builtin_adapters().into_iter().find(|a| a.id == lab.agent).unwrap();
    archive.register_agent(&armillary_model::Agent {
        id: agent.id, name: agent.name, vendor: agent.vendor, family: agent.family, kind: agent.kind,
    }).unwrap();
    for batch in batches {
        assert!(archive.import_batch(batch).unwrap().applied);
    }
    Arc::new(archive)
}

/// All that 0.1.8 found in the files of the newer engine: the prompts, and Kimi Code's own notes as prompts.
fn prompts_of_0_1_8(m: &armillary_model::Message) -> Option<armillary_model::Message> {
    let mut m = m.clone();
    let prompt = m.role == "user" || m.role == "system";
    m.role = "user".into();
    m.at = None;
    prompt.then_some(m)
}

/// The only session's status and end.
fn end_of(lab: &Lab) -> (String, Option<i64>, bool) {
    let s = lab.archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0);
    (s.status, s.ended_at, s.completion.is_some())
}
fn no_end() -> (String, Option<i64>, bool) {
    ("unknown".into(), None, false)
}

/// Kimi Code 0.24 to 0.41 had two engines for the same files. The older one saved the end of a session of the newer
/// one as text, and then 0.1.8 did import it: the prompts, and Kimi Code's own notes as if they were prompts.
#[test]
fn a_kimi_session_that_0_1_8_read_in_part_becomes_whole() {
    let mut lab = Lab::empty("kimi-code-cli");
    let kimi = KimiSession::new(&lab);
    let lines = KimiSession::lines();
    fs::write(kimi.log(), lines.concat()).unwrap();
    kimi.save_state(&"2026-12-23T04:26:40.000Z".into());
    import_with_0_1_8(&mut lab, prompts_of_0_1_8, false);
    assert_eq!((the_session(&lab.archive).5.len(), end_of(&lab).0), (3, "done".into()), "control");

    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        let now = the_session(&lab.archive);
        assert_eq!((now.2, now.3, now.4, now.5.len()), (2, Some(300), Some(2), 10));
        assert_eq!(end_of(&lab), no_end());
        assert_eq!(lab.archive.search("quillfern", &Default::default()).unwrap().len(), 1);
        assert_eq!(lab.archive.search("zephyrwick", &Default::default()).unwrap().len(), 1);
    }
    // And it goes on from there.
    kimi.save_state(&1_798_000_100_000_i64.into());
    let more = lines[1].replace("quillfern", "marrowbine");
    fs::write(kimi.log(), lines.concat() + &more).unwrap();
    assert_eq!(lab.import(), [""; 0]);
    assert_eq!((the_session(&lab.archive).5.len(), end_of(&lab)), (11, no_end()));
}

#[test]
fn what_0_1_8_imported_of_kimi_stays_but_for_the_end() {
    let mut lab = Lab::staged("kimi-code-cli");
    import_with_0_1_8(&mut lab, |m| Some(m.clone()), true);
    let before = the_session(&lab.archive);
    assert_eq!((before.3, before.4, before.5.len()), (Some(19105), Some(311), 5), "control");
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!((the_session(&lab.archive), end_of(&lab)), (before.clone(), no_end()));
    }
    let log = history_file(&lab, "wire.jsonl");
    let more = r#"{"type":"context.append_message","message":{"role":"user","content":"marrowbine"}}"#;
    fs::write(&log, fs::read_to_string(&log).unwrap() + more + "\n").unwrap();
    assert_eq!(lab.import(), [""; 0]);
    let after = the_session(&lab.archive);
    assert_eq!((&after.5[..5], after.5.len(), end_of(&lab)), (&before.5[..], 6, no_end()));
    // A new log file in the place of the old one, which is how an earlier end is carried over.
    KimiSession::replace(&log, &(fs::read_to_string(&log).unwrap() + more + "\n"));
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!((the_session(&lab.archive).5.len(), end_of(&lab)), (7, no_end()));
    }
}

/// The user archives a session and brings it back later. Kimi Code writes a new state.json each time.
#[test]
fn a_kimi_session_that_is_brought_back_is_not_over() {
    let lines = KimiSession::lines();
    for replaced in [false, true] {
        let lab = Lab::empty("kimi-code-cli");
        let kimi = KimiSession::new(&lab);
        let save = |n: usize, archived: bool| {
            if replaced {
                KimiSession::replace(&kimi.log(), &lines[..n].concat());
            } else {
                fs::write(kimi.log(), lines[..n].concat()).unwrap();
            }
            let mut state = serde_json::json!({"id": "session_1", "version": 2, "cwd": "/work/app",
                "createdAt": 1_798_000_000_000_i64, "updatedAt": 1_798_000_000_000_i64 + n as i64});
            if archived {
                state["archived"] = true.into();
                state["archivedAt"] = 1_798_000_000_050_i64.into();
            }
            KimiSession::replace(&kimi.folder.join("state.json"), &state.to_string());
        };
        let over = ("completed".to_string(), Some(1_798_000_000_050), true);
        // Brought back with and without new words, and archived once more.
        for (n, archived) in [(9, false), (9, true), (9, false), (12, true), (14, false), (18, true)] {
            save(n, archived);
            for _ in 0..2 {
                assert_eq!(lab.import(), [""; 0], "{n} lines, archived: {archived}, replaced: {replaced}");
                assert_eq!(end_of(&lab), if archived { over.clone() } else { no_end() }, "{n} lines, replaced: {replaced}");
            }
        }
        assert_eq!(the_session(&lab.archive).5.len(), 10);
    }
}

/// The parent and what Kimi Code's older engine wrote for its fork (writeForkedState): the parent's state.json with
/// other times and a title, so with the parent's `id`, and a copy of the log.
struct KimiFork {
    lab: Lab,
    parent: &'static str,
    fork: &'static str,
}
impl KimiFork {
    /// Session folders have random names, so either can be read first.
    fn both_orders() -> impl Iterator<Item = Self> {
        [("session_aaaaaaaa", "session_bbbbbbbb"), ("session_bbbbbbbb", "session_aaaaaaaa")].into_iter()
            .map(|(parent, fork)| Self { lab: Lab::empty("kimi-code-cli"), parent, fork })
    }
    fn save(&self, name: &str, words: &[&str]) {
        let dir = self.lab.home.join(".kimi-code/sessions/wd_app_0a1b2c3d4e5f").join(name);
        fs::create_dir_all(dir.join("agents/main")).unwrap();
        let mut state = serde_json::json!({"id": self.parent, "version": 2, "cwd": "/work/app", "createdAt": 1_798_000_000_000_i64,
            "updatedAt": 1_798_000_000_009_i64, "title": "Parent"});
        if name == self.fork {
            state["createdAt"] = "2026-12-24T10:00:00.000Z".into();
            state["updatedAt"] = "2026-12-24T10:00:00.000Z".into();
            state["title"] = "Fork: Parent".into();
            state["forkedFrom"] = self.parent.into();
        }
        KimiSession::replace(&dir.join("state.json"), &state.to_string());
        // Prompts and replies in turn.
        let line = |(i, text): (usize, &&str)| {
            let at = 1_798_000_000_000_i64 + i as i64;
            let part = serde_json::json!({"type": "text", "text": text});
            let line = if i % 2 == 0 {
                serde_json::json!({"type": "context.append_message", "time": at, "message": {"role": "user", "content": [part], "origin": {"kind": "user"}}})
            } else {
                serde_json::json!({"type": "context.append_loop_event", "time": at, "event": {"type": "content.part", "part": part}})
            };
            format!("{line}\n")
        };
        KimiSession::replace(&dir.join("agents/main/wire.jsonl"), &words.iter().enumerate().map(line).collect::<String>());
    }
    /// Id, title and words of each session.
    fn sessions(&self) -> Vec<(String, String, Vec<String>)> {
        let page = self.lab.archive.sessions_query(&SessionFilter::default()).unwrap();
        let mut found: Vec<_> = page.items.into_iter()
            .map(|s| {
                let blocks = self.lab.archive.session_messages(&s.id).unwrap().into_iter().flat_map(|m| m.blocks);
                let words = blocks.map(|b| match b {
                    armillary_model::ContentBlock::Text { text } => text,
                    other => panic!("{other:?}"),
                });
                (s.native_id.unwrap(), s.title.unwrap(), words.collect())
            })
            .collect();
        found.sort_by_key(|s| s.0 == self.fork);
        found
    }
    /// The parent and the fork, once each, now and at the next import, and nothing refused.
    fn import_both(&self, parent: &[&str], fork: &[&str]) {
        let expected = [(self.parent, "Parent", parent), (self.fork, "Fork: Parent", fork)]
            .map(|(id, title, words)| (id.to_string(), title.to_string(), words.iter().map(|w| w.to_string()).collect::<Vec<_>>()));
        for _ in 0..2 {
            assert_eq!(self.lab.import(), [""; 0], "parent {}", self.parent);
            assert_eq!(self.sessions(), expected, "parent {}", self.parent);
        }
        for word in ["alphaquestion", "onlyparent", "onlyfork"] {
            let has = |words: &[&str]| usize::from(words.contains(&word));
            assert_eq!(self.lab.archive.search(word, &Default::default()).unwrap().len(), has(parent) + has(fork), "{word}");
        }
    }
    /// The archive of 0.1.8 with the sessions of these folders, each under the parent's id, in this order.
    fn as_0_1_8_stored(&mut self, folders: &[&str]) {
        self.lab.import();
        let page = self.lab.archive.sessions_query(&SessionFilter::default()).unwrap();
        let batches: Vec<_> = folders.iter()
            .map(|name| {
                let mut s = page.items.iter().find(|s| s.native_id.as_deref() == Some(name)).unwrap().clone();
                let mut batch = as_0_1_8_read_it(&self.lab.archive, s.clone(), prompts_of_0_1_8, false);
                let id = armillary_model::stable_session_id(&s.provenance.store.id, self.parent);
                s = batch.sessions[0].session.clone();
                s.id.clone_from(&id);
                s.native_id = Some(self.parent.into());
                batch.sessions[0].session = s;
                for m in &mut batch.sessions[0].messages {
                    m.session_id.clone_from(&id);
                    m.id = armillary_model::normalized_message_id(&id, None, &batch.source.key(), 1, m.seq);
                }
                batch
            })
            .collect();
        self.lab.archive = archive_of_0_1_8(&self.lab, &batches);
        assert_eq!(self.sessions().len(), 1, "control");
    }
}

const BEFORE: [&str; 2] = ["alphaquestion", "alphaanswer"];
const PARENT: [&str; 4] = ["alphaquestion", "alphaanswer", "onlyparent", "parentreply"];
const FORK: [&str; 4] = ["alphaquestion", "alphaanswer", "onlyfork", "forkreply"];

#[test]
fn a_kimi_fork_and_its_parent_are_two_sessions() {
    for (parent, fork) in [(&PARENT[..], &FORK[..]), (&BEFORE, &FORK), (&PARENT, &BEFORE), (&BEFORE, &BEFORE)] {
        for imported_before in [true, false] {
            for k in KimiFork::both_orders() {
                k.save(k.parent, &BEFORE);
                if imported_before {
                    assert_eq!(k.lab.import(), [""; 0]);
                }
                k.save(k.fork, fork);
                k.save(k.parent, parent);
                k.import_both(parent, fork);
            }
        }
    }
}

/// 0.1.8 refused the parent and stored the fork, under the parent's id.
#[test]
fn a_kimi_fork_that_0_1_8_stored_as_its_parent_gets_its_own_id() {
    let grown = ["alphaquestion", "alphaanswer", "onlyfork", "forkreply", "more", "morereply"];
    for now in [&FORK[..], &grown] {
        for mut k in KimiFork::both_orders() {
            k.save(k.parent, &PARENT);
            k.save(k.fork, &FORK);
            k.as_0_1_8_stored(&[k.fork]);
            k.save(k.fork, now);
            k.import_both(&PARENT, now);
        }
    }
    // Both had their times as text. The fork had more of the session, so it took the parent's place.
    for mut k in KimiFork::both_orders() {
        k.save(k.parent, &BEFORE);
        k.save(k.fork, &FORK);
        k.as_0_1_8_stored(&[k.parent, k.fork]);
        k.save(k.parent, &PARENT);
        k.import_both(&PARENT, &FORK);
    }
}

/// The fork's log does not have every stored word any more. Nothing is taken away then: the old copy stays under the
/// parent's id, and the parent is named as refused.
#[test]
fn a_kimi_fork_with_words_that_are_stored_nowhere_else_stays() {
    for mut k in KimiFork::both_orders() {
        k.save(k.parent, &PARENT);
        k.save(k.fork, &FORK);
        k.as_0_1_8_stored(&[k.fork]);
        k.save(k.fork, &BEFORE);
        for _ in 0..2 {
            let told = k.lab.import();
            let parent = format!("/{}/state.json", k.parent);
            assert!(!told.is_empty() && told.iter().any(|t| t.starts_with("conflict: ") && t.ends_with(&parent)), "{told:?}");
            assert_eq!(k.sessions(), [
                (k.parent.to_string(), "Fork: Parent".to_string(), vec!["alphaquestion".to_string(), "onlyfork".to_string()]),
                (k.fork.to_string(), "Fork: Parent".to_string(), BEFORE.map(str::to_string).to_vec()),
            ]);
        }
    }
}

/// The clock of the computer is set right, and back, while a session runs.
#[test]
fn a_clock_that_goes_back_does_not_refuse_a_session() {
    let mut wrong = Vec::new();
    for (agent, name, from, to) in [
        ("amp", ".json", "\"timestamp\":\"2026", "\"timestamp\":\"2025"),
        ("antigravity-cli", "transcript.jsonl", "\"created_at\":\"2026", "\"created_at\":\"2025"),
        ("cline", ".messages.json", "\"ts\":17", "\"ts\":16"),
        ("roo-code", "ui_messages.json", "\"ts\":17", "\"ts\":16"),
        ("kimi-code-cli", "state.json", "\"updatedAt\":\"2026", "\"updatedAt\":\"2025"),
    ] {
        let lab = Lab::staged(agent);
        let path = history_file(&lab, name);
        let text = fs::read_to_string(&path).unwrap().replace("\": ", "\":");
        if !text.contains(from) {
            wrong.push(format!("{agent}: the history has no {from}: {}", &text[..text.len().min(600)]));
        }
        fs::write(&path, text.replace(from, to)).unwrap();
        let problems = lab.import();
        if !problems.is_empty() || lab.sessions().iter().all(|s| s.1 == 0) {
            wrong.push(format!("{agent}: {:?} {problems:?}", lab.sessions()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// aider/io.py writes `datetime.now()`, the time on the wall of the computer, without a zone.
#[test]
fn aider_sessions_start_at_the_local_time_of_the_computer() {
    let lab = Lab::empty("aider");
    let times = ["2026-07-01 09:30:00", "2026-12-24 09:30:00"];
    let chat: Vec<String> = times.iter().map(|t| format!("# aider chat started at {t}\n\n#### hello\n")).collect();
    lab.write(".aider/.aider.chat.history.md", &chat.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(lab.import(), [""; 0]);
    let page = lab.archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut started: Vec<_> = page.items.iter().map(|s| s.started_at.unwrap()).collect();
    started.sort();
    // The same two times, as this computer's own `date` puts them.
    let expected: Vec<i64> = times.iter()
        .map(|t| {
            let out = std::process::Command::new("date").args(["-j", "-f", "%Y-%m-%d %H:%M:%S", t, "+%s"]).output().unwrap();
            String::from_utf8(out.stdout).unwrap().trim().parse::<i64>().unwrap() * 1000
        })
        .collect();
    assert_eq!(started, expected);
}

/// Claude Code 2.0 wrote a subagent's transcript beside the session's: agent-<id>.jsonl, with the id of the
/// session in `sessionId`. The name can sort before the one of the session, which was refused then.
#[test]
fn a_claude_subagent_does_not_take_the_place_of_its_session() {
    let lab = Lab::empty("claude-code");
    let line = |id: &str| CLAUDE_USER.replace("SESSION", "f0").replace("ID", id);
    let side = line("a1").replacen('{', r#"{"isSidechain":true,"agentId":"7c1","#, 1);
    lab.write(".claude/projects/app/agent-7c1.jsonl", &[&side]);
    lab.write(".claude/projects/app/f0.jsonl", &[&line("1"), &line("2")]);
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        let counts: Vec<_> = lab.sessions().into_iter().map(|s| (s.0, s.1)).collect();
        assert_eq!(counts, [("7c1".to_string(), 1), ("f0".to_string(), 2)]);
    }
    let page = lab.archive.sessions_query(&SessionFilter::default()).unwrap();
    let find = |id: &str| page.items.iter().find(|s| s.native_id.as_deref() == Some(id)).unwrap();
    assert_eq!(find("7c1").parent_id.as_ref(), Some(&find("f0").id));
}

/// A database that is damaged can still give some of its rows, and they are not the whole history.
#[test]
fn a_damaged_database_takes_nothing_from_its_sessions() {
    let mut wrong = Vec::new();
    for agent in ["crush", "cursor-cli", "goose", "hermes-agent-cli", "opencode", "t3-code"] {
        let lab = Lab::staged(agent);
        assert_eq!(lab.import(), [""; 0], "{agent}");
        let before = lab.sessions();
        let name = match agent {
            "crush" => "crush.db",
            "cursor-cli" => "store.db",
            "goose" => ".sqlite",
            "hermes-agent-cli" => "state.db",
            "t3-code" => "statev2.sqlite",
            _ => "opencode.db",
        };
        let path = history_file(&lab, name);
        let whole = fs::read(&path).unwrap();
        // The first page says where the tables are. The pages after it are lost.
        let mut damaged = whole.clone();
        damaged[4096..].fill(0);
        fs::write(&path, damaged).unwrap();
        let problems = lab.import();
        if problems.is_empty() || lab.sessions() != before {
            wrong.push(format!("{agent}: {before:?} became {:?}, {problems:?}", lab.sessions()));
        }
        fs::write(&path, &whole).unwrap();
        let problems = lab.import();
        if !problems.is_empty() || lab.sessions() != before {
            wrong.push(format!("{agent}, whole again: {:?}, {problems:?}", lab.sessions()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// T3 Code's database in a home folder, with the archive in a file.
struct T3 {
    lab: Lab,
    archive_dir: tempfile::TempDir,
}
impl T3 {
    fn new() -> Self {
        let archive_dir = tempdir().unwrap();
        let mut lab = Lab::staged("t3-code");
        lab.archive = Arc::new(Archive::open(&archive_dir.path().join("archive.sqlite3")).unwrap());
        Self { lab, archive_dir }
    }
    fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.lab.home.join(".t3/userdata/statev2.sqlite")).unwrap().execute_batch(sql).unwrap();
    }
    /// A second thread of Devin with `count` messages.
    fn second_thread(&self, count: usize) {
        self.sql(
            "INSERT INTO orchestration_v2_projection_threads SELECT 'second', project_id, 'Second', default_provider,
                 runtime_mode, interaction_mode, NULL, created_at, updated_at, NULL, NULL,
                 json_set(payload_json, '$.id', 'second'), provider_instance_id
                 FROM orchestration_v2_projection_threads WHERE thread_id='thread-1';
             INSERT INTO orchestration_v2_projection_provider_threads SELECT 'pt-second', 'second', NULL, provider, NULL,
                 status, 1, 1, updated_at, payload_json, driver, provider_instance_id
                 FROM orchestration_v2_projection_provider_threads WHERE thread_id='thread-1';",
        );
        for n in 0..count {
            self.say(n, "hello");
        }
    }
    fn say(&self, n: usize, text: &str) {
        self.sql(&format!(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('s-{n}', 'second', NULL, NULL, NULL, NULL, NULL,
             {n}, 'user_message', 'completed', '2026-10-20T09:00:00.000Z',
             json_object('id', 's-{n}', 'threadId', 'second', 'type', 'user_message', 'text', '{text}'))"
        ));
    }
    fn counts(&self) -> Vec<(String, usize)> {
        self.lab.sessions().into_iter().map(|(id, messages, _, _)| (id, messages)).collect()
    }
    fn revision(&self, thread: &str) -> u64 {
        let page = self.lab.archive.sessions_query(&SessionFilter::default()).unwrap();
        let s = page.items.into_iter().find(|s| s.native_id.as_deref() == Some(thread)).unwrap();
        assert_eq!(s.provenance.generation, 1);
        s.provenance.checkpoint.revision
    }
    /// Everything the archive has on disk.
    fn archive_bytes(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all: Vec<_> = fs::read_dir(self.archive_dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file() && !e.path().to_string_lossy().ends_with("-shm"))
            .map(|e| (e.path(), fs::read(e.path()).unwrap()))
            .collect();
        all.sort();
        all
    }
}

fn pairs(all: &[(&str, usize)]) -> Vec<(String, usize)> {
    all.iter().map(|(id, n)| (id.to_string(), *n)).collect()
}

#[test]
fn an_unchanged_t3_thread_is_not_written_again() {
    let t3 = T3::new();
    t3.second_thread(3);
    assert_eq!(t3.lab.import(), [""; 0]);
    assert_eq!(t3.counts(), pairs(&[("second", 3), ("thread-1", 5)]));
    let before = t3.archive_bytes();
    // The database is another one now, but no thread that is read changed.
    t3.sql("UPDATE orchestration_v2_projection_threads SET title='Other', updated_at='2026-10-21T09:00:00.000Z' WHERE thread_id='thread-2'");
    assert_eq!(t3.lab.import(), [""; 0]);
    assert!(before == t3.archive_bytes(), "the second import wrote to the archive");

    // One thread goes on: the other keeps its revision.
    t3.say(3, "more");
    assert_eq!(t3.lab.import(), [""; 0]);
    assert_eq!(t3.counts(), pairs(&[("second", 4), ("thread-1", 5)]));
    assert_eq!((t3.revision("second"), t3.revision("thread-1")), (2, 1));
    assert_eq!(t3.lab.archive.search("more", &Default::default()).unwrap().len(), 1);
}

/// T3 Code shortens the output of old commands, and a message can come late. Both are new revisions.
#[test]
fn a_t3_thread_that_changes_in_the_middle_is_replaced() {
    let t3 = T3::new();
    t3.second_thread(3);
    t3.sql("DELETE FROM orchestration_v2_projection_turn_items WHERE turn_item_id='s-1'");
    assert_eq!(t3.lab.import(), [""; 0]);
    t3.say(1, "late");
    t3.sql("UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text','short') WHERE turn_item_id='s-2'");
    for _ in 0..2 {
        assert_eq!(t3.lab.import(), [""; 0]);
        assert_eq!(t3.counts(), pairs(&[("second", 3), ("thread-1", 5)]));
    }
    assert_eq!(t3.lab.archive.search("late", &Default::default()).unwrap().len(), 1);
    assert_eq!(t3.lab.archive.search("short", &Default::default()).unwrap().len(), 1);
}

#[test]
fn a_t3_thread_that_is_deleted_or_no_longer_read_stays_in_the_archive() {
    let t3 = T3::new();
    t3.second_thread(2);
    assert_eq!(t3.lab.import(), [""; 0]);
    t3.sql(
        "UPDATE orchestration_v2_projection_threads SET deleted_at='2026-10-21T09:00:00.000Z' WHERE thread_id='second';
         DELETE FROM orchestration_v2_projection_turn_items WHERE thread_id='second';",
    );
    fs::remove_file(t3.lab.home.join(".t3/userdata/settings.json")).unwrap();
    assert_eq!(t3.lab.import(), [""; 0]);
    assert_eq!(t3.counts(), pairs(&[("second", 2), ("thread-1", 5)]));
}

#[test]
fn an_oversized_t3_thread_is_told_beside_the_others_until_it_fits() {
    let t3 = T3::new();
    t3.second_thread(1);
    let big = "UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text',hex(zeroblob(34000000))) WHERE turn_item_id='s-0'";
    t3.sql(big);
    for _ in 0..2 {
        let problems = t3.lab.import();
        assert!(problems.iter().any(|p| p == "limit: Skipped, too large (over 64 MiB): statev2.sqlite#second"), "{problems:?}");
        assert_eq!(problems.len(), 2, "and that the read was not complete: {problems:?}");
        assert_eq!(t3.counts(), pairs(&[("thread-1", 5)]));
    }
    t3.sql("UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text','ok') WHERE turn_item_id='s-0'");
    assert_eq!(t3.lab.import(), [""; 0]);
    assert_eq!(t3.counts(), pairs(&[("second", 1), ("thread-1", 5)]));
}

#[test]
fn a_t3_thread_is_filed_under_its_agent_and_no_secret_is_kept() {
    let t3 = T3::new();
    let env = MockEnvironment::new(TargetOs::current(), t3.lab.home.to_str().unwrap());
    let targets = discover_targets(&env, &SystemFileSystem);
    let events = std::cell::RefCell::new(Vec::new());
    Importer::new(t3.lab.archive.clone()).run_reporting(&targets, Some("t3-code"), &env, &|e| events.borrow_mut().push(e)).unwrap();
    let events = events.into_inner();
    let finished = events.iter().find(|e| e.agent_id == "t3-code" && e.phase == "finished").unwrap();
    assert_eq!((finished.sessions_imported, &finished.projects[..]), (1, &["web-app".to_string()][..]));
    let agents = t3.lab.archive.agents().unwrap();
    assert!(agents.iter().any(|a| a.id == "devin" && a.name == "Devin"));
    for (path, bytes) in t3.archive_bytes() {
        for word in ["invented-secret", "INVENTED_API_KEY"] {
            assert!(!bytes.windows(word.len()).any(|w| w == word.as_bytes()), "{word} in {}", path.display());
        }
    }
}

/// The real importer visits a.jsonl before z.jsonl. The former is an unchanged
/// backup, and the latter is a same-generation rewrite retaining two messages.
#[test]
fn an_earlier_copy_restores_dropped_messages_in_the_same_import() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let dir = home.join(".claude/projects/app");
    fs::create_dir_all(&dir).unwrap();
    let primary = dir.join("z.jsonl");
    let backup = dir.join("a.jsonl");
    let lines: Vec<String> = (1..=5).map(|i| {
        CLAUDE_USER.replace("SESSION", "shared")
            .replace("ID", &i.to_string()).replace("hello", &format!("sharedcanary{i}"))
    }).collect();
    let write = |path: &Path, records: &[String]| fs::write(path, records.join("\n") + "\n").unwrap();
    write(&primary, &lines);
    let env = MockEnvironment::new(TargetOs::current(), home.to_str().unwrap());
    let archive = Arc::new(Archive::in_memory().unwrap());
    let run = || Importer::new(archive.clone()).run_with_env(
        &discover_targets(&env, &SystemFileSystem), Some("claude-code"), &env, &|_| {},
    ).unwrap();
    run(); // The primary owns the transcript.
    let session = archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0);
    write(&backup, &lines);
    run(); // The archive now knows about both live sources.
    let old = archive.source_checkpoint(&session.provenance.key()).unwrap().unwrap();

    // Keep five JSON records and a larger byte extent, but only two messages.
    let mut shorter = lines[..2].to_vec();
    for _ in 0..3 {
        shorter.push(format!(r#"{{"type":"ignored","padding":"{}"}}"#, "x".repeat(1000)));
    }
    write(&primary, &shorter);
    run();
    let updated = archive.source_checkpoint(&old.key()).unwrap().unwrap();
    assert_eq!(updated.generation, old.generation, "the file must not rotate");
    assert!(updated.checkpoint.revision > old.checkpoint.revision);
    assert_eq!(archive.session_messages(&session.id).unwrap().len(), 5);
    for i in 1..=5 {
        assert_eq!(archive.search(&format!("sharedcanary{i}"), &Default::default()).unwrap().len(), 1);
    }
    assert!(archive.recent_diagnostics(20).unwrap().is_empty());
    let before = archive.stats().unwrap();
    run();
    assert_eq!(archive.stats().unwrap(), before);
}

#[test]
fn codex_keeps_writing_after_a_backup_restores_the_end_of_a_rollout() {
    let header = r#"{"type":"session_meta","payload":{"id":"shared","cwd":"/work/app"}}"#;
    let said = |text: &str| format!(r#"{{"type":"event_msg","payload":{{"type":"user_message","message":"{text}"}}}}"#);
    let lines = ["one", "two", "three", "four", "five"].map(said);
    let padding = format!(r#"{{"type":"ignored","padding":"{}"}}"#, "x".repeat(500));
    for (primary, backup) in [("a", "z"), ("z", "a")] {
        let lab = Lab::empty("codex-cli");
        let file = |name| format!(".codex/sessions/2026/12/24/rollout-{name}.jsonl");
        let primary = file(primary);
        let original = [header, &lines[0], &lines[1], &lines[2], &lines[3], &lines[4]];
        lab.write(&primary, &original);
        assert!(lab.import().is_empty());
        lab.write(&file(backup), &original);
        assert!(lab.import().is_empty());
        let session = || lab.archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0);
        let owner = session().provenance;
        let mut short = vec![header, &lines[0], &lines[1], &padding, &padding, &padding];
        lab.write(&primary, &short);
        assert!(lab.import().is_empty());
        assert_eq!(lab.sessions(), [("shared".into(), 5, None, None)]);
        let more = ["freshone", "freshtwo"].map(said);
        for (i, line) in more.iter().enumerate() {
            short.push(line);
            lab.write(&primary, &short);
            assert_eq!(lab.import(), [""; 0]);
            let current = session();
            assert_eq!(current.provenance.key(), owner.key());
            assert_eq!(current.provenance.generation, owner.generation);
            let messages = lab.archive.session_messages(&current.id).unwrap();
            assert!(messages.iter().all(|m| m.native_id.is_none()));
            assert_eq!(messages.len(), 6 + i);
            assert_eq!(lab.archive.search("freshone", &Default::default()).unwrap().len(), 1);
            assert_eq!(lab.archive.search("five", &Default::default()).unwrap().len(), 1);
        }
    }
}

#[test]
fn an_unreadable_copy_is_tried_once_per_import_until_it_can_restore() {
    let lab = Lab::empty("claude-code");
    let primary = ".claude/projects/app/z.jsonl";
    let backup = ".claude/projects/app/a.jsonl";
    let one = CLAUDE_USER.replace("SESSION", "shared").replace("ID", "one");
    let two = CLAUDE_USER.replace("SESSION", "shared").replace("ID", "two").replace("hello", "second");
    lab.write(primary, &[&one, &two]);
    assert!(lab.import().is_empty());
    lab.write(backup, &[&one, &two]);
    assert!(lab.import().is_empty());
    assert_eq!(lab.archive.stats().unwrap().messages, 2);
    let mut copy = lab.archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0).provenance;
    copy.source_path = copy.source_path.replace("z.jsonl", "a.jsonl");
    assert!(lab.archive.source_checkpoint(&copy.key()).unwrap().is_some());
    let padding = format!(r#"{{"type":"ignored","padding":"{}"}}"#, "x".repeat(1000));
    lab.write(primary, &[&one, &padding]);
    fs::write(lab.home.join(backup), [0xff, 0xff]).unwrap();
    let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap());
    for _ in 0..2 {
        let errors = std::cell::Cell::new(0);
        Importer::new(lab.archive.clone()).run_reporting(
            &discover_targets(&env, &SystemFileSystem), Some(lab.agent), &env, &|event| {
                if event.phase == "progress" && event.error.is_some() {
                    errors.set(errors.get() + 1);
                }
            },
        ).unwrap();
        assert_eq!(errors.get(), 1);
        assert!(lab.archive.needs_reading(&copy.key()).unwrap());
        assert_eq!(lab.archive.stats().unwrap().messages, 1);
    }
    lab.write(backup, &[&one, &two]);
    assert!(lab.import().is_empty());
    assert_eq!(lab.archive.stats().unwrap().messages, 2);
}

/// Tool outputs of Continue came with version 1.1.0 of its reader. An archive from before takes them, also
/// when a backup of the session lies next to it, and no message is kept twice.
#[test]
fn current_continue_tool_outputs_come_into_an_existing_archive() {
    let id = "12345678-1234-4123-8123-123456789abc";
    let ask = serde_json::json!({"message":{"role":"user","content":"Question"},"contextItems":[]});
    let call = serde_json::json!({"id":"call_a","type":"function","function":{"name":"Read","arguments":"{\"filepath\":\"blue.txt\"}"}});
    let state = serde_json::json!({"toolCallId":"call_a","toolCall":call,"status":"done","parsedArgs":{"filepath":"blue.txt"},
        "output":[{"content":"Cerulean","name":"Tool Result","description":"Tool execution result"}]});
    let used = serde_json::json!({"message":{"role":"assistant","content":"","toolCalls":[call]},"contextItems":[],"toolCallStates":[state]});
    let answer = serde_json::json!({"message":{"role":"assistant","content":"Answer"},"contextItems":[]});
    let session = |history: &[&serde_json::Value]| serde_json::json!({"sessionId":id,"title":"Blue","workspaceDirectory":"/work","history":history});
    let whole = session(&[&ask, &used, &answer]);
    let part = session(&[&ask, &used]);
    // Saved while the tool was at work.
    let mut early = session(&[&ask, &used]);
    early["history"][1]["toolCallStates"][0].as_object_mut().unwrap().remove("output");
    // The files of the session, by name: those the version before read, whether they are gone since, and those
    // that came.
    for (first, gone, second) in [
        (vec![("a", &whole)], false, vec![]),
        (vec![("a", &whole), ("b", &whole)], false, vec![]),
        (vec![("a", &whole), ("b", &part)], false, vec![]),
        (vec![("a", &part), ("b", &whole)], false, vec![]),
        (vec![("b", &whole)], false, vec![("a", &part)]),
        (vec![("b", &whole)], false, vec![("a", &early)]),
        (vec![("b", &whole)], false, vec![("a", &whole)]),
        (vec![("b", &part)], false, vec![("a", &whole)]),
        (vec![("b", &part)], true, vec![("a", &whole)]),
        (vec![("b", &part)], true, vec![("b", &whole)]),
        (vec![("a", &early)], false, vec![("a", &whole), ("b", &early)]),
    ] {
        let case = format!("{first:?} {gone} {second:?}");
        let lab = Lab::empty("continue");
        let write = |files: &[(&str, &serde_json::Value)]| for (name, session) in files {
            lab.write(&format!(".continue/sessions/{name}.json"), &[&session.to_string()]);
        };
        write(&first);
        // What the version before read: the same without the list of outputs.
        let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap());
        let targets = discover_targets(&env, &SystemFileSystem);
        let mut adapter = targets.into_iter().find(|t| t.adapter.id == "continue").unwrap().adapter;
        adapter.adapter_version = "1.0.0".into();
        lab.archive.register_agent(&armillary_model::Agent {
            id: "continue".into(), name: "Continue".into(), vendor: "v".into(), family: "f".into(), kind: "cli".into(),
        }).unwrap();
        let store = importer::store_identity(&adapter, &lab.home.join(".continue/sessions"));
        let context = orrery_adapters::engine::SourceContext {
            approved_roots: vec![PathBuf::from(&store.canonical_root)], store, installation_id: None, generation: 1, revision: 1,
        };
        for mut batch in AdapterEngine::source_batches(&adapter, &adapter.history_sources[0], &context, &env).unwrap() {
            for m in batch.sessions.iter_mut().flat_map(|s| &mut s.messages) {
                m.blocks.retain(|b| !matches!(b, armillary_model::ContentBlock::ToolResult { .. }));
            }
            lab.archive.import_batch(&batch).unwrap();
        }
        assert!(lab.archive.search("Cerulean", &Default::default()).unwrap().is_empty());
        if gone {
            fs::rename(lab.home.join(".continue/sessions"), lab.home.join("gone")).unwrap();
        }
        write(&second);
        for run in 1..=2 {
            assert_eq!(lab.import(), [""; 0], "{case}, run {run}");
            assert_eq!(lab.sessions().len(), 1, "{case}, run {run}");
            for word in ["Question", "Cerulean", "Answer"] {
                assert_eq!(lab.archive.search(word, &Default::default()).unwrap().len(), 1, "{word} in {case}, run {run}");
            }
        }
    }
}

#[test]
fn current_codex_archive_compress_and_resume_keep_one_history() {
    let lab = Lab::empty("codex-cli");
    let id = "12345678-1234-4123-8123-123456789abc";
    let name = format!("rollout-2026-12-01T12-00-00-{id}.jsonl");
    let active = lab.home.join(".codex/sessions/2026/12/01").join(&name);
    let archived = lab.home.join(".codex/archived_sessions").join(&name);
    let cold = archived.with_extension("jsonl.zst");
    let header = serde_json::json!({"timestamp":"2026-12-01T12:00:00.000Z","type":"session_meta",
        "payload":{"id":id,"session_id":id,"timestamp":"2026-12-01T12:00:00.000Z","cwd":"/blue",
        "originator":"codex_cli_rs","cli_version":"0.180.0","source":"cli","model_provider":"openai"}});
    let prompt = r#"{"timestamp":"2026-12-01T12:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"Cerulean","images":null,"text_elements":[],"local_images":[]}}"#;
    let usage = r#"{"timestamp":"2026-12-01T12:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":12,"output_tokens":3,"cached_input_tokens":0,"reasoning_output_tokens":0,"total_tokens":15}}}}"#;
    let log = format!("{header}\n{prompt}\n{usage}\n");
    let check = |n| {
        for _ in 0..2 {
            assert_eq!(lab.import(), [""; 0]);
            assert_eq!(lab.sessions(), [(id.to_string(), n, Some(12), Some(3))]);
            assert_eq!(lab.archive.search("Cerulean", &Default::default()).unwrap().len(), 1);
        }
    };
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::write(&cold, zstd::encode_all(log.as_bytes(), 3).unwrap()).unwrap();
    check(1);
    fs::create_dir_all(active.parent().unwrap()).unwrap();
    fs::write(&active, &log).unwrap();
    fs::remove_file(&cold).unwrap();
    check(1);
    fs::rename(&active, &archived).unwrap();
    check(1);
    fs::rename(&archived, &active).unwrap();
    let answer = r#"{"timestamp":"2026-12-01T12:00:03.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Blue"}}"#;
    fs::write(&active, format!("{log}{answer}\n")).unwrap();
    check(2);
}

#[test]
fn current_codex_cold_storage_keeps_the_previous_reading() {
    let lab = Lab::staged("codex-cli");
    let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap());
    let mut targets = discover_targets(&env, &SystemFileSystem);
    let codex = targets.iter_mut().find(|t| t.adapter.id == "codex-cli").unwrap();
    codex.adapter.adapter_version = "1.1.0".into();
    Importer::new(lab.archive.clone()).run_with_env(&targets, Some("codex-cli"), &env, &|_| {}).unwrap();
    let old = lab.sessions();
    assert_eq!(old.len(), 1);
    let plain = lab.home.join(".codex/sessions/2026/10/12/rollout-2026-10-12T14-00-00-abc123.jsonl");
    let cold = plain.with_extension("jsonl.zst");
    let bytes = fs::read(&plain).unwrap();
    fs::write(&cold, zstd::encode_all(bytes.as_slice(), 3).unwrap()).unwrap();
    fs::remove_file(&plain).unwrap();
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!(lab.sessions(), old);
    }
    fs::write(&plain, &bytes).unwrap();
    fs::remove_file(&cold).unwrap();
    assert_eq!(lab.import(), [""; 0]);
    assert_eq!(lab.sessions(), old);
}

#[test]
fn current_codex_home_keeps_unrelated_stores_apart() {
    let lab = Lab::empty("codex-cli");
    let id = "12345678-1234-4123-8123-123456789abc";
    for (folder, text) in [(".codex", "Blue"), ("second", "Green")] {
        let header = serde_json::json!({"timestamp":"2026-12-01T12:00:00.000Z","type":"session_meta",
            "payload":{"id":id,"session_id":id,"timestamp":"2026-12-01T12:00:00.000Z","cwd":"/work",
            "originator":"codex_cli_rs","cli_version":"0.180.0","source":"cli","model_provider":"openai"}});
        let turn = serde_json::json!({"timestamp":"2026-12-01T12:00:01.000Z","type":"event_msg",
            "payload":{"type":"user_message","message":text,"local_images":[],"text_elements":[]}});
        lab.write(&format!("{folder}/archived_sessions/rollout-2026-12-01T12-00-00-{id}.jsonl"),
            &[&header.to_string(), &turn.to_string()]);
    }
    let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap())
        .with_var("CODEX_HOME", lab.home.join("second").to_str().unwrap());
    let targets = discover_targets(&env, &SystemFileSystem);
    for _ in 0..2 {
        Importer::new(lab.archive.clone()).run_with_env(&targets, Some("codex-cli"), &env, &|_| {}).unwrap();
        assert_eq!(lab.sessions().len(), 2);
        for text in ["Blue", "Green"] {
            assert_eq!(lab.archive.search(text, &Default::default()).unwrap().len(), 1);
        }
    }
}

#[test]
fn current_kilo_database_survives_growth_pruning_and_replay() {
    let lab = Lab::staged("kilo-code");
    assert!(lab.import().is_empty());
    let original = lab.sessions();
    let dir = lab.home.join(".local/share/kilo");
    fs::create_dir_all(&dir).unwrap();
    let db = rusqlite::Connection::open(dir.join("kilo.db")).unwrap();
    db.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        CREATE TABLE session(id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER,
            time_updated INTEGER, tokens_input INTEGER, tokens_output INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        INSERT INTO session VALUES ('ses_blue','/work','Color',1796126400000,1796126401000,6,2);
        INSERT INTO message VALUES ('msg_a','ses_blue',1796126400000,1796126400000,'{"role":"user"}');
        INSERT INTO part VALUES ('prt_a','msg_a','ses_blue',1796126400000,1796126400000,'{"type":"text","text":"Which color?"}');
    "#).unwrap();
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!(lab.sessions().len(), original.len() + 1);
        assert!(lab.sessions().contains(&("ses_blue".into(), 1, Some(6), Some(2))));
    }
    db.execute_batch(r#"
        INSERT INTO message VALUES ('msg_b','ses_blue',1796126401000,1796126401000,'{"role":"assistant"}');
        INSERT INTO part VALUES ('prt_b','msg_b','ses_blue',1796126401000,1796126401000,'{"type":"text","text":"Cerulean"}');
        UPDATE session SET tokens_input=11, tokens_output=3;
    "#).unwrap();
    let mut expected = original;
    expected.push(("ses_blue".into(), 2, Some(11), Some(3)));
    expected.sort();
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!(lab.sessions(), expected);
    }
    db.execute_batch("DELETE FROM part; DELETE FROM message; DELETE FROM session;").unwrap();
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        assert_eq!(lab.sessions(), expected);
        assert_eq!(lab.archive.search("Cerulean", &Default::default()).unwrap().len(), 1);
    }
}

/// How version 0.1.0-unverified read a rollout of Open Interpreter.
const FIRST_OPEN_INTERPRETER: &str = r#"
[session]
id = "/payload/session_id"
project_root = "/payload/cwd"
model = "/payload/model"
title = "/payload/thread_name"
[records]
type_pointer = "/type"
[records.messages]
match_type = "event_msg"
item_type_pointer = "/payload/type"
text_pointer = "/payload/message"
timestamp_pointer = "/timestamp"
timestamp_format = "iso8601"
[records.messages.role_map]
user_message = "user"
agent_message = "assistant"
[records.tool_calls]
match_type = "response_item"
item_type_pointer = "/payload/type"
tool_types = ["function_call"]
name_pointer = "/payload/name"
input_pointer = "/payload/arguments"
[records.usage]
semantics = "delta"
match_type = "event_msg"
usage_filter_pointer = "/payload/type"
usage_filter_value = "token_count"
tokens_in_pointer = "/payload/info/last_token_usage/input_tokens"
tokens_out_pointer = "/payload/info/last_token_usage/output_tokens"
"#;

/// What version 0.1.0 of the reader put into the archive.
fn import_as_first_open_interpreter(lab: &Lab) {
    let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap());
    let mut adapter = importer::builtin_adapters().into_iter().find(|a| a.id == lab.agent).unwrap();
    let store = importer::store_identity(&adapter, &lab.home.join(".openinterpreter/sessions"));
    // No reader knows this name, so the records are taken as they are.
    adapter.id = "before".into();
    adapter.history_sources[0].mapping = Some(toml::from_str(FIRST_OPEN_INTERPRETER).unwrap());
    lab.archive.register_agent(&armillary_model::Agent {
        id: lab.agent.into(), name: "o".into(), vendor: "v".into(), family: "f".into(), kind: "cli".into(),
    }).unwrap();
    let context = orrery_adapters::engine::SourceContext {
        approved_roots: vec![PathBuf::from(&store.canonical_root)], store, installation_id: None, generation: 1, revision: 1,
    };
    for mut batch in AdapterEngine::source_batches(&adapter, &adapter.history_sources[0], &context, &env).unwrap() {
        batch.source.adapter_id = lab.agent.into();
        batch.source.adapter_version = "0.1.0-unverified".into();
        for s in &mut batch.sessions {
            s.session.agent_id = lab.agent.into();
            s.session.provenance = batch.source.clone();
        }
        lab.archive.import_batch(&batch).unwrap();
    }
}

#[test]
fn current_open_interpreter_threads_come_into_an_existing_archive() {
    let id = |end: &str| format!("12345678-1234-4123-8123-123456789{end}");
    let name = |end: &str| format!("rollout-2026-12-01T12-00-00-{}.jsonl", id(end));
    let line = |kind: &str, payload: serde_json::Value| {
        serde_json::json!({"timestamp":"2026-12-01T12:00:00.000Z","type":kind,"payload":payload}).to_string()
    };
    // A thread that was started by another one has the session_id of that one.
    let header = |end: &str, session: &str| line("session_meta", serde_json::json!({"session_id":id(session),"id":id(end),
        "timestamp":"2026-12-01T12:00:00.000Z","cwd":"/work","originator":"codex_cli_rs","cli_version":"0.0.71","source":"cli",
        "model_provider":"openai","base_instructions":null,"history_mode":"legacy"}));
    let said = |kind: &str, text: &str| line("event_msg", serde_json::json!({"type":kind,"message":text}));
    let used = |total: u64| line("event_msg", serde_json::json!({"type":"token_count","info":{
        "total_token_usage":{"input_tokens":total,"output_tokens":total / 10},"last_token_usage":{"input_tokens":100,"output_tokens":10}}}));
    let call = line("response_item", serde_json::json!({"type":"function_call","name":"exec_command","arguments":"{}","call_id":"call_a"}));
    let result = line("response_item", serde_json::json!({"type":"function_call_output","call_id":"call_a","output":"Cerulean"}));
    let thread = [header("abc", "abc"), said("user_message", "Question"), call, result, used(100), used(200), used(200), said("agent_message", "Answer")];
    let worker = [header("def", "abc"), said("user_message", "Errand"), used(100)];
    let write = |lab: &Lab, path: &str, lines: &[String]| lab.write(path, &lines.iter().map(String::as_str).collect::<Vec<_>>());

    // How the archive came to know them: the thread first, only the worker, or neither.
    for before in [&["abc", "def"][..], &["def"], &[]] {
        let lab = Lab::empty("open-interpreter");
        let folder = ".openinterpreter/sessions/2026/12/01";
        write(&lab, &format!("{folder}/{}", name("def")), &worker);
        if before.contains(&"abc") {
            write(&lab, &format!("{folder}/{}", name("abc")), &thread);
        }
        if !before.is_empty() {
            import_as_first_open_interpreter(&lab);
            assert_eq!(lab.sessions().len(), 1, "both were taken for one");
        }
        // The thread was archived meanwhile, and its file compressed.
        let _ = fs::remove_file(lab.home.join(folder).join(name("abc")));
        let cold = lab.home.join(".openinterpreter/archived_sessions").join(format!("{}.zst", name("abc")));
        fs::create_dir_all(cold.parent().unwrap()).unwrap();
        let text: String = thread.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&cold, zstd::encode_all(text.as_bytes(), 3).unwrap()).unwrap();
        let check = |run: &str| {
            assert_eq!(lab.import(), [""; 0], "{before:?}, {run}");
            let expected = [(id("abc"), 4, Some(200), Some(20)), (id("def"), 1, Some(100), Some(10))];
            assert_eq!(lab.sessions(), expected, "{before:?}, {run}");
            for word in ["Question", "Cerulean", "Answer", "Errand"] {
                assert_eq!(lab.archive.search(word, &Default::default()).unwrap().len(), 1, "{word}, {before:?}, {run}");
            }
        };
        check("archived");
        check("again");
        fs::remove_file(&cold).unwrap();
        write(&lab, &format!("{folder}/{}", name("abc")), &thread);
        check("opened again");
        check("the last time");
    }
}

/// A thread and the one that it started were taken for one session when no two of their messages had the same number.
#[test]
fn a_started_open_interpreter_thread_leaves_the_session_of_the_first() {
    let id = |end: &str| format!("12345678-1234-4123-8123-123456789{end}");
    let name = |end: &str| format!("rollout-2026-12-01T12-00-00-{}.jsonl", id(end));
    let line = |second: u32, kind: &str, payload: serde_json::Value| {
        serde_json::json!({"timestamp":format!("2026-12-01T12:00:{second:02}.000Z"),"type":kind,"payload":payload}).to_string()
    };
    let header = |end: &str| line(0, "session_meta", serde_json::json!({"session_id":id("abc"),"id":id(end),
        "timestamp":"2026-12-01T12:00:00.000Z","cwd":format!("/{end}"),"originator":"codex_cli_rs","cli_version":"0.0.71","source":"cli",
        "model_provider":"openai","base_instructions":null,"history_mode":"legacy"}));
    let said = |n: u32, kind: &str, text: &str| line(n, "event_msg", serde_json::json!({"type":kind,"message":text}));
    let used = |n: u32, input: u64| line(n, "event_msg", serde_json::json!({"type":"token_count","info":{
        "total_token_usage":{"input_tokens":input,"output_tokens":1},"last_token_usage":{"input_tokens":input,"output_tokens":1}}}));
    let call = line(4, "response_item", serde_json::json!({"type":"function_call","name":"exec_command","arguments":"{}","call_id":"call_a"}));
    let result = line(5, "response_item", serde_json::json!({"type":"function_call_output","call_id":"call_a","output":"Cerulean"}));
    let turn = |n: u32| line(n, "turn_context", serde_json::json!({"cwd":"/work","model":"blue-1"}));
    let first = [header("abc"), said(1, "user_message", "Question"), turn(2), turn(3), call, result, said(6, "agent_message", "Answer"), used(7, 100)];
    // Its messages are between those of the first one, or all behind them.
    let between = vec![header("def"), turn(1), said(12, "user_message", "Errand"), said(13, "agent_message", "Finding"), turn(14), used(15, 40)];
    let behind = [vec![header("def")], (1..8).map(turn).collect(), vec![said(12, "user_message", "Errand"), said(13, "agent_message", "Finding"), used(15, 40)]].concat();
    let folder = ".openinterpreter/sessions/2026/12/01";
    let write = |lab: &Lab, path: &str, lines: &[String]| lab.write(path, &lines.iter().map(String::as_str).collect::<Vec<_>>());

    for started in [&between, &behind] {
        // Before the update both files stayed, or were archived and compressed, or the started one was deleted or went on.
        for since in ["", "first", "started", "both", "deleted", "went on"] {
            let lab = Lab::empty("open-interpreter");
            write(&lab, &format!("{folder}/{}", name("abc")), &first);
            write(&lab, &format!("{folder}/{}", name("def")), started);
            import_as_first_open_interpreter(&lab);
            assert_eq!(lab.sessions(), [(id("abc"), 5, Some(140), Some(2))], "both were taken for one");
            for (end, moved) in [("abc", ["first", "both"]), ("def", ["started", "both"])] {
                let file = lab.home.join(folder).join(name(end));
                if moved.contains(&since) {
                    let cold = lab.home.join(".openinterpreter/archived_sessions").join(format!("{}.zst", name(end)));
                    fs::create_dir_all(cold.parent().unwrap()).unwrap();
                    fs::write(&cold, zstd::encode_all(&fs::read(&file).unwrap()[..], 3).unwrap()).unwrap();
                    fs::remove_file(&file).unwrap();
                }
            }
            if since == "deleted" {
                fs::remove_file(lab.home.join(folder).join(name("abc"))).unwrap();
            }
            let mut words = vec!["Question", "Answer", "Errand", "Finding"];
            let mut of_started = 2;
            if since == "went on" {
                let more = [&started[..], &[said(20, "agent_message", "Later")]].concat();
                write(&lab, &format!("{folder}/{}", name("def")), &more);
                words.push("Later");
                of_started = 3;
            }
            for run in ["first", "second"] {
                let place = format!("{since}, {run} run, {} lines", started.len());
                assert_eq!(lab.import(), [""; 0], "{place}");
                assert_eq!(lab.sessions(), [(id("abc"), if since == "deleted" { 3 } else { 4 }, Some(100), Some(1)),
                    (id("def"), of_started, Some(40), Some(1))], "{place}");
                for word in &words {
                    assert_eq!(lab.archive.search(word, &Default::default()).unwrap().len(), 1, "{word}, {place}");
                }
                for s in lab.archive.sessions_query(&SessionFilter::default()).unwrap().items {
                    let own = s.native_id.as_deref().unwrap();
                    assert!(s.provenance.source_path.contains(own), "{place}: {own} from {}", s.provenance.source_path);
                    assert_eq!(s.turns, 1, "{place}");
                    // The old session had only the folder that was read last. A file that is there says it again.
                    if since != "deleted" {
                        assert_eq!(s.project_root.as_deref(), Some(if own == id("abc") { "/abc" } else { "/def" }), "{place}");
                    }
                }
            }
        }
    }
}

/// What the archive has beyond the file of the started thread stays where it is.
#[test]
fn a_started_open_interpreter_thread_that_lost_words_takes_nothing_away() {
    let id = |end: &str| format!("12345678-1234-4123-8123-123456789{end}");
    let file = |end: &str| format!(".openinterpreter/sessions/2026/12/01/rollout-2026-12-01T12-00-00-{}.jsonl", id(end));
    let line = |kind: &str, payload: serde_json::Value| {
        serde_json::json!({"timestamp":"2026-12-01T12:00:00.000Z","type":kind,"payload":payload}).to_string()
    };
    let write = |lab: &Lab, end: &str, words: &[&str]| {
        let mut lines = vec![line("session_meta", serde_json::json!({"session_id":id("abc"),"id":id(end),"cwd":"/work"}))];
        lines.extend(words.iter().map(|w| match *w {
            "" => line("turn_context", serde_json::json!({"cwd":"/work"})),
            w => line("event_msg", serde_json::json!({"type":"user_message","message":w})),
        }));
        lab.write(&file(end), &lines.iter().map(String::as_str).collect::<Vec<_>>());
    };
    let lab = Lab::empty("open-interpreter");
    write(&lab, "abc", &["Question"]);
    write(&lab, "def", &["", "Errand", "Finding"]);
    import_as_first_open_interpreter(&lab);
    write(&lab, "def", &["", "Errand", "Another"]);
    for _ in 0..2 {
        lab.import();
        for word in ["Question", "Finding", "Another"] {
            assert_eq!(lab.archive.search(word, &Default::default()).unwrap().len(), 1, "{word}");
        }
    }
}
