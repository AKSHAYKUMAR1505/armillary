//! The database of an agent that keeps many sessions in one file got smaller, or a copy took its place, and then
//! Armillary was updated from 0.1.8. The sessions that are stored stay, and what is new comes in, for each session on
//! its own. All data is made up.
#[path = "../src/archive_api.rs"]
mod archive_api;
#[path = "../src/importer.rs"]
mod importer;
#[path = "shrunk_database/readers.rs"]
mod readers;

use armillary_model::{
    normalized_message_id, ContentBlock, ImportBatch, ImportMode, Message, NormalizedSession, ReadStatus, Session,
    SourceProvenance,
};
use importer::{builtin_adapters, discover_targets, Importer};
use orrery_adapters::env::{MockEnvironment, SystemFileSystem, TargetOs};
use orrery_archive::{Archive, SessionFilter};
use rusqlite::{params, Connection};
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc};

const OLD_READER: &str = "0.1.0-unverified";
const START: i64 = 1_790_000_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Say,
    /// Crush: a shell command. Hermes: a call and, in the next message, its answer.
    Tool,
    Answer,
    /// Crush only.
    Report,
}
#[derive(Clone, Debug)]
struct Msg {
    id: i64,
    kind: Kind,
    text: String,
    second: i64,
    /// Hermes: 1 shown, 0 taken back, 2 kept behind a summary, with a live copy later.
    active: i64,
    uid: i64,
}
#[derive(Clone, Debug)]
struct Chat {
    id: String,
    messages: Vec<Msg>,
}
/// What the agent has in its file now.
#[derive(Clone, Debug, Default)]
struct World {
    chats: Vec<Chat>,
    next: i64,
}
impl World {
    fn say(&mut self, chat: &str, kind: Kind, text: &str) {
        self.next += 1;
        let (id, second) = (self.next, START + self.next / 3);
        if !self.chats.iter().any(|c| c.id == chat) {
            self.chats.push(Chat { id: chat.into(), messages: vec![] });
        }
        let chat = self.chats.iter_mut().find(|c| c.id == chat).unwrap();
        chat.messages.push(Msg { id, kind, text: text.into(), second, active: 1, uid: id });
    }
    /// A few messages of every kind.
    fn talk(&mut self, chat: &str, word: &str) {
        self.say(chat, Kind::Say, &format!("{word}ask"));
        self.say(chat, Kind::Tool, &format!("{word}call"));
        self.say(chat, Kind::Answer, &format!("{word}answer"));
        self.say(chat, Kind::Report, &format!("{word}report"));
        self.say(chat, Kind::Say, &format!("{word}end"));
    }
    fn chat(&mut self, id: &str) -> &mut Chat {
        self.chats.iter_mut().find(|c| c.id == id).unwrap()
    }
}

struct Lab {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    agent: &'static str,
    archive: Arc<Archive>,
    copies: std::cell::Cell<u32>,
}
const AGENTS: [&str; 2] = ["crush", "hermes-agent-cli"];

