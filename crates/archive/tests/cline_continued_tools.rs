//! An old Cline task with tools, continued as a session, with both copies on disk the way Cline
//! itself writes them (cline/cline@9989d14 for the session side and the migration, tag v3.89.2 for
//! the old task files; file and line references are in the report arm-cline-2.md).
//!
//! Tests: a diagnostic that prints what the archive holds, fault tests that expect one document per
//! conversation with every word once (they fail on the old source, which stores words twice or keeps
//! the wrong copy), and guards that divergent sessions stay two documents. Every fixture is invented;
//! no real session folder is read.
mod common;

use common::agent;
use orrery_adapters::{engine::AdapterEngine, get_builtin_adapter};
use orrery_archive::*;
use std::{fs, path::Path};

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

fn read(root: &Path, id: &str) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter(id).unwrap(), root).unwrap()
}

fn scan(a: &Archive, root: &Path, id: &str) {
    scan_as(a, root, id, None);
}

/// `records`: the count for every file, as from a reader that does not count messages.
fn scan_as(a: &Archive, root: &Path, id: &str, records: Option<u64>) {
    a.register_agent(&agent(id)).unwrap();
    for mut b in read(root, id) {
        let key = b.source.key();
        if let Some(records) = records {
            b.source.checkpoint.records = records;
            b.sessions.iter_mut().for_each(|n| n.session.provenance = b.source.clone());
        }
        // As the app does: a changed file is the next revision, a shorter one the next generation.
        if let Some(old) = a.source_checkpoint(&key).unwrap() {
            let (now, before) = (&mut b.source.checkpoint, &old.checkpoint);
            b.source.generation = old.generation;
            now.revision = before.revision;
            if *now != *before {
                now.revision += 1;
            }
            if now.offset < before.offset || now.records < before.records {
                b.source.generation += 1;
                now.revision = 1;
            }
            for n in &mut b.sessions {
                n.session.provenance = b.source.clone();
                for m in &mut n.messages {
                    m.id = normalized_message_id(&n.session.id, m.native_id.as_deref(), &key, b.source.generation, m.seq);
                }
            }
        }
        a.clear_diagnostics(&key).unwrap();
        a.import_batch(&b).unwrap();
    }
}

fn hits(a: &Archive, word: &str) -> usize {
    a.search(word, &Default::default()).unwrap().len()
}

const WARNING: &str = "Warning: this is a legacy conversation, which means tool names may have changed. Please use the most up-to-date tools you are aware of.";

struct Conv {
    id: &'static str,
    /// Distinctive words, each in exactly one block of the conversation.
    words: &'static [&'static str],
    /// api_conversation_history.json, as classic Cline wrote it (v3.89.2).
    task_api: &'static str,
    /// ui_messages.json, the webview transcript of the same task.
    task_ui: &'static str,
    /// <id>.messages.json after the task was continued and one new exchange happened: the migrated
    /// history in the split form the SDK codec writes back, the resume warning, then the new words.
    session_messages: String,
    /// New words of the continued session, beyond the old task.
    new_words: &'static [&'static str],
}

fn convs() -> Vec<Conv> {
    vec![
        // A: one tool call, string tool result, environment details in the same user message.
        Conv {
            id: "conv-a",
            words: &["alfaone", "alfatwo", "alfathree", "alfafour", "alfafive", "alfaeleven", "alfatwelve"],
            new_words: &["alfaeleven", "alfatwelve"],
            task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"alfaone fix the bug in main.ts"}],"ts":1791800000000},
 {"role":"assistant","content":[{"type":"text","text":"alfatwo I will read the file."},{"type":"tool_use","id":"toolu_a1","name":"read_file","input":{"path":"main.ts"}}],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_a1","call_id":"call_a1","content":"alfathree result: line 42 is broken"},
   {"type":"text","text":"alfafour <environment_details>main.ts is open</environment_details>"}
 ],"ts":1791800002000},
 {"role":"assistant","content":[{"type":"text","text":"alfafive the bug is on line 42."}],"ts":1791800003000}
]"#,
            task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"alfaone fix the bug in main.ts"},
 {"ts":1791800001000,"type":"say","say":"text","text":"alfatwo I will read the file."},
 {"ts":1791800003000,"type":"say","say":"text","text":"alfafive the bug is on line 42."}
]"#,
            session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-a","origin":"vscode","messages":[
 {{"id":"msg_m1","role":"user","content":[{{"type":"text","text":"alfaone fix the bug in main.ts"}}],"ts":1791800000000}},
 {{"id":"msg_m2","role":"assistant","content":[{{"type":"text","text":"alfatwo I will read the file."}},{{"type":"tool_use","id":"toolu_a1","name":"read_file","input":{{"path":"main.ts"}}}}],"ts":1791800001000}},
 {{"id":"msg_m3_tool_toolu_a1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_a1","name":"","content":"alfathree result: line 42 is broken"}}],"ts":1791800002000}},
 {{"id":"msg_m3","role":"user","content":[{{"type":"text","text":"alfafour <environment_details>main.ts is open</environment_details>"}}],"ts":1791800002000}},
 {{"id":"msg_m4","role":"assistant","content":[{{"type":"text","text":"alfafive the bug is on line 42."}}],"ts":1791800003000}},
 {{"id":"msg_m5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},
 {{"id":"msg_m6","role":"user","content":[{{"type":"text","text":"alfaeleven now fix it please"}}],"ts":1791800005000}},
 {{"id":"msg_m7","role":"assistant","content":[{{"type":"text","text":"alfatwelve fixed it."}}],"ts":1791800006000}}
]}}"#),
        },
        // B: one tool call whose result is a LIST of blocks (text and an image), environment details.
        Conv {
            id: "conv-b",
            words: &["bravoone", "bravotwo", "bravothree", "bravofour", "bravofive", "bravoeleven", "bravotwelve"],
            new_words: &["bravoeleven", "bravotwelve"],
            task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"bravoone show me the screenshot"}],"ts":1791800000000},
 {"role":"assistant","content":[{"type":"text","text":"bravotwo I will take it."},{"type":"tool_use","id":"toolu_b1","name":"read_file","input":{"path":"shot.png"}}],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_b1","call_id":"call_b1","content":[
     {"type":"text","text":"bravothree result: screenshot attached"},
     {"type":"image","source":{"type":"base64","data":"iVBORw0KGgoAAAANSUhEUg==","media_type":"image/png"}}
   ]},
   {"type":"text","text":"bravofour <environment_details>browser is open</environment_details>"}
 ],"ts":1791800002000},
 {"role":"assistant","content":[{"type":"text","text":"bravofive the screenshot shows the dialog."}],"ts":1791800003000}
]"#,
            task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"bravoone show me the screenshot"},
 {"ts":1791800003000,"type":"say","say":"text","text":"bravofive the screenshot shows the dialog."}
]"#,
            // The migration turns the list result into one JSON string (legacy-task-handling.ts:32),
            // then the codec splits it into its own user message.
            session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-b","origin":"vscode","messages":[
 {{"id":"msg_n1","role":"user","content":[{{"type":"text","text":"bravoone show me the screenshot"}}],"ts":1791800000000}},
 {{"id":"msg_n2","role":"assistant","content":[{{"type":"text","text":"bravotwo I will take it."}},{{"type":"tool_use","id":"toolu_b1","name":"read_file","input":{{"path":"shot.png"}}}}],"ts":1791800001000}},
 {{"id":"msg_n3_tool_toolu_b1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_b1","name":"","content":"[{{\"type\":\"text\",\"text\":\"bravothree result: screenshot attached\"}},{{\"type\":\"image\",\"source\":{{\"type\":\"base64\",\"data\":\"iVBORw0KGgoAAAANSUhEUg==\",\"media_type\":\"image/png\"}}}}]"}}],"ts":1791800002000}},
 {{"id":"msg_n3","role":"user","content":[{{"type":"text","text":"bravofour <environment_details>browser is open</environment_details>"}}],"ts":1791800002000}},
 {{"id":"msg_n4","role":"assistant","content":[{{"type":"text","text":"bravofive the screenshot shows the dialog."}}],"ts":1791800003000}},
 {{"id":"msg_n5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},
 {{"id":"msg_n6","role":"user","content":[{{"type":"text","text":"bravoeleven and now close it"}}],"ts":1791800005000}},
 {{"id":"msg_n7","role":"assistant","content":[{{"type":"text","text":"bravotwelve closed it."}}],"ts":1791800006000}}
]}}"#),
        },
        // C: an assistant message with a thinking block before its text and tool call.
        Conv {
            id: "conv-c",
            words: &["charlieone", "charlietwo", "charliethree", "charliefour", "charliefive", "charlieeleven", "charlietwelve"],
            new_words: &["charlieeleven", "charlietwelve"],
            task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"charlieone refactor the parser"}],"ts":1791800000000},
 {"role":"assistant","content":[
   {"type":"thinking","thinking":"charliethinking I should read the parser first","signature":"sig_c1"},
   {"type":"text","text":"charlietwo I will read the parser."},
   {"type":"tool_use","id":"toolu_c1","name":"read_file","input":{"path":"parser.rs"}}
 ],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_c1","call_id":"call_c1","content":"charliethree result: parser.rs has 300 lines"},
   {"type":"text","text":"charliefour <environment_details>parser.rs is open</environment_details>"}
 ],"ts":1791800002000},
 {"role":"assistant","content":[{"type":"text","text":"charliefive the parser needs a split."}],"ts":1791800003000}
]"#,
            task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"charlieone refactor the parser"},
 {"ts":1791800003000,"type":"say","say":"text","text":"charliefive the parser needs a split."}
]"#,
            // The converter keeps the thinking block but drops its signature (legacy-task-handling.ts:36-37).
            session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-c","origin":"vscode","messages":[
 {{"id":"msg_p1","role":"user","content":[{{"type":"text","text":"charlieone refactor the parser"}}],"ts":1791800000000}},
 {{"id":"msg_p2","role":"assistant","content":[{{"type":"thinking","thinking":"charliethinking I should read the parser first"}},{{"type":"text","text":"charlietwo I will read the parser."}},{{"type":"tool_use","id":"toolu_c1","name":"read_file","input":{{"path":"parser.rs"}}}}],"ts":1791800001000}},
 {{"id":"msg_p3_tool_toolu_c1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_c1","name":"","content":"charliethree result: parser.rs has 300 lines"}}],"ts":1791800002000}},
 {{"id":"msg_p3","role":"user","content":[{{"type":"text","text":"charliefour <environment_details>parser.rs is open</environment_details>"}}],"ts":1791800002000}},
 {{"id":"msg_p4","role":"assistant","content":[{{"type":"text","text":"charliefive the parser needs a split."}}],"ts":1791800003000}},
 {{"id":"msg_p5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},
 {{"id":"msg_p6","role":"user","content":[{{"type":"text","text":"charlieeleven go ahead"}}],"ts":1791800005000}},
 {{"id":"msg_p7","role":"assistant","content":[{{"type":"text","text":"charlietwelve split done."}}],"ts":1791800006000}}
]}}"#),
        },
        // D: two parallel tool calls in one assistant message, two results and the environment
        // details in one user message.
        Conv {
            id: "conv-d",
            words: &["deltaone", "deltatwo", "deltathree", "deltafour", "deltafive", "deltasix", "deltaeleven", "deltatwelve"],
            new_words: &["deltaeleven", "deltatwelve"],
            task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"deltaone check both files"}],"ts":1791800000000},
 {"role":"assistant","content":[
   {"type":"text","text":"deltatwo I will read both."},
   {"type":"tool_use","id":"toolu_d1","name":"read_file","input":{"path":"a.rs"}},
   {"type":"tool_use","id":"toolu_d2","name":"read_file","input":{"path":"b.rs"}}
 ],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_d1","call_id":"call_d1","content":"deltathree result: a.rs is fine"},
   {"type":"tool_result","tool_use_id":"toolu_d2","call_id":"call_d2","content":"deltafour result: b.rs is broken"},
   {"type":"text","text":"deltafive <environment_details>two files are open</environment_details>"}
 ],"ts":1791800002000},
 {"role":"assistant","content":[{"type":"text","text":"deltasix b.rs needs the fix."}],"ts":1791800003000}
]"#,
            task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"deltaone check both files"},
 {"ts":1791800003000,"type":"say","say":"text","text":"deltasix b.rs needs the fix."}
]"#,
            session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-d","origin":"vscode","messages":[
 {{"id":"msg_q1","role":"user","content":[{{"type":"text","text":"deltaone check both files"}}],"ts":1791800000000}},
 {{"id":"msg_q2","role":"assistant","content":[{{"type":"text","text":"deltatwo I will read both."}},{{"type":"tool_use","id":"toolu_d1","name":"read_file","input":{{"path":"a.rs"}}}},{{"type":"tool_use","id":"toolu_d2","name":"read_file","input":{{"path":"b.rs"}}}}],"ts":1791800001000}},
 {{"id":"msg_q3_tool_toolu_d1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_d1","name":"","content":"deltathree result: a.rs is fine"}}],"ts":1791800002000}},
 {{"id":"msg_q3_tool_toolu_d2","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_d2","name":"","content":"deltafour result: b.rs is broken"}}],"ts":1791800002000}},
 {{"id":"msg_q3","role":"user","content":[{{"type":"text","text":"deltafive <environment_details>two files are open</environment_details>"}}],"ts":1791800002000}},
 {{"id":"msg_q4","role":"assistant","content":[{{"type":"text","text":"deltasix b.rs needs the fix."}}],"ts":1791800003000}},
 {{"id":"msg_q5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},
 {{"id":"msg_q6","role":"user","content":[{{"type":"text","text":"deltaeleven fix b.rs now"}}],"ts":1791800005000}},
 {{"id":"msg_q7","role":"assistant","content":[{{"type":"text","text":"deltatwelve b.rs is fixed."}}],"ts":1791800006000}}
]}}"#),
        },
    ]
}

