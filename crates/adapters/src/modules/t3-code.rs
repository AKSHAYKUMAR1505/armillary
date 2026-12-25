//! T3 Code threads, from the database of the app (`userdata/statev2.sqlite`).
//!
//! Sources, all in https://github.com/pingdotgg/t3code (MIT):
//! - apps/server/src/config.ts: the database and settings.json lie in `<base>/userdata`.
//! - apps/server/src/persistence/Migrations/055_OrchestrationV2.ts and
//!   OrchestrationV2/Foundation.ts: the tables and their indexes.
//! - packages/contracts/src/orchestrationV2.ts: the payloads.
//! - packages/contracts/src/acpRegistry.ts and packages/provider-acp-registry: registry agents.
//!
//! **Which threads.** T3 Code runs other agents, and most of them write session files of their own that
//! Armillary reads. A thread is read only when every agent it used is known and none of them is one
//! Armillary reads (see `DRIVERS` and `REGISTRY`), so that nothing is in the archive twice. The messages
//! belong to the thread and not to one agent, so a thread is taken whole or not at all.
//!
//! **How much.** The database holds every thread and changes all the time. It is cloned, not read (see
//! `open_live_sqlite`). Each thread is a source of its own with its own checkpoint, made from the
//! metadata of its items; the content of a thread that did not change is not read again.

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::{digest, read_stopped, ReadBoundary, MAX_SOURCE_BYTES, MAX_SOURCE_RECORDS};
use crate::engine::SourceContext;
use crate::mapping::parse_timestamp;
use crate::model::{
    normalized_message_id, normalized_session_id, ChecklistItem, ContentBlock, ImportBatch,
    ImportDiagnostic, ImportMode, Message, NormalizedSession, ReadStatus, Session, SourceProvenance,
    Usage,
};
use crate::modules::{
    completion_from_native, drop_impossible_end, extract_files_from_value, shared, table_columns,
};
use crate::readers::jsonl::ReaderError;
use crate::readers::sqlite::{check_table, open_live_sqlite};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Part of every thread's checkpoint. Raise it when the same rows are read differently.
const READING: &str = "t3-code thread 1";

/// What Armillary knows about an agent that T3 Code can run.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Reads {
    /// Armillary reads the agent's own files, through the importer named here.
    Itself(&'static str),
    /// It does not. The catalogue entry of the agent, where there is one.
    Not(Option<&'static str>),
}
use Reads::{Itself, Not};

/// The drivers of T3 Code (`DRIVER_KIND` in packages/provider-*/src/server/driver.ts), without
/// `acpRegistry`, which stands for many agents. A driver that is not listed is unknown.
const DRIVERS: &[(&str, Reads)] = &[
    ("claudeAgent", Itself("claude-code")),
    ("codex", Itself("codex-cli")),
    ("cursor", Itself("cursor-cli")),
    ("opencode", Itself("opencode")),
    ("copilot", Itself("github-copilot-cli")),
    ("githubCopilot", Itself("github-copilot-cli")),
    ("antigravity", Itself("antigravity-cli")),
    ("kiro", Not(Some("kiro-cli"))),
    ("fx", Not(None)),
    ("muse", Not(None)),
    ("pi", Not(None)),
];
const REGISTRY_DRIVER: &str = "acpRegistry";

/// The agents of the public ACP registry (https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json):
/// id, name and what Armillary does. An agent that is not listed is unknown. Left out on purpose, because
/// it is not checked whether they keep their sessions where one of the importers reads: dirac (made
/// from Cline), glm-acp-agent, kimchi and minion-code.
const REGISTRY: &[(&str, &str, Reads)] = &[
    ("amp-acp", "Amp", Itself("amp")),
    ("antigravity-acp", "Google Antigravity", Itself("antigravity-cli")),
    ("claude-acp", "Claude Agent", Itself("claude-code")),
    ("cline", "Cline", Itself("cline")),
    ("codex-acp", "Codex", Itself("codex-cli")),
    ("cursor", "Cursor", Itself("cursor-cli")),
    ("factory-droid", "Factory Droid", Itself("factory-droid")),
    ("gemini", "Gemini CLI", Itself("gemini-cli")),
    ("github-copilot-cli", "GitHub Copilot", Itself("github-copilot-cli")),
    ("goose", "goose", Itself("goose")),
    ("kilo", "Kilo", Itself("kilo-code")),
    ("kimi", "Kimi CLI (Legacy)", Itself("kimi-code-cli")),
    ("kimi-code", "Kimi Code", Itself("kimi-code-cli")),
    ("opencode", "OpenCode", Itself("opencode")),
    ("opencode-v2", "OpenCode (legacy ID)", Itself("opencode")),
    ("qoder", "Qoder CLI", Itself("qoder-cli")),
    ("qwen-code", "Qwen Code", Itself("qwen-code")),
    ("auggie", "Auggie CLI", Not(Some("augment-auggie-cli"))),
    ("devin", "Devin", Not(Some("devin"))),
    ("grok-build", "Grok Build", Not(Some("grok-build-cli"))),
    ("junie", "Junie", Not(Some("junie"))),
    ("kiro", "Kiro CLI", Not(Some("kiro-cli"))),
    ("mistral-vibe", "Mistral Vibe", Not(Some("mistral-vibe-cli"))),
    ("poolside", "Poolside", Not(Some("poolside"))),
    ("autohand", "Autohand Code", Not(None)),
    ("bob", "Bob", Not(None)),
    ("codebuddy-code", "Codebuddy Code", Not(None)),
    ("cortex-code", "Cortex Code", Not(None)),
    ("corust-agent", "Corust Agent", Not(None)),
    ("crow-cli", "crow-cli", Not(None)),
    ("deepagents", "DeepAgents", Not(None)),
    ("dimcode", "DimCode", Not(None)),
    ("fast-agent", "fast-agent", Not(None)),
    ("gitlab-duo", "GitLab Duo", Not(None)),
    ("harn", "Harn", Not(None)),
    ("minimax-code", "MiniMax Code", Not(None)),
    ("muse-code", "Muse Code", Not(None)),
    ("nova", "Nova", Not(None)),
    ("pi-acp", "pi ACP", Not(None)),
    ("sigit", "siGit Code", Not(None)),
    ("stakpak", "Stakpak", Not(None)),
    ("vtcode", "VT Code", Not(None)),
];

/// How much is read. The archive takes a thread whole, so a thread above its limits is reported and
/// left out; what is over the limits of a run comes with the next one.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub thread_rows: u64,
    pub thread_bytes: u64,
    /// Items of changed threads looked at, and content read, in one run.
    pub run_rows: u64,
    pub run_bytes: u64,
    /// Content and threads handed over at once: this, and one thread, is what is in memory.
    pub part_bytes: u64,
    pub part_threads: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            thread_rows: MAX_SOURCE_RECORDS as u64,
            thread_bytes: MAX_SOURCE_BYTES,
            run_rows: 20_000_000,
            run_bytes: 2 * 1024 * 1024 * 1024,
            part_bytes: 8 * 1024 * 1024,
            part_threads: 200,
        }
    }
}

