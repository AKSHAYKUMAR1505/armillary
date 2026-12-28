//! An old Cline task with tools, continued as a session, with both copies on disk the way Cline
//! itself writes them (cline/cline@9989d14 for the session side and the migration, tag v3.89.2 for
//! the old task files; file and line references are in the report arm-cline-2.md).
//!
//! Three tests: a diagnostic that prints what the archive holds, a fault test that expects one
//! document per conversation with every word once (it fails on the old source, which stores every
//! task word twice beside a saved copy), and a guard that divergent sessions stay two documents.
//! Every fixture is invented; no real session folder is read.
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

fn write_task(root: &Path, c: &Conv) {
    write(root, &format!("tasks/{}/task_metadata.json", c.id), &format!(
        r#"{{"taskId":"{}","task":"{}","workspace":"/workspace/proj","timestamp":1791800000000,"tokensIn":120,"tokensOut":30}}"#,
        c.id, c.words[0]
    ));
    write(root, &format!("tasks/{}/api_conversation_history.json", c.id), c.task_api);
    write(root, &format!("tasks/{}/ui_messages.json", c.id), c.task_ui);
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
