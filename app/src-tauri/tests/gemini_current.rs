//! Invented chats as google-gemini/gemini-cli v0.74.1 writes them, imported like the app does it.
#[path = "../src/importer.rs"]
mod importer;
#[path = "../src/archive_api.rs"]
mod archive_api;
mod lab;

use lab::{Lab, Told};
use serde_json::{json, Value};

const CHAT: &str = ".gemini/tmp/work/chats/session-2026-12-01T12-00-s.jsonl";

fn chat() -> Vec<Value> {
    let said = |n: u32, kind: &str, text: &str| {
        let mut m = json!({"id": format!("m{n}"), "timestamp": format!("2026-12-01T12:00:{n:02}.000Z"), "type": kind, "content": text});
        if kind == "gemini" {
            m["tokens"] = json!({"input": n, "output": 1, "total": n + 1});
        }
        m
    };
    vec![
        json!({"sessionId": "s", "projectHash": "abc", "startTime": "2026-12-01T12:00:00.000Z", "kind": "main"}),
        said(1, "user", "Amber"), said(2, "gemini", "Bronze"),
        said(3, "user", "Cobalt"), said(4, "gemini", "Denim"),
        json!({"$rewindTo": "m3"}),
        said(5, "user", "Emerald"), said(6, "gemini", "Fuchsia"),
    ]
}
fn told(id: &str, of: Option<&str>, title: Option<&str>, words: &[&str], tokens: u64) -> Told {
    (id.into(), of.map(Into::into), title.map(Into::into), words.iter().map(|w| w.to_string()).collect(), Some(tokens))
}
fn after_the_rewind() -> [Told; 2] {
    [
        told("s", None, None, &["Amber", "Bronze", "Emerald", "Fuchsia"], 8),
        told("s#taken-back", Some("s"), Some("Taken back: Cobalt"), &["Cobalt", "Denim"], 4),
    ]
}

#[test]
fn a_rewind_after_an_import_moves_the_turns_out_of_the_conversation() {
    let lab = Lab::new("gemini-cli");
    lab.write(CHAT, &chat()[..5]);
    assert_eq!(lab.import(), [told("s", None, None, &["Amber", "Bronze", "Cobalt", "Denim"], 6)]);
    lab.write(CHAT, &chat()[..6]);
    lab.import();
    lab.write(CHAT, &chat());
    assert_eq!(lab.import(), after_the_rewind());
}

#[test]
fn an_archive_of_an_earlier_version_takes_the_new_reading() {
    for replaced in [false, true] {
        let lab = Lab::new("gemini-cli");
        lab.write(CHAT, &chat());
        lab.import_as_before("0.3.0-unverified");
        assert_eq!(lab.told(), [told("s", None, None, &["Amber", "Bronze", "Cobalt", "Denim", "Emerald", "Fuchsia"], 12)]);
        if replaced {
            // A backup brought the same file back.
            std::fs::rename(lab.home.join(CHAT), lab.home.join("old")).unwrap();
            lab.write(CHAT, &chat());
        }
        assert_eq!(lab.import(), after_the_rewind(), "replaced {replaced}");
    }
}

#[test]
fn an_archive_with_the_copies_of_a_compressed_chat_keeps_one_of_each() {
    let from = |id: &str, kind: &str, parts: Value| json!({"id": id, "timestamp": "2026-12-01T12:01:00.000Z", "type": kind, "content": parts});
    let mut lines = chat()[..3].to_vec();
    lines.extend([
        from("e3", "user", json!([{"text": "Editor"}])), chat()[3].clone(), chat()[4].clone(),
        from("c1", "user", json!([{"text": "Summary"}])),
        from("c2", "gemini", json!([{"text": "Got it. Thanks for the additional context!"}])),
        from("c3", "user", json!([{"text": "Editor"}, {"text": "Cobalt"}])),
        from("c4", "gemini", json!([{"text": "Denim <!-- blue -->"}])),
        json!({"$patch": {"removeIds": ["m1", "m2", "e3", "m3", "m4"]}}),
    ]);
    let lab = Lab::new("gemini-cli");
    lab.write(CHAT, &lines);
    lab.import_as_before("0.3.0-unverified");
    let words = ["Amber", "Bronze", "Editor", "Cobalt", "Denim", "Summary", "Got it. Thanks for the additional context!"];
    assert_eq!(lab.import(), [told("s", None, None, &words, 6)]);
}

/// Gemini CLI once copied the chats of a project to a folder with a new name.
#[test]
fn an_older_copy_in_another_project_folder_does_not_bring_them_back() {
    for old in ["a", "z"] {
        let lab = Lab::new("gemini-cli");
        lab.write(&CHAT.replace("work", old), &chat()[..5]);
        lab.write(CHAT, &chat());
        assert_eq!(lab.import(), after_the_rewind(), "{old}");
    }
}

#[test]
fn a_subagent_chat_is_beside_its_session() {
    let lab = Lab::new("gemini-cli");
    lab.write(CHAT, &chat()[..3]);
    let mut child = chat()[..3].to_vec();
    child[0]["sessionId"] = "child".into();
    child[0]["kind"] = "subagent".into();
    child[1]["content"] = "Look".into();
    child[2]["content"] = "Found".into();
    lab.write(".gemini/tmp/work/chats/s/child.jsonl", &child);
    let expected = [told("child", Some("s"), None, &["Look", "Found"], 2), told("s", None, None, &["Amber", "Bronze"], 2)];
    assert_eq!(lab.import(), expected);
}