/// Threads and their agents are all looked up at once, so their number is limited too.
const MAX_THREADS: usize = 200_000;
/// A thread's own record (title, model, links to other threads). Its messages are not in it.
const MAX_RECORD_BYTES: i64 = 4 * 1024 * 1024;

const THREADS: &str = "orchestration_v2_projection_threads";
const AGENT_THREADS: &str = "orchestration_v2_projection_provider_threads";
const RUNS: &str = "orchestration_v2_projection_runs";
const ITEMS: &str = "orchestration_v2_projection_turn_items";
const PROJECTS: &str = "projection_projects";
const TABLES: &[(&str, &[&str])] = &[
    (THREADS, &["thread_id", "project_id", "title", "created_at", "archived_at", "deleted_at", "payload_json"]),
    (AGENT_THREADS, &["thread_id", "driver", "provider_instance_id"]),
    (RUNS, &["run_id", "thread_id", "status", "provider_instance_id"]),
    (ITEMS, &["turn_item_id", "thread_id", "run_id", "ordinal", "type", "status", "updated_at", "payload_json"]),
    (PROJECTS, &["project_id", "workspace_root"]),
];
/// The items that are read. Reasoning, notices, requests to the user, checkpoints and the like are not.
const ITEM_TYPES: &str = "'user_message','assistant_message','command_execution','file_change',\
    'file_search','web_search','dynamic_tool','subagent','todo_list','proposed_plan','error'";

/// Read the threads below `root` and hand them over in parts, until `take` returns false. See
/// `AdapterEngine::source_batches_in_parts` for `known`.
pub fn read_batches(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    known: &dyn Fn(&str) -> Option<SourceProvenance>,
    take: &mut dyn FnMut(Vec<ImportBatch>) -> bool,
) {
    read_with(Limits::default(), adapter, source, context, boundary, root, known, take)
}

/// `read_batches` with other limits, for the tests.
#[allow(clippy::too_many_arguments)]
pub fn read_with(
    limits: Limits,
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    known: &dyn Fn(&str) -> Option<SourceProvenance>,
    take: &mut dyn FnMut(Vec<ImportBatch>) -> bool,
) {
    // The folder is `~/.t3` or its `userdata`. No search: `~/.t3` also has worktrees, whole projects.
    for relative in ["statev2.sqlite", "userdata/statev2.sqlite"] {
        let path = root.join(relative);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let reader = Reader { limits, adapter, source, context, boundary, relative };
        // The last batch stands for the database: it carries what is wrong with it as a whole, and a
        // good one takes an earlier notice away.
        let last = match reader.read(&path, known, take) {
            Ok(Some(problems)) => reader.database_batch(problems),
            Ok(None) => return,
            Err(e) => reader.failed(relative, &e),
        };
        // Refusals are in the batches already.
        let _ = boundary.take_read_refusals();
        if !take(vec![last]) {
            return;
        }
    }
}

