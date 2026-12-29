//! Background importer: runs installed adapters against their data folders,
//! writing into the archive through the contract's import batches.
//! Debounced notify watcher re-imports on data folder changes.
//! Emits `import:progress` payloads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use armillary_model::{
    Agent, ContentBlock, ImportBatch, ImportDiagnostic, Message, NormalizedSession, ReadStatus,
};
use orrery_adapters::detection::detect_agent;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::env::{Environment, FileSystem};
use orrery_adapters::{keeps_rollouts, AdapterDef};
use orrery_archive::{Archive, ArchiveError};

/// Built-in adapter definitions shipped with the app.
pub const BUILTIN_ADAPTER_TOMLS: &[(&str, &str)] = &[
    (
        "claude-code",
        include_str!("../../../crates/adapters/src/builtins/claude-code.toml"),
    ),
    (
        "codex-cli",
        include_str!("../../../crates/adapters/src/builtins/codex-cli.toml"),
    ),
];

#[cfg(test)]
thread_local! {
    /// How often this thread looked for the agents.
    pub static DISCOVERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One adapter plus the machine data folders it should read.
#[derive(Debug, Clone)]
pub struct ImportTarget {
    pub adapter: AdapterDef,
    pub data_dirs: Vec<PathBuf>,
}

/// A progress event on the `import:progress` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    /// "started" | "adapter" | "finished"
    pub phase: String,
    /// Adapter id for phase "adapter"; empty for run-level phases.
    pub agent_id: String,
    pub sessions_imported: u32,
    pub adapters_done: u32,
    pub adapters_total: u32,
}

/// An event on the `import:progress` stream. Same camelCase JSON shape as the first run's
/// `firstrun::ImportPayload` (a unit test in main.rs keeps the two identical).
///
/// Per agent: "started", zero or more "progress", then "finished" (or "error" when the agent's
/// run fails). A run also brackets itself with one event whose `agent_id` is empty and phase
/// "started", and one with an empty `agent_id` and phase "finished" (run totals), so a listener
/// knows when a background import ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPayload {
    /// Adapter id; empty for the run-level "started" and "finished" events.
    pub agent_id: String,
    /// "started" | "progress" | "finished" | "error"
    pub phase: String,
    /// Sessions accepted into the archive so far (run total on the run-level "finished").
    pub sessions_imported: u32,
    /// Sessions discovered so far (grows while sources are listed).
    pub sessions_known: u32,
    /// First source read error for the agent, or the failure reason for phase "error".
    pub error: Option<String>,
    /// Sorted distinct project folder basenames of the agent's sessions (agent "finished" only).
    pub projects: Vec<String>,
}

/// A per-batch observation for one agent, reported by `Importer::run_observed`.
/// `sessions_known` grows as sources are listed; `sessions_imported` grows as batches are accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchProgress {
    pub agent_id: String,
    pub sessions_known: u32,
    pub sessions_imported: u32,
    pub error: Option<String>,
}

/// Totals for one import run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub adapters: u32,
    pub sessions: u32,
    pub messages: u32,
}

/// Parse the built-in adapter definitions shipped with the app.
pub fn builtin_adapters() -> Vec<AdapterDef> {
    orrery_adapters::builtin_adapters()
}

