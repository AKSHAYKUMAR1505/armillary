//! An agent leaves turns in its file that were taken back. They are kept next to the conversation, once.

mod common;

use common::*;
use orrery_archive::*;

/// The file at `path`: the messages 1 to `n`, each with a token, of which `back` were taken back. `named`: the
/// agent gives its messages an id.
fn read(path: &str, n: u32, back: &[u32], (generation, revision): (u64, u64), named: bool) -> ImportBatch {
    let mut b = batch(n, revision, "p");
    b.source.source_path = path.into();
    b.source.file_identity = format!("synthetic:{path}:{generation}");
    b.source.generation = generation;
    b.source.adapter_version = if back.is_empty() { "1" } else { "2" }.into();
    let whole = b.sessions.remove(0);
    let native = whole.session.native_id.clone().unwrap();
    for (id, parent, gone) in [(native.clone(), None, false), (taken_back_id(&native), Some(native), true)] {
        let mut part = whole.clone();
        let s = &mut part.session;
        s.provenance = b.source.clone();
        s.id = stable_session_id(&s.provenance.store.id, &id);
        s.native_id = Some(id);
        s.parent_id = parent.as_ref().map(|p| stable_session_id(&s.provenance.store.id, p));
        s.native_parent_id = parent;
        part.messages.retain(|m| back.contains(&m.seq) == gone);
        let mut counts = vec![];
        for m in &mut part.messages {
            m.session_id.clone_from(&s.id);
            m.native_id = m.native_id.take().filter(|_| named);
            m.id = normalized_message_id(&s.id, m.native_id.as_deref(), &b.source.key(), generation, m.seq);
            counts.push(UsageObservation {
                event_id: normalized_usage_id(&s.id, m.native_id.as_deref(), &b.source.key(), generation, m.seq),
                semantics: UsageSemantics::Delta,
                input_tokens: Some(1),
                output_tokens: Some(1),
                at: m.at,
            });
        }
        s.usage = Usage::from_observations(counts).unwrap();
        s.turns = part.messages.iter().filter(|m| m.role == "user").count() as u32;
        if !gone || !part.messages.is_empty() {
            b.sessions.push(part);
        }
    }
    b
}

/// What the conversation and the session next to it hold: the numbers of their messages, and their tokens.
fn held(archive: &Archive) -> Vec<(bool, Vec<u32>, Option<u64>)> {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut held: Vec<_> = page.items.iter()
        .map(|s| {
            let seqs = archive.session_messages(&s.id).unwrap().iter().map(|m| m.seq).collect();
            (s.native_parent_id.is_some(), seqs, s.usage.input_tokens)
        })
        .collect();
    held.sort();
    for n in 1..=archive.stats().unwrap().messages {
        assert_eq!(archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(), 1, "canary{n}");
    }
    held
}

#[test]
fn turns_the_archive_has_in_the_conversation_move_out_of_it() {
    for named in [true, false] {
        // The file goes on, is the same as before, or was replaced by one that says so.
        for (place, n) in [((1, 2), 7), ((1, 2), 6), ((2, 1), 7)] {
            let archive = archive();
            archive.import_batch(&read("a", 6, &[], (1, 1), named)).unwrap();
            let now = read("a", n, &[3, 4], place, named);
            assert!(archive.import_batch(&now).unwrap().applied, "{named} {place:?}");
            let left: Vec<u32> = (1..=n).filter(|i| ![3, 4].contains(i)).collect();
            let expected = [(false, left, Some(n as u64 - 2)), (true, vec![3, 4], Some(2))];
            assert_eq!(held(&archive), expected, "{named} {place:?}");
            assert!(!archive.import_batch(&now).unwrap().applied);
            assert_eq!(held(&archive), expected);
            assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
        }
    }
}

