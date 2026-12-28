use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::{mpsc, oneshot};

use crate::agent::{AgentEvent, ApprovalDecision};
use crate::markdown_store::{LocalDirStore, MarkdownStore, RuneNotesStore, StoreError};
use crate::notes_auth::{default_credentials_path, CredentialsStore};
use crate::tui::bang_history::{
    current_unix_secs, default_bang_history_path, format_shell_context, parse_bang_input,
    truncate_utf8_bytes, BangHistory, BangInput, DEFAULT_SHELL_OUTPUT_LIMIT,
};
use crate::tui::history::{
    clear_history_file, history_path_for, load_history_bundle, save_history_bundle, to_agent_turns,
    SessionUsage, TurnMeta,
};
use crate::tui::keymap::SLASH_COMMANDS;
use crate::workspace::{
    default_global_notes_dir, default_global_work_dir, default_global_workspaces_path,
    expand_tilde, load_global_workspaces, parse_remote_agent_task_timeout, remove_global_workspace,
    sanitize_remote_agent_name, save_project_workspace, upsert_global_workspace,
    validate_remote_agent_description, validate_remote_agent_name, LocalBinding, NotesBinding,
    RemoteAgentConfig, ResolvedWorkspace, WorkspaceBackendKind, WorkspaceConfig, WorkspaceSource,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Unconfigured,
    Local,
    Connected,
    Disconnected(String),
    AuthRequired(String),
}

#[derive(Debug, Clone)]
pub enum ChatEntry {
    User(String),
    Assistant {
        content: String,
        meta: Option<TurnMeta>,
    },
    Tool {
        name: String,
        args_preview: String,
        done: bool,
        is_error: bool,
        output_preview: String,
    },
    Shell {
        id: u64,
        command: String,
        output: String,
        done: bool,
        exit_code: Option<i32>,
        duration_ms: u64,
        record: bool,
    },
    System(String),
}

pub struct PendingApproval {
    pub id: String,
    pub tool_name: String,
    pub args: serde_json::Value,
    pub responder: oneshot::Sender<ApprovalDecision>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceListEntry {
    pub config: WorkspaceConfig,
    pub source: WorkspaceSource,
}

/// Live status of the optional remote agent SSE connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAgentConnStatus {
    Offline,
    Connecting,
    Online,
    Running,
    Error(String),
}

/// Active remote task currently running on the local agent.
#[derive(Debug, Clone)]
pub struct RemoteTaskInfo {
    pub task_id: String,
    pub session_id: String,
    pub caller: String,
    pub origin: String,
    pub prompt: String,
    pub started_at: std::time::Instant,
    pub swarm_id: Option<String>,
    pub depth: usize,
    pub call_chain: Vec<String>,
}

/// Queued remote task synced from the Rune Notes server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedTaskInfo {
    pub task_id: String,
    pub session_id: String,
    pub caller: String,
    pub origin: String,
    pub prompt_preview: String,
    pub position: usize,
}

/// Runtime state of the TUI's optional remote agent.
#[derive(Debug, Clone)]
pub struct RemoteAgentUiState {
    pub status: RemoteAgentConnStatus,
    pub active_name: Option<String>,
    pub active_task: Option<RemoteTaskInfo>,
    pub queued_tasks: Vec<QueuedTaskInfo>,
}

impl Default for RemoteAgentUiState {
    fn default() -> Self {
        Self {
            status: RemoteAgentConnStatus::Offline,
            active_name: None,
            active_task: None,
            queued_tasks: Vec::new(),
        }
    }
}