impl Lab {
    fn new(agent: &'static str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let lab = Self { _tmp: tmp, home, agent, archive: Arc::new(Archive::in_memory().unwrap()), copies: Default::default() };
        fs::create_dir_all(lab.db().parent().unwrap()).unwrap();
        lab
    }
    fn db(&self) -> PathBuf {
        self.home.join(match self.agent {
            "crush" => ".local/share/crush/crush.db",
            "goose" => ".local/share/goose/sessions/sessions.db",
            "opencode" => ".local/share/opencode/opencode.db",
            "hermes-agent-cli" => ".hermes/state.db",
            _ => unreachable!(),
        })
    }
    /// The agent writes its file: as the same file, which gets as small as it can be, or as a new one.
    fn write(&self, world: &World, replace: bool) {
        let path = self.db();
        let to = if replace { path.with_extension("new") } else { path.clone() };
        let conn = Connection::open(&to).unwrap();
        conn.execute_batch(if self.agent == "crush" {
            "PRAGMA auto_vacuum = INCREMENTAL;
             CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, parent_session_id TEXT, title TEXT NOT NULL,
               prompt_tokens INTEGER, completion_tokens INTEGER, updated_at INTEGER, created_at INTEGER);
             CREATE TABLE IF NOT EXISTS messages (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL,
               parts TEXT NOT NULL, model TEXT, created_at INTEGER NOT NULL);
             DELETE FROM messages; DELETE FROM sessions;"
        } else {
            "CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, started_at REAL, ended_at REAL, model TEXT,
               title TEXT, input_tokens INTEGER, output_tokens INTEGER);
             CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL,
               content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL, active INTEGER,
               compacted INTEGER, message_uid TEXT, display_order INTEGER);
             DELETE FROM messages; DELETE FROM sessions;"
        }).unwrap();
        for c in &world.chats {
            let count = c.messages.len() as i64;
            if self.agent == "crush" {
                conn.execute("INSERT INTO sessions VALUES (?1,NULL,?2,?3,?3,?4,?4)", params![c.id, format!("Chat {}", c.id), 10 * count, START]).unwrap();
            } else {
                conn.execute("INSERT INTO sessions VALUES (?1,?2,NULL,'m',?3,?4,?4)", params![c.id, START as f64, format!("Chat {}", c.id), 10 * count]).unwrap();
            }
            for m in &c.messages {
                if self.agent == "crush" {
                    let (role, part) = match m.kind {
                        Kind::Tool => ("user", serde_json::json!({"type": "shell_command", "data": {"command": m.text, "output": ""}})),
                        Kind::Report => ("assistant", serde_json::json!({"type": "sub_agent_report", "data": {"label": "", "output": m.text}})),
                        _ => ("user", serde_json::json!({"type": "text", "data": {"text": m.text}})),
                    };
                    conn.execute("INSERT INTO messages VALUES (?1,?2,?3,?4,NULL,?5)",
                        params![crush_id(m.id), c.id, role, serde_json::json!([part]).to_string(), m.second]).unwrap();
                } else {
                    let call = format!("call{}", m.id);
                    let calls = serde_json::json!([{"id": call, "type": "function", "function": {"name": "read", "arguments": serde_json::json!({"path": m.text}).to_string()}}]).to_string();
                    let (role, content, answers, calls) = match m.kind {
                        Kind::Tool => ("assistant", None, None, Some(calls)),
                        Kind::Answer => ("tool", Some(&m.text), Some(call), None),
                        _ => ("user", Some(&m.text), None, None),
                    };
                    conn.execute("INSERT INTO messages VALUES (?1,?2,?3,?4,?5,?6,NULL,?7,?8,?9,?10,NULL)",
                        params![m.id, c.id, role, content, answers, calls, hermes_time(m), i64::from(m.active == 1), i64::from(m.active == 2), format!("uid{}", m.uid)]).unwrap();
                }
            }
        }
        conn.execute_batch("VACUUM").unwrap();
        drop(conn);
        if replace {
            // The old file goes only afterwards, so the new one is sure to be another one.
            self.copies.set(self.copies.get() + 1);
            fs::hard_link(&path, path.with_extension(format!("gone{}", self.copies.get()))).unwrap();
            fs::rename(to, path).unwrap();
        }
    }
    /// One run of the importer, with what it tells the user.
    fn import_into(&self, archive: &Arc<Archive>) -> Vec<String> {
        let env = MockEnvironment::new(TargetOs::current(), self.home.to_str().unwrap());
        let targets = discover_targets(&env, &SystemFileSystem);
        Importer::new(archive.clone()).run_with_env(&targets, Some(self.agent), &env, &|_| {}).unwrap();
        archive.recent_diagnostics(50).unwrap().into_iter()
            .filter(|d| d.code != "conflicting_sequence")
            .map(|d| d.message)
            .collect()
    }
    fn import(&self) -> Vec<String> {
        self.import_into(&self.archive)
    }
    /// What 0.1.8 does at its next import of `world`, which is in the file now: its reading, its generation and its
    /// adapter version. Only what the test writes is read.
    fn import_with_0_1_8(&self, world: &World) -> bool {
        let scratch = Arc::new(Archive::in_memory().unwrap());
        assert_eq!(self.import_into(&scratch), [""; 0]);
        let read = sessions(&scratch);
        let mut source: SourceProvenance = read.values().next().unwrap().0.provenance.clone();
        source.adapter_version = OLD_READER.into();
        if let Some(old) = self.archive.source_checkpoint(&source.key()).unwrap() {
            let replaced = old.file_identity != source.file_identity
                || source.checkpoint.offset < old.checkpoint.offset
                || source.checkpoint.records < old.checkpoint.records;
            source.generation = old.generation + u64::from(replaced);
            source.checkpoint.revision = if replaced { 1 } else { old.checkpoint.revision + 1 };
        }
        let sessions = world.chats.iter().map(|chat| {
            let mut session = read[&chat.id].0.clone();
            session.provenance = source.clone();
            let mut rows = chat.messages.clone();
            if self.agent == "crush" {
                rows.sort_by_key(|m| (m.second, crush_id(m.id)));
            } else {
                rows.sort_by(|a, b| hermes_time(a).total_cmp(&hermes_time(b)).then(a.id.cmp(&b.id)));
            }
            let messages: Vec<Message> = rows.iter().enumerate().map(|(i, m)| {
                let hermes = self.agent != "crush";
                let native = if hermes { m.id.to_string() } else { crush_id(m.id) };
                let block = match m.kind {
                    Kind::Tool if hermes => ContentBlock::ToolCall {
                        call_id: format!("call{}", m.id), native_id: Some(format!("call{}", m.id)),
                        name: "unknown".into(), input: serde_json::Value::Null, files: vec![],
                    },
                    Kind::Tool | Kind::Report if !hermes => ContentBlock::Text { text: String::new() },
                    _ => ContentBlock::Text { text: m.text.clone() },
                };
                let role = match m.kind {
                    Kind::Tool if hermes => "assistant",
                    Kind::Answer if hermes => "tool",
                    Kind::Report if !hermes => "assistant",
                    _ => "user",
                };
                let seq = i as u32 + 1;
                Message {
                    id: normalized_message_id(&session.id, Some(&native), &source.key(), source.generation, seq),
                    session_id: session.id.clone(), native_id: Some(native), seq, role: role.into(),
                    at: Some(if hermes { (hermes_time(m) * 1000.0).round() as i64 } else { m.second * 1000 }),
                    blocks: vec![block],
                }
            }).collect();
            NormalizedSession { session, messages }
        }).collect();
        self.store_old(source, sessions)
    }
    fn store_old(&self, source: SourceProvenance, sessions: Vec<NormalizedSession>) -> bool {
        let agent = builtin_adapters().into_iter().find(|a| a.id == self.agent).unwrap();
        self.archive.register_agent(&armillary_model::Agent {
            id: agent.id, name: agent.name, vendor: agent.vendor, family: agent.family, kind: agent.kind,
        }).unwrap();
        let batch = ImportBatch {
            source, mode: ImportMode::Snapshot, read_status: ReadStatus::Complete, sessions,
            diagnostics: vec![], live_updates: vec![],
        };
        self.archive.import_batch(&batch).is_ok_and(|o| o.applied)
    }
    /// The archive has what an empty one gets from the file as it is now, and `gone` as it was before.
    fn holds_all_of_the_file(&self, before: &Sessions, about: &str) {
        let fresh = Arc::new(Archive::in_memory().unwrap());
        assert_eq!(self.import_into(&fresh), [""; 0], "{about}");
        let (now, wanted) = (sessions(&self.archive), sessions(&fresh));
        let told = |m: &Message| (m.native_id.clone(), m.seq, m.role.clone(), m.at, m.blocks.clone());
        for (id, (session, messages)) in &wanted {
            let (stored, held) = now.get(id).unwrap_or_else(|| panic!("{about}: {id} did not come in"));
            assert_eq!(held.iter().map(told).collect::<Vec<_>>(), messages.iter().map(told).collect::<Vec<_>>(), "{about}: {id}");
            assert_eq!((&stored.title, &stored.usage.input_tokens, stored.turns), (&session.title, &session.usage.input_tokens, session.turns), "{about}: {id}");
        }
        for (id, (_, messages)) in before.iter().filter(|(id, _)| !wanted.contains_key(*id)) {
            assert_eq!(&now[id].1, messages, "{about}: {id} is gone from the agent and stays here");
        }
        assert_eq!(now.len(), wanted.len() + before.keys().filter(|id| !wanted.contains_key(*id)).count(), "{about}");
        for (_, messages) in wanted.values() {
            for word in messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
                ContentBlock::Text { text } if !text.is_empty() => Some(text),
                _ => None,
            }) {
                let said = wanted.values().flat_map(|(_, m)| m).filter(|m| m.blocks.iter().any(|b| b.search_text() == *word)).count();
                assert_eq!(self.archive.search(word, &Default::default()).unwrap().len(), said, "{about}: {word}");
            }
        }
    }
}
/// The ids sort the other way than the messages were written.
fn crush_id(id: i64) -> String {
    format!("{:05}", 90_000 - id)
}
fn hermes_time(m: &Msg) -> f64 {
    m.second as f64 + m.id as f64 / 1000.0
}
type Sessions = BTreeMap<String, (Session, Vec<Message>)>;
fn sessions(archive: &Archive) -> Sessions {
    let page = archive.sessions_query(&SessionFilter { limit: Some(200), ..Default::default() }).unwrap();
    assert_eq!(page.total as usize, page.items.len());
    page.items.into_iter().map(|s| {
        let messages = archive.session_messages(&s.id).unwrap();
        (s.native_id.clone().unwrap(), (s, messages))
    }).collect()
}
fn two_chats() -> World {
    let mut world = World::default();
    world.talk("one", "alpha");
    world.talk("two", "bravo");
    for n in 0..200 {
        world.say("big", Kind::Say, &format!("bulk{n}"));
    }
    world
}

