//! Competing transcripts, read through the built-in adapters.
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
    a.register_agent(&agent(id)).unwrap();
    for b in read(root, id) {
        a.clear_diagnostics(&b.source.key()).unwrap();
        a.import_batch(&b).unwrap();
    }
}

fn hits(a: &Archive, word: &str) -> usize {
    a.search(word, &Default::default()).unwrap().len()
}

const TASK: &str = "tasks/s/api_conversation_history.json";
const OLD: &str = r#"[{"role":"user","content":"question"},{"role":"assistant","content":"part"}]"#;

#[test]
fn live_task_precedes_a_divergent_backup() {
    for id in ["cline", "roo-code", "kilo-code", "continue"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (suffix, answer) in [("-backup", "discarded"), ("", "current")] {
            if id == "continue" {
                write(root, &format!("sessions{suffix}/s.json"), &format!(
                    r#"{{"sessionId":"s","history":[{{"message":{{"role":"assistant","content":"{answer}"}}}}]}}"#
                ));
            } else {
                write(root, &TASK.replace("tasks", &format!("tasks{suffix}")), &OLD.replace("part", answer));
            }
        }
        let a = Archive::in_memory().unwrap();
        for _ in 0..2 {
            scan(&a, root, id);
            assert_eq!((hits(&a, "current"), hits(&a, "discarded")), (1, 0), "{id}");
            assert_eq!(a.stats().unwrap().sessions, 1);
            assert!(a.recent_diagnostics(10).unwrap().iter().any(|d|
                d.code == "conflict" && d.message.contains("-backup/")));
        }
    }
}