struct Reader<'a> {
    limits: Limits,
    adapter: &'a AdapterDef,
    source: &'a HistorySourceDef,
    context: &'a SourceContext,
    boundary: &'a ReadBoundary,
    /// The database, from the root.
    relative: &'a str,
}

/// What is read once for all threads.
struct Tables {
    projects: HashMap<String, String>,
    /// The agents of a thread: the driver, where it is recorded, and the provider instance.
    agents: HashMap<String, BTreeSet<(Option<String>, String)>>,
    /// The runs that have not ended, with their state.
    open_runs: HashMap<String, String>,
    instances: HashMap<String, Instance>,
}

struct Item {
    id: String,
    kind: String,
    failed: bool,
    /// Its run has not ended.
    open: bool,
    updated_at: Option<String>,
}

/// A thread that is read, before its content is.
struct Thread {
    id: String,
    agent_id: String,
    title: Option<String>,
    project_root: Option<String>,
    created_at: Option<String>,
    archived_at: Option<String>,
    model: Option<String>,
    parent: Option<String>,
    items: Vec<Item>,
    bytes: u64,
    digest: String,
}

impl Reader<'_> {
    /// None when `take` ended the reading, else what is to be said about the database.
    fn read(
        &self,
        path: &Path,
        known: &dyn Fn(&str) -> Option<SourceProvenance>,
        take: &mut dyn FnMut(Vec<ImportBatch>) -> bool,
    ) -> Result<Option<Vec<(&'static str, String)>>, ReaderError> {
        let mut problems = Vec::new();
        let snapshot = open_live_sqlite(self.boundary, path)?;
        let conn = &snapshot.conn;
        if !check_schema(conn, snapshot.main_len)? {
            return Ok(Some(problems));
        }
        // After the database, so that an instance the database names is in the settings already.
        let instances = match read_instances(self.boundary, &path.with_file_name("settings.json")) {
            Ok(found) => found,
            Err(why) => {
                problems.push(("settings", why));
                HashMap::new()
            }
        };
        let tables = Tables { instances, ..read_tables(conn)? };
        let ids: Vec<String> = conn
            .prepare(&format!("SELECT thread_id FROM {THREADS} WHERE deleted_at IS NULL ORDER BY thread_id LIMIT ?1"))
            .and_then(|mut s| s.query_map([MAX_THREADS as i64 + 1], |r| r.get(0))?.collect())
            .map_err(damaged)?;
        if ids.len() > MAX_THREADS {
            problems.push(("partial", format!("only the first {MAX_THREADS} threads were read")));
        }

        let (mut rows, mut bytes) = (0u64, 0u64);
        let (mut part, mut part_bytes) = (Vec::new(), 0u64);
        for (index, id) in ids.iter().take(MAX_THREADS).enumerate() {
            if read_stopped() {
                return Ok(None);
            }
            if rows >= self.limits.run_rows || bytes >= self.limits.run_bytes {
                let left = ids.len().min(MAX_THREADS) - index;
                problems.push(("partial", format!("{left} threads are left for the next import")));
                break;
            }
            let source_path = format!("{}#{}", self.relative, path_part(id));
            // Unchanged threads do not count, or those behind them would never have their turn.
            let mut looked_at = 0;
            let batch = match self.thread(conn, &tables, id, &mut looked_at) {
                Ok(None) => continue,
                Ok(Some(thread)) => {
                    let provenance = shared::make_provenance(
                        self.context, self.adapter, self.source, &source_path, 0, 1, &thread.digest,
                    );
                    let accepted = known(&provenance.key()).filter(|old| {
                        old.checkpoint.digest == thread.digest && old.adapter_version == provenance.adapter_version
                    });
                    if let Some(old) = accepted {
                        batch_of(old, Vec::new())
                    } else {
                        rows += looked_at;
                        bytes += thread.bytes;
                        part_bytes += thread.bytes;
                        match self.content(conn, thread, &provenance) {
                            Ok(None) => continue,
                            Ok(Some(session)) => batch_of(provenance, vec![session]),
                            Err(e) => self.failed(&source_path, &e),
                        }
                    }
                }
                // This thread is reported, the others are read.
                Err(e) => {
                    rows += looked_at;
                    self.failed(&source_path, &e)
                }
            };
            part.push(batch);
            if part.len() >= self.limits.part_threads || part_bytes >= self.limits.part_bytes {
                part_bytes = 0;
                if !take(std::mem::take(&mut part)) {
                    return Ok(None);
                }
            }
        }
        Ok((part.is_empty() || take(part)).then_some(problems))
    }

    /// What is known about a thread without its content. None for a thread that is not read.
    fn thread(
        &self,
        conn: &Connection,
        tables: &Tables,
        id: &str,
        rows: &mut u64,
    ) -> Result<Option<Thread>, ReaderError> {
        let Some(agent) = tables.agents.get(id).and_then(|used| agent_of(used, &tables.instances)) else {
            return Ok(None);
        };
        let agent_id = agent.unwrap_or(&self.adapter.id).to_string();
        let sql = format!(
            "SELECT project_id, title, created_at, archived_at, \
             CASE WHEN octet_length(payload_json) <= {MAX_RECORD_BYTES} THEN payload_json END \
             FROM {THREADS} WHERE thread_id = ?1"
        );
        type Record = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
        let (project, title, created_at, archived_at, payload): Record = conn
            .prepare_cached(&sql)
            .and_then(|mut s| s.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))))
            .map_err(damaged)?;
        let payload: Value = payload
            .and_then(|p| serde_json::from_str(&p).ok())
            .filter(|p: &Value| text(p, "id") == Some(id))
            .ok_or_else(|| ReaderError::Parse("the record of the thread cannot be read".into()))?;
        // Moved here from T3 Code's first version or from another computer. Which agents wrote the earlier
        // messages is not recorded, so they may be ones that Armillary reads.
        if text(&payload, "historyOrigin") == Some("v1_import") {
            return Ok(None);
        }

        let mut thread = Thread {
            id: id.to_string(),
            agent_id,
            title: title.filter(|t| !t.trim().is_empty()),
            project_root: project.and_then(|p| tables.projects.get(&p).cloned()),
            created_at,
            archived_at,
            // The selection is an object; early versions stored the model alone.
            model: payload
                .pointer("/modelSelection/model")
                .or_else(|| payload.get("modelSelection"))
                .and_then(Value::as_str)
                .map(str::to_string),
            // A fork stands for itself. Only a subagent's thread belongs to another one.
            parent: payload
                .get("lineage")
                .filter(|l| text(l, "relationshipToParent") == Some("subagent"))
                .and_then(|l| text(l, "parentThreadId"))
                .map(str::to_string),
            items: Vec::new(),
            bytes: 0,
            digest: String::new(),
        };
        let mut marks = json!([
            READING, thread.agent_id, thread.title, thread.project_root, thread.created_at,
            thread.archived_at, thread.model, thread.parent
        ])
        .to_string();

        // The length of the content is in the row's header, so nothing of the content is read here.
        let sql = format!(
            "SELECT turn_item_id, run_id, ordinal, type, status, updated_at, octet_length(payload_json) \
             FROM {ITEMS} WHERE thread_id = ?1 AND type IN ({ITEM_TYPES}) ORDER BY ordinal, turn_item_id"
        );
        let mut statement = conn.prepare_cached(&sql).map_err(damaged)?;
        let mut found = statement.query([id]).map_err(damaged)?;
        let mut seen = 0u64;
        while let Some(row) = found.next().map_err(damaged)? {
            seen += 1;
            *rows += 1;
            if seen > self.limits.thread_rows {
                return Err(ReaderError::Limit(format!("too many records (over {})", self.limits.thread_rows)));
            }
            type Row = (String, Option<String>, i64, String, String, Option<String>, i64);
            let (item, run, ordinal, kind, status, updated_at, length): Row = (|| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
            })()
            .map_err(damaged)?;
            // A message that waits in the queue was not sent. Anything else that still runs is read when it
            // is done: an answer is stored again and again while it is written.
            let run_state = run.as_deref().map(|r| tables.open_runs.get(r).map(String::as_str));
            let runs = matches!(status.as_str(), "pending" | "running" | "waiting") && run_state != Some(None);
            if run_state == Some(Some("queued")) || (runs && kind != "user_message") {
                continue;
            }
            thread.bytes += length.max(0) as u64;
            if thread.bytes > self.limits.thread_bytes {
                return Err(ReaderError::Limit(format!("thread exceeds {} bytes", self.limits.thread_bytes)));
            }
            let open = !matches!(run_state, Some(None));
            marks.push_str(&json!([item, run, ordinal, kind, status, updated_at, length, open]).to_string());
            thread.items.push(Item { id: item, kind, failed: status == "failed", open, updated_at });
        }
        if thread.items.is_empty() {
            return Ok(None);
        }
        thread.digest = digest(marks.as_bytes());
        Ok(Some(thread))
    }

    /// The thread with its messages. None when there are none.
    fn content(
        &self,
        conn: &Connection,
        thread: Thread,
        provenance: &SourceProvenance,
    ) -> Result<Option<NormalizedSession>, ReaderError> {
        let time = |t: &Option<String>| t.as_ref().and_then(|t| parse_timestamp(&json!(t), Some("iso8601")));
        let session_id = normalized_session_id(&provenance.store.id, Some(&thread.id), &provenance.source_path);
        let started_at = time(&thread.created_at);
        let mut messages: Vec<Message> = Vec::new();
        let mut statement = conn
            .prepare_cached(&format!("SELECT thread_id, payload_json FROM {ITEMS} WHERE turn_item_id = ?1"))
            .map_err(damaged)?;
        for item in &thread.items {
            let (owner, payload): (String, String) = statement
                .query_row([&item.id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(damaged)?
                .ok_or_else(|| ReaderError::Parse("a message of the thread is missing".into()))?;
            let value = serde_json::from_str::<Value>(&payload)
                .ok()
                .filter(|v| owner == thread.id && text(v, "id") == Some(&item.id))
                .ok_or_else(|| ReaderError::Parse("a message of the thread cannot be read".into()))?;
            // Still being written. When it is done it has another time of change, and so has the checkpoint.
            if item.open && value.get("streaming") == Some(&Value::Bool(true)) {
                continue;
            }
            let blocks = blocks_of(item, &value);
            if blocks.is_empty() {
                continue;
            }
            let seq = messages.len() as u32 + 1;
            messages.push(Message {
                id: normalized_message_id(&session_id, Some(&item.id), &provenance.key(), provenance.generation, seq),
                session_id: session_id.clone(),
                native_id: Some(item.id.clone()),
                seq,
                role: if item.kind == "user_message" { "user" } else { "assistant" }.into(),
                at: value
                    .get("startedAt")
                    .and_then(|t| parse_timestamp(t, Some("iso8601")))
                    .or_else(|| time(&item.updated_at))
                    .or(started_at),
                blocks,
            });
        }
        if messages.is_empty() {
            return Ok(None);
        }
        // To archive a thread is the only way to say that it is over. That a run ended is not.
        let archived_at = time(&thread.archived_at);
        let status = if thread.archived_at.is_some() { "completed" } else { "unknown" };
        let mut session = Session {
            agent_id: thread.agent_id,
            installation_id: self.context.installation_id.clone(),
            native_id: Some(thread.id),
            provenance: provenance.clone(),
            project_root: thread.project_root,
            title: thread.title,
            started_at,
            ended_at: archived_at,
            model: thread.model,
            status: status.into(),
            completion: completion_from_native(status, archived_at, "thread archived in T3 Code"),
            turns: messages.iter().filter(|m| m.role == "user").count() as u32,
            usage: Usage::default(),
            parent_id: thread
                .parent
                .as_deref()
                .map(|p| normalized_session_id(&provenance.store.id, Some(p), &provenance.source_path)),
            native_parent_id: thread.parent,
            id: session_id,
        };
        drop_impossible_end(&mut session);
        Ok(Some(NormalizedSession { session, messages }))
    }

    fn failed(&self, relative: &str, error: &ReaderError) -> ImportBatch {
        shared::failed_file_batch(self.adapter, self.source, self.context, relative, error)
    }

    fn database_batch(&self, problems: Vec<(&'static str, String)>) -> ImportBatch {
        let mark = digest(READING.as_bytes());
        let provenance = shared::make_provenance(
            self.context, self.adapter, self.source, self.relative, 0, 1, &mark,
        );
        let key = provenance.key();
        let mut batch = batch_of(provenance, Vec::new());
        if !problems.is_empty() {
            batch.read_status = ReadStatus::Failed;
            batch.diagnostics = problems
                .into_iter()
                .map(|(code, message)| ImportDiagnostic {
                    source_key: key.clone(),
                    code: code.into(),
                    message: format!("{}: {message}", self.relative),
                    retryable: true,
                })
                .collect();
        }
        batch
    }
}

fn batch_of(source: SourceProvenance, sessions: Vec<NormalizedSession>) -> ImportBatch {
    ImportBatch {
        source,
        mode: ImportMode::Snapshot,
        read_status: ReadStatus::Complete,
        sessions,
        diagnostics: vec![],
        live_updates: vec![],
    }
}

/// SQLite's words for what went wrong hold no content of the database.
fn damaged(error: rusqlite::Error) -> ReaderError {
    ReaderError::Parse(format!("T3 Code database: {error}"))
}

fn text<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key)?.as_str().filter(|s| !s.is_empty())
}

