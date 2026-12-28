//! Frozen CF v1 model. See CONTRACT.md for identity and import rules.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const CONTRACT_VERSION: &str = "armillary.cf.v1";
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// SHA-256 of namespace, kind and UTF-8 inputs, each prefixed with a u64 BE length.
/// The complete digest is retained. No delimiters, filenames or adapter versions are implicit.
pub fn stable_id(kind: &str, inputs: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in std::iter::once(CONTRACT_VERSION)
        .chain(std::iter::once(kind))
        .chain(inputs.iter().copied())
    {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}
pub fn stable_session_id(store_id: &str, native_id: &str) -> String {
    stable_id("session", &[store_id, native_id])
}
/// File-local fallback is a separate kind, so it cannot collide with a native id.
pub fn normalized_session_id(store_id: &str, native_id: Option<&str>, source_path: &str) -> String {
    match native_id {
        Some(native) => stable_session_id(store_id, native),
        None => stable_id("session-path", &[store_id, source_path]),
    }
}
pub fn stable_message_id(session_id: &str, native_id: &str) -> String {
    stable_id("message", &[session_id, native_id])
}

/// Explicit fallback domain retains unknown native identity and the observed incarnation.
pub fn normalized_message_id(
    session_id: &str,
    native_id: Option<&str>,
    source_key: &str,
    generation: u64,
    record: u32,
) -> String {
    match native_id {
        Some(native) => stable_message_id(session_id, native),
        None => stable_id(
            "message-path",
            &[
                session_id,
                source_key,
                &generation.to_string(),
                &record.to_string(),
            ],
        ),
    }
}
pub fn normalized_usage_id(
    session_id: &str,
    native_id: Option<&str>,
    source_key: &str,
    generation: u64,
    record: u32,
) -> String {
    match native_id {
        Some(native) => stable_id("usage", &[session_id, native]),
        None => stable_id(
            "usage-path",
            &[
                session_id,
                source_key,
                &generation.to_string(),
                &record.to_string(),
            ],
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub family: String,
    pub kind: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub id: String,
    pub agent_id: String,
    pub version: Option<String>,
    pub executable_path: Option<String>,
    pub profile_id: String,
    pub store_ids: Vec<String>,
    pub paths: BTreeMap<String, String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoreIdentity {
    pub id: String,
    pub namespace: String,
    pub canonical_root: String,
    pub profile_id: String,
}
impl StoreIdentity {
    pub fn new(namespace: &str, canonical_root: &str, profile_id: &str) -> Self {
        Self {
            id: stable_id("store", &[namespace, canonical_root, profile_id]),
            namespace: namespace.into(),
            canonical_root: canonical_root.into(),
            profile_id: profile_id.into(),
        }
    }
    pub fn valid(&self) -> bool {
        !self.namespace.is_empty()
            && !self.canonical_root.is_empty()
            && !self.profile_id.is_empty()
            && self.id
                == stable_id(
                    "store",
                    &[&self.namespace, &self.canonical_root, &self.profile_id],
                )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub revision: u64,
    pub offset: u64,
    pub records: u64,
    pub digest: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceProvenance {
    pub store: StoreIdentity,
    pub source_id: String,
    pub adapter_id: String,
    pub adapter_version: String,
    /// Path relative to the canonical store root, with '/' separators.
    pub source_path: String,
    pub file_identity: String,
    /// Monotonic incarnation assigned by the importer after observed rotation.
    pub generation: u64,
    pub checkpoint: Checkpoint,
}
impl SourceProvenance {
    /// Source identity is independent of the UI surface and adapter version.
    pub fn key(&self) -> String {
        stable_id("source", &[&self.store.id, &self.source_path])
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageSemantics {
    Unknown,
    Cumulative,
    Delta,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageObservation {
    pub event_id: String,
    pub semantics: UsageSemantics,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub at: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub semantics: UsageSemantics,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub observations: Vec<UsageObservation>,
}
impl Default for Usage {
    fn default() -> Self {
        Self {
            semantics: UsageSemantics::Unknown,
            input_tokens: None,
            output_tokens: None,
            observations: vec![],
        }
    }
}
impl Usage {
    pub fn from_observations(observations: Vec<UsageObservation>) -> Result<Self, String> {
        let mut unique = Vec::<UsageObservation>::new();
        let mut seen = std::collections::BTreeMap::<String, usize>::new();
        for o in observations {
            if o.event_id.is_empty()
                || o.input_tokens.is_some_and(|v| v > MAX_SAFE_INTEGER)
                || o.output_tokens.is_some_and(|v| v > MAX_SAFE_INTEGER)
                || o.at.is_some_and(|t| t.unsigned_abs() > MAX_SAFE_INTEGER)
            {
                return Err("invalid usage observation".into());
            }
            if let Some(index) = seen.get(&o.event_id) {
                if unique[*index] != o {
                    return Err(format!("conflicting usage event {}", o.event_id));
                }
            } else {
                seen.insert(o.event_id.clone(), unique.len());
                unique.push(o);
            }
        }
        let semantics = unique
            .first()
            .map(|o| o.semantics)
            .unwrap_or(UsageSemantics::Unknown);
        let mixed = unique.iter().any(|o| o.semantics != semantics);
        let sum = |input: bool| -> Result<Option<u64>, String> {
            if mixed || semantics == UsageSemantics::Unknown {
                return Ok(None);
            }
            let values = unique.iter().filter_map(|o| {
                if input {
                    o.input_tokens
                } else {
                    o.output_tokens
                }
            });
            let mut total = None;
            for v in values {
                if v > MAX_SAFE_INTEGER {
                    return Err("usage exceeds JSON safe integer range".into());
                }
                total = Some(match semantics {
                    UsageSemantics::Cumulative => v,
                    UsageSemantics::Delta => total
                        .unwrap_or(0_u64)
                        .checked_add(v)
                        .filter(|v| *v <= MAX_SAFE_INTEGER)
                        .ok_or("usage overflow")?,
                    UsageSemantics::Unknown => unreachable!(),
                });
            }
            Ok(total)
        };
        Ok(Self {
            semantics: if mixed {
                UsageSemantics::Unknown
            } else {
                semantics
            },
            input_tokens: sum(true)?,
            output_tokens: sum(false)?,
            observations: unique,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub kind: String,
    pub detail: String,
    pub native_event_id: Option<String>,
    pub at: Option<i64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Unknown,
    Low,
    Medium,
    High,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LiveState {
    Unknown,
    Working,
    Waiting,
    Idle,
    Done,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub started_at: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Live {
    pub session_id: String,
    pub state: LiveState,
    pub since: Option<i64>,
    pub observed_at: i64,
    pub evidence: Vec<Evidence>,
    pub confidence: Confidence,
    pub process: Option<ProcessIdentity>,
    pub expires_at: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveAction {
    Preserve,
    Update { value: Live },
    Remove { evidence: Evidence },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveMutation {
    pub session_id: String,
    pub action: LiveAction,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChecklistItem {
    pub text: String,
    pub checked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Code {
        code: String,
        language: Option<String>,
    },
    ToolCall {
        call_id: String,
        native_id: Option<String>,
        name: String,
        input: Value,
        files: Vec<String>,
    },
    ToolResult {
        call_id: String,
        output: Value,
        is_error: Option<bool>,
    },
    Edit {
        path: String,
        before: Option<String>,
        after: Option<String>,
        diff: Option<String>,
    },
    Checklist {
        items: Vec<ChecklistItem>,
    },
    Error {
        message: String,
        code: Option<String>,
    },
    Attachment {
        reference: String,
        mime_type: Option<String>,
        label: Option<String>,
    },
}
/// Remove the base64 data of the `image` and `document` parts of a content list, and say whether there was any. A
/// document can hold a content list of its own, with text and images, in its source.
pub fn drop_inline_data(content: &mut Value) -> bool {
    let mut dropped = false;
    for part in content.as_array_mut().into_iter().flatten() {
        if !matches!(part.get("type").and_then(Value::as_str), Some("image" | "document")) {
            continue;
        }
        let Some(source) = part.get_mut("source").and_then(Value::as_object_mut) else { continue };
        match source.get("type").and_then(Value::as_str) {
            Some("base64") => dropped |= source.remove("data").is_some(),
            Some("content") => dropped |= source.get_mut("content").is_some_and(drop_inline_data),
            _ => {}
        }
    }
    dropped
}

// Keep the words in JSON keys and values, not the escape letters introduced by serialization.
fn tool_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(tool_text).collect::<Vec<_>>().join(" "),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| format!("{key} {}", tool_text(value)))
            .collect::<Vec<_>>()
            .join(" "),
        other => other.to_string(),
    }
}

// Codex stores function arguments as one JSON string. Take the words out of that envelope only,
// never out of strings inside it. serde_json also rejects nesting beyond its depth limit.
fn tool_input_text(input: &Value) -> String {
    if let Value::String(text) = input {
        if text.len() <= 1024 * 1024
            && text.trim_start().starts_with(['{', '['])
            && serde_json::from_str::<Value>(text).is_ok()
        {
            return json_words(text);
        }
    }
    tool_text(input)
}

/// The words of a valid JSON text: its strings decoded, and its numbers as they were written. A parsed number would
/// lose that: 19.90 becomes 19.9, and a long id becomes another one.
fn json_words(json: &str) -> String {
    let mut words = Vec::new();
    let mut rest = json;
    while let Some(start) = rest.find(|c: char| !c.is_ascii_whitespace() && !"{}[]:,".contains(c)) {
        rest = &rest[start..];
        let is_string = rest.starts_with('"');
        let len = if is_string {
            let mut escaped = false;
            rest.bytes()
                .skip(1)
                .position(|b| {
                    let ends = b == b'"' && !escaped;
                    escaped = b == b'\\' && !escaped;
                    ends
                })
                .map_or(rest.len(), |end| end + 2)
        } else {
            rest.find(|c: char| c.is_ascii_whitespace() || "]},".contains(c)).unwrap_or(rest.len())
        };
        let (word, after) = rest.split_at(len);
        words.push(match serde_json::from_str::<String>(word) {
            Ok(text) if is_string => text,
            _ => word.to_string(),
        });
        rest = after;
    }
    words.join(" ")
}

impl ContentBlock {
    pub fn search_text(&self) -> String {
        match self {
            Self::Text { text } => text.clone(),
            Self::Code { code, .. } => code.clone(),
            Self::ToolCall {
                name, input, files, ..
            } => format!("{} {} {}", name, tool_input_text(input), files.join(" ")),
            Self::ToolResult { output, .. } => tool_text(output),
            Self::Edit {
                path,
                before,
                after,
                diff,
            } => format!(
                "{} {} {} {}",
                path,
                before.as_deref().unwrap_or(""),
                after.as_deref().unwrap_or(""),
                diff.as_deref().unwrap_or("")
            ),
            Self::Checklist { items } => items
                .iter()
                .map(|i| i.text.clone())
                .collect::<Vec<_>>()
                .join("\n"),
            Self::Error { message, code } => {
                format!("{} {}", message, code.as_deref().unwrap_or(""))
            }
            Self::Attachment {
                reference, label, ..
            } => format!("{} {}", reference, label.as_deref().unwrap_or("")),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub native_id: Option<String>,
    pub seq: u32,
    pub role: String,
    pub at: Option<i64>,
    pub blocks: Vec<ContentBlock>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub agent_id: String,
    pub installation_id: Option<String>,
    pub native_id: Option<String>,
    pub provenance: SourceProvenance,
    pub project_root: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub model: Option<String>,
    pub status: String,
    pub completion: Option<Evidence>,
    pub turns: u32,
    pub usage: Usage,
    pub parent_id: Option<String>,
    pub native_parent_id: Option<String>,
}

impl Session {
    /// For agents that scan an entire directory, prefer the usual transcript
    /// location over a backup. Cline can continue an extension task in sessions.
    pub fn transcript_priority(&self) -> u8 {
        let Some(id) = self.native_id.as_deref() else { return 0 };
        let path = &self.provenance.source_path;
        // macOS opens a folder by any letter case, and a copied one can come back with another.
        let mut parts = path.split('/').enumerate().map(|(at, part)| match at {
            0 if part.eq_ignore_ascii_case("sessions") => "sessions",
            0 if part.eq_ignore_ascii_case("tasks") => "tasks",
            _ => part,
        });
        let (first, second, third) = (parts.next(), parts.next(), parts.next());
        if parts.next().is_some() {
            return 0;
        }
        match (self.provenance.adapter_id.as_str(), first, second, third) {
            ("cline", Some("sessions"), Some(folder), Some(_)) if folder == id => 2,
            ("cline" | "roo-code" | "kilo-code", Some("tasks"), Some(folder), Some(_))
                if folder == id => 1,
            ("continue", Some("sessions"), Some(file), None) | ("continue", Some(file), None, None)
                if file.strip_suffix(".json") == Some(id) => 1,
            _ => 0,
        }
    }
}

/// Whether a Cline session goes on where a task ended, as far as the shorter of the two goes. Cline gives the
/// messages new IDs and times then, so only the words count. Only the final assistant text of the task may
/// have grown: a second tool call, a changed prompt or a different reply is another conversation.
pub fn session_continues_task(task: &[Message], session: &[Message]) -> bool {
    task.iter().zip(session).enumerate().all(|(i, (a, b))| {
        let finished = i + 1 == task.len()
            && a.role == "assistant"
            && matches!((&a.blocks[..], &b.blocks[..]),
                ([ContentBlock::Text { text: start }], [ContentBlock::Text { text }]) if text.starts_with(start));
        a.seq == b.seq && a.role == b.role && (a.blocks == b.blocks || finished)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NormalizedSession {
    pub session: Session,
    pub messages: Vec<Message>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReadStatus {
    Complete,
    Incomplete,
    Failed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImportMode {
    Snapshot,
    Append { from: Checkpoint },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportDiagnostic {
    pub source_key: String,
    pub code: String,
    pub message: String,
    pub retryable: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportBatch {
    pub source: SourceProvenance,
    pub mode: ImportMode,
    pub read_status: ReadStatus,
    pub sessions: Vec<NormalizedSession>,
    pub diagnostics: Vec<ImportDiagnostic>,
    pub live_updates: Vec<LiveMutation>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmedSourceDeletion {
    pub source: SourceProvenance,
    pub evidence: Evidence,
}
/// Schema generation entry point. This is a type catalogue, not an API response.
#[derive(JsonSchema)]
pub struct Contract {
    pub agent: Agent,
    pub install: Install,
    pub batch: ImportBatch,
    pub deletion: ConfirmedSourceDeletion,
}

pub fn schema_json() -> Value {
    serde_json::to_value(schemars::schema_for!(Contract)).expect("schema serializes")
}
