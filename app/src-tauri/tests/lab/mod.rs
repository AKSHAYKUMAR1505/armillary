//! One agent's made-up history in a home folder of its own, imported like the app does it.
#![allow(dead_code)]
use crate::importer::{builtin_adapters, discover_targets, Importer};
use orrery_adapters::engine::{AdapterEngine, SourceContext};
use orrery_adapters::env::{MockEnvironment, SystemFileSystem, TargetOs};
use orrery_archive::{Archive, SessionFilter};
use std::{fs, path::PathBuf, sync::Arc};

pub struct Lab {
    _tmp: tempfile::TempDir,
    pub home: PathBuf,
    agent: &'static str,
    pub archive: Arc<Archive>,
}
/// A session: its native id, that of its parent, its title, words and input tokens.
pub type Told = (String, Option<String>, Option<String>, Vec<String>, Option<u64>);

impl Lab {
    pub fn new(agent: &'static str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        Self { _tmp: tmp, home, agent, archive: Arc::new(Archive::in_memory().unwrap()) }
    }
    pub fn write(&self, path: &str, lines: &[serde_json::Value]) {
        let path = self.home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }
    fn env(&self) -> MockEnvironment {
        MockEnvironment::new(TargetOs::current(), self.home.to_str().unwrap())
    }
    /// Imports twice, and the second time must change nothing.
    pub fn import(&self) -> Vec<Told> {
        let run = || {
            let targets = discover_targets(&self.env(), &SystemFileSystem);
            Importer::new(self.archive.clone()).run_with_env(&targets, Some(self.agent), &self.env(), &|_| {}).unwrap();
            let problems = self.archive.recent_diagnostics(20).unwrap();
            assert!(problems.is_empty(), "{problems:?}");
            self.told()
        };
        let first = run();
        assert_eq!(run(), first, "a second import changes nothing");
        first
    }
    /// Puts into the archive what a version before this one read: every record in its place, in one session.
    pub fn import_as_before(&self, version: &str) {
        let mut adapter = builtin_adapters().into_iter().find(|a| a.id == self.agent).unwrap();
        let targets = discover_targets(&self.env(), &SystemFileSystem);
        let target = targets.iter().find(|t| t.adapter.id == self.agent).unwrap();
        let stores: Vec<_> = target.data_dirs.iter().filter(|d| d.exists()).map(|dir| crate::importer::store_identity(&adapter, dir)).collect();
        // No reader knows this name, so the records are taken as they are.
        adapter.id = "before".into();
        adapter.adapter_version = version.into();
        self.archive.register_agent(&armillary_model::Agent {
            id: self.agent.into(), name: self.agent.into(), vendor: "v".into(), family: "f".into(), kind: "cli".into(),
        }).unwrap();
        for store in stores {
            let context = SourceContext {
                approved_roots: vec![PathBuf::from(&store.canonical_root)], store,
                installation_id: None, generation: 1, revision: 1,
            };
            for source in &adapter.history_sources {
                for mut batch in AdapterEngine::source_batches(&adapter, source, &context, &self.env()).unwrap() {
                    batch.source.adapter_id = self.agent.into();
                    for s in &mut batch.sessions {
                        s.session.agent_id = self.agent.into();
                        s.session.provenance = batch.source.clone();
                    }
                    assert!(self.archive.import_batch(&batch).unwrap().applied);
                }
            }
        }
    }
    pub fn told(&self) -> Vec<Told> {
        let mut all: Vec<Told> = self.archive.sessions_query(&SessionFilter::default()).unwrap().items.into_iter()
            .map(|s| {
                let words = self.archive.session_messages(&s.id).unwrap().iter().flat_map(|m| &m.blocks)
                    .filter_map(|b| match b {
                        armillary_model::ContentBlock::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect();
                (s.native_id.unwrap(), s.native_parent_id, s.title, words, s.usage.input_tokens)
            })
            .collect();
        all.sort();
        for word in all.iter().flat_map(|s| &s.3) {
            assert_eq!(self.archive.search(word, &Default::default()).unwrap().len(), 1, "{word} is found once");
        }
        all
    }
}
