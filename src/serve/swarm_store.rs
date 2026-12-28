//! Per-note in-memory Swarm state backed by append-only JSONL files.
//!
//! Storage layout:
//!   `<data_dir>/notes/<note_id>/swarms/<swarm_id>.jsonl`
//!
//! Completely isolated from the main SQLite `ChatDb` so high-activity notebooks
//! never contend on `ChatDb`'s single `Arc<Mutex<Connection>>`.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::SwarmConfig;

/// Maximum inline message content bytes before callers should reference an artifact instead.
pub const MAX_SWARM_MESSAGE_BYTES: usize = 16 * 1024;

/// Lifecycle status of a Swarm run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmStatus {
    Running,
    Done,
    Cancelled,
    Failed,
    Interrupted,
}

impl SwarmStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// Sender category for a message posted to a Swarm board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmSenderType {
    Human,
    CloudAi,
    RemoteAgent,
    McpAgent,
    System,
}

/// Semantic category for a Swarm board message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmMessageKind {
    Brief,
    Update,
    Question,
    Review,
    Handoff,
    Final,
}

/// Lifecycle status of a Swarm task assigned to a Remote Agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmTaskStatus {
    Queued,
    Running,
    Done,
    Error,
    Timeout,
    Cancelled,
}

impl SwarmTaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Error | Self::Timeout | Self::Cancelled
        )
    }

    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

/// Persistent task record tracked inside a Swarm run JSONL file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmTaskRecord {
    pub task_id: String,
    pub swarm_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    pub agent_name: String,
    pub caller: String,
    pub status: SwarmTaskStatus,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_ref: Option<String>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default = "default_task_depth")]
    pub depth: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_chain: Vec<String>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

fn default_task_depth() -> usize {
    1
}

/// Summary metadata for a Swarm run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMeta {
    pub id: String,
    pub note_id: String,
    pub session_id: String,
    pub root_caller: String,
    pub goal: String,
    pub status: SwarmStatus,
    pub max_depth: usize,
    pub max_tasks: usize,
    pub token_budget: u64,
    pub tokens_used: u64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub task_count: usize,
    #[serde(default)]
    pub active_task_count: usize,
    #[serde(default)]
    pub archived: bool,
}

/// A single structured entry on a Swarm message board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMessage {
    pub swarm_id: String,
    pub seq: u64,
    pub sender_type: SwarmSenderType,
    pub sender_name: String,
    pub recipient: String,
    pub kind: SwarmMessageKind,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_ref: Option<String>,
    pub created_at: i64,
}

/// One JSONL record persisted in `<swarm_id>.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case")]
pub enum SwarmJournalRecord {
    Meta(SwarmMeta),
    Message(SwarmMessage),
    Task(SwarmTaskRecord),
    Status {
        status: SwarmStatus,
        tokens_used: u64,
        updated_at: i64,
    },
    Archived {
        archived: bool,
        updated_at: i64,
    },
}

/// In-memory view of a single Swarm run (meta + ordered messages + tasks).
#[derive(Debug, Clone)]
pub struct SwarmEntry {
    pub meta: SwarmMeta,
    pub messages: Vec<SwarmMessage>,
    pub tasks: Vec<SwarmTaskRecord>,
    pub next_seq: u64,
}

/// Parameters for creating a new Swarm run.
pub struct CreateSwarmParams<'a> {
    pub id: String,
    pub note_id: &'a str,
    pub session_id: &'a str,
    pub root_caller: &'a str,
    pub goal: &'a str,
    pub cfg: &'a SwarmConfig,
}

/// Parameters for posting a message to a Swarm board.
pub struct PostMessageParams<'a> {
    pub swarm_id: &'a str,
    pub sender_type: SwarmSenderType,
    pub sender_name: &'a str,
    pub recipient: &'a str,
    pub kind: SwarmMessageKind,
    pub content: &'a str,
    pub artifact_ref: Option<String>,
}

/// Per-note Swarm store holding in-memory runs backed by JSONL files on disk.
#[derive(Debug, Default)]
pub struct NoteSwarmStore {
    dir: Option<PathBuf>,
    swarms: HashMap<String, SwarmEntry>,
    loaded: bool,
}

/// Current Unix timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Validate a `swarm_id` before using it in a filesystem path.
pub fn validate_swarm_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("Invalid swarm_id length".to_string());
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Invalid swarm_id characters".to_string());
    }
    Ok(())
}