/// What happened to the file between the last import of 0.1.8 and the first one of this version.
fn after_the_update(change: impl Fn(&mut World), replace: bool) {
    for agent in AGENTS {
        let lab = Lab::new(agent);
        let mut world = two_chats();
        lab.write(&world, false);
        assert!(lab.import_with_0_1_8(&world));
        let before = sessions(&lab.archive);
        change(&mut world);
        lab.write(&world, replace);
        for round in 0..2 {
            assert_eq!(lab.import(), [""; 0], "{agent}, round {round}");
            lab.holds_all_of_the_file(&before, agent);
        }
        // And it goes on from there.
        let before = sessions(&lab.archive);
        world.talk("two", "delta");
        world.talk("later", "echo");
        lab.write(&world, false);
        assert_eq!(lab.import(), [""; 0], "{agent}, goes on");
        lab.holds_all_of_the_file(&before, agent);
    }
}
#[test]
fn a_file_that_got_smaller() {
    after_the_update(|w| { w.chats.retain(|c| c.id != "big"); w.talk("two", "charlie") }, false);
}
#[test]
fn a_file_replaced_by_a_copy() {
    after_the_update(|_| {}, true);
}
#[test]
fn a_file_replaced_by_a_copy_that_went_on() {
    after_the_update(|w| w.talk("two", "charlie"), true);
}
#[test]
fn a_session_deleted() {
    after_the_update(|w| w.chats.retain(|c| c.id != "one"), false);
    after_the_update(|w| w.chats.retain(|c| c.id != "one"), true);
}
#[test]
fn a_session_deleted_and_a_new_one_added() {
    for replace in [false, true] {
        after_the_update(|w| { w.chats.retain(|c| c.id != "big"); w.talk("new", "charlie") }, replace);
    }
}
/// 0.1.8 has read the replaced file once more, so its messages are from two files.
#[test]
fn a_file_that_0_1_8_read_again_after_it_was_replaced() {
    for agent in AGENTS {
        let lab = Lab::new(agent);
        let mut world = two_chats();
        lab.write(&world, false);
        assert!(lab.import_with_0_1_8(&world));
        world.chats.retain(|c| c.id != "big");
        world.talk("two", "charlie");
        lab.write(&world, true);
        assert!(lab.import_with_0_1_8(&world));
        let before = sessions(&lab.archive);
        assert_eq!(lab.import(), [""; 0], "{agent}");
        lab.holds_all_of_the_file(&before, agent);
    }
}