#[test]
fn an_older_copy_does_not_bring_them_back() {
    for named in [true, false] {
        for older_first in [true, false] {
            let archive = archive();
            let older = read("old", 4, &[], (1, 1), named);
            let now = read("new", 6, &[3, 4], (1, 1), named);
            for b in if older_first { [&older, &now] } else { [&now, &older] } {
                archive.import_batch(b).unwrap();
            }
            for _ in 0..2 {
                let expected = [(false, vec![1, 2, 5, 6], Some(4)), (true, vec![3, 4], Some(2))];
                assert_eq!(held(&archive), expected, "{named} {older_first}");
                archive.import_batch(&now).unwrap();
                archive.import_batch(&older).unwrap();
            }
            assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0);
        }
    }
}

#[test]
fn a_refused_file_moves_nothing() {
    let archive = archive();
    archive.import_batch(&read("a", 6, &[], (1, 1), false)).unwrap();
    let mut now = read("a", 6, &[3, 4], (2, 1), false);
    now.sessions[0].messages[0].blocks = vec![ContentBlock::Text { text: "another beginning".into() }];
    assert!(!archive.import_batch(&now).unwrap().applied);
    assert_eq!(held(&archive), [(false, vec![1, 2, 3, 4, 5, 6], Some(6))]);
    assert_eq!(archive.recent_diagnostics(9).unwrap()[0].code, "conflict");
}

/// Another computer's database can use the same number for another message. The words that are stored stay, and the
/// chat waits, also when the file is read again.
#[test]
fn a_taken_back_message_with_other_words_replaces_nothing() {
    for (role, at, words) in [(None, 0, "foreign3"), (Some("assistant"), 0, "canary3 synthetic message"), (None, 7, "canary3 synthetic message")] {
        let archive = archive();
        archive.import_batch(&read("a", 6, &[], (1, 1), true)).unwrap();
        let mut now = read("a", 6, &[3, 4], (2, 1), true);
        let m = &mut now.sessions[1].messages[0];
        m.blocks = vec![ContentBlock::Text { text: words.into() }];
        m.role = role.unwrap_or(&m.role).into();
        m.at = m.at.map(|t| t + at);
        now.sessions[1].session.turns = now.sessions[1].messages.iter().filter(|m| m.role == "user").count() as u32;
        for _ in 0..2 {
            let outcome = archive.import_batch(&now).unwrap();
            assert_eq!((outcome.applied, outcome.reason.as_deref()), (false, Some("conflicting_sequence")), "{words}");
            assert_eq!(outcome.refused.len(), 2);
            assert_eq!(held(&archive), [(false, vec![1, 2, 3, 4, 5, 6], Some(6))]);
        }
    }
    // The file that the words came from can write them anew.
    let archive = archive();
    archive.import_batch(&read("a", 6, &[], (1, 1), true)).unwrap();
    let mut now = read("a", 6, &[3, 4], (1, 2), true);
    now.sessions[1].messages[0].blocks = vec![ContentBlock::Text { text: "canary3 again".into() }];
    assert!(archive.import_batch(&now).unwrap().applied);
    assert_eq!(held(&archive), [(false, vec![1, 2, 5, 6], Some(4)), (true, vec![3, 4], Some(2))]);
}