/// Generate a compact, URL/filesystem-safe Swarm ID (12 hex chars).
pub fn generate_swarm_id() -> String {
    let raw = crate::serve::oauth::generate_session_id();
    let filtered: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect();
    if filtered.is_empty() {
        format!("sw{}", now_unix_secs())
    } else {
        filtered
    }
}

/// Truncate UTF-8 text cleanly to at most `max_bytes` bytes without splitting a char.
fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = input[..end].to_string();
    out.push_str("\n...(truncated)");
    out
}

fn swarm_file_path(dir: &Path, swarm_id: &str) -> PathBuf {
    dir.join(format!("{}.jsonl", swarm_id))
}

fn append_record(
    dir: Option<&Path>,
    swarm_id: &str,
    rec: &SwarmJournalRecord,
) -> Result<(), String> {
    let Some(dir) = dir else {
        return Ok(());
    };
    fs::create_dir_all(dir).map_err(|e| format!("Failed to create swarms dir: {}", e))?;
    let path = swarm_file_path(dir, swarm_id);
    let mut line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open swarm log: {}", e))?;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("Failed to append swarm log: {}", e))?;
    Ok(())
}

fn replay_swarm_file(path: &Path) -> Option<SwarmEntry> {
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut meta: Option<SwarmMeta> = None;
    let mut messages: Vec<SwarmMessage> = Vec::new();
    let mut tasks_by_id: HashMap<String, SwarmTaskRecord> = HashMap::new();
    let mut task_order: Vec<String> = Vec::new();
    let mut max_seq: u64 = 0;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<SwarmJournalRecord>(trimmed) else {
            continue;
        };
        match rec {
            SwarmJournalRecord::Meta(m) => meta = Some(m),
            SwarmJournalRecord::Message(msg) => {
                if msg.seq > max_seq {
                    max_seq = msg.seq;
                }
                messages.push(msg);
            }
            SwarmJournalRecord::Task(task) => {
                if !tasks_by_id.contains_key(&task.task_id) {
                    task_order.push(task.task_id.clone());
                }
                tasks_by_id.insert(task.task_id.clone(), task);
            }
            SwarmJournalRecord::Status {
                status,
                tokens_used,
                updated_at,
            } => {
                if let Some(ref mut m) = meta {
                    m.status = status;
                    m.tokens_used = tokens_used;
                    m.updated_at = updated_at;
                }
            }
            SwarmJournalRecord::Archived { archived, .. } => {
                if let Some(ref mut m) = meta {
                    m.archived = archived;
                }
            }
        }
    }

    let mut meta = meta?;
    let tasks: Vec<SwarmTaskRecord> = task_order
        .into_iter()
        .filter_map(|id| tasks_by_id.remove(&id))
        .collect();
    meta.message_count = messages.len();
    meta.task_count = tasks.len();
    meta.active_task_count = tasks.iter().filter(|t| t.status.is_active()).count();
    Some(SwarmEntry {
        meta,
        messages,
        tasks,
        next_seq: max_seq + 1,
    })
}