/// Find every built-in adapter that is installed on this machine, with its
/// existing data folders. Reads only what adapter specs declare, never writes.
pub fn discover_targets(env: &dyn Environment, fs: &dyn FileSystem) -> Vec<ImportTarget> {
    #[cfg(test)]
    DISCOVERIES.with(|n| n.set(n.get() + 1));
    let canonical = CanonicalHomeEnvironment { base: env };
    let env: &dyn Environment = &canonical;
    let mut targets = Vec::new();
    let os = env.os();
    let os_key = os.as_str();

    for adapter in builtin_adapters() {
        if adapter.history_sources.is_empty() {
            continue;
        }
        let detection = detect_agent(&adapter, env, fs);
        let mut data_dirs = detection.data_paths;

        // Also check if any history source base directory exists
        for source in &adapter.history_sources {
            let patterns = source.paths.get(os_key).or_else(|| source.paths.get("default"));
            if let Some(patterns) = patterns {
                for pattern in patterns {
                    let prefix = pattern.split(['*', '?', '[']).next().unwrap_or(pattern);
                    let base_dir_str = if prefix.ends_with('/') || prefix.ends_with('\\') {
                        prefix.trim_end_matches(['/', '\\'])
                    } else {
                        std::path::Path::new(prefix)
                            .parent()
                            .and_then(|p| p.to_str())
                            .unwrap_or(prefix)
                    };
                    if !base_dir_str.is_empty() {
                        if let Ok(expanded) = orrery_adapters::path_expansion::expand_path(base_dir_str, os, env) {
                            if fs.exists(&expanded) && fs.is_dir(&expanded) {
                                if !data_dirs.contains(&expanded) {
                                    data_dirs.push(expanded);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Deduplicate and filter out nested subdirectories
        data_dirs.sort();
        data_dirs.dedup();
        let mut deduplicated: Vec<PathBuf> = Vec::new();
        for dir in data_dirs {
            let is_nested = deduplicated.iter().any(|parent| dir.starts_with(parent));
            if !is_nested {
                deduplicated.push(dir);
            }
        }

        if detection.installed || !deduplicated.is_empty() {
            targets.push(ImportTarget {
                adapter,
                data_dirs: deduplicated,
            });
        }
    }
    targets
}

/// Helper environment wrapper that overrides home_dir and HOME for scoped runs (e.g. tests).
struct ScopedEnvironment<'a> {
    base: &'a dyn Environment,
    home: PathBuf,
}

impl<'a> Environment for ScopedEnvironment<'a> {
    fn home_dir(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
    fn var(&self, key: &str) -> Option<String> {
        if key == "HOME" || key == "USERPROFILE" {
            Some(self.home.to_string_lossy().to_string())
        } else {
            self.base.var(key)
        }
    }
    fn os(&self) -> orrery_adapters::env::TargetOs {
        self.base.os()
    }
}

/// An environment whose HOME (and USERPROFILE and `home_dir`) is the canonical form of the base
/// environment's, when that path exists and can be canonicalised. A HOME reached through a symlink
/// (on macOS `/tmp` is a link to `/private/tmp`) otherwise expands history patterns to a path
/// that no canonical file path ever matches. Every other variable is passed through unchanged.
struct CanonicalHomeEnvironment<'a> {
    base: &'a dyn Environment,
}

/// The canonical form of `path`, or `path` itself when it cannot be canonicalised (it does not
/// exist, or this is Windows where a canonical path carries the `\\?\` prefix).
fn canonical_or_same(path: PathBuf) -> PathBuf {
    if cfg!(windows) {
        return path;
    }
    path.canonicalize().unwrap_or(path)
}

impl<'a> Environment for CanonicalHomeEnvironment<'a> {
    fn home_dir(&self) -> Option<PathBuf> {
        self.base.home_dir().map(canonical_or_same)
    }
    fn var(&self, key: &str) -> Option<String> {
        let value = self.base.var(key)?;
        if key == "HOME" || key == "USERPROFILE" {
            Some(canonical_or_same(PathBuf::from(&value)).to_string_lossy().to_string())
        } else {
            Some(value)
        }
    }
    fn os(&self) -> orrery_adapters::env::TargetOs {
        self.base.os()
    }
}

/// Infer the effective home directory from target data directories if they live in a test sandbox.
fn infer_home_dir(targets: &[ImportTarget], base_env: &dyn Environment) -> Option<PathBuf> {
    for target in targets {
        for dir in &target.data_dirs {
            if let Some(sys_home) = base_env.home_dir() {
                if let (Ok(can_dir), Ok(can_home)) = (dir.canonicalize(), sys_home.canonicalize()) {
                    if can_dir.starts_with(&can_home) {
                        return Some(can_home);
                    }
                }
            }
            // Check against known path patterns
            for hs in &target.adapter.history_sources {
                if let Some(patterns) = hs.paths.get(base_env.os().as_str()).or_else(|| hs.paths.get("default")) {
                    for pat in patterns {
                        if pat.starts_with("~/") {
                            let rel = &pat[2..];
                            let first_part = rel.split(['/', '\\', '*']).next().unwrap_or(rel);
                            let needle = format!("/{}", first_part);
                            let dir_str = dir.to_string_lossy();
                            if let Some(idx) = dir_str.find(&needle) {
                                let inferred = PathBuf::from(&dir_str[..idx]);
                                if inferred.exists() {
                                    return Some(inferred.canonicalize().unwrap_or(inferred));
                                }
                            }
                        }
                    }
                }
            }
            for (_os_name, paths) in &target.adapter.detection.paths {
                for folder in &paths.data_folders {
                    if folder.starts_with("~/") {
                        let rel = &folder[2..];
                        let first_part = rel.split(['/', '\\']).next().unwrap_or(rel);
                        let needle = format!("/{}", first_part);
                        let dir_str = dir.to_string_lossy();
                        if let Some(idx) = dir_str.find(&needle) {
                            let inferred = PathBuf::from(&dir_str[..idx]);
                            if inferred.exists() {
                                return Some(inferred.canonicalize().unwrap_or(inferred));
                            }
                        }
                    }
                }
            }
        }
    }
    base_env.home_dir()
}

/// Compute the canonical store identity for an adapter and a data directory.
/// This is the shared store identity helper required by G11 so that live sessions
/// and imported archive sessions agree on store identity.
pub fn store_identity(adapter: &AdapterDef, data_dir: &Path) -> armillary_model::StoreIdentity {
    let canonical_root = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    // The archive is a second directory of the same Codex store. Keep the
    // existing sessions identity across archive, restore and app upgrades.
    let canonical_root = if keeps_rollouts(&adapter.id) && canonical_root.ends_with("archived_sessions") {
        canonical_root.with_file_name("sessions")
    } else {
        canonical_root
    };
    let canonical_root_str = canonical_root.to_string_lossy().to_string();
    let namespace = adapter.store_namespace.as_deref().unwrap_or(&adapter.id);
    armillary_model::StoreIdentity::new(
        namespace,
        &canonical_root_str,
        "default",
    )
}

fn infer_home_from_file_path(file: &Path) -> Option<PathBuf> {
    let s = file.to_string_lossy();
    let markers = [
        "/.claude/",
        "/.codex/",
        "/.gemini/",
        "/.local/share/",
        "/Library/Application Support/",
    ];
    for m in &markers {
        if let Some(pos) = s.find(m) {
            let home_candidate = PathBuf::from(&s[..pos]);
            if home_candidate.exists() {
                return Some(home_candidate);
            }
        }
    }
    None
}

/// Finds the stores of session files. One finder serves one pass over many files: reading the catalogue
/// and looking for the agents takes far longer than a file, and the answer is the same within the pass.
#[derive(Default)]
pub struct StoreFinder {
    adapters: HashMap<String, AdapterDef>,
    /// The targets under each home, `None` for the home of this process.
    targets: HashMap<Option<PathBuf>, Vec<ImportTarget>>,
}

impl StoreFinder {
    /// Resolve the canonical store identity for a given session file belonging to an agent.
    /// Looks up the discovered canonical data folder for the agent (matching against `file_path`),
    /// falling back to custom roots or the containing directory, and calls `store_identity`.
    pub fn resolve(
        &mut self,
        agent_id: &str,
        file_path: &Path,
        custom_roots: Option<&HashMap<String, PathBuf>>,
    ) -> armillary_model::StoreIdentity {
        let adapter: &AdapterDef = self.adapters.entry(agent_id.to_string()).or_insert_with(|| {
            orrery_adapters::get_builtin_adapter(agent_id).unwrap_or_else(|| {
                orrery_adapters::AdapterDef {
                    id: agent_id.to_string(),
                    name: agent_id.to_string(),
                    vendor: "Unknown".into(),
                    family: "Other".into(),
                    kind: "cli".into(),
                    adapter_version: "1.0.0".into(),
                    store_namespace: None,
                    homepage: None,
                    docs_url: None,
                    coverage: None,
                    detection: Default::default(),
                    history_sources: vec![],
                }
            })
        });

        let canonical_file = file_path.canonicalize().unwrap_or_else(|_| file_path.to_path_buf());

        // 1. Check custom roots (e.g. from test config or explicit history roots)
        if let Some(roots) = custom_roots {
            if let Some(custom_root) = roots.get(agent_id) {
                let can_custom = custom_root.canonicalize().unwrap_or_else(|_| custom_root.clone());
                if canonical_file.starts_with(&can_custom) {
                    if agent_id == "claude-code"
                        && can_custom.join("projects").exists()
                        && canonical_file.starts_with(&can_custom.join("projects"))
                    {
                        return store_identity(adapter, &can_custom.join("projects"));
                    }
                    if keeps_rollouts(agent_id)
                        && can_custom.join("sessions").exists()
                        && canonical_file.starts_with(&can_custom.join("sessions"))
                    {
                        return store_identity(adapter, &can_custom.join("sessions"));
                    }
                    return store_identity(adapter, &can_custom);
                }
            }
        }

        // 2. Discover targets using system environment and inferring home if file is in a temp/scoped home
        let targets = self.targets.entry(infer_home_from_file_path(&canonical_file)).or_insert_with_key(|home| {
            let sys_env = orrery_adapters::env::SystemEnvironment;
            let fs = orrery_adapters::env::SystemFileSystem;
            match home {
                Some(home) => discover_targets(&ScopedEnvironment { base: &sys_env, home: home.clone() }, &fs),
                None => discover_targets(&sys_env, &fs),
            }
        });
        if let Some(target) = targets.iter().find(|t| t.adapter.id == agent_id) {
            for dir in &target.data_dirs {
                let can_dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                if canonical_file.starts_with(&can_dir) {
                    return store_identity(adapter, &can_dir);
                }
            }
        }

        // 3. Known relative folder heuristics for reference adapters (claude-code: projects, codex-cli: sessions)
        let mut curr = canonical_file.parent();
        while let Some(parent) = curr {
            let name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if (agent_id == "claude-code" && name == "projects")
                || (keeps_rollouts(agent_id) && name == "sessions")
                || (agent_id == "antigravity-cli" && (name == "antigravity-cli" || name == ".gemini"))
            {
                return store_identity(adapter, parent);
            }
            curr = parent.parent();
        }

        // 4. Fallback to file's immediate parent directory
        let fallback_dir = canonical_file.parent().unwrap_or(&canonical_file);
        store_identity(adapter, fallback_dir)
    }
}

/// Whether an observed batch deserves a "progress" event. `last` is the (known, imported) pair
/// of the last emitted progress event, (0, 0) after "started". Deterministic: no clocks. Large
/// histories produce about 40 events per agent instead of one per file. (A copy of the first
/// run's throttle: integration tests include this file without `firstrun.rs`.)
fn progress_due(has_error: bool, known: u32, imported: u32, last: (u32, u32)) -> bool {
    if has_error || known != last.0 {
        return true;
    }
    if imported >= known && imported > last.1 {
        return true;
    }
    imported >= last.1.saturating_add((known / 40).max(1)) && imported > last.1
}

/// True when `c` can be part of a file or folder name (so a home path cannot end or start next to it).
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

/// Replace every home folder prefix in `text` with "~". A home matches only at a path-component
/// boundary: not in the middle of a longer name (`/Users/annabel` is not `/Users/ann`) and not
/// as the tail of a longer path (`/mnt/Users/ann`). The longest home wins, so a canonical form
/// that contains the raw one is replaced whole. Empty homes and the filesystem root are ignored.
pub fn redact_home(text: &str, homes: &[String]) -> String {
    let mut roots: Vec<&str> = homes
        .iter()
        .map(|h| h.trim_end_matches(['/', '\\']))
        .filter(|h| !h.is_empty())
        .collect();
    roots.sort_by_key(|r| std::cmp::Reverse(r.len()));
    roots.dedup();
    if roots.is_empty() || text.is_empty() {
        return text.to_string();
    }
    let before_ok = |i: usize| match text[..i].chars().next_back() {
        None => true,
        Some(c) => !(is_name_char(c) || matches!(c, '/' | '\\' | '.' | '~' | '+')),
    };
    let after_ok = |j: usize| {
        let mut rest = text[j..].chars();
        match rest.next() {
            None | Some('/') | Some('\\') => true,
            Some('.') => !rest.next().is_some_and(is_name_char),
            Some(c) => !is_name_char(c),
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(root) = roots.iter().find(|r| rest.starts_with(**r) && before_ok(i) && after_ok(i + r.len())) {
            out.push('~');
            i += root.len();
            continue;
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// The home folder of `env` as the OS reports it (HOME / USERPROFILE / home_dir) and its canonical
/// form, for `redact_home`.
fn home_prefixes(env: &dyn Environment) -> Vec<String> {
    let mut paths: Vec<PathBuf> = Vec::new();
    paths.extend(env.home_dir());
    paths.extend(["HOME", "USERPROFILE"].iter().filter_map(|k| env.var(k)).map(PathBuf::from));
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        if let Ok(canonical) = p.canonicalize() {
            out.push(canonical.to_string_lossy().to_string());
        }
        out.push(p.to_string_lossy().to_string());
    }
    out.sort();
    out.dedup();
    out
}

/// Plain file notices retained for the Field Guide until the source is repaired or removed.
pub(crate) const NOTICES: [&str; 4] = ["limit", "damaged_line", "left_out", "conflict"];

fn catalogue_agent(adapter: &AdapterDef) -> Agent {
    Agent {
        id: adapter.id.clone(),
        name: adapter.name.clone(),
        vendor: adapter.vendor.clone(),
        family: adapter.family.clone(),
        kind: adapter.kind.clone(),
    }
}

/// Last folder name of a project root (either separator, trailing separators ignored).
fn project_basename(root: &str) -> String {
    let trimmed = root.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => root.to_string(),
    }
}

/// Imports adapter output into the archive through contract import batches.
pub struct Importer {
    archive: Arc<Archive>,
    /// The cancel epoch this run started in; a later `cancel_running_imports` ends it.
    epoch: u64,
    /// Tests only: the cancel epoch is process-wide, so a test that cancels (watcher_stop_race)
    /// waits until no other test's importer is alive instead of cancelling it.
    #[cfg(test)]
    _cancel_guard: Option<cancel_test_lock::Shared>,
}

#[cfg(test)]
pub(crate) static CANCEL_TEST_LOCK: cancel_test_lock::Lock = cancel_test_lock::Lock::new();

#[cfg(test)]
thread_local! {
    static HOLDING_CANCEL_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The files that importers on this thread have asked to read.
    static FILE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) struct CancelWriteGuard(#[allow(dead_code)] cancel_test_lock::Alone);

#[cfg(test)]
impl Drop for CancelWriteGuard {
    fn drop(&mut self) {
        HOLDING_CANCEL_WRITE.with(|h| h.set(false));
    }
}

#[cfg(test)]
pub(crate) fn cancel_test_write_guard() -> CancelWriteGuard {
    let g = CANCEL_TEST_LOCK.write();
    HOLDING_CANCEL_WRITE.with(|h| h.set(true));
    CancelWriteGuard(g)
}

#[cfg(test)]
pub(crate) fn cancel_test_guard() -> Option<cancel_test_lock::Shared> {
    if HOLDING_CANCEL_WRITE.with(|h| h.get()) {
        None
    } else {
        Some(CANCEL_TEST_LOCK.read())
    }
}

/// The error a stopped run returns.
pub(crate) const IMPORT_CANCELLED: &str = "import cancelled";

static IMPORT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// End every import that is running now (consent withdrawn, or the archive is being deleted): each
/// stops before its next file read and before writing its next batch, and goes on to no other
/// source or agent. Imports started afterwards run normally.
pub fn cancel_running_imports() {
    IMPORT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// The cancel epoch now. A thread that will build its importer later reads this first, so a stop
/// in between still cancels that importer (`Importer::with_epoch`).
pub(crate) fn current_epoch() -> u64 {
    IMPORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst)
}

impl Importer {
    pub fn new(archive: Arc<Archive>) -> Self {
        #[cfg(test)]
        let _cancel_guard = cancel_test_guard();
        Self {
            archive,
            epoch: IMPORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst),
            #[cfg(test)]
            _cancel_guard,
        }
    }

    /// An importer that belongs to an earlier cancel epoch. The watcher takes the epoch when the
    /// first file event arrives, so a stop during its debounce wait still cancels the run.
    pub(crate) fn with_epoch(archive: Arc<Archive>, epoch: u64) -> Self {
        Self {
            archive,
            epoch,
            #[cfg(test)]
            _cancel_guard: cancel_test_guard(),
        }
    }

    fn cancelled(&self) -> bool {
        IMPORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != self.epoch
    }

    /// Run `f` (an adapter's reads) with this importer's stop installed for every file read.
    fn reading<R>(&self, f: impl FnOnce() -> R) -> R {
        let epoch = self.epoch;
        let stop: std::rc::Rc<dyn Fn() -> bool> = std::rc::Rc::new(move || {
            #[cfg(test)]
            FILE_READS.with(|n| n.set(n.get() + 1));
            IMPORT_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != epoch
        });
        orrery_adapters::boundary::with_read_stop(stop, f)
    }

    /// True once a stop (`cancel_running_imports`) has ended this importer's runs.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled()
    }

    /// Run (a subset of) the targets and write their batches into the archive.
    /// `agent_filter` limits the run to one adapter id when set.
    pub fn run(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        emit: &dyn Fn(ImportProgress),
    ) -> Result<ImportSummary, String> {
        let base_env = orrery_adapters::env::SystemEnvironment;
        if let Some(home) = infer_home_dir(targets, &base_env) {
            let scoped = ScopedEnvironment { base: &base_env, home };
            self.run_with_env(targets, agent_filter, &scoped, emit)
        } else {
            self.run_with_env(targets, agent_filter, &base_env, emit)
        }
    }

    /// Run targets using an explicit Environment instance.
    pub fn run_with_env(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        env: &dyn Environment,
        emit: &dyn Fn(ImportProgress),
    ) -> Result<ImportSummary, String> {
        self.run_observed(targets, agent_filter, env, emit, &|_| {})
    }

    /// Run like `run_with_env`, reporting `ImportPayload` events (see its docs for the sequence).
    ///
    /// Each agent runs on its own through `run_observed`. An agent whose run fails gets an
    /// "error" event and the run carries on; the result is still `Ok` with the totals of the
    /// agents that succeeded. `Err` is returned when the run cannot start at all (the archive is
    /// unusable), before any event is emitted, and when a stop ends the run (`IMPORT_CANCELLED`),
    /// after the run-level "finished" event.
    pub fn run_reporting(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        env: &dyn Environment,
        emit: &dyn Fn(ImportPayload),
    ) -> Result<ImportSummary, String> {
        self.run_selected(targets, &|id| agent_filter.is_none_or(|f| f == id), env, emit)
    }

    /// `run_reporting` for the agents that `wanted` names. The notices of the other agents stay as they are.
    fn run_selected(
        &self,
        targets: &[ImportTarget],
        wanted: &dyn Fn(&str) -> bool,
        env: &dyn Environment,
        emit: &dyn Fn(ImportPayload),
    ) -> Result<ImportSummary, String> {
        let _priority = self.archive.prioritize_import();
        // Fail early, and quietly, when the archive cannot be read at all.
        self.archive.agents().map_err(|e| e.to_string())?;

        // Events can reach the screen and logs; the archive's stored diagnostics keep the full text.
        let homes = home_prefixes(env);
        let event = |agent_id: &str, phase: &str, imported: u32, known: u32, error: Option<String>, projects: Vec<String>| {
            let error = error.map(|e| redact_home(&e, &homes));
            emit(ImportPayload {
                agent_id: agent_id.to_string(),
                phase: phase.to_string(),
                sessions_imported: imported,
                sessions_known: known,
                error,
                projects,
            });
        };

        let ids: Vec<&str> = targets
            .iter()
            .map(|t| t.adapter.id.as_str())
            .filter(|id| wanted(id))
            .collect();

        event("", "started", 0, 0, None, Vec::new());
        let mut summary = ImportSummary::default();
        let mut total_known = 0u32;
        let mut seen: Vec<String> = Vec::new();
        let mut every_agent_ran = true;
        for id in ids {
            // A stop ends the whole run: no further agent is read (R-1).
            if self.cancelled() {
                event("", "finished", summary.sessions, total_known, None, Vec::new());
                return Err(IMPORT_CANCELLED.to_string());
            }
            event(id, "started", 0, 0, None, Vec::new());

            let last = std::cell::Cell::new((0u32, 0u32)); // (imported, known) as last observed
            let last_emitted = std::cell::Cell::new((0u32, 0u32)); // (known, imported) as last emitted
            let first_error: std::cell::RefCell<Option<String>> = std::cell::RefCell::new(None);
            let observer = |b: BatchProgress| {
                if first_error.borrow().is_none() {
                    *first_error.borrow_mut() = b.error.clone();
                }
                last.set((b.sessions_imported, b.sessions_known));
                if !progress_due(b.error.is_some(), b.sessions_known, b.sessions_imported, last_emitted.get()) {
                    return;
                }
                last_emitted.set((b.sessions_known, b.sessions_imported));
                event(id, "progress", b.sessions_imported, b.sessions_known, b.error, Vec::new());
            };

            match self.run_observed_seen(targets, Some(id), env, &|_| {}, &observer, &mut seen) {
                Ok(agent) => {
                    let known = last.get().1.max(agent.sessions);
                    let projects = self.agent_projects(id)?;
                    summary.adapters += agent.adapters;
                    summary.sessions += agent.sessions;
                    summary.messages += agent.messages;
                    total_known += known;
                    event(id, "finished", agent.sessions, known, first_error.borrow().clone(), projects);
                }
                Err(e) => {
                    let (imported, known) = last.get();
                    total_known += known;
                    if self.cancelled() {
                        event(id, "error", imported, known, Some("Import stopped".to_string()), Vec::new());
                        event("", "finished", summary.sessions, total_known, None, Vec::new());
                        return Err(IMPORT_CANCELLED.to_string());
                    }
                    every_agent_ran = false;
                    event(id, "error", imported, known, Some(e), Vec::new());
                }
            }
        }
        // The run read every source of its agents: a notice for a file it did not see (removed,
        // or its agent folder gone) is stale (R-3 / RR1-1).
        if every_agent_ran && !self.cancelled() {
            let seen = seen.into_iter().collect();
            // A notice of an earlier build does not tell its agent, and waits for a run over all of them.
            let all = targets.iter().all(|t| wanted(&t.adapter.id));
            let _ = self.archive.retain_diagnostics(&NOTICES, &seen, &|agent| agent.map_or(all, wanted));
        }
        event("", "finished", summary.sessions, total_known, None, Vec::new());
        Ok(summary)
    }

    /// Sorted distinct project folder basenames of one agent's archived sessions.
    fn agent_projects(&self, agent_id: &str) -> Result<Vec<String>, String> {
        let mut projects: Vec<String> = Vec::new();
        if agent_id == T3_CODE {
            let roots = self.archive.projects_of_adapter(agent_id).map_err(|e| e.to_string())?;
            projects.extend(roots.iter().map(|r| project_basename(r)));
        }
        let roots = self.archive.projects_of_agent(agent_id).map_err(|e| e.to_string())?;
        projects.extend(roots.iter().map(|r| project_basename(r)));
        projects.sort();
        projects.dedup();
        Ok(projects)
    }

    /// Like `run_reporting`, with the environment chosen the way `run` chooses it (the real
    /// process environment, scoped to a home inferred from the target folders).
    pub fn run_reporting_inferred(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        emit: &dyn Fn(ImportPayload),
    ) -> Result<ImportSummary, String> {
        let base_env = orrery_adapters::env::SystemEnvironment;
        if let Some(home) = infer_home_dir(targets, &base_env) {
            let scoped = ScopedEnvironment { base: &base_env, home };
            self.run_reporting(targets, agent_filter, &scoped, emit)
        } else {
            self.run_reporting(targets, agent_filter, &base_env, emit)
        }
    }

    /// Only clear notices for the agents the watcher currently knows about.
    fn run_after_change(&self, targets: &[ImportTarget], t3: bool, emit: &dyn Fn(ImportPayload)) {
        let base_env = orrery_adapters::env::SystemEnvironment;
        let wanted = |id: &str| (id == T3_CODE) == t3 && targets.iter().any(|t| t.adapter.id == id);
        let _ = match infer_home_dir(targets, &base_env) {
            Some(home) => self.run_selected(targets, &wanted, &ScopedEnvironment { base: &base_env, home }, emit),
            None => self.run_selected(targets, &wanted, &base_env, emit),
        };
    }

    /// Like `run_with_env`, and also reports a `BatchProgress` for each listed source (sessions
    /// known grows), each imported batch (sessions imported grows) and each source read error.
    /// The `ImportProgress` stream and the returned summary are identical to `run_with_env`.
    pub fn run_observed(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        env: &dyn Environment,
        emit: &dyn Fn(ImportProgress),
        observe: &dyn Fn(BatchProgress),
    ) -> Result<ImportSummary, String> {
        let _priority = self.archive.prioritize_import();
        self.run_observed_seen(targets, agent_filter, env, emit, observe, &mut Vec::new())
    }

    /// `run_observed`, also listing the source key of every batch it imported (`seen`).
    fn run_observed_seen(
        &self,
        targets: &[ImportTarget],
        agent_filter: Option<&str>,
        env: &dyn Environment,
        emit: &dyn Fn(ImportProgress),
        observe: &dyn Fn(BatchProgress),
        seen: &mut Vec<String>,
    ) -> Result<ImportSummary, String> {
        let canonical = CanonicalHomeEnvironment { base: env };
        let env: &dyn Environment = &canonical;
        let targets_to_run: Vec<&ImportTarget> = if let Some(agent_id) = agent_filter {
            targets.iter().filter(|t| t.adapter.id == agent_id).collect()
        } else {
            targets.iter().collect()
        };

        let adapters_total = targets_to_run.len() as u32;

        emit(ImportProgress {
            phase: "started".into(),
            agent_id: String::new(),
            sessions_imported: 0,
            adapters_done: 0,
            adapters_total,
        });

        let mut total_sessions = 0u32;
        let mut total_messages = 0u32;
        let mut adapters_done = 0u32;

        for target in &targets_to_run {
            if self.cancelled() {
                return Err(IMPORT_CANCELLED.to_string());
            }
            // Register adapter catalogue metadata in archive
            let _ = self.archive.register_agent(&catalogue_agent(&target.adapter));
            // The other agents whose sessions came from this one and that are registered.
            let mut named = std::collections::HashSet::new();

            let mut agent_known = 0u32;
            let mut agent_imported = 0u32;
            // A session can occur in several files. None until the first accepted
            // copy, then the message count already included in the run total.
            let mut counted = HashMap::<String, Option<u32>>::new();
            let progress_for = |known: u32, imported: u32, error: Option<String>| BatchProgress {
                agent_id: target.adapter.id.clone(),
                sessions_known: known,
                sessions_imported: imported,
                error,
            };

            let mut visited_codex = std::collections::HashSet::new();
            for data_dir in &target.data_dirs {
                if self.cancelled() {
                    return Err(IMPORT_CANCELLED.to_string());
                }
                if !data_dir.exists() {
                    continue;
                }

                let store = store_identity(&target.adapter, data_dir);
                let canonical_root = PathBuf::from(&store.canonical_root);
                let codex = keeps_rollouts(&target.adapter.id);
                let approved_roots = if codex {
                    // A fork can refer to a prefix in the other directory. Group
                    // only roots already approved for this particular Codex home.
                    if !visited_codex.insert(store.id.clone()) {
                        continue;
                    }
                    target.data_dirs.iter()
                        .filter(|dir| dir.exists() && store_identity(&target.adapter, dir).id == store.id)
                        .map(|dir| dir.canonicalize().unwrap_or_else(|_| dir.clone()))
                        .collect()
                } else {
                    vec![canonical_root.clone()]
                };
                let context = orrery_adapters::engine::SourceContext {
                    store: store.clone(),
                    approved_roots,
                    installation_id: None,
                    generation: 1,
                    revision: 1,
                };

                let first_seen = seen.len();
                let mut incomplete = std::collections::HashSet::new();
                let mut retry = None::<HashMap<String, armillary_model::SourceProvenance>>;
                // Visit the declared sources normally, then once more for files
                // seen earlier in this store that the archive has since noted.
                for (reread, source) in [false, true].into_iter().flat_map(|reread| {
                    target.adapter.history_sources.iter().map(move |source| (reread, source))
                }) {
                    if self.cancelled() {
                        return Err(IMPORT_CANCELLED.to_string());
                    }
                    if reread && retry.is_none() {
                        let mut noted = HashMap::new();
                        for key in &seen[first_seen..] {
                            // A failed read and a refused file keep their request for the next
                            // scan. Do not read the store again for them or report the same
                            // error twice in this one, even if a later file changed the case.
                            if !incomplete.contains(key) && self.archive.needs_reading(key).map_err(|e| e.to_string())? {
                                if let Some(p) = self.archive.source_checkpoint(key).map_err(|e| e.to_string())? {
                                    noted.insert(key.clone(), p);
                                }
                            }
                        }
                        retry = Some(noted);
                    }
                    let source_id = source.id.as_deref().unwrap_or(&source.format);
                    let files: Vec<PathBuf> = retry.iter().flat_map(|noted| noted.values())
                        .filter(|p| p.store.id == store.id && p.source_id == source_id)
                        .map(|p| canonical_root.join(&p.source_path))
                        .filter(|p| codex || source.module.is_some() || p.is_file())
                        .collect();
                    if reread && files.is_empty() {
                        continue;
                    }
                    // What the archive has of a source, so that an adapter need not read it again.
                    let known = |key: &str| {
                        let again = self.archive.needs_reading(key).unwrap_or(true);
                        self.archive.source_checkpoint(key).ok().flatten().filter(|_| !again)
                    };
                    let mut import = |mut batches: Vec<ImportBatch>| -> Result<(), String> {
                        if reread {
                            // A module can yield batches for the whole store. Do not
                            // re-import unrelated sources or retry one indefinitely.
                            let mut wanted = Vec::new();
                            for batch in batches {
                                let key = batch.source.key();
                                if retry.as_mut().expect("retry pass").remove(&key).is_some()
                                    && self.archive.needs_reading(&key).map_err(|e| e.to_string())?
                                {
                                    wanted.push(batch);
                                }
                            }
                            batches = wanted;
                        } else {
                            // What an earlier version read of a file is brought up to date before other files
                            // are compared with it. A rollout that gets a session of its own only now comes first:
                            // its messages can still be in the session of the thread that started it.
                            batches.sort_by_cached_key(|b| {
                                let known = self.archive.source_checkpoint(&b.source.key()).ok().flatten();
                                let has = |s: &NormalizedSession| self.archive.get_session(&s.session.id).ok().flatten().is_some();
                                (
                                    !codex || b.sessions.iter().all(has),
                                    known.is_none_or(|old| old.adapter_version == b.source.adapter_version),
                                )
                            });
                            let before = counted.len();
                            for session in batches.iter().flat_map(|b| &b.sessions) {
                                counted.entry(session.session.id.clone()).or_default();
                            }
                            agent_known += (counted.len() - before) as u32;
                        }
                        observe(progress_for(agent_known, agent_imported, None));
                        let mut skipped = false;

                        for mut batch in batches {
                            if self.cancelled() {
                                return Err(IMPORT_CANCELLED.to_string());
                            }
                            let key = batch.source.key();
                            if batch.read_status != ReadStatus::Complete {
                                incomplete.insert(key.clone());
                            }
                            let prior = self.archive.source_checkpoint(&key).map_err(|e| e.to_string())?;

                            let mut unchanged = false;
                            let mut other_file = false;
                            if let Some(old) = prior {
                                // A newer importer can read the same bytes differently, so its reading replaces the
                                // accepted one as the next revision; as a replay it would be refused.
                                let file_unchanged = batch.source.adapter_version == old.adapter_version
                                    && batch.source.checkpoint.offset == old.checkpoint.offset
                                    && batch.source.checkpoint.records == old.checkpoint.records
                                    && batch.source.checkpoint.digest == old.checkpoint.digest
                                    && batch.source.file_identity == old.file_identity;

                                if file_unchanged {
                                    unchanged = true;
                                    // Idempotent replay: retain the accepted generation and revision
                                    batch.source.generation = old.generation;
                                    batch.source.checkpoint.revision = old.checkpoint.revision;
                                } else {
                                    let shorter = batch.source.checkpoint.offset < old.checkpoint.offset
                                        || batch.source.checkpoint.records < old.checkpoint.records;
                                    // A newer reader can count the same file differently, or go by another file of
                                    // the source. When its reading still has every accepted message and token, that
                                    // does not mean a truncated or replaced file.
                                    let rotated_or_truncated = (batch.source.file_identity != old.file_identity || shorter)
                                        && !(batch.source.adapter_version != old.adapter_version
                                            && self
                                                .archive
                                                .reading_holds_accepted(&key, old.generation, &batch.sessions)
                                                .map_err(|e| e.to_string())?);

                                    // Only for agents that keep all sessions in one database, see `remember_refused`.
                                    other_file = rotated_or_truncated
                                        && source.source_unit.as_deref() == Some("shared_database")
                                        && target.adapter.id != T3_CODE;
                                    if rotated_or_truncated {
                                        batch.source.generation = old.generation + 1;
                                        batch.source.checkpoint.revision = 1;
                                    } else {
                                        // Incremental advance orders attempts within this generation
                                        batch.source.generation = old.generation;
                                        batch.source.checkpoint.revision = old.checkpoint.revision + 1;
                                    }
                                }

                                if target.adapter.id == T3_CODE {
                                    for s in &mut batch.sessions {
                                        let accepted = self
                                            .archive
                                            .session_messages(&s.session.id)
                                            .map_err(|e| e.to_string())?;
                                        keep_cleared_steps(accepted, s);
                                    }
                                }

                                // Align session provenance and message IDs with the batch generation
                                for s in &mut batch.sessions {
                                    s.session.provenance = batch.source.clone();
                                    for m in &mut s.messages {
                                        m.id = armillary_model::normalized_message_id(
                                            &s.session.id,
                                            m.native_id.as_deref(),
                                            &key,
                                            batch.source.generation,
                                            m.seq,
                                        );
                                    }
                                }
                            }

                            if unchanged
                                && batch.sessions.is_empty()
                                && batch.diagnostics.is_empty()
                                && batch.read_status == ReadStatus::Complete
                                && !self.archive.needs_reading(&key).map_err(|e| e.to_string())?
                            {
                                // The adapter saw from the checkpoint that nothing changed and did not read the
                                // source again. The archive has it, and nothing is written.
                                seen.push(key.clone());
                                self.archive.clear_diagnostics(&key).map_err(|e| e.to_string())?;
                                let (sessions, messages) =
                                    self.archive.source_totals(&key).map_err(|e| e.to_string())?;
                                if !reread {
                                    agent_known += sessions;
                                    agent_imported += sessions;
                                    total_sessions += sessions;
                                    total_messages += messages;
                                }
                                skipped = true;
                                continue;
                            }

                            // A program that runs other agents files their sessions under the real agent.
                            for id in batch.sessions.iter().map(|s| &s.session.agent_id) {
                                if *id != target.adapter.id && named.insert(id.clone()) {
                                    if let Some(real) = builtin_adapters().iter().find(|a| a.id == *id) {
                                        self.archive.register_agent(&catalogue_agent(real)).map_err(|e| e.to_string())?;
                                    }
                                }
                            }

                            // The rows for a source describe its latest read only (R-3): a fixed file
                            // loses its skip notice, and a still-too-large one keeps a single notice.
                            seen.push(key.clone());
                            self.archive.clear_diagnostics(&key).map_err(|e| e.to_string())?;
                            let conflict = || -> Result<Option<String>, String> {
                                Ok(self.archive.diagnostics(&key).map_err(|e| e.to_string())?
                                    .into_iter().find(|d| d.code == "conflict").map(|d| d.message))
                            };
                            let outcome = match self.archive.import_batch(&batch) {
                                Ok(outcome) => outcome,
                                // The archive kept what it had and stored the reason. The other sessions of the
                                // agent still come in; only a fault of the archive itself ends the run.
                                Err(ArchiveError::Invalid(reason)) => {
                                    incomplete.insert(key.clone());
                                    let conflict = conflict()?;
                                    if other_file && conflict.is_some() {
                                        self.archive.remember_refused(&batch.source).map_err(|e| e.to_string())?;
                                    }
                                    observe(progress_for(agent_known, agent_imported, conflict.or(Some(reason))));
                                    continue;
                                }
                                Err(e) => return Err(e.to_string()),
                            };

                            // One session of a database can be refused while the others are in.
                            let refused = outcome.reason.as_deref() == Some("conflicting_sequence");
                            if other_file && refused && !outcome.applied {
                                self.archive.remember_refused(&batch.source).map_err(|e| e.to_string())?;
                            }
                            let partly = refused && outcome.refused.len() < batch.sessions.len() && batch.sessions.len() > 1;
                            if !reread && (outcome.applied || partly || outcome.reason.as_deref() == Some("replay")) {
                                for session in batch.sessions.iter().filter(|s| !outcome.refused.contains(&s.session.id)) {
                                    let id = &session.session.id;
                                    let stored = if partly {
                                        Some(self.archive.session_message_count(id).map_err(|e| e.to_string())?)
                                    } else {
                                        None
                                    };
                                    let count = counted.get_mut(id).expect("listed session");
                                    if let Some(previous) = count {
                                        // The archive may have kept either copy or combined them.
                                        total_messages -= *previous;
                                        *previous = self.archive.session_message_count(id).map_err(|e| e.to_string())?;
                                        total_messages += *previous;
                                    } else {
                                        total_sessions += 1;
                                        agent_imported += 1;
                                        let messages = stored.unwrap_or(session.messages.len() as u32);
                                        total_messages += messages;
                                        *count = Some(messages);
                                    }
                                }
                            }
                            // A source the adapter could not read still yields a Failed batch with a
                            // diagnostic; surface it so a corrupt file never looks like a clean import.
                            let read_error = if batch.read_status == ReadStatus::Failed {
                                batch.diagnostics.first().map(|d| d.message.clone())
                            } else if refused {
                                incomplete.insert(key.clone());
                                conflict()?
                            } else {
                                None
                            };
                            observe(progress_for(agent_known, agent_imported, read_error));
                        }
                        if skipped {
                            observe(progress_for(agent_known, agent_imported, None));
                        }
                        Ok(())
                    };
                    // Every file read checks the stop, so a stop mid-source ends the reading too.
                    let mut ended = Ok(());
                    let read = self.reading(|| {
                        // Plain file adapters can re-open only the noted manifest
                        // entries, with the same adapter and approved-root checks.
                        if reread && !codex && source.module.is_none() {
                            return AdapterEngine::read_manifest(&target.adapter, source, &context, env, &files)
                                .map(|batches| { ended = import(batches); });
                        }
                        AdapterEngine::source_batches_in_parts(
                            &target.adapter,
                            source,
                            &context,
                            env,
                            &known,
                            &mut |batches| {
                                if self.cancelled() {
                                    return false;
                                }
                                ended = import(batches);
                                ended.is_ok()
                            },
                        )
                    });
                    if self.cancelled() {
                        return Err(IMPORT_CANCELLED.to_string());
                    }
                    ended?;
                    if let Err(e) = read {
                        let source_id = source.id.clone().unwrap_or_else(|| source.format.clone());
                        // The batch is keyed by (store, source_path), so give the unreadable
                        // source a placeholder path of its own and key the diagnostic with the
                        // same value; otherwise the archive rejects the pair as a mismatch.
                        let provenance = armillary_model::SourceProvenance {
                            store: store.clone(),
                            source_id: source_id.clone(),
                            adapter_id: target.adapter.id.clone(),
                            adapter_version: target.adapter.adapter_version.clone(),
                            source_path: format!("source:{source_id}"),
                            file_identity: "read_error".into(),
                            generation: 1,
                            checkpoint: armillary_model::Checkpoint {
                                revision: 1,
                                offset: 0,
                                records: 0,
                                digest: "0000000000000000000000000000000000000000000000000000000000000000".into(),
                            },
                        };
                        let source_key = provenance.key();
                        seen.push(source_key.clone());
                        // The rows for a source describe its latest read only (R-3).
                        let _ = self.archive.clear_diagnostics(&source_key);
                        let _ = self.archive.import_batch(&ImportBatch {
                            source: provenance,
                            mode: armillary_model::ImportMode::Snapshot,
                            read_status: ReadStatus::Failed,
                            sessions: vec![],
                            diagnostics: vec![ImportDiagnostic {
                                source_key,
                                code: "read_error".into(),
                                message: e.to_string(),
                                retryable: false,
                            }],
                            live_updates: vec![],
                        });
                        observe(progress_for(agent_known, agent_imported, Some(e.to_string())));
                    }
                }
            }

            adapters_done += 1;
            emit(ImportProgress {
                phase: "adapter".into(),
                agent_id: target.adapter.id.clone(),
                sessions_imported: total_sessions,
                adapters_done,
                adapters_total,
            });
        }

        emit(ImportProgress {
            phase: "finished".into(),
            agent_id: String::new(),
            sessions_imported: total_sessions,
            adapters_done,
            adapters_total,
        });

        Ok(ImportSummary {
            adapters: adapters_done,
            sessions: total_sessions,
            messages: total_messages,
        })
    }
}

/// T3 Code files most of its sessions under the agent it ran, and its database changes all the time.
const T3_CODE: &str = "t3-code";

/// Quiet time after which a burst of changes is over.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// T3 Code writes while an agent types. Its threads are imported at most this often, and so that the
/// import takes no more than a small part of the time (`T3_REST` times as long as the last one).
const T3_GAP: Duration = Duration::from_secs(5);
const T3_REST: u32 = 20;

/// What a change asks for: an import of T3 Code, of the other agents, of both or of nothing.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
struct Change {
    t3: bool,
    agents: bool,
}

fn change_of(paths: &[PathBuf], ignored: &[PathBuf], t3_dirs: &[PathBuf]) -> Change {
    if paths.is_empty() {
        return Change { t3: !t3_dirs.is_empty(), agents: true };
    }
    let mut found = Change::default();
    for path in paths.iter().filter(|p| !is_watcher_ignored(p, ignored)) {
        if !t3_dirs.iter().any(|d| path.starts_with(d)) {
            found.agents = true;
            continue;
        }
        // The folder also has logs, caches and attachments, which are not read. The folder itself is
        // named when the system lost count of the changes in it.
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        found.t3 |= name.starts_with("statev2.sqlite") || name == "settings.json" || t3_dirs.contains(path);
    }
    found
}

/// T3 Code can delete the tool steps of a thread that was idle for a while, and shorten what tools gave
/// back before a compaction, to save space. The archive keeps what it has: whatever is gone stays behind
/// the message it followed, also a message that is missing because the database came back from a backup,
/// and a step that says less than before stays as it was. A step is read only when it is done, so today it
/// gets shorter for no other reason. A reader that means to store less of a step has to say so here.
fn keep_cleared_steps(accepted: Vec<Message>, now: &mut NormalizedSession) {
    let is_step = |m: &Message| m.blocks.iter().any(|b| matches!(b, ContentBlock::ToolCall { .. }));
    let size = |m: &Message| serde_json::to_string(&m.blocks).map_or(0, |s| s.len());
    let place: std::collections::HashMap<String, usize> = now
        .messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| Some((m.native_id.clone()?, i)))
        .collect();
    let mut gone: std::collections::BTreeMap<Option<usize>, Vec<Message>> = Default::default();
    let mut behind = None;
    for old in accepted {
        let Some(id) = &old.native_id else { continue };
        match place.get(id) {
            Some(&i) => {
                behind = Some(i);
                let new = &mut now.messages[i];
                if is_step(new) && is_step(&old) && size(new) < size(&old) {
                    new.blocks = old.blocks;
                }
            }
            None => gone.entry(behind).or_default().push(old),
        }
    }
    if gone.is_empty() {
        return;
    }
    let mut all = gone.remove(&None).unwrap_or_default();
    for (i, message) in std::mem::take(&mut now.messages).into_iter().enumerate() {
        all.push(message);
        all.extend(gone.remove(&Some(i)).unwrap_or_default());
    }
    for (i, message) in all.iter_mut().enumerate() {
        message.seq = i as u32 + 1;
    }
    now.session.turns = all.iter().filter(|m| m.role == "user").count() as u32;
    now.messages = all;
}

/// Keeps notify watchers alive for the imported data folders and re-imports
/// an adapter when something under its folders changes. Stops on drop.
pub struct ImportWatcher {
    _stop_tx: crossbeam_channel::Sender<()>,
}

/// Returns the default list of directories and path prefixes ignored by the file watcher.
pub fn default_watcher_ignore_list() -> Vec<PathBuf> {
    let mut ignores = Vec::new();

    // 1. Temporary snapshot folders in system temp directory
    let temp_dir = std::env::temp_dir();
    ignores.push(temp_dir.join("armillary-sqlite"));
    ignores.push(temp_dir.join("orrery-sqlite-snapshot"));

    // 2. App's own data folders across platforms
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let home_path = PathBuf::from(home);
        // macOS
        ignores.push(home_path.join("Library/Application Support/com.armillary.app"));
        ignores.push(home_path.join("Library/Application Support/Armillary"));
        ignores.push(home_path.join("Library/Application Support/orrery"));
        ignores.push(home_path.join("Library/Application Support/orrery-app"));
        // Linux
        ignores.push(home_path.join(".local/share/com.armillary.app"));
        ignores.push(home_path.join(".local/share/armillary"));
        ignores.push(home_path.join(".local/share/orrery"));
        // Windows
        if let Ok(appdata) = std::env::var("APPDATA") {
            let appdata_path = PathBuf::from(appdata);
            ignores.push(appdata_path.join("com.armillary.app"));
            ignores.push(appdata_path.join("Armillary"));
            ignores.push(appdata_path.join("orrery"));
        }
    }

    ignores
}

/// Checks whether a given path should be ignored by the file watcher so an import
/// can never re-trigger itself.
pub fn is_watcher_ignored(path: &Path, ignore_list: &[PathBuf]) -> bool {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let path_str = canonical.to_string_lossy();
    let raw_str = path.to_string_lossy();

    // Check explicit ignore list prefixes
    for ignored in ignore_list {
        let can_ignored = ignored.canonicalize().unwrap_or_else(|_| ignored.clone());
        if canonical.starts_with(&can_ignored) || path.starts_with(ignored) {
            return true;
        }
    }

    // Check for app data folder and database markers
    if path_str.contains("/com.armillary.app/")
        || path_str.contains("\\com.armillary.app\\")
        || raw_str.contains("/com.armillary.app/")
        || raw_str.contains("\\com.armillary.app\\")
        || path_str.ends_with("/com.armillary.app")
        || path_str.ends_with("\\com.armillary.app")
        || raw_str.ends_with("/com.armillary.app")
        || raw_str.ends_with("\\com.armillary.app")
    {
        return true;
    }

    // Check for archive SQLite files and companions
    if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
        if file_name.starts_with("armillary-archive.sqlite3")
            || file_name.starts_with("orrery-archive.sqlite3")
            || file_name.starts_with("snapshot.db")
        {
            return true;
        }
    }

    // Check for temporary SQLite snapshot directories
    if path_str.contains("orrery-sqlite-snapshot-")
        || path_str.contains("armillary-sqlite-")
        || raw_str.contains("orrery-sqlite-snapshot-")
        || raw_str.contains("armillary-sqlite-")
    {
        return true;
    }

    false
}

/// Start watching every data dir in `targets`. Progress events are sent to
/// `progress_tx`; the Tauri layer forwards them to the `import:progress` event.
pub fn spawn_watcher(
    archive: Arc<Archive>,
    targets: Vec<ImportTarget>,
    progress_tx: Sender<ImportPayload>,
) -> Result<ImportWatcher, String> {
    spawn_watcher_with_ignores(archive, targets, progress_tx, Vec::new())
}

/// Start watching with explicit extra ignore paths (such as test sandboxes or custom data dirs).
pub fn spawn_watcher_with_ignores(
    archive: Arc<Archive>,
    targets: Vec<ImportTarget>,
    progress_tx: Sender<ImportPayload>,
    extra_ignores: Vec<PathBuf>,
) -> Result<ImportWatcher, String> {
    watch_targets(archive, targets, progress_tx, extra_ignores, crossbeam_channel::never(), Vec::new)
}

pub(crate) fn watch_targets(
    archive: Arc<Archive>,
    targets: Vec<ImportTarget>,
    progress_tx: Sender<ImportPayload>,
    extra_ignores: Vec<PathBuf>,
    refresh: crossbeam_channel::Receiver<std::time::Instant>,
    discover: impl Fn() -> Vec<ImportTarget> + Send + 'static,
) -> Result<ImportWatcher, String> {
    use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};

    let mut ignore_list = default_watcher_ignore_list();
    ignore_list.extend(extra_ignores);

    let (notify_tx, notify_rx) = crossbeam_channel::unbounded();
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                let _ = notify_tx.send(event);
            }
        },
        Config::default(),
    )
    .map_err(|e| format!("failed to initialize notify watcher: {e}"))?;

    let thread_ignore_list = ignore_list.clone();
    let mut watched = std::collections::HashSet::<PathBuf>::new();
    let mut update = move |targets: &[ImportTarget]| {
        let dirs: std::collections::HashSet<_> = targets.iter()
            .flat_map(|t| &t.data_dirs)
            .filter_map(|dir| dir.canonicalize().ok())
            .filter(|dir| !is_watcher_ignored(dir, &ignore_list))
            .collect();
        for dir in watched.difference(&dirs) {
            let _ = watcher.unwatch(dir);
        }
        watched.retain(|dir| dirs.contains(dir));
        for dir in dirs {
            if !watched.contains(&dir) && watcher.watch(&dir, RecursiveMode::Recursive).is_ok() {
                watched.insert(dir);
            }
        }
        targets.iter().filter(|t| t.adapter.id == T3_CODE)
            .flat_map(|t| &t.data_dirs).map(|d| canonical_or_same(d.clone())).collect::<Vec<_>>()
    };
    let mut t3_dirs = update(&targets);

    let (stop_tx, stop_rx) = crossbeam_channel::bounded(1);
    let watcher_archive = archive.clone();
    let mut watcher_targets = targets;
    let watcher_progress_tx = progress_tx;

    std::thread::spawn(move || {
        // An import that is due, with the epoch of the first change it is for (PRIV-1): a stop after
        // that change cancels it. The other agents wait for silence among their own changes, whatever
        // T3 Code writes in the meantime.
        let mut agents: Option<u64> = None;
        let mut agents_after = std::time::Instant::now();
        let mut t3: Option<u64> = None;
        let mut t3_after = std::time::Instant::now();
        loop {
            let due = [agents.map(|_| agents_after), t3.map(|_| t3_after)].into_iter().flatten().min();
            let timer = due.map_or_else(crossbeam_channel::never, crossbeam_channel::at);
            let (change, epoch) = crossbeam_channel::select! {
                recv(stop_rx) -> _ => break,
                recv(timer) -> _ => (Change::default(), current_epoch()),
                recv(refresh) -> _ => {
                    let epoch = current_epoch();
                    let importer = Importer::with_epoch(watcher_archive.clone(), epoch);
                    if stop_rx.try_recv().is_err_and(|e| e.is_disconnected()) { break; }
                    if importer.cancelled() { continue; }
                    let next = importer.reading(&discover);
                    if stop_rx.try_recv().is_err_and(|e| e.is_disconnected()) { break; }
                    if importer.cancelled() { continue; }
                    let mut change = Change::default();
                    for target in &next {
                        let known = watcher_targets.iter().any(|old| {
                            old.adapter.id == target.adapter.id && old.data_dirs == target.data_dirs
                        });
                        if !known {
                            change.t3 |= target.adapter.id == T3_CODE;
                            change.agents |= target.adapter.id != T3_CODE;
                        }
                    }
                    // Subscribe before importing, so edits during the first read are not lost.
                    t3_dirs = update(&next);
                    watcher_targets = next;
                    (change, epoch)
                },
                recv(notify_rx) -> event => {
                    let Ok(event) = event else { break };
                    let epoch = current_epoch();
                    (change_of(&event.paths, &thread_ignore_list, &t3_dirs), epoch)
                }
            };
            if change != Change::default() {
                let now = std::time::Instant::now();
                if change.agents {
                    agents.get_or_insert(epoch);
                    agents_after = now + DEBOUNCE;
                }
                if change.t3 && t3.is_none() {
                    t3 = Some(epoch);
                    t3_after = t3_after.max(now + DEBOUNCE);
                }
            }
            // Stopped while waiting (consent withdrawn, archive deleted): the watcher was dropped, so
            // its stop channel is closed. No import.
            if !matches!(stop_rx.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)) {
                break;
            }
            let now = std::time::Instant::now();
            let (epoch, only_t3) = if let Some(epoch) = agents.take_if(|_| now >= agents_after) {
                (epoch, false)
            } else if let Some(epoch) = t3.take_if(|_| now >= t3_after) {
                (epoch, true)
            } else {
                continue;
            };
            // Re-import
            let importer = Importer::with_epoch(watcher_archive.clone(), epoch);
            if importer.cancelled() {
                continue;
            }
            importer.run_after_change(&watcher_targets, only_t3, &|p| {
                let _ = watcher_progress_tx.send(p);
            });
            if only_t3 {
                t3_after = std::time::Instant::now() + T3_GAP.max(now.elapsed() * T3_REST);
            }
        }
    });

    Ok(ImportWatcher { _stop_tx: stop_tx })
}