/// Another machine's database is under the same path. It has a session with a known id and other words, and one more.
#[test]
fn another_history_is_not_mixed_into_a_stored_session() {
    for agent in AGENTS {
        for reader_changed in [true, false] {
            let lab = Lab::new(agent);
            let world = two_chats();
            lab.write(&world, false);
            if reader_changed { assert!(lab.import_with_0_1_8(&world)); } else { assert_eq!(lab.import(), [""; 0]); }
            let before = sessions(&lab.archive);

            let mut other = World::default();
            other.talk("one", "xray");
            other.talk("theirs", "yankee");
            other.talk("one", "zulu");
            lab.write(&other, true);
            let named = |notices: Vec<String>, when: &str| {
                assert_eq!(notices.len(), 1, "{agent}, {when}: {notices:?}");
                assert!(notices[0].starts_with("Not updated, conflicting messages in "), "{notices:?}");
                assert!(notices[0].ends_with(".db: \"Chat one\""), "{notices:?}");
            };
            let stays = |about: &str| {
                let now = sessions(&lab.archive);
                for (id, (_, messages)) in &before {
                    assert_eq!(&now[id].1, messages, "{agent}, {about}: {id}");
                }
                assert!(lab.archive.search("xrayask", &Default::default()).unwrap().is_empty());
                now
            };
            for round in ["first", "unchanged", "unchanged again"] {
                named(lab.import(), round);
                let now = stays(round);
                assert_eq!(now["theirs"].1.len(), 5);
            }
            // The other sessions go on.
            other.talk("theirs", "tango");
            other.talk("more", "sierra");
            lab.write(&other, false);
            named(lab.import(), "went on");
            let now = stays("went on");
            assert_eq!((now["theirs"].1.len(), now["more"].1.len()), (10, 5));
            // The own database comes back.
            let mut world = world;
            world.talk("one", "whiskey");
            lab.write(&world, true);
            let before = sessions(&lab.archive);
            assert_eq!(lab.import(), [""; 0], "{agent}");
            lab.holds_all_of_the_file(&before, "back");
        }
    }
}