impl RemoteAgentUiState {
    pub fn has_active_or_queued(&self) -> bool {
        self.active_task.is_some() || !self.queued_tasks.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsModalMode {
    List,
    Create,
    ConfirmDelete {
        name: String,
        source: WorkspaceSource,
    },
    ConfirmAgentReload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveTarget {
    Project,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateField {
    Name,
    WorkDir,
    Backend,
    NotesUrl,
    Notebook,
    LocalPath,
    AgentEnabled,
    AgentName,
    AgentDescription,
    AgentAllowOthers,
    AgentAllowAi,
    AgentTaskTimeout,
    SaveTarget,
}

impl CreateField {
    pub fn next(self, backend: WorkspaceBackendKind, agent_enabled: bool) -> Self {
        match (self, backend, agent_enabled) {
            (Self::Name, _, _) => Self::WorkDir,
            (Self::WorkDir, _, _) => Self::Backend,
            (Self::Backend, WorkspaceBackendKind::Notes, _) => Self::NotesUrl,
            (Self::Backend, WorkspaceBackendKind::Local, _) => Self::LocalPath,
            (Self::NotesUrl, _, _) => Self::Notebook,
            (Self::Notebook, _, _) => Self::AgentEnabled,
            (Self::LocalPath, _, _) => Self::SaveTarget,
            (Self::AgentEnabled, _, true) => Self::AgentName,
            (Self::AgentEnabled, _, false) => Self::SaveTarget,
            (Self::AgentName, _, _) => Self::AgentDescription,
            (Self::AgentDescription, _, _) => Self::AgentAllowOthers,
            (Self::AgentAllowOthers, _, _) => Self::AgentAllowAi,
            (Self::AgentAllowAi, _, _) => Self::AgentTaskTimeout,
            (Self::AgentTaskTimeout, _, _) => Self::SaveTarget,
            (Self::SaveTarget, _, _) => Self::Name,
        }
    }

    pub fn prev(self, backend: WorkspaceBackendKind, agent_enabled: bool) -> Self {
        match (self, backend, agent_enabled) {
            (Self::Name, _, _) => Self::SaveTarget,
            (Self::WorkDir, _, _) => Self::Name,
            (Self::Backend, _, _) => Self::WorkDir,
            (Self::NotesUrl, _, _) => Self::Backend,
            (Self::LocalPath, _, _) => Self::Backend,
            (Self::Notebook, _, _) => Self::NotesUrl,
            (Self::AgentEnabled, _, _) => Self::Notebook,
            (Self::AgentName, _, _) => Self::AgentEnabled,
            (Self::AgentDescription, _, _) => Self::AgentName,
            (Self::AgentAllowOthers, _, _) => Self::AgentDescription,
            (Self::AgentAllowAi, _, _) => Self::AgentAllowOthers,
            (Self::AgentTaskTimeout, _, _) => Self::AgentAllowAi,
            (Self::SaveTarget, WorkspaceBackendKind::Notes, true) => Self::AgentTaskTimeout,
            (Self::SaveTarget, WorkspaceBackendKind::Notes, false) => Self::AgentEnabled,
            (Self::SaveTarget, WorkspaceBackendKind::Local, _) => Self::LocalPath,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceModalState {
    pub mode: WsModalMode,
    pub workspaces: Vec<WorkspaceListEntry>,
    pub selected: usize,
    pub active_field: CreateField,
    /// UTF-8 byte offset within the currently focused text field.
    pub field_cursor: usize,
    pub name: String,
    pub work_dir: String,
    pub backend: WorkspaceBackendKind,
    pub notes_url: String,
    pub notebook: String,
    pub local_path: String,
    pub agent_enabled: bool,
    pub agent_name: String,
    pub agent_description: String,
    pub agent_allow_others: bool,
    pub agent_allow_ai: bool,
    pub agent_task_timeout: String,
    pub save_target: SaveTarget,
    /// Set when editing an existing workspace entry (`(original_name, original_source)`).
    pub editing_original: Option<(String, WorkspaceSource)>,
    pub error: Option<String>,
}

impl WorkspaceModalState {
    pub fn collect_entries(global_path: &PathBuf, cwd: &PathBuf) -> Vec<WorkspaceListEntry> {
        let mut entries = Vec::new();
        if let Some((_root, proj_path)) = crate::workspace::find_project_workspace_file(cwd) {
            if let Ok(cfg) = crate::workspace::load_workspace_file(&proj_path) {
                entries.push(WorkspaceListEntry {
                    config: cfg,
                    source: WorkspaceSource::ProjectFile(proj_path),
                });
            }
        }
        if let Ok(global) = load_global_workspaces(global_path) {
            for cfg in global.workspaces {
                let name = cfg.name.clone();
                entries.push(WorkspaceListEntry {
                    config: cfg,
                    source: WorkspaceSource::GlobalRegistry {
                        name,
                        path: global_path.clone(),
                    },
                });
            }
        }
        entries
    }

    pub fn new(global_path: &PathBuf, cwd: &PathBuf) -> Self {
        let workspaces = Self::collect_entries(global_path, cwd);
        let default_name = cwd
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();
        let field_cursor = default_name.len();
        Self {
            mode: if workspaces.is_empty() {
                WsModalMode::Create
            } else {
                WsModalMode::List
            },
            workspaces,
            selected: 0,
            active_field: CreateField::Name,
            field_cursor,
            name: default_name,
            work_dir: cwd.to_string_lossy().to_string(),
            backend: WorkspaceBackendKind::Local,
            notes_url: "http://localhost:9527".to_string(),
            notebook: "Rune".to_string(),
            local_path: ".rune/notes".to_string(),
            agent_enabled: false,
            agent_name: String::new(),
            agent_description: String::new(),
            agent_allow_others: false,
            agent_allow_ai: false,
            agent_task_timeout: String::new(),
            save_target: SaveTarget::Project,
            editing_original: None,
            error: None,
        }
    }

    pub fn load_for_new(&mut self, cwd: &PathBuf) {
        self.mode = WsModalMode::Create;
        self.editing_original = None;
        self.active_field = CreateField::Name;
        self.name = cwd
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();
        self.work_dir = cwd.to_string_lossy().to_string();
        self.backend = WorkspaceBackendKind::Local;
        self.notes_url = "http://localhost:9527".to_string();
        self.notebook = "Rune".to_string();
        self.local_path = ".rune/notes".to_string();
        self.agent_enabled = false;
        self.agent_name.clear();
        self.agent_description.clear();
        self.agent_allow_others = false;
        self.agent_allow_ai = false;
        self.agent_task_timeout.clear();
        self.save_target = SaveTarget::Project;
        self.error = None;
        self.reset_cursor_to_end();
    }

    pub fn load_for_edit(&mut self, entry: &WorkspaceListEntry) {
        self.mode = WsModalMode::Create;
        self.editing_original = Some((entry.config.name.clone(), entry.source.clone()));
        self.active_field = CreateField::Name;
        self.name = entry.config.name.clone();
        self.work_dir = entry
            .config
            .work_dir
            .clone()
            .unwrap_or_else(|| match &entry.source {
                WorkspaceSource::ProjectFile(p) => p
                    .parent()
                    .and_then(|d| d.parent())
                    .map(|d| d.to_string_lossy().to_string())
                    .unwrap_or_default(),
                _ => default_global_work_dir(&entry.config.name)
                    .to_string_lossy()
                    .to_string(),
            });
        self.backend = entry.config.backend;
        if let Some(ref n) = entry.config.notes {
            self.notes_url = n.url.clone();
            self.notebook = n.notebook.clone();
        }
        if let Some(ref l) = entry.config.local {
            self.local_path = l.path.clone();
        } else {
            self.local_path = ".rune/notes".to_string();
        }
        if let Some(ref w) = entry.config.remote_agent {
            self.agent_enabled = w.enabled;
            self.agent_name = w.name.clone();
            self.agent_description = w.description.clone().unwrap_or_default();
            self.agent_allow_others = w.allow_others;
            self.agent_allow_ai = w.allow_ai;
            self.agent_task_timeout = w
                .task_timeout_secs
                .map(|v| v.to_string())
                .unwrap_or_default();
        } else {
            self.agent_enabled = false;
            self.agent_name.clear();
            self.agent_description.clear();
            self.agent_allow_others = false;
            self.agent_allow_ai = false;
            self.agent_task_timeout.clear();
        }
        self.save_target = match entry.source {
            WorkspaceSource::ProjectFile(_) => SaveTarget::Project,
            WorkspaceSource::GlobalRegistry { .. } | WorkspaceSource::Cli => SaveTarget::Global,
        };
        self.error = None;
        self.reset_cursor_to_end();
    }

    pub fn active_text(&self) -> Option<&str> {
        match self.active_field {
            CreateField::Name => Some(&self.name),
            CreateField::WorkDir => Some(&self.work_dir),
            CreateField::NotesUrl => Some(&self.notes_url),
            CreateField::Notebook => Some(&self.notebook),
            CreateField::LocalPath => Some(&self.local_path),
            CreateField::AgentName => Some(&self.agent_name),
            CreateField::AgentDescription => Some(&self.agent_description),
            CreateField::AgentTaskTimeout => Some(&self.agent_task_timeout),
            CreateField::Backend
            | CreateField::AgentEnabled
            | CreateField::AgentAllowOthers
            | CreateField::AgentAllowAi
            | CreateField::SaveTarget => None,
        }
    }

    fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.active_field {
            CreateField::Name => Some(&mut self.name),
            CreateField::WorkDir => Some(&mut self.work_dir),
            CreateField::NotesUrl => Some(&mut self.notes_url),
            CreateField::Notebook => Some(&mut self.notebook),
            CreateField::LocalPath => Some(&mut self.local_path),
            CreateField::AgentName => Some(&mut self.agent_name),
            CreateField::AgentDescription => Some(&mut self.agent_description),
            CreateField::AgentTaskTimeout => Some(&mut self.agent_task_timeout),
            CreateField::Backend
            | CreateField::AgentEnabled
            | CreateField::AgentAllowOthers
            | CreateField::AgentAllowAi
            | CreateField::SaveTarget => None,
        }
    }

    pub fn reset_cursor_to_end(&mut self) {
        self.field_cursor = self.active_text().map(|s| s.len()).unwrap_or(0);
    }

    pub fn active_cursor_clamped(&self) -> usize {
        let Some(s) = self.active_text() else {
            return 0;
        };
        let mut idx = self.field_cursor.min(s.len());
        while idx > 0 && !s.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// Row offset (0-based inside modal inner area) matching `draw_workspace_modal`.
    pub fn active_row_index(&self) -> usize {
        match (self.active_field, self.backend, self.agent_enabled) {
            (CreateField::Name, _, _) => 0,
            (CreateField::WorkDir, _, _) => 1,
            (CreateField::Backend, _, _) => 2,
            (CreateField::NotesUrl, _, _) => 3,
            (CreateField::Notebook, _, _) => 4,
            (CreateField::LocalPath, _, _) => 3,
            (CreateField::AgentEnabled, _, _) => 5,
            (CreateField::AgentName, _, _) => 6,
            (CreateField::AgentDescription, _, _) => 7,
            (CreateField::AgentAllowOthers, _, _) => 8,
            (CreateField::AgentAllowAi, _, _) => 9,
            (CreateField::AgentTaskTimeout, _, _) => 10,
            (CreateField::SaveTarget, WorkspaceBackendKind::Notes, true) => 11,
            (CreateField::SaveTarget, WorkspaceBackendKind::Notes, false) => 6,
            (CreateField::SaveTarget, WorkspaceBackendKind::Local, _) => 4,
        }
    }

    pub fn insert_char(&mut self, c: char) {
        let cursor = self.active_cursor_clamped();
        if let Some(s) = self.active_text_mut() {
            s.insert(cursor, c);
            self.field_cursor = cursor + c.len_utf8();
        }
    }

    pub fn backspace(&mut self) {
        let cursor = self.active_cursor_clamped();
        if cursor == 0 {
            return;
        }
        if let Some(s) = self.active_text_mut() {
            let prev = s[..cursor]
                .char_indices()
                .last()
                .map(|(i, _)| i)
                .unwrap_or(0);
            s.remove(prev);
            self.field_cursor = prev;
        }
    }

    pub fn delete_forward(&mut self) {
        let cursor = self.active_cursor_clamped();
        if let Some(s) = self.active_text_mut() {
            if cursor < s.len() {
                s.remove(cursor);
                self.field_cursor = cursor;
            }
        }
    }

    pub fn move_left(&mut self) {
        let cursor = self.active_cursor_clamped();
        if cursor == 0 {
            return;
        }
        if let Some(s) = self.active_text() {
            self.field_cursor = s[..cursor]
                .char_indices()
                .last()
                .map(|(i, _)| i)
                .unwrap_or(0);
        }
    }

    pub fn move_right(&mut self) {
        let cursor = self.active_cursor_clamped();
        if let Some(s) = self.active_text() {
            if cursor < s.len() {
                if let Some(ch) = s[cursor..].chars().next() {
                    self.field_cursor = cursor + ch.len_utf8();
                }
            }
        }
    }

    pub fn move_home(&mut self) {
        self.field_cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.reset_cursor_to_end();
    }
}

#[derive(Debug, Clone)]
pub struct FilesModalState {
    pub files: Vec<String>,
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub struct ModelPickerState {
    pub loading: bool,
    pub filter: String,
    pub models: Vec<crate::provider::ModelInfo>,
    pub selected: usize,
    pub error: Option<String>,
}

impl ModelPickerState {
    pub fn filtered(&self) -> Vec<&crate::provider::ModelInfo> {
        let q = self.filter.trim().to_lowercase();
        if q.is_empty() {
            self.models.iter().collect()
        } else {
            self.models
                .iter()
                .filter(|m| m.id.to_lowercase().contains(&q))
                .collect()
        }
    }
}

#[derive(Debug, Clone)]
pub struct ThinkingPickerState {
    pub levels: Vec<String>,
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub struct AutocompleteState {
    pub trigger: char, // '/', '!', '+', '@'
    pub query: String,
    pub items: Vec<(String, String)>, // (insert_value, label)
    pub selected: usize,
    pub selection_touched: bool,
    pub total_count: usize,
}

pub enum Modal {
    None,
    WorkspaceManager(WorkspaceModalState),
    Reconnect,
    Approval(PendingApproval),
    Files(FilesModalState),
    ModelPicker(ModelPickerState),
    ThinkingPicker(ThinkingPickerState),
    AgentQueue { selected: usize },
    Help(u16),
}

/// Commands sent from the TUI event loop to the background Agent actor.
pub enum ActorCmd {
    SendPrompt(String),
    AttachWorkspace {
        work_dir: PathBuf,
        store: Arc<dyn MarkdownStore>,
    },
    RestoreHistory(Vec<(String, String)>),
    ClearHistory,
    InjectUserMessage(String),
    FetchModels,
    FetchQuota,
    SetModel {
        model: String,
        context_window: Option<usize>,
    },
    SetThinking(String),
}

/// Messages sent from background tasks back to the TUI event loop.
pub enum AppMsg {
    AgentEvent(AgentEvent),
    ApprovalNeeded {
        id: String,
        tool_name: String,
        args: serde_json::Value,
        responder: oneshot::Sender<ApprovalDecision>,
    },
    WorkspaceCheckResult {
        workspace: ResolvedWorkspace,
        result: Result<Vec<String>, StoreError>,
        store: Option<Arc<dyn MarkdownStore>>,
    },
    FilesRefreshed(Result<Vec<String>, StoreError>),
    EditorResult(Result<String, String>),
    ModelsLoaded(Result<Vec<crate::provider::ModelInfo>, String>),
    ProviderUsageUpdated(Option<crate::provider::ProviderUsageStats>),
    TurnMetrics(TurnMeta),
    ShellOutput {
        id: u64,
        chunk: String,
    },
    ShellFinished {
        id: u64,
        command: String,
        output: String,
        exit_code: Option<i32>,
        duration_ms: u64,
        record: bool,
    },
    AgentFinished,
    SystemNotice(String),
    RemoteAgentStatus {
        status: RemoteAgentConnStatus,
        name: Option<String>,
    },
    RemoteAgentQueueSync(Vec<QueuedTaskInfo>),
    RemoteAgentTaskStarted(RemoteTaskInfo),
    RemoteAgentTaskEnded(String),
    RemoteAgentNotice(String),
}

/// Remote agent cancel request queued by `handle_key` for `RemoteAgentManager` in `run_event_loop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAgentCancel {
    Active(String),
    Queued(String),
}

/// Actions returned from `handle_key` that require terminal/process orchestration.
pub enum UiAction {
    None,
    Quit,
    OpenEditor { filename: String },
}

pub struct App {
    pub entries: Vec<ChatEntry>,
    pub input: String,
    pub cursor: usize,
    pub kill_buffer: String,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub bang_history: BangHistory,
    pub bang_history_path: PathBuf,
    pub next_shell_id: u64,
    pub scroll_from_bottom: u16,
    pub running: bool,
    pub active_model: String,
    pub thinking_level: String,
    pub policy_mode: String,
    pub workspace: Option<ResolvedWorkspace>,
    pub history_path: Option<PathBuf>,
    pub usage: SessionUsage,
    pub provider_usage: Option<crate::provider::ProviderUsageStats>,
    pub store_label: String,
    pub connection: ConnectionState,
    pub markdown_files: Vec<String>,
    pub local_files: Vec<String>,
    pub available_models: Vec<crate::provider::ModelInfo>,
    pub skills: Vec<String>,
    pub modal: Modal,
    pub autocomplete: Option<AutocompleteState>,
    pub cwd: PathBuf,
    pub global_workspaces_path: PathBuf,
    pub credentials_path: PathBuf,
    pub should_quit: bool,
    pub last_ctrl_c: Option<std::time::Instant>,
    pub started_at: std::time::Instant,
    pub cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    pub msg_tx: mpsc::UnboundedSender<AppMsg>,
    pub cancel_tx: Option<tokio::sync::watch::Sender<u64>>,
    pub remote_agent_state: RemoteAgentUiState,
    pub pending_agent_reconcile: bool,
    pub pending_agent_cancels: Vec<PendingAgentCancel>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cwd: PathBuf,
        active_model: String,
        thinking_level: String,
        policy_mode: String,
        skills: Vec<String>,
        cmd_tx: mpsc::UnboundedSender<ActorCmd>,
        msg_tx: mpsc::UnboundedSender<AppMsg>,
    ) -> Self {
        let local_files = scan_local_files(&cwd);
        let bang_history_path = default_bang_history_path();
        let bang_history = BangHistory::load(&bang_history_path);
        Self {
            entries: vec![ChatEntry::System(
                "Rune TUI ready. Press Ctrl+W to manage workspaces or ? for help.".to_string(),
            )],
            input: String::new(),
            cursor: 0,
            kill_buffer: String::new(),
            history: Vec::new(),
            history_idx: None,
            bang_history,
            bang_history_path,
            next_shell_id: 1,
            scroll_from_bottom: 0,
            running: false,
            active_model,
            thinking_level,
            policy_mode,
            workspace: None,
            history_path: None,
            usage: SessionUsage::default(),
            provider_usage: None,
            store_label: "none".to_string(),
            connection: ConnectionState::Unconfigured,
            markdown_files: Vec::new(),
            local_files,
            available_models: Vec::new(),
            skills,
            modal: Modal::None,
            autocomplete: None,
            cwd,
            global_workspaces_path: default_global_workspaces_path(),
            credentials_path: default_credentials_path(),
            should_quit: false,
            last_ctrl_c: None,
            started_at: std::time::Instant::now(),
            cmd_tx,
            msg_tx,
            cancel_tx: None,
            remote_agent_state: RemoteAgentUiState::default(),
            pending_agent_reconcile: false,
            pending_agent_cancels: Vec::new(),
        }
    }

    pub fn set_cancel_sender(&mut self, tx: tokio::sync::watch::Sender<u64>) {
        self.cancel_tx = Some(tx);
    }

    /// Force-cancel an in-flight agent turn, mark dangling tool rows cancelled,
    /// and resync the actor's conversation history so no dangling `tool_calls` remain.
    pub fn cancel_running_turn(&mut self) {
        if !self.running {
            return;
        }
        if let Some(ref tx) = self.cancel_tx {
            tx.send_modify(|n| *n = n.wrapping_add(1));
        }
        self.running = false;
        self.last_ctrl_c = None;
        for entry in self.entries.iter_mut() {
            if let ChatEntry::Tool {
                done,
                is_error,
                output_preview,
                ..
            } = entry
            {
                if !*done {
                    *done = true;
                    *is_error = true;
                    *output_preview = "Cancelled by user".to_string();
                }
            }
        }
        let turns = to_agent_turns(&self.entries);
        let _ = self.cmd_tx.send(ActorCmd::RestoreHistory(turns));
        self.entries
            .push(ChatEntry::System("Cancelled by user.".to_string()));
        self.persist_history();
    }

    pub fn active_work_dir_path(&self) -> PathBuf {
        self.workspace
            .as_ref()
            .map(|w| w.work_dir.clone())
            .unwrap_or_else(|| self.cwd.clone())
    }

    pub fn active_workspace_key(&self) -> String {
        self.active_work_dir_path().to_string_lossy().to_string()
    }

    fn spawn_shell_command(&mut self, command: String, record: bool) {
        let id = self.next_shell_id;
        self.next_shell_id = self.next_shell_id.saturating_add(1);
        let work_dir = self.active_work_dir_path();
        let msg_tx = self.msg_tx.clone();

        self.entries.push(ChatEntry::Shell {
            id,
            command: command.clone(),
            output: String::new(),
            done: false,
            exit_code: None,
            duration_ms: 0,
            record,
        });
        self.scroll_from_bottom = 0;

        tokio::spawn(async move {
            use std::process::Stdio;
            use tokio::io::AsyncReadExt;

            let started = std::time::Instant::now();
            let mut cmd = tokio::process::Command::new("sh");
            cmd.arg("-c")
                .arg(&command)
                .current_dir(&work_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = msg_tx.send(AppMsg::ShellFinished {
                        id,
                        command,
                        output: format!("Failed to execute shell command: {}", e),
                        exit_code: None,
                        duration_ms: started.elapsed().as_millis() as u64,
                        record,
                    });
                    return;
                }
            };

            let (chunk_tx, mut chunk_rx) = mpsc::unbounded_channel::<String>();

            if let Some(mut stdout) = child.stdout.take() {
                let tx = chunk_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let mut pending = Vec::new();
                    loop {
                        match stdout.read(&mut buf).await {
                            Ok(0) => {
                                let tail = decode_utf8_chunk(&mut pending, &[], true);
                                if !tail.is_empty() {
                                    let _ = tx.send(tail);
                                }
                                break;
                            }
                            Ok(n) => {
                                let text = decode_utf8_chunk(&mut pending, &buf[..n], false);
                                if !text.is_empty() && tx.send(text).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }

            if let Some(mut stderr) = child.stderr.take() {
                let tx = chunk_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let mut pending = Vec::new();
                    loop {
                        match stderr.read(&mut buf).await {
                            Ok(0) => {
                                let tail = decode_utf8_chunk(&mut pending, &[], true);
                                if !tail.is_empty() {
                                    let _ = tx.send(tail);
                                }
                                break;
                            }
                            Ok(n) => {
                                let text = decode_utf8_chunk(&mut pending, &buf[..n], false);
                                if !text.is_empty() && tx.send(text).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            drop(chunk_tx);

            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut output_buf = String::new();
            let mut truncated = false;
            let mut timed_out = false;

            loop {
                tokio::select! {
                    maybe_chunk = chunk_rx.recv() => {
                        let Some(chunk) = maybe_chunk else {
                            break;
                        };
                        if !truncated {
                            let remaining = DEFAULT_SHELL_OUTPUT_LIMIT.saturating_sub(output_buf.len());
                            if remaining == 0 || chunk.len() > remaining {
                                let (part, _) = truncate_utf8_bytes(&chunk, remaining);
                                if !part.is_empty() {
                                    output_buf.push_str(&part);
                                    let _ = msg_tx.send(AppMsg::ShellOutput { id, chunk: part });
                                }
                                let notice = "\n...(output truncated at 32KB)".to_string();
                                output_buf.push_str(&notice);
                                let _ = msg_tx.send(AppMsg::ShellOutput { id, chunk: notice });
                                truncated = true;
                            } else {
                                output_buf.push_str(&chunk);
                                let _ = msg_tx.send(AppMsg::ShellOutput { id, chunk });
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        let _ = child.kill().await;
                        let notice = if output_buf.is_empty() {
                            "Command timed out after 60s.".to_string()
                        } else {
                            "\n...(command timed out after 60s)".to_string()
                        };
                        output_buf.push_str(&notice);
                        let _ = msg_tx.send(AppMsg::ShellOutput { id, chunk: notice });
                        timed_out = true;
                        break;
                    }
                }
            }

            let exit_code = if timed_out {
                None
            } else {
                match tokio::time::timeout_at(deadline, child.wait()).await {
                    Ok(Ok(status)) => status.code(),
                    Ok(Err(e)) => {
                        let notice = format!("\nFailed to wait for command: {}", e);
                        output_buf.push_str(&notice);
                        None
                    }
                    Err(_) => {
                        let _ = child.kill().await;
                        let notice = "\n...(command timed out after 60s)";
                        output_buf.push_str(notice);
                        None
                    }
                }
            };

            let duration_ms = started.elapsed().as_millis() as u64;
            let _ = msg_tx.send(AppMsg::ShellFinished {
                id,
                command,
                output: output_buf,
                exit_code,
                duration_ms,
                record,
            });
        });
    }

    pub fn active_work_dir_display(&self) -> String {
        let dir = self
            .workspace
            .as_ref()
            .map(|w| &w.work_dir)
            .unwrap_or(&self.cwd);
        if let Ok(home) = std::env::var("HOME") {
            let s = dir.to_string_lossy();
            if let Some(rest) = s.strip_prefix(&home) {
                return format!("~{}", rest);
            }
        }
        dir.to_string_lossy().to_string()
    }

    /// Persist the active workspace's conversation history, usage stats, and input history to disk.
    pub fn persist_history(&self) {
        if let Some(ref path) = self.history_path {
            let _ = save_history_bundle(path, &self.entries, &self.usage, &self.history);
        }
    }

    /// Initiate connection/verification for a resolved workspace without blocking the UI.
    /// Remote `rune notes` failures NEVER fall back to a local directory.
    pub fn activate_workspace(&mut self, ws: ResolvedWorkspace) {
        let next_history_path = history_path_for(&ws);
        let switching_workspace = self.history_path.as_ref() != Some(&next_history_path);
        if switching_workspace {
            // Save the outgoing workspace's transcript before switching.
            self.persist_history();
            let (loaded, loaded_usage, loaded_inputs) = load_history_bundle(&next_history_path);
            let turns = to_agent_turns(&loaded);
            if !loaded.is_empty() {
                let count = loaded.len();
                self.entries = loaded;
                self.entries.push(ChatEntry::System(format!(
                    "Restored {} history entries for workspace '{}'.",
                    count, ws.config.name
                )));
            } else if self.history_path.is_some() {
                self.entries.clear();
            }
            self.usage = loaded_usage;
            self.history = loaded_inputs;
            self.history_idx = None;
            let _ = self.cmd_tx.send(ActorCmd::RestoreHistory(turns));
            self.history_path = Some(next_history_path);
            self.scroll_from_bottom = 0;
        }

        self.local_files = scan_local_files(&ws.work_dir);
        self.workspace = Some(ws.clone());
        self.pending_agent_reconcile = true;
        match ws.config.backend {
            WorkspaceBackendKind::Local => {
                let notes_dir = ws
                    .local_notes_dir
                    .clone()
                    .unwrap_or_else(|| ws.work_dir.join(".rune").join("notes"));
                self.store_label = format!("local:{}", notes_dir.display());
                self.connection = ConnectionState::Local;
                let store = Arc::new(LocalDirStore::with_note_id(
                    notes_dir,
                    ws.config.name.clone(),
                ));
                let store_dyn: Arc<dyn MarkdownStore> = store.clone();
                let _ = self.cmd_tx.send(ActorCmd::AttachWorkspace {
                    work_dir: ws.work_dir.clone(),
                    store: store_dyn.clone(),
                });
                let tx = self.msg_tx.clone();
                tokio::spawn(async move {
                    let res = store.list().await;
                    let _ = tx.send(AppMsg::WorkspaceCheckResult {
                        workspace: ws,
                        result: res,
                        store: Some(store_dyn),
                    });
                });
            }
            WorkspaceBackendKind::Notes => {
                let Some(binding) = ws.config.notes.clone() else {
                    self.connection =
                        ConnectionState::Disconnected("missing [notes] binding".to_string());
                    self.modal = Modal::Reconnect;
                    return;
                };
                let auth = CredentialsStore::load(&self.credentials_path)
                    .map(|c| c.notes_auth_for(&binding.url))
                    .unwrap_or(crate::markdown_store::NotesAuth::None);
                let base = binding.url.trim_end_matches('/');
                self.store_label = format!("{}/edit/{}", base, binding.notebook);
                self.connection = ConnectionState::Disconnected("connecting...".to_string());

                let tx = self.msg_tx.clone();
                tokio::spawn(async move {
                    let store = match RuneNotesStore::new(&binding.url, &binding.notebook, auth) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = tx.send(AppMsg::WorkspaceCheckResult {
                                workspace: ws,
                                result: Err(e),
                                store: None,
                            });
                            return;
                        }
                    };
                    match store.ping().await {
                        Ok(()) => {
                            let files = store.list().await;
                            let store_dyn: Arc<dyn MarkdownStore> = Arc::new(store);
                            let _ = tx.send(AppMsg::WorkspaceCheckResult {
                                workspace: ws,
                                result: files,
                                store: Some(store_dyn),
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(AppMsg::WorkspaceCheckResult {
                                workspace: ws,
                                result: Err(e),
                                store: None,
                            });
                        }
                    }
                });
            }
        }
    }

    pub fn reconnect(&mut self) {
        if let Some(ws) = self.workspace.clone() {
            self.entries.push(ChatEntry::System(format!(
                "Reconnecting to {}...",
                self.store_label
            )));
            self.activate_workspace(ws);
        } else {
            self.open_workspace_modal();
        }
    }

    pub fn open_workspace_modal(&mut self) {
        let state = WorkspaceModalState::new(&self.global_workspaces_path, &self.cwd);
        self.modal = Modal::WorkspaceManager(state);
    }

    pub fn open_files_modal(&mut self) {
        self.modal = Modal::Files(FilesModalState {
            files: self.markdown_files.clone(),
            selected: 0,
        });
    }

    pub fn open_model_picker(&mut self) {
        let selected = self
            .available_models
            .iter()
            .position(|m| m.id == self.active_model)
            .unwrap_or(0);
        let loading = self.available_models.is_empty();
        self.modal = Modal::ModelPicker(ModelPickerState {
            loading,
            filter: String::new(),
            models: self.available_models.clone(),
            selected,
            error: None,
        });
        let _ = self.cmd_tx.send(ActorCmd::FetchModels);
    }

    pub fn open_thinking_picker(&mut self) {
        let mut levels: Vec<String> = self
            .available_models
            .iter()
            .find(|m| m.id == self.active_model)
            .map(|m| m.reasoning_efforts.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                vec![
                    "off".to_string(),
                    "low".to_string(),
                    "medium".to_string(),
                    "high".to_string(),
                ]
            });
        if !levels.iter().any(|l| l == "off") {
            levels.insert(0, "off".to_string());
        }
        let selected = levels
            .iter()
            .position(|l| l == &self.thinking_level)
            .unwrap_or(0);
        self.modal = Modal::ThinkingPicker(ThinkingPickerState { levels, selected });
    }

    pub fn handle_msg(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::AgentEvent(ev) => match ev {
                AgentEvent::TextToken(tok) => {
                    if !self.running {
                        return;
                    }
                    if let Some(ChatEntry::Assistant { content, .. }) = self.entries.last_mut() {
                        content.push_str(&tok);
                    } else {
                        self.entries.push(ChatEntry::Assistant {
                            content: tok,
                            meta: None,
                        });
                    }
                }
                AgentEvent::ThinkingToken(_) => {}
                AgentEvent::ToolStart {
                    name,
                    arguments_preview,
                } => {
                    if !self.running {
                        return;
                    }
                    self.entries.push(ChatEntry::Tool {
                        name,
                        args_preview: arguments_preview,
                        done: false,
                        is_error: false,
                        output_preview: String::new(),
                    });
                }
                AgentEvent::ToolEnd {
                    name,
                    is_error,
                    output_preview,
                } => {
                    if !self.running {
                        return;
                    }
                    if let Some(ChatEntry::Tool {
                        done,
                        is_error: err_flag,
                        output_preview: out,
                        ..
                    }) = self.entries.iter_mut().rev().find(
                        |e| matches!(e, ChatEntry::Tool { name: n, done: false, .. } if *n == name),
                    ) {
                        *done = true;
                        *err_flag = is_error;
                        *out = output_preview;
                    }
                }
                AgentEvent::ConnectionLost(err) => {
                    self.connection = match &err {
                        StoreError::Unauthorized(m) => ConnectionState::AuthRequired(m.clone()),
                        other => ConnectionState::Disconnected(other.to_string()),
                    };
                    self.modal = Modal::Reconnect;
                    self.entries.push(ChatEntry::System(format!(
                        "Connection lost ({}). Local fallback is disabled — please reconnect.",
                        err
                    )));
                }
                AgentEvent::Done(_) => {
                    self.running = false;
                }
            },
            AppMsg::ApprovalNeeded {
                id,
                tool_name,
                args,
                responder,
            } => {
                self.modal = Modal::Approval(PendingApproval {
                    id,
                    tool_name,
                    args,
                    responder,
                });
            }
            AppMsg::WorkspaceCheckResult {
                workspace,
                result,
                store,
            } => match result {
                Ok(files) => {
                    self.markdown_files = files;
                    match workspace.config.backend {
                        WorkspaceBackendKind::Local => self.connection = ConnectionState::Local,
                        WorkspaceBackendKind::Notes => {
                            self.connection = ConnectionState::Connected;
                            if let Some(s) = store {
                                let _ = self.cmd_tx.send(ActorCmd::AttachWorkspace {
                                    work_dir: workspace.work_dir.clone(),
                                    store: s,
                                });
                            }
                            if matches!(self.modal, Modal::Reconnect) {
                                self.modal = Modal::None;
                            }
                        }
                    }
                    self.entries.push(ChatEntry::System(format!(
                        "Workspace '{}' active (dir: {}, store: {}, {} markdown files).",
                        workspace.config.name,
                        self.active_work_dir_display(),
                        self.store_label,
                        self.markdown_files.len()
                    )));
                }
                Err(err) => {
                    self.connection = match &err {
                        StoreError::Unauthorized(m) => ConnectionState::AuthRequired(m.clone()),
                        other => ConnectionState::Disconnected(other.to_string()),
                    };
                    if workspace.config.backend == WorkspaceBackendKind::Notes {
                        self.modal = Modal::Reconnect;
                    }
                    self.entries.push(ChatEntry::System(format!(
                        "Failed to connect workspace '{}': {}",
                        workspace.config.name, err
                    )));
                }
            },
            AppMsg::FilesRefreshed(Ok(files)) => {
                self.markdown_files = files.clone();
                if let Modal::Files(ref mut fm) = self.modal {
                    fm.files = files;
                    if fm.selected >= fm.files.len() {
                        fm.selected = fm.files.len().saturating_sub(1);
                    }
                }
            }
            AppMsg::FilesRefreshed(Err(err)) => {
                if err.is_connection_error() {
                    self.connection = match &err {
                        StoreError::Unauthorized(m) => ConnectionState::AuthRequired(m.clone()),
                        other => ConnectionState::Disconnected(other.to_string()),
                    };
                    self.modal = Modal::Reconnect;
                }
                self.entries
                    .push(ChatEntry::System(format!("File refresh error: {}", err)));
            }
            AppMsg::EditorResult(Ok(msg)) => {
                self.entries.push(ChatEntry::System(msg));
            }
            AppMsg::EditorResult(Err(err)) => {
                self.entries
                    .push(ChatEntry::System(format!("Editor error: {}", err)));
            }
            AppMsg::ModelsLoaded(Ok(models)) => {
                self.available_models = models.clone();
                if let Modal::ModelPicker(ref mut mp) = self.modal {
                    mp.loading = false;
                    mp.error = None;
                    mp.models = models;
                    let filtered_len = mp.filtered().len();
                    if mp.filter.is_empty() {
                        mp.selected = mp
                            .models
                            .iter()
                            .position(|m| m.id == self.active_model)
                            .unwrap_or(0);
                    } else if mp.selected >= filtered_len {
                        mp.selected = filtered_len.saturating_sub(1);
                    }
                }
            }
            AppMsg::ModelsLoaded(Err(err)) => {
                if let Modal::ModelPicker(ref mut mp) = self.modal {
                    mp.loading = false;
                    mp.error = Some(err);
                } else {
                    self.entries
                        .push(ChatEntry::System(format!("Failed to list models: {}", err)));
                }
            }
            AppMsg::ProviderUsageUpdated(usage) => {
                self.provider_usage = usage;
            }
            AppMsg::TurnMetrics(meta) => {
                if !self.running {
                    return;
                }
                self.usage.apply_turn(&meta);
                if let Some(ChatEntry::Assistant { meta: slot, .. }) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|e| matches!(e, ChatEntry::Assistant { .. }))
                {
                    *slot = Some(meta);
                }
            }
            AppMsg::ShellOutput { id, chunk } => {
                if let Some(ChatEntry::Shell {
                    output: slot_out, ..
                }) = self.entries.iter_mut().find(|e| match e {
                    ChatEntry::Shell { id: entry_id, .. } => *entry_id == id,
                    _ => false,
                }) {
                    slot_out.push_str(&chunk);
                }
            }
            AppMsg::ShellFinished {
                id,
                command,
                output,
                exit_code,
                duration_ms,
                record,
            } => {
                if let Some(ChatEntry::Shell {
                    output: slot_out,
                    done,
                    exit_code: slot_code,
                    duration_ms: slot_ms,
                    ..
                }) = self.entries.iter_mut().find(|e| match e {
                    ChatEntry::Shell { id: entry_id, .. } => *entry_id == id,
                    _ => false,
                }) {
                    *slot_out = output.clone();
                    *done = true;
                    *slot_code = exit_code;
                    *slot_ms = duration_ms;
                }
                if record {
                    let ws_key = self.active_workspace_key();
                    self.bang_history.record(
                        &command,
                        Some(&ws_key),
                        exit_code,
                        current_unix_secs(),
                    );
                    let _ = self.bang_history.save(&self.bang_history_path);
                    let work_dir = self.active_work_dir_path();
                    let ctx_msg =
                        format_shell_context(&work_dir, &command, exit_code, duration_ms, &output);
                    let _ = self.cmd_tx.send(ActorCmd::InjectUserMessage(ctx_msg));
                    self.persist_history();
                }
            }
            AppMsg::AgentFinished => {
                self.running = false;
                self.persist_history();
            }
            AppMsg::SystemNotice(text) => {
                self.entries.push(ChatEntry::System(text));
            }
            AppMsg::RemoteAgentStatus { status, name } => {
                self.remote_agent_state.status = status;
                self.remote_agent_state.active_name = name;
            }
            AppMsg::RemoteAgentQueueSync(items) => {
                self.remote_agent_state.queued_tasks = items;
                if let Modal::AgentQueue { ref mut selected } = self.modal {
                    let total = usize::from(self.remote_agent_state.active_task.is_some())
                        + self.remote_agent_state.queued_tasks.len();
                    if total == 0 {
                        *selected = 0;
                    } else if *selected >= total {
                        *selected = total - 1;
                    }
                }
            }
            AppMsg::RemoteAgentTaskStarted(info) => {
                self.remote_agent_state.status = RemoteAgentConnStatus::Running;
                self.remote_agent_state.active_task = Some(info);
            }
            AppMsg::RemoteAgentTaskEnded(task_id) => {
                if self
                    .remote_agent_state
                    .active_task
                    .as_ref()
                    .is_some_and(|t| t.task_id == task_id)
                {
                    self.remote_agent_state.active_task = None;
                }
                if matches!(
                    self.remote_agent_state.status,
                    RemoteAgentConnStatus::Running
                ) {
                    self.remote_agent_state.status = RemoteAgentConnStatus::Online;
                }
            }
            AppMsg::RemoteAgentNotice(msg) => {
                self.entries.push(ChatEntry::System(msg));
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> UiAction {
        // Handle active modal first
        if !matches!(self.modal, Modal::None) {
            return self.handle_modal_key(key);
        }

        // Global shortcuts
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    if self.running {
                        self.cancel_running_turn();
                        return UiAction::None;
                    }
                    if let Some(prev) = self.last_ctrl_c {
                        if prev.elapsed() < std::time::Duration::from_secs(2) {
                            self.should_quit = true;
                            return UiAction::Quit;
                        }
                    }
                    self.last_ctrl_c = Some(std::time::Instant::now());
                    self.entries.push(ChatEntry::System(
                        "Press Ctrl+C again within 2s to quit.".to_string(),
                    ));
                    return UiAction::None;
                }
                KeyCode::Char('w') => {
                    self.open_workspace_modal();
                    return UiAction::None;
                }
                KeyCode::Char('f') => {
                    self.open_files_modal();
                    return UiAction::None;
                }
                KeyCode::Char('r') => {
                    self.reconnect();
                    return UiAction::None;
                }
                KeyCode::Char('q') => {
                    self.modal = Modal::AgentQueue { selected: 0 };
                    return UiAction::None;
                }
                KeyCode::Char('a') => {
                    self.cursor = 0;
                    return UiAction::None;
                }
                KeyCode::Char('e') => {
                    self.cursor = self.input.len();
                    return UiAction::None;
                }
                KeyCode::Char('b') => {
                    self.cursor = prev_char_boundary(&self.input, self.cursor);
                    return UiAction::None;
                }
                KeyCode::Char('h') => {
                    if self.cursor > 0 {
                        let prev = prev_char_boundary(&self.input, self.cursor);
                        self.input.remove(prev);
                        self.cursor = prev;
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Char('d') => {
                    if self.cursor < self.input.len() {
                        self.input.remove(self.cursor);
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Char('u') => {
                    if self.cursor > 0 {
                        self.kill_buffer = self.input[..self.cursor].to_string();
                        self.input.drain(..self.cursor);
                        self.cursor = 0;
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Char('k') => {
                    if self.cursor < self.input.len() {
                        self.kill_buffer = self.input[self.cursor..].to_string();
                        self.input.truncate(self.cursor);
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Char('y') => {
                    if !self.kill_buffer.is_empty() {
                        let text = self.kill_buffer.clone();
                        self.input.insert_str(self.cursor, &text);
                        self.cursor += text.len();
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Left => {
                    self.cursor = prev_word_boundary(&self.input, self.cursor);
                    return UiAction::None;
                }
                KeyCode::Right => {
                    self.cursor = next_word_boundary(&self.input, self.cursor);
                    return UiAction::None;
                }
                _ => {}
            }
        }

        // Alt/Meta word-editing shortcuts
        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Char('b') => {
                    self.cursor = prev_word_boundary(&self.input, self.cursor);
                    return UiAction::None;
                }
                KeyCode::Char('f') => {
                    self.cursor = next_word_boundary(&self.input, self.cursor);
                    return UiAction::None;
                }
                KeyCode::Backspace => {
                    let start = prev_word_boundary(&self.input, self.cursor);
                    if start < self.cursor {
                        self.kill_buffer = self.input[start..self.cursor].to_string();
                        self.input.drain(start..self.cursor);
                        self.cursor = start;
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                KeyCode::Char('d') => {
                    let end = next_word_boundary(&self.input, self.cursor);
                    if end > self.cursor {
                        self.kill_buffer = self.input[self.cursor..end].to_string();
                        self.input.drain(self.cursor..end);
                        self.update_autocomplete();
                    }
                    return UiAction::None;
                }
                _ => {}
            }
        }

        // Autocomplete navigation
        if self.autocomplete.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.autocomplete = None;
                    return UiAction::None;
                }
                KeyCode::Down => {
                    if let Some(ref mut ac) = self.autocomplete {
                        if !ac.items.is_empty() {
                            if ac.trigger == '!' && !ac.selection_touched {
                                ac.selected = 0;
                                ac.selection_touched = true;
                            } else {
                                ac.selected = (ac.selected + 1) % ac.items.len();
                                ac.selection_touched = true;
                            }
                        }
                    }
                    return UiAction::None;
                }
                KeyCode::Up => {
                    if let Some(ref mut ac) = self.autocomplete {
                        if !ac.items.is_empty() {
                            if ac.trigger == '!' && !ac.selection_touched {
                                ac.selected = ac.items.len() - 1;
                                ac.selection_touched = true;
                            } else {
                                ac.selected = if ac.selected == 0 {
                                    ac.items.len() - 1
                                } else {
                                    ac.selected - 1
                                };
                                ac.selection_touched = true;
                            }
                        }
                    }
                    return UiAction::None;
                }
                KeyCode::Delete => {
                    let target = self.autocomplete.as_ref().and_then(|ac| {
                        if ac.trigger == '!' && ac.selection_touched {
                            ac.items
                                .get(ac.selected)
                                .map(|(insert, _)| (ac.selected, insert.clone()))
                        } else {
                            None
                        }
                    });
                    if let Some((prev_selected, insert)) = target {
                        let cmd = insert.strip_prefix('!').unwrap_or(&insert);
                        let removed_bang = self.bang_history.remove(cmd);
                        if removed_bang {
                            let _ = self.bang_history.save(&self.bang_history_path);
                        }
                        let hist_before = self.history.len();
                        self.history.retain(|h| h != &insert);
                        if self.history.len() != hist_before {
                            self.history_idx = None;
                            self.persist_history();
                        }
                        self.update_autocomplete();
                        if let Some(ref mut ac) = self.autocomplete {
                            if !ac.items.is_empty() {
                                ac.selected = prev_selected.min(ac.items.len() - 1);
                                ac.selection_touched = true;
                            }
                        }
                        return UiAction::None;
                    }
                }
                KeyCode::Tab => {
                    self.accept_autocomplete();
                    return UiAction::None;
                }
                KeyCode::Enter => {
                    let is_bang = self
                        .autocomplete
                        .as_ref()
                        .is_some_and(|ac| ac.trigger == '!');
                    if is_bang {
                        if let Some(ac) = self.autocomplete.take() {
                            if ac.selection_touched {
                                if let Some((insert, _)) = ac.items.get(ac.selected) {
                                    self.input = insert.clone();
                                    self.cursor = self.input.len();
                                }
                            }
                        }
                        return self.submit_input();
                    }
                    self.accept_autocomplete();
                    return UiAction::None;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('?') if self.input.is_empty() => {
                self.modal = Modal::Help(0);
            }
            KeyCode::PageUp => {
                self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(5);
            }
            KeyCode::PageDown => {
                self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(5);
            }
            KeyCode::Up => {
                if !self.history.is_empty() {
                    let idx = match self.history_idx {
                        None => self.history.len() - 1,
                        Some(0) => 0,
                        Some(i) => i - 1,
                    };
                    self.history_idx = Some(idx);
                    self.input = self.history[idx].clone();
                    self.cursor = self.input.len();
                }
            }
            KeyCode::Down => {
                if let Some(idx) = self.history_idx {
                    if idx + 1 < self.history.len() {
                        self.history_idx = Some(idx + 1);
                        self.input = self.history[idx + 1].clone();
                    } else {
                        self.history_idx = None;
                        self.input.clear();
                    }
                    self.cursor = self.input.len();
                }
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                self.input.insert(self.cursor, '\n');
                self.cursor += 1;
                self.update_autocomplete();
            }
            KeyCode::Enter => {
                return self.submit_input();
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    let prev = self.input[..self.cursor]
                        .char_indices()
                        .last()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.input.remove(prev);
                    self.cursor = prev;
                    self.update_autocomplete();
                }
            }
            KeyCode::Delete => {
                if self.cursor < self.input.len() {
                    self.input.remove(self.cursor);
                    self.update_autocomplete();
                }
            }
            KeyCode::Home => {
                if self.input.is_empty() {
                    // Clamped to exact `max_scroll` on the next draw.
                    self.scroll_from_bottom = u16::MAX;
                } else {
                    self.cursor = 0;
                }
            }
            KeyCode::End => {
                if self.input.is_empty() {
                    self.scroll_from_bottom = 0;
                } else {
                    self.cursor = self.input.len();
                }
            }
            KeyCode::Left => {
                if self.cursor > 0 {
                    self.cursor = self.input[..self.cursor]
                        .char_indices()
                        .last()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                }
            }
            KeyCode::Right => {
                if self.cursor < self.input.len() {
                    let ch = self.input[self.cursor..].chars().next().unwrap();
                    self.cursor += ch.len_utf8();
                }
            }
            KeyCode::Char(c) => {
                self.input.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                self.update_autocomplete();
            }
            _ => {}
        }
        UiAction::None
    }

    fn handle_modal_key(&mut self, key: KeyEvent) -> UiAction {
        let modal = std::mem::replace(&mut self.modal, Modal::None);
        match modal {
            Modal::AgentQueue { mut selected } => {
                let total = usize::from(self.remote_agent_state.active_task.is_some())
                    + self.remote_agent_state.queued_tasks.len();
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.modal = Modal::None;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if total > 0 {
                            selected = (selected + 1).min(total - 1);
                        }
                        self.modal = Modal::AgentQueue { selected };
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        self.modal = Modal::AgentQueue { selected };
                    }
                    KeyCode::Delete => {
                        let has_active = self.remote_agent_state.active_task.is_some();
                        if has_active && selected == 0 {
                            if let Some(active) = self.remote_agent_state.active_task.take() {
                                self.pending_agent_cancels
                                    .push(PendingAgentCancel::Active(active.task_id));
                                self.entries.push(ChatEntry::System(format!(
                                    "[remote] Cancelling active task from {} ({})...",
                                    active.caller, active.origin
                                )));
                            }
                        } else {
                            let q_idx = selected - usize::from(has_active);
                            if q_idx < self.remote_agent_state.queued_tasks.len() {
                                let removed = self.remote_agent_state.queued_tasks.remove(q_idx);
                                self.pending_agent_cancels
                                    .push(PendingAgentCancel::Queued(removed.task_id));
                                self.entries.push(ChatEntry::System(format!(
                                    "[remote] Cancelled queued task from {} ({}).",
                                    removed.caller, removed.origin
                                )));
                            }
                        }
                        let new_total = usize::from(self.remote_agent_state.active_task.is_some())
                            + self.remote_agent_state.queued_tasks.len();
                        let clamped = if new_total == 0 {
                            0
                        } else {
                            selected.min(new_total - 1)
                        };
                        self.modal = Modal::AgentQueue { selected: clamped };
                    }
                    _ => {
                        self.modal = Modal::AgentQueue { selected };
                    }
                }
            }
            Modal::Help(mut scroll) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter | KeyCode::Char('?') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.modal = Modal::Help(scroll);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Modal::Help(scroll);
                }
                KeyCode::PageDown => {
                    scroll = scroll.saturating_add(8);
                    self.modal = Modal::Help(scroll);
                }
                KeyCode::PageUp => {
                    scroll = scroll.saturating_sub(8);
                    self.modal = Modal::Help(scroll);
                }
                KeyCode::Home => {
                    self.modal = Modal::Help(0);
                }
                KeyCode::End => {
                    self.modal = Modal::Help(u16::MAX);
                }
                _ => self.modal = Modal::Help(scroll),
            },
            Modal::Reconnect => match key.code {
                KeyCode::Char('r') | KeyCode::Char('R') => self.reconnect(),
                KeyCode::Char('w') | KeyCode::Char('W') => self.open_workspace_modal(),
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    let url = self
                        .workspace
                        .as_ref()
                        .and_then(|w| w.config.notes.as_ref())
                        .map(|n| n.url.clone())
                        .unwrap_or_else(|| "http://localhost:9527".to_string());
                    self.entries.push(ChatEntry::System(format!(
                        "Run `rune tui login --notes-url {}` in another terminal, then press [r] to reconnect.",
                        url
                    )));
                    self.modal = Modal::Reconnect;
                }
                KeyCode::Char('q') | KeyCode::Char('Q') => {
                    self.should_quit = true;
                    return UiAction::Quit;
                }
                _ => self.modal = Modal::Reconnect,
            },
            Modal::Approval(pending) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    let _ = pending.responder.send(ApprovalDecision::Deny);
                    self.cancel_running_turn();
                    return UiAction::None;
                }
                let decision = match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => Some(ApprovalDecision::AllowOnce),
                    KeyCode::Char('a') | KeyCode::Char('A') => Some(ApprovalDecision::AllowAlways),
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        Some(ApprovalDecision::Deny)
                    }
                    _ => None,
                };
                if let Some(d) = decision {
                    let _ = pending.responder.send(d);
                } else {
                    self.modal = Modal::Approval(pending);
                }
            }
            Modal::Files(mut fm) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !fm.files.is_empty() {
                        fm.selected = (fm.selected + 1) % fm.files.len();
                    }
                    self.modal = Modal::Files(fm);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !fm.files.is_empty() {
                        fm.selected = if fm.selected == 0 {
                            fm.files.len() - 1
                        } else {
                            fm.selected - 1
                        };
                    }
                    self.modal = Modal::Files(fm);
                }
                KeyCode::Enter => {
                    if let Some(f) = fm.files.get(fm.selected) {
                        let ref_text = format!("@note:{} ", f);
                        self.input.insert_str(self.cursor, &ref_text);
                        self.cursor += ref_text.len();
                    }
                }
                KeyCode::Char('e') => {
                    if let Some(f) = fm.files.get(fm.selected).cloned() {
                        return UiAction::OpenEditor { filename: f };
                    }
                }
                _ => self.modal = Modal::Files(fm),
            },
            Modal::ModelPicker(mut mp) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Down => {
                    let len = mp.filtered().len();
                    if len > 0 {
                        mp.selected = (mp.selected + 1) % len;
                    }
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::Up => {
                    let len = mp.filtered().len();
                    if len > 0 {
                        mp.selected = if mp.selected == 0 {
                            len - 1
                        } else {
                            mp.selected - 1
                        };
                    }
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::PageDown => {
                    let len = mp.filtered().len();
                    if len > 0 {
                        mp.selected = (mp.selected + 10).min(len - 1);
                    }
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::PageUp => {
                    let len = mp.filtered().len();
                    if len > 0 {
                        mp.selected = mp.selected.saturating_sub(10);
                    }
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::Home => {
                    mp.selected = 0;
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::End => {
                    let len = mp.filtered().len();
                    if len > 0 {
                        mp.selected = len - 1;
                    }
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::Enter => {
                    if let Some(m) = mp.filtered().get(mp.selected).map(|m| (*m).clone()) {
                        self.active_model = m.id.clone();
                        let cw = m.context_window.map(|v| v as usize);
                        let _ = self.cmd_tx.send(ActorCmd::SetModel {
                            model: m.id.clone(),
                            context_window: cw,
                        });
                        self.entries
                            .push(ChatEntry::System(format!("Model set to '{}'", m.id)));
                    } else {
                        self.modal = Modal::ModelPicker(mp);
                    }
                }
                KeyCode::Backspace => {
                    mp.filter.pop();
                    mp.selected = 0;
                    self.modal = Modal::ModelPicker(mp);
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    mp.filter.push(c);
                    mp.selected = 0;
                    self.modal = Modal::ModelPicker(mp);
                }
                _ => self.modal = Modal::ModelPicker(mp),
            },
            Modal::ThinkingPicker(mut tp) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !tp.levels.is_empty() {
                        tp.selected = (tp.selected + 1) % tp.levels.len();
                    }
                    self.modal = Modal::ThinkingPicker(tp);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !tp.levels.is_empty() {
                        tp.selected = if tp.selected == 0 {
                            tp.levels.len() - 1
                        } else {
                            tp.selected - 1
                        };
                    }
                    self.modal = Modal::ThinkingPicker(tp);
                }
                KeyCode::Enter => {
                    if let Some(level) = tp.levels.get(tp.selected).cloned() {
                        self.thinking_level = level.clone();
                        let _ = self.cmd_tx.send(ActorCmd::SetThinking(level.clone()));
                        self.entries
                            .push(ChatEntry::System(format!("Thinking set to '{}'", level)));
                    }
                }
                _ => self.modal = Modal::ThinkingPicker(tp),
            },
            Modal::WorkspaceManager(mut wm) => match wm.mode {
                WsModalMode::List => match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Char('n') => {
                        wm.load_for_new(&self.cwd);
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('e') => {
                        if let Some(entry) = wm.workspaces.get(wm.selected).cloned() {
                            wm.load_for_edit(&entry);
                        }
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('d') | KeyCode::Delete => {
                        if let Some(entry) = wm.workspaces.get(wm.selected) {
                            wm.mode = WsModalMode::ConfirmDelete {
                                name: entry.config.name.clone(),
                                source: entry.source.clone(),
                            };
                            wm.error = None;
                        }
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !wm.workspaces.is_empty() {
                            wm.selected = (wm.selected + 1) % wm.workspaces.len();
                        }
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if !wm.workspaces.is_empty() {
                            wm.selected = if wm.selected == 0 {
                                wm.workspaces.len() - 1
                            } else {
                                wm.selected - 1
                            };
                        }
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Enter => {
                        if let Some(entry) = wm.workspaces.get(wm.selected).cloned() {
                            let cfg = entry.config;
                            let base_dir = match &entry.source {
                                WorkspaceSource::ProjectFile(p) => {
                                    p.parent().and_then(|d| d.parent()).map(|d| d.to_path_buf())
                                }
                                _ => None,
                            };
                            let work_dir = match cfg.work_dir.as_deref() {
                                Some(raw) if !raw.trim().is_empty() => {
                                    let expanded = expand_tilde(raw.trim());
                                    if expanded.is_absolute() {
                                        expanded
                                    } else if let Some(ref base) = base_dir {
                                        base.join(expanded)
                                    } else {
                                        expanded
                                    }
                                }
                                _ => base_dir
                                    .clone()
                                    .unwrap_or_else(|| default_global_work_dir(&cfg.name)),
                            };
                            let local_notes_dir = if cfg.backend == WorkspaceBackendKind::Local {
                                Some(
                                    cfg.local
                                        .as_ref()
                                        .map(|l| {
                                            let p = expand_tilde(&l.path);
                                            if p.is_absolute() {
                                                p
                                            } else {
                                                work_dir.join(p)
                                            }
                                        })
                                        .unwrap_or_else(|| {
                                            if base_dir.is_some() {
                                                work_dir.join(".rune").join("notes")
                                            } else {
                                                default_global_notes_dir(&cfg.name)
                                            }
                                        }),
                                )
                            } else {
                                None
                            };
                            let resolved = ResolvedWorkspace {
                                config: cfg,
                                source: entry.source,
                                work_dir,
                                local_notes_dir,
                            };
                            self.activate_workspace(resolved);
                        }
                    }
                    _ => self.modal = Modal::WorkspaceManager(wm),
                },
                WsModalMode::Create => match key.code {
                    KeyCode::Esc => {
                        if !wm.workspaces.is_empty() {
                            wm.mode = WsModalMode::List;
                            wm.editing_original = None;
                            wm.error = None;
                            self.modal = Modal::WorkspaceManager(wm);
                        }
                    }
                    KeyCode::Tab | KeyCode::Down => {
                        wm.active_field = wm.active_field.next(wm.backend, wm.agent_enabled);
                        wm.reset_cursor_to_end();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        wm.active_field = wm.active_field.prev(wm.backend, wm.agent_enabled);
                        wm.reset_cursor_to_end();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Left => {
                        wm.move_left();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Right => {
                        wm.move_right();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Home => {
                        wm.move_home();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        wm.move_home();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::End => {
                        wm.move_end();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        wm.move_end();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Delete => {
                        wm.delete_forward();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char(' ')
                        if matches!(
                            wm.active_field,
                            CreateField::Backend
                                | CreateField::AgentEnabled
                                | CreateField::AgentAllowOthers
                                | CreateField::AgentAllowAi
                                | CreateField::SaveTarget
                        ) =>
                    {
                        match wm.active_field {
                            CreateField::Backend => {
                                wm.backend = match wm.backend {
                                    WorkspaceBackendKind::Notes => WorkspaceBackendKind::Local,
                                    WorkspaceBackendKind::Local => WorkspaceBackendKind::Notes,
                                };
                            }
                            CreateField::AgentEnabled => {
                                wm.agent_enabled = !wm.agent_enabled;
                                if wm.agent_enabled && wm.agent_name.trim().is_empty() {
                                    wm.agent_name = sanitize_remote_agent_name(&wm.name);
                                }
                            }
                            CreateField::AgentAllowOthers => {
                                wm.agent_allow_others = !wm.agent_allow_others;
                            }
                            CreateField::AgentAllowAi => {
                                wm.agent_allow_ai = !wm.agent_allow_ai;
                            }
                            CreateField::SaveTarget => {
                                wm.save_target = match wm.save_target {
                                    SaveTarget::Project => SaveTarget::Global,
                                    SaveTarget::Global => SaveTarget::Project,
                                };
                            }
                            _ => {}
                        }
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Enter => match self.build_remote_agent_config_from_modal(&wm) {
                        Err(err) => {
                            wm.error = Some(err);
                            self.modal = Modal::WorkspaceManager(wm);
                        }
                        Ok(new_agent) => {
                            let editing_active = wm
                                .editing_original
                                .as_ref()
                                .zip(self.workspace.as_ref())
                                .is_some_and(|((_, orig_src), active)| orig_src == &active.source);
                            let old_agent = self
                                .workspace
                                .as_ref()
                                .and_then(|w| w.config.remote_agent.as_ref());
                            if editing_active
                                && Self::remote_agent_config_changed(old_agent, new_agent.as_ref())
                                && self.remote_agent_state.has_active_or_queued()
                            {
                                wm.mode = WsModalMode::ConfirmAgentReload;
                                wm.error = None;
                                self.modal = Modal::WorkspaceManager(wm);
                            } else if let Err(err) = self.commit_new_workspace(&wm) {
                                wm.error = Some(err);
                                self.modal = Modal::WorkspaceManager(wm);
                            }
                        }
                    },
                    KeyCode::Backspace => {
                        wm.backspace();
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char(c) => {
                        wm.insert_char(c);
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    _ => self.modal = Modal::WorkspaceManager(wm),
                },
                WsModalMode::ConfirmDelete { name, source } => match key.code {
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        wm.mode = WsModalMode::List;
                        wm.error = None;
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        wm.mode = WsModalMode::List;
                        self.delete_workspace_entry(wm, &name, &source);
                    }
                    _ => {
                        wm.mode = WsModalMode::ConfirmDelete { name, source };
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                },
                WsModalMode::ConfirmAgentReload => match key.code {
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        wm.mode = WsModalMode::Create;
                        wm.error = None;
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        wm.mode = WsModalMode::Create;
                        if let Err(err) = self.commit_new_workspace(&wm) {
                            wm.error = Some(err);
                            self.modal = Modal::WorkspaceManager(wm);
                        } else {
                            self.pending_agent_reconcile = true;
                            self.entries.push(ChatEntry::System(
                                "Remote agent settings updated; active/queued remote tasks will be aborted."
                                    .to_string(),
                            ));
                        }
                    }
                    _ => {
                        wm.mode = WsModalMode::ConfirmAgentReload;
                        self.modal = Modal::WorkspaceManager(wm);
                    }
                },
            },
            Modal::None => {}
        }
        UiAction::None
    }

    fn delete_workspace_entry(
        &mut self,
        mut wm: WorkspaceModalState,
        name: &str,
        source: &WorkspaceSource,
    ) {
        let notice = match source {
            WorkspaceSource::ProjectFile(pf) => {
                if let Err(err) = std::fs::remove_file(pf) {
                    wm.error = Some(format!("Failed to delete '{}': {}", pf.display(), err));
                    wm.mode = WsModalMode::List;
                    self.modal = Modal::WorkspaceManager(wm);
                    return;
                }
                format!("Deleted project workspace '{}' ({}).", name, pf.display())
            }
            WorkspaceSource::GlobalRegistry { path, .. } => {
                if let Err(err) = remove_global_workspace(path, name) {
                    wm.error = Some(err);
                    wm.mode = WsModalMode::List;
                    self.modal = Modal::WorkspaceManager(wm);
                    return;
                }
                format!("Removed global workspace '{}'.", name)
            }
            WorkspaceSource::Cli => format!("Closed workspace '{}'.", name),
        };
        if self
            .workspace
            .as_ref()
            .map(|w| w.config.name == name && &w.source == source)
            .unwrap_or(false)
        {
            self.workspace = None;
            self.history_path = None;
            self.usage = SessionUsage::default();
            self.store_label = "none".to_string();
            self.connection = ConnectionState::Unconfigured;
            self.markdown_files.clear();
            self.pending_agent_reconcile = true;
        }
        wm.workspaces =
            WorkspaceModalState::collect_entries(&self.global_workspaces_path, &self.cwd);
        if wm.selected >= wm.workspaces.len() {
            wm.selected = wm.workspaces.len().saturating_sub(1);
        }
        wm.mode = if wm.workspaces.is_empty() {
            WsModalMode::Create
        } else {
            WsModalMode::List
        };
        self.entries.push(ChatEntry::System(notice));
        self.modal = Modal::WorkspaceManager(wm);
    }

    pub fn remote_agent_config_changed(
        old: Option<&RemoteAgentConfig>,
        new: Option<&RemoteAgentConfig>,
    ) -> bool {
        old != new
    }

    pub fn build_remote_agent_config_from_modal(
        &self,
        wm: &WorkspaceModalState,
    ) -> Result<Option<RemoteAgentConfig>, String> {
        if wm.backend != WorkspaceBackendKind::Notes {
            return Ok(None);
        }
        if !wm.agent_enabled {
            if wm.agent_name.trim().is_empty()
                && wm.agent_description.trim().is_empty()
                && !wm.agent_allow_others
                && !wm.agent_allow_ai
                && wm.agent_task_timeout.trim().is_empty()
            {
                return Ok(None);
            }
            let description = validate_remote_agent_description(Some(&wm.agent_description))?;
            let task_timeout_secs = parse_remote_agent_task_timeout(&wm.agent_task_timeout)?;
            let (existing_roles, existing_peer) = self
                .workspace
                .as_ref()
                .and_then(|w| w.config.remote_agent.as_ref())
                .map(|a| (a.roles.clone(), a.allow_peer_delegate))
                .unwrap_or_default();
            return Ok(Some(RemoteAgentConfig {
                enabled: false,
                name: wm.agent_name.trim().to_string(),
                allow_others: wm.agent_allow_others,
                allow_ai: wm.agent_allow_ai,
                description,
                task_timeout_secs,
                roles: existing_roles,
                allow_peer_delegate: existing_peer,
            }));
        }
        let name = validate_remote_agent_name(&wm.agent_name)?;
        let description = validate_remote_agent_description(Some(&wm.agent_description))?;
        let task_timeout_secs = parse_remote_agent_task_timeout(&wm.agent_task_timeout)?;
        let (existing_roles, existing_peer) = self
            .workspace
            .as_ref()
            .and_then(|w| w.config.remote_agent.as_ref())
            .map(|a| (a.roles.clone(), a.allow_peer_delegate))
            .unwrap_or_default();
        Ok(Some(RemoteAgentConfig {
            enabled: true,
            name,
            allow_others: wm.agent_allow_others,
            allow_ai: wm.agent_allow_ai,
            description,
            task_timeout_secs,
            roles: existing_roles,
            allow_peer_delegate: existing_peer,
        }))
    }

    fn commit_new_workspace(&mut self, wm: &WorkspaceModalState) -> Result<(), String> {
        let name = wm.name.trim().to_string();
        if name.is_empty() {
            return Err("Workspace name is required".to_string());
        }
        let remote_agent = self.build_remote_agent_config_from_modal(wm)?;
        let old_agent = self
            .workspace
            .as_ref()
            .and_then(|w| w.config.remote_agent.clone());
        let work_dir_path = if wm.work_dir.trim().is_empty() {
            self.cwd.clone()
        } else {
            expand_tilde(wm.work_dir.trim())
        };

        let (notes, local, local_notes_dir) = match wm.backend {
            WorkspaceBackendKind::Notes => {
                let url = wm.notes_url.trim().trim_end_matches('/').to_string();
                let nb = wm.notebook.trim().to_string();
                if url.is_empty() || nb.is_empty() {
                    return Err("Both Server URL and Notebook name are required".to_string());
                }
                (Some(NotesBinding { url, notebook: nb }), None, None)
            }
            WorkspaceBackendKind::Local => {
                let raw = if wm.local_path.trim().is_empty() {
                    ".rune/notes".to_string()
                } else {
                    wm.local_path.trim().to_string()
                };
                let expanded = expand_tilde(&raw);
                let resolved_notes = if expanded.is_absolute() {
                    expanded
                } else {
                    work_dir_path.join(expanded)
                };
                (None, Some(LocalBinding { path: raw }), Some(resolved_notes))
            }
        };

        let (config, source) = match wm.save_target {
            SaveTarget::Project => {
                let project_cfg = WorkspaceConfig {
                    name,
                    work_dir: None, // keep project `.rune/workspace.toml` portable across machines
                    backend: wm.backend,
                    notes,
                    local,
                    remote_agent: remote_agent.clone(),
                };
                let p = save_project_workspace(&work_dir_path, &project_cfg)?;
                (project_cfg, WorkspaceSource::ProjectFile(p))
            }
            SaveTarget::Global => {
                let global_cfg = WorkspaceConfig {
                    name: name.clone(),
                    work_dir: Some(work_dir_path.to_string_lossy().to_string()),
                    backend: wm.backend,
                    notes,
                    local,
                    remote_agent: remote_agent.clone(),
                };
                upsert_global_workspace(&self.global_workspaces_path, global_cfg.clone(), true)?;
                (
                    global_cfg,
                    WorkspaceSource::GlobalRegistry {
                        name,
                        path: self.global_workspaces_path.clone(),
                    },
                )
            }
        };

        // If editing an existing workspace and its identity/storage location changed,
        // clean up the old entry so we never leave stale duplicates behind.
        if let Some((ref old_name, ref old_source)) = wm.editing_original {
            if old_source != &source {
                match old_source {
                    WorkspaceSource::ProjectFile(old_pf) => {
                        let _ = std::fs::remove_file(old_pf);
                    }
                    WorkspaceSource::GlobalRegistry { path, .. } => {
                        let _ = remove_global_workspace(path, old_name);
                    }
                    WorkspaceSource::Cli => {}
                }
            }
        }

        let resolved = ResolvedWorkspace {
            config,
            source,
            work_dir: work_dir_path,
            local_notes_dir,
        };
        if Self::remote_agent_config_changed(
            old_agent.as_ref(),
            resolved.config.remote_agent.as_ref(),
        ) {
            self.pending_agent_reconcile = true;
        }
        self.activate_workspace(resolved);
        Ok(())
    }

    fn submit_input(&mut self) -> UiAction {
        match parse_bang_input(&self.input) {
            BangInput::Empty => {
                self.history_idx = None;
                self.input.clear();
                self.cursor = 0;
                self.autocomplete = None;
                return UiAction::None;
            }
            BangInput::Command { command, record } => {
                if record {
                    self.history.push(format!("!{}", command));
                }
                self.history_idx = None;
                self.input.clear();
                self.cursor = 0;
                self.autocomplete = None;
                self.spawn_shell_command(command, record);
                return UiAction::None;
            }
            BangInput::NotBang => {}
        }

        let text = self.input.trim().to_string();
        if text.is_empty() {
            return UiAction::None;
        }
        self.history.push(text.clone());
        self.history_idx = None;
        self.input.clear();
        self.cursor = 0;
        self.autocomplete = None;

        if text.starts_with('/') {
            let mut parts = text.splitn(2, ' ');
            let cmd = parts.next().unwrap_or("");
            let arg = parts.next().unwrap_or("").trim();
            match cmd {
                "/ws" | "/workspace" => self.open_workspace_modal(),
                "/files" => self.open_files_modal(),
                "/reconnect" => self.reconnect(),
                "/login" => {
                    let url = self
                        .workspace
                        .as_ref()
                        .and_then(|w| w.config.notes.as_ref())
                        .map(|n| n.url.clone())
                        .unwrap_or_else(|| "http://localhost:9527".to_string());
                    self.entries.push(ChatEntry::System(format!(
                        "Authenticate with: rune tui login --notes-url {}",
                        url
                    )));
                }
                "/model" if !arg.is_empty() => {
                    self.active_model = arg.to_string();
                    let cw = self
                        .available_models
                        .iter()
                        .find(|m| m.id == arg)
                        .and_then(|m| m.context_window.map(|v| v as usize));
                    let _ = self.cmd_tx.send(ActorCmd::SetModel {
                        model: arg.to_string(),
                        context_window: cw,
                    });
                    self.entries
                        .push(ChatEntry::System(format!("Model set to '{}'", arg)));
                }
                "/model" => self.open_model_picker(),
                "/thinking" if !arg.is_empty() => {
                    self.thinking_level = arg.to_string();
                    let _ = self.cmd_tx.send(ActorCmd::SetThinking(arg.to_string()));
                    self.entries
                        .push(ChatEntry::System(format!("Thinking set to '{}'", arg)));
                }
                "/thinking" => self.open_thinking_picker(),
                "/policy" => {
                    self.entries.push(ChatEntry::System(format!(
                        "Policy mode: {} (store: {})",
                        self.policy_mode, self.store_label
                    )));
                }
                "/clear" => {
                    self.entries.clear();
                    self.usage = SessionUsage::default();
                    self.scroll_from_bottom = 0;
                    if let Some(ref path) = self.history_path {
                        clear_history_file(path);
                    }
                    let _ = self.cmd_tx.send(ActorCmd::ClearHistory);
                }
                "/queue" => self.modal = Modal::AgentQueue { selected: 0 },
                "/help" => self.modal = Modal::Help(0),
                "/quit" | "/exit" => {
                    self.should_quit = true;
                    return UiAction::Quit;
                }
                other => self
                    .entries
                    .push(ChatEntry::System(format!("Unknown command: {}", other))),
            }
            return UiAction::None;
        }

        if self.running {
            self.entries.push(ChatEntry::System(
                "Agent is still running the previous turn.".to_string(),
            ));
            return UiAction::None;
        }

        self.entries.push(ChatEntry::User(text.clone()));
        self.running = true;
        self.scroll_from_bottom = 0;
        let _ = self.cmd_tx.send(ActorCmd::SendPrompt(text));
        UiAction::None
    }

    fn update_autocomplete(&mut self) {
        let before = &self.input[..self.cursor];
        if let Some(rest) = before.strip_prefix('!') {
            // Incognito `! ` disables history autocomplete so secrets aren't distracted by history.
            if rest.chars().next().is_some_and(|c| c.is_whitespace()) {
                self.autocomplete = None;
                return;
            }
            let ws_key = self.active_workspace_key();
            let matches = self.bang_history.filter(rest, Some(&ws_key));
            if matches.is_empty() {
                self.autocomplete = None;
                return;
            }
            let items: Vec<(String, String)> = matches
                .into_iter()
                .map(|e| {
                    let insert = format!("!{}", e.cmd);
                    let label = if e.count > 1 {
                        format!("!{}  ×{}", e.cmd, e.count)
                    } else {
                        insert.clone()
                    };
                    (insert, label)
                })
                .collect();
            self.autocomplete = Some(AutocompleteState {
                trigger: '!',
                query: rest.to_lowercase(),
                items,
                selected: 0,
                selection_touched: false,
                total_count: self.bang_history.len(),
            });
            return;
        }

        let token_start = before
            .rfind(|c: char| c.is_whitespace())
            .map(|i| i + 1)
            .unwrap_or(0);
        let token = &before[token_start..];
        let mut chars = token.chars();
        let Some(trigger) = chars.next() else {
            self.autocomplete = None;
            return;
        };
        let query = chars.as_str().to_lowercase();

        let items: Vec<(String, String)> = match trigger {
            '/' if token_start == 0 => SLASH_COMMANDS
                .iter()
                .filter(|(cmd, _)| cmd[1..].to_lowercase().starts_with(&query))
                .map(|(cmd, desc)| (format!("{} ", cmd), format!("{} — {}", cmd, desc)))
                .collect(),
            '+' => self
                .skills
                .iter()
                .filter(|s| s.to_lowercase().contains(&query))
                .map(|s| (format!("+{} ", s), format!("+{}", s)))
                .collect(),
            '@' => {
                let mut out: Vec<(String, String)> = self
                    .markdown_files
                    .iter()
                    .filter(|f| {
                        f.to_lowercase().contains(&query)
                            || format!("note:{}", f).to_lowercase().contains(&query)
                    })
                    .take(8)
                    .map(|f| (format!("@note:{} ", f), format!("@note:{} (workspace)", f)))
                    .collect();
                for lf in &self.local_files {
                    if lf.to_lowercase().contains(&query) {
                        out.push((format!("@{} ", lf), format!("@{}", lf)));
                    }
                    if out.len() >= 14 {
                        break;
                    }
                }
                out
            }
            _ => Vec::new(),
        };

        if items.is_empty() {
            self.autocomplete = None;
        } else {
            let total_count = items.len();
            self.autocomplete = Some(AutocompleteState {
                trigger,
                query,
                items,
                selected: 0,
                selection_touched: true,
                total_count,
            });
        }
    }

    fn accept_autocomplete(&mut self) {
        let Some(ac) = self.autocomplete.take() else {
            return;
        };
        let Some((insert, _)) = ac.items.get(ac.selected) else {
            return;
        };
        let before = &self.input[..self.cursor];
        let token_start = if ac.trigger == '!' {
            0
        } else {
            before
                .rfind(|c: char| c.is_whitespace())
                .map(|i| i + 1)
                .unwrap_or(0)
        };
        let tail = self.input[self.cursor..].to_string();
        self.input.truncate(token_start);
        self.input.push_str(insert);
        self.cursor = self.input.len();
        self.input.push_str(&tail);
    }
}

fn decode_utf8_chunk(pending: &mut Vec<u8>, bytes: &[u8], flush: bool) -> String {
    if !bytes.is_empty() {
        pending.extend_from_slice(bytes);
    }
    let mut out = String::new();
    while !pending.is_empty() {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    let valid = std::str::from_utf8(&pending[..valid_up_to]).unwrap();
                    out.push_str(valid);
                }
                if let Some(err_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    pending.drain(..valid_up_to + err_len);
                } else {
                    pending.drain(..valid_up_to);
                    if flush {
                        out.push('\u{FFFD}');
                        pending.clear();
                    }
                    break;
                }
            }
        }
    }
    out.replace("\r\n", "\n")
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let clamped = idx.min(s.len());
    s[..clamped]
        .char_indices()
        .last()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn prev_word_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos > 0 {
        let prev = prev_char_boundary(s, pos);
        let ch = s[prev..pos].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        pos = prev;
    }
    while pos > 0 {
        let prev = prev_char_boundary(s, pos);
        let ch = s[prev..pos].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            break;
        }
        pos = prev;
    }
    pos
}

fn next_word_boundary(s: &str, idx: usize) -> usize {
    let mut pos = idx.min(s.len());
    while pos < s.len() {
        let ch = s[pos..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        pos += ch.len_utf8();
    }
    while pos < s.len() {
        let ch = s[pos..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            break;
        }
        pos += ch.len_utf8();
    }
    pos
}

fn scan_local_files(root: &PathBuf) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in rd.flatten().take(128) {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if entry.path().is_dir() {
            out.push(format!("{}/", name));
        } else {
            out.push(name);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_app() -> (
        App,
        tempfile::TempDir,
        mpsc::UnboundedReceiver<ActorCmd>,
        mpsc::UnboundedReceiver<AppMsg>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "test-model".to_string(),
            "low".to_string(),
            "confirm".to_string(),
            vec!["research".to_string()],
            cmd_tx,
            msg_tx,
        );
        app.global_workspaces_path = tmp.path().join("workspaces.toml");
        app.credentials_path = tmp.path().join("tui_credentials.json");
        app.bang_history_path = tmp.path().join("tui_bang_history.json");
        app.bang_history = BangHistory::default();
        (app, tmp, cmd_rx, msg_rx)
    }

    #[test]
    fn test_autocomplete_triggers_for_slash_plus_and_at_note() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.markdown_files = vec!["2026-12-19-plan.md".to_string()];

        for c in "/ws".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(app.autocomplete.is_some());
        assert_eq!(app.autocomplete.as_ref().unwrap().trigger, '/');
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.input, "/ws ");

        for c in "+res".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.autocomplete.as_ref().unwrap().trigger, '+');
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.input, "/ws +research ");

        for c in "@plan".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(app.autocomplete.as_ref().unwrap().trigger, '@');
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.input, "/ws +research @note:2026-12-19-plan.md ");
    }

    #[test]
    fn test_connection_lost_opens_reconnect_modal_without_local_fallback() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.handle_msg(AppMsg::AgentEvent(AgentEvent::ConnectionLost(
            StoreError::Unreachable("connection refused".to_string()),
        )));
        assert!(matches!(app.connection, ConnectionState::Disconnected(_)));
        assert!(matches!(app.modal, Modal::Reconnect));
    }

    #[test]
    fn test_approval_modal_returns_decision() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        let (tx, mut rx) = oneshot::channel();
        app.handle_msg(AppMsg::ApprovalNeeded {
            id: "1".to_string(),
            tool_name: "delete_markdown".to_string(),
            args: serde_json::json!({"filename": "old.md"}),
            responder: tx,
        });
        assert!(matches!(app.modal, Modal::Approval(_)));
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(matches!(app.modal, Modal::None));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::AllowAlways);
    }

    #[tokio::test]
    async fn test_create_workspace_modal_saves_project_only_by_default() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState {
                mode: WsModalMode::Create,
                save_target: SaveTarget::Project,
                ..
            })
        ));
        // Toggle backend to Notes (Field: Name -> WorkDir -> Backend)
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.backend, WorkspaceBackendKind::Notes);
        } else {
            panic!("expected workspace modal");
        }
        // Submit creation — Project only, Global file must NOT be created
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(tmp.path().join(".rune").join("workspace.toml").is_file());
        assert!(!app.global_workspaces_path.exists());
        assert_eq!(
            app.workspace.as_ref().unwrap().config.backend,
            WorkspaceBackendKind::Notes
        );
    }

    #[tokio::test]
    async fn test_create_workspace_modal_saves_global_only_when_toggled() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        // Move to SaveTarget (Local backend: Name -> WorkDir -> Backend -> LocalPath -> SaveTarget)
        for _ in 0..4 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.active_field, CreateField::SaveTarget);
            assert_eq!(wm.save_target, SaveTarget::Global);
        } else {
            panic!("expected workspace modal");
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.global_workspaces_path.is_file());
        assert!(!tmp.path().join(".rune").join("workspace.toml").exists());
        assert!(matches!(
            app.workspace.as_ref().unwrap().source,
            WorkspaceSource::GlobalRegistry { .. }
        ));
    }

    #[test]
    fn test_workspace_modal_cursor_editing_and_unicode() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));