/// The lock behind `cancel_test_guard`. A test can hold it while another thread of the same test, such as its
/// watcher, builds an importer and takes it once more. `std::sync::RwLock` lets a waiting writer go before that
/// second reader, so the two waited for each other. Here only a writer that has the lock keeps a reader out.
#[cfg(test)]
pub(crate) mod cancel_test_lock {
    use std::sync::{Condvar, Mutex, MutexGuard};

    #[derive(PartialEq)]
    enum Held {
        Shared(usize),
        Alone,
    }

    pub(crate) struct Lock {
        held: Mutex<Held>,
        freed: Condvar,
    }

    pub(crate) struct Shared(&'static Lock);
    pub(crate) struct Alone(&'static Lock);

    impl Lock {
        pub(crate) const fn new() -> Self {
            Self { held: Mutex::new(Held::Shared(0)), freed: Condvar::new() }
        }

        fn held(&self) -> MutexGuard<'_, Held> {
            self.held.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub(crate) fn read(&'static self) -> Shared {
            let mut held = self.held();
            loop {
                if let Held::Shared(readers) = &mut *held {
                    *readers += 1;
                    return Shared(self);
                }
                held = self.freed.wait(held).unwrap_or_else(|e| e.into_inner());
            }
        }

        pub(crate) fn write(&'static self) -> Alone {
            let mut held = self.held();
            while *held != Held::Shared(0) {
                held = self.freed.wait(held).unwrap_or_else(|e| e.into_inner());
            }
            *held = Held::Alone;
            Alone(self)
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            if let Held::Shared(readers) = &mut *self.0.held() {
                *readers -= 1;
            }
            self.0.freed.notify_all();
        }
    }

    impl Drop for Alone {
        fn drop(&mut self) {
            *self.0.held() = Held::Shared(0);
            self.0.freed.notify_all();
        }
    }

    #[test]
    fn a_waiting_writer_does_not_keep_a_second_reader_out() {
        static LOCK: Lock = Lock::new();
        let first = LOCK.read();
        let writer = std::thread::spawn(|| drop(LOCK.write()));
        std::thread::sleep(std::time::Duration::from_millis(100)); // the writer waits now
        let (tx, rx) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            drop(LOCK.read());
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the second reader waits behind the writer");
        assert!(!writer.is_finished(), "a writer has the lock together with a reader");
        drop(first);
        writer.join().unwrap();
        second.join().unwrap();
        drop(LOCK.read());
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::path::{Path, PathBuf};

    pub(crate) fn repo_fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
    }

    pub(crate) fn copy_dir_recursive(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let from = entry.path();
            let to = dst.join(entry.file_name());
            if from.is_dir() {
                copy_dir_recursive(&from, &to);
            } else {
                std::fs::copy(&from, &to).unwrap();
            }
        }
    }

    /// Copy the synthetic fixture packs into the temp folder using their real layouts,
    /// so no test ever touches a real agent data directory.
    pub(crate) fn staged_targets(tmp: &Path) -> Vec<ImportTarget> {
        let home = tmp.to_path_buf();
        let mut targets = Vec::new();

        // 1. Claude Code: <home>/.claude/projects/my-web-app/session-001.jsonl
        let claude_dir = home.join(".claude");
        let claude_projects = claude_dir.join("projects");
        copy_dir_recursive(&repo_fixtures().join("claude-code/projects"), &claude_projects);
        let claude_adapter = builtin_adapters()
            .into_iter()
            .find(|a| a.id == "claude-code")
            .expect("built-in adapter claude-code");
        targets.push(ImportTarget {
            adapter: claude_adapter,
            data_dirs: vec![claude_dir],
        });

        // 2. Codex CLI: <home>/.codex/sessions/2026/10/12/rollout-*.jsonl
        let codex_dir = home.join(".codex");
        let codex_sessions = codex_dir.join("sessions");
        copy_dir_recursive(&repo_fixtures().join("codex-cli/sessions"), &codex_sessions);
        let codex_adapter = builtin_adapters()
            .into_iter()
            .find(|a| a.id == "codex-cli")
            .expect("built-in adapter codex-cli");
        targets.push(ImportTarget {
            adapter: codex_adapter,
            data_dirs: vec![codex_dir],
        });

        targets
    }

    pub(crate) fn append_record(path: &Path, line: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(line.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
        f.flush().unwrap();
    }

    pub(crate) fn appended_user_record(text: &str) -> String {
        appended_user_record_with_uuid(text, "u99")
    }

    /// A user record with a caller-chosen uuid. Message ids derive from the uuid, so a test that
    /// appends several records must give each its own uuid: re-using one uuid with different text
    /// is refused as a changed accepted event.
    pub(crate) fn appended_user_record_with_uuid(text: &str, uuid: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{uuid}","sessionId":"claude-sess-alpha-001","timestamp":"2026-10-12T14:11:00.000Z","cwd":"/Users/developer/code/my-web-app","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    /// Stage a history adapter fixture into its real paths under a temporary home.
    pub(crate) fn stage_history_adapter_to_home(home: &Path, adapter_id: &str) -> Vec<PathBuf> {
        let fix = repo_fixtures().join(adapter_id);
        if !fix.is_dir() {
            return Vec::new();
        }
        match adapter_id {
            "claude-code" => {
                let dir = home.join(".claude/projects");
                copy_dir_recursive(&fix.join("projects"), &dir);
                vec![dir]
            }
            "codex-cli" => {
                let dir = home.join(".codex/sessions");
                copy_dir_recursive(&fix.join("sessions"), &dir);
                vec![dir]
            }
            "antigravity-cli" => {
                let dir = home.join(".gemini/antigravity-cli");
                std::fs::create_dir_all(&dir).unwrap();
                let _ = std::fs::copy(fix.join("history.jsonl"), dir.join("history.jsonl"));
                let brain = fix.join("brain");
                if brain.is_dir() {
                    copy_dir_recursive(&brain, &dir.join("brain"));
                }
                vec![dir]
            }
            "amp" => {
                let dir = home.join(".local/share/amp/threads");
                copy_dir_recursive(&fix.join("threads"), &dir);
                vec![dir]
            }
            "crush" => {
                let dir = home.join(".local/share/crush");
                std::fs::create_dir_all(&dir).unwrap();
                let _ = std::fs::copy(fix.join(".crush/crush.db"), dir.join("crush.db"));
                vec![dir]
            }
            "cline" => {
                let dir = home.join(".cline/data/sessions");
                if fix.join("sessions").is_dir() {
                    copy_dir_recursive(&fix.join("sessions"), &dir);
                }
                vec![home.join(".cline/data")]
            }
            "continue" => {
                let dir = home.join(".continue/sessions");
                if fix.join("sessions").is_dir() {
                    copy_dir_recursive(&fix.join("sessions"), &dir);
                }
                vec![dir]
            }
            "cursor-cli" => {
                let dir = home.join(".cursor/chats");
                if fix.join("chats").is_dir() {
                    copy_dir_recursive(&fix.join("chats"), &dir);
                }
                vec![dir]
            }
            "factory-droid" => {
                let dir = home.join(".factory/sessions");
                if fix.join("sessions").is_dir() {
                    copy_dir_recursive(&fix.join("sessions"), &dir);
                }
                vec![dir]
            }
            "gemini-cli" => {
                let dir = home.join(".gemini/tmp");
                if fix.join("tmp").is_dir() {
                    copy_dir_recursive(&fix.join("tmp"), &dir);
                }
                vec![dir]
            }
            "github-copilot-cli" => {
                let dir = home.join(".copilot/session-state");
                if fix.join("session-state").is_dir() {
                    copy_dir_recursive(&fix.join("session-state"), &dir);
                }
                vec![dir]
            }
            "goose" => {
                let dir = home.join(".local/share/goose/sessions");
                std::fs::create_dir_all(&dir).unwrap();
                let _ = std::fs::copy(fix.join("sessions/sessions.sqlite"), dir.join("sessions.db"));
                vec![dir]
            }
            "hermes-agent-cli" => {
                let dir = home.join(".hermes");
                std::fs::create_dir_all(&dir).unwrap();
                let _ = std::fs::copy(fix.join("state.db"), dir.join("state.db"));
                vec![dir]
            }
            "iflow-cli" => {
                let dir = home.join(".iflow/projects");
                if fix.join(".iflow/projects").is_dir() {
                    copy_dir_recursive(&fix.join(".iflow/projects"), &dir);
                }
                vec![dir]
            }
            "kilo-code" => {
                let dir = home.join("Library/Application Support/Code/User/globalStorage/kilocode.kilo-code/tasks");
                if fix.join("tasks").is_dir() {
                    copy_dir_recursive(&fix.join("tasks"), &dir);
                }
                vec![home.join("Library/Application Support/Code/User/globalStorage/kilocode.kilo-code")]
            }
            "kimi-code-cli" => {
                let dir = home.join(".kimi-code/sessions");
                if fix.join("sessions").is_dir() {
                    copy_dir_recursive(&fix.join("sessions"), &dir);
                }
                vec![dir]
            }
            "open-interpreter" => {
                let dir = home.join(".openinterpreter/sessions");
                if fix.join(".openinterpreter/sessions").is_dir() {
                    copy_dir_recursive(&fix.join(".openinterpreter/sessions"), &dir);
                }
                vec![dir]
            }
            "opencode" => {
                let dir = home.join(".local/share/opencode");
                std::fs::create_dir_all(&dir).unwrap();
                let _ = std::fs::copy(fix.join("opencode.db"), dir.join("opencode.db"));
                vec![dir]
            }
            "qoder-cli" => {
                let dir = home.join(".qoder/projects");
                if fix.join("projects").is_dir() {
                    copy_dir_recursive(&fix.join("projects"), &dir);
                }
                vec![dir]
            }
            "qwen-code" => {
                let dir = home.join(".qwen/tmp");
                if fix.join("tmp").is_dir() {
                    copy_dir_recursive(&fix.join("tmp"), &dir);
                }
                vec![dir]
            }
            "roo-code" => {
                let dir = home.join("Library/Application Support/Code/User/globalStorage/rooveterinaryinc.roo-cline/tasks");
                if fix.join("tasks").is_dir() {
                    copy_dir_recursive(&fix.join("tasks"), &dir);
                }
                vec![home.join("Library/Application Support/Code/User/globalStorage/rooveterinaryinc.roo-cline")]
            }
            "aider" => {
                let dir = home.join("etl-sandbox");
                if fix.join("etl-sandbox").is_dir() {
                    copy_dir_recursive(&fix.join("etl-sandbox"), &dir);
                }
                vec![dir]
            }
            "t3-code" => {
                let dir = home.join(".t3/userdata");
                copy_dir_recursive(&fix.join("userdata"), &dir);
                vec![dir]
            }
            _ => {
                let dir = home.join(adapter_id);
                copy_dir_recursive(&fix, &dir);
                vec![dir]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    /// R2-RC-3: a source file over the 64 MiB read limit is reported in plain words (the Field
    /// Guide shows this text), not as a raw reader error.
    #[test]
    fn an_oversized_source_is_reported_as_skipped_too_large() {
        let home = crate::archive_api::testkit::tmp();
        let targets: Vec<ImportTarget> = testutil::staged_targets(home.path())
            .into_iter()
            .filter(|t| t.adapter.id == "claude-code")
            .collect();
        let dir = home.path().join(".claude/projects/my-web-app");
        std::fs::create_dir_all(&dir).unwrap();
        let line = format!("{{\"type\":\"user\",\"pad\":\"{}\"}}\n", "x".repeat(1024 * 1024));
        let mut big = String::with_capacity(66 * line.len());
        for _ in 0..66 {
            big.push_str(&line);
        }
        std::fs::write(dir.join("big.jsonl"), big).unwrap();
        let errors = std::sync::Mutex::new(Vec::new());
        Importer::new(Arc::new(Archive::in_memory().unwrap()))
            .run_reporting_inferred(&targets, None, &|p: ImportPayload| {
                if let Some(e) = p.error {
                    errors.lock().unwrap().push(e);
                }
            })
            .unwrap();
        let errors = errors.into_inner().unwrap();
        assert!(
            errors.iter().any(|e| e.starts_with("Skipped, too large") && e.contains("64 MiB") && e.contains("big.jsonl")),
            "{errors:?}"
        );
    }
    /// P2-2 / V-REG-8 (r2 fix round 1): the skip is also kept in the archive's diagnostics with the
    /// same plain text and file name, so the Field Guide can show it later (the launch import and
    /// the first-run import run while the Field Guide is not open). Covers a module adapter too.
    #[test]
    fn an_oversized_source_is_stored_as_a_plain_limit_diagnostic() {
        let home = crate::archive_api::testkit::tmp();
        let continue_adapter = builtin_adapters().into_iter().find(|a| a.id == "continue").unwrap();
        let data_dirs = testutil::stage_history_adapter_to_home(home.path(), "continue");
        let big = data_dirs[0].join("big-session.json");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(orrery_adapters::boundary::MAX_SOURCE_BYTES + 1024)
            .unwrap();
        let targets = vec![ImportTarget { adapter: continue_adapter, data_dirs }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let errors = std::sync::Mutex::new(Vec::new());
        Importer::new(archive.clone())
            .run_reporting_inferred(&targets, None, &|p: ImportPayload| {
                if let Some(e) = p.error {
                    errors.lock().unwrap().push(e);
                }
            })
            .unwrap();
        let errors = errors.into_inner().unwrap();
        assert!(
            errors.iter().any(|e| e.starts_with("Skipped, too large (over 64 MiB): ") && e.ends_with("big-session.json")),
            "progress: {errors:?}"
        );
        let stored = archive.recent_diagnostics(100).unwrap();
        let limit: Vec<_> = stored.iter().filter(|d| d.code == "limit").collect();
        assert_eq!(limit.len(), 1, "{stored:?}");
        assert!(
            limit[0].message.starts_with("Skipped, too large (over 64 MiB): ") && limit[0].message.ends_with("big-session.json"),
            "{stored:?}"
        );
        assert!(archive.stats().unwrap().sessions > 0, "the normal session still imports");
    }

    use orrery_adapters::env::{MockEnvironment, MockFileSystem, TargetOs};
    use orrery_archive::{SearchFilter, SessionFilter};
    use std::time::{Duration, Instant};

    #[test]
    fn builtin_adapters_parse() {
        let adapters = builtin_adapters();
        let history_adapters: Vec<String> = adapters
            .iter()
            .filter(|a| !a.history_sources.is_empty())
            .map(|a| a.id.clone())
            .collect();
        assert_eq!(history_adapters.len(), 23);
        assert!(history_adapters.contains(&"claude-code".to_string()));
        assert!(history_adapters.contains(&"codex-cli".to_string()));
        assert!(history_adapters.contains(&"t3-code".to_string()));
    }

    #[test]
    fn discover_targets_finds_only_installed_adapters() {
        let env = MockEnvironment::new(TargetOs::Macos, "/fakehome");
        let mut fs = MockFileSystem::new();
        fs.add_dir("/fakehome/.claude/projects");
        fs.add_binary("claude", PathBuf::from("/usr/local/bin/claude"));
        // codex is not installed on this mock machine.

        let targets = discover_targets(&env, &fs);
        assert_eq!(targets.len(), 1, "only claude-code is installed");
        assert_eq!(targets[0].adapter.id, "claude-code");
        assert!(targets[0]
            .data_dirs
            .contains(&PathBuf::from("/fakehome/.claude/projects")));
    }

    #[test]
    fn importer_run_upserts_and_emits_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = staged_targets(tmp.path());
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        let events = Arc::new(std::sync::Mutex::new(Vec::<ImportProgress>::new()));
        let summary = {
            let events = events.clone();
            importer
                .run(&targets, None, &|p| events.lock().unwrap().push(p))
                .unwrap()
        };
        assert_eq!(summary.adapters, 2);
        assert_eq!(summary.sessions, 2);
        assert!(summary.messages > 0);

        let events = events.lock().unwrap();
        assert_eq!(events.first().unwrap().phase, "started");
        assert_eq!(events.last().unwrap().phase, "finished");
        assert_eq!(events.last().unwrap().sessions_imported, 2);
        let adapter_events: Vec<&ImportProgress> =
            events.iter().filter(|p| p.phase == "adapter").collect();
        assert_eq!(adapter_events.len(), 2);

        let page = archive.sessions_query(&SessionFilter::default()).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items[0].agent_id, "claude-code");
        let agents = archive.agents().unwrap();
        assert_eq!(agents.len(), 2, "adapters register themselves in the archive");
    }

    #[test]
    fn agent_filter_runs_one_adapter() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = staged_targets(tmp.path());
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        let summary = importer.run(&targets, Some("codex-cli"), &|_| {}).unwrap();
        assert_eq!(summary.adapters, 1);
        assert_eq!(summary.sessions, 1);
        let page = archive.sessions_query(&SessionFilter::default()).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].agent_id, "codex-cli");
    }

    #[test]
    fn watcher_reimports_changed_fixture() {
        let tmp = tempfile::tempdir().unwrap();
        let targets = staged_targets(tmp.path());
        let archive = Arc::new(Archive::in_memory().unwrap());
        Importer::new(archive.clone())
            .run(&targets, None, &|_| {})
            .unwrap();
        assert!(archive
            .search("flarewatch", &SearchFilter::default())
            .unwrap()
            .is_empty());

        let (tx, rx) = crossbeam_channel::unbounded();
        let watcher = spawn_watcher(archive.clone(), targets.clone(), tx).unwrap();

        let session_file = targets[0]
            .data_dirs
            .first()
            .unwrap()
            .join("projects/my-web-app/session-001.jsonl");
        let _guard = cancel_test_guard();

        // The watcher registers its paths asynchronously, and on a busy machine a single append
        // can land before registration and be missed forever. So append a fresh record (its own
        // uuid, since message ids derive from the uuid), poll briefly, and re-append until one is
        // re-imported. The test keeps checking the same thing; it just no longer depends on a
        // fixed registration delay.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut attempt = 0;
        'retry: loop {
            attempt += 1;
            append_record(
                &session_file,
                &appended_user_record_with_uuid(
                    &format!("marker flarewatch note {attempt}"),
                    &format!("flarewatch-{attempt}"),
                ),
            );
            let poll_until = Instant::now() + Duration::from_secs(2);
            loop {
                let hits = archive
                    .search("flarewatch", &SearchFilter::default())
                    .unwrap();
                if !hits.is_empty() {
                    break 'retry;
                }
                let now = Instant::now();
                if now >= deadline {
                    panic!("watcher did not re-import the changed fixture within 30s");
                }
                if now >= poll_until {
                    break; // this append was missed; re-append with a fresh record
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // The record is in the archive a moment before the watcher reports that it is done.
        let run_finished = |p: &ImportPayload| p.agent_id.is_empty() && p.phase == "finished";
        let mut progress: Vec<ImportPayload> = Vec::new();
        while !progress.iter().any(run_finished) && Instant::now() < deadline {
            progress.extend(rx.recv_timeout(Duration::from_millis(100)));
        }
        drop(_guard);
        drop(watcher);

        // Re-import stayed incremental: still two sessions in the archive.
        let page = archive.sessions_query(&SessionFilter::default()).unwrap();
        assert_eq!(page.total, 2);

        // And the watcher reported progress on its stream.
        assert!(
            progress.iter().any(run_finished),
            "watcher emitted a run-level finished import:progress event"
        );
        assert!(
            progress.iter().any(|p| p.agent_id == "claude-code" && p.phase == "finished"),
            "watcher emitted the changed agent's finished event"
        );
    }

    // ---- run_reporting: the import:progress payload stream ----

    fn scoped_env(home: &Path) -> MockEnvironment {
        MockEnvironment::new(TargetOs::current(), home.to_str().unwrap())
    }

    fn collect_reporting(
        importer: &Importer,
        targets: &[ImportTarget],
        filter: Option<&str>,
        env: &dyn Environment,
    ) -> (Result<ImportSummary, String>, Vec<ImportPayload>) {
        let events = std::sync::Mutex::new(Vec::<ImportPayload>::new());
        let result = importer.run_reporting(targets, filter, env, &|p| events.lock().unwrap().push(p));
        (result, events.into_inner().unwrap())
    }

    #[test]
    fn import_payload_has_the_firstrun_json_shape() {
        let p = ImportPayload {
            agent_id: "claude-code".into(),
            phase: "progress".into(),
            sessions_imported: 1,
            sessions_known: 2,
            error: None,
            projects: vec!["my-web-app".into()],
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({
                "agentId": "claude-code",
                "phase": "progress",
                "sessionsImported": 1,
                "sessionsKnown": 2,
                "error": null,
                "projects": ["my-web-app"]
            })
        );
        let back: ImportPayload = serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn progress_throttle_matches_the_first_run() {
        // Errors and a changed known count are always due.
        assert!(progress_due(true, 5, 0, (5, 0)));
        assert!(progress_due(false, 5, 0, (0, 0)));
        // Same known count, nothing new imported: not due.
        assert!(!progress_due(false, 5, 0, (5, 0)));
        // Everything imported is due once.
        assert!(progress_due(false, 5, 5, (5, 0)));
        assert!(!progress_due(false, 5, 5, (5, 5)));
        // Large histories report about every 1/40th.
        assert!(!progress_due(false, 400, 9, (400, 0)));
        assert!(progress_due(false, 400, 10, (400, 0)));
    }

    #[test]
    fn run_reporting_counts_one_session_and_its_messages_once_across_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let project = home.join(".claude/projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let targets = [ImportTarget {
            adapter: orrery_adapters::get_builtin_adapter("claude-code").unwrap(),
            data_dirs: vec![home.join(".claude")],
        }];
        let first = appended_user_record_with_uuid("first", "one");
        let reply = appended_user_record_with_uuid("later", "two");
        let both = format!("{first}\n{reply}\n");
        for (a, b) in [(&first, &both), (&both, &first)] {
            std::fs::write(project.join("a.jsonl"), a).unwrap();
            std::fs::write(project.join("b.jsonl"), b).unwrap();
            let archive = Arc::new(Archive::in_memory().unwrap());
            let importer = Importer::new(archive.clone());
            for _ in 0..2 {
                let (result, events) = collect_reporting(&importer, &targets, None, &scoped_env(&home));
                let summary = result.unwrap();
                let stats = archive.stats().unwrap();
                assert_eq!((stats.sessions, stats.messages), (1, 2));
                assert_eq!((summary.sessions, summary.messages), (1, 2));
                assert!(events.iter().all(|p| p.sessions_known <= 1 && p.sessions_imported <= p.sessions_known));
                for event in events.iter().filter(|p| p.phase == "finished") {
                    assert_eq!((event.sessions_known, event.sessions_imported), (1, 1));
                }
            }
        }
    }

    #[test]
    fn run_reporting_streams_run_and_agent_events() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let targets = staged_targets(&home);
        let env = scoped_env(&home);
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        let (result, events) = collect_reporting(&importer, &targets, None, &env);
        let summary = result.expect("reporting run");
        assert_eq!((summary.adapters, summary.sessions), (2, 2));

        // Run-level brackets: empty agent id, started first, finished last with run totals.
        let first = events.first().unwrap();
        assert_eq!((first.agent_id.as_str(), first.phase.as_str()), ("", "started"));
        assert_eq!((first.sessions_imported, first.sessions_known), (0, 0));
        assert!(first.error.is_none() && first.projects.is_empty());
        let last = events.last().unwrap();
        assert_eq!((last.agent_id.as_str(), last.phase.as_str()), ("", "finished"));
        assert_eq!((last.sessions_imported, last.sessions_known), (2, 2));
        assert_eq!(events.iter().filter(|e| e.agent_id.is_empty()).count(), 2, "only two run-level events");

        // Per agent: started, progress*, finished; counts monotonic, known >= imported.
        for id in ["claude-code", "codex-cli"] {
            let seq: Vec<&ImportPayload> = events.iter().filter(|e| e.agent_id == id).collect();
            assert!(seq.len() >= 3, "{id}: started, progress, finished");
            assert_eq!(seq.first().unwrap().phase, "started");
            assert_eq!(
                (seq[0].sessions_imported, seq[0].sessions_known, seq[0].error.clone(), seq[0].projects.clone()),
                (0, 0, None, Vec::new())
            );
            let fin = seq.last().unwrap();
            assert_eq!(fin.phase, "finished");
            assert_eq!((fin.sessions_imported, fin.sessions_known), (1, 1));
            assert!(fin.error.is_none());
            assert!(seq[1..seq.len() - 1].iter().all(|e| e.phase == "progress"), "{id}: only progress between");
            assert!(seq[1..seq.len() - 1].len() >= 1, "{id}: at least one progress event");
            let mut prev = (0, 0);
            for e in &seq {
                assert!(e.sessions_known >= e.sessions_imported, "{id}: {e:?}");
                assert!(e.sessions_imported >= prev.0 && e.sessions_known >= prev.1, "{id} monotonic: {e:?}");
                prev = (e.sessions_imported, e.sessions_known);
            }
        }

        // Agents run one after the other: every claude-code event precedes every codex-cli event.
        let last_claude = events.iter().rposition(|e| e.agent_id == "claude-code").unwrap();
        let first_codex = events.iter().position(|e| e.agent_id == "codex-cli").unwrap();
        assert!(last_claude < first_codex);

        // "finished" lists sorted distinct project basenames taken from the archive.
        let finished = |id: &str| events.iter().find(|e| e.agent_id == id && e.phase == "finished").unwrap();
        let claude_projects = &finished("claude-code").projects;
        assert!(claude_projects.contains(&"my-web-app".to_string()), "{claude_projects:?}");
        for id in ["claude-code", "codex-cli"] {
            let projects = &finished(id).projects;
            let mut sorted = projects.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(projects, &sorted, "{id}: sorted and distinct");
            assert!(projects.iter().all(|p| !p.contains('/') && !p.is_empty()), "{id}: basenames only");
        }
    }

    #[test]
    fn run_reporting_honours_the_agent_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let targets = staged_targets(&home);
        let env = scoped_env(&home);
        let importer = Importer::new(Arc::new(Archive::in_memory().unwrap()));

        let (result, events) = collect_reporting(&importer, &targets, Some("codex-cli"), &env);
        assert_eq!(result.unwrap().sessions, 1);
        assert!(events.iter().all(|e| e.agent_id.is_empty() || e.agent_id == "codex-cli"));
        assert!(events.iter().any(|e| e.agent_id == "codex-cli" && e.phase == "finished"));
        let last = events.last().unwrap();
        assert_eq!((last.agent_id.as_str(), last.phase.as_str(), last.sessions_imported), ("", "finished", 1));
    }

    #[test]
    fn run_reporting_with_no_targets_still_brackets_the_run() {
        let importer = Importer::new(Arc::new(Archive::in_memory().unwrap()));
        let env = scoped_env(Path::new("/nonexistent-home"));
        let (result, events) = collect_reporting(&importer, &[], None, &env);
        assert_eq!(result.unwrap().sessions, 0);
        let shape: Vec<(&str, &str)> = events.iter().map(|e| (e.agent_id.as_str(), e.phase.as_str())).collect();
        assert_eq!(shape, vec![("", "started"), ("", "finished")]);
    }

    // ---- read errors keep their own diagnostic ----

    /// Makes a folder unreadable and restores it on drop so the temp dir can be removed.
    #[cfg(unix)]
    struct Locked(PathBuf);
    #[cfg(unix)]
    impl Locked {
        fn new(path: PathBuf) -> Self {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            Locked(path)
        }
    }
    #[cfg(unix)]
    impl Drop for Locked {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_source_keeps_its_read_error_diagnostic() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let targets: Vec<ImportTarget> = staged_targets(&home)
            .into_iter()
            .filter(|t| t.adapter.id == "claude-code")
            .collect();
        // A folder the walk cannot list makes AdapterEngine::source_batches return Err.
        let _locked = Locked::new(home.join(".claude/locked"));
        let env = scoped_env(&home);
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        importer
            .run_with_env(&targets, None, &env, &|_| {})
            .expect("a read error is not a failed run");

        let all = archive.recent_diagnostics(100).unwrap();
        assert!(
            all.iter().all(|d| d.code != "rejected"),
            "the archive must not reject the read-error batch: {all:?}"
        );
        let read_error = all
            .iter()
            .find(|d| d.code == "read_error")
            .unwrap_or_else(|| panic!("a read_error diagnostic is stored: {all:?}"));
        assert!(read_error.message.contains("Permission denied"), "{}", read_error.message);
        assert!(!read_error.retryable);

        // Looked up by its own key (what import_diagnostics(key) does), the real error comes back.
        let by_key = archive.diagnostics(&read_error.source_key).unwrap();
        assert!(
            by_key.iter().any(|d| d.code == "read_error" && d.message == read_error.message),
            "{by_key:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_source_is_reported_on_the_event_stream() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let targets: Vec<ImportTarget> = staged_targets(&home)
            .into_iter()
            .filter(|t| t.adapter.id == "claude-code")
            .collect();
        let _locked = Locked::new(home.join(".claude/locked"));
        let importer = Importer::new(Arc::new(Archive::in_memory().unwrap()));

        let (result, events) = collect_reporting(&importer, &targets, None, &scoped_env(&home));
        result.expect("a read error is not a failed run");
        // The agent finishes with its first read error, and the run still ends.
        let fin = events.iter().find(|e| e.agent_id == "claude-code" && e.phase == "finished").unwrap();
        assert!(fin.error.as_deref().is_some_and(|e| e.contains("Permission denied")), "{fin:?}");
        let last = events.last().unwrap();
        assert_eq!((last.agent_id.as_str(), last.phase.as_str()), ("", "finished"));
    }
    // ---- home folder redaction in import:progress error text ----

    fn homes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn redact_home_replaces_the_home_prefix_with_a_tilde() {
        let h = homes(&["/Users/ann"]);
        assert_eq!(
            redact_home("cannot read /Users/ann/.claude/projects: Permission denied (os error 13)", &h),
            "cannot read ~/.claude/projects: Permission denied (os error 13)"
        );
        assert_eq!(redact_home("home is /Users/ann", &h), "home is ~");
        assert_eq!(redact_home("quoted '/Users/ann/x' and \"/Users/ann/y\"", &h), "quoted '~/x' and \"~/y\"");
        assert_eq!(redact_home("/Users/ann/a: no such file", &h), "~/a: no such file");
    }

    #[test]
    fn redact_home_replaces_every_occurrence() {
        let h = homes(&["/Users/ann"]);
        assert_eq!(
            redact_home("/Users/ann/a then /Users/ann/b and /Users/ann", &h),
            "~/a then ~/b and ~"
        );
    }

    #[test]
    fn redact_home_respects_path_component_boundaries() {
        let h = homes(&["/Users/ann"]);
        assert_eq!(redact_home("/Users/annabel/x", &h), "/Users/annabel/x", "a longer name is another folder");
        assert_eq!(redact_home("/Users/ann.bak/x", &h), "/Users/ann.bak/x");
        assert_eq!(redact_home("/mnt/Users/ann/x", &h), "/mnt/Users/ann/x", "only a leading home prefix");
        assert_eq!(redact_home("x/Users/ann/y", &h), "x/Users/ann/y");
        assert_eq!(redact_home("see /Users/ann.", &h), "see ~.", "a sentence-ending dot is not part of the name");
    }

    #[test]
    fn redact_home_handles_both_the_raw_and_the_canonical_form() {
        let h = homes(&["/var/folders/xx/T/home", "/private/var/folders/xx/T/home"]);
        assert_eq!(
            redact_home("a /var/folders/xx/T/home/p and /private/var/folders/xx/T/home/q", &h),
            "a ~/p and ~/q"
        );
        // Order does not matter and a trailing slash on the home is tolerated.
        let rev = homes(&["/private/var/folders/xx/T/home/", "/var/folders/xx/T/home"]);
        assert_eq!(redact_home("/private/var/folders/xx/T/home/q", &rev), "~/q");
    }

    #[test]
    fn redact_home_never_acts_on_empty_or_root_homes() {
        assert_eq!(redact_home("/etc/passwd /x", &homes(&["", "/", "//"])), "/etc/passwd /x");
        assert_eq!(redact_home("anything", &[]), "anything");
        assert_eq!(redact_home("", &homes(&["/Users/ann"])), "");
    }

    #[cfg(unix)]
    #[test]
    fn progress_events_never_carry_the_home_folder_but_diagnostics_keep_it() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let home_text = home.to_string_lossy().to_string();
        let targets: Vec<ImportTarget> = staged_targets(&home)
            .into_iter()
            .filter(|t| t.adapter.id == "claude-code")
            .collect();
        let _locked = Locked::new(home.join(".claude/locked"));
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());

        let (result, events) = collect_reporting(&importer, &targets, None, &scoped_env(&home));
        result.expect("a read error is not a failed run");

        let errors: Vec<&str> = events.iter().filter_map(|e| e.error.as_deref()).collect();
        assert!(!errors.is_empty(), "the read error is reported: {events:?}");
        for e in &errors {
            assert!(!e.contains(&home_text), "the home folder leaked into an event: {e}");
        }
        assert!(
            errors.iter().any(|e| e.contains("~/") && e.contains("Permission denied")),
            "the home prefix is shown as ~ and the cause is kept: {errors:?}"
        );

        let stored = archive.recent_diagnostics(100).unwrap();
        let read_error = stored.iter().find(|d| d.code == "read_error").expect("stored diagnostic");
        assert!(
            read_error.message.contains(&home_text),
            "the archive keeps the full text: {}",
            read_error.message
        );
    }