/// The same file got smaller, and nothing in it fits. It stays another history when it has grown beyond its first size.
#[test]
fn a_smaller_history_is_known_again_when_it_has_grown() {
    for agent in AGENTS {
        for chats in [&["one"][..], &["one", "two"]] {
            let about = format!("{agent}, {} chats", chats.len());
            let lab = Lab::new(agent);
            let write = |world: &mut World, word: &str, n: usize| for chat in chats {
                world.talk(chat, &format!("{word}{chat}"));
                (0..n).for_each(|i| world.say(chat, Kind::Say, &format!("{word}{chat}bulk{i}")));
            };
            let size = || fs::metadata(lab.db()).unwrap().len();
            let mut own = World::default();
            write(&mut own, "alpha", 300);
            lab.write(&own, false);
            assert_eq!(lab.import(), [""; 0], "{about}");
            let (before, first) = (sessions(&lab.archive), size());

            let mut other = World::default();
            write(&mut other, "xray", 0);
            lab.write(&other, false);
            assert!(size() < first);
            let stays = |when: &str| {
                let notices = lab.import();
                assert!(notices.len() == 1 && notices[0].starts_with("Not updated, conflicting messages in "), "{about}, {when}: {notices:?}");
                let now = sessions(&lab.archive);
                for (id, (_, messages)) in &before {
                    assert_eq!(&now[id].1, messages, "{about}, {when}: {id}");
                }
                now
            };
            stays("smaller");
            stays("smaller, unchanged");
            write(&mut other, "yankee", 600);
            lab.write(&other, false);
            assert!(size() > first);
            stays("grown");
            stays("grown, unchanged");
            other.talk("theirs", "zulu");
            lab.write(&other, false);
            assert_eq!(stays("one more chat")["theirs"].1.len(), 5);
            // The own history is back.
            own.talk("one", "whiskey");
            lab.write(&own, false);
            let before = sessions(&lab.archive);
            for _ in 0..2 {
                assert_eq!(lab.import(), [""; 0], "{about}");
                lab.holds_all_of_the_file(&before, &about);
            }
        }
    }
}