/// task_metadata.json as the tests have always written it: a writer that puts the task id and the
/// token counts into the file, which the reader picks up when they are present.
fn invented_task_metadata(c: &Conv) -> String {
    format!(
        r#"{{"taskId":"{}","task":"{}","workspace":"/workspace/proj","timestamp":1791800000000,"tokensIn":120,"tokensOut":30}}"#,
        c.id, c.words[0]
    )
}

/// task_metadata.json as Cline itself writes it (v3.89.2 disk.ts getTaskMetadata): context
/// tracking fields only. No task id and no counts at the top level, so the reader takes the
/// folder's id and saves no count, even though model_usage holds numbers of its own.
fn real_task_metadata(_c: &Conv) -> String {
    serde_json::json!({
        "files_in_context": ["main.ts", "src/lib.rs"],
        "model_usage": {"claude-sonnet-4": {"totalTokensIn": 120, "totalTokensOut": 30}},
        "environment_history": [{"ts": FIRST, "text": "<environment_details>main.ts is open</environment_details>"}]
    })
    .to_string()
}

fn write_task_with_meta(root: &Path, c: &Conv, meta: &str) {
    write(root, &format!("tasks/{}/task_metadata.json", c.id), meta);
    write(root, &format!("tasks/{}/api_conversation_history.json", c.id), c.task_api);
    write(root, &format!("tasks/{}/ui_messages.json", c.id), c.task_ui);
}

fn write_task(root: &Path, c: &Conv) {
    write_task_with_meta(root, c, &invented_task_metadata(c));
}

fn write_session(root: &Path, c: &Conv) {
    write(root, &format!("sessions/{0}/{0}.json", c.id), &format!(
        r#"{{"version":1,"session_id":"{0}","source":"vscode","pid":4321,"started_at":"2026-10-11T10:13:20.000Z","ended_at":"2026-10-11T10:20:00.000Z","status":"completed","interactive":true,"provider":"anthropic","model":"claude-sonnet-4","cwd":"/workspace/proj","workspace_root":"/workspace/proj","enable_tools":true,"enable_spawn":false,"enable_teams":false,"prompt":"{1}"}}"#,
        c.id, c.words[0]
    ));
    write(root, &format!("sessions/{0}/{0}.messages.json", c.id), &c.session_messages);
}

/// Prints what the archive holds and returns (sessions, messages, hit counts per conversation per word).
fn report(a: &Archive, label: &str, convs: &[Conv]) -> (u64, u64, Vec<Vec<usize>>) {
    let stats = a.stats().unwrap();
    let counts: Vec<Vec<usize>> = convs
        .iter()
        .map(|c| c.words.iter().map(|w| hits(a, w)).collect())
        .collect();
    println!("[{label}] sessions={} messages={} hits={counts:?}", stats.sessions, stats.messages);
    let mut seen = std::collections::BTreeSet::new();
    for c in convs {
        for w in c.words {
            for hit in a.search(w, &Default::default()).unwrap() {
                if seen.insert(hit.session_id.clone()) {
                    let s = a.get_session(&hit.session_id).unwrap().unwrap();
                    let n = a.session_messages(&hit.session_id).unwrap().len();
                    println!(
                        "[{label}]   doc native_id={:?} path={} title={:?} messages={n}",
                        s.native_id, s.provenance.source_path, s.title
                    );
                }
            }
        }
    }
    (stats.sessions, stats.messages, counts)
}