    /// sol-loop S7: Cline rewrites its JSON files whole, so a reply that comes back shorter makes a
    /// file smaller. That is a new revision of the same session, not a truncation that would start a
    /// new generation and collide with the messages already accepted (`conflicting_sequence`).
    #[test]
    fn a_cline_reply_rewritten_shorter_reimports_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let cli = home.join(".cline/data");
        let ext = home.join(match TargetOs::current() {
            TargetOs::Macos => "Library/Application Support/Code/User/globalStorage/saoudrizwan.claude-dev",
            _ => ".config/Code/User/globalStorage/saoudrizwan.claude-dev",
        });
        let session = cli.join("sessions/s1");
        let task = ext.join("tasks/t1");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(session.join("s1.json"), r#"{"session_id":"s1","prompt":"Hi"}"#).unwrap();
        let write_reply = |reply: &str| {
            let cli_messages = format!(
                r#"{{"messages":[{{"role":"user","content":"Hi"}},{{"role":"assistant","content":"{reply}"}}]}}"#
            );
            std::fs::write(session.join("s1.messages.json"), cli_messages).unwrap();
            // A task folder without task_metadata.json: its message files are the only inputs.
            let api = format!(
                r#"[{{"role":"user","content":"Hi","ts":1791816000000}},{{"role":"assistant","content":"{reply}","ts":1791816001000}}]"#
            );
            std::fs::write(task.join("api_conversation_history.json"), api).unwrap();
        };
        let adapter = builtin_adapters().into_iter().find(|a| a.id == "cline").unwrap();
        let targets = vec![ImportTarget { adapter, data_dirs: vec![cli, ext] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        let env = scoped_env(&home);

        write_reply("a long first answer about quillfern and more words after it");
        let first = importer.run_with_env(&targets, None, &env, &|_| {}).unwrap();
        assert_eq!(first.sessions, 2);
        write_reply("zephyrwick");
        importer.run_with_env(&targets, None, &env, &|_| {}).unwrap();

        let codes: Vec<String> = archive.recent_diagnostics(100).unwrap().into_iter().map(|d| d.code).collect();
        assert!(codes.is_empty(), "{codes:?}");
        assert_eq!(archive.search("zephyrwick", &SearchFilter::default()).unwrap().len(), 2);
        assert!(archive.search("quillfern", &SearchFilter::default()).unwrap().is_empty());
    }

    /// An archive written by an older version of an importer: the files have not changed, but they are
    /// read differently now. The new reading replaces the old one instead of stopping the import.
    #[test]
    fn an_unchanged_file_is_read_again_after_its_importer_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let project = home.join(".claude/projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let line = |uuid: &str| {
            format!(
                r#"{{"type":"assistant","uuid":"{uuid}","sessionId":"s1","timestamp":"2026-10-12T14:10:00.000Z","cwd":"/work","message":{{"id":"msg_1","role":"assistant","model":"m","content":[{{"type":"text","text":"{uuid}"}}],"usage":{{"input_tokens":100,"output_tokens":10}}}}}}"#
            )
        };
        std::fs::write(project.join("s1.jsonl"), format!("{}\n{}\n", line("a1"), line("a2"))).unwrap();

        let now = builtin_adapters().into_iter().find(|a| a.id == "claude-code").unwrap();
        // What 1.1.0 did: one count per line.
        let mut before = now.clone();
        before.adapter_version = "1.1.0".into();
        for source in &mut before.history_sources {
            let records = source.mapping.as_mut().and_then(|m| m.records.as_mut()).unwrap();
            records.usage.as_mut().unwrap().event_id_pointer = None;
        }
        let targets = |adapter: &AdapterDef| vec![ImportTarget { adapter: adapter.clone(), data_dirs: vec![home.join(".claude")] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        let env = scoped_env(&home);
        let output = || {
            let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
            assert_eq!(sessions.len(), 1);
            sessions[0].usage.output_tokens
        };

        importer.run_with_env(&targets(&before), None, &env, &|_| {}).unwrap();
        assert_eq!(output(), Some(20));
        importer.run_with_env(&targets(&now), None, &env, &|_| {}).unwrap();
        assert_eq!(output(), Some(10));
        // And once it is up to date, an unchanged file is only a replay again.
        importer.run_with_env(&targets(&now), None, &env, &|_| {}).unwrap();
        assert_eq!(output(), Some(10));
        assert_eq!(archive.stats().unwrap().messages, 2);
    }

    /// The data of a picture, as Armillary 0.1.4 stored it from a tool result. It is left out now.
    const PICTURE: &str = "PICTUREDATACANARY";
    /// History files with a picture in a tool result, and an archive that 0.1.4 made of them.
    struct Pictures {
        agent: &'static str,
        version_then: &'static str,
        targets: [ImportTarget; 1],
        projects: PathBuf,
        env: MockEnvironment,
        archive: Arc<Archive>,
        _tmp: tempfile::TempDir,
    }
    impl Pictures {
        /// One for each agent whose tool results have this format.
        fn of_each_agent() -> impl Iterator<Item = Self> {
            let agents = [
                ("claude-code", ".claude/projects", "1.3.0"),
                ("factory-droid", ".factory/sessions", "0.1.0-unverified"),
                ("iflow-cli", ".iflow/projects", "0.2.0-unverified"),
                ("qoder-cli", ".qoder/projects", "0.2.0-unverified"),
            ];
            agents.into_iter().map(|(agent, folder, version_then)| {
                let tmp = tempfile::tempdir().unwrap();
                let home = tmp.path().canonicalize().unwrap();
                let projects = home.join(folder);
                std::fs::create_dir_all(projects.join("app")).unwrap();
                let adapter = builtin_adapters().into_iter().find(|a| a.id == agent).unwrap();
                let archive = Arc::new(Archive::in_memory().unwrap());
                archive.register_agent(&catalogue_agent(&adapter)).unwrap();
                let targets = [ImportTarget { adapter, data_dirs: vec![projects.parent().unwrap().to_path_buf()] }];
                Self { agent, version_then, targets, projects, env: scoped_env(&home), archive, _tmp: tmp }
            })
        }
        fn file(&self, session: &str) -> PathBuf {
            self.projects.join("app").join(format!("{session}.jsonl"))
        }
        fn line(&self, session: &str, n: u32, role: &str, content: serde_json::Value) -> String {
            let kind = if self.agent == "factory-droid" { "message" } else { role };
            let id = format!("{session}-{n}");
            serde_json::json!({"type": kind, "id": id, "uuid": id, "sessionId": session, "cwd": "/work",
                "timestamp": format!("2026-10-12T14:1{n}:00.000Z"), "message": {"role": role, "content": content}})
            .to_string()
        }
        fn later(&self, session: &str, n: u32) -> String {
            self.line(session, n, "user", serde_json::json!(format!("later{n} {session}")))
        }
        /// Three messages, the last one with the picture.
        fn write(&self, session: &str) {
            let start = serde_json::json!({"type": "session_start", "id": session, "cwd": "/work"}).to_string();
            let messages = [
                self.line(session, 1, "user", serde_json::json!("look at the page")),
                self.line(session, 2, "assistant", serde_json::json!([
                    {"type": "tool_use", "id": "c1", "name": "Screenshot", "input": {}}])),
                self.line(session, 3, "user", serde_json::json!([{"type": "tool_result", "tool_use_id": "c1", "content": [
                    {"type": "text", "text": "taken"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PICTURE}}]}])),
            ];
            let start = (self.agent == "factory-droid").then_some(start);
            let lines: Vec<String> = start.into_iter().chain(messages).collect();
            std::fs::write(self.file(session), lines.join("\n") + "\n").unwrap();
        }
        /// A new file with the same content, and `more` behind it, takes the place of the old one.
        fn replace(&self, session: &str, more: &str) {
            let copy = self.projects.join("app/copy");
            std::fs::write(&copy, std::fs::read_to_string(self.file(session)).unwrap() + more).unwrap();
            std::fs::rename(&copy, self.file(session)).unwrap();
        }
        /// What 0.1.4 stores of these sessions. It counts the files that took each other's place in `generation`.
        fn import_with_0_1_4(&self, sessions: &[&str], generation: u64) {
            use armillary_model::ContentBlock;
            let mut before = self.targets[0].adapter.clone();
            before.adapter_version = self.version_then.into();
            let data = &self.targets[0].data_dirs[0];
            let context = orrery_adapters::engine::SourceContext {
                store: store_identity(&before, data),
                approved_roots: vec![data.clone()],
                installation_id: None,
                generation,
                revision: 1,
            };
            let mut stored = 0;
            for source in &before.history_sources {
                for mut batch in AdapterEngine::source_batches(&before, source, &context, &self.env).unwrap() {
                    if !batch.sessions.iter().any(|s| sessions.contains(&s.session.native_id.as_deref().unwrap())) {
                        continue;
                    }
                    for block in batch.sessions.iter_mut().flat_map(|s| &mut s.messages).flat_map(|m| &mut m.blocks) {
                        if let ContentBlock::ToolResult { output, .. } = block {
                            assert!(!output.to_string().contains(PICTURE), "{} stores the picture", self.agent);
                            output[1]["source"]["data"] = PICTURE.into();
                        }
                    }
                    assert!(self.archive.import_batch(&batch).unwrap().applied);
                    stored += 1;
                }
            }
            assert_eq!(stored, sessions.len());
            assert_eq!(self.with_data(), self.messages().len(), "control: {}", self.agent);
        }
        fn messages(&self) -> std::collections::BTreeMap<String, Vec<armillary_model::Message>> {
            let sessions = self.archive.sessions_query(&SessionFilter::default()).unwrap().items;
            sessions.into_iter().map(|s| (s.native_id.unwrap(), self.archive.session_messages(&s.id).unwrap())).collect()
        }
        /// How many messages have the data of the picture. The search has it in the same ones.
        fn with_data(&self) -> usize {
            let messages = self.messages().into_values().flatten();
            let stored = messages.filter(|m| serde_json::to_string(m).unwrap().contains(PICTURE)).count();
            assert_eq!(self.archive.search(PICTURE, &SearchFilter::default()).unwrap().len(), stored, "{}", self.agent);
            stored
        }
        /// Imports with this version. Nothing is refused, no picture data is left, and the sessions have these
        /// numbers of messages. Each line that came later is found once.
        fn import(&self, step: &str, expected: &[(&str, usize)]) {
            let agent = self.agent;
            Importer::new(self.archive.clone()).run_with_env(&self.targets, None, &self.env, &|_| {}).unwrap();
            let told = self.archive.recent_diagnostics(100).unwrap();
            assert!(told.is_empty(), "{agent}, {step}: {told:?}");
            assert_eq!(self.with_data(), 0, "{agent}, {step}");
            let counts: Vec<_> = self.messages().into_iter().map(|(id, m)| (id, m.len())).collect();
            let wanted: Vec<_> = expected.iter().map(|(id, n)| (id.to_string(), *n)).collect();
            assert_eq!(counts, wanted, "{agent}, {step}");
            for (session, count) in expected {
                for n in 4..=*count {
                    let hits = self.archive.search(&format!("\"later{n} {session}\""), &SearchFilter::default()).unwrap();
                    assert_eq!(hits.len(), 1, "{agent}, {step}: {session} {n}");
                }
            }
        }
    }

    /// The files have not changed since, so only the reader's new version says that they have to be read again.
    /// Without it the archive takes the new reading for a conflict, and refuses a replaced file for good.
    #[test]
    fn a_session_with_a_picture_in_a_tool_result_goes_on_after_an_update() {
        for p in Pictures::of_each_agent() {
            let sessions = ["same", "grown", "replaced", "waited"];
            sessions.into_iter().for_each(|session| p.write(session));
            p.import_with_0_1_4(&sessions, 1);
            append_record(&p.file("waited"), &p.later("waited", 4));
            p.import("the first import after the update", &[("grown", 3), ("replaced", 3), ("same", 3), ("waited", 4)]);
            append_record(&p.file("grown"), &p.later("grown", 4));
            p.replace("replaced", &(p.later("replaced", 4) + "\n"));
            for step in ["new messages", "nothing new"] {
                p.import(step, &[("grown", 4), ("replaced", 4), ("same", 3), ("waited", 4)]);
            }
        }
    }

    /// The equal messages of a replaced file stay as the first file gave them, so they are not read as part of the
    /// file that is there now.
    #[test]
    fn a_picture_from_a_file_that_was_replaced_before_the_update_does_not_stop_the_session() {
        for p in Pictures::of_each_agent() {
            let sessions = ["grown", "once", "twice"];
            sessions.into_iter().for_each(|session| p.write(session));
            p.import_with_0_1_4(&sessions, 1);
            sessions.into_iter().for_each(|session| p.replace(session, ""));
            p.import_with_0_1_4(&sessions, 2);
            append_record(&p.file("grown"), &p.later("grown", 4));
            p.replace("twice", &(p.later("twice", 4) + "\n"));
            p.import("the first import after the update", &[("grown", 4), ("once", 3), ("twice", 4)]);
            append_record(&p.file("grown"), &p.later("grown", 5));
            append_record(&p.file("once"), &p.later("once", 4));
            p.replace("twice", &(p.later("twice", 5) + "\n"));
            for step in ["new messages", "nothing new"] {
                p.import(step, &[("grown", 5), ("once", 4), ("twice", 5)]);
            }
        }
    }

    /// The new version has not read the file before it was replaced.
    #[test]
    fn a_picture_in_a_file_that_is_replaced_during_the_update_does_not_stop_the_session() {
        for p in Pictures::of_each_agent() {
            p.write("more");
            p.write("same");
            p.import_with_0_1_4(&["more", "same"], 1);
            p.replace("more", &(p.later("more", 4) + "\n"));
            p.replace("same", "");
            for step in ["the first import after the update", "nothing new"] {
                p.import(step, &[("more", 4), ("same", 3)]);
            }
        }
    }

    /// The messages belong to the path that the old version read.
    #[test]
    fn a_picture_in_a_file_that_was_moved_does_not_stop_the_session() {
        for p in Pictures::of_each_agent() {
            let sessions = ["copied", "grown", "same"];
            sessions.into_iter().for_each(|session| p.write(session));
            p.import_with_0_1_4(&sessions, 1);
            std::fs::rename(p.projects.join("app"), p.projects.join("renamed")).unwrap();
            std::fs::create_dir(p.projects.join("app")).unwrap();
            let renamed = |session: &str| p.projects.join("renamed").join(format!("{session}.jsonl"));
            std::fs::copy(renamed("copied"), p.file("copied")).unwrap();
            append_record(&renamed("grown"), &p.later("grown", 4));
            p.import("the first import after the update", &[("copied", 3), ("grown", 4), ("same", 3)]);
            append_record(&renamed("grown"), &p.later("grown", 5));
            append_record(&renamed("same"), &p.later("same", 4));
            append_record(&renamed("copied"), &p.later("copied", 4));
            for step in ["new messages", "nothing new"] {
                p.import(step, &[("copied", 4), ("grown", 5), ("same", 4)]);
            }
        }
    }

    /// The end of the file is gone, and the message with the picture is still in it.
    #[test]
    fn a_picture_in_a_file_that_was_shortened_does_not_stop_the_session() {
        for p in Pictures::of_each_agent() {
            p.write("short");
            let start = std::fs::read(p.file("short")).unwrap();
            for n in [4, 5] {
                append_record(&p.file("short"), &p.later("short", n));
            }
            p.import_with_0_1_4(&["short"], 1);
            std::fs::write(p.file("short"), start).unwrap();
            for step in ["the first import after the update", "nothing new"] {
                p.import(step, &[("short", 5)]);
            }
            for n in [4, 5, 6] {
                append_record(&p.file("short"), &p.later("short", n));
            }
            p.import("new messages", &[("short", 6)]);
        }
    }

    /// Armillary 0.1.2 left the tool results out of these tasks (reader 1.0.0). The files have not changed
    /// since, so only the reader's new version says that they have to be read again.
    #[test]
    fn a_task_of_the_cline_family_gets_its_tool_results_after_an_update() {
        for (agent, extension) in [
            ("cline", "saoudrizwan.claude-dev"),
            ("roo-code", "rooveterinaryinc.roo-cline"),
            ("kilo-code", "kilocode.kilo-code"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().canonicalize().unwrap();
            let storage = match TargetOs::current() {
                TargetOs::Macos => "Library/Application Support/Code/User/globalStorage",
                _ => ".config/Code/User/globalStorage",
            };
            let data = home.join(storage).join(extension);
            // The answer comes with other text in the first task, and in a message of its own in the second one.
            for (name, answer) in [
                ("t1", r#"{"type":"tool_result","tool_use_id":"c1","content":"quillfern"},{"type":"text","text":"More"}"#),
                ("t2", r#"{"type":"tool_result","tool_use_id":"c1","content":"zephyrwick"}"#),
            ] {
                let task = data.join("tasks").join(name);
                std::fs::create_dir_all(&task).unwrap();
                let api = format!(
                    r#"[
                    {{"role":"user","content":"Read the notes","ts":1791816000000}},
                    {{"role":"assistant","content":[{{"type":"text","text":"Reading"}},{{"type":"tool_use","id":"c1","name":"read_file","input":{{"path":"notes.md"}}}}],"ts":1791816001000}},
                    {{"role":"user","content":[{answer}],"ts":1791816002000}},
                    {{"role":"assistant","content":"Done","ts":1791816003000}}
                ]"#
                );
                std::fs::write(task.join("api_conversation_history.json"), api).unwrap();
            }

            let adapter = builtin_adapters().into_iter().find(|a| a.id == agent).unwrap();
            let env = scoped_env(&home);
            let archive = Arc::new(Archive::in_memory().unwrap());
            archive
                .register_agent(&armillary_model::Agent {
                    id: adapter.id.clone(),
                    name: adapter.name.clone(),
                    vendor: adapter.vendor.clone(),
                    family: adapter.family.clone(),
                    kind: adapter.kind.clone(),
                })
                .unwrap();

            // What 0.1.2 stored for this task.
            let context = orrery_adapters::engine::SourceContext {
                store: store_identity(&adapter, &data),
                approved_roots: vec![data.clone()],
                installation_id: None,
                generation: 1,
                revision: 1,
            };
            let mut before = adapter.clone();
            before.adapter_version = "1.0.0".into();
            let mut stored = 0;
            for source in &before.history_sources {
                for mut batch in AdapterEngine::source_batches(&before, source, &context, &env).unwrap() {
                    // Without the results, a message that had nothing else was not there and did not count.
                    let session = &mut batch.sessions[0];
                    for message in &mut session.messages {
                        message.blocks.retain(|b| !matches!(b, armillary_model::ContentBlock::ToolResult { .. }));
                    }
                    session.messages.retain(|m| !m.blocks.is_empty());
                    batch.source.checkpoint.records = session.messages.len() as u64;
                    session.session.provenance = batch.source.clone();
                    for (i, message) in session.messages.iter_mut().enumerate() {
                        message.seq = i as u32 + 1;
                        message.id = armillary_model::normalized_message_id(
                            &session.session.id,
                            None,
                            &batch.source.key(),
                            batch.source.generation,
                            message.seq,
                        );
                    }
                    stored += session.messages.len();
                    archive.import_batch(&batch).unwrap();
                }
            }
            assert_eq!(stored, 4 + 3, "{agent}");
            assert!(archive.search("quillfern", &SearchFilter::default()).unwrap().is_empty(), "{agent}");

            let targets = vec![ImportTarget { adapter, data_dirs: vec![data] }];
            let importer = Importer::new(archive.clone());
            // The second run finds nothing new.
            for _ in 0..2 {
                importer.run_with_env(&targets, None, &env, &|_| {}).unwrap();
                let diagnostics = archive.recent_diagnostics(100).unwrap();
                assert!(diagnostics.is_empty(), "{agent}: {diagnostics:?}");
                assert_eq!(archive.stats().unwrap().messages, 4 + 4, "{agent}");
                for answer in ["quillfern", "zephyrwick"] {
                    assert_eq!(archive.search(answer, &SearchFilter::default()).unwrap().len(), 1, "{agent}: {answer}");
                }
            }
        }
    }

    /// A Cline-family task folder as Armillary 0.1.2 (reader 1.0.0) last read it, with exactly
    /// what 0.1.2 stored in the archive: the tool result message was left out, so the reply
    /// after it took its place at seq 3. The metadata file feeds the checkpoint offset.
    /// Returns the tempdir (keeps the folder alive), the data folder, the adapter, the archive
    /// and the environment.
    fn a_task_as_0_1_2_left_it(
        agent: &str,
        extension: &str,
    ) -> (tempfile::TempDir, PathBuf, AdapterDef, Arc<Archive>, MockEnvironment) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let storage = match TargetOs::current() {
            TargetOs::Macos => "Library/Application Support/Code/User/globalStorage",
            _ => ".config/Code/User/globalStorage",
        };
        let data = home.join(storage).join(extension);
        let task = data.join("tasks").join("t1");
        std::fs::create_dir_all(&task).unwrap();
        let (meta_name, meta) = match agent {
            "roo-code" => (
                "history_item.json",
                r#"{"id":"t1","task":"Read the notes","workspace":"/work","ts":1791816000000,"tokensIn":100,"tokensOut":10,"pad":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            ),
            _ => (
                "task_metadata.json",
                r#"{"taskId":"t1","task":"Read the notes","workspace":"/work","timestamp":1791816000000,"tokensIn":100,"tokensOut":10,"pad":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            ),
        };
        std::fs::write(task.join(meta_name), meta).unwrap();
        let api = r#"[
            {"role":"user","content":"Read the notes","ts":1791816000000},
            {"role":"assistant","content":[{"type":"text","text":"Reading"},{"type":"tool_use","id":"c1","name":"read_file","input":{"path":"notes.md"}}],"ts":1791816001000},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":"quillfern"}],"ts":1791816002000},
            {"role":"assistant","content":"Done","ts":1791816003000}
        ]"#;
        std::fs::write(task.join("api_conversation_history.json"), api).unwrap();

        let adapter = builtin_adapters().into_iter().find(|a| a.id == agent).unwrap();
        let env = scoped_env(&home);
        let archive = Arc::new(Archive::in_memory().unwrap());
        archive
            .register_agent(&armillary_model::Agent {
                id: adapter.id.clone(),
                name: adapter.name.clone(),
                vendor: adapter.vendor.clone(),
                family: adapter.family.clone(),
                kind: adapter.kind.clone(),
            })
            .unwrap();

        // What 0.1.2 stored for this task, after
        // a_task_of_the_cline_family_gets_its_tool_results_after_an_update.
        let context = orrery_adapters::engine::SourceContext {
            store: store_identity(&adapter, &data),
            approved_roots: vec![data.clone()],
            installation_id: None,
            generation: 1,
            revision: 1,
        };
        let mut before = adapter.clone();
        before.adapter_version = "1.0.0".into();
        let mut stored = 0;
        for source in &before.history_sources {
            for mut batch in AdapterEngine::source_batches(&before, source, &context, &env).unwrap() {
                // Without the results, a message that had nothing else was not there and did not count.
                let session = &mut batch.sessions[0];
                for message in &mut session.messages {
                    message.blocks.retain(|b| !matches!(b, armillary_model::ContentBlock::ToolResult { .. }));
                }
                session.messages.retain(|m| !m.blocks.is_empty());
                batch.source.checkpoint.records = session.messages.len() as u64;
                session.session.provenance = batch.source.clone();
                for (i, message) in session.messages.iter_mut().enumerate() {
                    message.seq = i as u32 + 1;
                    message.id = armillary_model::normalized_message_id(
                        &session.session.id,
                        None,
                        &batch.source.key(),
                        batch.source.generation,
                        message.seq,
                    );
                }
                stored += session.messages.len();
                archive.import_batch(&batch).unwrap();
            }
        }
        assert_eq!(stored, 3, "{agent}: user, call and Done");
        assert_eq!(archive.search("Done", &SearchFilter::default()).unwrap().len(), 1, "{agent}");
        assert!(archive.search("quillfern", &SearchFilter::default()).unwrap().is_empty(), "{agent}");
        (tmp, data, adapter, archive, env)
    }

    /// A task that went on between the last import by 0.1.2 and the first by a newer version, and whose
    /// metadata file was rewritten shorter meanwhile. The new reader sees the tool result at
    /// seq 3, where 0.1.2 stored the reply. The newer messages must come in, and what 0.1.2
    /// stored must stay.
    #[test]
    fn a_task_that_went_on_during_the_update_gets_its_newer_messages() {
        for (agent, extension) in [
            ("cline", "saoudrizwan.claude-dev"),
            ("roo-code", "rooveterinaryinc.roo-cline"),
            ("kilo-code", "kilocode.kilo-code"),
        ] {
            let (_tmp, data, adapter, archive, env) = a_task_as_0_1_2_left_it(agent, extension);
            let task = data.join("tasks").join("t1");
            // The metadata file is rewritten shorter (the pad field is gone).
            let (meta_name, meta) = match agent {
                "roo-code" => (
                    "history_item.json",
                    r#"{"id":"t1","task":"Read the notes","workspace":"/work","ts":1791816000000,"tokensIn":100,"tokensOut":10}"#,
                ),
                _ => (
                    "task_metadata.json",
                    r#"{"taskId":"t1","task":"Read the notes","workspace":"/work","timestamp":1791816000000,"tokensIn":100,"tokensOut":10}"#,
                ),
            };
            std::fs::write(task.join(meta_name), meta).unwrap();
            let api = r#"[
                {"role":"user","content":"Read the notes","ts":1791816000000},
                {"role":"assistant","content":[{"type":"text","text":"Reading"},{"type":"tool_use","id":"c1","name":"read_file","input":{"path":"notes.md"}}],"ts":1791816001000},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"c1","content":"quillfern"}],"ts":1791816002000},
                {"role":"assistant","content":"Done","ts":1791816003000},
                {"role":"assistant","content":"zephyrwick","ts":1791816004000}
            ]"#;
            std::fs::write(task.join("api_conversation_history.json"), api).unwrap();

            let targets = vec![ImportTarget { adapter: adapter.clone(), data_dirs: vec![data.clone()] }];
            let importer = Importer::new(archive.clone());
            for _ in 0..2 {
                importer.run_with_env(&targets, None, &env, &|_| {}).unwrap();
                for text in ["Done", "quillfern", "zephyrwick"] {
                    assert_eq!(archive.search(text, &SearchFilter::default()).unwrap().len(), 1, "{agent}: {text}");
                }
                let diagnostics = archive.recent_diagnostics(100).unwrap();
                assert!(diagnostics.is_empty(), "{agent}: {diagnostics:?}");
            }
            assert_eq!(archive.stats().unwrap().messages, 5, "{agent}");
        }
    }

