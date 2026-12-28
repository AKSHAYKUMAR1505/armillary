//! An archive written by the old OpenCode reader takes the fork parent the new reader finds,
//! without doubles.

mod common;

use common::*;
use orrery_archive::*;

/// The old reading did not look at fork_session_id, so a fork had no parent. The new reading
/// names the origin. Both readings use the same session id; only the parent changes.
#[test]
fn an_old_archive_takes_the_fork_parent_without_doubles() {
    let archive = archive();
    let mut old = batch(2, 1, "p");
    old.source.adapter_version = "0.2.0-unverified".into();
    old.sessions[0].session.provenance = old.source.clone();
    old.sessions[0].session.parent_id = None;
    old.sessions[0].session.native_parent_id = None;
    archive.import_batch(&old).unwrap();
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.items[0].parent_id, None);

    // The new reader sees the same file and finds the fork parent.
    let mut new = batch(2, 2, "p");
    new.source.adapter_version = "0.3.0-unverified".into();
    new.source.checkpoint.digest = old.source.checkpoint.digest.clone();
    new.sessions[0].session.provenance = new.source.clone();
    let parent_id = normalized_session_id(&new.source.store.id, Some("ses_root"), &new.source.source_path);
    new.sessions[0].session.parent_id = Some(parent_id);
    new.sessions[0].session.native_parent_id = Some("ses_root".into());
    assert!(archive.import_batch(&new).unwrap().applied);
    let page = archive.sessions_query(&SessionFilter::default()).unwrap();
    assert_eq!(page.total, 1);
    assert!(page.items[0].parent_id.is_some());

    // Every message is still there, exactly once.
    let messages = archive.session_messages(&page.items[0].id).unwrap();
    assert_eq!(messages.len(), 2);
}
