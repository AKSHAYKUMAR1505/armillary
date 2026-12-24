//! Two copies of the app that run at once share one archive file.

mod common;

use common::*;
use orrery_archive::*;
use std::sync::Barrier;

#[test]
fn two_copies_import_at_the_same_time() {
    for _ in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let start = Barrier::new(4);
        std::thread::scope(|scope| {
            for copy in 0..4 {
                let (path, start) = (&path, &start);
                scope.spawn(move || {
                    start.wait();
                    let archive = Archive::open(path).unwrap_or_else(|e| panic!("copy {copy} opens the archive: {e}"));
                    archive.register_agent(&agent("test")).unwrap();
                    for n in 0..50 {
                        let batch = batch(5, 1, &format!("{copy}-{n}"));
                        archive.import_batch(&batch).unwrap_or_else(|e| panic!("copy {copy}, session {n}: {e}"));
                    }
                });
            }
        });
        let page = Archive::open(&path).unwrap().sessions_query(&SessionFilter::default()).unwrap();
        assert_eq!(page.total, 200);
    }
}

#[test]
fn copies_that_start_together_open_a_new_archive() {
    for round in 0..150 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let start = Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    Archive::open(&path).unwrap_or_else(|e| panic!("round {round}: {e}"));
                });
            }
        });
    }
}