    /// The agent replaced a transcript by a shorter one and goes on writing to it. The replies that only
    /// the old file held stay in the archive, and so do their tokens.
    #[test]
    fn a_replaced_transcript_keeps_the_tokens_of_the_old_file_while_it_grows() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let project = home.join(".claude/projects/app");
        std::fs::create_dir_all(&project).unwrap();
        // (id, line in the file, output tokens). The archive refuses another message on a line it knows.
        let write = |replies: &[(&str, usize, u64)]| {
            let mut lines = vec!["{}".to_string(); replies.iter().map(|r| r.1).max().unwrap()];
            for (id, line, tokens) in replies {
                lines[line - 1] = format!(
                    r#"{{"type":"assistant","uuid":"u-{id}","sessionId":"s1","timestamp":"2026-10-12T14:10:00.000Z","cwd":"/work","message":{{"id":"{id}","role":"assistant","model":"m","content":[{{"type":"text","text":"{id}"}}],"usage":{{"input_tokens":100,"output_tokens":{tokens}}}}}}}"#
                );
            }
            lines.join("\n") + "\n"
        };
        let file = project.join("s1.jsonl");
        let adapter = builtin_adapters().into_iter().find(|a| a.id == "claude-code").unwrap();
        let targets = vec![ImportTarget { adapter, data_dirs: vec![home.join(".claude")] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        let env = scoped_env(&home);
        let output = || {
            importer.run_with_env(&targets, None, &env, &|_| {}).unwrap();
            let codes: Vec<String> = archive.recent_diagnostics(100).unwrap().into_iter().map(|d| d.code).collect();
            assert!(codes.is_empty(), "{codes:?}");
            let session = archive.sessions_query(&SessionFilter::default()).unwrap().items.remove(0);
            (session.usage.output_tokens, session.provenance.generation)
        };

        std::fs::write(&file, write(&[("first", 1, 5), ("kept", 2, 7)])).unwrap();
        assert_eq!(output(), (Some(12), 1));
        // A new file takes its place: the first reply is gone, the other one is still there.
        let replace = |text: String| {
            std::fs::write(project.join("new"), text).unwrap();
            std::fs::rename(project.join("new"), &file).unwrap();
        };
        replace(write(&[("kept", 2, 7), ("third", 3, 20)]));
        assert_eq!(output(), (Some(32), 2));
        for (last, total) in [(4, 72), (5, 72), (6, 72)] {
            std::fs::write(&file, write(&[("kept", 2, 7), ("third", 3, 20), ("next", last, 40)])).unwrap();
            assert_eq!(output(), (Some(total), 2));
            assert_eq!(output(), (Some(total), 2), "an unchanged file changes nothing");
        }
        replace(write(&[("last", 7, 100)]));
        assert_eq!(output(), (Some(172), 3));
        std::fs::write(&file, write(&[("last", 7, 100), ("more", 8, 200)])).unwrap();
        assert_eq!(output(), (Some(372), 3));
    }
}

/// PRIV-1 / V-REG-9 (r2 fix round 1): a watcher thread that is waiting out its debounce when
/// consent is withdrawn (or the archive is deleted) must not run one more import afterwards.
/// Timing based: a writer appends to a session every 40 ms, so the watcher stays in its debounce
/// loop until the stop.
#[cfg(test)]
mod watcher_stop_race {
    use super::testutil::*;
    use super::*;