impl NoteSwarmStore {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            swarms: HashMap::new(),
            loaded: false,
        }
    }

    /// Ensure the backing directory is configured (for lazily-wired `NoteRoom` instances).
    pub fn set_dir(&mut self, dir: PathBuf) {
        if self.dir.as_deref() != Some(dir.as_path()) {
            self.dir = Some(dir);
            self.loaded = false;
        }
    }

    /// Load existing JSONL files once. Any run left in `Running` status from a previous
    /// server process is marked `Interrupted` and persisted cleanly.
    pub fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        let now = now_unix_secs();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(mut swarm) = replay_swarm_file(&path) else {
                continue;
            };
            if self.swarms.contains_key(&swarm.meta.id) {
                continue;
            }
            if swarm.meta.status == SwarmStatus::Running {
                swarm.meta.status = SwarmStatus::Interrupted;
                swarm.meta.updated_at = now;
                for task in &mut swarm.tasks {
                    if task.status.is_active() {
                        task.status = SwarmTaskStatus::Cancelled;
                        task.summary = "Interrupted by server restart".to_string();
                        task.finished_at = Some(now);
                        let _ = append_record(
                            Some(&dir),
                            &swarm.meta.id,
                            &SwarmJournalRecord::Task(task.clone()),
                        );
                    }
                }
                swarm.meta.active_task_count = 0;
                let _ = append_record(
                    Some(&dir),
                    &swarm.meta.id,
                    &SwarmJournalRecord::Status {
                        status: SwarmStatus::Interrupted,
                        tokens_used: swarm.meta.tokens_used,
                        updated_at: now,
                    },
                );
            }
            self.swarms.insert(swarm.meta.id.clone(), swarm);
        }
    }

    /// Create a new Swarm run after enforcing per-session, per-user, and per-note limits.
    pub fn create_swarm(&mut self, params: CreateSwarmParams<'_>) -> Result<SwarmMeta, String> {
        self.ensure_loaded();
        validate_swarm_id(&params.id)?;
        if !params.cfg.enabled {
            return Err("Swarm mode is disabled in [notes.swarm]".to_string());
        }
        if self.swarms.contains_key(&params.id) {
            return Err(format!("Swarm '{}' already exists", params.id));
        }

        let active_in_note = self
            .swarms
            .values()
            .filter(|e| e.meta.status.is_active())
            .count();
        if active_in_note >= params.cfg.max_concurrent_per_note {
            return Err(format!(
                "Too many active swarms in this notebook (limit: {})",
                params.cfg.max_concurrent_per_note
            ));
        }

        let active_for_user = self
            .swarms
            .values()
            .filter(|e| e.meta.status.is_active() && e.meta.root_caller == params.root_caller)
            .count();
        if active_for_user >= params.cfg.max_concurrent_per_user_per_note {
            return Err(format!(
                "Too many active swarms for '{}' in this notebook (limit: {})",
                params.root_caller, params.cfg.max_concurrent_per_user_per_note
            ));
        }

        let active_in_session = self
            .swarms
            .values()
            .filter(|e| e.meta.status.is_active() && e.meta.session_id == params.session_id)
            .count();
        if active_in_session >= params.cfg.max_concurrent_per_session {
            return Err(format!(
                "An active swarm is already running in session '{}' (limit: {})",
                params.session_id, params.cfg.max_concurrent_per_session
            ));
        }

        let now = now_unix_secs();
        let meta = SwarmMeta {
            id: params.id.clone(),
            note_id: params.note_id.to_string(),
            session_id: params.session_id.to_string(),
            root_caller: params.root_caller.to_string(),
            goal: params.goal.trim().to_string(),
            status: SwarmStatus::Running,
            max_depth: params.cfg.max_depth,
            max_tasks: params.cfg.max_tasks_per_swarm,
            token_budget: params.cfg.default_token_budget,
            tokens_used: 0,
            created_at: now,
            updated_at: now,
            message_count: 0,
            task_count: 0,
            active_task_count: 0,
            archived: false,
        };
        append_record(
            self.dir.as_deref(),
            &meta.id,
            &SwarmJournalRecord::Meta(meta.clone()),
        )?;
        self.swarms.insert(
            meta.id.clone(),
            SwarmEntry {
                meta: meta.clone(),
                messages: Vec::new(),
                tasks: Vec::new(),
                next_seq: 1,
            },
        );
        Ok(meta)
    }

    /// Append a structured message to an existing Swarm board.
    pub fn post_message(&mut self, params: PostMessageParams<'_>) -> Result<SwarmMessage, String> {
        self.ensure_loaded();
        let entry = self
            .swarms
            .get_mut(params.swarm_id)
            .ok_or_else(|| format!("Swarm '{}' not found", params.swarm_id))?;
        let seq = entry.next_seq;
        entry.next_seq += 1;
        let now = now_unix_secs();
        let msg = SwarmMessage {
            swarm_id: params.swarm_id.to_string(),
            seq,
            sender_type: params.sender_type,
            sender_name: params.sender_name.to_string(),
            recipient: if params.recipient.trim().is_empty() {
                "*".to_string()
            } else {
                params.recipient.trim().to_string()
            },
            kind: params.kind,
            content: truncate_utf8_bytes(params.content, MAX_SWARM_MESSAGE_BYTES),
            artifact_ref: params.artifact_ref.filter(|s| !s.trim().is_empty()),
            created_at: now,
        };
        append_record(
            self.dir.as_deref(),
            params.swarm_id,
            &SwarmJournalRecord::Message(msg.clone()),
        )?;
        entry.messages.push(msg.clone());
        entry.meta.message_count = entry.messages.len();
        entry.meta.updated_at = now;
        Ok(msg)
    }

    /// Update a Swarm's lifecycle status and token counter.
    pub fn update_status(
        &mut self,
        swarm_id: &str,
        status: SwarmStatus,
        add_tokens: u64,
    ) -> Result<SwarmMeta, String> {
        self.ensure_loaded();
        let entry = self
            .swarms
            .get_mut(swarm_id)
            .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
        let now = now_unix_secs();
        entry.meta.status = status;
        entry.meta.tokens_used = entry.meta.tokens_used.saturating_add(add_tokens);
        entry.meta.updated_at = now;
        append_record(
            self.dir.as_deref(),
            swarm_id,
            &SwarmJournalRecord::Status {
                status,
                tokens_used: entry.meta.tokens_used,
                updated_at: now,
            },
        )?;
        Ok(entry.meta.clone())
    }

    /// Mark all finished (non-active) Swarms for `session_id` as archived so they no longer
    /// reappear as inline cards in the chat view while remaining accessible in Swarm Board.
    /// Returns the updated `SwarmMeta` entries that transitioned to archived.
    pub fn archive_session_swarms(&mut self, session_id: &str) -> Vec<SwarmMeta> {
        self.ensure_loaded();
        let now = now_unix_secs();
        let targets: Vec<String> = self
            .swarms
            .iter()
            .filter(|(_, e)| {
                e.meta.session_id == session_id && !e.meta.archived && !e.meta.status.is_active()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut updated = Vec::with_capacity(targets.len());
        for id in targets {
            let _ = append_record(
                self.dir.as_deref(),
                &id,
                &SwarmJournalRecord::Archived {
                    archived: true,
                    updated_at: now,
                },
            );
            if let Some(entry) = self.swarms.get_mut(&id) {
                entry.meta.archived = true;
                updated.push(entry.meta.clone());
            }
        }
        updated
    }

    /// Return Swarm metadata by ID.
    pub fn get_meta(&mut self, swarm_id: &str) -> Option<SwarmMeta> {
        self.ensure_loaded();
        self.swarms.get(swarm_id).map(|e| e.meta.clone())
    }

    /// List all Swarms in this note (active first, then newest `updated_at`).
    pub fn list_swarms(&mut self) -> Vec<SwarmMeta> {
        self.ensure_loaded();
        let mut out: Vec<SwarmMeta> = self.swarms.values().map(|e| e.meta.clone()).collect();
        out.sort_by(|a, b| {
            b.status
                .is_active()
                .cmp(&a.status.is_active())
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        out
    }

    /// Read messages with `seq > after_seq`, bounded by `limit` (default 100, max 500).
    pub fn read_messages(
        &mut self,
        swarm_id: &str,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<SwarmMessage>, String> {
        self.ensure_loaded();
        let entry = self
            .swarms
            .get(swarm_id)
            .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
        let cap = if limit == 0 { 100 } else { limit.min(500) };
        let msgs = entry
            .messages
            .iter()
            .filter(|m| m.seq > after_seq)
            .take(cap)
            .cloned()
            .collect();
        Ok(msgs)
    }

    /// Insert or update a Swarm task record and append it to the Swarm JSONL log.
    pub fn upsert_task(&mut self, mut task: SwarmTaskRecord) -> Result<SwarmTaskRecord, String> {
        self.ensure_loaded();
        let entry = self
            .swarms
            .get_mut(&task.swarm_id)
            .ok_or_else(|| format!("Swarm '{}' not found", task.swarm_id))?;
        let now = now_unix_secs();
        let prev_tokens = entry
            .tasks
            .iter()
            .find(|t| t.task_id == task.task_id)
            .map(|t| t.tokens_in.saturating_add(t.tokens_out))
            .unwrap_or(0);
        if task.status.is_terminal() && task.finished_at.is_none() {
            task.finished_at = Some(now);
        }
        task.summary = truncate_utf8_bytes(&task.summary, MAX_SWARM_MESSAGE_BYTES);
        append_record(
            self.dir.as_deref(),
            &task.swarm_id,
            &SwarmJournalRecord::Task(task.clone()),
        )?;
        if let Some(slot) = entry.tasks.iter_mut().find(|t| t.task_id == task.task_id) {
            *slot = task.clone();
        } else {
            entry.tasks.push(task.clone());
        }
        let new_tokens = task.tokens_in.saturating_add(task.tokens_out);
        if new_tokens > prev_tokens {
            entry.meta.tokens_used = entry
                .meta
                .tokens_used
                .saturating_add(new_tokens - prev_tokens);
        }
        entry.meta.task_count = entry.tasks.len();
        entry.meta.active_task_count = entry.tasks.iter().filter(|t| t.status.is_active()).count();
        entry.meta.updated_at = now;
        Ok(task)
    }

    /// Return a single task record within a Swarm.
    pub fn get_task(&mut self, swarm_id: &str, task_id: &str) -> Option<SwarmTaskRecord> {
        self.ensure_loaded();
        self.swarms
            .get(swarm_id)?
            .tasks
            .iter()
            .find(|t| t.task_id == task_id)
            .cloned()
    }

    /// List all tasks belonging to a Swarm in creation order.
    pub fn list_tasks(&mut self, swarm_id: &str) -> Result<Vec<SwarmTaskRecord>, String> {
        self.ensure_loaded();
        let entry = self
            .swarms
            .get(swarm_id)
            .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
        Ok(entry.tasks.clone())
    }

    /// Delete finished Swarm JSONL logs older than `retention_days`.
    pub fn prune_expired(&mut self, retention_days: u64) -> usize {
        self.ensure_loaded();
        if retention_days == 0 {
            return 0;
        }
        let cutoff = now_unix_secs().saturating_sub((retention_days as i64) * 86_400);
        let expired: Vec<String> = self
            .swarms
            .iter()
            .filter(|(_, e)| !e.meta.status.is_active() && e.meta.updated_at < cutoff)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.swarms.remove(id);
            if let Some(ref dir) = self.dir {
                let _ = fs::remove_file(swarm_file_path(dir, id));
            }
        }
        expired.len()
    }
}

fn display_swarm_actor(raw: &str) -> String {
    if raw == "cloud_ai" || raw == "rune" {
        return "Rune".to_string();
    }
    if raw == "*" {
        return "all".to_string();
    }
    if let Some(stripped) = raw.strip_prefix("local:") {
        return stripped.to_string();
    }
    raw.to_string()
}

fn sanitize_mermaid_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if cleaned.is_empty() {
        "agent".to_string()
    } else if cleaned.as_bytes()[0].is_ascii_digit() {
        format!("n_{}", cleaned)
    } else {
        cleaned
    }
}

fn sanitize_mermaid_label(raw: &str, max_chars: usize) -> String {
    let single: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | ';' | ':' | '"' => ' ',
            _ => c,
        })
        .collect();
    let collapsed = single.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut s: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(3))
            .collect();
        s.push_str("...");
        s
    }
}