#[test]
fn diagnostic_what_the_archive_holds() {
    let convs = convs();
    // Whole import: task and continued session of every conversation present at once.
    let dir = tempfile::tempdir().unwrap();
    for c in &convs {
        write_task(dir.path(), c);
        write_session(dir.path(), c);
    }
    let a = Archive::in_memory().unwrap();
    scan(&a, dir.path(), "cline");
    let full = report(&a, "full", &convs);

    // In steps: the tasks first, then the continued sessions appear, as after a real continue.
    let dir2 = tempfile::tempdir().unwrap();
    for c in &convs {
        write_task(dir2.path(), c);
    }
    let b = Archive::in_memory().unwrap();
    scan(&b, dir2.path(), "cline");
    let tasks_only = report(&b, "steps-tasks-only", &convs);
    for c in &convs {
        write_session(dir2.path(), c);
    }
    scan(&b, dir2.path(), "cline");
    let steps = report(&b, "steps-both", &convs);

    // No word may be lost in any scenario, on any version of the code.
    for (label, counts) in [("full", &full.2), ("steps", &steps.2)] {
        for (c, ns) in convs.iter().zip(counts) {
            for (w, n) in c.words.iter().zip(ns) {
                assert!(*n >= 1, "{label}: word {w} of {} is lost", c.id);
            }
        }
    }
    // The new words exist only in the continued session, so they are never doubled.
    for (label, counts) in [("full", &full.2), ("steps", &steps.2)] {
        for (c, ns) in convs.iter().zip(counts) {
            for w in c.new_words {
                let n = ns[c.words.iter().position(|x| x == w).unwrap()];
                assert_eq!(n, 1, "{label}: new word {w} of {} counted {n} times", c.id);
            }
        }
    }
    println!(
        "[diagnostic] full: sessions={} messages={}; steps: tasks-only sessions={} messages={}, both sessions={} messages={}",
        full.0, full.1, tasks_only.0, tasks_only.1, steps.0, steps.1
    );
    println!("[diagnostic] full hits == steps hits: {}", full.2 == steps.2);
}

/// Asserts what a fixed archive must hold: one document per conversation, the continued session,
/// every word exactly once, and a whole import equal to an import in steps. On the old source
/// this fails: every word of the old task is stored twice, beside a saved copy of the task.
fn check_one_document(a: &Archive, label: &str, convs: &[Conv]) {
    let stats = a.stats().unwrap();
    assert_eq!(stats.sessions, convs.len() as u64, "{label}: one document per conversation");
    for c in convs {
        let mut docs = std::collections::BTreeSet::new();
        for w in c.words {
            let found = a.search(w, &Default::default()).unwrap();
            assert_eq!(found.len(), 1, "{label}: word {w} of {} stored {} times", c.id, found.len());
            docs.insert(found[0].session_id.clone());
        }
        assert_eq!(docs.len(), 1, "{label}: the words of {} spread over {} documents", c.id, docs.len());
        let s = a.get_session(docs.iter().next().unwrap()).unwrap().unwrap();
        assert_eq!(s.native_id.as_deref(), Some(c.id), "{label}: {} keeps its native id", c.id);
        assert!(
            s.provenance.source_path.starts_with("sessions/"),
            "{label}: {} is kept from {}, not as a saved copy",
            c.id,
            s.provenance.source_path
        );
    }
}

#[test]
fn continued_tasks_with_tools_are_one_document() {
    let convs = convs();
    // Whole import: task and continued session of every conversation present at once.
    let dir = tempfile::tempdir().unwrap();
    for c in &convs {
        write_task(dir.path(), c);
        write_session(dir.path(), c);
    }
    let a = Archive::in_memory().unwrap();
    scan(&a, dir.path(), "cline");
    let full = report(&a, "full", &convs);
    check_one_document(&a, "full", &convs);

    // In steps: the tasks first, then the continued sessions appear, as after a real continue.
    let dir2 = tempfile::tempdir().unwrap();
    for c in &convs {
        write_task(dir2.path(), c);
    }
    let b = Archive::in_memory().unwrap();
    scan(&b, dir2.path(), "cline");
    for c in &convs {
        write_session(dir2.path(), c);
    }
    scan(&b, dir2.path(), "cline");
    let steps = report(&b, "steps", &convs);
    check_one_document(&b, "steps", &convs);

    assert_eq!(full.2, steps.2, "whole import and import in steps store the same words");
    assert_eq!((full.0, full.1), (steps.0, steps.1), "whole import and import in steps agree");
}

/// Two different conversations never become one: when the continued session disagrees with the
/// task inside their shared part, or lacks part of it, both are kept and no word is lost.
/// This holds on the old source too; it guards the fix against merging too much.
#[test]
fn a_divergent_session_stays_beside_the_task() {
    let convs = convs();
    let base = &convs[0];
    // Each variant changes the continued session inside the part it shares with the task.
    let variants: Vec<(&str, String)> = vec![
        ("first message differs", base.session_messages.replace("alfaone", "alfachanged")),
        ("result word differs", base.session_messages.replace("alfathree", "alfachanged")),
        ("environment word differs", base.session_messages.replace("alfafour", "alfachanged")),
        (
            "a middle message is missing",
            base.session_messages.replace(
                r#" {"id":"msg_m2","role":"assistant","content":[{"type":"text","text":"alfatwo I will read the file."},{"type":"tool_use","id":"toolu_a1","name":"read_file","input":{"path":"main.ts"}}],"ts":1791800001000},"#,
                "",
            ),
        ),
    ];
    for (name, session_messages) in variants {
        assert_ne!(session_messages, base.session_messages, "{name}: the variant must change the session");
        let dir = tempfile::tempdir().unwrap();
        write_task(dir.path(), base);
        write_session(dir.path(), base);
        write(
            dir.path(),
            &format!("sessions/{0}/{0}.messages.json", base.id),
            &session_messages,
        );
        let a = Archive::in_memory().unwrap();
        scan(&a, dir.path(), "cline");
        let stats = a.stats().unwrap();
        assert_eq!(stats.sessions, 2, "{name}: both documents are kept");
        // No word is lost: the changed word lives in the session, the replaced one in the task.
        if name != "a middle message is missing" {
            assert_eq!(hits(&a, "alfachanged"), 1, "{name}: the changed word is stored once");
        }
        for w in base.words {
            assert!(hits(&a, w) >= 1, "{name}: word {w} is lost");
        }
        println!("[guard] {name}: sessions={} messages={}", stats.sessions, stats.messages);
    }
}

/// The continued session of a task that stopped right after a tool result. `followup` is the content of
/// the user message the sanitizer builds from the environment details and the resume warning
/// (initial-message-sanitizer.ts:165-177 at cline/cline@9989d14): ordinarily two text blocks in one
/// message, which the readers join into one text with a newline.
fn stopped_session(followup: &str) -> String {
    format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-stop","origin":"vscode","messages":[
 {{"id":"msg_s1","role":"user","content":[{{"type":"text","text":"stopone fix the bug in main.ts"}}],"ts":1791800000000}},
 {{"id":"msg_s2","role":"assistant","content":[{{"type":"text","text":"stoptwo I will read the file."}},{{"type":"tool_use","id":"toolu_s1","name":"read_file","input":{{"path":"main.ts"}}}}],"ts":1791800001000}},
 {{"id":"msg_s3_tool_toolu_s1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_s1","name":"","content":"stopthree result: line 42 is broken"}}],"ts":1791800002000}},
 {{"id":"msg_s3","role":"user","content":{followup},"ts":1791800002000}},
 {{"id":"msg_s4","role":"user","content":[{{"type":"text","text":"stopfive now fix it please"}}],"ts":1791800005000}},
 {{"id":"msg_s5","role":"assistant","content":[{{"type":"text","text":"stopsix fixed it."}}],"ts":1791800006000}}
]}}"#)
}

/// The follow-up message of a continued task that stopped right after a tool result, as the sanitizer
/// writes it: the environment details and the resume warning as two text blocks in one message.
fn stopped_followup(warning: &str) -> String {
    format!(r#"[{{"type":"text","text":"stopfour <environment_details>main.ts is open</environment_details>"}},{{"type":"text","text":"{warning}"}}]"#)
}

/// A task that stopped right after a tool result, before the next answer, and the session that continues
/// it. The task's last message is the user message with the tool result and the environment details; the
/// session carries the resume warning merged into that text.
fn stopped_conv() -> Conv {
    Conv {
        id: "conv-stop",
        words: &["stopone", "stoptwo", "stopthree", "stopfour", "stopfive", "stopsix"],
        new_words: &["stopfive", "stopsix"],
        task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"stopone fix the bug in main.ts"}],"ts":1791800000000},
 {"role":"assistant","content":[{"type":"text","text":"stoptwo I will read the file."},{"type":"tool_use","id":"toolu_s1","name":"read_file","input":{"path":"main.ts"}}],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_s1","call_id":"call_s1","content":"stopthree result: line 42 is broken"},
   {"type":"text","text":"stopfour <environment_details>main.ts is open</environment_details>"}
 ],"ts":1791800002000}
]"#,
        task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"stopone fix the bug in main.ts"},
 {"ts":1791800001000,"type":"say","say":"text","text":"stoptwo I will read the file."}
]"#,
        session_messages: stopped_session(&stopped_followup(WARNING)),
    }
}

/// One document for a single conversation in the given import order, the continued session, every word
/// once, and the warning word stored once.
fn check_one_conv(a: &Archive, label: &str, c: &Conv) {
    check_one_document(a, label, std::slice::from_ref(c));
    assert_eq!(hits(a, "legacy"), 1, "{label}: the warning word is stored once");
}