/// Crush sets `auto_vacuum` to incremental and gives the free pages back when a chat is deleted, so its file gets
/// smaller then. Messages taken out do not do that. But without an import in between, the chat they were in still has
/// them here, and stays as it is when it goes on.
#[test]
fn a_chat_deleted_in_crush_makes_the_file_smaller() {
    for import_between in [true, false] {
        let lab = Lab::new("crush");
        let mut world = two_chats();
        lab.write(&world, false);
        assert_eq!(lab.import(), [""; 0]);
        let first = sessions(&lab.archive);
        let size = || fs::metadata(lab.db()).unwrap().len();
        let (whole, conn) = (size(), Connection::open(lab.db()).unwrap());

        for m in world.chat("two").messages.drain(3..) {
            assert_eq!(conn.execute("DELETE FROM messages WHERE id=?1", [crush_id(m.id)]).unwrap(), 1);
        }
        assert_eq!(size(), whole);
        if import_between {
            assert_eq!(lab.import(), [""; 0]);
            lab.holds_all_of_the_file(&first, "an undo alone");
        }
        let before = sessions(&lab.archive);
        world.chats.retain(|c| c.id != "big");
        conn.execute_batch("DELETE FROM messages WHERE session_id='big'; DELETE FROM sessions WHERE id='big'; PRAGMA incremental_vacuum;").unwrap();
        assert!(size() < whole);
        let goes_on = |when: &str, fits: bool| {
            let notices = lab.import();
            if fits {
                assert_eq!(notices, [""; 0], "{import_between}, {when}");
            } else {
                assert!(notices.len() == 1 && notices[0].ends_with(".db: \"Chat two\""), "{when}: {notices:?}");
            }
            if import_between {
                lab.holds_all_of_the_file(&before, when);
            } else {
                assert_eq!(sessions(&lab.archive)["two"].1, first["two"].1, "{when}");
            }
        };
        goes_on("smaller", true);
        goes_on("unchanged", true);
        world.talk("two", "charlie");
        world.talk("later", "delta");
        lab.write(&world, false);
        goes_on("went on", import_between);
        goes_on("went on, unchanged", import_between);
        assert_eq!(sessions(&lab.archive)["later"].1.len(), 5);
        assert_eq!(sessions(&lab.archive)["big"].1, first["big"].1);
    }
}

/// The agent took words out of a session. The fuller one that is stored stays, and nothing else waits for it.
#[test]
fn a_session_that_lost_a_message_stays_whole() {
    for agent in AGENTS {
        let lab = Lab::new(agent);
        let mut world = two_chats();
        lab.write(&world, false);
        assert!(lab.import_with_0_1_8(&world));
        let before = sessions(&lab.archive);
        world.chat("one").messages.remove(0);
        world.talk("two", "charlie");
        lab.write(&world, true);
        for _ in 0..2 {
            assert_eq!(lab.import().len(), 1, "{agent}");
            let now = sessions(&lab.archive);
            assert_eq!(now["one"].1, before["one"].1, "{agent}");
            assert_eq!(now["two"].1.len(), 10, "{agent}");
        }
    }
}

