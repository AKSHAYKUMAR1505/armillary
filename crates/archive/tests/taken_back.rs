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

/// Always the same reader. `anew`: like Hermes, it numbers the messages of each part from one.
fn reading(n: u32, back: &[u32], place: (u64, u64), named: bool, anew: bool) -> ImportBatch {
    let mut b = read("a", n, back, place, named);
    b.source.adapter_version = "2".into();
    for s in &mut b.sessions {
        s.session.provenance = b.source.clone();
        if anew {
            s.messages.iter_mut().zip(1..).for_each(|(m, seq)| m.seq = seq);
        }
    }
    b
}
fn words(archive: &Archive) -> Vec<(bool, Vec<String>, Option<u64>)> {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    let mut all: Vec<_> = page.items.iter().map(|s| {
        let messages = archive.session_messages(&s.id).unwrap();
        assert!(messages.windows(2).all(|m| m[0].seq < m[1].seq));
        assert_eq!(s.turns as usize, messages.iter().filter(|m| m.role == "user").count());
        let said = messages.iter().map(|m| m.blocks[0].search_text().split(' ').next().unwrap().replace("canary", ""));
        (s.native_parent_id.is_some(), said.collect(), s.usage.input_tokens)
    }).collect();
    all.sort();
    for n in 1..=9 {
        assert!(archive.search(&format!("canary{n}"), &Default::default()).unwrap().len() < 2, "canary{n} is there twice");
    }
    all
}
fn parts(conversation: &[u32], back: &[u32]) -> Vec<(bool, Vec<String>, Option<u64>)> {
    let part = |of_back, n: &[u32]| (of_back, n.iter().map(u32::to_string).collect(), Some(n.len() as u64));
    let mut parts = vec![part(false, conversation)];
    if !back.is_empty() {
        parts.push(part(true, back));
    }
    parts
}
const KINDS: [(bool, bool); 3] = [(true, false), (false, false), (true, true)];

/// A copy from before the rewind takes the place of the file. The rewind is known, so nothing is there twice.
#[test]
fn turns_do_not_come_back_with_an_older_copy_in_the_place_of_the_file() {
    for (named, anew) in KINDS {
        for (n, back) in [(6, vec![3, 4]), (4, vec![3, 4]), (6, vec![1, 2]), (6, vec![5, 6]), (5, vec![3, 4])] {
            if !named && n < 6 {
                // Without an ID, a shorter file waits until it is as long as before.
                continue;
            }
            let about = format!("{named} {anew} {n} {back:?}");
            let archive = archive();
            archive.import_batch(&reading(6, &[], (1, 1), named, anew)).unwrap();
            archive.import_batch(&reading(6, &back, (2, 1), named, anew)).unwrap();
            let left: Vec<u32> = (1..=6).filter(|i| !back.contains(i)).collect();
            assert_eq!(words(&archive), parts(&left, &back), "{about}");
            let older = reading(n, &[], (3, 1), named, anew);
            for round in 0..3 {
                let outcome = archive.import_batch(&older).unwrap_or_else(|e| panic!("{about}, round {round}: {e}"));
                assert_eq!(outcome.applied, round == 0, "{about}");
                assert_eq!(words(&archive), parts(&left, &back), "{about}, round {round}");
            }
            // It goes on.
            for (revision, n) in [(2, 7), (3, 8)] {
                assert!(archive.import_batch(&reading(n, &[], (3, revision), named, anew)).unwrap().applied, "{about}");
                let left: Vec<u32> = (1..=n).filter(|i| !back.contains(i)).collect();
                assert_eq!(words(&archive), parts(&left, &back), "{about}, {n}");
            }
            assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0, "{about}");
        }
    }
}

/// The agent shows the turns again in the same file, all of them or some.
#[test]
fn turns_come_back_when_their_own_file_has_them_again() {
    for (named, anew) in KINDS {
        for before in [vec![(1, 1)], vec![(1, 1), (2, 1)]] {
            for back in [&[][..], &[4], &[3], &[5, 6]] {
                let about = format!("{named} {anew} {before:?} {back:?}");
                let archive = archive();
                archive.import_batch(&reading(6, &[], (1, 1), named, anew)).unwrap();
                let (mut generation, mut revision) = (1, 1);
                for (g, r) in &before {
                    (generation, revision) = (*g, r + 1);
                    assert!(archive.import_batch(&reading(6, &[3, 4], (generation, revision), named, anew)).unwrap().applied, "{about}");
                }
                assert_eq!(words(&archive), parts(&[1, 2, 5, 6], &[3, 4]), "{about}");
                let now = reading(7, back, (generation, revision + 1), named, anew);
                for round in 0..2 {
                    assert_eq!(archive.import_batch(&now).unwrap().applied, round == 0, "{about}");
                    let left: Vec<u32> = (1..=7).filter(|i| !back.contains(i)).collect();
                    assert_eq!(words(&archive), parts(&left, back), "{about}");
                }
                assert_eq!(archive.recent_diagnostics(9).unwrap().len(), 0, "{about}");
            }
        }
    }
}