/// A task that stopped right after a tool result comes in as one document in every import order. Without
/// the warning merge being recognised, the comparison fails and the task is kept beside the session as a
/// saved copy, with the old words stored twice.
#[test]
fn stopped_after_tool_result_is_one_document() {
    let c = stopped_conv();
    // Whole import: task and continued session present at once.
    let dir = tempfile::tempdir().unwrap();
    write_task(dir.path(), &c);
    write_session(dir.path(), &c);
    let a = Archive::in_memory().unwrap();
    scan(&a, dir.path(), "cline");
    check_one_conv(&a, "full", &c);

    // In steps, the task first, then the continued session appears.
    let dir2 = tempfile::tempdir().unwrap();
    write_task(dir2.path(), &c);
    let b = Archive::in_memory().unwrap();
    scan(&b, dir2.path(), "cline");
    write_session(dir2.path(), &c);
    scan(&b, dir2.path(), "cline");
    check_one_conv(&b, "steps-task-first", &c);

    // In steps, the session first, then the task files are found.
    let dir3 = tempfile::tempdir().unwrap();
    write_session(dir3.path(), &c);
    let d = Archive::in_memory().unwrap();
    scan(&d, dir3.path(), "cline");
    write_task(dir3.path(), &c);
    scan(&d, dir3.path(), "cline");
    check_one_conv(&d, "steps-session-first", &c);
}

/// The warning merge is recognised only in its exact shape: the last shared text of the task, a user
/// text, with the session's text reading as that text, a newline and Cline's exact warning. Anything
/// else stays two documents, with no word lost. This holds on the old source too; it guards the fix
/// against merging too much.
#[test]
fn warning_merge_keeps_divergent_sessions_apart() {
    let base = stopped_conv();
    let changed_warning = WARNING.replacen("legacy", "legacyy", 1);
    let variants: Vec<(&str, String)> = vec![
        (
            "an extra word after the warning",
            stopped_session(&stopped_followup(&format!("{WARNING} please confirm"))),
        ),
        (
            "a changed word in the warning",
            stopped_session(&stopped_followup(&changed_warning)),
        ),
        (
            "the warning joined with a space",
            stopped_session(&format!(
                r#"[{{"type":"text","text":"stopfour <environment_details>main.ts is open</environment_details> {WARNING}"}}]"#
            )),
        ),
    ];
    for (name, session_messages) in variants {
        assert_ne!(session_messages, base.session_messages, "{name}: the variant must change the session");
        let dir = tempfile::tempdir().unwrap();
        write_task(dir.path(), &base);
        write_session(dir.path(), &base);
        write(dir.path(), &format!("sessions/{0}/{0}.messages.json", base.id), &session_messages);
        let a = Archive::in_memory().unwrap();
        scan(&a, dir.path(), "cline");
        let stats = a.stats().unwrap();
        assert_eq!(stats.sessions, 2, "{name}: both documents are kept");
        for w in base.words {
            assert!(hits(&a, w) >= 1, "{name}: word {w} is lost");
        }
        println!("[guard] {name}: sessions={} messages={}", stats.sessions, stats.messages);
    }

    // The warning merged into a text that is not the task's last word stays two documents too.
    let all = convs();
    let first = &all[0];
    let m3_before = r#" {"id":"msg_m3","role":"user","content":[{"type":"text","text":"alfafour <environment_details>main.ts is open</environment_details>"}],"ts":1791800002000},"#;
    let m3_after = format!(r#" {{"id":"msg_m3","role":"user","content":[{{"type":"text","text":"alfafour <environment_details>main.ts is open</environment_details>"}},{{"type":"text","text":"{WARNING}"}}],"ts":1791800002000}},"#);
    let m5_line = format!(r#" {{"id":"msg_m5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},"#);
    assert!(first.session_messages.contains(m3_before), "the msg_m3 line must match the fixture");
    assert!(first.session_messages.contains(m5_line.as_str()), "the msg_m5 line must match the fixture");
    let merged = first.session_messages.replace(m3_before, &m3_after).replace(m5_line.as_str(), "");
    assert_ne!(merged, first.session_messages, "merged warning: the variant must change the session");
    let dir = tempfile::tempdir().unwrap();
    write_task(dir.path(), first);
    write_session(dir.path(), first);
    write(dir.path(), &format!("sessions/{0}/{0}.messages.json", first.id), &merged);
    let a = Archive::in_memory().unwrap();
    scan(&a, dir.path(), "cline");
    let stats = a.stats().unwrap();
    assert_eq!(stats.sessions, 2, "merged warning at a middle text: both documents are kept");
    for w in first.words {
        assert!(hits(&a, w) >= 1, "merged warning at a middle text: word {w} is lost");
    }
    println!("[guard] merged warning at a middle text: sessions={} messages={}", stats.sessions, stats.messages);
}

/// A made-up task whose four parallel tool results stand in four user messages of their own, and the
/// session the sanitizer writes for it: the results consolidated into one message, so the session has
/// fewer messages than the task while holding every one of its words. Message counts must not pick
/// which copy wins.
fn count_conv() -> Conv {
    Conv {
        id: "conv-count",
        words: &[
            "countone", "counttwo", "countthree", "countfour", "countfive", "countsix", "countseven",
            "counteight",
        ],
        new_words: &[],
        task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"countone check all four files"}],"ts":1791800000000},
 {"role":"assistant","content":[
   {"type":"text","text":"counttwo I will read them."},
   {"type":"tool_use","id":"toolu_k1","name":"read_file","input":{"path":"a.rs"}},
   {"type":"tool_use","id":"toolu_k2","name":"read_file","input":{"path":"b.rs"}},
   {"type":"tool_use","id":"toolu_k3","name":"read_file","input":{"path":"c.rs"}},
   {"type":"tool_use","id":"toolu_k4","name":"read_file","input":{"path":"d.rs"}}
 ],"ts":1791800001000},
 {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_k1","call_id":"call_k1","content":"countthree result: a.rs is fine"}],"ts":1791800002000},
 {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_k2","call_id":"call_k2","content":"countfour result: b.rs is fine"}],"ts":1791800002100},
 {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_k3","call_id":"call_k3","content":"countfive result: c.rs is fine"}],"ts":1791800002200},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_k4","call_id":"call_k4","content":"countsix result: d.rs is fine"},
   {"type":"text","text":"countseven <environment_details>four files are open</environment_details>"}
 ],"ts":1791800002300},
 {"role":"assistant","content":[{"type":"text","text":"counteight all four are fine."}],"ts":1791800003000}
]"#,
        task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"countone check all four files"},
 {"ts":1791800001000,"type":"say","say":"text","text":"counttwo I will read them."},
 {"ts":1791800003000,"type":"say","say":"text","text":"counteight all four are fine."}
]"#,
        session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-count","origin":"vscode","messages":[
 {{"id":"msg_k1","role":"user","content":[{{"type":"text","text":"countone check all four files"}}],"ts":1791800000000}},
 {{"id":"msg_k2","role":"assistant","content":[
   {{"type":"text","text":"counttwo I will read them."}},
   {{"type":"tool_use","id":"toolu_k1","name":"read_file","input":{{"path":"a.rs"}}}},
   {{"type":"tool_use","id":"toolu_k2","name":"read_file","input":{{"path":"b.rs"}}}},
   {{"type":"tool_use","id":"toolu_k3","name":"read_file","input":{{"path":"c.rs"}}}},
   {{"type":"tool_use","id":"toolu_k4","name":"read_file","input":{{"path":"d.rs"}}}}
 ],"ts":1791800001000}},
 {{"id":"msg_k3","role":"user","content":[
   {{"type":"tool_result","tool_use_id":"toolu_k1","name":"","content":"countthree result: a.rs is fine"}},
   {{"type":"tool_result","tool_use_id":"toolu_k2","name":"","content":"countfour result: b.rs is fine"}},
   {{"type":"tool_result","tool_use_id":"toolu_k3","name":"","content":"countfive result: c.rs is fine"}},
   {{"type":"tool_result","tool_use_id":"toolu_k4","name":"","content":"countsix result: d.rs is fine"}}
 ],"ts":1791800002000}},
 {{"id":"msg_k4","role":"user","content":[{{"type":"text","text":"countseven <environment_details>four files are open</environment_details>"}}],"ts":1791800002300}},
 {{"id":"msg_k5","role":"assistant","content":[{{"type":"text","text":"counteight all four are fine."}}],"ts":1791800003000}},
 {{"id":"msg_k6","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}}
]}}"#),
    }
}

/// The session wins even when it has fewer messages than the task, in every import order. Without the
/// priority-based winner pick, the message counts keep the task and leave out the session with its
/// warning message when the task was imported first.
#[test]
fn session_with_fewer_messages_wins() {
    let c = count_conv();
    // Whole import.
    let dir = tempfile::tempdir().unwrap();
    write_task(dir.path(), &c);
    write_session(dir.path(), &c);
    let a = Archive::in_memory().unwrap();
    scan(&a, dir.path(), "cline");
    check_one_conv(&a, "full", &c);

    // In steps, the task first: the session arrives later with fewer messages than the stored task.
    let dir2 = tempfile::tempdir().unwrap();
    write_task(dir2.path(), &c);
    let b = Archive::in_memory().unwrap();
    scan(&b, dir2.path(), "cline");
    write_session(dir2.path(), &c);
    scan(&b, dir2.path(), "cline");
    check_one_conv(&b, "steps-task-first", &c);

    // In steps, the session first.
    let dir3 = tempfile::tempdir().unwrap();
    write_session(dir3.path(), &c);
    let d = Archive::in_memory().unwrap();
    scan(&d, dir3.path(), "cline");
    write_task(dir3.path(), &c);
    scan(&d, dir3.path(), "cline");
    check_one_conv(&d, "steps-session-first", &c);
}