/// A thread id as one part of a source path.
fn path_part(id: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':');
    id.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// False for a database that T3 Code has just made and not filled. A database of another version is an
/// error that says so: to find nothing in it would look like an empty history.
fn check_schema(conn: &Connection, main_len: u64) -> Result<bool, ReaderError> {
    let tables: BTreeSet<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(damaged)?;
    if tables.is_empty() {
        return Ok(false);
    }
    let unsupported = |what: String| {
        ReaderError::Parse(format!("this version of the T3 Code database is not supported: {what}"))
    };
    // A small database is checked whole. A large one is not read whole at each import: what is read of the
    // items comes through the index and is checked row by row.
    let large = main_len > MAX_SOURCE_BYTES;
    for (table, needed) in TABLES {
        if !tables.contains(*table) {
            return Err(unsupported(format!("no table {table}")));
        }
        let columns = table_columns(conn, table);
        if let Some(missing) = needed.iter().find(|c| !columns.contains(**c)) {
            return Err(unsupported(format!("no column {missing} in {table}")));
        }
        if !large || *table != ITEMS {
            check_table(conn, table).map_err(ReaderError::Parse)?;
        }
    }
    if large {
        // Without it every thread would read the whole table.
        let indexed: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_index_list(?1) l JOIN pragma_index_info(l.name) i \
                 WHERE l.partial = 0 AND i.seqno = 0 AND i.name = 'thread_id')",
                [ITEMS],
                |r| r.get(0),
            )
            .map_err(damaged)?;
        if !indexed {
            return Err(unsupported(format!("no index by thread in {ITEMS}")));
        }
    }
    Ok(true)
}