/// The numbers of the messages in the conversation and in the session next to it.
fn numbers(archive: &Archive) -> [Vec<u32>; 2] {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    [false, true].map(|back| {
        page.items.iter().filter(|s| s.native_parent_id.is_some() == back)
            .flat_map(|s| archive.session_messages(&s.id).unwrap())
            .map(|m| m.seq)
            .collect()
    })
}
/// The chat goes on after a rewind that was undone. A copy that was made in between lies next to it.
#[test]
fn a_copy_made_while_turns_were_taken_back_takes_nothing_from_the_chat() {
    for named in [true, false] {
        for other_words in [false, true] {
            let about = format!("{named} {other_words}");
            let archive = archive();
            let all = |n: u32| (1..=n).collect::<Vec<_>>();
            archive.import_batch(&read("a", 6, &[], (1, 1), named)).unwrap();
            let mut copy = read("b", 4, &[3, 4], (1, 1), named);
            if other_words {
                for m in &mut copy.sessions[1].messages {
                    m.blocks = vec![ContentBlock::Text { text: format!("another {}", m.seq) }];
                }
            }
            archive.import_batch(&copy).unwrap();
            assert_eq!(numbers(&archive), [all(6), vec![3, 4]], "{about}");
            // The chat unchanged, longer, read by a newer version and in a file that took its place.
            for (n, place, version) in [(6, (1, 1), "1"), (7, (1, 2), "1"), (7, (1, 3), "3"), (8, (2, 1), "3")] {
                let mut now = read("a", n, &[], place, named);
                now.source.adapter_version = version.into();
                now.sessions[0].session.provenance = now.source.clone();
                for _ in 0..2 {
                    let outcome = archive.import_batch(&now).unwrap_or_else(|e| panic!("{about}, {place:?}: {e}"));
                    assert_eq!(outcome.refused, [""; 0], "{about}, {place:?}");
                    assert_eq!(numbers(&archive), [all(n), vec![3, 4]], "{about}, {place:?}");
                    archive.import_batch(&copy).unwrap();
                    assert_eq!(numbers(&archive), [all(n), vec![3, 4]], "{about}, {place:?}, the copy");
                }
            }
        }
    }
}

/// Each of two files says for itself what was taken back. A turn that one shows and the other took back is in both
/// sessions, whichever file says so first.
#[test]
fn a_turn_that_only_one_of_two_files_took_back_is_in_both_sessions() {
    for (first, second) in [("a", "b"), ("b", "a")] {
        let archive = archive();
        archive.import_batch(&read(first, 5, &[3, 4], (1, 1), true)).unwrap();
        for (revision, back, left) in [(1, &[3, 5][..], &[1, 2, 4, 6][..]), (2, &[5], &[1, 2, 3, 4, 6]), (3, &[5], &[1, 2, 3, 4, 6])] {
            let now = read(second, 6, back, (1, revision), true);
            for applied in [true, false] {
                assert_eq!(archive.import_batch(&now).unwrap().applied, applied, "{first} {revision}");
                assert_eq!(numbers(&archive), [left.to_vec(), vec![3, 4, 5]], "{first} {revision}");
            }
        }
    }
}

/// The copy was made during a rewind, and is read before the original: "chat copy.jsonl" comes before "chat.jsonl".
#[test]
fn a_copy_that_is_read_first_takes_nothing_from_the_chat() {
    for named in [true, false] {
        for other_words in [false, true] {
            let archive = archive();
            let mut copy = read("b", 4, &[3, 4], (1, 1), named);
            if other_words {
                for m in &mut copy.sessions[1].messages {
                    m.blocks = vec![ContentBlock::Text { text: format!("another {}", m.seq) }];
                }
            }
            archive.import_batch(&copy).unwrap();
            for (n, revision) in [(6, 1), (6, 1), (7, 2)] {
                let outcome = archive.import_batch(&read("a", n, &[], (1, revision), named)).unwrap();
                assert_eq!(outcome.refused, [""; 0], "{named} {other_words} {n}");
                assert_eq!(numbers(&archive), [(1..=n).collect(), vec![3, 4]], "{named} {other_words} {n}");
                assert!(!archive.import_batch(&copy).unwrap().applied);
            }
        }
    }
}
/// The copy was made during a rewind that was undone in the original later.
#[test]
fn an_unchanged_copy_is_not_refused_after_the_rewind_was_undone() {
    for named in [true, false] {
        let archive = archive();
        archive.import_batch(&read("a", 6, &[], (1, 1), named)).unwrap();
        archive.import_batch(&read("a", 6, &[3, 4], (1, 2), named)).unwrap();
        let copy = read("b", 6, &[3, 4], (1, 1), named);
        archive.import_batch(&copy).unwrap();
        for (n, revision) in [(7, 3), (8, 4)] {
            assert!(archive.import_batch(&read("a", n, &[], (1, revision), named)).unwrap().applied, "{named}");
            for _ in 0..2 {
                assert!(!archive.import_batch(&copy).unwrap_or_else(|e| panic!("{named} {n}: {e}")).applied);
                assert_eq!(numbers(&archive)[0], (1..=n).collect::<Vec<_>>(), "{named} {n}");
            }
        }
    }
}