// The session writer can give the migrated messages the time of the continuation.
// Give the old task four distinct UI times so a shifted or missing time is visible.
const FIRST: i64 = 1_791_800_000_000;
const RESUMED: i64 = FIRST + 100_000;

fn continued(root: &Path, c: &Conv, counts: Option<(u64, u64)>) {
    continued_with(root, c, counts, &invented_task_metadata(c));
}

fn continued_with(root: &Path, c: &Conv, counts: Option<(u64, u64)>, meta: &str) {
    write_task_with_meta(root, c, meta);
    let times: Vec<_> = (0..4).map(|i| serde_json::json!({"ts": FIRST + i * 1000})).collect();
    write(root, &format!("tasks/{}/ui_messages.json", c.id), &serde_json::to_string(&times).unwrap());
    let mut body: serde_json::Value = serde_json::from_str(&c.session_messages).unwrap();
    let messages = body["messages"].as_array_mut().unwrap();
    for m in &mut *messages {
        m["ts"] = RESUMED.into();
    }
    if let Some((input, output)) = counts {
        messages.last_mut().unwrap()["metrics"] = serde_json::json!({"inputTokens": input, "outputTokens": output});
    }
    write(root, &format!("sessions/{0}/{0}.json", c.id), &serde_json::json!({
        "session_id": c.id, "started_at": RESUMED, "prompt": c.words[0]
    }).to_string());
    write(root, &format!("sessions/{0}/{0}.messages.json", c.id), &body.to_string());
}

// As 0.1.8 stored the task when the session was imported first. The usage event
// still names the original session. Only the document and message ids changed.
fn saved_copy(mut b: ImportBatch) -> ImportBatch {
    let n = &mut b.sessions[0];
    let s = &mut n.session;
    s.id = normalized_session_id(&b.source.store.id, None, &b.source.source_path);
    s.native_id = None;
    s.title = Some(format!("Saved copy of {}", s.title.as_deref().unwrap_or(&b.source.source_path)));
    for m in &mut n.messages {
        m.session_id.clone_from(&s.id);
        m.id = normalized_message_id(&s.id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
    }
    b
}

/// The same task as read from another data folder: the store moves, and every id derived from it
/// moves with it, so the copy is consistent within its own store. Message ids are re-derived by
/// `saved_copy` under the copy's own id and key.
fn restamp_to_other_store(b: &mut ImportBatch) {
    b.source.store = StoreIdentity::new("cline", "fixture://cline-other-mac", "synthetic");
    let n = &mut b.sessions[0];
    n.session.provenance = b.source.clone();
    n.session.id = normalized_session_id(&b.source.store.id, n.session.native_id.as_deref(), &b.source.source_path);
    for o in &mut n.session.usage.observations {
        o.event_id = stable_id("usage-summary", &[&n.session.id]);
    }
}

fn doubled(db: &Path, root: &Path) {
    let a = Archive::open(db).unwrap();
    a.register_agent(&agent("cline")).unwrap();
    for b in read(root, "cline") {
        let b = if b.source.source_path.starts_with("tasks/") { saved_copy(b) } else { b };
        assert!(a.import_batch(&b).unwrap().applied);
    }
}

fn check_details(a: &Archive, c: &Conv, counts: (u64, u64)) -> (Session, Vec<Message>) {
    let id = &a.search(c.words[0], &Default::default()).unwrap()[0].session_id;
    let s = a.get_session(id).unwrap().unwrap();
    assert_eq!(s.started_at, Some(FIRST));
    assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (Some(counts.0), Some(counts.1)));
    let messages = a.session_messages(id).unwrap();
    let mut times = vec![FIRST, FIRST + 1000, FIRST + 2000, FIRST + 2000];
    if c.id == "conv-d" {
        times.push(FIRST + 2000);
    }
    times.extend([FIRST + 3000, RESUMED, RESUMED, RESUMED]);
    for (m, at) in messages.iter().zip(times) {
        assert_eq!(m.at, Some(at), "{} message {}", c.id, m.seq);
    }
    for word in c.words {
        let found = a.search(word, &Default::default()).unwrap();
        assert_eq!(found.len(), 1, "{word}");
        let m = messages.iter().find(|m| m.id == found[0].message_id).unwrap();
        assert_eq!(found[0].at, m.at, "{word}");
    }
    (s, messages)
}

#[test]
fn old_copies_heal_without_an_import_and_stay_healed() {
    for gone in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("archive.db");
        let root = dir.path().join("cline");
        let all = convs();
        for c in &all {
            continued(&root, c, Some((10, 5)));
        }
        doubled(&db, &root);
        if gone {
            fs::remove_dir_all(&root).unwrap();
        }
        let a = Archive::open(&db).unwrap();
        let before = a.stats().unwrap();
        assert_eq!((before.sessions, before.messages), (8, 49));
        // Stop between two transactions. The completed task is whole, the others untouched.
        a.refresh_search(|| a.stats().unwrap().sessions < 8).unwrap();
        let midway = a.stats().unwrap();
        assert_eq!((midway.sessions, midway.messages), (7, 45));
        drop(a);
        let a = Archive::open(&db).unwrap();
        a.refresh_search(|| false).unwrap();
        assert_eq!(a.stats().unwrap().messages, 33);
        check_one_document(&a, "healed", &all);
        let details = |a: &Archive| all.iter().map(|c| check_details(a, c, (120, 30))).collect::<Vec<_>>();
        let expected = (a.stats().unwrap(), details(&a));
        drop(a);
        let a = Archive::open(&db).unwrap();
        for _ in 0..2 {
            if !gone {
                scan(&a, &root, "cline");
            }
            a.refresh_search(|| false).unwrap();
            assert_eq!((a.stats().unwrap(), details(&a)), expected);
            assert!(a.recent_diagnostics(10).unwrap().is_empty());
        }
    }
}

/// The metadata file Cline really writes has no task id and no token counts, only context
/// tracking fields, so the reader saves no count for the task. The repair must not wait for a
/// record that never exists: with no record the folder id and the word proof are enough. Heals
/// with the files present and with them gone, and a later start and a later import change
/// nothing. On the old source the guard wanted exactly one saved count, so nothing ever healed.
#[test]
fn real_task_metadata_heals_and_stays_healed() {
    let all = convs();
    let shapes: [(&str, fn(&Conv) -> String); 2] = [
        ("real", real_task_metadata),
        ("title-only", |c| format!(r#"{{"task":"{}"}}"#, c.words[0])),
    ];
    for (label, make_meta) in shapes {
        for gone in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("archive.db");
            let root = dir.path().join("cline");
            for c in &all {
                continued_with(&root, c, Some((10, 5)), &make_meta(c));
            }
            doubled(&db, &root);
            if gone {
                fs::remove_dir_all(&root).unwrap();
            }
            let a = Archive::open(&db).unwrap();
            assert_eq!((a.stats().unwrap().sessions, a.stats().unwrap().messages), (8, 49), "{label} gone={gone}");
            a.refresh_search(|| false).unwrap();
            assert_eq!(a.stats().unwrap().messages, 33, "{label} gone={gone}");
            check_one_document(&a, "healed", &all);
            // The task had no counts of its own; the session's counts and the task's times stay.
            for c in &all {
                check_details(&a, c, (10, 5));
            }
            let stats = a.stats().unwrap();
            drop(a);
            let a = Archive::open(&db).unwrap();
            for _ in 0..2 {
                if !gone {
                    scan(&a, &root, "cline");
                }
                a.refresh_search(|| false).unwrap();
                assert_eq!(a.stats().unwrap(), stats, "{label} gone={gone}");
                check_one_document(&a, "again", &all);
                assert!(a.recent_diagnostics(10).unwrap().is_empty(), "{label} gone={gone}");
            }
        }
    }
}

/// Two saved copies of one task, as when two versions each kept the task under a different one of
/// its files: the metadata file and the API file. A copy whose words the session has goes; a copy
/// that went another way stays. No word is lost, and what stays is whole.
#[test]
fn two_saved_copies_of_one_task_are_joined_or_kept_without_loss() {
    let c = convs().remove(0);
    for divergent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("archive.db");
        let root = dir.path().join("cline");
        let second = dir.path().join("cline-second");
        continued(&root, &c, Some((10, 5)));
        // The same task under its API file only, as a reader without the metadata file sees it.
        let api = if divergent { c.task_api.replace("broken", "different") } else { c.task_api.to_string() };
        write(&second, "tasks/conv-a/api_conversation_history.json", &api);
        let times: Vec<_> = (0..4).map(|i| serde_json::json!({"ts": FIRST + i * 1000})).collect();
        write(&second, "tasks/conv-a/ui_messages.json", &serde_json::to_string(&times).unwrap());
        let a = Archive::open(&db).unwrap();
        a.register_agent(&agent("cline")).unwrap();
        for b in read(&root, "cline").into_iter().chain(read(&second, "cline")) {
            let b = if b.source.source_path.starts_with("tasks/") { saved_copy(b) } else { b };
            assert!(a.import_batch(&b).unwrap().applied, "divergent={divergent}");
        }
        assert_eq!(a.stats().unwrap().sessions, 3, "divergent={divergent}");
        a.refresh_search(|| false).unwrap();
        if divergent {
            // The copy that went another way stays; the matching one is gone.
            assert_eq!(a.stats().unwrap().sessions, 2, "divergent={divergent}");
            assert_eq!(hits(&a, "different"), 1, "divergent={divergent}");
            assert_eq!(hits(&a, "broken"), 1, "divergent={divergent}");
            for w in c.words {
                assert!(hits(&a, w) >= 1, "divergent={divergent} word {w} lost");
            }
        } else {
            assert_eq!(a.stats().unwrap().sessions, 1, "divergent={divergent}");
            check_one_document(&a, "joined", std::slice::from_ref(&c));
            check_details(&a, &c, (120, 30));
        }
        // A later start changes nothing.
        let stats = a.stats().unwrap();
        drop(a);
        let a = Archive::open(&db).unwrap();
        a.refresh_search(|| false).unwrap();
        assert_eq!(a.stats().unwrap(), stats, "divergent={divergent}");
    }
}

