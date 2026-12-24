//! A newer importer can find that a file is about another session than the older one took it for.

mod common;

use common::*;
use orrery_archive::*;

#[test]
fn a_newer_reading_of_the_same_file_drops_the_session_it_does_not_find() {
    let archive = archive();
    let old = batch(2, 1, "p");
    archive.import_batch(&old).unwrap();
    let mut new = old.clone();
    new.source.adapter_version = "2".into();
    new.source.checkpoint.revision = 2;
    let session = &mut new.sessions[0];
    session.session.provenance = new.source.clone();
    session.session.native_id = Some("other".into());
    session.session.id = stable_session_id(&new.source.store.id, "other");
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    assert!(archive.import_batch(&new).unwrap().applied);
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items.iter().map(|s| s.native_id.as_deref()).collect::<Vec<_>>(), [Some("other")]);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

#[test]
fn a_file_that_changed_keeps_the_sessions_it_had() {
    let archive = archive();
    let old = batch(2, 1, "p");
    archive.import_batch(&old).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions.clear();
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 1);
}

#[test]
fn a_newer_reading_keeps_a_session_that_the_agent_deleted_before() {
    let archive = archive();
    archive.import_batch(&batch(2, 1, "p")).unwrap();
    let mut deleted = batch(3, 2, "p");
    deleted.sessions.clear();
    archive.import_batch(&deleted).unwrap();
    let mut new = deleted.clone();
    new.source.adapter_version = "2".into();
    new.source.checkpoint.revision = 3;
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 1);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

/// What an importer stores that does not find the session's own id: the id is made from the file's path.
fn nameless(mut batch: ImportBatch) -> ImportBatch {
    let session = &mut batch.sessions[0];
    session.session.native_id = None;
    session.session.id = normalized_session_id(&batch.source.store.id, None, &batch.source.source_path);
    for m in &mut session.messages {
        m.session_id = session.session.id.clone();
        m.id = stable_message_id(&m.session_id, m.native_id.as_deref().unwrap());
    }
    batch
}

#[test]
fn a_session_gets_its_name_from_a_newer_importer_when_its_file_grew() {
    let archive = archive();
    archive.import_batch(&nameless(batch(2, 1, "p"))).unwrap();
    let mut new = batch(3, 2, "p");
    new.source.adapter_version = "2".into();
    new.sessions[0].session.provenance = new.source.clone();
    assert!(archive.import_batch(&new).unwrap().applied);
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items.iter().map(|s| s.native_id.as_deref()).collect::<Vec<_>>(), [Some("1")]);
    assert_eq!(archive.search("canary1", &Default::default()).unwrap().len(), 1);
}

#[test]
fn a_session_without_a_name_stays_when_its_file_was_replaced() {
    let archive = archive();
    archive.import_batch(&nameless(batch(2, 1, "p"))).unwrap();
    let mut new = batch(3, 1, "p");
    new.source.adapter_version = "2".into();
    new.source.generation = 2;
    new.source.file_identity = "synthetic:inode:2".into();
    new.sessions[0].session.provenance = new.source.clone();
    assert!(archive.import_batch(&new).unwrap().applied);
    assert_eq!(archive.sessions_query(&SessionFilter::default()).unwrap().total, 2);
}