    fn first_claude_session(home: &Path) -> PathBuf {
        fn find(dir: &Path) -> Option<PathBuf> {
            for e in std::fs::read_dir(dir).ok()? {
                let p = e.ok()?.path();
                if p.is_dir() {
                    if let Some(f) = find(&p) {
                        return Some(f);
                    }
                } else if p.extension().map(|x| x == "jsonl").unwrap_or(false) {
                    return Some(p);
                }
            }
            None
        }
        find(&home.join(".claude/projects")).unwrap()
    }

    fn keep_writing(session: PathBuf) -> (Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>) {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::SeqCst) {
                append_record(&session, &appended_user_record("still writing"));
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        (stop, handle)
    }

    #[test]
    fn a_watcher_in_its_debounce_window_does_not_import_after_stop() {
        // A busy machine can hold the writer up for longer than the debounce. Then an import came
        // before the stop, which is right but not the case under test, so the scene is set again.
        // What happens after the stop is judged once.
        for _ in 0..10 {
            let home = crate::archive_api::testkit::tmp();
            let targets = staged_targets(home.path());
            let archive = Arc::new(Archive::in_memory().unwrap());
            let session = first_claude_session(home.path());
            let (tx, _rx) = crossbeam_channel::unbounded();
            let watcher = spawn_watcher(archive.clone(), targets, tx).unwrap();
            std::thread::sleep(Duration::from_millis(500)); // let FSEvents settle
            let (stop_writer, writer) = keep_writing(session);
            std::thread::sleep(Duration::from_millis(800)); // the watcher is now inside its debounce loop
            // Consent withdrawn: what launch::stop_background_services does.
            let at_stop = {
                // Wait for all running importers to finish, so only this test's watcher is cancelled.
                let _only_us = CANCEL_TEST_LOCK.write();
                let sessions = archive.stats().unwrap().sessions;
                cancel_running_imports();
                drop(watcher);
                sessions
            };
            stop_writer.store(true, std::sync::atomic::Ordering::SeqCst);
            writer.join().unwrap();
            if at_stop > 0 {
                continue;
            }
            std::thread::sleep(Duration::from_millis(2500));
            assert_eq!(archive.stats().unwrap().sessions, 0, "an import still ran after consent was withdrawn");
            return;
        }
        panic!("control: the watcher imported every time although events kept coming");
    }

    #[test]
    fn delete_archive_is_not_refilled_by_a_watcher_in_its_debounce_window() {
        let home = crate::archive_api::testkit::tmp();
        let data = crate::archive_api::testkit::tmp();
        let targets = staged_targets(home.path());
        let archive = Arc::new(Archive::open(&data.path().join("armillary-archive.sqlite3")).unwrap());
        let session = first_claude_session(home.path());
        Importer::new(archive.clone()).run_reporting_inferred(&targets, None, &|_| {}).unwrap();
        assert!(archive.stats().unwrap().sessions > 0, "control: the archive has data");
        let (tx, _rx) = crossbeam_channel::unbounded();
        let watcher = spawn_watcher(archive.clone(), targets, tx).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let (stop_writer, writer) = keep_writing(session);
        std::thread::sleep(Duration::from_millis(800));
        // Delete archive and reset: stop the services, then delete.
        {
            // Wait for other tests' importers to finish, so only this test's watcher is cancelled.
            let _only_us = CANCEL_TEST_LOCK.write();
            cancel_running_imports();
            drop(watcher);
        }
        crate::archive_api::delete_data_in(data.path(), data.path(), &archive).unwrap();
        stop_writer.store(true, std::sync::atomic::Ordering::SeqCst);
        writer.join().unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(archive.stats().unwrap().sessions, 0, "the deleted archive was filled again");
    }
}

/// R-1 / R2P-2 (r2 fix round 2): a stop (Not now, Delete archive) ends reading too. A run whose
/// epoch has been cancelled reads no further agent or source, writes nothing, ends the whole run
/// (not just the agent it is on) and still closes the run for the Field Guide.
#[cfg(test)]
mod cancel_stops_reading {
    use super::testutil::*;
    use super::*;

    /// An importer whose epoch is already cancelled, as if the stop came right after it was built.
    fn stopped_importer(archive: Arc<Archive>) -> Importer {
        let epoch = {
            // Wait for other tests' importers to finish, so only this test's importer is cancelled.
            let _only_us = CANCEL_TEST_LOCK.write();
            let epoch = current_epoch();
            cancel_running_imports();
            epoch
        };
        Importer::with_epoch(archive, epoch)
    }

    /// One test, one stop: each stop bumps the process-wide epoch, and a watcher test that is in
    /// its debounce wait at that moment would lose its re-import, so the checks share one stop.
    #[test]
    fn a_stopped_importer_reads_nothing_and_ends_the_whole_run() {
        let home = crate::archive_api::testkit::tmp();
        let targets = staged_targets(home.path());
        assert!(targets.len() >= 2, "control: two agents staged");
        let root = home.path().canonicalize().unwrap();
        std::fs::write(root.join("a.jsonl"), "{}\n").unwrap();
        let boundary = orrery_adapters::boundary::ReadBoundary::new(&[root.clone()]).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        {
            let live = Importer::new(archive.clone());
            assert!(live.reading(|| boundary.read(&root.join("a.jsonl"))).is_ok(), "control");
        }
        let stopped = stopped_importer(archive.clone());

        // The read stop the run installs is this importer's own: cancelled, a read is refused.
        assert!(stopped.reading(|| boundary.read(&root.join("a.jsonl"))).is_err());

        // run_reporting: no agent read, the whole run ends, the run is still closed.
        let events = std::sync::Mutex::new(Vec::<ImportPayload>::new());
        let result = stopped.run_reporting_inferred(&targets, None, &|p| events.lock().unwrap().push(p));
        let events = events.into_inner().unwrap();
        assert!(result.is_err(), "a stopped run is not reported as a finished import");
        assert!(
            events.iter().all(|e| e.sessions_known == 0 && e.sessions_imported == 0),
            "sources were read after the stop: {events:?}"
        );
        let agents_started = events.iter().filter(|e| e.phase == "started" && !e.agent_id.is_empty()).count();
        assert!(agents_started <= 1, "the run went on to another agent: {events:?}");
        assert!(
            events.last().is_some_and(|e| e.agent_id.is_empty() && e.phase == "finished"),
            "the run-level finished event still closes the run: {events:?}"
        );

        // run_observed (the first-run scan's path): no source listed.
        let seen = std::sync::Mutex::new(Vec::<BatchProgress>::new());
        let env = orrery_adapters::env::MockEnvironment::new(
            orrery_adapters::env::TargetOs::Macos,
            home.path().to_str().unwrap(),
        );
        let observed = stopped.run_observed(&targets, None, &env, &|_| {}, &|b| seen.lock().unwrap().push(b));
        assert!(observed.is_err());
        let seen = seen.into_inner().unwrap();
        assert!(seen.iter().all(|b| b.sessions_known == 0), "a source was listed after the stop: {seen:?}");

        assert_eq!(archive.stats().unwrap().sessions, 0);
        assert!(archive.recent_diagnostics(100).unwrap().is_empty(), "nothing is written after a stop");
    }
}

/// r2 fix round 2: skip notices. R-6: a Kimi session whose state.json is over the limit is
/// reported as skipped (it was lost as "invalid checkpoint"), and an empty Kimi folder imports
/// cleanly. R-2: a file over the record cap says so, not "over 64 MiB". R-3 / RR1-1: a skip is kept
/// once per file, goes away when the file imports again or is removed, and never falls out of the
/// Field Guide's list behind newer diagnostics.
#[cfg(test)]
mod skip_notices {
    use super::testutil::*;
    use super::*;

    fn run(archive: &Arc<Archive>, targets: &[ImportTarget]) -> (Vec<String>, Vec<String>) {
        let errors = std::sync::Mutex::new(Vec::new());
        let phases = std::sync::Mutex::new(Vec::new());
        Importer::new(archive.clone())
            .run_reporting_inferred(targets, None, &|p: ImportPayload| {
                phases.lock().unwrap().push(format!("{}:{}", p.agent_id, p.phase));
                if let Some(e) = p.error {
                    errors.lock().unwrap().push(e);
                }
            })
            .unwrap();
        (errors.into_inner().unwrap(), phases.into_inner().unwrap())
    }

    fn adapter(id: &str) -> AdapterDef {
        builtin_adapters().into_iter().find(|a| a.id == id).unwrap()
    }