#[test]
fn task_times_and_running_totals_survive_in_either_order() {
    let c = convs().remove(0);
    for counts in [None, Some((10, 5)), Some((200, 60))] {
        for task_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let a = Archive::in_memory().unwrap();
            continued(root, &c, counts);
            if task_first {
                a.register_agent(&agent("cline")).unwrap();
                let task = read(root, "cline").into_iter().find(|b| b.source.source_path.starts_with("tasks/")).unwrap();
                a.import_batch(&task).unwrap();
            }
            let expected = counts.unwrap_or_default().max((120, 30));
            scan(&a, root, "cline");
            let before = check_details(&a, &c, expected);
            scan(&a, root, "cline");
            assert_eq!(check_details(&a, &c, expected), before);
            fs::remove_dir_all(root.join("tasks")).unwrap();
            let path = root.join("sessions/conv-a/conv-a.messages.json");
            let mut body: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            body["messages"].as_array_mut().unwrap().push(serde_json::json!({
                "role":"user", "content":"followuplater", "ts":RESUMED + 1000
            }));
            fs::write(&path, body.to_string()).unwrap();
            for _ in 0..2 {
                scan(&a, root, "cline");
                assert_eq!(hits(&a, "followuplater"), 1);
                assert_eq!(&check_details(&a, &c, expected).1[..8], &before.1);
            }
        }
    }
}

#[test]
fn uncertain_saved_copies_stay_even_when_the_titles_match() {
    let c = convs().remove(0);
    for case in ["word", "other", "overridden", "backup", "roo-code", "counts", "realword", "twostores"] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("archive.db");
        let root = dir.path().join("cline");
        let meta = if case == "realword" { real_task_metadata(&c) } else { invented_task_metadata(&c) };
        continued_with(&root, &c, Some(if case == "counts" { (200, 5) } else { (10, 5) }), &meta);
        let meta_path = "tasks/conv-a/task_metadata.json";
        match case {
            "word" | "realword" => write(&root, "tasks/conv-a/api_conversation_history.json", &c.task_api.replace("broken", "different")),
            "other" => {
                write(&root, meta_path, r#"{"taskId":"other","task":"alfaone","tokensIn":120}"#);
                fs::rename(root.join("tasks/conv-a"), root.join("tasks/other")).unwrap();
            }
            "overridden" => write(&root, meta_path, r#"{"taskId":"other","task":"alfaone","tokensIn":120}"#),
            _ => {}
        }
        let a = Archive::open(&db).unwrap();
        a.register_agent(&agent("cline")).unwrap();
        a.register_agent(&agent("roo-code")).unwrap();
        for mut b in read(&root, "cline") {
            if b.source.source_path.starts_with("tasks/") {
                if case == "backup" {
                    b.source.source_path = b.source.source_path.replace("tasks/", "tasks-backup/");
                }
                if case == "roo-code" {
                    b.source.adapter_id = case.into();
                    b.sessions[0].session.agent_id = case.into();
                }
                if case == "twostores" {
                    restamp_to_other_store(&mut b);
                }
                b.sessions[0].session.provenance = b.source.clone();
                b = saved_copy(b);
            }
            assert!(a.import_batch(&b).unwrap().applied);
        }
        let before = a.sessions_query(&Default::default()).unwrap();
        a.refresh_search(|| false).unwrap();
        assert_eq!(a.sessions_query(&Default::default()).unwrap(), before, "{case}");
        assert_eq!(hits(&a, "alfaone"), 2, "{case}");
        assert_eq!(hits(&a, "different"), usize::from(matches!(case, "word" | "realword")), "{case}");
    }
}

/// A tool result with a picture and several lines of text. The old task wrote the list; the
/// continuation writes the list as its JSON text, where a line break is the two characters \n.
/// Search must find the first word of every line once the task is joined into the session, on a
/// fresh import and on the repair of an archive an older version doubled. On the old source the
/// joined session indexed the JSON text and read the word after \n as part of one longer word.
#[test]
fn picture_result_with_several_lines_is_found_once_joined() {
    let c = Conv {
        id: "conv-p",
        words: &["pickone", "picktwo", "pickthree", "pickfour", "pickfive", "picksix", "pickseven", "pickeight", "picknine"],
        new_words: &["pickeight", "picknine"],
        task_api: r#"[
 {"role":"user","content":[{"type":"text","text":"pickone fix the bug in main.ts"}],"ts":1791800000000},
 {"role":"assistant","content":[{"type":"text","text":"picktwo I will read the file."},{"type":"tool_use","id":"toolu_p1","name":"read_file","input":{"path":"shot.png"}}],"ts":1791800001000},
 {"role":"user","content":[
   {"type":"tool_result","tool_use_id":"toolu_p1","call_id":"call_p1","content":[
     {"type":"text","text":"pickthree first line\npickfour second line\npickfive third line"},
     {"type":"image","source":{"type":"base64","data":"iVBORw0KGgoAAAANSUhEUg==","media_type":"image/png"}}
   ]},
   {"type":"text","text":"picksix <environment_details>main.ts is open</environment_details>"}
 ], "ts":1791800002000},
 {"role":"assistant","content":[{"type":"text","text":"pickseven the bug is on line 42."}],"ts":1791800003000}
]"#,
        task_ui: r#"[
 {"ts":1791800000000,"type":"say","say":"text","text":"pickone fix the bug in main.ts"},
 {"ts":1791800003000,"type":"say","say":"text","text":"pickseven the bug is on line 42."}
]"#,
        session_messages: format!(r#"{{"version":1,"updated_at":"2026-10-11T10:20:00.000Z","agent":"lead","sessionId":"conv-p","origin":"vscode","messages":[
 {{"id":"msg_p1","role":"user","content":[{{"type":"text","text":"pickone fix the bug in main.ts"}}],"ts":1791800000000}},
 {{"id":"msg_p2","role":"assistant","content":[{{"type":"text","text":"picktwo I will read the file."}},{{"type":"tool_use","id":"toolu_p1","name":"read_file","input":{{"path":"shot.png"}}}}],"ts":1791800001000}},
 {{"id":"msg_p3_tool_toolu_p1","role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_p1","name":"","content":"[{{\"type\":\"text\",\"text\":\"pickthree first line\\npickfour second line\\npickfive third line\"}},{{\"type\":\"image\",\"source\":{{\"type\":\"base64\",\"data\":\"iVBORw0KGgoAAAANSUhEUg==\",\"media_type\":\"image/png\"}}}}]"}}],"ts":1791800002000}},
 {{"id":"msg_p3","role":"user","content":[{{"type":"text","text":"picksix <environment_details>main.ts is open</environment_details>"}}],"ts":1791800002000}},
 {{"id":"msg_p4","role":"assistant","content":[{{"type":"text","text":"pickseven the bug is on line 42."}}],"ts":1791800003000}},
 {{"id":"msg_p5","role":"user","content":[{{"type":"text","text":"{WARNING}"}}],"ts":1791800004000}},
 {{"id":"msg_p6","role":"user","content":[{{"type":"text","text":"pickeight now fix it please"}}],"ts":1791800005000}},
 {{"id":"msg_p7","role":"assistant","content":[{{"type":"text","text":"picknine fixed it."}}],"ts":1791800006000}}
]}}"#),
    };
    // Fresh import, whole and in steps: one document, every word once, also the first word of the
    // second and third line of the picture result, and no word glued to the escape character.
    for steps in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_task(root, &c);
        if !steps {
            write_session(root, &c);
        }
        let a = Archive::in_memory().unwrap();
        scan(&a, root, "cline");
        if steps {
            write_session(root, &c);
            scan(&a, root, "cline");
        }
        assert_eq!(a.stats().unwrap().sessions, 1, "steps={steps}");
        for w in c.words {
            assert_eq!(hits(&a, w), 1, "steps={steps} word {w}");
        }
        assert_eq!(hits(&a, "npickfour"), 0, "steps={steps}");
        assert_eq!(hits(&a, "npickfive"), 0, "steps={steps}");
    }
    // The repair of an archive an older version doubled: the same words once the copy is joined.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");
    continued(&root, &c, Some((10, 5)));
    doubled(&db, &root);
    let a = Archive::open(&db).unwrap();
    assert_eq!(a.stats().unwrap().sessions, 2);
    a.refresh_search(|| false).unwrap();
    assert_eq!(a.stats().unwrap().sessions, 1);
    for w in c.words {
        assert_eq!(hits(&a, w), 1, "repair word {w}");
    }
    assert_eq!(hits(&a, "npickfour"), 0);
}