fn read_tables(conn: &Connection) -> Result<Tables, ReaderError> {
    let read = || -> rusqlite::Result<Tables> {
        let projects = conn
            .prepare(&format!("SELECT project_id, workspace_root FROM {PROJECTS} WHERE workspace_root IS NOT NULL"))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut agents: HashMap<String, BTreeSet<(Option<String>, String)>> = HashMap::new();
        // A run whose agent never started has no provider thread, so both tables are asked. An empty
        // instance matches nothing and leaves the thread out.
        let mut statement = conn.prepare(&format!(
            "SELECT DISTINCT thread_id, driver, ifnull(provider_instance_id, '') FROM {AGENT_THREADS} \
             WHERE thread_id IS NOT NULL \
             UNION SELECT DISTINCT thread_id, NULL, ifnull(provider_instance_id, '') FROM {RUNS}"
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            agents.entry(row.get(0)?).or_default().insert((row.get(1)?, row.get(2)?));
        }
        let open_runs = conn
            .prepare(&format!(
                "SELECT run_id, status FROM {RUNS} \
                 WHERE status IN ('preparing', 'queued', 'starting', 'running', 'waiting')"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Tables { projects, agents, open_runs, instances: HashMap::new() })
    };
    read().map_err(damaged)
}

/// A provider instance as settings.json has it: the driver, and for a registry agent its id.
struct Instance {
    driver: String,
    agent: Option<String>,
}

/// Which agent each provider instance is. Only settings.json says that for registry agents. The file
/// can also hold keys and addresses, so only the fields below are taken out of it, and an error
/// says nothing about what is in it. No file means no instance.
fn read_instances(boundary: &ReadBoundary, path: &Path) -> Result<HashMap<String, Instance>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Settings {
        #[serde(default)]
        provider_instances: HashMap<String, Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        driver: Option<String>,
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Config {
        source: Option<String>,
        agent_id: Option<String>,
    }
    let why = |what: &str| format!("settings.json {what}, so threads of registry agents were left out");
    let bytes = match boundary.read(path) {
        Ok(found) => found.bytes,
        Err(ReaderError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(_) => return Err(why("cannot be opened")),
    };
    let settings: Settings = serde_json::from_slice(&bytes).map_err(|_| why("cannot be understood"))?;
    Ok(settings
        .provider_instances
        .into_iter()
        .filter_map(|(id, entry)| {
            // A command of the user's own ("local") can be any agent.
            let agent = entry
                .config
                .filter(|c| c.source.as_deref().unwrap_or("registry") == "registry")
                .and_then(|c| c.agent_id);
            Some((id, Instance { driver: entry.driver?, agent }))
        })
        .collect())
}

/// None when the thread is not read: an agent is unknown or one that Armillary reads. Else the
/// catalogue entry of the agent, where it is one agent and has one.
fn agent_of(
    used: &BTreeSet<(Option<String>, String)>,
    instances: &HashMap<String, Instance>,
) -> Option<Option<&'static str>> {
    let mut found = BTreeSet::new();
    for (driver, instance) in used {
        let configured = instances.get(instance);
        // The provider threads name the driver of an instance; a run names only the instance.
        let recorded = driver.as_deref().or_else(|| {
            used.iter().find(|(d, i)| d.is_some() && i == instance).and_then(|(d, _)| d.as_deref())
        });
        let driver = recorded
            .or(configured.map(|c| c.driver.as_str()))
            // The default instance of a driver has the driver's name.
            .unwrap_or(instance);
        let reads = if driver == REGISTRY_DRIVER {
            let agent = configured.filter(|c| c.driver == REGISTRY_DRIVER)?.agent.as_deref()?;
            registry_agent(agent, instance)?
        } else {
            DRIVERS.iter().find(|(d, _)| *d == driver)?.1
        };
        match reads {
            Itself(_) => return None,
            Not(entry) => found.insert(entry),
        };
    }
    match found.len() {
        0 => None,
        1 => found.first().copied(),
        _ => Some(None),
    }
}

/// The registry agent of an instance. T3 Code names a new instance after its label, which is the agent's
/// name unless the user gives it another, for example `acpRegistry_devin`. When the name is that of another
/// agent, or has a word that only stands for another one, the instance was changed later, and its older
/// threads are not from the agent that is set now: unknown.
fn registry_agent(agent: &str, instance: &str) -> Option<Reads> {
    /// Words that say nothing about which agent it is.
    const COMMON: &[&str] =
        &["acp", "agent", "ai", "build", "cli", "code", "fast", "github", "google", "id", "legacy", "v"];
    let words = |s: &str| -> BTreeSet<String> {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_lowercase())
            .filter(|w| !w.is_empty() && !COMMON.contains(&w.as_str()))
            .collect()
    };
    let names = |id: &str, name: &str| -> BTreeSet<String> { words(id).into_iter().chain(words(name)).collect() };
    let plain = |s: &str| -> String {
        let letters: String = s.chars().filter(char::is_ascii_alphanumeric).collect();
        letters.trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_lowercase()
    };
    let (id, name, reads) = REGISTRY.iter().find(|(id, _, _)| *id == agent)?;
    if let Some(label) = instance.strip_prefix("acpRegistry_") {
        let is_name = |id: &str, name: &str| [id, name].iter().any(|n| plain(n) == plain(label));
        if REGISTRY.iter().any(|(id, name, other)| other != reads && is_name(id, name)) {
            return None;
        }
        let own = names(id, name);
        let label: BTreeSet<String> = words(label).difference(&own).cloned().collect();
        if REGISTRY.iter().any(|(id, name, other)| other != reads && !names(id, name).is_disjoint(&label)) {
            return None;
        }
    }
    Some(*reads)
}

fn blocks_of(item: &Item, value: &Value) -> Vec<ContentBlock> {
    let copy = |keys: &[&str]| -> Map<String, Value> {
        keys.iter()
            .filter_map(|k| Some((k.to_string(), value.get(*k).filter(|v| !v.is_null())?.clone())))
            .collect()
    };
    let call = |name: &str, input: Value, files: Vec<String>| ContentBlock::ToolCall {
        call_id: item.id.clone(),
        native_id: Some(item.id.clone()),
        name: name.into(),
        input,
        files,
    };
    let result = |output: Option<&Value>, is_error: Option<bool>| {
        output.filter(|o| !o.is_null()).map(|o| ContentBlock::ToolResult {
            call_id: item.id.clone(),
            output: without_images(o),
            is_error,
        })
    };
    let failed = item.failed.then_some(true);
    let mut blocks = Vec::new();
    match item.kind.as_str() {
        "user_message" | "assistant_message" => {
            blocks.extend(text(value, "text").map(|t| ContentBlock::Text { text: t.into() }));
            // The files stay with T3 Code; the message says that they were there.
            for attachment in value.get("attachments").and_then(Value::as_array).into_iter().flatten() {
                let name = text(attachment, "name").unwrap_or("file");
                blocks.push(ContentBlock::Text { text: format!("[attachment: {name}]") });
            }
        }
        "proposed_plan" => {
            blocks.extend(text(value, "markdown").map(|t| ContentBlock::Text { text: t.into() }));
        }
        "todo_list" => {
            let steps = value.get("steps").and_then(Value::as_array).into_iter().flatten();
            let items: Vec<_> = steps
                .filter_map(|s| {
                    Some(ChecklistItem { text: text(s, "text")?.into(), checked: text(s, "status") == Some("completed") })
                })
                .collect();
            if !items.is_empty() {
                blocks.push(ContentBlock::Checklist { items });
            }
        }
        "error" => {
            let failure = value.get("failure").unwrap_or(&Value::Null);
            blocks.push(ContentBlock::Error {
                message: text(failure, "message").unwrap_or("unknown error").into(),
                code: text(failure, "code").or(text(failure, "class")).map(str::to_string),
            });
        }
        "command_execution" => {
            let mut input = copy(&["description"]);
            input.insert("command".into(), json!(text(value, "input").unwrap_or("")));
            blocks.push(call("command_execution", Value::Object(input), Vec::new()));
            let is_error = value
                .get("outputIndicatesFailure")
                .and_then(Value::as_bool)
                .or_else(|| Some(value.get("exitCode")?.as_i64()? != 0))
                .or(failed);
            blocks.extend(result(value.get("output"), is_error));
        }
        "file_change" => {
            let changes = value.get("changes").and_then(Value::as_array).into_iter().flatten();
            let mut files: Vec<String> = Vec::new();
            for name in text(value, "fileName").into_iter().chain(changes.filter_map(|c| text(c, "path"))) {
                if !files.iter().any(|f| f == name) {
                    files.push(name.into());
                }
            }
            let path = files.first().cloned();
            let input = copy(&["fileName", "operation", "additions", "deletions", "changes"]);
            blocks.push(call("file_change", Value::Object(input), files));
            let part = |key: &str| text(value, key).map(str::to_string);
            let (before, after, diff) = (part("oldStr"), part("newStr"), part("diffStr"));
            if let Some(path) = path.filter(|_| before.is_some() || after.is_some() || diff.is_some()) {
                blocks.push(ContentBlock::Edit { path, before, after, diff });
            }
        }
        "file_search" | "web_search" => {
            blocks.push(call(&item.kind, Value::Object(copy(&["pattern", "patterns"])), Vec::new()));
            blocks.extend(result(value.get("results"), failed));
        }
        "dynamic_tool" => {
            let input = without_images(value.get("input").unwrap_or(&Value::Null));
            let mut files = Vec::new();
            extract_files_from_value(&input, &mut files);
            blocks.push(call(text(value, "toolName").unwrap_or("tool"), input, files));
            blocks.extend(result(value.get("output"), failed));
        }
        "subagent" => {
            blocks.push(call("subagent", Value::Object(copy(&["prompt", "driver", "childThreadId"])), Vec::new()));
            blocks.extend(result(value.get("result"), failed));
        }
        _ => {}
    }
    blocks
}

/// A tool can return an image as text in base64. It is of no use in the archive and can be large.
fn without_images(value: &Value) -> Value {
    const LONG: usize = 1024;
    let omitted = || json!("[image omitted]");
    match value {
        Value::String(s) if s.len() > LONG && s.starts_with("data:image/") => omitted(),
        Value::Array(all) => all.iter().map(without_images).collect(),
        Value::Object(map) => {
            let image = text(value, "type") == Some("image")
                || ["mimeType", "media_type"].iter().any(|k| text(value, k).is_some_and(|m| m.starts_with("image/")));
            let clean = |(key, inner): (&String, &Value)| {
                let long = inner.as_str().is_some_and(|s| s.len() > LONG);
                (key.clone(), if image && key == "data" && long { omitted() } else { without_images(inner) })
            };
            Value::Object(map.iter().map(clean).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables above must stay true when an importer is added: an agent that Armillary reads
    /// itself, and every importer named here, exists; an agent said not to be read has no importer.
    #[test]
    fn the_agent_tables_agree_with_the_importers() {
        let adapters = crate::builtin_adapters();
        let importer = |id: &str| adapters.iter().find(|a| a.id == id).map(|a| !a.history_sources.is_empty());
        for reads in DRIVERS.iter().map(|d| d.1).chain(REGISTRY.iter().map(|r| r.2)) {
            match reads {
                Itself(id) => assert_eq!(importer(id), Some(true), "{id} has an importer"),
                Not(Some(id)) => assert_eq!(importer(id), Some(false), "{id} is listed and has no importer"),
                Not(None) => {}
            }
        }
        // No agent with an importer is taken for one without, under its own id or name.
        for adapter in adapters.iter().filter(|a| !a.history_sources.is_empty()) {
            for (id, name, reads) in REGISTRY.iter().filter(|(_, _, r)| matches!(r, Not(_))) {
                assert!(*id != adapter.id && *name != adapter.name, "{id} is read by {} ({reads:?})", adapter.id);
            }
        }
    }

    #[test]
    fn a_renamed_instance_is_unknown() {
        assert_eq!(registry_agent("devin", "acpRegistry_devin"), Some(Not(Some("devin"))));
        assert_eq!(registry_agent("devin", "acpRegistry_devin_2"), Some(Not(Some("devin"))));
        assert_eq!(registry_agent("devin", "work"), Some(Not(Some("devin"))));
        assert_eq!(registry_agent("devin", "acpRegistry_kimi_code"), None);
        assert_eq!(registry_agent("devin", "acpRegistry_claude"), None);
        assert_eq!(registry_agent("devin", "acpRegistry_my-Claude_2"), None);
        assert_eq!(registry_agent("devin", "acpRegistry_copilot"), None);
        for label in ["grokbuild", "kimicode", "KimiCode2", "factorydroid", "fast-agent", "fast_agent_2"] {
            assert_eq!(registry_agent("devin", &format!("acpRegistry_{label}")), None, "{label}");
        }
        assert_eq!(registry_agent("devin", "acpRegistry_devin_fast_build"), Some(Not(Some("devin"))));
        assert_eq!(registry_agent("grok-build", "acpRegistry_grok_build"), Some(Not(Some("grok-build-cli"))));
        // Every agent under the name it gets by itself.
        for (id, name, reads) in REGISTRY {
            for label in [id.to_string(), name.replace(' ', "_"), format!("{name} 2")] {
                assert_eq!(registry_agent(id, &format!("acpRegistry_{label}")), Some(*reads), "{id} as {label}");
            }
        }
        assert_eq!(registry_agent("something-new", "acpRegistry_something_new"), None);
    }
}