/// Rewinds, turns that are shown again, older copies and unchanged files in any order. No message is ever gone or there
/// twice, and a file that has them all ends as it is.
#[test]
fn any_order_of_rewinds_and_copies_keeps_every_message_once() {
    // ARMILLARY_SEEDS=61-5000 tries more of them.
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
        let (named, anew) = KINDS[seed as usize % 3];
        let archive = archive();
        let (mut n, mut back, mut place) = (3 + below(3), vec![], (1, 1));
        let mut log = format!("seed {seed}, {named} {anew}: {n}");
        assert!(archive.import_batch(&reading(n, &back, place, named, anew)).unwrap().applied);
        let stored = || -> (Vec<String>, Vec<String>) {
            let mut all = words(&archive).into_iter();
            (all.next().unwrap().1, all.next().map(|b| b.1).unwrap_or_default())
        };
        for _ in 0..8 {
            let before = stored();
            match below(5) {
                0 | 1 => n = (n + 1 + below(2)).min(9),
                2 => back = (1..=n).filter(|i| back.contains(i) || (*i > 1 && below(3) == 0)).collect(),
                3 => back.retain(|_| below(2) == 0),
                _ => {
                    place = (place.0 + 1, 0);
                    n -= below(n - 1);
                    back.retain(|i| *i <= n && below(2) == 0);
                }
            }
            place.1 += 1;
            log += &format!("; {place:?} {n} {back:?}");
            let now = reading(n, &back, place, named, anew);
            let outcome = archive.import_batch(&now);
            let taken = outcome.as_ref().is_ok_and(|o| o.applied && o.reason.is_none());
            let after = stored();
            let sorted = |(a, b): &(Vec<String>, Vec<String>)| {
                let mut all = [&a[..], &b[..]].concat();
                all.sort();
                all
            };
            let (had, has) = (sorted(&before), sorted(&after));
            assert!(had.iter().all(|w| has.contains(w)), "{log}: {before:?} became {after:?}");
            if !taken {
                assert_eq!(before, after, "{log}: {outcome:?}");
            }
            // A file that has every stored message, and shows none again that another file took back.
            let whole = had.len() <= n as usize && before.1.iter().all(|w| back.contains(&w.parse().unwrap()));
            if whole {
                let left: Vec<u32> = (1..=n).filter(|i| !back.contains(i)).collect();
                assert!(taken, "{log}: {outcome:?}");
                assert_eq!(words(&archive), parts(&left, &back), "{log}");
            }
            if taken {
                for _ in 0..2 {
                    let again = archive.import_batch(&now);
                    assert!(again.as_ref().is_ok_and(|o| !o.applied), "{log}, unchanged: {again:?}");
                    assert_eq!(stored(), after, "{log}, unchanged");
                }
            } else {
                // The importer goes on from the reading that was accepted last.
                break;
            }
        }
    }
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

/// Two files took back other turns, and one of them shows a turn again that the other took back too. It stays where
/// it is, with its tokens.
#[test]
fn a_turn_that_another_file_took_back_too_keeps_its_tokens() {
    let first = archive();
    first.import_batch(&read("a", 5, &[3, 4], (1, 1), true)).unwrap();
    for (revision, back) in [(1, &[3, 5][..]), (2, &[5]), (3, &[5])] {
        let now = read("b", 6, back, (1, revision), true);
        for applied in [true, false] {
            let outcome = first.import_batch(&now).unwrap_or_else(|e| panic!("{revision}: {e}"));
            assert_eq!(outcome.applied, applied, "{revision}");
            assert_eq!(held(&first), [(false, vec![1, 2, 6], Some(3)), (true, vec![3, 4, 5], Some(3))], "{revision}");
        }
    }
    // An older copy shows all of them. Only the one that it had taken back itself goes.
    let second = archive();
    for b in [read("a", 6, &[2], (1, 1), true), read("b", 4, &[4], (1, 1), true), read("b", 4, &[], (1, 2), true)] {
        assert!(second.import_batch(&b).unwrap().applied);
    }
    assert_eq!(held(&second), [(false, vec![1, 3, 4, 5, 6], Some(5)), (true, vec![2], Some(1))]);
}