/// Hermes: 0.1.8 did not keep what was taken back apart, so that part of a chat is new. The chat does not fit, and
/// the same file is read again and again.
#[test]
fn a_chat_with_a_part_taken_back_that_does_not_fit_stays_named() {
    let lab = Lab::new("hermes-agent-cli");
    let mut world = two_chats();
    lab.write(&world, false);
    assert!(lab.import_with_0_1_8(&world));
    let before = sessions(&lab.archive);
    let own = world.chat("one").clone();
    let one = &mut world.chat("one").messages;
    one.remove(0);
    one[2..].iter_mut().for_each(|m| m.active = 0);
    world.talk("two", "charlie");
    lab.write(&world, true);
    for round in 0..4 {
        let notices = lab.import();
        assert!(notices.len() == 1 && notices[0].ends_with("state.db: \"Chat one\""), "round {round}: {notices:?}");
        let now = sessions(&lab.archive);
        assert_eq!(now["one"].1, before["one"].1, "round {round}");
        assert_eq!((now["two"].1.len(), now.len()), (10, 3), "round {round}");
    }
    *world.chat("one") = own;
    world.chat("one").messages[3..].iter_mut().for_each(|m| m.active = 0);
    lab.write(&world, true);
    let before = sessions(&lab.archive);
    for _ in 0..2 {
        assert_eq!(lab.import(), [""; 0]);
        lab.holds_all_of_the_file(&before, "the own chat is back");
    }
}

/// Hermes: the user said the same twice. Copies that Hermes made when it shortened the chat are no reason to keep it
/// out, and a chat in which one of the two is missing is.
#[test]
fn equal_words_are_copies_only_when_the_file_says_so() {
    let mut world = two_chats();
    for word in ["continue", "between", "continue", "after"] {
        world.say("one", Kind::Say, word);
    }
    let shorten = |world: &mut World, times: usize| for _ in 0..times {
        let shown: Vec<_> = world.chat("one").messages.iter().filter(|m| m.active == 1 && m.kind == Kind::Say).cloned().collect();
        for m in &shown[shown.len() - 4..] {
            world.next += 1;
            let id = world.next;
            let messages = &mut world.chat("one").messages;
            messages.iter_mut().find(|o| o.id == m.id).unwrap().active = 2;
            messages.push(Msg { id, second: START + id / 3, ..m.clone() });
        }
    };
    // Copies from before the update, from after it, and both.
    for (before_it, after_it) in [(1, 0), (0, 1), (2, 1), (1, 2)] {
        let about = format!("{before_it} before, {after_it} after");
        let (lab, mut world) = (Lab::new("hermes-agent-cli"), world.clone());
        shorten(&mut world, before_it);
        lab.write(&world, false);
        assert!(lab.import_with_0_1_8(&world));
        let before = sessions(&lab.archive);
        shorten(&mut world, after_it);
        lab.write(&world, true);
        for _ in 0..2 {
            assert_eq!(lab.import(), [""; 0], "{about}");
            lab.holds_all_of_the_file(&before, &about);
        }
    }
    // Written anew with one of the two.
    let lab = Lab::new("hermes-agent-cli");
    lab.write(&world, false);
    assert!(lab.import_with_0_1_8(&world));
    let before = sessions(&lab.archive);
    world.next += 1;
    let id = world.next;
    let messages = &mut world.chat("one").messages;
    let first = messages.iter().position(|m| m.text == "continue").unwrap();
    let last = messages.iter().rposition(|m| m.text == "continue").unwrap();
    messages.remove(last);
    (messages[first].id, messages[first].uid) = (id, id);
    lab.write(&world, true);
    for _ in 0..2 {
        assert_eq!(lab.import().len(), 1);
        assert_eq!(sessions(&lab.archive)["one"].1, before["one"].1);
    }
}

