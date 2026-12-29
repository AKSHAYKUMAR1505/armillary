//! Invented chats as QwenLM/qwen-code v0.32.0 writes them, imported like the app does it.
#[path = "../src/importer.rs"]
mod importer;
#[path = "../src/archive_api.rs"]
mod archive_api;
mod lab;

use lab::{Lab, Told};
use serde_json::{json, Value};

const CHAT: &str = ".qwen/projects/work/chats/s.jsonl";

fn chat() -> Vec<Value> {
    let record = |n: u32, after: Option<u32>, kind: &str, text: &str| {
        let mut r = json!({"uuid": format!("m{n}"), "parentUuid": after.map(|n| format!("m{n}")), "sessionId": "s",
            "timestamp": format!("2026-12-01T12:00:{n:02}.000Z"), "type": kind, "cwd": "/work", "version": "0.32.0"});
        match kind {
            "system" => r["subtype"] = json!(text),
            kind => r["message"] = json!({"role": if kind == "user" { "user" } else { "model" }, "parts": [{"text": text}]}),
        }
        if kind == "assistant" {
            r["usageMetadata"] = json!({"promptTokenCount": n, "candidatesTokenCount": 1});
        }
        r
    };
    vec![
        record(1, None, "user", "Amber"), record(2, Some(1), "assistant", "Bronze"),
        record(3, Some(2), "user", "Cobalt"), record(4, Some(3), "assistant", "Denim"),
        record(5, Some(2), "system", "rewind"),
        record(6, Some(5), "user", "Emerald"), record(7, Some(6), "assistant", "Fuchsia"),
    ]
}
fn told(id: &str, of: Option<&str>, title: Option<&str>, words: &[&str], tokens: u64) -> Told {
    (id.into(), of.map(Into::into), title.map(Into::into), words.iter().map(|w| w.to_string()).collect(), Some(tokens))
}
fn after_the_rewind() -> [Told; 2] {
    [
        told("s", None, None, &["Amber", "Bronze", "Emerald", "Fuchsia"], 9),
        told("s#taken-back", Some("s"), Some("Taken back: Cobalt"), &["Cobalt", "Denim"], 4),
    ]
}

#[test]
fn a_rewind_after_an_import_moves_the_turns_out_of_the_conversation() {
    let lab = Lab::new("qwen-code");
    lab.write(CHAT, &chat()[..4]);
    assert_eq!(lab.import(), [told("s", None, None, &["Amber", "Bronze", "Cobalt", "Denim"], 6)]);
    lab.write(CHAT, &chat()[..5]);
    lab.import();
    lab.write(CHAT, &chat());
    assert_eq!(lab.import(), after_the_rewind());
}

#[test]
fn an_archive_of_an_earlier_version_takes_the_new_reading() {
    for replaced in [false, true] {
        let lab = Lab::new("qwen-code");
        lab.write(CHAT, &chat());
        lab.import_as_before("0.2.0-unverified");
        assert_eq!(lab.told(), [told("s", None, None, &["Amber", "Bronze", "Cobalt", "Denim", "Emerald", "Fuchsia"], 13)]);
        if replaced {
            // A backup brought the same file back.
            std::fs::rename(lab.home.join(CHAT), lab.home.join("old")).unwrap();
            lab.write(CHAT, &chat());
        }
        assert_eq!(lab.import(), after_the_rewind(), "replaced {replaced}");
    }
}

#[test]
fn an_older_copy_in_another_project_folder_does_not_bring_them_back() {
    for old in ["a", "z"] {
        let lab = Lab::new("qwen-code");
        lab.write(&CHAT.replace("work", old), &chat()[..4]);
        lab.write(CHAT, &chat());
        assert_eq!(lab.import(), after_the_rewind(), "{old}");
    }
}

#[test]
fn an_archived_chat_is_imported_and_stays_one_chat() {
    // Qwen Code names a chat's file by its UUID.
    let here = &CHAT.replace("/s.", "/4d0e6b1c-1111-4222-8333-444455556666.");
    let away = here.replace("chats/", "chats/archive/");
    // Archived before the first import.
    let lab = Lab::new("qwen-code");
    lab.write(&away, &chat());
    assert_eq!(lab.import(), after_the_rewind());
    // Archived after an import, and taken back out with a new message.
    let lab = Lab::new("qwen-code");
    lab.write(here, &chat()[..6]);
    let before = lab.import();
    std::fs::create_dir_all(lab.home.join(&away).parent().unwrap()).unwrap();
    std::fs::rename(lab.home.join(here), lab.home.join(&away)).unwrap();
    assert_eq!(lab.import(), before);
    std::fs::remove_file(lab.home.join(&away)).unwrap();
    lab.write(here, &chat());
    assert_eq!(lab.import(), after_the_rewind());
}