/// Two files of one chat. The second one is a copy that is made at any moment, and then both go on, with the same
/// messages or with others. A message stays in the session it is in. It moves only when the file that is read says so.
#[test]
fn a_chat_and_its_copy_that_both_go_on_keep_every_message_where_it_is() {
    #[derive(Clone)]
    struct File { path: &'static str, n: u32, back: Vec<u32>, place: (u64, u64), own_after: u32 }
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
        // What a file says, and the words that it shows and that it says were taken back.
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
        let tokens = std::cell::RefCell::new(vec![]);
        let stored = || -> [Vec<String>; 2] {
            tokens.borrow_mut().clear();
            let page = archive.sessions_query(&SessionFilter::default()).unwrap();
            [false, true].map(|back| {
                page.items.iter().filter(|s| s.native_parent_id.is_some() == back).flat_map(|s| {
                    let messages = archive.session_messages(&s.id).unwrap();
                    assert!(messages.windows(2).all(|m| m[0].seq < m[1].seq));
                    assert_eq!(s.turns as usize, messages.iter().filter(|m| m.role == "user").count());
                    tokens.borrow_mut().push((back, s.usage.input_tokens.unwrap_or(0) as usize, messages.len()));
                    messages.iter().map(word).collect::<Vec<_>>()
                }).collect()
            })
        };
        let mut files = vec![File { path: "a", n: 3 + below(3), back: vec![], place: (1, 1), own_after: 99 }];
        let mut log = format!("seed {seed}, {named} {own_words}: a {}", files[0].n);
        assert!(archive.import_batch(&reading(&files[0])).unwrap().applied);
        for _ in 0..12 {
            let mut i = below(files.len() as u32) as usize;
            if files.len() == 1 && below(3) == 0 {
                let mut copy = files[0].clone();
                (copy.path, copy.place) = ("b", (1, 1));
                copy.own_after = if own_words { copy.n } else { 99 };
                files.push(copy);
                i = 1;
            } else {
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
            }
            let f = &files[i];
            log += &format!("; {} {:?} {} {:?}", f.path, f.place, f.n, f.back);
            let before = stored();
            let now = reading(f);
            let outcome = archive.import_batch(&now);
            let after = stored();
            let [shown, back] = [false, true].map(|back| -> Vec<String> {
                now.sessions.iter().filter(|s| s.session.native_parent_id.is_some() == back).flat_map(|s| s.messages.iter().map(word)).collect()
            });
            let about = format!("{log}: {before:?} became {after:?}, {outcome:?}");
            // No count is lost. When neither file has all of the other, one that moved can also stay in the conversation.
            let counted = |(back, tokens, messages): &(bool, usize, usize)| tokens == messages || (!back && tokens > messages);
            assert!(tokens.borrow().iter().all(counted), "tokens {tokens:?}. {about}");
            for (from, to, says) in [(0, 1, &back), (1, 0, &shown)] {
                for w in &before[from] {
                    assert!(after[from].contains(w) || (says.contains(w) && after[to].contains(w)), "{w} is gone. {about}");
                }
            }
            if outcome.as_ref().is_ok_and(|o| o.applied && o.reason.is_none()) {
                assert!(back.iter().all(|w| after[1].contains(w)), "{about}");
                assert!(shown.iter().all(|w| after[0].contains(w) || before[1].contains(w)), "{about}");
                let again = archive.import_batch(&now);
                assert!(again.as_ref().is_ok_and(|o| !o.applied), "{about}, unchanged: {again:?}");
                assert_eq!(stored(), after, "{about}, unchanged");
            } else {
                assert_eq!(before, after, "{about}");
            }
        }
    }
}

/// Another history under the same number does not come between.
#[test]
fn a_shown_message_with_the_id_of_one_that_was_taken_back_needs_its_words() {
    for anew in [true, false] {
        let archive = archive();
        archive.import_batch(&reading(6, &[], (1, 1), true, anew)).unwrap();
        archive.import_batch(&reading(6, &[3, 4], (2, 1), true, anew)).unwrap();
        let mut other = reading(4, &[], (3, 1), true, anew);
        other.sessions[0].messages[2].blocks = vec![ContentBlock::Text { text: "foreign".into() }];
        for _ in 0..2 {
            assert_eq!(archive.import_batch(&other).unwrap().reason.as_deref(), Some("conflicting_sequence"));
            assert_eq!(words(&archive), parts(&[1, 2, 5, 6], &[3, 4]));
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
