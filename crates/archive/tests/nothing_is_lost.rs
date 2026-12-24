//! Whatever happens to the files of a session, the archive keeps every message and every token it accepted.

mod common;

use common::*;
use orrery_archive::*;
use std::collections::BTreeSet;

fn read_from(mut b: ImportBatch, path: &str, generation: u64, revision: u64) -> ImportBatch {
    b.source.source_path = path.into();
    b.source.file_identity = format!("synthetic:{path}:{generation}");
    b.source.generation = generation;
    b.source.checkpoint.revision = revision;
    b.sessions[0].session.provenance = b.source.clone();
    b
}

fn counts(b: &mut ImportBatch, tokens: &[u64], named: bool) {
    let source = b.source.clone();
    let session = &mut b.sessions[0].session;
    let observations = tokens.iter().enumerate().map(|(i, n)| UsageObservation {
        event_id: normalized_usage_id(&session.id, named.then(|| format!("u{i}")).as_deref(), &source.key(), source.generation, i as u32 + 1),
        semantics: UsageSemantics::Delta,
        input_tokens: Some(*n),
        output_tokens: Some(1),
        at: Some(1_700_000_000_000 + i as i64),
    });
    session.usage = Usage::from_observations(observations.collect()).unwrap();
}

fn cumulative(b: &mut ImportBatch, tokens: &[u64], named: bool) {
    counts(b, tokens, named);
    let session = &mut b.sessions[0].session;
    let mut observations = session.usage.observations.clone();
    for o in &mut observations {
        o.semantics = UsageSemantics::Cumulative;
    }
    session.usage = Usage::from_observations(observations).unwrap();
}

fn newer_importer(mut b: ImportBatch) -> ImportBatch {
    b.source.adapter_version = "2".into();
    b.sessions[0].session.provenance = b.source.clone();
    b
}

fn input_tokens(archive: &Archive) -> u64 {
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    page.items.iter().map(|s| s.usage.input_tokens.unwrap_or(0)).sum()
}

#[test]
fn a_copy_with_more_messages_and_fewer_tokens_keeps_the_tokens() {
    for named in [true, false] {
        let archive = archive();
        let mut a = read_from(batch(3, 1, "p"), "a.jsonl", 1, 1);
        counts(&mut a, &[60, 40, 50], named);
        archive.import_batch(&a).unwrap();
        let mut b = read_from(batch(4, 1, "p"), "b.jsonl", 1, 1);
        counts(&mut b, &[60], named);
        assert!(archive.import_batch(&b).unwrap().applied);
        assert_eq!(input_tokens(&archive), 150, "each count once, named {named}");
        assert!(!archive.import_batch(&b).unwrap().applied, "the same read again changes nothing");
        // The copy grows, and with it the total.
        let mut b = read_from(batch(5, 1, "p"), "b.jsonl", 1, 2);
        counts(&mut b, &[60, 40, 50, 7], named);
        archive.import_batch(&b).unwrap();
        assert!(input_tokens(&archive) >= 157, "named {named}: {}", input_tokens(&archive));
        assert_eq!(archive.search("canary5", &Default::default()).unwrap().len(), 1);
    }
}

/// Random histories of one session in two files: they grow, are rewritten, are copied and are read by newer importers.
#[test]
fn no_accepted_message_is_lost_in_random_histories() {
    let mut seed = 20_261_224_u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    for history in 0..120 {
        let archive = archive();
        let mut accepted = BTreeSet::new();
        // What each file holds now: the words of its messages, its generation, revision and importer.
        let mut files = [(Vec::<String>::new(), 1_u64, 0_u64, 1_u64), (Vec::new(), 1, 0, 1)];
        let mut log = Vec::new();
        for step in 0..10 {
            let f = random(2) as usize;
            let what = random(6);
            match what {
                0 if step > 0 => files[f].0 = files[1 - f].0.clone(),
                1 => {
                    let n = files[f].0.len() as u64 + random(2);
                    files[f].0 = (0..n).map(|i| format!("new{history}x{step}x{i}")).collect();
                }
                2 => files[f].3 += 1,
                _ => {}
            }
            if what != 2 || files[f].0.is_empty() {
                let word = format!("word{history}x{step}");
                files[f].0.push(word);
            }
            // A file with other content is a new generation; a longer one with the same start goes on.
            if what < 2 {
                files[f].1 += 1;
            }
            files[f].2 += 1;
            let (words, generation, revision, importer) = files[f].clone();
            let has_name = random(3) > 0;
            log.push(format!("{step}: file {f} {words:?} generation {generation} importer {importer} named {has_name}"));
            let mut b = batch(words.len() as u32, 1, "p");
            b.source.adapter_version = importer.to_string();
            b.source.checkpoint.digest = stable_id("digest", &[&words.join(" ")]);
            let mut b = read_from(b, if f == 0 { "a.jsonl" } else { "b.jsonl" }, generation, revision);
            let key = b.source.key();
            let path = b.source.source_path.clone();
            let session = &mut b.sessions[0];
            session.session.native_id = has_name.then(|| "1".into());
            session.session.id = normalized_session_id(&b.source.store.id, session.session.native_id.as_deref(), &path);
            for (m, word) in session.messages.iter_mut().zip(&words) {
                m.session_id = session.session.id.clone();
                m.native_id = None;
                m.id = normalized_message_id(&m.session_id, None, &key, generation, m.seq);
                m.blocks = vec![ContentBlock::Text { text: word.clone() }];
            }
            // A refused import changes nothing; the words of an accepted one are in the archive from now on.
            if archive.import_batch(&b).is_ok_and(|o| o.applied) {
                accepted.extend(words);
            }
            let page = archive.sessions_query(&SessionFilter::default()).unwrap();
            let stored: BTreeSet<_> = page.items.iter()
                .flat_map(|s| archive.session_messages(&s.id).unwrap())
                .map(|m| m.blocks[0].search_text())
                .collect();
            let lost: Vec<_> = accepted.difference(&stored).collect();
            assert!(lost.is_empty(), "lost {lost:?}\n{}", log.join("\n"));
        }
    }
}