/// The importer counts what came in.
#[test]
fn a_chat_that_is_kept_out_is_not_counted() {
    for agent in AGENTS {
        let lab = Lab::new(agent);
        let mut world = two_chats();
        lab.write(&world, false);
        assert!(lab.import_with_0_1_8(&world));
        world.chat("one").messages.remove(0);
        lab.write(&world, true);
        let env = MockEnvironment::new(TargetOs::current(), lab.home.to_str().unwrap());
        for _ in 0..2 {
            let targets = discover_targets(&env, &SystemFileSystem);
            let sum = Importer::new(lab.archive.clone()).run_with_env(&targets, Some(agent), &env, &|_| {}).unwrap();
            assert_eq!((sum.sessions, sum.messages), (2, 205), "{agent}");
        }
    }
}

/// Any order of changes ends with the same messages as an empty archive gets, and what is gone from the agent stays.
#[test]
fn any_changes_end_like_a_fresh_archive() {
    for agent in AGENTS {
        // ARMILLARY_SEEDS=26-500 tries more of them.
        let seeds = std::env::var("ARMILLARY_SEEDS").unwrap_or("1-25".into());
        let (first, last) = seeds.split_once('-').expect("ARMILLARY_SEEDS is like 26-500");
        for seed in first.parse::<u64>().unwrap()..=last.parse().unwrap() {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut below = |n: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % n) as usize
            };
            let (lab, mut world, mut words) = (Lab::new(agent), World::default(), 0);
            let mut log = format!("{agent}, seed {seed}");
            for c in 0..2 + below(3) {
                for _ in 0..1 + below(3) {
                    words += 1;
                    world.talk(&format!("chat{c}"), &format!("w{words}x"));
                }
            }
            lab.write(&world, false);
            assert!(lab.import_with_0_1_8(&world));
            let mut updated = 1 + below(3);
            for step in 0..5 {
                for _ in 0..below(4) {
                    let at = below(world.chats.len() as u64);
                    match below(6) {
                        0 if world.chats.len() > 1 => { let c = world.chats.remove(at); log += &format!("; delete {}", c.id); }
                        1 => { words += 1; world.talk(&format!("new{words}"), &format!("w{words}x")); log += "; new"; }
                        // Hermes: the last messages are taken back, or shortened with copies of what stays.
                        2 if agent != "crush" => {
                            let messages = &mut world.chats[at].messages;
                            let from = messages.len() - 1 - below(messages.len().min(4) as u64);
                            messages[from..].iter_mut().filter(|m| m.active == 1).for_each(|m| m.active = 0);
                            log += &format!("; back {at}");
                        }
                        3 if agent != "crush" => {
                            let shown: Vec<_> = world.chats[at].messages.iter().filter(|m| m.active == 1).cloned().collect();
                            let first = shown.len().saturating_sub(2);
                            for m in &shown[first..] {
                                world.next += 1;
                                let id = world.next;
                                let messages = &mut world.chats[at].messages;
                                messages.iter_mut().find(|o| o.id == m.id).unwrap().active = 2;
                                if m.kind == Kind::Say || m.kind == Kind::Report {
                                    messages.push(Msg { id, second: START + id / 3, ..m.clone() });
                                } else {
                                    messages.iter_mut().find(|o| o.id == m.id).unwrap().active = 1;
                                }
                            }
                            log += &format!("; copies {at}");
                        }
                        _ => { words += 1; let id = world.chats[at].id.clone(); world.talk(&id, &format!("w{words}x")); log += &format!("; more {at}"); }
                    }
                }
                let replace = below(2) == 1;
                log += if replace { "; replaced" } else { "; written" };
                lab.write(&world, replace);
                if step < updated && below(2) == 1 {
                    log += &format!(", 0.1.8 {}", lab.import_with_0_1_8(&world));
                    continue;
                }
                // From here on it is this version.
                updated = 0;
                let before = sessions(&lab.archive);
                log += ", import";
                assert_eq!(lab.import(), [""; 0], "{log}");
                lab.holds_all_of_the_file(&before, &log);
                if below(3) == 0 {
                    assert_eq!(lab.import(), [""; 0], "{log}, again");
                    lab.holds_all_of_the_file(&before, &log);
                }
            }
        }
    }
}