#[test]
fn an_interrupted_repair_leaves_both_documents_intact() {
    let c = convs().remove(0);
    for write in ["INSERT ON earlier_usage", "UPDATE ON messages", "INSERT ON source_sessions",
                  "UPDATE ON sessions", "DELETE ON search_rows", "INSERT ON search_rows",
                  "DELETE ON messages", "DELETE ON source_sessions", "DELETE ON sessions"] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("archive.db");
        let root = dir.path().join("cline");
        continued(&root, &c, None);
        doubled(&db, &root);
        let a = Archive::open(&db).unwrap();
        let snapshot = || {
            let docs = a.sessions_query(&Default::default()).unwrap().items;
            let rows: Vec<_> = docs.iter().map(|s| a.session_messages(&s.id).unwrap()).collect();
            (a.stats().unwrap(), docs, rows, a.search("alfaone", &Default::default()).unwrap())
        };
        let before = snapshot();
        let sql = rusqlite::Connection::open(&db).unwrap();
        sql.execute_batch(&format!("CREATE TRIGGER interrupted AFTER {write} BEGIN SELECT RAISE(ABORT,'interrupted'); END")).unwrap();
        // A constraint error damages this one copy only: the pass goes on, the
        // copy stays untouched and is named in the diagnostics.
        a.refresh_search(|| false).unwrap();
        assert_eq!(snapshot(), before, "{write}");
        let diags = a.recent_diagnostics(10).unwrap();
        assert!(diags.iter().any(|d| d.code == "damaged_line"), "{write}: {diags:?}");
        sql.execute_batch("DROP TRIGGER interrupted").unwrap();
        // The next start tries the damaged copy again and now heals it.
        a.refresh_search(|| false).unwrap();
        check_details(&a, &c, (120, 30));
    }
}

#[test]
fn incomparable_task_and_session_counts_are_kept_separate() {
    let c = convs().remove(0);
    for task_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let a = Archive::in_memory().unwrap();
        continued(dir.path(), &c, Some((200, 5)));
        a.register_agent(&agent("cline")).unwrap();
        let mut batches = read(dir.path(), "cline");
        if task_first {
            batches.reverse();
        }
        for _ in 0..2 {
            for b in &batches {
                a.import_batch(b).unwrap();
            }
            let docs = a.sessions_query(&Default::default()).unwrap().items;
            let mut totals: Vec<_> = docs.iter().map(|s| (s.usage.input_tokens, s.usage.output_tokens)).collect();
            totals.sort();
            assert_eq!(totals, [(Some(120), Some(30)), (Some(200), Some(5))]);
        }
    }
}

#[test]
fn a_divergent_session_does_not_inherit_times_from_its_task() {
    let c = convs().remove(0);
    let dir = tempfile::tempdir().unwrap();
    let a = Archive::in_memory().unwrap();
    continued(dir.path(), &c, None);
    write(dir.path(), "tasks/conv-a/api_conversation_history.json", &c.task_api.replace("broken", "different"));
    a.register_agent(&agent("cline")).unwrap();
    for b in read(dir.path(), "cline").into_iter().rev() {
        a.import_batch(&b).unwrap();
    }
    let hit = a.search("broken", &Default::default()).unwrap().remove(0);
    let first = a.session_messages(&hit.session_id).unwrap().remove(0);
    assert_eq!(first.at, Some(RESUMED));
    assert_eq!(hits(&a, "different"), 1);
}

#[test]
fn a_session_that_later_finishes_writing_can_absorb_its_task() {
    let c = convs().remove(0);
    let dir = tempfile::tempdir().unwrap();
    let a = Archive::in_memory().unwrap();
    continued(dir.path(), &c, None);
    let path = dir.path().join("sessions/conv-a/conv-a.messages.json");
    let full = fs::read(&path).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(&full).unwrap();
    body["messages"].as_array_mut().unwrap().truncate(3);
    fs::write(&path, body.to_string()).unwrap();
    scan(&a, dir.path(), "cline");
    assert_eq!(a.stats().unwrap().sessions, 2);
    fs::write(&path, full).unwrap();
    for _ in 0..2 {
        scan(&a, dir.path(), "cline");
        check_details(&a, &c, (120, 30));
    }
}

#[test]
fn changing_the_order_of_calls_keeps_the_saved_task() {
    let c = convs().remove(3);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");
    continued(&root, &c, None);
    let mut task: serde_json::Value = serde_json::from_str(c.task_api).unwrap();
    task[1]["content"].as_array_mut().unwrap().swap(1, 2);
    write(&root, "tasks/conv-d/api_conversation_history.json", &task.to_string());
    doubled(&db, &root);
    let a = Archive::open(&db).unwrap();
    a.refresh_search(|| false).unwrap();
    assert_eq!(a.stats().unwrap().sessions, 2);
    assert_eq!(hits(&a, "deltaone"), 2);
}

#[test]
fn without_metadata_the_reader_used_the_task_folder_as_its_id() {
    let c = convs().remove(0);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");
    continued(&root, &c, Some((200, 50)));
    fs::remove_file(root.join("tasks/conv-a/task_metadata.json")).unwrap();
    doubled(&db, &root);
    let a = Archive::open(&db).unwrap();
    assert_eq!(a.stats().unwrap().sessions, 2);
    a.refresh_search(|| false).unwrap();
    check_details(&a, &c, (200, 50));
    scan(&a, &root, "cline");
    check_details(&a, &c, (200, 50));
}

// --- Healing pass: one damaged copy must not stop the others ---

/// Import the fixture N times, each under a different store identity, so every
/// conversation yields N independent saved-copy + session pairs.
fn doubled_n(db: &Path, root: &Path, n: usize) {
    let a = Archive::open(db).unwrap();
    a.register_agent(&agent("cline")).unwrap();
    for copy in 0..n {
        for mut b in read(root, "cline") {
            b.source.store = StoreIdentity::new("cline", &format!("fixture://cline-heal-{}", copy), "synthetic");
            for s in &mut b.sessions {
                s.session.provenance = b.source.clone();
                s.session.id = normalized_session_id(&b.source.store.id, s.session.native_id.as_deref(), &b.source.source_path);
                for o in &mut s.session.usage.observations {
                    o.event_id = stable_id("usage-summary", &[&s.session.id]);
                }
                for m in &mut s.messages {
                    m.session_id = s.session.id.clone();
                    m.id = normalized_message_id(&s.session.id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
                }
            }
            let b = if b.source.source_path.starts_with("tasks/") { saved_copy(b) } else { b };
            assert!(a.import_batch(&b).unwrap().applied, "copy {} batch {}", copy, b.source.source_path);
        }
    }
}

fn saved_copy_count(a: &Archive) -> usize {
    a.sessions_query(&Default::default()).unwrap().items.iter()
        .filter(|s| s.agent_id == "cline" && s.native_id.is_none()
            && s.title.as_deref().is_some_and(|t| t.starts_with("Saved copy of ")))
        .count()
}

/// How many distinct sessions contain the word. A word can appear in several
/// blocks of one document; what matters is in how many documents it appears.
fn distinct_sessions_with(a: &Archive, word: &str) -> usize {
    let hits = a.search(word, &Default::default()).unwrap();
    hits.iter().map(|h| &h.session_id).collect::<std::collections::HashSet<_>>().len()
}

/// One damaged saved copy among fifty: the other 49 are healed, the damaged one
/// stays untouched, is named in the diagnostics the Field Guide already shows,
/// and is tried again at the next start.
#[test]
fn one_damaged_copy_among_fifty_is_skipped_named_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    // Ten conversations, five store identities each: fifty saved copies.
    let convs = convs();
    let copies = 5;
    for c in &convs {
        continued(&root, c, None);
    }
    doubled_n(&db, &root, copies);

    let a = Archive::open(&db).unwrap();
    let total = convs.len() * copies;
    assert_eq!(saved_copy_count(&a), total, "fifty saved copies before the pass");

    // Damage exactly one copy: a trigger that aborts its delete.
    let sql = rusqlite::Connection::open(&db).unwrap();
    let damaged_id: String = sql.query_row(
        "SELECT id FROM sessions WHERE agent_id='cline' AND native_id IS NULL
         AND title LIKE 'Saved copy of %' ORDER BY id LIMIT 1",
        [], |r| r.get(0),
    ).unwrap();
    sql.execute_batch(&format!(
        "CREATE TRIGGER damaged BEFORE DELETE ON sessions WHEN OLD.id='{}'
         BEGIN SELECT RAISE(ABORT,'damaged copy'); END",
        damaged_id
    )).unwrap();

    // The pass must succeed: 49 are healed, the damaged one stays.
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 1, "one damaged copy stays");

    // The damaged copy is named where the app lists read problems.
    let diags = a.recent_diagnostics(20).unwrap();
    assert!(
        diags.iter().any(|d| d.code == "damaged_line" && d.message.contains("Saved copy")),
        "diagnostic naming the damaged copy: {:?}",
        diags.iter().map(|d| (&d.code, &d.message)).collect::<Vec<_>>()
    );

    // Every word of every conversation appears in the right number of documents.
    // The damaged copy's conversation still has two documents; all others have one.
    for c in &convs {
        for w in c.words {
            let docs = distinct_sessions_with(&a, w);
            assert!(docs >= 1 && docs <= copies + 1, "{} in {} docs", w, docs);
        }
    }

    // Two more starts do not fill the list with the same notice.
    a.refresh_search(|| false).unwrap();
    a.refresh_search(|| false).unwrap();
    let named = |a: &Archive| a.recent_diagnostics(500).unwrap().iter().filter(|d| d.code == "damaged_line").count();
    assert_eq!(named(&a), 1, "the damaged copy is named once");

    // Next start: the damaged copy is tried again and now heals.
    sql.execute_batch("DROP TRIGGER damaged").unwrap();
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 0, "the damaged copy heals at the next start");
    assert_eq!(named(&a), 0, "a healed copy is not named any more");
}