    fn limit_rows(archive: &Archive) -> Vec<ImportDiagnostic> {
        archive.recent_diagnostics(500).unwrap().into_iter().filter(|d| d.code == "limit").collect()
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(files_under(&p));
            } else {
                out.push(p);
            }
        }
        out.sort();
        out
    }

    fn sparse(path: &Path) {
        std::fs::File::create(path).unwrap().set_len(orrery_adapters::boundary::MAX_SOURCE_BYTES + 1024).unwrap();
    }

    #[test]
    fn kimi_state_over_the_limit_in_a_real_session_folder_is_reported_as_skipped() {
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), "kimi-code-cli");
        let state = files_under(&data_dirs[0]).into_iter().find(|p| p.ends_with("state.json")).unwrap();
        assert!(state.parent().unwrap().join("agents/main/wire.jsonl").is_file(), "control: real two file layout");
        sparse(&state);
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (errors, phases) = run(&archive, &[ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs }]);
        assert!(
            errors.iter().any(|e| e.starts_with("Skipped, too large (over 64 MiB): ") && e.ends_with("state.json")),
            "{errors:?}"
        );
        assert!(phases.contains(&"kimi-code-cli:finished".to_string()), "{phases:?}");
        let stored = archive.recent_diagnostics(100).unwrap();
        assert!(stored.iter().all(|d| d.code != "rejected"), "{stored:?}");
        assert_eq!(limit_rows(&archive).len(), 1, "{stored:?}");
    }

    #[test]
    fn cline_rows_that_cannot_be_read_are_told_until_they_are_gone() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".cline/data");
        std::fs::create_dir_all(dir.join("db")).unwrap();
        let sql = |text: &str| rusqlite::Connection::open(dir.join("db/sessions.db")).unwrap().execute_batch(text).unwrap();
        sql("CREATE TABLE sessions (session_id TEXT PRIMARY KEY, cwd TEXT, prompt TEXT, started_at TEXT, ended_at TEXT, model TEXT);
             INSERT INTO sessions(session_id) VALUES (NULL), (x'ff'), ('');");
        let targets = [ImportTarget { adapter: adapter("cline"), data_dirs: vec![dir.clone()] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let told = || archive.recent_diagnostics(100).unwrap().into_iter().map(|d| format!("{}: {}", d.code, d.message)).collect::<Vec<_>>();
        for _ in 0..2 {
            run(&archive, &targets);
            assert_eq!(told(), ["left_out: Left out 3 sessions, cannot read their rows in db/sessions.db"]);
        }
        sql("INSERT INTO sessions(session_id) VALUES ('one'), ('two');");
        for _ in 0..2 {
            run(&archive, &targets);
            assert_eq!(told(), ["left_out: Left out 3 sessions, cannot read their rows in db/sessions.db"]);
            assert_eq!(archive.stats().unwrap().sessions, 2, "the other rows come in");
        }
        sql("DELETE FROM sessions WHERE session_id IS NULL OR session_id IN ('', x'ff');");
        run(&archive, &targets);
        assert_eq!(told(), [""; 0]);
        assert_eq!(archive.stats().unwrap().sessions, 2);

        // Also when nothing is left to import from the database, and when it is deleted.
        for gone in [true, false] {
            sql("DELETE FROM sessions; INSERT INTO sessions(session_id) VALUES (NULL);");
            run(&archive, &targets);
            assert_eq!(told(), ["left_out: Left out 1 session, cannot read its row in db/sessions.db"]);
            if gone {
                sql("DELETE FROM sessions;");
            } else {
                std::fs::remove_file(dir.join("db/sessions.db")).unwrap();
            }
            run(&archive, &targets);
            assert_eq!(told(), [""; 0], "deleted rows: {gone}");
        }
        assert_eq!(archive.stats().unwrap().sessions, 2);
    }

    #[test]
    fn a_notice_about_a_kimi_log_names_the_log() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".kimi-code");
        let log = dir.join("sessions/w/s1/agents/main/wire.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(dir.join("sessions/w/s1/state.json"), r#"{"id":"s1","updatedAt":"2026-10-12T12:00:00Z"}"#).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs: vec![dir] }];

        std::fs::write(&log, "{}\n".repeat(orrery_adapters::boundary::MAX_SOURCE_RECORDS + 1)).unwrap();
        run(&archive, &targets);
        assert_eq!(notices(&archive), ["Skipped, too large (over 250,000 records): sessions/w/s1/agents/main/wire.jsonl"]);
        std::fs::write(&log, "{}\n{cut\n{}\n").unwrap();
        run(&archive, &targets);
        assert_eq!(notices(&archive), ["Not updated, damaged line in sessions/w/s1/agents/main/wire.jsonl"]);
        std::fs::write(&log, "{}\n").unwrap();
        run(&archive, &targets);
        assert!(archive.recent_diagnostics(100).unwrap().is_empty());
        assert_eq!(archive.stats().unwrap().sessions, 1);
    }

    /// The session stays as it was, and the Field Guide names the file until it is whole again.
    #[test]
    fn a_damaged_kimi_state_file_is_named_until_it_is_whole() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".kimi-code");
        let state = dir.join("sessions/w/s1/state.json");
        std::fs::create_dir_all(dir.join("sessions/w/s1/agents/main")).unwrap();
        let line = r#"{"type":"context.append_message","message":{"role":"user","content":"quillfern"}}"#;
        std::fs::write(dir.join("sessions/w/s1/agents/main/wire.jsonl"), format!("{line}\n")).unwrap();
        let whole = r#"{"id":"s1","title":"One","updatedAt":"2026-10-12T12:00:00Z"}"#;
        std::fs::write(&state, whole).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs: vec![dir] }];
        let kept = || {
            let page = archive.sessions_query(&orrery_archive::SessionFilter::default()).unwrap();
            let titles: Vec<_> = page.items.into_iter().map(|s| s.title.unwrap()).collect();
            (titles, archive.search("quillfern", &orrery_archive::SearchFilter::default()).unwrap().len())
        };

        run(&archive, &targets);
        assert_eq!((notices(&archive), kept()), (vec![], (vec!["One".to_string()], 1)));
        std::fs::write(&state, &whole[..20]).unwrap();
        for _ in 0..2 {
            let (errors, _) = run(&archive, &targets);
            let told = "Not updated, damaged line in sessions/w/s1/state.json";
            assert!(!errors.is_empty() && errors.iter().all(|e| e == told), "{errors:?}");
            assert_eq!(notices(&archive), [told]);
            assert_eq!(kept(), (vec!["One".to_string()], 1));
        }
        std::fs::write(&state, whole).unwrap();
        run(&archive, &targets);
        assert!(archive.recent_diagnostics(100).unwrap().is_empty());
        assert_eq!(kept(), (vec!["One".to_string()], 1));
    }

    #[test]
    fn a_folder_name_changes_nothing_in_a_notice() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".kimi-code");
        let session = dir.join("sessions/w/too many (in here)");
        std::fs::create_dir_all(session.join("agents/main")).unwrap();
        std::fs::write(session.join("state.json"), r#"{"id":"s1","updatedAt":"2026-10-12T12:00:00Z"}"#).unwrap();
        let log = session.join("agents/main/wire.jsonl");
        let name = "sessions/w/too many (in here)/agents/main/wire.jsonl";
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs: vec![dir] }];

        sparse(&log);
        run(&archive, &targets);
        assert_eq!(notices(&archive), [format!("Skipped, too large (over 64 MiB): {name}")]);
        std::fs::write(&log, "{}\n{cut\n{}\n").unwrap();
        run(&archive, &targets);
        assert_eq!(notices(&archive), [format!("Not updated, damaged line in {name}")]);
        std::fs::write(&log, "{}\n").unwrap();
        run(&archive, &targets);
        assert!(archive.recent_diagnostics(100).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_kimi_log_that_cannot_be_opened_is_told_once_until_it_can() {
        use std::os::unix::fs::PermissionsExt;
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), "kimi-code-cli");
        let log = files_under(&data_dirs[0]).into_iter().find(|p| p.ends_with("wire.jsonl")).unwrap();
        let mode = |bits| std::fs::set_permissions(&log, std::fs::Permissions::from_mode(bits)).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs }];
        let codes = || archive.recent_diagnostics(100).unwrap().into_iter().map(|d| d.code).collect::<Vec<_>>();

        run(&archive, &targets);
        let messages = archive.stats().unwrap().messages;
        assert!(messages > 0 && codes().is_empty(), "control: {:?}", codes());
        mode(0o000);
        for _ in 0..2 {
            run(&archive, &targets);
            assert_eq!(codes(), ["incomplete", "io"]);
        }
        mode(0o644);
        run(&archive, &targets);
        assert_eq!(codes(), [""; 0], "a log that can be read again keeps its notice");
        assert_eq!(archive.stats().unwrap().messages, messages);
    }

    #[test]
    fn an_empty_kimi_folder_imports_without_an_error() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".kimi-code/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (errors, phases) = run(&archive, &[ImportTarget { adapter: adapter("kimi-code-cli"), data_dirs: vec![dir] }]);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(phases.contains(&"kimi-code-cli:finished".to_string()), "{phases:?}");
    }

    #[test]
    fn a_file_over_the_record_cap_says_records_not_mib() {
        let home = crate::archive_api::testkit::tmp();
        let targets: Vec<ImportTarget> =
            staged_targets(home.path()).into_iter().filter(|t| t.adapter.id == "claude-code").collect();
        let dir = home.path().join(".claude/projects/my-web-app");
        let mut many = String::with_capacity(2_200_000);
        for _ in 0..(orrery_adapters::boundary::MAX_SOURCE_RECORDS + 10) {
            many.push_str("{}\n");
        }
        std::fs::write(dir.join("many.jsonl"), many).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (errors, _) = run(&archive, &targets);
        assert!(
            errors.iter().any(|e| e.starts_with("Skipped, too large (over 250,000 records): ") && e.ends_with("many.jsonl")),
            "{errors:?}"
        );
        assert!(errors.iter().all(|e| !(e.contains("64 MiB") && e.contains("many.jsonl"))), "{errors:?}");
    }

    #[test]
    fn a_skip_is_kept_once_and_goes_away_when_the_file_is_fixed_or_removed() {
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), "continue");
        let targets = vec![ImportTarget { adapter: adapter("continue"), data_dirs: data_dirs.clone() }];
        let big = data_dirs[0].join("big-session.json");
        sparse(&big);
        let archive = Arc::new(Archive::in_memory().unwrap());
        for _ in 0..4 {
            run(&archive, &targets);
        }
        assert_eq!(limit_rows(&archive).len(), 1, "one notice per file, however many runs");
        let total = archive.recent_diagnostics(500).unwrap().len();
        run(&archive, &targets);
        assert_eq!(archive.recent_diagnostics(500).unwrap().len(), total, "the table does not grow per run");

        // Removed: the next full run drops its notice.
        std::fs::remove_file(&big).unwrap();
        run(&archive, &targets);
        assert!(limit_rows(&archive).is_empty(), "a removed file keeps its notice");

        // Back, then shrunk below the limit: the notice comes and goes with it.
        sparse(&big);
        run(&archive, &targets);
        assert_eq!(limit_rows(&archive).len(), 1);
        let small = files_under(&data_dirs[0])
            .into_iter()
            .find(|p| *p != big && p.extension().is_some_and(|x| x == "json"))
            .unwrap();
        std::fs::copy(small, &big).unwrap();
        run(&archive, &targets);
        assert!(limit_rows(&archive).is_empty(), "a fixed file keeps its notice");
    }

    /// What the Field Guide is told: the texts of its notices.
    fn notices(archive: &Archive) -> Vec<String> {
        let listed = crate::archive_api::import_diagnostics_core(archive, None).unwrap();
        listed.into_iter().filter(|d| NOTICES.contains(&d.code.as_str())).map(|d| d.message).collect()
    }

    /// Writes one conversation the way Cline (or an extension like it) does; no words, no file.
    fn conversation(root: &Path, folder: &str, words: &[String]) {
        let dir = root.join(folder).join("s");
        std::fs::create_dir_all(&dir).unwrap();
        let session = folder.starts_with("sessions");
        let messages: Vec<_> = words.iter().enumerate().map(|(i, text)| {
            let mut m = serde_json::json!({"role": (["user", "assistant"][i % 2]), "content": text});
            if session {
                m["id"] = format!("m{i}").into();
                m["ts"] = (1_791_800_000_000 + i as i64).into();
            }
            m
        }).collect();
        if session {
            std::fs::write(dir.join("s.json"), r#"{"session_id":"s"}"#).unwrap();
            std::fs::write(dir.join("s.messages.json"), serde_json::json!({"messages": messages}).to_string()).unwrap();
        } else {
            std::fs::write(dir.join("api_conversation_history.json"), serde_json::json!(messages).to_string()).unwrap();
        }
    }

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    fn missing(archive: &Archive, words: &[String]) -> Vec<String> {
        let words = words.iter().flat_map(|w| w.split(' '));
        words.filter(|w| archive.search(w, &Default::default()).unwrap().is_empty()).map(str::to_owned).collect()
    }

    fn cline_store(home: &Path) -> (PathBuf, [ImportTarget; 1]) {
        let root = home.join(".cline/data");
        std::fs::create_dir_all(&root).unwrap();
        (root.clone(), [ImportTarget { adapter: adapter("cline"), data_dirs: vec![root] }])
    }

    #[test]
    fn a_rewound_cline_session_does_not_take_the_words_of_its_task_along() {
        let task = words("alpha beta gamma delta");
        for task_first in [true, false] {
            let home = crate::archive_api::testkit::tmp();
            let (root, targets) = cline_store(home.path());
            let archive = Arc::new(Archive::in_memory().unwrap());
            conversation(&root, "tasks", &task);
            if task_first {
                run(&archive, &targets);
            }
            conversation(&root, "sessions", &words("alpha beta gamma delta epsilon"));
            run(&archive, &targets);
            assert_eq!(archive.stats().unwrap().sessions, 1);
            // The user edits an earlier message and goes on, all of it between two scans.
            let rewound = words("alpha beta xray yankee zulu");
            conversation(&root, "sessions", &rewound);
            let mut before = None;
            for _ in 0..3 {
                run(&archive, &targets);
                assert_eq!(missing(&archive, &task), [""; 0], "task first {task_first}");
                assert_eq!(missing(&archive, &rewound), [""; 0]);
                assert_eq!(notices(&archive), [""; 0]);
                let stats = archive.stats().unwrap();
                assert_eq!((stats.sessions, stats.messages), (2, 9));
                assert_eq!(before.replace(stats).unwrap_or(stats), stats);
            }
        }
    }

    #[test]
    fn a_task_that_differs_from_its_session_comes_in_whichever_is_first() {
        let task = words("question part followup");
        let session = words("question different followup more evenmore");
        for order in [&["tasks", "sessions"][..], &["sessions", "tasks"], &["both"]] {
            let home = crate::archive_api::testkit::tmp();
            let (root, targets) = cline_store(home.path());
            let archive = Arc::new(Archive::in_memory().unwrap());
            for now in order {
                for (folder, text) in [("tasks", &task), ("sessions", &session)] {
                    if *now == folder || *now == "both" {
                        conversation(&root, folder, text);
                    }
                }
                run(&archive, &targets);
            }
            for _ in 0..2 {
                assert_eq!(missing(&archive, &task), [""; 0], "{order:?}");
                assert_eq!(missing(&archive, &session), [""; 0], "{order:?}");
                assert_eq!(notices(&archive), [""; 0]);
                let hit = archive.search("different", &Default::default()).unwrap().remove(0);
                let owner = archive.get_session(&hit.session_id).unwrap().unwrap();
                assert_eq!(owner.native_id.as_deref(), Some("s"));
                let hit = archive.search("part", &Default::default()).unwrap().remove(0);
                let copy = archive.get_session(&hit.session_id).unwrap().unwrap();
                assert_eq!(copy.title.as_deref(), Some("Saved copy of question"));
                assert_eq!(archive.stats().unwrap().sessions, 2);
                run(&archive, &targets);
            }
        }
    }

    /// Every word of the files is found afterwards, or the Field Guide names its file, whatever was scanned in
    /// between. A file is named only after it got shorter.
    fn any_order_ends_the_same(id: &str, folders: &[&str], seeds: std::ops::Range<u64>) {
        for seed in seeds {
            let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut roll = |n: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 20) as usize % n
            };
            let home = crate::archive_api::testkit::tmp();
            let root = home.path().join("store");
            std::fs::create_dir_all(&root).unwrap();
            let targets = [ImportTarget { adapter: adapter(id), data_dirs: vec![root.clone()] }];
            let archive = Arc::new(Archive::in_memory().unwrap());
            let mut files = vec![Vec::<String>::new(); folders.len()];
            let mut cut = vec![false; folders.len()];
            let mut story = Vec::new();
            let mut count = 0;
            for _ in 0..3 + roll(8) {
                let at = roll(folders.len());
                if files[at].is_empty() && roll(5) > 0 {
                    files[at] = files[roll(folders.len())].clone();
                }
                match roll(5) {
                    0 if files[at].len() > 1 => {
                        let keep = 1 + roll(files[at].len() - 1);
                        files[at].truncate(keep);
                        cut[at] = true;
                    }
                    1 if !files[at].is_empty() => {
                        count += 1;
                        let word = roll(files[at].len());
                        files[at][word] = format!("w{count}");
                    }
                    2 if files[at].len().is_multiple_of(2) && !files[at].is_empty() => {
                        count += 1;
                        files[at].last_mut().unwrap().push_str(&format!(" w{count}"));
                    }
                    _ => {
                        for _ in 0..1 + roll(3) {
                            count += 1;
                            files[at].push(format!("w{count}"));
                        }
                    }
                }
                conversation(&root, folders[at], &files[at]);
                let scan = roll(3) > 0;
                if scan {
                    run(&archive, &targets);
                }
                story.push(format!("{} {}{}", folders[at], files[at].join(" "), if scan { ", scan" } else { "" }));
            }
            let told = |archive: &Archive| {
                let told = notices(archive);
                let mut named = Vec::new();
                for (at, folder) in folders.iter().enumerate() {
                    if told.iter().any(|t| t.contains(&format!("in {folder}/"))) {
                        assert!(cut[at], "{id} {seed}: {told:?}, {story:#?}");
                        named.extend(files[at].iter().flat_map(|w| w.split(' ')));
                    }
                }
                let gone = missing(archive, &files.concat());
                assert!(gone.iter().all(|w| named.contains(&w.as_str())), "{id} {seed}: {gone:?}, {told:?}, {story:#?}");
                told
            };
            run(&archive, &targets);
            let first = (told(&archive), archive.stats().unwrap());
            run(&archive, &targets);
            assert_eq!((told(&archive), archive.stats().unwrap()), first, "{id} {seed}: {story:#?}");
            // The same files in a new archive: everything is there and nothing is named.
            let fresh = Arc::new(Archive::in_memory().unwrap());
            run(&fresh, &targets);
            assert_eq!(notices(&fresh), [""; 0], "{id} {seed}: {story:#?}");
            assert_eq!(missing(&fresh, &files.concat()), [""; 0], "{id} {seed}: {story:#?}");
        }
    }

    #[test]
    fn copies_of_a_conversation_end_the_same_in_any_order() {
        any_order_ends_the_same("cline", &["tasks", "sessions", "sessions-backup", "tasks-backup"], 1..40);
        for id in ["roo-code", "kilo-code"] {
            any_order_ends_the_same(id, &["tasks", "tasks-old", "tasks-backup"], 1..12);
        }
    }

    #[test]
    fn a_refused_copy_is_named_until_it_agrees_again() {
        // The extension's tasks have no message IDs and the sessions have them, which are refused in two places.
        for live in ["tasks", "sessions"] {
            let home = crate::archive_api::testkit::tmp();
            let (root, targets) = cline_store(home.path());
            let archive = Arc::new(Archive::in_memory().unwrap());
            let backup = format!("{live}-backup");
            for (folder, text) in [(live, "aa xx yy"), (&backup, "aa bb cc"), (&backup, "aa xx"), (live, "aa ww zz")] {
                conversation(&root, folder, &words(text));
                run(&archive, &targets);
            }
            for scan in 1..=3 {
                assert_eq!(missing(&archive, &words("aa ww zz")), [""; 0], "{live}, scan {scan}");
                assert_eq!(missing(&archive, &words("aa xx")), ["xx"], "{live}, scan {scan}");
                let told = notices(&archive);
                assert!(told.len() == 1 && told[0].contains(&format!("in {backup}/s/")), "{live}, scan {scan}: {told:?}");
                run(&archive, &targets);
            }
            conversation(&root, &backup, &words("aa ww zz"));
            for _ in 0..2 {
                run(&archive, &targets);
                assert_eq!(notices(&archive), [""; 0], "{live}");
            }
        }
    }

    #[test]
    fn a_refused_file_does_not_have_the_store_read_twice() {
        // Refused by position in the tasks and by message ID in the sessions.
        for live in ["tasks", "sessions"] {
            let home = crate::archive_api::testkit::tmp();
            let (root, targets) = cline_store(home.path());
            let archive = Arc::new(Archive::in_memory().unwrap());
            let reads = |archive: &Arc<Archive>| {
                FILE_READS.with(|n| n.set(0));
                run(archive, &targets);
                FILE_READS.with(|n| n.get())
            };
            let backup = format!("{live}-backup");
            for (folder, text) in [(live, "aa xx yy"), (&backup, "aa bb cc"), (&backup, "aa xx"), (live, "aa ww zz")] {
                conversation(&root, folder, &words(text));
                run(&archive, &targets);
            }
            let once = reads(&Arc::new(Archive::in_memory().unwrap()));
            assert!(once > 0);
            for scan in 1..=3 {
                assert_eq!(reads(&archive), once, "{live}, scan {scan}");
                assert_eq!(notices(&archive).len(), 1, "{live}, scan {scan}");
            }
        }
    }

    #[test]
    fn a_refused_file_that_a_later_file_makes_room_for_comes_in_at_the_next_scan() {
        let home = crate::archive_api::testkit::tmp();
        let root = home.path().join(".claude");
        let project = root.join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let targets = [ImportTarget { adapter: adapter("claude-code"), data_dirs: vec![root] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (early, late) = (project.join("a.jsonl"), project.join("b.jsonl"));
        let record = |word| appended_user_record_with_uuid(word, word);
        let shared = record("shared");
        let both = format!("{shared}\n{}\n{}\n", record("different"), record("later"));
        std::fs::write(&late, &both).unwrap();
        run(&archive, &targets);
        std::fs::write(&early, &both).unwrap();
        assert!(run(&archive, &targets).0.is_empty());

        // The first file goes another way, and the second, read after it, gives up what was against that.
        std::fs::write(&early, format!("{shared}\n{}\n{}\n", record("original"), record("onward"))).unwrap();
        let metadata = format!(r#"{{"type":"summary","summary":"{}"}}"#, "x".repeat(both.len()));
        std::fs::write(&late, format!("{shared}\n{metadata}\n{metadata}\n")).unwrap();
        run(&archive, &targets);
        assert_eq!(notices(&archive), ["Not updated, conflicting messages in projects/app/a.jsonl"]);
        assert_eq!(missing(&archive, &words("shared original onward")), ["original", "onward"]);
        for _ in 0..2 {
            assert!(run(&archive, &targets).0.is_empty());
            assert_eq!(notices(&archive), [""; 0]);
            assert_eq!(missing(&archive, &words("shared original onward")), [""; 0]);
        }
    }

    #[test]
    fn a_replaced_file_is_named_until_it_agrees_again() {
        let home = crate::archive_api::testkit::tmp();
        let root = home.path().join(".claude");
        let project = root.join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let targets = [ImportTarget { adapter: adapter("claude-code"), data_dirs: vec![root] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let file = project.join("session.jsonl");
        let original = appended_user_record_with_uuid("original", "one");
        std::fs::write(&file, &original).unwrap();
        run(&archive, &targets);
        for uuid in ["two", "one"] {
            let replacement = project.join("temp");
            std::fs::write(&replacement, appended_user_record_with_uuid("other", uuid)).unwrap();
            std::fs::rename(replacement, &file).unwrap();
            let (errors, _) = run(&archive, &targets);
            let told = "Not updated, conflicting messages in projects/app/session.jsonl";
            assert_eq!(notices(&archive), [told], "{errors:?}");
            assert!(errors.iter().any(|e| e == told));
            assert_eq!(archive.search("original", &Default::default()).unwrap().len(), 1);
        }
        std::fs::write(file, original).unwrap();
        run(&archive, &targets);
        assert!(notices(&archive).is_empty());
    }

    #[test]
    fn a_cline_copy_with_a_changed_native_message_is_kept_apart() {
        let home = crate::archive_api::testkit::tmp();
        let root = home.path().join(".cline/data");
        let targets = [ImportTarget { adapter: adapter("cline"), data_dirs: vec![root.clone()] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        // The first copy was made while the reply was being written, and has nothing of its own.
        for (folder, text) in [("sessions", "part finished"), ("sessions-old", "part"), ("sessions-older", "other")] {
            let dir = root.join(folder).join("s");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("s.json"), r#"{"session_id":"s"}"#).unwrap();
            std::fs::write(dir.join("s.messages.json"), format!(
                r#"{{"messages":[{{"id":"reply","role":"assistant","content":"{text}"}}]}}"#
            )).unwrap();
            run(&archive, &targets);
        }
        let (errors, _) = run(&archive, &targets);
        assert_eq!(notices(&archive), [""; 0], "{errors:?}");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(archive.stats().unwrap().sessions, 2);
        for word in ["part", "finished", "other"] {
            assert_eq!(archive.search(word, &Default::default()).unwrap().len(), 1);
        }
    }

    #[test]
    fn a_conflicting_copy_is_named_until_repaired_or_removed() {
        let home = crate::archive_api::testkit::tmp();
        let root = home.path().join(".claude");
        let project = root.join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let targets = [ImportTarget { adapter: adapter("claude-code"), data_dirs: vec![root] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let accepted = appended_user_record_with_uuid("original", "one");
        let other = appended_user_record_with_uuid("different", "two");
        let copy = project.join("copy.jsonl");
        std::fs::write(project.join("a.jsonl"), &accepted).unwrap();
        run(&archive, &targets);
        assert_eq!(archive.stats().unwrap().messages, 1);

        for repair in [true, false] {
            std::fs::write(&copy, &other).unwrap();
            for _ in 0..2 {
                let (errors, _) = run(&archive, &targets);
                let told = "Not updated, conflicting messages in projects/app/copy.jsonl";
                assert!(archive.recent_diagnostics(10).unwrap().iter().any(|d| d.code == "conflicting_sequence"));
                assert_eq!(notices(&archive), [told]);
                assert!(errors.iter().any(|e| e == told), "{errors:?}");
                assert_eq!(archive.search("original", &Default::default()).unwrap().len(), 1);
                assert!(archive.search("different", &Default::default()).unwrap().is_empty());
            }
            if repair {
                std::fs::write(&copy, &accepted).unwrap();
            } else {
                std::fs::remove_file(&copy).unwrap();
            }
            run(&archive, &targets);
            assert!(notices(&archive).is_empty());
        }
    }

    #[test]
    fn a_conflict_on_a_requested_reread_survives_the_next_scan() {
        let home = crate::archive_api::testkit::tmp();
        let root = home.path().join(".claude");
        let project = root.join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let targets = [ImportTarget { adapter: adapter("claude-code"), data_dirs: vec![root] }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let owner = project.join("a.jsonl");
        let record = |word| appended_user_record_with_uuid(word, word);
        let prefix = record("shared");
        let first = format!("{prefix}\n{}\n", record("original"));
        let second = format!("{prefix}\n{}\n{}\n", record("different"), record("later"));

        // Each backup agreed with the owner when it was made.
        std::fs::write(&owner, &first).unwrap();
        std::fs::write(project.join("b.jsonl"), &first).unwrap();
        assert!(run(&archive, &targets).0.is_empty());
        std::fs::write(&owner, &second).unwrap();
        let copy = project.join("c.jsonl");
        std::fs::write(&copy, &second).unwrap();
        assert!(run(&archive, &targets).0.is_empty());

        // Replace two messages with metadata without shrinking the file or record count.
        let metadata = format!(r#"{{"type":"summary","summary":"{}"}}"#, "x".repeat(second.len()));
        std::fs::write(&owner, format!("{prefix}\n{metadata}\n{metadata}\n")).unwrap();
        let told = "Not updated, conflicting messages in projects/app/c.jsonl";
        for scan in 1..=3 {
            let (errors, _) = run(&archive, &targets);
            assert_eq!(notices(&archive), [told], "scan {scan}, errors {errors:?}");
            assert!(errors.iter().any(|e| e == told), "{errors:?}");
            assert_eq!(archive.search("original", &Default::default()).unwrap().len(), 1);
            assert!(archive.search("different", &Default::default()).unwrap().is_empty());
        }

        std::fs::write(copy, &first).unwrap();
        assert!(run(&archive, &targets).0.is_empty());
        assert!(notices(&archive).is_empty());
    }

    #[test]
    fn a_damaged_line_is_told_until_the_file_is_repaired_or_removed() {
        let home = crate::archive_api::testkit::tmp();
        let dir = home.path().join(".gemini/antigravity-cli");
        let log = dir.join("brain/u1/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let line = |text: &str| format!(r#"{{"type":"USER_INPUT","created_at":"2026-10-12T12:00:00Z","content":"{text}"}}"#);
        let (one, two) = (line("one"), line("two"));
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter: adapter("antigravity-cli"), data_dirs: vec![dir] }];
        let told = "Not updated, damaged line in brain/u1/.system_generated/logs/transcript.jsonl";
        let damage = || std::fs::write(&log, format!("{one}\n{{cut{two}\n{two}\n")).unwrap();

        damage();
        for _ in 0..2 {
            let (errors, _) = run(&archive, &targets);
            assert!(errors.iter().any(|e| e == told), "{errors:?}");
            assert_eq!(notices(&archive), [told]);
        }
        std::fs::write(&log, format!("{one}\n{two}\n")).unwrap();
        assert!(run(&archive, &targets).0.is_empty());
        assert_eq!(notices(&archive), [""; 0], "a repaired file keeps its notice");
        assert_eq!(archive.stats().unwrap().messages, 2);

        damage();
        run(&archive, &targets);
        assert_eq!(notices(&archive), [told]);
        std::fs::remove_file(&log).unwrap();
        run(&archive, &targets);
        assert_eq!(notices(&archive), [""; 0], "a removed file keeps its notice");
        assert_eq!(archive.stats().unwrap().messages, 2);
    }

    #[test]
    fn other_parse_failures_keep_their_reason_and_are_no_notice() {
        for (id, folder, file, content, reason) in [
            ("amp", "amp", "threads/T-a.json", "{cut", "Parse error: thread is not valid JSON"),
            (
                "claude-code",
                ".claude",
                "projects/p/s.jsonl",
                r#"{"type":"user","sessionId":"s","timestamp":"2026-10-12T12:00:00Z","message":{"role":"user","content":[{"type":"hologram"}]}}"#,
                "Parse error: unsupported content block hologram",
            ),
            ("cursor-cli", ".cursor", "chats/h/c/store.db", "not a database", "Parse error: "),
            ("t3-code", ".t3/userdata", "statev2.sqlite", "", "Parse error: this version of the T3 Code database is not supported: no "),
        ] {
            let home = crate::archive_api::testkit::tmp();
            let dir = home.path().join(folder);
            let file = dir.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, content).unwrap();
            match id {
                "cursor-cli" => std::fs::write(file.with_file_name("meta.json"), r#"{"agentId":"c"}"#).unwrap(),
                "t3-code" => rusqlite::Connection::open(&file).unwrap().execute_batch("CREATE TABLE other (id TEXT);").unwrap(),
                _ => {}
            }
            let archive = Arc::new(Archive::in_memory().unwrap());
            let (errors, _) = run(&archive, &[ImportTarget { adapter: adapter(id), data_dirs: vec![dir] }]);
            assert!(errors.iter().any(|e| e.starts_with(reason)), "{id}: {errors:?}");
            let stored = archive.recent_diagnostics(100).unwrap();
            assert!(stored.iter().any(|d| d.code == "parse" && d.message.starts_with(reason)), "{id}: {stored:?}");
            assert_eq!(notices(&archive), [""; 0], "{id}");
        }
    }

    #[test]
    fn the_field_guide_list_keeps_skips_behind_many_newer_diagnostics() {
        let archive = Arc::new(Archive::in_memory().unwrap());
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), "continue");
        sparse(&data_dirs[0].join("big-session.json"));
        run(&archive, &[ImportTarget { adapter: adapter("continue"), data_dirs }]);
        // 150 newer diagnostics of other kinds for other sources.
        for i in 0..150 {
            let key = format!("{:064x}", i + 1);
            archive
                .import_batch(&ImportBatch {
                    source: armillary_model::SourceProvenance {
                        store: orrery_adapters::StoreIdentity::new("x", "/tmp/x", "profile"),
                        source_id: "s".into(),
                        adapter_id: "x".into(),
                        adapter_version: "1".into(),
                        source_path: format!("f{i}"),
                        file_identity: "i".into(),
                        generation: 1,
                        checkpoint: armillary_model::Checkpoint { revision: 1, offset: 0, records: 0, digest: "0".repeat(64) },
                    },
                    mode: armillary_model::ImportMode::Snapshot,
                    read_status: ReadStatus::Failed,
                    sessions: vec![],
                    diagnostics: vec![],
                    live_updates: vec![],
                })
                .unwrap();
            let _ = key;
        }
        let listed = crate::archive_api::import_diagnostics_core(&archive, None).unwrap();
        assert!(listed.iter().any(|d| d.code == "limit"), "the skip fell out of the list");
    }
}

/// R-5 (r2 fix round 2): Claude Code names a project's history folder after the project path, so a
/// project called keychain-app was lost as "Credential file access blocked". It now imports.
#[cfg(test)]
mod project_named_like_a_key_file {
    use super::testutil::*;
    use super::*;

    #[test]
    fn a_claude_project_named_keychain_app_imports() {
        let home = crate::archive_api::testkit::tmp();
        let targets: Vec<ImportTarget> =
            staged_targets(home.path()).into_iter().filter(|t| t.adapter.id == "claude-code").collect();
        let projects = home.path().join(".claude/projects");
        std::fs::rename(projects.join("my-web-app"), projects.join("-Users-dev-code-keychain-app")).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let errors = std::sync::Mutex::new(Vec::new());
        Importer::new(archive.clone())
            .run_reporting_inferred(&targets, None, &|p: ImportPayload| {
                if let Some(e) = p.error {
                    errors.lock().unwrap().push(e);
                }
            })
            .unwrap();
        assert!(errors.into_inner().unwrap().is_empty());
        assert!(archive.stats().unwrap().sessions > 0, "the project's history was not imported");
        assert!(archive.recent_diagnostics(100).unwrap().iter().all(|d| d.code != "credential_blocked"));
    }
}

/// T3 Code's database changes all the time while an agent works.
#[cfg(test)]
mod t3_watching {
    use super::testutil::*;
    use super::*;
    use std::time::Instant;

    #[test]
    fn watcher_picks_up_a_late_install_and_its_next_change() {
        let home = crate::archive_api::testkit::tmp();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (tx, rx) = crossbeam_channel::unbounded();
        let refresh = crossbeam_channel::tick(Duration::from_millis(100));
        let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
        let discovered = targets.clone();
        let _watcher = watch_targets(archive.clone(), vec![], tx, vec![], refresh, move || {
            discovered.lock().unwrap().clone()
        }).unwrap();
        let target = staged_targets(home.path()).remove(0);
        let file = target.data_dirs[0].join("projects/my-web-app/session-001.jsonl");
        targets.lock().unwrap().push(target);
        let wait = || loop {
            let event = rx.recv_timeout(Duration::from_secs(8)).expect("no import for the new agent");
            if event.agent_id.is_empty() && event.phase == "finished" {
                break;
            }
        };
        wait();
        let before = archive.stats().unwrap().messages;
        assert!(before > 0);
        append_record(&file, &appended_user_record("late change"));
        wait();
        assert_eq!(archive.stats().unwrap().messages, before + 1);
    }

    #[test]
    fn only_the_database_and_the_settings_ask_for_an_import() {
        let t3 = [PathBuf::from("/home/.t3/userdata")];
        let of = |paths: &[&str]| change_of(&paths.iter().map(PathBuf::from).collect::<Vec<_>>(), &[], &t3);
        let (nothing, only_t3) = (Change::default(), Change { t3: true, agents: false });
        let (agents, both) = (Change { t3: false, agents: true }, Change { t3: true, agents: true });
        assert_eq!(of(&["/home/.t3/userdata/statev2.sqlite-wal"]), only_t3);
        assert_eq!(of(&["/home/.t3/userdata/settings.json"]), only_t3);
        assert_eq!(of(&["/home/.t3/userdata"]), only_t3);
        assert_eq!(of(&["/home/.t3/userdata/logs/server.log"]), nothing);
        assert_eq!(of(&["/home/.claude/projects/a/b.jsonl"]), agents);
        assert_eq!(of(&["/home/.t3/userdata/statev2.sqlite", "/home/.claude/projects/a/b.jsonl"]), both);
        assert_eq!(of(&[]), both, "no path: anything can have changed");
    }

    /// Changes of the thread's messages: (id, text, is a tool step).
    fn session(messages: &[(&str, &str, bool)]) -> NormalizedSession {
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), T3_CODE);
        let adapter = builtin_adapters().into_iter().find(|a| a.id == T3_CODE).unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let targets = [ImportTarget { adapter, data_dirs }];
        Importer::new(archive.clone()).run_reporting_inferred(&targets, None, &|_| {}).unwrap();
        let session = archive.sessions_query(&orrery_archive::SessionFilter::default()).unwrap().items.remove(0);
        let messages = messages
            .iter()
            .enumerate()
            .map(|(i, (id, text, step))| Message {
                id: String::new(),
                session_id: session.id.clone(),
                native_id: Some(id.to_string()),
                seq: i as u32 + 1,
                role: if id.starts_with('u') { "user" } else { "assistant" }.into(),
                at: None,
                blocks: if *step {
                    vec![
                        ContentBlock::ToolCall {
                            call_id: id.to_string(),
                            native_id: None,
                            name: "command_execution".into(),
                            input: serde_json::Value::Null,
                            files: vec![],
                        },
                        ContentBlock::ToolResult {
                            call_id: id.to_string(),
                            output: (*text).into(),
                            is_error: None,
                        },
                    ]
                } else {
                    vec![ContentBlock::Text { text: text.to_string() }]
                },
            })
            .collect();
        NormalizedSession { session, messages }
    }

    #[test]
    fn cleared_steps_keep_their_place() {
        let old = session(&[
            ("t0", "first", true),
            ("u1", "question", false),
            ("t1", "long output", true),
            ("t2", "more output", true),
            ("a1", "a longer answer", false),
            ("t3", "last", true),
        ]);
        let mut now = session(&[("u1", "question", false), ("t2", "more", true), ("a1", "answer", false), ("u2", "next", false)]);
        keep_cleared_steps(old.messages.clone(), &mut now);
        let ids: Vec<_> = now.messages.iter().map(|m| m.native_id.as_deref().unwrap()).collect();
        assert_eq!(ids, ["t0", "u1", "t1", "t2", "a1", "t3", "u2"]);
        assert_eq!(now.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(now.session.turns, 2);
        assert_eq!(now.messages[3].blocks, old.messages[3].blocks, "a step that was shortened stays whole");
        assert_eq!(now.messages[4].blocks, [ContentBlock::Text { text: "answer".into() }], "an edited message is new");

        // Nothing is gone: the reading stays as it is.
        let mut grown = session(&[("u1", "question", false), ("t1", "output", true), ("a1", "answer", false)]);
        let before = grown.clone();
        keep_cleared_steps(before.messages[..2].to_vec(), &mut grown);
        assert_eq!(grown, before);
    }

    /// The setting "delete old tool calls" of T3 Code, and its shortening of old output.
    #[test]
    fn steps_that_t3_code_clears_stay_in_the_archive() {
        let home = crate::archive_api::testkit::tmp();
        let data_dirs = stage_history_adapter_to_home(home.path(), T3_CODE);
        let db = data_dirs[0].join("statev2.sqlite");
        let adapter = builtin_adapters().into_iter().find(|a| a.id == T3_CODE).unwrap();
        let targets = vec![ImportTarget { adapter, data_dirs }];
        let archive = Arc::new(Archive::in_memory().unwrap());
        let run = || Importer::new(archive.clone()).run_reporting_inferred(&targets, None, &|_| {}).unwrap();
        run();
        let sessions = archive.sessions_query(&orrery_archive::SessionFilter::default()).unwrap().items;
        let all = || {
            let messages = |s: &armillary_model::Session| archive.session_messages(&s.id).unwrap();
            sessions.iter().flat_map(messages).map(|m| (m.native_id, m.seq, m.blocks)).collect::<Vec<_>>()
        };
        let before = all();
        let conn = rusqlite::Connection::open(&db).unwrap();
        let table = "orchestration_v2_projection_turn_items";
        let shortened = conn
            .execute(
                &format!("UPDATE {table} SET payload_json=json_remove(payload_json,'$.output') WHERE json_type(payload_json,'$.output') IS NOT NULL"),
                [],
            )
            .unwrap();
        assert!(shortened > 0);
        run();
        assert_eq!(all(), before, "shortened");
        let steps = "'command_execution','file_change','file_search','web_search','dynamic_tool'";
        let gone = conn.execute(&format!("DELETE FROM {table} WHERE type IN ({steps})"), []).unwrap();
        assert!(gone > 0);
        for _ in 0..2 {
            run();
            assert_eq!(all(), before, "deleted");
            assert!(archive.recent_diagnostics(100).unwrap().is_empty());
        }
    }

    /// The watcher reads T3 Code and the others in turn. Each run takes away the notices about files that
    /// are gone, but only those of the agents it read.
    #[test]
    fn a_run_after_a_change_clears_only_its_own_old_notices() {
        let home = crate::archive_api::testkit::tmp();
        let target = |id: &str| ImportTarget {
            adapter: builtin_adapters().into_iter().find(|a| a.id == id).unwrap(),
            data_dirs: stage_history_adapter_to_home(home.path(), id),
        };
        let targets = vec![target("continue"), target(T3_CODE)];
        let big = targets[0].data_dirs[0].join("big-session.json");
        let too_large = orrery_adapters::boundary::MAX_SOURCE_BYTES + 1024;
        std::fs::File::create(&big).unwrap().set_len(too_large).unwrap();
        let db = rusqlite::Connection::open(targets[1].data_dirs[0].join("statev2.sqlite")).unwrap();
        let grown = db
            .execute(
                "UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text',hex(zeroblob(?1)))
                 WHERE rowid=(SELECT min(rowid) FROM orchestration_v2_projection_turn_items WHERE thread_id='thread-1' AND type='user_message')",
                [too_large as i64 / 2],
            )
            .unwrap();
        assert_eq!(grown, 1);
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        importer.run_reporting_inferred(&targets, None, &|_| {}).unwrap();
        let notices = || {
            let all = archive.recent_diagnostics(100).unwrap();
            let of = |name: &str| all.iter().filter(|d| d.code == "limit" && d.message.contains(name)).count();
            (of("big-session.json"), of("statev2.sqlite"))
        };
        assert_eq!(notices(), (1, 1));

        std::fs::remove_file(&big).unwrap();
        db.execute("UPDATE orchestration_v2_projection_threads SET deleted_at=created_at WHERE thread_id='thread-1'", []).unwrap();
        importer.run_after_change(&targets, true, &|_| {});
        assert_eq!(notices(), (1, 0), "T3 Code was read");
        importer.run_after_change(&targets, false, &|_| {});
        assert_eq!(notices(), (0, 0), "the others were read");
    }

    /// The agent of a notice comes from its source, whatever the file is called.
    #[test]
    fn a_notice_belongs_to_the_agent_of_its_source() {
        let home = crate::archive_api::testkit::tmp();
        let target = |id: &str| ImportTarget {
            adapter: builtin_adapters().into_iter().find(|a| a.id == id).unwrap(),
            data_dirs: stage_history_adapter_to_home(home.path(), id),
        };
        let targets = vec![target("continue"), target("antigravity-cli"), target(T3_CODE)];
        let logs = targets[1].data_dirs[0].join("brain/statev2.sqlite/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript.jsonl"), "{}\n{cut\n{}\n").unwrap();
        let archive = Arc::new(Archive::in_memory().unwrap());
        let importer = Importer::new(archive.clone());
        let notices = || archive.recent_diagnostics(100).unwrap().iter().filter(|d| d.code == "damaged_line").count();
        importer.run_reporting_inferred(&targets, None, &|_| {}).unwrap();
        assert_eq!(notices(), 1);
        importer.run_after_change(&targets, true, &|_| {});
        assert_eq!(notices(), 1, "the file is still damaged, only T3 Code was read");
        importer.run_after_change(&targets[..1], false, &|_| {});
        assert_eq!(notices(), 1, "the file is still damaged, the watcher does not know its agent");

        // A run over one agent clears the notices of its own removed files, and of no other's.
        std::fs::remove_file(logs.join("transcript.jsonl")).unwrap();
        importer.run_reporting_inferred(&targets, Some("continue"), &|_| {}).unwrap();
        assert_eq!(notices(), 1);
        importer.run_reporting_inferred(&targets, Some("antigravity-cli"), &|_| {}).unwrap();
        assert_eq!(notices(), 0);
    }

    /// Another agent that writes is imported once it pauses, also while T3 Code never does.
    #[test]
    fn t3_code_does_not_hold_up_the_other_agents() {
        let home = crate::archive_api::testkit::tmp();
        let mut targets = staged_targets(home.path());
        let other = targets[0].clone();
        let data_dirs = stage_history_adapter_to_home(home.path(), T3_CODE);
        let noisy = data_dirs[0].join("statev2.sqlite-noise");
        let adapter = builtin_adapters().into_iter().find(|a| a.id == T3_CODE).unwrap();
        targets.push(ImportTarget { adapter, data_dirs });
        let (tx, rx) = crossbeam_channel::unbounded();
        let watcher = spawn_watcher(Arc::new(Archive::in_memory().unwrap()), targets, tx).unwrap();
        std::thread::sleep(Duration::from_millis(500)); // let FSEvents settle
        while rx.try_recv().is_ok() {}

        std::fs::write(other.data_dirs[0].join("touched.txt"), "x").unwrap();
        let (began, mut run, mut found) = (Instant::now(), Vec::new(), None);
        while found.is_none() && began.elapsed() < Duration::from_secs(60) {
            std::fs::write(&noisy, format!("{:?}", began.elapsed())).unwrap();
            std::thread::sleep(Duration::from_millis(40));
            for event in rx.try_iter() {
                match (event.agent_id.as_str(), event.phase.as_str()) {
                    ("", "started") => run.clear(),
                    ("", "finished") if run.contains(&other.adapter.id) => found = Some(run.clone()),
                    (id, "started") => run.push(id.to_string()),
                    _ => {}
                }
            }
        }
        drop(watcher);
        let found = found.expect("no import of the other agent while T3 Code was writing");
        assert!(!found.contains(&T3_CODE.to_string()), "T3 Code has its own pace: {found:?}");
    }

    /// The writer never pauses for as long as the quiet time. The imports come all the same, but not one
    /// after the other, and they read no other agent.
    #[test]
    fn a_database_that_never_rests_is_imported_now_and_then() {
        let home = crate::archive_api::testkit::tmp();
        let mut targets = staged_targets(home.path());
        let data_dirs = stage_history_adapter_to_home(home.path(), T3_CODE);
        let db = data_dirs[0].join("statev2.sqlite");
        let adapter = builtin_adapters().into_iter().find(|a| a.id == T3_CODE).unwrap();
        targets.push(ImportTarget { adapter, data_dirs });
        let archive = Arc::new(Archive::in_memory().unwrap());
        let (tx, rx) = crossbeam_channel::unbounded();
        let watcher = spawn_watcher(archive.clone(), targets, tx).unwrap();
        std::thread::sleep(Duration::from_millis(500)); // let FSEvents settle
        while rx.try_recv().is_ok() {}

        let conn = rusqlite::Connection::open(&db).unwrap();
        let (began, mut n, mut runs) = (Instant::now(), 0, Vec::new());
        // Two imports, or a minute on a computer that is very busy.
        while runs.len() < 2 && began.elapsed() < Duration::from_secs(60) {
            n += 1;
            conn.execute(
                "UPDATE orchestration_v2_projection_threads SET title=?1 WHERE thread_id='thread-1'",
                [format!("title {n}")],
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(40));
            for event in rx.try_iter() {
                assert!(event.agent_id.is_empty() || event.agent_id == T3_CODE, "{event:?}");
                if event.agent_id == T3_CODE && event.phase == "started" {
                    runs.push(Instant::now());
                }
            }
        }
        // Let the import that has just begun end, so that it removes its copy of the database.
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(20)) {
            if event.agent_id.is_empty() && event.phase == "finished" {
                break;
            }
        }
        drop(watcher);
        assert_eq!(runs.len(), 2, "no import while the database was written to");
        assert!(runs[1] - runs[0] >= T3_GAP - Duration::from_millis(200), "{:?}", runs[1] - runs[0]);
        let page = archive.sessions_query(&orrery_archive::SessionFilter::default()).unwrap();
        assert_eq!(page.items[0].agent_id, "devin");
        assert!(page.items[0].title.as_deref().unwrap().starts_with("title "));
    }
}