        // Clear default name and type CJK + ASCII with mid-string cursor moves
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.name = "筆記".to_string();
            wm.reset_cursor_to_end();
        }
        // Move left 1 char (before '記') and insert 'A'
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.name, "筆A記");
            assert_eq!(wm.active_cursor_clamped(), "筆A".len());
        } else {
            panic!("expected workspace modal");
        }

        // Delete forward removes '記'
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.name, "筆A");
        }

        // Home + insert 'x' prepends
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.name, "x筆A");
            assert_eq!(wm.active_cursor_clamped(), 1);
        }

        // Switching field with Tab resets cursor to end of WorkDir
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.active_field, CreateField::WorkDir);
            assert_eq!(wm.active_cursor_clamped(), wm.work_dir.len());
        }
    }

    #[tokio::test]
    async fn test_delete_workspace_modal_confirm_and_cancel() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        let proj_cfg = WorkspaceConfig {
            name: "proj-ws".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        let proj_file = save_project_workspace(tmp.path(), &proj_cfg).unwrap();
        let global_cfg = WorkspaceConfig {
            name: "global-ws".to_string(),
            work_dir: Some(tmp.path().join("other").to_string_lossy().to_string()),
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        upsert_global_workspace(&app.global_workspaces_path, global_cfg, true).unwrap();
        app.workspace = Some(ResolvedWorkspace {
            config: proj_cfg,
            source: WorkspaceSource::ProjectFile(proj_file.clone()),
            work_dir: tmp.path().to_path_buf(),
            local_notes_dir: Some(tmp.path().join(".rune").join("notes")),
        });

        // First entry is project workspace; press 'd' -> ConfirmDelete
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState {
                mode: WsModalMode::ConfirmDelete {
                    ref name,
                    source: WorkspaceSource::ProjectFile(_),
                },
                ..
            }) if name == "proj-ws"
        ));

        // Cancel keeps project file intact
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(proj_file.exists());

        // Confirm deletes ONLY project file and clears active workspace
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(!proj_file.exists());
        assert!(app.workspace.is_none());
        assert_eq!(app.connection, ConnectionState::Unconfigured);
        // Global entry still remains
        assert_eq!(
            load_global_workspaces(&app.global_workspaces_path)
                .unwrap()
                .workspaces
                .len(),
            1
        );

        // Delete remaining global entry -> list becomes empty -> switches to Create
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(load_global_workspaces(&app.global_workspaces_path)
            .unwrap()
            .workspaces
            .is_empty());
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState {
                mode: WsModalMode::Create,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn test_edit_workspace_rename_and_migrate_target() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        let proj_cfg = WorkspaceConfig {
            name: "old-name".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        let proj_file = save_project_workspace(tmp.path(), &proj_cfg).unwrap();

        // Open list -> press 'e' -> verify prefilled fields
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert_eq!(wm.mode, WsModalMode::Create);
            assert!(wm.editing_original.is_some());
            assert_eq!(wm.name, "old-name");
            assert_eq!(wm.save_target, SaveTarget::Project);
        } else {
            panic!("expected workspace modal in edit mode");
        }

        // Rename to "new-name" and switch SaveTarget from Project -> Global
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.name = "new-name".to_string();
            wm.reset_cursor_to_end();
        }
        // Local backend: Name -> WorkDir -> Backend -> LocalPath -> SaveTarget (4 Tabs)
        for _ in 0..4 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // Old project file removed, new global entry created
        assert!(!proj_file.exists());
        let global = load_global_workspaces(&app.global_workspaces_path).unwrap();
        assert_eq!(global.workspaces.len(), 1);
        assert_eq!(global.workspaces[0].name, "new-name");
        assert_eq!(app.workspace.as_ref().unwrap().config.name, "new-name");

        // Edit the global entry again to rename it -> must NOT leave stale duplicate
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.name = "renamed-global".to_string();
            wm.reset_cursor_to_end();
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let global2 = load_global_workspaces(&app.global_workspaces_path).unwrap();
        assert_eq!(global2.workspaces.len(), 1);
        assert_eq!(global2.workspaces[0].name, "renamed-global");
    }

    #[tokio::test]
    async fn test_workspace_history_persists_restores_and_clears() {
        let (mut app1, tmp, _cmd_rx1, _msg_rx1) = make_test_app();
        let cfg = WorkspaceConfig {
            name: "hist-ws".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        let proj_file = save_project_workspace(tmp.path(), &cfg).unwrap();
        let ws = ResolvedWorkspace {
            config: cfg,
            source: WorkspaceSource::ProjectFile(proj_file),
            work_dir: tmp.path().to_path_buf(),
            local_notes_dir: Some(tmp.path().join(".rune").join("notes")),
        };

        app1.activate_workspace(ws.clone());
        app1.history.push("remember this".to_string());
        app1.history.push("/model test-model".to_string());
        app1.entries
            .push(ChatEntry::User("remember this".to_string()));
        app1.entries.push(ChatEntry::Assistant {
            content: "got it!".to_string(),
            meta: None,
        });
        app1.running = true;
        app1.handle_msg(AppMsg::TurnMetrics(TurnMeta {
            model: "test-model".to_string(),
            thinking: Some("low".to_string()),
            tokens_in: 1200,
            tokens_out: 300,
            total_tokens: 1500,
            context_tokens: 900,
            context_window: 128000,
            steps: 1,
            duration_ms: 950,
        }));
        app1.handle_msg(AppMsg::AgentFinished);
        let hpath = tmp.path().join(".rune").join("tui_history.json");
        assert!(hpath.is_file());

        // Fresh App instance restores entries, usage totals, and per-turn meta
        let (mut app2, _tmp2, mut cmd_rx2, _msg_rx2) = make_test_app();
        app2.activate_workspace(ws);
        assert!(app2
            .entries
            .iter()
            .any(|e| matches!(e, ChatEntry::User(s) if s == "remember this")));
        assert!(app2.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Assistant { content, meta: Some(m) }
                if content == "got it!" && m.tokens_in == 1200 && m.tokens_out == 300
        )));
        assert_eq!(app2.usage.tokens_in, 1200);
        assert_eq!(app2.usage.tokens_out, 300);
        assert_eq!(app2.usage.context_window, 128000);
        // Up arrow recalls saved input history (including slash commands)
        app2.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app2.input, "/model test-model");
        app2.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(app2.input, "remember this");

        let mut saw_restore = false;
        while let Ok(cmd) = cmd_rx2.try_recv() {
            if let ActorCmd::RestoreHistory(turns) = cmd {
                assert_eq!(turns.len(), 2);
                saw_restore = true;
            }
        }
        assert!(saw_restore);

        // `/clear` wipes entries and removes history file
        app2.input = "/clear".to_string();
        app2.cursor = app2.input.len();
        app2.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app2.entries.is_empty());
        assert!(!hpath.exists());
    }

    #[test]
    fn test_home_end_scroll_when_input_empty_and_move_cursor_when_typing() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();

        // Input empty -> Home jumps to top (u16::MAX, clamped on draw), End jumps to bottom (0)
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.scroll_from_bottom, u16::MAX);
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.scroll_from_bottom, 0);

        // Input non-empty -> Home/End move text cursor without changing scroll
        app.scroll_from_bottom = 7;
        app.input = "hello".to_string();
        app.cursor = 3;
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(app.cursor, 0);
        assert_eq!(app.scroll_from_bottom, 7);
        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.cursor, 5);
        assert_eq!(app.scroll_from_bottom, 7);
    }

    #[test]
    fn test_input_ctrl_a_and_ctrl_e() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.input = "你好 world".to_string();
        app.cursor = 6; // middle

        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, 0);
        assert_eq!(app.input, "你好 world");

        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(app.cursor, app.input.len());
        assert_eq!(app.input, "你好 world");
    }

    #[test]
    fn test_input_readline_kill_yank_and_word_shortcuts() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.input = "alpha beta gamma".to_string();
        app.cursor = app.input.len();

        // Alt+Backspace kills previous word ("gamma") into kill_buffer
        app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
        assert_eq!(app.input, "alpha beta ");
        assert_eq!(app.kill_buffer, "gamma");

        // Ctrl+U kills back to start ("alpha beta ")
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "");
        assert_eq!(app.kill_buffer, "alpha beta ");

        // Ctrl+Y yanks back
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "alpha beta ");
        assert_eq!(app.cursor, app.input.len());

        // Move left by word (Alt+B), kill to end (Ctrl+K), yank at start (Ctrl+A + Ctrl+Y)
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(app.input[app.cursor..].to_string(), "beta ");
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "alpha ");
        assert_eq!(app.kill_buffer, "beta ");
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "beta alpha ");

        // Ctrl+B, Ctrl+D, Ctrl+H, Alt+F, Alt+D, Ctrl+Left/Right
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "eta alpha ");
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT));
        assert_eq!(&app.input[..app.cursor], "eta");
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert_eq!(app.input, "et alpha ");
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
        assert_eq!(app.input, "et ");
        assert_eq!(app.kill_buffer, " alpha");

        app.input = "one two".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(&app.input[..app.cursor], "one ");
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(&app.input[..app.cursor], "one");
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(app.cursor, app.input.len());
    }

    #[test]
    fn test_model_and_thinking_pickers() {
        let (mut app, _tmp, mut cmd_rx, _msg_rx) = make_test_app();

        // Bare `/model` opens picker and requests FetchModels
        app.input = "/model".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.modal, Modal::ModelPicker(_)));
        assert!(matches!(cmd_rx.try_recv(), Ok(ActorCmd::FetchModels)));

        app.handle_msg(AppMsg::ModelsLoaded(Ok(vec![
            crate::provider::ModelInfo {
                id: "gpt-oss:20b".to_string(),
                provider: Some("ollama".to_string()),
                context_window: Some(64000),
                reasoning_efforts: vec!["low".to_string(), "high".to_string()],
                supported_endpoints: vec![],
            },
            crate::provider::ModelInfo {
                id: "openrouter/auto".to_string(),
                provider: Some("openrouter".to_string()),
                context_window: Some(128000),
                reasoning_efforts: vec![],
                supported_endpoints: vec![],
            },
        ])));

        // Filter to openrouter and press Enter
        for c in "open".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.active_model, "openrouter/auto");
        assert!(matches!(app.modal, Modal::None));
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(ActorCmd::SetModel {
                model,
                context_window: Some(128000)
            }) if model == "openrouter/auto"
        ));

        // Switch active_model to gpt-oss:20b -> bare `/thinking` shows off/low/high
        app.active_model = "gpt-oss:20b".to_string();
        app.input = "/thinking".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        if let Modal::ThinkingPicker(ref tp) = app.modal {
            assert_eq!(tp.levels, vec!["off", "low", "high"]);
        } else {
            panic!("expected thinking picker");
        }
        // Move down to "low" -> "high" (initial selected is "low" matching app.thinking_level)
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.thinking_level, "high");
        assert!(matches!(app.modal, Modal::None));
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(ActorCmd::SetThinking(lv)) if lv == "high"
        ));
    }

    #[test]
    fn test_single_ctrl_c_cancels_running_turn_and_double_quits_when_idle() {
        let (mut app, _tmp, mut cmd_rx, _msg_rx) = make_test_app();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(0u64);
        app.set_cancel_sender(cancel_tx);

        app.entries.push(ChatEntry::User("long task".to_string()));
        app.entries.push(ChatEntry::Tool {
            name: "execute_cmd".to_string(),
            args_preview: "sleep 60".to_string(),
            done: false,
            is_error: false,
            output_preview: String::new(),
        });
        app.running = true;

        // First Ctrl+C while running cancels immediately without quitting
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(matches!(action, UiAction::None));
        assert!(!app.running);
        assert!(!app.should_quit);
        assert_eq!(*cancel_rx.borrow(), 1);
        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Tool {
                done: true,
                is_error: true,
                output_preview,
                ..
            } if output_preview == "Cancelled by user"
        )));
        assert!(matches!(cmd_rx.try_recv(), Ok(ActorCmd::RestoreHistory(_))));

        // While idle, first Ctrl+C warns, second quits; stale tokens after cancel are ignored
        app.handle_msg(AppMsg::AgentEvent(AgentEvent::TextToken(
            "ghost token".to_string(),
        )));
        assert!(!app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Assistant { content, .. } if content.contains("ghost token")
        )));

        let a1 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(matches!(a1, UiAction::None));
        assert!(!app.should_quit);
        let a2 = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(matches!(a2, UiAction::Quit));
        assert!(app.should_quit);
    }

    #[test]
    fn test_handle_msg_updates_provider_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (msg_tx, _msg_rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            tmp.path().to_path_buf(),
            "gpt-4.1".to_string(),
            "low".to_string(),
            "allowlist".to_string(),
            vec![],
            cmd_tx,
            msg_tx,
        );
        assert!(app.provider_usage.is_none());

        let stats = crate::provider::ProviderUsageStats {
            provider: "github-copilot".to_string(),
            plan_name: "Copilot Pro".to_string(),
            quota_percent_remaining: Some(75.0),
            quota_remaining: Some(225),
            quota_entitlement: Some(300),
            ..Default::default()
        };
        app.handle_msg(AppMsg::ProviderUsageUpdated(Some(stats.clone())));
        assert_eq!(app.provider_usage, Some(stats));

        app.handle_msg(AppMsg::ProviderUsageUpdated(None));
        assert!(app.provider_usage.is_none());
    }

    #[test]
    fn test_bang_autocomplete_whole_line_and_incognito() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        let ws = app.active_workspace_key();
        app.bang_history
            .record("cargo test --features tui", Some(&ws), Some(0), 200);
        app.bang_history
            .record("cargo fmt --all", Some(&ws), Some(0), 150);
        app.bang_history
            .record("git status -s", Some(&ws), Some(0), 300);

        app.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        let ac = app.autocomplete.as_ref().expect("popup should open on !");
        assert_eq!(ac.trigger, '!');
        assert_eq!(ac.items.len(), 3);
        assert_eq!(ac.total_count, 3);
        assert!(!ac.selection_touched);

        for c in "cargo t".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let ac = app
            .autocomplete
            .as_ref()
            .expect("popup should stay open across spaces");
        assert_eq!(ac.items.len(), 2);
        assert_eq!(ac.items[0].0, "!cargo test --features tui");

        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let ac = app
            .autocomplete
            .as_ref()
            .expect("popup should narrow further on additional chars");
        assert_eq!(ac.items.len(), 1);
        assert_eq!(ac.items[0].0, "!cargo test --features tui");

        // Incognito `! ` must hide autocomplete.
        app.input.clear();
        app.cursor = 0;
        for c in "! echo".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(app.autocomplete.is_none());
    }

    #[tokio::test]
    async fn test_bang_smart_enter_vs_tab_and_esc() {
        let (mut app, _tmp, _cmd_rx, mut msg_rx) = make_test_app();
        let ws = app.active_workspace_key();
        app.bang_history
            .record("echo history-hit", Some(&ws), Some(0), 200);

        // Typing `!echo raw` without Up/Down and pressing Enter executes literal input.
        for c in "!echo raw".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        // Manually trigger popup match for `!echo ` test with prefix without space:
        app.input = "!echo".to_string();
        app.cursor = app.input.len();
        app.update_autocomplete();
        assert!(app.autocomplete.is_some());
        assert!(!app.autocomplete.as_ref().unwrap().selection_touched);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell { command, .. } if command == "echo"
        )));
        let _ = msg_rx.recv().await;

        // Pressing Down highlights row 0 (`selection_touched = true`), Enter executes it.
        app.input = "!echo".to_string();
        app.cursor = app.input.len();
        app.update_autocomplete();
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(app.autocomplete.as_ref().unwrap().selection_touched);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell { command, .. } if command == "echo history-hit"
        )));
        let _ = msg_rx.recv().await;

        // Tab replaces the entire `!query` line without splicing after space.
        for c in "!echo hit".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(app.autocomplete.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.input, "!echo history-hit");
        assert!(app.autocomplete.is_none());

        // Esc closes popup and keeps input.
        app.input = "!echo".to_string();
        app.cursor = app.input.len();
        app.update_autocomplete();
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.autocomplete.is_none());
        assert_eq!(app.input, "!echo");
    }

    #[test]
    fn test_bang_empty_input_is_ignored() {
        let (mut app, _tmp, mut cmd_rx, _msg_rx) = make_test_app();
        let before = app.entries.len();
        app.input = "!   ".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.entries.len(), before);
        assert!(app.history.is_empty());
        assert!(app.bang_history.is_empty());
        assert!(cmd_rx.try_recv().is_err());
    }

    async fn drain_until_shell_finished(
        app: &mut App,
        msg_rx: &mut mpsc::UnboundedReceiver<AppMsg>,
    ) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let msg = tokio::time::timeout_at(deadline, msg_rx.recv())
                .await
                .expect("shell should finish")
                .expect("channel open");
            let is_done = matches!(msg, AppMsg::ShellFinished { .. });
            app.handle_msg(msg);
            if is_done {
                break;
            }
        }
    }

    #[tokio::test]
    async fn test_bang_executes_command_records_history_and_injects_context() {
        let (mut app, _tmp, mut cmd_rx, mut msg_rx) = make_test_app();
        app.input = "!echo hello-rune".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        drain_until_shell_finished(&mut app, &mut msg_rx).await;

        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell {
                command,
                output,
                done: true,
                exit_code: Some(0),
                record: true,
                ..
            } if command == "echo hello-rune" && output.contains("hello-rune")
        )));
        assert_eq!(app.bang_history.len(), 1);
        assert_eq!(app.bang_history.entries[0].cmd, "echo hello-rune");
        assert_eq!(app.history, vec!["!echo hello-rune".to_string()]);
        assert!(app.bang_history_path.exists());
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(ActorCmd::InjectUserMessage(s)) if s.contains("$ echo hello-rune") && s.contains("hello-rune")
        ));
    }

    #[tokio::test]
    async fn test_bang_incognito_displays_output_without_recording_or_context() {
        let (mut app, _tmp, mut cmd_rx, mut msg_rx) = make_test_app();
        app.input = "! echo top-secret".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        drain_until_shell_finished(&mut app, &mut msg_rx).await;

        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell {
                command,
                output,
                done: true,
                exit_code: Some(0),
                record: false,
                ..
            } if command == "echo top-secret" && output.contains("top-secret")
        )));
        assert!(app.bang_history.is_empty());
        assert!(app.history.is_empty());
        assert!(!app.bang_history_path.exists());
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn test_bang_does_not_block_when_agent_is_running() {
        let (mut app, _tmp, _cmd_rx, mut msg_rx) = make_test_app();
        app.running = true;
        app.input = "!echo concurrent".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        drain_until_shell_finished(&mut app, &mut msg_rx).await;

        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell {
                command,
                output,
                done: true,
                ..
            } if command == "echo concurrent" && output.contains("concurrent")
        )));
    }

    #[tokio::test]
    async fn test_bang_streams_output_before_process_exits() {
        let (mut app, _tmp, _cmd_rx, mut msg_rx) = make_test_app();
        app.input = "!echo first-chunk; sleep 0.3; echo second-chunk".to_string();
        app.cursor = app.input.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let first = tokio::time::timeout(std::time::Duration::from_secs(5), msg_rx.recv())
            .await
            .expect("first chunk should arrive immediately")
            .expect("channel open");
        assert!(
            matches!(
                &first,
                AppMsg::ShellOutput { chunk, .. } if chunk.contains("first-chunk")
            ),
            "expected streaming ShellOutput before ShellFinished"
        );
        app.handle_msg(first);
        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell { output, done: false, .. } if output.contains("first-chunk")
        )));

        drain_until_shell_finished(&mut app, &mut msg_rx).await;
        assert!(app.entries.iter().any(|e| matches!(
            e,
            ChatEntry::Shell { output, done: true, .. }
                if output.contains("first-chunk") && output.contains("second-chunk")
        )));
    }

    #[test]
    fn test_decode_utf8_chunk_handles_split_multibyte() {
        let mut pending = Vec::new();
        let bytes = "你好\r\n".as_bytes();
        // Split right inside '你' (3 bytes: [0..3])
        let p1 = decode_utf8_chunk(&mut pending, &bytes[..2], false);
        assert_eq!(p1, "");
        let p2 = decode_utf8_chunk(&mut pending, &bytes[2..], false);
        assert_eq!(p2, "你好\n");
        assert!(pending.is_empty());
    }

    #[test]
    fn test_bang_delete_in_menu_removes_history_immediately() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        let ws = app.active_workspace_key();
        app.bang_history.record("cmd-old", Some(&ws), Some(0), 100);
        app.bang_history.record("cmd-mid", Some(&ws), Some(0), 200);
        app.bang_history.record("cmd-new", Some(&ws), Some(0), 300);
        app.bang_history.save(&app.bang_history_path).unwrap();
        app.history = vec![
            "!cmd-old".to_string(),
            "!cmd-mid".to_string(),
            "!cmd-new".to_string(),
            "hello ai".to_string(),
        ];

        app.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        assert_eq!(app.autocomplete.as_ref().unwrap().items.len(), 3);

        // Delete before touching selection must NOT remove any history item.
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.bang_history.len(), 3);
        assert_eq!(app.history.len(), 4);

        // Select middle item (`cmd-mid`) and delete immediately without confirmation.
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // cmd-new
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); // cmd-mid
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

        assert_eq!(app.bang_history.len(), 2);
        assert!(app.bang_history.entries.iter().all(|e| e.cmd != "cmd-mid"));
        assert!(!app.history.contains(&"!cmd-mid".to_string()));
        assert!(app.history.contains(&"hello ai".to_string()));

        // Persisted file reflects deletion immediately.
        let reloaded = BangHistory::load(&app.bang_history_path);
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.entries.iter().all(|e| e.cmd != "cmd-mid"));

        // Popup stays open with selection clamped and still highlighted for rapid pruning.
        let ac = app
            .autocomplete
            .as_ref()
            .expect("popup should remain open with 2 items");
        assert_eq!(ac.items.len(), 2);
        assert!(ac.selection_touched);
        assert_eq!(ac.selected, 1); // now cmd-old

        // Delete remaining two entries -> popup closes cleanly.
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(app.autocomplete.as_ref().unwrap().selected, 0);
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(app.bang_history.is_empty());
        assert!(app.autocomplete.is_none());
        assert_eq!(app.history, vec!["hello ai".to_string()]);
    }

    #[test]
    fn test_create_field_cycle_skips_remote_agent_for_local_and_disabled() {
        // Local skips all remote agent fields
        assert_eq!(
            CreateField::LocalPath.next(WorkspaceBackendKind::Local, true),
            CreateField::SaveTarget
        );
        assert_eq!(
            CreateField::SaveTarget.next(WorkspaceBackendKind::Local, true),
            CreateField::Name
        );
        assert_eq!(
            CreateField::SaveTarget.prev(WorkspaceBackendKind::Local, true),
            CreateField::LocalPath
        );

        // Notes with remote agent disabled visits only AgentEnabled then SaveTarget
        assert_eq!(
            CreateField::Notebook.next(WorkspaceBackendKind::Notes, false),
            CreateField::AgentEnabled
        );
        assert_eq!(
            CreateField::AgentEnabled.next(WorkspaceBackendKind::Notes, false),
            CreateField::SaveTarget
        );
        assert_eq!(
            CreateField::SaveTarget.prev(WorkspaceBackendKind::Notes, false),
            CreateField::AgentEnabled
        );

        // Notes with remote agent enabled visits all 5 fields in order
        assert_eq!(
            CreateField::AgentEnabled.next(WorkspaceBackendKind::Notes, true),
            CreateField::AgentName
        );
        assert_eq!(
            CreateField::AgentName.next(WorkspaceBackendKind::Notes, true),
            CreateField::AgentDescription
        );
        assert_eq!(
            CreateField::AgentDescription.next(WorkspaceBackendKind::Notes, true),
            CreateField::AgentAllowOthers
        );
        assert_eq!(
            CreateField::AgentAllowOthers.next(WorkspaceBackendKind::Notes, true),
            CreateField::AgentAllowAi
        );
        assert_eq!(
            CreateField::AgentAllowAi.next(WorkspaceBackendKind::Notes, true),
            CreateField::AgentTaskTimeout
        );
        assert_eq!(
            CreateField::AgentTaskTimeout.next(WorkspaceBackendKind::Notes, true),
            CreateField::SaveTarget
        );
        assert_eq!(
            CreateField::SaveTarget.prev(WorkspaceBackendKind::Notes, true),
            CreateField::AgentTaskTimeout
        );
        assert_eq!(
            CreateField::AgentTaskTimeout.prev(WorkspaceBackendKind::Notes, true),
            CreateField::AgentAllowAi
        );
    }

    #[tokio::test]
    async fn test_remote_agent_edit_roundtrip_and_validation_errors() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        let cfg = WorkspaceConfig {
            name: "ops prod".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "https://notes.example.com".to_string(),
                notebook: "Ops".to_string(),
            }),
            local: None,
            remote_agent: Some(RemoteAgentConfig {
                enabled: true,
                name: "workbox".to_string(),
                allow_others: true,
                allow_ai: false,
                description: Some("Prod log reader".to_string()),
                task_timeout_secs: Some(0),
                roles: Vec::new(),
                allow_peer_delegate: false,
            }),
        };
        save_project_workspace(tmp.path(), &cfg).unwrap();

        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert!(wm.agent_enabled);
            assert_eq!(wm.agent_name, "workbox");
            assert_eq!(wm.agent_description, "Prod log reader");
            assert!(wm.agent_allow_others);
            assert!(!wm.agent_allow_ai);
            assert_eq!(wm.agent_task_timeout, "0");
        } else {
            panic!("expected workspace edit modal");
        }

        // Invalid remote agent name blocks save
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.agent_name = "bad name!".to_string();
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState { error: Some(_), .. })
        ));

        // 81-char CJK description blocks save
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.agent_name = "workbox".to_string();
            wm.agent_description = "字".repeat(81);
            wm.error = None;
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState { error: Some(_), .. })
        ));

        // Invalid task timeout blocks save
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.agent_description = "Prod log reader".to_string();
            wm.agent_task_timeout = "-1".to_string();
            wm.error = None;
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState { error: Some(_), .. })
        ));

        // Toggling AgentEnabled on with empty agent_name pre-fills sanitized workspace name
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.agent_enabled = false;
            wm.agent_name.clear();
            wm.agent_description.clear();
            wm.active_field = CreateField::AgentEnabled;
            wm.error = None;
        }
        app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref wm) = app.modal {
            assert!(wm.agent_enabled);
            assert_eq!(wm.agent_name, "ops-prod");
        } else {
            panic!("expected workspace edit modal");
        }
    }

    #[tokio::test]
    async fn test_save_active_workspace_remote_agent_change_requires_confirm_when_busy() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        let cfg = WorkspaceConfig {
            name: "ops".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "https://notes.example.com".to_string(),
                notebook: "Ops".to_string(),
            }),
            local: None,
            remote_agent: Some(RemoteAgentConfig {
                enabled: true,
                name: "workbox".to_string(),
                allow_others: false,
                allow_ai: false,
                description: None,
                task_timeout_secs: None,
                roles: Vec::new(),
                allow_peer_delegate: false,
            }),
        };
        let pf = save_project_workspace(tmp.path(), &cfg).unwrap();
        app.workspace = Some(ResolvedWorkspace {
            config: cfg,
            source: WorkspaceSource::ProjectFile(pf.clone()),
            work_dir: tmp.path().to_path_buf(),
            local_notes_dir: None,
        });
        app.remote_agent_state.active_task = Some(RemoteTaskInfo {
            task_id: "t-1".to_string(),
            session_id: "main".to_string(),
            caller: "alice".to_string(),
            origin: "human".to_string(),
            prompt: "running".to_string(),
            started_at: std::time::Instant::now(),
            swarm_id: None,
            depth: 0,
            call_chain: Vec::new(),
        });

        // Open edit, change description -> press Enter -> must show ConfirmAgentReload
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        if let Modal::WorkspaceManager(ref mut wm) = app.modal {
            wm.agent_description = "updated desc".to_string();
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState {
                mode: WsModalMode::ConfirmAgentReload,
                ..
            })
        ));

        // Pressing 'n' returns to Create WITHOUT saving
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Modal::WorkspaceManager(WorkspaceModalState {
                mode: WsModalMode::Create,
                ..
            })
        ));
        let disk_before = crate::workspace::load_workspace_file(&pf).unwrap();
        assert_eq!(disk_before.remote_agent.unwrap().description, None);

        // Pressing Enter then 'y' commits and sets pending_agent_reconcile
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        let disk_after = crate::workspace::load_workspace_file(&pf).unwrap();
        assert_eq!(
            disk_after.remote_agent.unwrap().description.as_deref(),
            Some("updated desc")
        );
        assert!(app.pending_agent_reconcile);
    }

    #[tokio::test]
    async fn test_remote_agent_queue_modal_delete_active_and_queued() {
        let (mut app, _tmp, _cmd_rx, _msg_rx) = make_test_app();
        app.remote_agent_state.status = RemoteAgentConnStatus::Running;
        app.remote_agent_state.active_name = Some("workbox".to_string());
        app.remote_agent_state.active_task = Some(RemoteTaskInfo {
            task_id: "t-ai".to_string(),
            session_id: "main".to_string(),
            caller: "bob".to_string(),
            origin: "ai_delegate".to_string(),
            prompt: "ai delegated".to_string(),
            started_at: std::time::Instant::now(),
            swarm_id: None,
            depth: 0,
            call_chain: Vec::new(),
        });
        app.remote_agent_state.queued_tasks = vec![
            QueuedTaskInfo {
                task_id: "t-q1".to_string(),
                session_id: "main".to_string(),
                caller: "carol".to_string(),
                origin: "human".to_string(),
                prompt_preview: "first queued".to_string(),
                position: 1,
            },
            QueuedTaskInfo {
                task_id: "t-q2".to_string(),
                session_id: "s2".to_string(),
                caller: "alice".to_string(),
                origin: "human".to_string(),
                prompt_preview: "second queued".to_string(),
                position: 2,
            },
        ];

        // Ctrl+Q opens AgentQueue modal
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(matches!(app.modal, Modal::AgentQueue { selected: 0 }));

        // Move down to first queued item (index 1) and press Delete
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(
            app.pending_agent_cancels,
            vec![PendingAgentCancel::Queued("t-q1".to_string())]
        );
        assert_eq!(app.remote_agent_state.queued_tasks.len(), 1);
        assert_eq!(app.remote_agent_state.queued_tasks[0].task_id, "t-q2");

        // Move up to active AI task (index 0) and press Delete -> TUI can cancel AI tasks too (Q11)
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(
            app.pending_agent_cancels,
            vec![
                PendingAgentCancel::Queued("t-q1".to_string()),
                PendingAgentCancel::Active("t-ai".to_string()),
            ]
        );
        assert!(app.remote_agent_state.active_task.is_none());

        // Close with Esc, reopen with /queue
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.modal, Modal::None));
        for c in "/queue".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        // First Enter accepts slash autocomplete; second Enter submits `/queue`.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.modal, Modal::AgentQueue { selected: 0 }));
    }

    #[tokio::test]
    async fn test_delete_active_workspace_requests_remote_agent_reconcile() {
        let (mut app, tmp, _cmd_rx, _msg_rx) = make_test_app();
        let cfg = WorkspaceConfig {
            name: "del-ws".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "https://notes.example.com".to_string(),
                notebook: "Ops".to_string(),
            }),
            local: None,
            remote_agent: Some(RemoteAgentConfig {
                enabled: true,
                name: "devbox".to_string(),
                allow_others: false,
                allow_ai: false,
                description: None,
                task_timeout_secs: None,
                roles: Vec::new(),
                allow_peer_delegate: false,
            }),
        };
        let pf = save_project_workspace(tmp.path(), &cfg).unwrap();
        app.workspace = Some(ResolvedWorkspace {
            config: cfg,
            source: WorkspaceSource::ProjectFile(pf),
            work_dir: tmp.path().to_path_buf(),
            local_notes_dir: None,
        });
        app.pending_agent_reconcile = false;

        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));

        assert!(app.workspace.is_none());
        assert!(app.pending_agent_reconcile);
    }
}