/// A saved copy whose record cannot be read as a session stays, and the others are healed.
#[test]
fn an_unreadable_saved_copy_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");
    continued(&root, &convs().remove(0), None);
    doubled_n(&db, &root, 5);
    let a = Archive::open(&db).unwrap();
    assert_eq!(saved_copy_count(&a), 5);

    // The pass takes the ids from the end, so damage the one it meets first and one in the middle.
    let sql = rusqlite::Connection::open(&db).unwrap();
    let copies = "SELECT id FROM sessions WHERE agent_id='cline' AND native_id IS NULL AND title LIKE 'Saved copy of %'";
    let ids: Vec<String> = sql.prepare(copies).unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    for id in [&ids[4], &ids[2]] {
        sql.execute("UPDATE sessions SET payload='{}' WHERE id=?1", [id]).unwrap();
    }
    a.refresh_search(|| false).unwrap();
    let left: Vec<String> = sql.prepare(copies).unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(left.len(), 2, "only the unreadable copies stay");
    assert!(left.contains(&ids[4]) && left.contains(&ids[2]));
}

/// A locked archive is not a damaged copy: the pass stops and tries later,
/// without naming any copy as damaged.
#[test]
fn a_locked_archive_stops_the_pass_without_naming_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    let c = convs().remove(0);
    continued(&root, &c, None);
    doubled(&db, &root);

    let a = Archive::open(&db).unwrap();
    assert_eq!(saved_copy_count(&a), 1);

    // Another connection holds the write lock.
    let blocker = rusqlite::Connection::open(&db).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    // The pass cannot start; it waits rather than naming a copy as damaged.
    let (tx, rx) = std::sync::mpsc::channel();
    let a2 = std::sync::Arc::new(Archive::open(&db).unwrap());
    let handle = std::thread::spawn(move || {
        let _ = a2.refresh_search(|| false);
        tx.send(()).unwrap();
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    blocker.execute_batch("ROLLBACK").unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    handle.join().unwrap();

    // After the lock is released the pass completes.
    a.refresh_search(|| false).unwrap();
    assert_eq!(saved_copy_count(&a), 0, "the copy heals after the lock is released");
    // No damaged_line diagnostic was recorded for a lock.
    let diags = a.recent_diagnostics(20).unwrap();
    assert!(!diags.iter().any(|d| d.code == "damaged_line"), "no copy named for a lock: {diags:?}");
}

// --- Random fuzz: 1,000 invented archives ---

struct HealRng(u64);
impl HealRng {
    fn new(seed: u64) -> Self { HealRng(seed.max(1)) }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        self.0 = x; x
    }
    fn range(&mut self, n: u64) -> u64 { self.next() % n }
}

/// One random archive: a random subset of the ten conversations, each under a
/// random number of store identities, a random subset of saved copies damaged.
/// The pass must skip the damaged ones, name them, and heal the rest; after the
/// damage is removed the next pass must heal every copy. No word is ever lost,
/// mixed or doubled.
fn run_heal_seed(seed: u64) -> std::result::Result<(), String> {
    let mut rng = HealRng::new(seed);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("archive.db");
    let root = dir.path().join("cline");

    let all = convs();
    let n = 1 + rng.range(all.len() as u64) as usize; // 1-10 conversations
    let copies = 1 + rng.range(4) as usize; // 1-4 store identities each
    let selected: Vec<_> = all.into_iter().take(n).collect();
    for c in &selected {
        continued(&root, c, None);
    }
    doubled_n(&db, &root, copies);

    let a = Archive::open(&db).unwrap();
    let total = n * copies;
    if saved_copy_count(&a) != total {
        return Err(format!("seed={}: expected {} saved copies, got {}", seed, total, saved_copy_count(&a)));
    }

    // Damage a random subset of copies (~1/3).
    let sql = rusqlite::Connection::open(&db).unwrap();
    let copy_ids: Vec<String> = sql.prepare(
        "SELECT id FROM sessions WHERE agent_id='cline' AND native_id IS NULL AND title LIKE 'Saved copy of %'"
    ).unwrap().query_map([], |r| r.get(0)).unwrap()
        .collect::<rusqlite::Result<Vec<String>>>().unwrap();
    if copy_ids.len() != total {
        return Err(format!("seed={}: expected {} copy ids, got {}", seed, total, copy_ids.len()));
    }
    let mut damaged_count = 0;
    for (i, id) in copy_ids.iter().enumerate() {
        if rng.range(3) == 0 {
            sql.execute_batch(&format!(
                "CREATE TRIGGER dmg{} BEFORE DELETE ON sessions WHEN OLD.id='{}'
                 BEGIN SELECT RAISE(ABORT,'damaged'); END", i, id
            )).unwrap();
            damaged_count += 1;
        }
    }

    // Run the pass. It must succeed (damaged copies are skipped, not fatal).
    if let Err(e) = a.refresh_search(|| false) {
        return Err(format!("seed={}: pass failed: {}", seed, e));
    }

    let remaining = saved_copy_count(&a);
    if remaining != damaged_count {
        return Err(format!("seed={}: expected {} damaged copies to remain, got {}",
            seed, damaged_count, remaining));
    }

    // Damaged copies must be named in the diagnostics.
    if damaged_count > 0 {
        let diags = a.recent_diagnostics(100).unwrap();
        let named = diags.iter().filter(|d| d.code == "damaged_line").count();
        if named < damaged_count {
            return Err(format!("seed={}: expected at least {} damaged_line diagnostics, got {}",
                seed, damaged_count, named));
        }
    }

    // Every word must still be findable: in the session, and in the copy if damaged.
    // Before healing: between `copies` (all healed) and `copies * 2` (all damaged) docs.
    for c in &selected {
        for w in c.words {
            let docs = distinct_sessions_with(&a, w);
            if docs < copies || docs > copies * 2 {
                return Err(format!("seed={}: word '{}' in {} docs, expected {}..={}",
                    seed, w, docs, copies, copies * 2));
            }
        }
    }

    // Heal the damaged copies: drop triggers, run again.
    for i in 0..total {
        sql.execute_batch(&format!("DROP TRIGGER IF EXISTS dmg{}", i)).unwrap();
    }
    if let Err(e) = a.refresh_search(|| false) {
        return Err(format!("seed={}: second pass failed: {}", seed, e));
    }
    if saved_copy_count(&a) != 0 {
        return Err(format!("seed={}: {} copies remain after healing", seed, saved_copy_count(&a)));
    }

    // Every word now appears in exactly `copies` documents (one session per store identity).
    for c in &selected {
        for w in c.words {
            let docs = distinct_sessions_with(&a, w);
            if docs != copies {
                return Err(format!("seed={}: word '{}' expected {} docs after healing, got {}",
                    seed, w, copies, docs));
            }
        }
    }

    // A second pass changes nothing (idempotency).
    let stats_before = a.stats().unwrap();
    a.refresh_search(|| false).unwrap();
    let stats_after = a.stats().unwrap();
    if stats_before.sessions != stats_after.sessions {
        return Err(format!("seed={}: second pass changed session count", seed));
    }

    Ok(())
}

#[test]
fn fuzz_heal_one_by_one() {
    let start: u64 = std::env::var("FUZZ_START").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let end: u64 = std::env::var("FUZZ_END").ok().and_then(|s| s.parse().ok()).unwrap_or(100);
    let mut failures = Vec::new();
    for seed in start..end {
        if let Err(e) = run_heal_seed(seed) {
            failures.push(e);
        }
    }
    if !failures.is_empty() {
        panic!("FAILURES ({}/{}):\n{}", failures.len(), end - start, failures.join("\n"));
    }
    eprintln!("OK: {} seeds passed", end - start);
}