#[test]
fn a_copy_that_is_deleted_leaves_the_session_to_the_other_file() {
    let archive = archive();
    let a = read_from(batch(3, 1, "p"), "a.jsonl", 1, 1);
    let b = read_from(batch(4, 1, "p"), "b.jsonl", 1, 1);
    archive.import_batch(&a).unwrap();
    archive.import_batch(&b).unwrap();
    let delete = |b: &ImportBatch| {
        archive
            .confirm_source_deleted(&ConfirmedSourceDeletion {
                source: b.source.clone(),
                evidence: evidence("confirmed_source_deletion"),
            })
            .unwrap();
    };
    delete(&b);
    for n in 1..=3 {
        assert_eq!(archive.search(&format!("canary{n}"), &Default::default()).unwrap().len(), 1, "canary{n}");
    }
    // The file that is left grows, and is read as before.
    let grown = read_from(batch(5, 1, "p"), "a.jsonl", 1, 2);
    assert!(archive.import_batch(&grown).unwrap().applied);
    assert_eq!(archive.search("canary5", &Default::default()).unwrap().len(), 1);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
    // With the last file the session goes too.
    delete(&grown);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 0);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 0);
}

#[test]
fn a_copy_with_an_older_running_total_keeps_the_latest() {
    for named in [true, false] {
        for upgraded in [false, true] {
            let archive = archive();
            let mut a = read_from(batch(3, 1, "p"), "a.jsonl", 1, 1);
            cumulative(&mut a, &[100, 200], named);
            archive.import_batch(&a).unwrap();
            let mut b = read_from(batch(4, 1, "p"), "b.jsonl", 1, 1);
            if upgraded {
                b = newer_importer(b);
            }
            cumulative(&mut b, &[100], named);
            assert!(archive.import_batch(&b).unwrap().applied);
            assert_eq!(input_tokens(&archive), 200, "named {named}, upgraded {upgraded}");
            assert!(!archive.import_batch(&b).unwrap().applied, "the same read again changes nothing");
        }
    }
}

/// An older importer counted a reply three times, at one time. The newer one is right, also for a copy.
#[test]
fn a_newer_importer_still_corrects_what_was_counted_twice() {
    let archive = archive();
    let mut a = read_from(batch(3, 1, "p"), "a.jsonl", 1, 1);
    counts(&mut a, &[50, 50, 50], false);
    let session = &mut a.sessions[0].session;
    let mut observations = session.usage.observations.clone();
    for o in &mut observations {
        o.at = Some(1_700_000_000_000);
    }
    session.usage = Usage::from_observations(observations).unwrap();
    archive.import_batch(&a).unwrap();
    let mut b = newer_importer(read_from(batch(4, 1, "p"), "b.jsonl", 1, 1));
    counts(&mut b, &[50], false);
    archive.import_batch(&b).unwrap();
    assert_eq!(input_tokens(&archive), 50);
}

#[test]
fn the_session_that_was_taken_for_another_leaves_its_tokens() {
    let archive = archive();
    let mut old = read_from(batch(2, 1, "p"), "a.jsonl", 1, 1);
    let session = &mut old.sessions[0];
    session.session.native_id = None;
    session.session.id = normalized_session_id(&old.source.store.id, None, "a.jsonl");
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    counts(&mut old, &[100], true);
    archive.import_batch(&old).unwrap();
    let new = newer_importer(read_from(batch(2, 1, "p"), "a.jsonl", 1, 2));
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 1);
    assert_eq!(input_tokens(&archive), 100);
    assert!(!archive.import_batch(&new).unwrap().applied, "the same read again changes nothing");
    // The next read of the file keeps them as well.
    let next = newer_importer(read_from(batch(3, 1, "p"), "a.jsonl", 1, 3));
    archive.import_batch(&next).unwrap();
    assert_eq!(input_tokens(&archive), 100);
}