/// Render a self-contained Markdown report with a Mermaid `sequenceDiagram` for a Swarm run.
pub fn render_swarm_markdown_report(
    meta: &SwarmMeta,
    tasks: &[SwarmTaskRecord],
    messages: &[SwarmMessage],
) -> String {
    let mut out = String::new();
    let short_id: String = meta.id.chars().take(6).collect();
    out.push_str(&format!("# Swarm Report #{}\n\n", short_id));
    out.push_str("| Field | Value |\n|---|---|\n");
    out.push_str(&format!("| Swarm ID | `{}` |\n", meta.id));
    out.push_str(&format!("| Notebook | `{}` |\n", meta.note_id));
    out.push_str(&format!("| Session | `{}` |\n", meta.session_id));
    out.push_str(&format!("| Root Caller | `{}` |\n", meta.root_caller));
    out.push_str(&format!("| Status | `{:?}` |\n", meta.status));
    out.push_str(&format!(
        "| Tokens | {} / {} |\n",
        meta.tokens_used, meta.token_budget
    ));
    out.push_str(&format!(
        "| Tasks | {} / {} |\n\n",
        tasks.len(),
        meta.max_tasks
    ));
    out.push_str(&format!("## Goal\n\n{}\n\n", meta.goal));

    if !tasks.is_empty() {
        out.push_str("## Tasks\n\n");
        out.push_str("| Task ID | Agent | Depth | Call Chain | Status | Tokens | Artifact |\n");
        out.push_str("|---|---|:---:|---|:---:|:---:|---|\n");
        for t in tasks {
            let chain = if t.call_chain.is_empty() {
                t.agent_name.clone()
            } else {
                t.call_chain.join(" -> ")
            };
            let art = t
                .artifact_ref
                .as_deref()
                .map(|a| format!("`{}`", a))
                .unwrap_or_else(|| "-".to_string());
            out.push_str(&format!(
                "| `{}` | `{}` | {} | `{}` | `{:?}` | {} | {} |\n",
                t.task_id,
                t.agent_name,
                t.depth,
                chain,
                t.status,
                t.tokens_in.saturating_add(t.tokens_out),
                art
            ));
        }
        out.push('\n');
    }

    if !messages.is_empty() {
        out.push_str("## Interaction Sequence\n\n```mermaid\nsequenceDiagram\n");
        for m in messages {
            let from_label = display_swarm_actor(&m.sender_name);
            let to_label = display_swarm_actor(&m.recipient);
            let from_id = sanitize_mermaid_id(&from_label);
            let to_id = sanitize_mermaid_id(&to_label);
            let preview = sanitize_mermaid_label(&m.content, 48);
            out.push_str(&format!(
                "    {}->>{}: [{:?}] {}\n",
                from_id, to_id, m.kind, preview
            ));
        }
        out.push_str("```\n\n");

        out.push_str("## Board Messages\n\n");
        for m in messages {
            out.push_str(&format!(
                "### #{} `{}` -> `{}` (`{:?}`)\n\n{}\n",
                m.seq,
                display_swarm_actor(&m.sender_name),
                display_swarm_actor(&m.recipient),
                m.kind,
                m.content
            ));
            if let Some(ref aref) = m.artifact_ref {
                out.push_str(&format!("\n- Artifact: `{}`\n", aref));
            }
            out.push('\n');
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_swarm_store_jsonl_roundtrip_and_interrupted_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("swarms");
        let cfg = SwarmConfig::default();

        {
            let mut store = NoteSwarmStore::new(Some(dir.clone()));
            let meta = store
                .create_swarm(CreateSwarmParams {
                    id: "abc123".to_string(),
                    note_id: "Rune",
                    session_id: "main",
                    root_caller: "alice",
                    goal: "Refactor auth",
                    cfg: &cfg,
                })
                .unwrap();
            assert_eq!(meta.status, SwarmStatus::Running);
            let m1 = store
                .post_message(PostMessageParams {
                    swarm_id: "abc123",
                    sender_type: SwarmSenderType::CloudAi,
                    sender_name: "rune",
                    recipient: "*",
                    kind: SwarmMessageKind::Brief,
                    content: "Split work",
                    artifact_ref: None,
                })
                .unwrap();
            assert_eq!(m1.seq, 1);
            let m2 = store
                .post_message(PostMessageParams {
                    swarm_id: "abc123",
                    sender_type: SwarmSenderType::RemoteAgent,
                    sender_name: "backend",
                    recipient: "reviewer",
                    kind: SwarmMessageKind::Handoff,
                    content: "Done",
                    artifact_ref: Some("swarm-abc123-backend.md".to_string()),
                })
                .unwrap();
            assert_eq!(m2.seq, 2);
            let after = store.read_messages("abc123", 1, 50).unwrap();
            assert_eq!(after.len(), 1);
            assert_eq!(after[0].seq, 2);
        }

        // Simulate server restart: running swarm becomes Interrupted, messages survive.
        let mut reloaded = NoteSwarmStore::new(Some(dir));
        let meta = reloaded.get_meta("abc123").unwrap();
        assert_eq!(meta.status, SwarmStatus::Interrupted);
        assert_eq!(meta.message_count, 2);
        let msgs = reloaded.read_messages("abc123", 0, 50).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[1].artifact_ref.as_deref(),
            Some("swarm-abc123-backend.md")
        );
    }

    #[test]
    fn test_swarm_store_concurrency_limits() {
        let cfg = SwarmConfig {
            max_concurrent_per_session: 1,
            max_concurrent_per_user_per_note: 2,
            max_concurrent_per_note: 3,
            ..SwarmConfig::default()
        };
        let mut store = NoteSwarmStore::new(None);
        store
            .create_swarm(CreateSwarmParams {
                id: "s1".into(),
                note_id: "N",
                session_id: "main",
                root_caller: "alice",
                goal: "g1",
                cfg: &cfg,
            })
            .unwrap();
        // Same session rejected
        assert!(store
            .create_swarm(CreateSwarmParams {
                id: "s2".into(),
                note_id: "N",
                session_id: "main",
                root_caller: "alice",
                goal: "g2",
                cfg: &cfg,
            })
            .is_err());
        // Different session, same user ok (2/2)
        store
            .create_swarm(CreateSwarmParams {
                id: "s2".into(),
                note_id: "N",
                session_id: "topic-1",
                root_caller: "alice",
                goal: "g2",
                cfg: &cfg,
            })
            .unwrap();
        // Same user hits per-user limit (2)
        assert!(store
            .create_swarm(CreateSwarmParams {
                id: "s3".into(),
                note_id: "N",
                session_id: "topic-2",
                root_caller: "alice",
                goal: "g3",
                cfg: &cfg,
            })
            .is_err());
        // Bob can still run 1 (note 3/3)
        store
            .create_swarm(CreateSwarmParams {
                id: "s3".into(),
                note_id: "N",
                session_id: "bob-main",
                root_caller: "bob",
                goal: "g3",
                cfg: &cfg,
            })
            .unwrap();
        // Charlie hits per-note limit (3)
        assert!(store
            .create_swarm(CreateSwarmParams {
                id: "s4".into(),
                note_id: "N",
                session_id: "c-main",
                root_caller: "charlie",
                goal: "g4",
                cfg: &cfg,
            })
            .is_err());
    }

    #[test]
    fn test_validate_swarm_id() {
        assert!(validate_swarm_id("abc-123_XYZ").is_ok());
        assert!(validate_swarm_id("").is_err());
        assert!(validate_swarm_id("../evil").is_err());
        assert!(validate_swarm_id("a/b").is_err());
    }

    #[test]
    fn test_swarm_store_prune_expired() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("swarms");
        let cfg = SwarmConfig::default();
        let mut store = NoteSwarmStore::new(Some(dir.clone()));
        store
            .create_swarm(CreateSwarmParams {
                id: "old".into(),
                note_id: "N",
                session_id: "main",
                root_caller: "alice",
                goal: "old",
                cfg: &cfg,
            })
            .unwrap();
        store.update_status("old", SwarmStatus::Done, 42).unwrap();
        store.swarms.get_mut("old").unwrap().meta.updated_at = 1;
        assert_eq!(store.prune_expired(30), 1);
        assert!(store.get_meta("old").is_none());
        assert!(!dir.join("old.jsonl").exists());
    }

    #[test]
    fn test_swarm_store_task_jsonl_roundtrip_and_restart_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("swarms");
        let cfg = SwarmConfig::default();

        {
            let mut store = NoteSwarmStore::new(Some(dir.clone()));
            store
                .create_swarm(CreateSwarmParams {
                    id: "sw-task".into(),
                    note_id: "N",
                    session_id: "main",
                    root_caller: "alice",
                    goal: "Fan out",
                    cfg: &cfg,
                })
                .unwrap();
            store
                .upsert_task(SwarmTaskRecord {
                    task_id: "t1".into(),
                    swarm_id: "sw-task".into(),
                    parent_task_id: None,
                    agent_name: "backend".into(),
                    caller: "alice".into(),
                    status: SwarmTaskStatus::Running,
                    summary: String::new(),
                    artifact_ref: None,
                    tokens_in: 0,
                    tokens_out: 0,
                    depth: 1,
                    call_chain: vec!["backend".into()],
                    created_at: now_unix_secs(),
                    finished_at: None,
                })
                .unwrap();
            store
                .upsert_task(SwarmTaskRecord {
                    task_id: "t2".into(),
                    swarm_id: "sw-task".into(),
                    parent_task_id: Some("t1".into()),
                    agent_name: "reviewer".into(),
                    caller: "alice".into(),
                    status: SwarmTaskStatus::Done,
                    summary: "Looks good".into(),
                    artifact_ref: Some("swarm-sw-task-reviewer.md".into()),
                    tokens_in: 120,
                    tokens_out: 80,
                    depth: 2,
                    call_chain: vec!["backend".into(), "reviewer".into()],
                    created_at: now_unix_secs(),
                    finished_at: None,
                })
                .unwrap();
            let meta = store.get_meta("sw-task").unwrap();
            assert_eq!(meta.task_count, 2);
            assert_eq!(meta.active_task_count, 1);
            assert_eq!(meta.tokens_used, 200);
        }

        // Restart marks running t1 cancelled while preserving done t2.
        let mut reloaded = NoteSwarmStore::new(Some(dir));
        let meta = reloaded.get_meta("sw-task").unwrap();
        assert_eq!(meta.status, SwarmStatus::Interrupted);
        assert_eq!(meta.active_task_count, 0);
        let tasks = reloaded.list_tasks("sw-task").unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].status, SwarmTaskStatus::Cancelled);
        assert_eq!(tasks[1].status, SwarmTaskStatus::Done);
        assert_eq!(
            tasks[1].artifact_ref.as_deref(),
            Some("swarm-sw-task-reviewer.md")
        );
    }

    #[test]
    fn test_render_swarm_markdown_report_contains_mermaid_and_tables() {
        let cfg = SwarmConfig::default();
        let mut store = NoteSwarmStore::new(None);
        let meta = store
            .create_swarm(CreateSwarmParams {
                id: "abcdef123456".into(),
                note_id: "Rune",
                session_id: "main",
                root_caller: "alice",
                goal: "Ship Phase 4",
                cfg: &cfg,
            })
            .unwrap();
        let task = store
            .upsert_task(SwarmTaskRecord {
                task_id: "t1".into(),
                swarm_id: "abcdef123456".into(),
                parent_task_id: None,
                agent_name: "agent-a".into(),
                caller: "alice".into(),
                status: SwarmTaskStatus::Done,
                summary: "ok".into(),
                artifact_ref: Some("swarm-abcdef-agent-a.md".into()),
                tokens_in: 100,
                tokens_out: 50,
                depth: 1,
                call_chain: vec!["agent-a".into()],
                created_at: now_unix_secs(),
                finished_at: Some(now_unix_secs()),
            })
            .unwrap();
        let msg = store
            .post_message(PostMessageParams {
                swarm_id: "abcdef123456",
                sender_type: SwarmSenderType::CloudAi,
                sender_name: "rune",
                recipient: "agent-a",
                kind: SwarmMessageKind::Handoff,
                content: "Do work: now; please\nline2",
                artifact_ref: Some("swarm-abcdef-agent-a.md".into()),
            })
            .unwrap();
        let report = render_swarm_markdown_report(&meta, &[task], &[msg]);
        assert!(report.contains("# Swarm Report #abcdef"));
        assert!(report.contains("```mermaid\nsequenceDiagram"));
        assert!(report.contains("Rune->>agent_a: [Handoff] Do work now please line2"));
        assert!(report.contains("swarm-abcdef-agent-a.md"));
    }

    #[test]
    fn test_archive_session_swarms_persists_and_skips_active() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SwarmConfig::default();
        let mut store = NoteSwarmStore::new(Some(dir.path().to_path_buf()));

        store
            .create_swarm(CreateSwarmParams {
                id: "sw_done".into(),
                note_id: "n1",
                session_id: "main",
                root_caller: "alice",
                goal: "Finished work",
                cfg: &cfg,
            })
            .unwrap();
        store
            .update_status("sw_done", SwarmStatus::Done, 42)
            .unwrap();

        store
            .create_swarm(CreateSwarmParams {
                id: "sw_run".into(),
                note_id: "n1",
                session_id: "main",
                root_caller: "alice",
                goal: "Still running",
                cfg: &cfg,
            })
            .unwrap();

        store
            .create_swarm(CreateSwarmParams {
                id: "sw_other".into(),
                note_id: "n1",
                session_id: "side",
                root_caller: "alice",
                goal: "Other session",
                cfg: &cfg,
            })
            .unwrap();
        store
            .update_status("sw_other", SwarmStatus::Cancelled, 0)
            .unwrap();

        let prev_updated = store.get_meta("sw_done").unwrap().updated_at;
        let archived = store.archive_session_swarms("main");
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id, "sw_done");
        assert!(archived[0].archived);
        assert_eq!(archived[0].updated_at, prev_updated);
        assert!(!store.get_meta("sw_run").unwrap().archived);
        assert!(!store.get_meta("sw_other").unwrap().archived);

        // Reload from disk and verify archived flag persisted
        let mut reloaded = NoteSwarmStore::new(Some(dir.path().to_path_buf()));
        reloaded.ensure_loaded();
        assert!(reloaded.get_meta("sw_done").unwrap().archived);
        assert!(!reloaded.get_meta("sw_run").unwrap().archived);
        assert!(!reloaded.get_meta("sw_other").unwrap().archived);
        // Active run recovered to Interrupted on restart, so it was not archived beforehand
        assert_eq!(
            reloaded.get_meta("sw_run").unwrap().status,
            SwarmStatus::Interrupted
        );
    }
}