/// Two files of one chat. The second one is a copy that is made at any moment, and then both go on, with the same
/// messages or with others. Either one is read first. A message stays in the session it is in, and moves only when the
/// file that is read says so. No count is missing in the conversation. That of a message that moved can stay behind.
#[test]
fn a_chat_and_its_copy_that_both_go_on_keep_every_message_where_it_is() {
    #[derive(Clone)]
    struct File { path: &'static str, n: u32, back: Vec<u32>, place: (u64, u64), own_after: u32 }
    /// The words in the conversation and in the session next to it, and the tokens of each.
    type Stored = [(Vec<String>, usize); 2];
    let seeds = std::env::var("ARMILLARY_SEEDS").unwrap_or("1-60".into());
    let (first, last) = seeds.split_once('-').expect("ARMILLARY_SEEDS is like 61-5000");
    for seed in first.parse::<u64>().unwrap()..=last.parse().unwrap() {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut below = |n: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(n)) as u32
        };
        let named = seed % 3 > 0;
        let own_words = seed % 4 == 0;
        let reading = |f: &File| {
            let mut b = read(f.path, f.n, &f.back, f.place, named);
            b.source.adapter_version = "2".into();
            for s in &mut b.sessions {
                s.session.provenance = b.source.clone();
                for m in s.messages.iter_mut().filter(|m| m.seq > f.own_after) {
                    m.blocks = vec![ContentBlock::Text { text: format!("{}{}", f.path, m.seq) }];
                    // Another message has another time.
                    for o in s.session.usage.observations.iter_mut().filter(|o| o.at == m.at) {
                        o.at = o.at.map(|t| t + 1);
                    }
                    m.at = m.at.map(|t| t + 1);
                    if named {
                        m.native_id = Some(format!("{}{}", f.path, m.seq));
                        m.id = normalized_message_id(&s.session.id, m.native_id.as_deref(), &b.source.key(), b.source.generation, m.seq);
                    }
                }
            }
            b
        };
        let word = |m: &Message| m.blocks[0].search_text().split(' ').next().unwrap().to_string();
        let archive = archive();
        let stored = || -> Stored {
            let page = archive.sessions_query(&SessionFilter::default()).unwrap();
            [false, true].map(|back| {
                let Some(s) = page.items.iter().find(|s| s.native_parent_id.is_some() == back) else { return Default::default() };
                let messages = archive.session_messages(&s.id).unwrap();
                assert!(messages.windows(2).all(|m| m[0].seq < m[1].seq));
                assert_eq!(s.turns as usize, messages.iter().filter(|m| m.role == "user").count());
                (messages.iter().map(word).collect(), s.usage.input_tokens.unwrap_or(0) as usize)
            })
        };
        let words = |s: Stored| s.map(|s| s.0);
        let mut files = vec![File { path: "a", n: 3 + below(3), back: vec![], place: (1, 1), own_after: 99 }];
        // What was accepted last of each file, unless it has changed since, and all that each one ever took back.
        let (mut accepted, mut said) = ([None, None], [vec![], vec![]]);
        let (mut changed, mut moved) = ([true, false], vec![]);
        let mut log = format!("seed {seed}, {named} {own_words}");
        for _ in 0..14 {
            if files.len() == 1 && below(3) == 0 {
                let mut copy = files[0].clone();
                (copy.path, copy.place) = ("b", (1, 1));
                copy.own_after = if own_words { copy.n } else { 99 };
                files.push(copy);
                changed[1] = true;
            } else {
                let i = below(files.len() as u32) as usize;
                let f = &mut files[i];
                match below(6) {
                    0..=2 => f.n = (f.n + 1 + below(2)).min(9),
                    3 => f.back = (1..=f.n).filter(|i| f.back.contains(i) || (*i > 1 && below(3) == 0)).collect(),
                    4 => f.back.retain(|_| below(2) == 0),
                    _ => {
                        f.place = (f.place.0 + 1, 0);
                        f.n -= below(f.n - 1);
                        f.back.retain(|i| *i <= f.n && below(2) == 0);
                    }
                }
                f.place.1 += 1;
                changed[i] = true;
            }
            // Not every change is read on its own.
            let order = [[0, 1], [1, 0], [0, 0], [1, 1], [2, 2]][below(5) as usize];
            for i in order {
                if i >= files.len() || !std::mem::take(&mut changed[i]) {
                    continue;
                }
                let f = &files[i];
                log += &format!("; {} {:?} {} {:?}", f.path, f.place, f.n, f.back);
                let before = stored();
                let now = reading(f);
                let outcome = archive.import_batch(&now);
                let after = stored();
                let taken = outcome.as_ref().is_ok_and(|o| o.applied && o.reason.is_none());
                let about = format!("{log}: {before:?} became {after:?}, {outcome:?}");
                let [shown, back] = [false, true].map(|back| -> Vec<String> {
                    now.sessions.iter().filter(|s| s.session.native_parent_id.is_some() == back).flat_map(|s| s.messages.iter().map(word)).collect()
                });
                for (from, to, says) in [(0, 1, &back), (1, 0, &shown)] {
                    for w in before[from].0.iter().filter(|w| !after[from].0.contains(w)) {
                        assert!(says.contains(w) && after[to].0.contains(w), "{w} is gone. {about}");
                        moved.push(w.clone());
                    }
                }
                if taken {
                    said[i].extend(back.iter().cloned());
                    assert!(back.iter().all(|w| after[1].0.contains(w)), "not taken back. {about}");
                    // An older copy, in the place of the file or beside it, can still show what was taken back since.
                    let older = shown.iter().all(|w| before[0].0.contains(w) || before[1].0.contains(w));
                    for w in shown.iter().filter(|w| !after[0].0.contains(w)) {
                        assert!(before[1].0.contains(w) && (older || said[i].contains(w)), "{w} is left out. {about}");
                    }
                } else {
                    assert_eq!(before, after, "changed. {about}");
                }
                let (left, tokens) = &after[0];
                let behind = moved.iter().filter(|w| !left.contains(w)).count();
                assert!((left.len()..=left.len() + behind).contains(tokens), "tokens. {about}");
                accepted[i] = taken.then_some(now);
                // Both are read again as they are. One that has what the other lost is asked for once more, and then
                // nothing changes any more.
                for round in 0..3 {
                    for unchanged in accepted.iter().flatten() {
                        let before = words(stored());
                        let again = archive.import_batch(unchanged);
                        let after = words(stored());
                        let about = format!("unchanged {}. {about}, {again:?}: {before:?} became {after:?}", unchanged.source.source_path);
                        let applied = again.as_ref().unwrap_or_else(|e| panic!("{e}: {about}")).applied;
                        assert!(!applied || round < 2, "{about}");
                        assert!(applied || before == after, "{about}");
                        assert!(before.iter().flatten().all(|w| after.iter().flatten().any(|a| a == w)), "{about}");
                    }
                }
            }
        }
    }
}

/// Each message was once copied for every one that was taken back. The first import of the chat is the measure.
#[test]
fn a_long_chat_does_not_take_long() {
    let n = 5000;
    let archive = archive();
    let time = |b: &ImportBatch| {
        let start = std::time::Instant::now();
        assert!(archive.import_batch(b).unwrap().applied);
        start.elapsed()
    };
    let first = time(&read("a", n, &[], (1, 1), false));
    let back: Vec<u32> = (n / 2..n).collect();
    let second = time(&read("a", n, &back, (1, 2), false));
    assert!(second < first * 5, "{first:?}, then {second:?}");
}
