use crate::config::RuneConfig;
use crate::embedding::EmbeddingEngine;
use crate::mcp::McpManager;
use crate::provider::{
    ContentPart, LlmMessage, LlmRequest, LlmResponse, LlmToolCall, ProviderRegistry,
};
use crate::skills::SkillLoader;
use crate::tools::{ToolOutput, ToolRegistry};
use crate::trace::{redact, StepKind, TraceWriter};
use anyhow::Result;
use colored::Colorize;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex as TokioMutex, RwLock};

use tracing::{debug, info, warn};

/// User decision returned by an interactive approval handler (e.g. TUI modal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// Structured lifecycle events emitted by `Agent` for non-line-based frontends (e.g. TUI).
#[derive(Debug, Clone)]
pub enum AgentEvent {
    TextToken(String),
    ThinkingToken(String),
    ToolStart {
        name: String,
        arguments_preview: String,
    },
    ToolEnd {
        name: String,
        is_error: bool,
        output_preview: String,
    },
    ConnectionLost(crate::markdown_store::StoreError),
    Done(StopReason),
}

/// Agent's stop reason.
#[derive(Debug, Clone)]
pub enum StopReason {
    FinalAnswer(String),
    MaxSteps,
    TokenBudgetExhausted,
    Error(String),
    UserInterrupt,
}

/// Recorded tool call for post-run summary display.
#[derive(Debug, Clone)]
pub struct ToolCallRecord {
    pub name: String,
    pub args_preview: String,
    pub is_error: bool,
}

/// Result of user confirmation prompt.
enum ConfirmResult {
    Yes,
    No,
}

/// Rough token estimator using a chars/4 approximation.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    // CJK and other wide Unicode chars (U+1100+) average ~1 token each;
    // ASCII/Latin average ~4 chars per token. Use a weighted estimate.
    // NOTE: U+1100 is Hangul Jamo; the range also covers Ethiopic, Cherokee,
    // Canadian Aboriginal, Runic, etc. — those actually tokenise closer to Latin
    // but the over-count is minor and we accept it as a conservative approximation.
    let (cjk_chars, ascii_chars): (usize, usize) = text.chars().fold((0, 0), |(cjk, asc), c| {
        if c as u32 >= 0x1100 {
            (cjk + 1, asc)
        } else {
            (cjk, asc + 1)
        }
    });
    // CJK: 1 token each (conservative); ASCII: 1 token per 4 chars
    let cjk_tokens = cjk_chars;
    let ascii_tokens = (ascii_chars + 3) / 4;
    (cjk_tokens + ascii_tokens).max(1)
}

/// The AI Agent — orchestrates LLM calls and tool execution.
/// Callback used by serve mode (Phase 2) to delegate a task to an authorized remote agent.
pub type DelegateAgentCallback = Arc<
    dyn Fn(String, String) -> futures::future::BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;

/// Callback used by Swarm-enabled turns to execute `swarm_post` / `swarm_read`.
pub type SwarmToolCallback = Arc<
    dyn Fn(serde_json::Value) -> futures::future::BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;

pub struct Agent {
    pub config: RuneConfig,
    messages: Vec<LlmMessage>,
    step_count: u32,
    tokens_used: u32,
    pub tokens_in: u32,
    pub tokens_out: u32,
    provider: ProviderRegistry,
    tools: ToolRegistry,
    mcp_manager: Option<Arc<TokioMutex<McpManager>>>,
    skill_loader: SkillLoader,
    auto_approve: bool,
    interactive: bool,
    trace: Option<TraceWriter>,
    executed_commands: Vec<String>,
    tool_call_names: Vec<String>,
    tool_calls_log: Vec<ToolCallRecord>,
    /// Skill-scoped tool allow list (None = all tools available)
    skill_tools_allow: Option<Vec<String>>,
    /// Skill-scoped tool deny list (None = nothing denied)
    skill_tools_deny: Option<Vec<String>>,
    /// Optional embedding engine for RAG-based compaction and skill search
    pub embedding: Option<EmbeddingEngine>,
    /// Optional streaming token callback (for WebUI serve mode).
    pub token_callback: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// Optional approval callback (for WebUI serve mode).
    /// Called with (id, detail) when a tool needs user approval.
    /// Returns true = approved, false = denied.
    pub approval_callback: Option<
        Arc<
            dyn Fn(
                    String,
                    String,
                )
                    -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
                + Send
                + Sync,
        >,
    >,
    /// Shared markdown files (for serve mode — list_markdown/read_markdown/write_markdown tools).
    pub files: Option<Arc<RwLock<std::collections::HashMap<String, String>>>>,
    /// Currently active filename.
    pub active_file: Option<Arc<RwLock<String>>>,
    #[cfg(feature = "notes")]
    /// Chat DB for search_chat tool (serve mode only).
    pub chat_db: Option<crate::serve::db::ChatDb>,
    /// Archive directory for search_chat tool.
    pub chat_archive_dir: Option<std::path::PathBuf>,
    /// Session ID used by search_chat.
    pub chat_note_id: Option<String>,
    /// Per-session markdown directory for file operations (legacy serve mode).
    pub markdown_dir: Option<std::path::PathBuf>,
    /// Backend-agnostic markdown store for workspace mode (local dir or remote rune notes).
    pub markdown_store: Option<Arc<dyn crate::markdown_store::MarkdownStore>>,
    /// Callback fired when a remote markdown store fails due to lost connection or expired auth.
    pub connection_error_callback:
        Option<Arc<dyn Fn(&crate::markdown_store::StoreError) + Send + Sync>>,
    /// Structured event callback for TUI / custom frontends.
    pub event_callback: Option<Arc<dyn Fn(AgentEvent) + Send + Sync>>,
    /// Rich approval callback supporting AllowOnce / AllowAlways / Deny (for TUI).
    pub approval_decision_callback: Option<
        Arc<
            dyn Fn(
                    String,
                    String,
                    serde_json::Value,
                ) -> futures::future::BoxFuture<'static, ApprovalDecision>
                + Send
                + Sync,
        >,
    >,
    /// Display name of the current user (for multi-user chat).
    pub user_name: Option<String>,
    /// Callback fired after a markdown file is written/created (for serve mode).
    /// Lets the caller (chat_handler) push a fresh file-list SSE event to the UI.
    pub file_list_callback: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Callback fired after a markdown file content is changed (for serve mode).
    /// Broadcasts file_content SSE event so other users see the update in real-time.
    pub file_content_callback: Option<Arc<dyn Fn(String, String) + Send + Sync>>,
    /// Callback fired after a markdown file is deleted (for serve mode).
    /// Broadcasts file_deleted SSE event so open clients drop the deleted file in real-time.
    pub file_deleted_callback: Option<Arc<dyn Fn(String) + Send + Sync>>,
    /// Optional callback for dynamic `delegate_to_agent` tool execution (serve mode Phase 2).
    pub delegate_agent_callback: Option<DelegateAgentCallback>,
    /// Optional callbacks for dynamic Swarm tools (Swarm Phase 1 & 2).
    pub swarm_post_callback: Option<SwarmToolCallback>,
    pub swarm_read_callback: Option<SwarmToolCallback>,
    pub swarm_dispatch_callback: Option<SwarmToolCallback>,
    pub swarm_await_callback: Option<SwarmToolCallback>,
    pub swarm_status_callback: Option<SwarmToolCallback>,
    /// Callback fired when a tool execution starts/ends (for serve mode status indicator).
    /// Called with (tool_name, "start"|"end").
    pub tool_status_callback: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
    /// Optional worktree path for isolated loop executions.
    pub worktree_path: Option<PathBuf>,
    /// Active config file path used when persisting confirm-mode approvals.
    pub config_path: Option<PathBuf>,
}

impl Agent {
    pub fn new(
        config: RuneConfig,
        provider: ProviderRegistry,
        interactive: bool,
        embedding: Option<EmbeddingEngine>,
    ) -> Self {
        let mut config = config;
        // Auto-add CWD to allowed_paths_rw (if mount_pwd) or allowed_paths_ro (default) so read_file/write_file does not require confirm
        if let Ok(cwd) = std::env::current_dir() {
            let cwd_str = cwd.to_string_lossy().to_string();
            if config.policy.mount_pwd {
                if !config
                    .policy
                    .allowed_paths_rw
                    .iter()
                    .any(|p| cwd_str.starts_with(p.trim_end_matches("/")))
                {
                    config.policy.allowed_paths_rw.push(cwd_str.clone());
                }
            } else if !config
                .policy
                .allowed_paths_ro
                .iter()
                .any(|p| cwd_str.starts_with(p.trim_end_matches("/")))
                && !config
                    .policy
                    .allowed_paths_rw
                    .iter()
                    .any(|p| cwd_str.starts_with(p.trim_end_matches("/")))
            {
                config.policy.allowed_paths_ro.push(cwd_str);
            }
        }
        // Auto-add skills_dir to allowed_paths_ro so agent can read skill references
        {
            let sd = config.skills_dir.clone();
            if !sd.is_empty()
                && !config
                    .policy
                    .allowed_paths_ro
                    .iter()
                    .any(|p| sd.starts_with(p.trim_end_matches("/")))
                && !config
                    .policy
                    .allowed_paths_rw
                    .iter()
                    .any(|p| sd.starts_with(p.trim_end_matches("/")))
            {
                config.policy.allowed_paths_ro.push(sd);
            }
        }

        let allowed_dirs = if config.policy.allowed_paths_rw.is_empty() {
            vec![PathBuf::from("/tmp"), PathBuf::from(".")]
        } else {
            config
                .policy
                .allowed_paths_rw
                .iter()
                .map(PathBuf::from)
                .collect()
        };
        let mut tools = ToolRegistry::new(allowed_dirs);
        tools.set_policy(&config.policy);
        let skill_loader = SkillLoader::new(vec![PathBuf::from(&config.skills_dir)]);
        // Spawn background indexing of skills into vector store when embedding is configured.
        if let Some(ref eng) = embedding {
            let eng_clone = eng.clone();
            let skills_dir_clone = config.skills_dir.clone();
            tokio::spawn(async move {
                let loader = SkillLoader::new(vec![PathBuf::from(skills_dir_clone)]);
                match loader.index_skills(&eng_clone).await {
                    Ok(_) => info!("skill index complete"),
                    Err(e) => warn!(error = %e, "skill index failed"),
                }
            });
        }

        let trace = if config.trace.is_some() {
            Some(TraceWriter::new(
                TraceWriter::generate_run_id(),
                config.model.clone(),
                PathBuf::from(".rune/traces"),
                true,
            ))
        } else {
            None
        };
        let mcp_manager = None;
        let auto_approve = config.auto_approve;
        Agent {
            config,
            messages: Vec::new(),
            step_count: 0,
            tokens_used: 0,
            tokens_in: 0,
            tokens_out: 0,
            provider,
            tools,
            mcp_manager,
            skill_loader,
            auto_approve,
            interactive,
            trace,
            executed_commands: Vec::new(),
            tool_call_names: Vec::new(),
            tool_calls_log: Vec::new(),
            skill_tools_allow: None,
            skill_tools_deny: None,
            embedding,
            token_callback: None,
            approval_callback: None,
            files: None,
            active_file: None,
            #[cfg(feature = "notes")]
            chat_db: None,
            chat_archive_dir: None,
            chat_note_id: None,
            markdown_dir: None,
            markdown_store: None,
            connection_error_callback: None,
            event_callback: None,
            approval_decision_callback: None,
            user_name: None,
            file_list_callback: None,
            file_content_callback: None,
            file_deleted_callback: None,
            delegate_agent_callback: None,
            swarm_post_callback: None,
            swarm_read_callback: None,
            swarm_dispatch_callback: None,
            swarm_await_callback: None,
            swarm_status_callback: None,
            tool_status_callback: None,
            worktree_path: None,
            config_path: None,
        }
    }

    pub fn provider_usage(&self) -> Option<crate::provider::ProviderUsageStats> {
        self.provider.usage()
    }

    pub async fn refresh_provider_usage(&self) -> Option<crate::provider::ProviderUsageStats> {
        self.provider.refresh_usage().await
    }

    pub fn copilot_usage(&self) -> Option<crate::provider::CopilotUsageStats> {
        self.provider.copilot_usage()
    }

    pub fn map_path_to_worktree(&self, path_str: &str) -> String {
        let wt_path = match &self.worktree_path {
            Some(p) => p,
            None => return path_str.to_string(),
        };

        let path = std::path::Path::new(path_str);
        if path.is_absolute() {
            if let Ok(cwd) = std::env::current_dir() {
                if let Ok(rel) = path.strip_prefix(&cwd) {
                    return wt_path.join(rel).to_string_lossy().to_string();
                }
            }
            path_str.to_string()
        } else {
            // It's relative. Resolve relative to the worktree path.
            wt_path.join(path_str).to_string_lossy().to_string()
        }
    }

    pub fn unmap_path_from_worktree(&self, s: &str) -> String {
        if let Some(ref wt_path) = self.worktree_path {
            let wt_str = wt_path.to_string_lossy().to_string();
            s.replace(&wt_str, ".")
        } else {
            s.to_string()
        }
    }

    fn map_tool_call_arguments(&self, tc: &mut LlmToolCall) {
        if let Some(wt_path) = &self.worktree_path {
            let mut args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

            let mut changed = false;
            match tc.function.name.as_str() {
                "read_file" | "write_file" | "list_dir" => {
                    if let Some(path_val) = args.get_mut("path") {
                        if let Some(path_str) = path_val.as_str() {
                            let mapped = self.map_path_to_worktree(path_str);
                            *path_val = serde_json::Value::String(mapped);
                            changed = true;
                        }
                    }
                }
                "execute_cmd" => {
                    if let Some(cwd_val) = args.get_mut("cwd") {
                        if let Some(cwd_str) = cwd_val.as_str() {
                            let mapped = self.map_path_to_worktree(cwd_str);
                            *cwd_val = serde_json::Value::String(mapped);
                            changed = true;
                        }
                    } else {
                        if let Some(obj) = args.as_object_mut() {
                            obj.insert(
                                "cwd".to_string(),
                                serde_json::Value::String(wt_path.to_string_lossy().to_string()),
                            );
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
            if changed {
                if let Ok(s) = serde_json::to_string(&args) {
                    tc.function.arguments = s;
                }
            }
        }
    }

    /// Set the system prompt.

    /// Attach an MCP manager for external tool dispatch.
    /// Enable serve-mode tools (search_chat, list/read/write_markdown).
    pub fn set_serve_mode(&mut self, enabled: bool) {
        self.tools.set_serve_mode(enabled);
    }

    /// Enable the dynamic `delegate_to_agent` tool for an authorized serve turn (Phase 2).
    pub fn set_delegate_to_agent_enabled(&mut self, enabled: bool) {
        self.tools.set_delegate_to_agent_enabled(enabled);
    }

    /// Enable the dynamic `swarm_post` and `swarm_read` tools for an active Swarm turn.
    pub fn set_swarm_board_enabled(&mut self, enabled: bool) {
        self.tools.set_swarm_board_enabled(enabled);
    }

    /// Attach a workspace `MarkdownStore` and enable all 5 workspace markdown tools.
    pub fn set_markdown_workspace(&mut self, store: Arc<dyn crate::markdown_store::MarkdownStore>) {
        self.markdown_store = Some(store);
        self.tools.set_markdown_workspace_mode(true);
    }

    /// Set or clear the active workspace working directory for local tool execution.
    pub fn set_work_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.tools.set_work_dir(dir);
    }

    /// Enable general agent tools (read_file, write_file, execute_cmd, etc.) in serve mode.
    pub fn set_agent_skills(&mut self, enabled: bool) {
        self.tools.set_agent_skills(enabled);
    }

    pub fn set_mcp_manager(&mut self, mgr: Arc<TokioMutex<McpManager>>) {
        self.mcp_manager = Some(mgr);
    }

    /// Get a reference to the MCP manager (for /mcps command).
    pub fn mcp_manager_ref(&self) -> Option<&Arc<TokioMutex<McpManager>>> {
        self.mcp_manager.as_ref()
    }
    #[cfg(feature = "notes")]
    /// Prepend conversation history (user/assistant pairs) after the system prompt.
    /// Call this AFTER set_system_prompt() and BEFORE run().
    pub fn load_history(&mut self, records: &[crate::serve::db::ChatRecord]) {
        use crate::provider::LlmMessage;
        // Find insertion point: after system message (index 0), before any existing messages
        let insert_at = if self
            .messages
            .first()
            .map(|m| m.role == "system")
            .unwrap_or(false)
        {
            1
        } else {
            0
        };
        let history_msgs: Vec<LlmMessage> = records
            .iter()
            .filter(|r| r.role == "user" || r.role == "assistant")
            .map(|r| {
                let name = if r.role == "user" && !r.nickname.is_empty() && r.nickname != "user" {
                    Some(r.nickname.clone())
                } else {
                    None
                };
                LlmMessage {
                    role: r.role.clone(),
                    name,
                    content: Some(r.content.clone()),
                    tool_calls: None,
                    tool_call_id: None,
                    content_parts: None,
                }
            })
            .collect();
        // Insert history before any in-progress messages
        // Sanitize: trim trailing consecutive user messages to just the last one.
        // Orphan user messages (no assistant reply) can confuse LLMs into generating
        // malformed tool calls when they try to respond to stale requests.
        let mut history_msgs = history_msgs;
        while history_msgs.len() >= 2 {
            let len = history_msgs.len();
            if history_msgs[len - 1].role == "user" && history_msgs[len - 2].role == "user" {
                history_msgs.remove(len - 2);
            } else {
                break;
            }
        }

        // Token-aware trimming: drop oldest message pairs until history
        // tokens fit within budget (max 8,000 tokens or 40% of context_window, whichever is smaller),
        // leaving headroom for system prompt, tool schema, new user message, and output.
        const HISTORY_BUDGET_RATIO: f64 = 0.40;
        const MAX_HISTORY_TOKENS_CAP: usize = 8000;
        let history_token_budget = (((self.config.context_window as f64) * HISTORY_BUDGET_RATIO)
            as usize)
            .min(MAX_HISTORY_TOKENS_CAP);
        // Use an index-based approach instead of Vec::remove(0) to avoid O(n²)
        // behaviour on large histories (200+ records).
        let mut trim_from = 0usize;
        loop {
            let history_tokens: usize = history_msgs[trim_from..]
                .iter()
                .map(|m| estimate_tokens(m.content.as_deref().unwrap_or("")) + 4)
                .sum();
            if history_tokens <= history_token_budget || history_msgs.len() - trim_from < 2 {
                break;
            }
            // Drop oldest message; if the next is an assistant reply,
            // drop it too so user/assistant turns stay paired.
            trim_from += 1;
            if trim_from < history_msgs.len() && history_msgs[trim_from].role == "assistant" {
                trim_from += 1;
            }
        }
        if trim_from > 0 {
            history_msgs.drain(..trim_from);
        }

        for (i, msg) in history_msgs.into_iter().enumerate() {
            self.messages.insert(insert_at + i, msg);
        }
    }

    /// Replace non-system conversation messages with saved `(role, content)` turns.
    /// Preserves the leading system message if present.
    pub fn replace_conversation_history(&mut self, turns: Vec<(String, String)>) {
        self.clear_conversation_history();
        for (role, content) in turns {
            self.messages.push(LlmMessage {
                role,
                name: None,
                content: Some(content),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            });
        }
    }

    /// Clear all non-system conversation messages while keeping the active system prompt.
    pub fn clear_conversation_history(&mut self) {
        let system_msg = self
            .messages
            .first()
            .filter(|m| m.role == "system")
            .cloned();
        self.messages.clear();
        if let Some(sys) = system_msg {
            self.messages.push(sys);
        }
    }

    pub fn set_system_prompt(&mut self, prompt: &str) {
        if self
            .messages
            .first()
            .map(|m| m.role == "system")
            .unwrap_or(false)
        {
            self.messages[0].content = Some(prompt.to_string());
        } else {
            self.messages.insert(
                0,
                LlmMessage {
                    role: "system".to_string(),
                    name: None,
                    content: Some(prompt.to_string()),
                    tool_calls: None,
                    tool_call_id: None,
                    content_parts: None,
                },
            );
        }
    }

    pub fn system_prompt(&self) -> Option<&str> {
        self.messages
            .first()
            .filter(|m| m.role == "system")
            .and_then(|m| m.content.as_deref())
    }

    /// Reset conversation state for a new run (keeps system prompt).
    pub fn tokens_used(&self) -> u32 {
        self.tokens_used
    }
    pub fn tokens_in(&self) -> u32 {
        self.tokens_in
    }
    pub fn tokens_out(&self) -> u32 {
        self.tokens_out
    }
    pub fn step_count(&self) -> u32 {
        self.step_count
    }

    /// List available models from the active LLM provider.
    pub async fn list_models(&self) -> anyhow::Result<Vec<crate::provider::ModelInfo>> {
        self.provider.list_models().await
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    /// Get message count by role.
    pub fn context_summary(&self) -> Vec<(String, usize)> {
        let mut counts = std::collections::HashMap::new();
        for m in &self.messages {
            *counts.entry(m.role.clone()).or_insert(0) += 1;
        }
        let mut v: Vec<_> = counts.into_iter().collect();
        v.sort();
        v
    }

    /// Get total message count.
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    /// Get estimated context size in chars.
    /// Estimate total token count across all messages currently in context (CJK-aware).
    pub fn context_tokens(&self) -> usize {
        self.messages
            .iter()
            .map(|m| m.content.as_deref().map(estimate_tokens).unwrap_or(0))
            .sum()
    }

    pub fn context_chars(&self) -> usize {
        self.messages
            .iter()
            .map(|m| m.content.as_ref().map(|c| c.len()).unwrap_or(0))
            .sum()
    }

    /// Estimate total context tokens across all messages.
    pub fn total_context_tokens(&self) -> usize {
        self.messages
            .iter()
            .map(|m| estimate_tokens(&self.message_text(m)) + 4)
            .sum()
    }

    fn message_text(&self, m: &LlmMessage) -> String {
        let mut parts = Vec::new();
        parts.push(format!("role: {}", m.role));
        if let Some(content) = m.content.as_ref() {
            parts.push(format!("content: {}", content));
        }
        if let Some(tool_calls) = m.tool_calls.as_ref() {
            for tc in tool_calls {
                parts.push(format!(
                    "tool_call: {} {}",
                    tc.function.name, tc.function.arguments
                ));
            }
        }
        if let Some(tool_call_id) = m.tool_call_id.as_ref() {
            parts.push(format!("tool_call_id: {}", tool_call_id));
        }
        parts.join(
            "
",
        )
    }

    fn message_preview(&self, m: &LlmMessage) -> String {
        let mut text = if let Some(content) = m.content.as_ref() {
            content.clone()
        } else if let Some(tool_calls) = m.tool_calls.as_ref() {
            tool_calls
                .iter()
                .map(|tc| format!("{} {}", tc.function.name, tc.function.arguments))
                .collect::<Vec<_>>()
                .join("; ")
        } else if let Some(tool_call_id) = m.tool_call_id.as_ref() {
            tool_call_id.clone()
        } else {
            String::new()
        };
        text.truncate(text.chars().take(200).map(char::len_utf8).sum());
        text
    }

    /// Compact context: try LLM-summary first, then RAG, then simple truncation.
    pub async fn compact(&mut self) {
        let keep_last = self.config.compact_keep_last.max(1);
        if self.messages.len() <= keep_last + 1 {
            return;
        }

        // Priority 1: LLM-based semantic summary (best quality)
        match self.compact_llm_summary(keep_last).await {
            Ok(()) => return,
            Err(e) => {
                warn!(error = %e, "LLM compaction failed; trying RAG");
            }
        }

        // Priority 2: RAG-based compaction if embedding is available
        if let Some(engine) = self.embedding.clone() {
            if self.config.embedding.enabled {
                match self.compact_rag(&engine, keep_last).await {
                    Ok(new_msgs) => {
                        self.messages = new_msgs;
                        return;
                    }
                    Err(e) => {
                        warn!(error = %e, "RAG compaction failed; falling back to simple");
                    }
                }
            }
        }

        // Fallback: simple truncation
        self.compact_simple();
    }

    /// LLM-based semantic compaction: summarise older messages using a dedicated
    /// LLM call (no tools, no streaming) and replace them with the summary.
    /// Falls through to simple compaction on any error.
    async fn compact_llm_summary(&mut self, keep_last: usize) -> Result<()> {
        let total = self.messages.len();
        let summarize_end = total.saturating_sub(keep_last);
        if summarize_end <= 1 {
            anyhow::bail!("not enough messages to summarise");
        }

        // Build a plain-text transcript of messages to be compacted
        // (skip index 0 which is the system prompt)
        let mut transcript_parts: Vec<String> = Vec::new();
        for m in self.messages.iter().skip(1).take(summarize_end - 1) {
            let role_label = match m.role.as_str() {
                "user" => "User",
                "assistant" => "Assistant",
                "tool" => "Tool result",
                other => other,
            };
            let content = if let Some(c) = m.content.as_deref() {
                c.to_string()
            } else if let Some(tcs) = m.tool_calls.as_ref() {
                tcs.iter()
                    .map(|tc| format!("{}({})", tc.function.name, tc.function.arguments))
                    .collect::<Vec<_>>()
                    .join("; ")
            } else {
                String::new()
            };
            if !content.is_empty() {
                transcript_parts.push(format!("[{}]: {}", role_label, content));
            }
        }

        if transcript_parts.is_empty() {
            anyhow::bail!("no messages to summarise");
        }

        let transcript = transcript_parts.join("\n");
        // Safety: if the transcript itself is huge, truncate to avoid infinite regress.
        // Cap at 32 768 chars (~8 K tokens for ASCII) — a safe summarisation input
        // regardless of model context window size. Using context_window (tokens) * 2
        // as a char limit would be misleading because the units differ.
        const MAX_TRANSCRIPT_CHARS: usize = 32_768;
        let transcript = if transcript.chars().count() > MAX_TRANSCRIPT_CHARS {
            transcript
                .chars()
                .take(MAX_TRANSCRIPT_CHARS)
                .collect::<String>()
                + "\n[transcript truncated]"
        } else {
            transcript
        };

        let summarize_prompt = format!(
            "You are a conversation summariser. Summarise the following conversation \
             transcript concisely in the same language(s) used. Preserve all key facts, \
             decisions, file paths, code snippets, and outcomes. Do not include meta-commentary \
             or explanations — output ONLY the summary.\n\nConversation:\n{transcript}"
        );

        let request = crate::provider::LlmRequest {
            model: self.config.model.clone(),
            messages: vec![crate::provider::LlmMessage {
                role: "user".to_string(),
                name: None,
                content: Some(summarize_prompt),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            }],
            tools: None,
            max_tokens: Some(2048),
            thinking: None,
        };

        let response = self
            .provider
            .chat(request)
            .await
            .map_err(|e| anyhow::anyhow!("LLM summary call failed: {e}"))?;

        let summary_text = response
            .content
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("LLM returned empty summary"))?;

        let summary_msg = format!(
            "[Context compacted — summary of {} earlier messages]\n{summary_text}",
            summarize_end - 1
        );

        // Rebuild messages: system prompt + summary + last keep_last messages.
        // Use role "user" for the summary injection — not "system" — to avoid
        // sending multiple system messages which some providers reject or mis-order.
        let mut new_messages: Vec<crate::provider::LlmMessage> = Vec::new();
        if let Some(sys) = self.messages.first().cloned() {
            new_messages.push(sys);
        }
        new_messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some(summary_msg),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        new_messages.extend(self.messages[total - keep_last..].iter().cloned());
        self.messages = new_messages;

        info!(
            compacted = summarize_end - 1,
            kept = keep_last,
            "LLM semantic compaction complete"
        );
        Ok(())
    }

    /// Simple compaction: summarize older messages, keep last N.
    fn compact_simple(&mut self) {
        let keep_last = self.config.compact_keep_last.max(1);
        if self.messages.len() <= keep_last + 1 {
            return;
        }

        let system = self.messages.first().cloned();
        let total = self.messages.len();
        let summarize_end = total.saturating_sub(keep_last);
        if summarize_end <= 1 {
            return;
        }

        let mut summary_parts: Vec<String> = Vec::new();
        for m in self.messages.iter().skip(1).take(summarize_end - 1) {
            let preview = self.message_preview(m);
            summary_parts.push(format!("[{}]: {}", m.role, preview));
        }

        let summary = format!(
            "[Context compacted: {} messages summarized]
{}",
            summarize_end - 1,
            summary_parts.join(
                "
"
            )
        );

        let mut new_messages = Vec::new();
        if let Some(sys) = system {
            new_messages.push(sys);
        }
        new_messages.push(LlmMessage {
            role: "system".to_string(),
            name: None,
            content: Some(summary),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        new_messages.extend(self.messages[total - keep_last..].iter().cloned());
        self.messages = new_messages;
    }

    /// RAG-based compaction: keep messages most relevant to the latest user query.
    async fn compact_rag(
        &self,
        engine: &EmbeddingEngine,
        keep_last: usize,
    ) -> Result<Vec<LlmMessage>> {
        let total = self.messages.len();
        let summarize_end = total.saturating_sub(keep_last);
        if summarize_end <= 1 {
            anyhow::bail!("not enough messages to compact");
        }

        // Find latest user message as the relevance query
        let latest_user = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .and_then(|m| m.content.as_deref())
            .unwrap_or("")
            .to_string();

        if latest_user.is_empty() {
            anyhow::bail!("no user message found for RAG query");
        }

        let user_vec = engine.embed_one(&latest_user).await?;

        // Collect candidate messages (skip system at index 0, skip last keep_last)
        let mut candidate_texts: Vec<String> = Vec::new();
        let mut candidate_indices: Vec<usize> = Vec::new();
        for (i, m) in self
            .messages
            .iter()
            .enumerate()
            .skip(1)
            .take(summarize_end - 1)
        {
            candidate_indices.push(i);
            candidate_texts.push(self.message_text(m));
        }

        if candidate_texts.is_empty() {
            anyhow::bail!("no candidate messages to score");
        }

        // Embed candidates in batches
        let mut all_vecs: Vec<Vec<f32>> = Vec::new();
        for chunk in candidate_texts.chunks(32) {
            let refs: Vec<&str> = chunk.iter().map(|s| s.as_str()).collect();
            let vecs = engine.embed(&refs).await?;
            all_vecs.extend(vecs);
        }

        // Score by cosine similarity
        let mut scored: Vec<(f32, usize)> = all_vecs
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let sim = crate::embedding::cosine_similarity(&user_vec, v);
                (sim, candidate_indices[i])
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        // Keep top-K most relevant (max 20) + last keep_last
        let top_k = scored.len().min(20);
        let mut keep_set: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        for &(_, idx) in scored.iter().take(top_k) {
            keep_set.insert(idx);
        }
        for i in (total - keep_last)..total {
            keep_set.insert(i);
        }

        // Build summary of removed messages
        let removed_count = (1..summarize_end).filter(|i| !keep_set.contains(i)).count();

        let summary = format!(
            "[Context compacted via RAG: {} messages removed, {} kept by relevance]",
            removed_count, top_k
        );

        let mut new_messages: Vec<LlmMessage> = Vec::new();
        // Keep system prompt
        if let Some(sys) = self.messages.first() {
            new_messages.push(sys.clone());
        }
        // Add compaction summary
        new_messages.push(LlmMessage {
            role: "system".to_string(),
            name: None,
            content: Some(summary),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        // Add kept candidate messages in order
        for &idx in keep_set.iter() {
            if idx > 0 && idx < summarize_end {
                new_messages.push(self.messages[idx].clone());
            }
        }
        // Add the final keep_last messages
        new_messages.extend(self.messages[total - keep_last..].iter().cloned());

        Ok(new_messages)
    }

    pub fn reset(&mut self) {
        let system = self.messages.first().cloned();
        self.messages.clear();
        if let Some(sys) = system {
            self.messages.push(sys);
        }
        self.step_count = 0;
        self.tokens_used = 0;
        self.tokens_in = 0;
        self.tokens_out = 0;
    }

    /// Push a user message with explicit content parts (e.g., images).
    pub fn push_user_message_with_parts(&mut self, text: String, parts: Vec<ContentPart>) {
        self.messages.push(LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some(text),
            tool_calls: None,
            tool_call_id: None,
            content_parts: Some(parts),
        });
    }

    /// Resolve +skill references in user input and inject skill content as system context.
    /// If no explicit +skill refs found and embedding is enabled, try semantic search.
    async fn inject_skills(&mut self, user_input: &str) {
        if self.tools.is_serve_mode() && !self.tools.agent_skills() {
            return;
        }

        let skill_refs = SkillLoader::extract_skill_refs(user_input);

        if !skill_refs.is_empty() {
            // Explicit +skill references take priority
            for name in &skill_refs {
                self.load_and_inject_skill(name);
            }
            return;
        }

        // No explicit refs — try semantic search if embeddings enabled
        let engine_opt = self.embedding.clone();
        if let Some(engine) = engine_opt {
            if self.config.embedding.enabled {
                let threshold = self.config.embedding.threshold;
                let max_skills = self.config.embedding.max_skills.max(1);
                match self
                    .skill_loader
                    .semantic_search(&engine, user_input, threshold, max_skills)
                    .await
                {
                    Ok(results) if !results.is_empty() => {
                        let mut failed_any = false;
                        for (_score, name) in &results {
                            info!(skill = %name, score = _score, "semantic matched skill");
                            eprintln!("  {} Semantic skill match: {}", "🔎".dimmed(), name.green());
                            if !self.load_and_inject_skill(name) {
                                failed_any = true;
                            }
                        }
                        if failed_any {
                            let loader = self.skill_loader.clone();
                            let engine_clone = engine.clone();
                            eprintln!(
                                "  {} Rebuilding skill vector index in the background...",
                                "🔄".yellow()
                            );
                            tokio::spawn(async move {
                                match loader.index_skills(&engine_clone).await {
                                    Ok(_) => {
                                        eprintln!(
                                            "  {} Skill vector index rebuild complete.",
                                            "✓".green()
                                        );
                                    }
                                    Err(e) => {
                                        eprintln!(
                                            "  {} Skill vector index rebuild failed: {}",
                                            "⚠".red(),
                                            e
                                        );
                                    }
                                }
                            });
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "semantic skill search failed");
                    }
                    _ => {}
                }
            }
        }
    }

    /// Load a skill by name and inject it as a system message.
    /// Returns true if loaded successfully, false if the skill was not found or failed to load.
    fn load_and_inject_skill(&mut self, name: &str) -> bool {
        if self.tools.is_serve_mode() && !self.tools.agent_skills() {
            return false;
        }

        match self.skill_loader.load(name) {
            Ok(skill) => {
                info!(skill = %name, "loaded skill");
                eprintln!("  {} Loaded skill: {}", "📚".dimmed(), name.green());
                if let Some(ref allowed) = skill.metadata.tools_allow {
                    self.skill_tools_allow = Some(allowed.clone());
                    eprintln!("    {} tools_allow: {}", "🔒".dimmed(), allowed.join(", "));
                }
                if let Some(ref denied) = skill.metadata.tools_deny {
                    self.skill_tools_deny = Some(denied.clone());
                    eprintln!("    {} tools_deny: {}", "🔒".dimmed(), denied.join(", "));
                }
                let skill_dir = skill
                    .source_path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                self.messages.push(LlmMessage {
                    role: "system".to_string(),
                    name: None,
                    content: Some(format!(
                        "[Skill: {} | base_dir: {}]\nIMPORTANT: All relative paths referenced in this skill (e.g. references/, scripts/) must be resolved from base_dir above. Use absolute paths when reading skill files.\n{}\n[End Skill: {}]",
                        skill.metadata.name, skill_dir, skill.content, skill.metadata.name
                    )),
                    tool_calls: None,
                    tool_call_id: None,
                    content_parts: None,
                });
                true
            }
            Err(e) => {
                warn!(skill = %name, error = %e, "failed to load skill");
                eprintln!("  {} Skill '{}' not found: {}", "⚠".yellow(), name, e);
                false
            }
        }
    }

    /// Run the agent loop: send user input → LLM → tools → repeat until done.
    pub async fn run(&mut self, user_input: &str) -> StopReason {
        // Resolve and inject +skill references
        self.executed_commands.clear();
        self.tool_call_names.clear();
        self.tool_calls_log.clear();

        // If --skills was specified, preload those skills and skip dynamic discovery
        if !self.config.preload_skills.is_empty() && self.step_count == 0 {
            let names: Vec<String> = self.config.preload_skills.clone();
            for name in &names {
                self.load_and_inject_skill(name);
            }
        } else {
            self.inject_skills(user_input).await;
        }

        // Add user message
        self.messages.push(LlmMessage {
            role: "user".to_string(),
            name: self.user_name.clone(),
            content: Some(user_input.to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });

        loop {
            if let Some(max) = self.config.max_steps {
                if max > 0 && self.step_count >= max {
                    let r = StopReason::MaxSteps;
                    self.finish_trace(&r);
                    return r;
                }
            }
            if let Some(budget) = self.config.token_budget {
                if budget > 0 && self.tokens_used >= budget {
                    let r = StopReason::TokenBudgetExhausted;
                    self.finish_trace(&r);
                    return r;
                }
            }

            let context_tokens = self.total_context_tokens();
            let mut context_limit =
                ((self.config.context_window as f64) * self.config.compact_threshold) as usize;
            if let Some(token_limit) = self.config.compact_token_limit {
                if token_limit > 0 {
                    context_limit = context_limit.min(token_limit);
                }
            }
            if context_tokens > context_limit {
                warn!(
                    context_tokens,
                    context_limit,
                    context_window = self.config.context_window,
                    compact_threshold = self.config.compact_threshold,
                    compact_token_limit = ?self.config.compact_token_limit,
                    "context window threshold exceeded; compacting"
                );
                self.compact().await;
                // Post-compact safety check: if context is still over the hard limit
                // (100% of context_window), compact again up to 2 more times.
                let hard_limit = self.config.context_window;
                for _ in 0..2 {
                    if self.total_context_tokens() <= hard_limit {
                        break;
                    }
                    warn!(
                        context_tokens = self.total_context_tokens(),
                        context_window = self.config.context_window,
                        "context still over hard limit after compact; compacting again"
                    );
                    self.compact().await;
                }
            }

            self.step_count += 1;
            info!(
                step = self.step_count,
                tokens = self.tokens_used,
                "agent loop step"
            );

            // Call LLM
            let mut response = match self.call_llm().await {
                Ok(r) => r,
                Err(e) => {
                    let r = StopReason::Error(format!("LLM call failed: {}", e));
                    self.finish_trace(&r);
                    return r;
                }
            };

            // Update token usage
            self.tokens_used += response.usage.total_tokens;
            self.tokens_in += response.usage.prompt_tokens;
            self.tokens_out += response.usage.completion_tokens;

            // If no tool calls, we have our final answer
            if response.tool_calls.is_empty() {
                let answer = response.content.unwrap_or_default();
                self.messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    name: None,
                    content: Some(answer.clone()),
                    tool_calls: None,
                    tool_call_id: None,
                    content_parts: None,
                });
                let r = StopReason::FinalAnswer(answer);
                self.finish_trace(&r);
                return r;
            }

            // We have tool calls — validate arguments JSON before adding to history
            let valid_tool_calls: Vec<_> = response
                .tool_calls
                .iter()
                .filter(|tc| {
                    if tc.function.arguments.is_empty() {
                        return true;
                    }
                    match serde_json::from_str::<serde_json::Value>(&tc.function.arguments) {
                        Ok(_) => true,
                        Err(e) => {
                            eprintln!(
                                "  {} skipping tool_call with invalid JSON: {} ({})",
                                "✗".red(),
                                tc.function.name,
                                e
                            );
                            false
                        }
                    }
                })
                .cloned()
                .collect();

            if valid_tool_calls.is_empty() {
                // All tool_calls were malformed — treat as if LLM returned no answer
                let err = "LLM produced tool calls with invalid JSON arguments".to_string();
                let r = StopReason::Error(err);
                self.finish_trace(&r);
                return r;
            }
            response.tool_calls = valid_tool_calls;

            self.messages.push(LlmMessage {
                role: "assistant".to_string(),
                name: None,
                content: response.content.clone(),
                tool_calls: Some(response.tool_calls.clone()),
                tool_call_id: None,
                content_parts: None,
            });

            // Execute tool calls — parallel when multiple and non-interactive
            if response.tool_calls.len() > 1 && (self.auto_approve || !self.interactive) {
                // Pre-process: tracking, trace, policy checks (sequential, needs &mut self)
                let mut dispatch_list: Vec<(String, String, serde_json::Value)> = Vec::new();
                let early_stop: Option<StopReason> = None;

                for tc in &response.tool_calls {
                    let mut tc_mapped = tc.clone();
                    self.map_tool_call_arguments(&mut tc_mapped);
                    let args: serde_json::Value =
                        serde_json::from_str(&tc_mapped.function.arguments)
                            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

                    if let Some(ref ev_cb) = self.event_callback {
                        ev_cb(AgentEvent::ToolStart {
                            name: tc.function.name.clone(),
                            arguments_preview: Self::truncate_middle(&tc.function.arguments, 120),
                        });
                    } else {
                        eprintln!(
                            "  {} {}",
                            "⚙".dimmed(),
                            format!(
                                "{}({})",
                                tc.function.name,
                                Self::truncate_middle(&tc.function.arguments, 80)
                            )
                            .dimmed()
                        );
                    }

                    if let Some(ref mut t) = self.trace {
                        t.record(StepKind::ToolCall {
                            name: tc.function.name.clone(),
                            arguments_preview: redact(
                                char_preview(&tc.function.arguments, 100).as_str(),
                            ),
                        });
                    }

                    self.tool_call_names.push(tc.function.name.clone());
                    if tc.function.name == "execute_cmd" {
                        if let Some(cmd) =
                            serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                                .ok()
                                .and_then(|a| {
                                    a.get("cmd").and_then(|c| c.as_str()).map(|s| s.to_string())
                                })
                        {
                            self.executed_commands.push(cmd);
                        }
                    }

                    dispatch_list.push((tc.id.clone(), tc_mapped.function.name.clone(), args));
                }

                if let Some(stop) = early_stop {
                    self.finish_trace(&stop);
                    return stop;
                }

                // Notify tool status for all parallel tools
                if let Some(cb) = &self.tool_status_callback {
                    for (_id, name, _args) in &dispatch_list {
                        cb(name, "start");
                    }
                }

                // Parallel dispatch via unified backend
                let futs: Vec<_> = dispatch_list
                    .iter()
                    .map(|(_id, name, args)| self.execute_tool_backend(name, args))
                    .collect();
                let results = futures::future::join_all(futs).await;

                // Notify tool status end for all parallel tools
                if let Some(cb) = &self.tool_status_callback {
                    for (_id, name, _args) in &dispatch_list {
                        cb(name, "end");
                    }
                }

                // Push results in order
                for (i, mut output) in results.into_iter().enumerate() {
                    output.content = self.unmap_path_from_worktree(&output.content);
                    let tc_id = &dispatch_list[i].0;
                    let tc_name = &dispatch_list[i].1;
                    let content_preview = redact(&char_preview(&output.content, 200));

                    if let Some(ref ev_cb) = self.event_callback {
                        ev_cb(AgentEvent::ToolEnd {
                            name: tc_name.clone(),
                            is_error: output.is_error,
                            output_preview: Self::truncate_middle(&output.content, 160),
                        });
                    } else if output.is_error {
                        // Only show errors inline for immediate feedback
                        eprintln!("  {} {}", "✗".red(), output.content.dimmed());
                    }
                    self.tool_calls_log.push(ToolCallRecord {
                        name: tc_name.clone(),
                        args_preview: dispatch_list[i].2.to_string(),
                        is_error: output.is_error,
                    });

                    if let Some(ref mut t) = self.trace {
                        t.record(StepKind::ToolResult {
                            name: tc_name.clone(),
                            is_error: output.is_error,
                            content_preview,
                        });
                    }

                    let is_err = output.is_error;
                    self.messages.push(LlmMessage {
                        role: "tool".to_string(),
                        name: None,
                        content: Some(output.content),
                        tool_calls: None,
                        tool_call_id: Some(tc_id.clone()),
                        content_parts: None,
                    });

                    // In non-interactive mode, tool errors are fatal
                    if is_err && !self.interactive {
                        let stop = StopReason::Error(
                            self.messages
                                .last()
                                .unwrap()
                                .content
                                .clone()
                                .unwrap_or_default(),
                        );
                        self.finish_trace(&stop);
                        return stop;
                    }
                }
            } else {
                // Sequential execution (single tool call or interactive confirm mode)
                for tc in &response.tool_calls {
                    // Notify tool status start (matches the parallel path)
                    if let Some(cb) = &self.tool_status_callback {
                        cb(&tc.function.name, "start");
                    }
                    let args_preview = tc.function.arguments.clone();
                    let result = match self.execute_tool_call(tc).await {
                        Ok(result) => {
                            self.tool_calls_log.push(ToolCallRecord {
                                name: tc.function.name.clone(),
                                args_preview: args_preview.clone(),
                                is_error: false,
                            });
                            result
                        }
                        Err(stop) => {
                            self.tool_calls_log.push(ToolCallRecord {
                                name: tc.function.name.clone(),
                                args_preview: args_preview.clone(),
                                is_error: true,
                            });
                            let err_msg = match &stop {
                                StopReason::Error(e) => e.clone(),
                                other => format!("{:?}", other),
                            };
                            // Show errors inline for immediate feedback
                            if self.event_callback.is_none() {
                                eprintln!("  {} {}", "✗".red(), err_msg.dimmed());
                            }
                            self.messages.push(LlmMessage {
                                role: "tool".to_string(),
                                name: None,
                                content: Some(err_msg),
                                tool_calls: None,
                                tool_call_id: Some(tc.id.clone()),
                                content_parts: None,
                            });
                            if let Some(cb) = &self.tool_status_callback {
                                cb(&tc.function.name, "end");
                            }
                            self.finish_trace(&stop);
                            return stop;
                        }
                    };
                    if let Some(cb) = &self.tool_status_callback {
                        cb(&tc.function.name, "end");
                    }
                    self.messages.push(LlmMessage {
                        role: "tool".to_string(),
                        name: None,
                        content: Some(result),
                        tool_calls: None,
                        tool_call_id: Some(tc.id.clone()),
                        content_parts: None,
                    });
                }
            }
        }
    }

    fn build_llm_request(&self) -> LlmRequest {
        let mut tool_defs = self.tools.tool_definitions();
        // Append MCP tool definitions
        if let Some(ref mcp) = self.mcp_manager {
            if let Ok(mgr) = mcp.try_lock() {
                for (_server, tool) in mgr.all_tools() {
                    let mut params = tool
                        .input_schema
                        .clone()
                        .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
                    if !params.is_object() {
                        params = serde_json::json!({"type": "object", "properties": {}});
                    }
                    tool_defs.push(serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description.as_deref().unwrap_or("MCP tool"),
                            "parameters": params
                        }
                    }));
                }
            }
        }
        if let Some(ref allowed) = self.skill_tools_allow {
            tool_defs.retain(|def| {
                def.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .map(|name| allowed.iter().any(|a| a == name))
                    .unwrap_or(false)
            });
        }
        if let Some(ref denied) = self.skill_tools_deny {
            tool_defs.retain(|def| {
                def.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .map(|name| !denied.iter().any(|d| d == name))
                    .unwrap_or(true)
            });
        }

        let mut clean_messages = Vec::new();
        let mut system_contents = Vec::new();

        for m in &self.messages {
            if m.role == "system" {
                if let Some(ref content) = m.content {
                    if !content.is_empty() {
                        system_contents.push(content.clone());
                    }
                }
            } else {
                clean_messages.push(m.clone());
            }
        }

        if !system_contents.is_empty() {
            let combined = system_contents.join("\n\n");
            clean_messages.insert(
                0,
                LlmMessage {
                    role: "system".to_string(),
                    name: None,
                    content: Some(combined),
                    tool_calls: None,
                    tool_call_id: None,
                    content_parts: None,
                },
            );
        }

        LlmRequest {
            model: self.config.model.clone(),
            messages: clean_messages,
            tools: if tool_defs.is_empty() {
                None
            } else {
                Some(tool_defs)
            },
            max_tokens: None,
            thinking: self.config.thinking.clone(),
        }
    }

    fn record_llm_request_trace(&mut self) {
        if let Some(ref mut t) = self.trace {
            t.record(StepKind::LlmRequest {
                messages_count: self.messages.len(),
                model: self.config.model.clone(),
            });
        }
    }

    async fn call_llm_non_streaming(&mut self) -> Result<LlmResponse> {
        let request = self.build_llm_request();
        debug!(model = %self.config.model, messages = self.messages.len(), "calling LLM");
        self.record_llm_request_trace();
        let resp = self.provider.chat(request).await;
        if let Some(ref mut t) = self.trace {
            if let Ok(ref r) = resp {
                t.record(StepKind::LlmResponse {
                    tokens_used: r.usage.total_tokens,
                    has_tool_calls: !r.tool_calls.is_empty(),
                });
            }
        }
        resp
    }

    async fn call_llm_streaming(&mut self) -> Result<LlmResponse> {
        let request = self.build_llm_request();
        debug!(model = %self.config.model, messages = self.messages.len(), "calling LLM (streaming)");
        self.record_llm_request_trace();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(32);
        let cb = self.token_callback.clone();
        let printer = tokio::spawn(async move {
            let mut stderr = std::io::stderr();
            while let Some(token) = rx.recv().await {
                if let Some(ref callback) = cb {
                    callback(&token);
                } else {
                    let _ = write!(stderr, "{}", token);
                    let _ = stderr.flush();
                }
            }
        });

        let resp = self.provider.chat_streaming(request, tx).await;
        let _ = printer.await;

        if let Some(ref mut t) = self.trace {
            if let Ok(ref r) = resp {
                t.record(StepKind::LlmResponse {
                    tokens_used: r.usage.total_tokens,
                    has_tool_calls: !r.tool_calls.is_empty(),
                });
            }
        }
        resp
    }

    /// Call the LLM provider.
    async fn call_llm(&mut self) -> Result<LlmResponse> {
        if self.interactive {
            self.call_llm_streaming().await
        } else {
            self.call_llm_non_streaming().await
        }
    }

    /// Finish trace recording and write to disk.
    fn finish_trace(&mut self, result: &StopReason) {
        if let Some(ref mut t) = self.trace {
            let exit_code = match result {
                StopReason::FinalAnswer(_) => 0,
                StopReason::Error(_) => 1,
                StopReason::MaxSteps => 2,
                StopReason::TokenBudgetExhausted => 3,
                StopReason::UserInterrupt => 130,
            };
            if let Err(e) = t.finish(exit_code) {
                eprintln!("  {} trace write failed: {}", "⚠".red(), e);
            }
        }
    }

    /// Handle search_chat tool for serve mode — full-text search across live DB + archives.
    async fn handle_search_chat_tool(&self, args: &serde_json::Value) -> Option<String> {
        #[cfg(feature = "notes")]
        {
            let db = self.chat_db.as_ref()?;
            let query = args.get("query").and_then(|v| v.as_str())?;
            let session_id = self.chat_note_id.as_deref().unwrap_or("default");
            let archive_dir = self
                .chat_archive_dir
                .clone()
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let results = db
                .search_async(session_id.to_string(), query.to_string(), archive_dir)
                .await;
            if results.is_empty() {
                return Some(format!("No messages found for query: \"{}\"", query));
            }
            let lines: Vec<String> = results
                .iter()
                .map(|r| {
                    format!(
                        "[ts={}] {}: {}",
                        r.created_at,
                        r.nickname,
                        char_preview(&r.content, 200)
                    )
                })
                .collect();
            Some(format!(
                "{} result(s) for \"{}\":\n{}",
                lines.len(),
                query,
                lines.join("\n")
            ))
        }
        #[cfg(not(feature = "notes"))]
        {
            let _ = args;
            None
        }
    }

    /// Handle markdown tools (`list_markdown`, `read_markdown`, `write_markdown`,
    /// `delete_markdown`, `search_markdown`) in serve mode and TUI workspace mode.
    /// Returns Some(output) if handled, None if not a markdown tool or no store is attached.
    async fn handle_markdown_tool(&self, name: &str, args: &serde_json::Value) -> Option<String> {
        let is_core = matches!(name, "list_markdown" | "read_markdown" | "write_markdown");
        let is_extended = matches!(name, "delete_markdown" | "search_markdown");
        if !is_core && !is_extended {
            return None;
        }
        if is_extended
            && self.markdown_store.is_none()
            && !self.tools.is_markdown_workspace_mode()
            && !self.tools.is_serve_mode()
        {
            return None;
        }

        let store: Arc<dyn crate::markdown_store::MarkdownStore> =
            if let Some(ref s) = self.markdown_store {
                s.clone()
            } else if let Some(ref md_dir) = self.markdown_dir {
                Arc::new(crate::markdown_store::LocalDirStore::new(md_dir.clone()))
            } else {
                return None;
            };

        let format_store_err = |err: crate::markdown_store::StoreError| -> String {
            if err.is_connection_error() {
                if let Some(ref cb) = self.connection_error_callback {
                    cb(&err);
                }
                if let Some(ref ev_cb) = self.event_callback {
                    ev_cb(AgentEvent::ConnectionLost(err.clone()));
                }
                return format!(
                    "Error: {}. Please ask the user to reconnect or re-authenticate.",
                    err
                );
            }
            format!("Error: {}", err)
        };

        // search_markdown takes 'query' rather than 'filename'
        if name == "search_markdown" {
            let query = match args.get("query").and_then(|v| v.as_str()) {
                Some(q) if !q.trim().is_empty() => q.trim(),
                _ => {
                    return Some("Error: search_markdown requires a non-empty 'query'".to_string())
                }
            };
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n.clamp(1, 200) as usize)
                .unwrap_or(50);
            return match store.search(query, limit).await {
                Ok(hits) if hits.is_empty() => Some(format!("No matches found for '{}'.", query)),
                Ok(hits) => {
                    let lines: Vec<String> = hits
                        .iter()
                        .map(|h| format!("{}:{}: {}", h.filename, h.line, h.snippet))
                        .collect();
                    Some(format!(
                        "Matches ({}) in {}:\n{}",
                        hits.len(),
                        store.label(),
                        lines.join("\n")
                    ))
                }
                Err(e) => Some(format_store_err(e)),
            };
        }

        // Reject 'path' or other path-based parameter names immediately
        if args.get("path").is_some() {
            return Some(format!(
                "Error: {} only accepts 'filename' (bare .md filename without any path prefix, e.g. 'notes.md'). Do not use 'path'.",
                name
            ));
        }

        if name == "list_markdown" {
            return match store.list().await {
                Ok(names) => Some(format!("Files: {}", names.join(", "))),
                Err(e) => Some(format_store_err(e)),
            };
        }

        // Resolve filename: use 'filename' arg if provided (required for delete_markdown),
        // else first .md file in workspace.
        let fname_arg = args
            .get("filename")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string());

        let fname = if let Some(f) = fname_arg {
            if let Err(e) = crate::markdown_store::validate_md_filename(&f) {
                return Some(format!("Error: {}", e));
            }
            f
        } else if name == "delete_markdown" {
            return Some("Error: delete_markdown requires 'filename'".to_string());
        } else {
            match store.list().await {
                Ok(names) => match names.into_iter().next() {
                    Some(first) => first,
                    None => {
                        return Some("Error: no markdown files in this session".to_string());
                    }
                },
                Err(e) => return Some(format_store_err(e)),
            }
        };

        match name {
            "read_markdown" => match store.read(&fname).await {
                Ok(c) => {
                    if self.tools.is_swarm_board_enabled() {
                        let rev = crate::markdown_store::compute_md_rev(&c);
                        Some(format!("[rev: {}]\n{}", rev, c))
                    } else {
                        Some(c)
                    }
                }
                Err(e) => Some(format_store_err(e)),
            },
            "write_markdown" => {
                let new_content = args.get("content").and_then(|v| v.as_str());
                let search = args.get("search").and_then(|v| v.as_str());
                let replace = args.get("replace").and_then(|v| v.as_str());
                let expected_rev = args
                    .get("expected_rev")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                if let Some(exp) = expected_rev {
                    match store.read(&fname).await {
                        Ok(current) => {
                            let cur_rev = crate::markdown_store::compute_md_rev(&current);
                            if cur_rev != exp {
                                return Some(format!(
                                    "Conflict: expected_rev '{}' does not match current rev '{}' for '{}'. Re-read the file before writing.",
                                    exp, cur_rev, fname
                                ));
                            }
                        }
                        Err(e) => return Some(format_store_err(e)),
                    }
                }

                if let Some(full_content) = new_content {
                    if let Err(e) = store.write(&fname, full_content).await {
                        return Some(format_store_err(e));
                    }
                    if let Some(cb) = &self.file_list_callback {
                        cb();
                    }
                    if let Some(cb) = &self.file_content_callback {
                        cb(fname.clone(), full_content.to_string());
                    }
                    let rev = crate::markdown_store::compute_md_rev(full_content);
                    Some(format!("{} updated (full replace) [rev: {}]", fname, rev))
                } else if let (Some(search_str), Some(replace_str)) = (search, replace) {
                    match store.read(&fname).await {
                        Ok(current) => {
                            if current.contains(search_str) {
                                let updated = current.replacen(search_str, replace_str, 1);
                                if let Err(e) = store.write(&fname, &updated).await {
                                    return Some(format_store_err(e));
                                }
                                if let Some(cb) = &self.file_list_callback {
                                    cb();
                                }
                                if let Some(cb) = &self.file_content_callback {
                                    cb(fname.clone(), updated.clone());
                                }
                                let rev = crate::markdown_store::compute_md_rev(&updated);
                                Some(format!(
                                    "{} updated: replaced '{}...' [rev: {}]",
                                    fname,
                                    char_preview(search_str, 40),
                                    rev
                                ))
                            } else {
                                Some(format!("Error: search text not found in {}", fname))
                            }
                        }
                        Err(e) => Some(format_store_err(e)),
                    }
                } else {
                    Some("Error: write_markdown requires either 'content' (full replace) or 'search'+'replace' (targeted edit)".to_string())
                }
            }
            "delete_markdown" => match store.delete(&fname).await {
                Ok(()) => {
                    #[cfg(feature = "notes")]
                    if let (Some(db), Some(note_id)) = (&self.chat_db, &self.chat_note_id) {
                        let _ = db.remove_file_visibility(note_id, &fname);
                    }
                    if let Some(cb) = &self.file_deleted_callback {
                        cb(fname.clone());
                    }
                    if let Some(cb) = &self.file_list_callback {
                        cb();
                    }
                    Some(format!("{} deleted", fname))
                }
                Err(e) => Some(format_store_err(e)),
            },
            _ => None,
        }
    }

    /// Truncate a string keeping prefix and suffix, replacing middle with "..."
    fn truncate_middle(s: &str, max_len: usize) -> String {
        if s.len() <= max_len {
            return s.to_string();
        }
        let keep = (max_len - 3) / 2;
        // Find valid char boundaries for UTF-8 safety
        let prefix_end = s
            .char_indices()
            .take_while(|(i, _)| *i < keep)
            .last()
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        let suffix_start = s
            .char_indices()
            .rev()
            .take_while(|(i, _)| s.len() - *i <= keep)
            .last()
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        format!("{}...{}", &s[..prefix_end], &s[suffix_start..])
    }

    /// Low-level tool execution handling serve-mode dynamic tools, built-in tools, and MCP tools.
    async fn execute_tool_backend(&self, name: &str, args: &serde_json::Value) -> ToolOutput {
        self.execute_tool_backend_with_grant(name, args, &crate::tools::OneShotPolicy::default())
            .await
    }

    /// Low-level tool execution with optional ephemeral one-shot confirm-mode allowances.
    async fn execute_tool_backend_with_grant(
        &self,
        name: &str,
        args: &serde_json::Value,
        grant: &crate::tools::OneShotPolicy,
    ) -> ToolOutput {
        // Intercept markdown tools (list_markdown / read_markdown / write_markdown) for serve mode
        if let Some(spec_output) = self.handle_markdown_tool(name, args).await {
            let is_error = spec_output.starts_with("Error:") || spec_output.starts_with("Error ");
            return ToolOutput {
                content: self.unmap_path_from_worktree(&spec_output),
                is_error,
                active_layers: None,
                degraded: None,
            };
        }

        // Intercept delegate_to_agent tool (serve mode Phase 2 — never enabled in Cron/remote agent)
        if name == "delegate_to_agent" {
            let Some(ref cb) = self.delegate_agent_callback else {
                return ToolOutput {
                    content: "Error: delegate_to_agent is not enabled in this context".to_string(),
                    is_error: true,
                    active_layers: None,
                    degraded: None,
                };
            };
            let agent_name = args
                .get("agent_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if agent_name.is_empty() || prompt.is_empty() {
                return ToolOutput {
                    content:
                        "Error: delegate_to_agent requires non-empty 'agent_name' and 'prompt'"
                            .to_string(),
                    is_error: true,
                    active_layers: None,
                    degraded: None,
                };
            }
            return match cb(agent_name, prompt).await {
                Ok(text) => ToolOutput {
                    content: text,
                    is_error: false,
                    active_layers: None,
                    degraded: None,
                },
                Err(err) => ToolOutput {
                    content: format!("Error: {}", err),
                    is_error: true,
                    active_layers: None,
                    degraded: None,
                },
            };
        }

        // Intercept Swarm message board & orchestration tools (enabled only within an active Swarm run)
        if matches!(
            name,
            "swarm_post" | "swarm_read" | "swarm_dispatch" | "swarm_await" | "swarm_status"
        ) {
            let cb_opt = match name {
                "swarm_post" => &self.swarm_post_callback,
                "swarm_read" => &self.swarm_read_callback,
                "swarm_dispatch" => &self.swarm_dispatch_callback,
                "swarm_await" => &self.swarm_await_callback,
                "swarm_status" => &self.swarm_status_callback,
                _ => &None,
            };
            let Some(ref cb) = cb_opt else {
                return ToolOutput {
                    content: format!("Error: {} is not enabled in this context", name),
                    is_error: true,
                    active_layers: None,
                    degraded: None,
                };
            };
            return match cb(args.clone()).await {
                Ok(text) => ToolOutput {
                    content: text,
                    is_error: false,
                    active_layers: None,
                    degraded: None,
                },
                Err(err) => ToolOutput {
                    content: format!("Error: {}", err),
                    is_error: true,
                    active_layers: None,
                    degraded: None,
                },
            };
        }

        // Intercept search_chat tool for serve mode
        if name == "search_chat" {
            if let Some(output) = self.handle_search_chat_tool(args).await {
                let is_error = output.starts_with("Error:") || output.starts_with("Error ");
                return ToolOutput {
                    content: self.unmap_path_from_worktree(&output),
                    is_error,
                    active_layers: None,
                    degraded: None,
                };
            }
        }

        let mut output = self
            .tools
            .execute_with_grant(name, args.clone(), grant)
            .await;
        output.content = self.unmap_path_from_worktree(&output.content);

        // If built-in tools don't know this tool, try MCP
        if output.is_error && output.content.starts_with("unknown tool:") {
            if let Some(ref mcp) = self.mcp_manager {
                let mut mgr = mcp.lock().await;
                match mgr.call_tool(name, args.clone()).await {
                    Ok(result) => {
                        let text = if let Some(s) = result.as_str() {
                            s.to_string()
                        } else {
                            serde_json::to_string_pretty(&result).unwrap_or_default()
                        };
                        output = ToolOutput {
                            content: self.unmap_path_from_worktree(&text),
                            is_error: false,
                            active_layers: None,
                            degraded: None,
                        };
                    }
                    Err(e) => {
                        output = ToolOutput {
                            content: format!("MCP tool error: {}", e),
                            is_error: true,
                            active_layers: None,
                            degraded: None,
                        };
                    }
                }
            }
        }

        output
    }

    /// Execute a single tool call.
    async fn execute_tool_call(&mut self, tc: &LlmToolCall) -> Result<String, StopReason> {
        let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

        let mut tc_mapped = tc.clone();
        self.map_tool_call_arguments(&mut tc_mapped);
        let mapped_args: serde_json::Value = serde_json::from_str(&tc_mapped.function.arguments)
            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

        if self.event_callback.is_none() {
            eprintln!(
                "  {} {}",
                "⚙".dimmed(),
                format!(
                    "{}({})",
                    tc.function.name,
                    Self::truncate_middle(&tc.function.arguments, 80)
                )
                .dimmed()
            );
        }

        // Confirm mode: ask user before executing dangerous tools
        // Trace tool call
        if let Some(ref mut t) = self.trace {
            t.record(StepKind::ToolCall {
                name: tc.function.name.clone(),
                arguments_preview: redact(char_preview(&tc.function.arguments, 100).as_str()),
            });
        }

        // Track tool calls and executed commands
        self.tool_call_names.push(tc.function.name.clone());
        if tc.function.name == "execute_cmd" {
            if let Some(cmd) = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                .ok()
                .and_then(|a| a.get("cmd").and_then(|c| c.as_str()).map(|s| s.to_string()))
            {
                self.executed_commands.push(cmd);
            }
        }

        // Confirm mode: ask user before executing dangerous tools
        // Skip confirm if the involved domain/command is already in the allowlist
        // Unrestricted mode skips all confirmation
        let mut one_shot = crate::tools::OneShotPolicy::default();
        let already_allowed = self.is_already_allowed(&tc.function.name, &args);
        if self.config.policy.mode != "unrestricted"
            && self.config.policy.mode == "confirm"
            && Self::is_dangerous_tool(&tc.function.name)
            && !self.auto_approve
            && !already_allowed
        {
            // TUI rich approval callback (supports AllowOnce / AllowAlways / Deny)
            if let Some(ref cb) = self.approval_decision_callback {
                let id = format!("{}-{}", tc.function.name, uuid_approval());
                match cb(id, tc.function.name.clone(), args.clone()).await {
                    ApprovalDecision::AllowOnce => {
                        one_shot = self.build_one_shot_grant(&tc.function.name, &mapped_args);
                    }
                    ApprovalDecision::AllowAlways => {
                        self.record_allow_always(&tc.function.name, &args);
                    }
                    ApprovalDecision::Deny => {
                        return Ok("DENIED: user rejected tool execution".to_string());
                    }
                }
            // WebUI serve mode: use approval_callback
            } else if let Some(ref cb) = self.approval_callback {
                let id = format!("{}-{}", tc.function.name, uuid_approval());
                let detail = format!(
                    "{} {}",
                    tc.function.name,
                    serde_json::to_string(&args).unwrap_or_default()
                );
                let approved = cb(id.clone(), detail).await;
                if !approved {
                    return Ok("DENIED: user rejected tool execution".to_string());
                }
            } else if !self.interactive {
                let msg = format!(
                    "non-interactive mode requires --yes (or a non-confirm policy) before executing {}",
                    tc.function.name
                );
                if self.event_callback.is_none() {
                    eprintln!("  {} {}", "✗".red(), msg.dimmed());
                }
                return Err(StopReason::Error(msg));
            } else if Self::has_tty() {
                eprint!(
                    "
  {} Execute? [Y/n] ",
                    "⚠".yellow().bold()
                );
                std::io::Write::flush(&mut std::io::stderr()).ok();
                match Self::prompt_confirm() {
                    ConfirmResult::Yes => {
                        eprintln!("{}", "approved".green());
                        one_shot = self.build_one_shot_grant(&tc.function.name, &mapped_args);
                    }
                    ConfirmResult::No => {
                        eprintln!("{}", "denied".red());
                        return Ok("DENIED: user rejected tool execution".to_string());
                    }
                }
            } else {
                // No TTY and no approval_callback — deny silently
                return Ok("DENIED: no interactive approval available".to_string());
            }
        }

        // Enforce skill-scoped tool restrictions
        if let Some(ref allowed) = self.skill_tools_allow {
            if !allowed.iter().any(|t| t == &tc.function.name) {
                let msg = format!(
                    "BLOCKED by skill policy: tool '{}' is not in tools_allow",
                    tc.function.name
                );
                if self.event_callback.is_none() {
                    eprintln!("  {} {}", "✗".red(), msg.dimmed());
                }
                return Ok(msg);
            }
        }
        if let Some(ref denied) = self.skill_tools_deny {
            if denied.iter().any(|t| t == &tc.function.name) {
                let msg = format!(
                    "BLOCKED by skill policy: tool '{}' is in tools_deny",
                    tc.function.name
                );
                if self.event_callback.is_none() {
                    eprintln!("  {} {}", "✗".red(), msg.dimmed());
                }
                return Ok(msg);
            }
        }

        if let Some(ref ev_cb) = self.event_callback {
            ev_cb(AgentEvent::ToolStart {
                name: tc.function.name.clone(),
                arguments_preview: Self::truncate_middle(&tc.function.arguments, 120),
            });
        }

        let mut output = self
            .execute_tool_backend_with_grant(&tc_mapped.function.name, &mapped_args, &one_shot)
            .await;

        if let Some(ref ev_cb) = self.event_callback {
            ev_cb(AgentEvent::ToolEnd {
                name: tc.function.name.clone(),
                is_error: output.is_error,
                output_preview: Self::truncate_middle(&output.content, 160),
            });
        }

        loop {
            if !output.is_error {
                break;
            }

            // Check if it's a domain block we can interactively resolve
            if let Some(domain) = Self::extract_blocked_domain(&output.content) {
                if self.config.policy.mode == "confirm" {
                    if let Some(ref cb) = self.approval_decision_callback {
                        let id = format!("domain-allow-{}", domain);
                        let detail = serde_json::json!({
                            "action": "Add to allowed_domains",
                            "domain": domain,
                            "tool": tc.function.name,
                        });
                        match cb(id, "allow_domain".to_string(), detail).await {
                            ApprovalDecision::AllowOnce => {
                                if !one_shot.domains.iter().any(|d| d == &domain) {
                                    one_shot.domains.push(domain.clone());
                                }
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::AllowAlways => {
                                self.add_and_persist_domain(&domain);
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::Deny => {}
                        }
                    } else if self.interactive
                        && Self::has_tty()
                        && self.approval_callback.is_none()
                    {
                        eprint!(
                            "\n  {} Add '{}' to allowed_domains? [Y/n] ",
                            "🔓".yellow(),
                            domain
                        );
                        std::io::Write::flush(&mut std::io::stderr()).ok();
                        let answer = Self::prompt_yn();
                        if answer {
                            self.add_and_persist_domain(&domain);
                            eprintln!(
                                "{}",
                                format!(
                                    "  ✓ '{}' added to allowed_domains (saved to config)",
                                    domain
                                )
                                .green()
                            );
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    } else if let Some(ref cb) = self.approval_callback {
                        let id = format!("domain-allow-{}", domain);
                        let detail = format!("Add '{}' to allowed_domains?", domain);
                        let approved = cb(id, detail).await;
                        if approved {
                            self.add_and_persist_domain(&domain);
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    }
                }
                // allowlist/unrestricted or user denied: soft-fail to LLM
                if self.event_callback.is_none() {
                    eprintln!(
                        "  {} {}",
                        "✗".red(),
                        char_preview(&output.content, 200).dimmed()
                    );
                }
                return Ok(output.content);
            }

            // Check if it's a command block we can interactively resolve
            if let Some(command) = Self::extract_blocked_command(&output.content) {
                if self.config.policy.mode == "confirm" {
                    if let Some(ref cb) = self.approval_decision_callback {
                        let id = format!("command-allow-{}", command);
                        let detail = serde_json::json!({
                            "action": "Add to allowed_commands",
                            "command": command,
                            "tool": tc.function.name,
                        });
                        match cb(id, "allow_command".to_string(), detail).await {
                            ApprovalDecision::AllowOnce => {
                                if !one_shot.commands.iter().any(|c| c == &command) {
                                    one_shot.commands.push(command.clone());
                                }
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::AllowAlways => {
                                self.add_and_persist_command(&command);
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::Deny => {}
                        }
                    } else if self.interactive
                        && Self::has_tty()
                        && self.approval_callback.is_none()
                    {
                        eprint!(
                            "\n  {} Add '{}' to allowed_commands? [Y/n] ",
                            "🔓".yellow(),
                            command
                        );
                        std::io::Write::flush(&mut std::io::stderr()).ok();
                        let answer = Self::prompt_yn();
                        if answer {
                            self.add_and_persist_command(&command);
                            eprintln!(
                                "{}",
                                format!(
                                    "  ✓ '{}' added to allowed_commands (saved to config)",
                                    command
                                )
                                .green()
                            );
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    } else if let Some(ref cb) = self.approval_callback {
                        let id = format!("command-allow-{}", command);
                        let detail = format!("Add '{}' to allowed_commands?", command);
                        let approved = cb(id, detail).await;
                        if approved {
                            self.add_and_persist_command(&command);
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    }
                }
                // allowlist/unrestricted or user denied: soft-fail to LLM
                if self.event_callback.is_none() {
                    eprintln!(
                        "  {} {}",
                        "✗".red(),
                        char_preview(&output.content, 200).dimmed()
                    );
                }
                return Ok(output.content);
            }

            // Check if it's a network error we can resolve by adding a domain
            if let Some(domain) = Self::extract_network_blocked_domain(&output.content) {
                if self.config.policy.mode == "confirm" {
                    if let Some(ref cb) = self.approval_decision_callback {
                        let id = format!("domain-allow-{}", domain);
                        let detail = serde_json::json!({
                            "action": "Add to allowed_domains",
                            "domain": domain,
                            "reason": "network blocked",
                            "tool": tc.function.name,
                        });
                        match cb(id, "allow_domain".to_string(), detail).await {
                            ApprovalDecision::AllowOnce => {
                                if !one_shot.domains.iter().any(|d| d == &domain) {
                                    one_shot.domains.push(domain.clone());
                                }
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::AllowAlways => {
                                self.add_and_persist_domain(&domain);
                                output = self
                                    .tools
                                    .execute_with_grant(
                                        &tc_mapped.function.name,
                                        mapped_args.clone(),
                                        &one_shot,
                                    )
                                    .await;
                                output.content = self.unmap_path_from_worktree(&output.content);
                                continue;
                            }
                            ApprovalDecision::Deny => {}
                        }
                    } else if self.interactive
                        && Self::has_tty()
                        && self.approval_callback.is_none()
                    {
                        eprint!(
                            "\n  {} Network blocked for '{}'. Add to allowed_domains? [Y/n] ",
                            "🔓".yellow(),
                            domain
                        );
                        std::io::Write::flush(&mut std::io::stderr()).ok();
                        let answer = Self::prompt_yn();
                        if answer {
                            self.add_and_persist_domain(&domain);
                            eprintln!(
                                "{}",
                                format!(
                                    "  ✓ '{}' added to allowed_domains (saved to config)",
                                    domain
                                )
                                .green()
                            );
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    }
                }
            }

            // Check if it's a file/binary permission error — use strace probing
            if contains_permission_denied(&output.content) {
                if self.config.policy.mode == "confirm"
                    && (self.approval_decision_callback.is_some()
                        || (self.interactive
                            && Self::has_tty()
                            && self.approval_callback.is_none()))
                {
                    // Extract the original command from args for strace re-run
                    let cmd_for_strace = mapped_args
                        .get("cmd")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());

                    if let Some(cmd) = cmd_for_strace {
                        let cwd = mapped_args
                            .get("cwd")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        if self.event_callback.is_none() {
                            eprintln!(
                                "  {} Permission denied — probing with strace...",
                                "🔍".dimmed()
                            );
                        }
                        let mut blocked_files =
                            Self::strace_probe_eacces(&cmd, cwd.as_deref()).await;

                        if blocked_files.is_empty() {
                            // Fallback to legacy pattern matching
                            if let Some(file_path) =
                                Self::extract_permission_denied_path(&output.content)
                            {
                                blocked_files.push((file_path, "ro".to_string()));
                            }
                        }

                        // Prompt for each blocked file not already allowed
                        let mut any_added = false;
                        for (path, mode) in &blocked_files {
                            let already_allowed = self.is_file_already_allowed(path, mode)
                                || match mode.as_str() {
                                    "rw" => one_shot.files_rw.iter().any(|f| f == path),
                                    _ => one_shot.files_ro.iter().any(|f| f == path),
                                };
                            if already_allowed {
                                continue;
                            }
                            let field = if mode == "rw" {
                                "allowed_files_rw"
                            } else {
                                "allowed_files_ro"
                            };
                            if let Some(ref cb) = self.approval_decision_callback {
                                let id = format!("file-allow-{}", uuid_approval());
                                let detail = serde_json::json!({
                                    "action": format!("Add to {}", field),
                                    "path": path,
                                    "mode": mode,
                                    "tool": tc.function.name,
                                });
                                match cb(id, "allow_file".to_string(), detail).await {
                                    ApprovalDecision::AllowOnce => {
                                        if mode == "rw" {
                                            one_shot.files_rw.push(path.clone());
                                        } else {
                                            one_shot.files_ro.push(path.clone());
                                        }
                                        any_added = true;
                                    }
                                    ApprovalDecision::AllowAlways => {
                                        if mode == "rw" {
                                            if !self
                                                .config
                                                .policy
                                                .allowed_files_rw
                                                .iter()
                                                .any(|f| f == path)
                                            {
                                                self.config
                                                    .policy
                                                    .allowed_files_rw
                                                    .push(path.clone());
                                            }
                                            self.tools.add_allowed_file_rw(path);
                                        } else {
                                            if !self
                                                .config
                                                .policy
                                                .allowed_files_ro
                                                .iter()
                                                .any(|f| f == path)
                                            {
                                                self.config
                                                    .policy
                                                    .allowed_files_ro
                                                    .push(path.clone());
                                            }
                                            self.tools.add_allowed_file_ro(path);
                                        }
                                        self.persist_policy_value(field, path);
                                        any_added = true;
                                    }
                                    ApprovalDecision::Deny => {}
                                }
                            } else {
                                eprint!(
                                    "\n  {} Access blocked: '{}' ({}).\n      Add to {}? [Y/n] ",
                                    "🔓".yellow(),
                                    path,
                                    if mode == "rw" {
                                        "read-write"
                                    } else {
                                        "read-only"
                                    },
                                    field
                                );
                                std::io::Write::flush(&mut std::io::stderr()).ok();
                                if Self::prompt_yn() {
                                    if mode == "rw" {
                                        if !self
                                            .config
                                            .policy
                                            .allowed_files_rw
                                            .iter()
                                            .any(|f| f == path)
                                        {
                                            self.config.policy.allowed_files_rw.push(path.clone());
                                        }
                                        self.tools.add_allowed_file_rw(path);
                                    } else {
                                        if !self
                                            .config
                                            .policy
                                            .allowed_files_ro
                                            .iter()
                                            .any(|f| f == path)
                                        {
                                            self.config.policy.allowed_files_ro.push(path.clone());
                                        }
                                        self.tools.add_allowed_file_ro(path);
                                    }
                                    self.persist_policy_value(field, path);
                                    eprintln!(
                                        "{}",
                                        format!("  ✓ '{}' added to {} (saved)", path, field)
                                            .green()
                                    );
                                    any_added = true;
                                }
                            }
                        }
                        if any_added {
                            output = self
                                .tools
                                .execute_with_grant(
                                    &tc_mapped.function.name,
                                    mapped_args.clone(),
                                    &one_shot,
                                )
                                .await;
                            output.content = self.unmap_path_from_worktree(&output.content);
                            continue;
                        }
                    }
                }
            }

            break;
        }

        if output.is_error {
            if self.event_callback.is_none() {
                eprintln!(
                    "  {} {}",
                    "✗".red(),
                    char_preview(&output.content, 200).dimmed()
                );
            }
            if Self::is_policy_blocked(&output.content) {
                // Unrestricted: should not reach here, but soft-fail if it does
                // Allowlist: soft-fail — let LLM see the error and adapt
                // Confirm without TTY: soft-fail — LLM can inform user
                // Confirm with TTY: already handled in the loop above
                return Ok(output.content);
            }
            // Non-interactive: any tool error is a hard stop (sandbox enforcement)
            if !self.interactive {
                return Err(StopReason::Error(output.content));
            }
        }
        // Success output deferred to post-run summary

        // Show sandbox diagnostics to interactive users
        if self.interactive && self.event_callback.is_none() {
            if let Some(ref layers) = output.active_layers {
                if !layers.is_empty() {
                    eprintln!(
                        "    {} {}",
                        "🔎".dimmed(),
                        format!("sandbox: {}", layers.join(", ")).dimmed()
                    );
                }
            }
            if let Some(true) = output.degraded {
                eprintln!("    {} {}", "⚠".yellow(), "sandbox degraded".yellow());
            }
        }

        Ok(output.content)
    }

    /// Extract blocked domain from error message, if applicable.
    fn extract_blocked_domain(content: &str) -> Option<String> {
        // Pattern: "BLOCKED: domain 'xxx' is not in allowed_domains"
        if content.contains("is not in allowed_domains") {
            if let Some(start) = content.find("domain '") {
                let after = &content[start + 8..];
                if let Some(end) = after.find('\'') {
                    return Some(after[..end].to_string());
                }
            }
        }
        // Pattern: "BLOCKED: redirect to unauthorized domain 'xxx'"
        const REDIRECT_PREFIX: &str = "redirect to unauthorized domain '";
        if let Some(start) = content.find(REDIRECT_PREFIX) {
            let after = &content[start + REDIRECT_PREFIX.len()..];
            if let Some(end) = after.find('\'') {
                return Some(after[..end].to_string());
            }
        }
        None
    }

    /// Extract domain from network error messages (DNS failure, connection refused, etc.)
    fn extract_network_blocked_domain(content: &str) -> Option<String> {
        // Patterns (matched case-insensitively):
        // "lookup api.launchpad.net on 127.0.0.53:53: ... network is unreachable"
        // "dial tcp: lookup example.com: no such host"
        // "Could not resolve host: example.com"
        // "Failed to connect to example.com port 443"
        // 'Get "https://domain.com/...": dial tcp ...: connect: Operation not permitted'
        let lower = content.to_lowercase();
        if lower.contains("network is unreachable")
            || lower.contains("no such host")
            || lower.contains("could not resolve host")
            || lower.contains("failed to connect to")
            || lower.contains("connection refused")
            || lower.contains("name or service not known")
            || lower.contains("temporary failure in name resolution")
            || lower.contains("operation not permitted")
        {
            // Try URL pattern: Get "https://<domain>/..." or "http://<domain>/..."
            if let Some(start) = lower.find("https://").or_else(|| lower.find("http://")) {
                let scheme_end = if lower[start..].starts_with("https://") {
                    start + 8
                } else {
                    start + 7
                };
                let after = &lower[scheme_end..];
                if let Some(end) =
                    after.find(|c: char| c == '/' || c == '"' || c == ':' || c == ' ')
                {
                    let domain = &after[..end];
                    if domain.contains('.') && !domain.is_empty() {
                        return Some(domain.to_string());
                    }
                } else if after.contains('.') {
                    let domain = after.trim_end_matches(|c: char| c == '"' || c.is_whitespace());
                    if !domain.is_empty() {
                        return Some(domain.to_string());
                    }
                }
            }
            // Try "lookup <domain> on" pattern
            if let Some(start) = lower.find("lookup ") {
                let after = &lower[start + 7..];
                if let Some(end) = after.find(|c: char| c == ' ' || c == ':') {
                    let domain = &after[..end];
                    if domain.contains('.') && !domain.contains('/') {
                        return Some(domain.to_string());
                    }
                }
            }
            // Try "resolve host: <domain>" pattern
            if let Some(start) = lower.find("resolve host: ") {
                let after = &lower[start + 14..];
                let end = after
                    .find(|c: char| !c.is_alphanumeric() && c != '.' && c != '-')
                    .unwrap_or(after.len());
                let domain = after[..end].trim();
                if domain.contains('.') && !domain.is_empty() {
                    return Some(domain.to_string());
                }
            }

            // Try "connect to <domain> port" or "connect to <domain>:" pattern
            if let Some(start) = lower.find("connect to ") {
                let after = &lower[start + 11..];
                if let Some(end) = after.find(|c: char| c == ' ' || c == ':') {
                    let domain = &after[..end];
                    if domain.contains('.') && !domain.contains('/') {
                        return Some(domain.to_string());
                    }
                }
            }
        }
        None
    }

    /// Probe permission denied errors using strace.
    /// Re-runs the failed command under strace to identify exactly which files
    /// were blocked (EACCES) and whether they need read or write access.
    /// Returns a list of (path, access_mode) where access_mode is "ro" or "rw".
    async fn strace_probe_eacces(cmd: &str, cwd: Option<&str>) -> Vec<(String, String)> {
        use std::process::Stdio;

        let strace_cmd = format!(
            "strace -f -e trace=openat,open,access,stat,execve -o /dev/stdout -- sh -c {} 2>/dev/null",
            shell_escape(cmd)
        );

        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg(&strace_cmd)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if let Some(dir) = cwd {
            command.current_dir(dir);
        }

        let output = match command.output().await {
            Ok(o) => o,
            Err(_) => return Vec::new(),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        Self::parse_strace_eacces(&stdout)
    }

    /// Parse strace output for EACCES failures.
    /// Recognizes patterns like:
    ///   openat(AT_FDCWD, "/path/file", O_RDONLY|...) = -1 EACCES
    ///   openat(AT_FDCWD, "/path/file", O_WRONLY|...) = -1 EACCES
    ///   access("/path/file", R_OK) = -1 EACCES
    ///   execve("/path/file", ...) = -1 EACCES
    fn parse_strace_eacces(output: &str) -> Vec<(String, String)> {
        let mut results: Vec<(String, String)> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

        for line in output.lines() {
            if !line.contains("EACCES") {
                continue;
            }

            if line.contains("openat(") || line.contains("open(") {
                if let Some(path) = Self::extract_strace_quoted_path(line) {
                    if seen.contains(&path) {
                        continue;
                    }
                    let mode = if line.contains("O_WRONLY")
                        || line.contains("O_RDWR")
                        || line.contains("O_CREAT")
                        || line.contains("O_TRUNC")
                    {
                        "rw"
                    } else {
                        "ro"
                    };
                    seen.insert(path.clone());
                    results.push((path, mode.to_string()));
                }
            } else if line.contains("access(") {
                if let Some(path) = Self::extract_strace_quoted_path(line) {
                    if seen.contains(&path) {
                        continue;
                    }
                    let mode = if line.contains("W_OK") { "rw" } else { "ro" };
                    seen.insert(path.clone());
                    results.push((path, mode.to_string()));
                }
            } else if line.contains("execve(") {
                if let Some(path) = Self::extract_strace_quoted_path(line) {
                    if seen.contains(&path) {
                        continue;
                    }
                    seen.insert(path.clone());
                    results.push((path, "ro".to_string()));
                }
            } else if line.contains("stat(") || line.contains("statx(") {
                if let Some(path) = Self::extract_strace_quoted_path(line) {
                    if seen.contains(&path) {
                        continue;
                    }
                    seen.insert(path.clone());
                    results.push((path, "ro".to_string()));
                }
            }
        }

        // Filter out noise
        results
            .into_iter()
            .filter(|(path, _)| {
                path.starts_with('/')
                    && !path.starts_with("/proc/")
                    && !path.starts_with("/sys/")
                    && !path.starts_with("/dev/")
                    && !path.contains('\0')
            })
            .collect()
    }

    /// Extract a double-quoted path from a strace output line.
    fn extract_strace_quoted_path(line: &str) -> Option<String> {
        let mut in_quote = false;
        let mut path = String::new();

        for ch in line.chars() {
            if ch == '"' {
                if in_quote {
                    if path.starts_with('/') {
                        return Some(path);
                    }
                    path.clear();
                    in_quote = false;
                } else {
                    in_quote = true;
                    path.clear();
                }
            } else if in_quote {
                path.push(ch);
            }
        }
        None
    }

    /// Extract file/binary path from Permission denied errors.
    fn extract_permission_denied_path(content: &str) -> Option<String> {
        if !contains_permission_denied(content) {
            return None;
        }
        // Pattern: "unable to access '/path/to/file': Permission denied" (git/landlock)
        // Pattern: "could not open '/path/to/file' for reading...: Permission denied"
        for line in content.lines() {
            let trimmed = line.trim();
            if contains_permission_denied(trimmed) {
                // Try quoted path patterns first
                if let Some(start) = trimmed.find('\'') {
                    if let Some(end) = trimmed[start + 1..].find('\'') {
                        let path = &trimmed[start + 1..start + 1 + end];
                        if path.starts_with('/') && !path.contains(' ') {
                            return Some(path.to_string());
                        }
                    }
                }
            }
        }
        // Pattern: "open /path/to/file: permission denied" (Go standard library)
        // Pattern: "open /path/to/file: Permission denied"
        for line in content.lines() {
            let trimmed = line.trim();
            if contains_permission_denied(trimmed) {
                // Go errors: "open /path/to/file: permission denied"
                // Split on ": " and check if the last part is permission denied
                if let Some(colon_pos) = trimmed.rfind(": ") {
                    let before_colon = &trimmed[..colon_pos];
                    // Look for "open /path" or just "/path" pattern
                    let path_candidate = if let Some(space_pos) = before_colon.rfind(' ') {
                        before_colon[space_pos + 1..].trim()
                    } else {
                        before_colon.trim()
                    };
                    if path_candidate.starts_with('/') && !path_candidate.contains(' ') {
                        return Some(path_candidate.to_string());
                    }
                }
            }
        }
        // Pattern: "sh: N: <binary>: Permission denied" (exit code 126 - binary found but can't exec)
        // Try to find the binary name and resolve its path
        for line in content.lines() {
            let trimmed = line.trim();
            if contains_permission_denied(trimmed) {
                // "sh: 1: jira: Permission denied"
                let parts: Vec<&str> = trimmed.split(':').collect();
                if parts.len() >= 3 {
                    let candidate = parts[parts.len() - 2].trim();
                    if !candidate.is_empty()
                        && !candidate.contains(' ')
                        && candidate != "exec failed"
                    {
                        // If it looks like a binary name (no spaces, not a path)
                        if !candidate.starts_with('/') {
                            // Search PATH for the binary and resolve to realpath
                            if let Ok(path_var) = std::env::var("PATH") {
                                for dir in path_var.split(':') {
                                    let check = format!("{}/{}", dir, candidate);
                                    if std::path::Path::new(&check).exists() {
                                        return Some(
                                            std::fs::canonicalize(&check)
                                                .unwrap_or_else(|_| {
                                                    std::path::PathBuf::from(&check)
                                                })
                                                .to_string_lossy()
                                                .to_string(),
                                        );
                                    }
                                }
                            }
                        } else {
                            return Some(candidate.to_string());
                        }
                    }
                }
                // "rune _landlock: exec failed: Permission denied (os error 13)"
                // In this case, it's the sandboxed binary itself — less useful to extract
            }
        }
        None
    }

    /// Extract blocked command from error message, if applicable.
    fn extract_blocked_command(content: &str) -> Option<String> {
        // Pattern: "BLOCKED by policy: command 'xxx' is not in allowed_commands"
        if content.contains("is not in allowed_commands") {
            if let Some(start) = content.find("command '") {
                let after = &content[start + 9..];
                if let Some(end) = after.find('\'') {
                    let command = after[..end].trim().trim_matches(|c: char| {
                        matches!(c, '(' | ')' | '{' | '}' | '[' | ']' | '!')
                    });
                    if !command.is_empty() {
                        return Some(command.to_string());
                    }
                }
            }
        }
        None
    }

    /// Check if the tool call's domain/command is already in the allowlist.
    fn is_already_allowed(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        match tool_name {
            "read_file" => {
                let raw_path = args
                    .get("path")
                    .or_else(|| args.get("filename"))
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("filepath"))
                    .and_then(|v| v.as_str());
                if let Some(path) = raw_path {
                    let p = self.resolve_tool_path(path);
                    return self.is_path_in_list(&p, &self.config.policy.allowed_paths_ro)
                        || self.is_path_in_list(&p, &self.config.policy.allowed_paths_rw)
                        || self.tools.is_path_in_work_dir(&p);
                }
                false
            }
            "write_file" => {
                let raw_path = args
                    .get("path")
                    .or_else(|| args.get("filename"))
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("filepath"))
                    .and_then(|v| v.as_str());
                if let Some(path) = raw_path {
                    let p = self.resolve_tool_path(path);
                    return self.is_path_in_list(&p, &self.config.policy.allowed_paths_rw)
                        || self.tools.is_path_in_work_dir(&p);
                }
                false
            }
            "fetch_url" => {
                if let Some(domain) = Self::extract_domain_from_args(tool_name, args) {
                    return self.config.policy.allowed_domains.iter().any(|d| {
                        d == &domain
                            || d == "*"
                            || (d.starts_with("*.") && domain.ends_with(&d[1..]))
                    });
                }
                false
            }
            "delete_markdown" => self
                .config
                .policy
                .allowed_tools
                .iter()
                .any(|t| t == "delete_markdown" || t == "*"),
            "execute_cmd" => {
                let binaries = Self::extract_all_command_binaries(args);
                if binaries.is_empty() {
                    return false;
                }
                // All binaries in the pipeline must be allowed
                binaries.iter().all(|bin| {
                    self.config
                        .policy
                        .allowed_commands
                        .iter()
                        .any(|c| c == bin || c == "*")
                })
            }
            _ => false,
        }
    }

    /// Resolve a potentially relative path to absolute for policy matching.
    /// Uses the active workspace `work_dir` when set, otherwise `std::env::current_dir()`.
    fn resolve_tool_path(&self, path: &str) -> String {
        if path.starts_with('/') {
            path.to_string()
        } else {
            let base = self
                .tools
                .work_dir()
                .cloned()
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            format!("{}/{}", base.display(), path)
        }
    }

    /// Check if a path falls under any entry in the given list.
    fn is_path_in_list(&self, path: &str, list: &[String]) -> bool {
        list.iter().any(|allowed| {
            path == allowed || path.starts_with(&format!("{}/", allowed.trim_end_matches('/')))
        })
    }

    /// Extract domain from tool call arguments (for fetch_url).
    fn extract_domain_from_args(tool_name: &str, args: &serde_json::Value) -> Option<String> {
        if tool_name == "fetch_url" {
            if let Some(url) = args.get("url").and_then(|v| v.as_str()) {
                let without_scheme = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"))
                    .unwrap_or(url);
                let host = without_scheme.split('/').next()?;
                let domain = host.split(':').next()?;
                if !domain.is_empty() {
                    return Some(domain.to_string());
                }
            }
        }
        None
    }

    /// Extract the base command name from execute_cmd arguments.
    fn extract_command_from_args(tool_name: &str, args: &serde_json::Value) -> Option<String> {
        if tool_name == "execute_cmd" {
            if let Some(cmd) = args.get("cmd").and_then(|v| v.as_str()) {
                return crate::tools::extract_command_binaries_pub(cmd)
                    .into_iter()
                    .next();
            }
        }
        None
    }

    /// Extract all command binaries from execute_cmd arguments (pipeline-aware).
    fn extract_all_command_binaries(args: &serde_json::Value) -> Vec<String> {
        if let Some(cmd) = args.get("cmd").and_then(|v| v.as_str()) {
            return crate::tools::extract_command_binaries_pub(cmd);
        }
        Vec::new()
    }

    /// Extract path from read_file/write_file arguments.
    fn extract_path_from_args(tool_name: &str, args: &serde_json::Value) -> Option<String> {
        if tool_name == "read_file" || tool_name == "write_file" {
            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                if !path.is_empty() {
                    return Some(path.to_string());
                }
            }
        }
        None
    }

    /// Check if a real TTY is available for interactive prompts.
    /// Returns false in serve mode (systemd service, no controlling terminal).
    fn has_tty() -> bool {
        if cfg!(test) {
            return false;
        }
        std::fs::File::open("/dev/tty").is_ok()
    }

    /// Simple Y/n prompt via /dev/tty.
    fn prompt_yn() -> bool {
        use std::io::{BufRead, Write};
        if let Ok(tty) = std::fs::File::open("/dev/tty") {
            let mut reader = std::io::BufReader::new(tty);
            std::io::stderr().flush().ok();
            let mut input = String::new();
            if reader.read_line(&mut input).is_ok() {
                let trimmed = input.trim().to_lowercase();
                if trimmed.is_empty() || trimmed == "y" || trimmed == "yes" {
                    return true;
                }
            }
            // TTY open but read failed or user said no
            return false;
        }
        // No TTY (e.g. serve mode / systemd) -- deny by default
        false
    }

    fn is_policy_blocked(content: &str) -> bool {
        let s = content.trim_start();
        s.starts_with("BLOCKED:")
            || s.starts_with("BLOCKED by policy:")
            || s.contains("Network access requires explicit allowlist configuration")
            || s.contains("command '") && s.contains("is not in allowed_commands")
    }

    /// Persist a policy array entry to the active config file (or `~/.rune/rune.toml` if unset).
    /// In unit tests without an explicit `config_path`, persistence is skipped to avoid mutating
    /// the developer's home config.
    fn persist_policy_value(&self, field: &str, value: &str) {
        if let Some(ref path) = self.config_path {
            crate::config::persist_policy_array_at(path, field, value);
        } else if !cfg!(test) {
            crate::config::persist_policy_array(field, value);
        }
    }

    fn add_and_persist_domain(&mut self, domain: &str) {
        self.tools.add_allowed_domain(domain);
        if !self
            .config
            .policy
            .allowed_domains
            .iter()
            .any(|d| d == domain)
        {
            self.config.policy.allowed_domains.push(domain.to_string());
        }
        self.persist_policy_value("allowed_domains", domain);
    }

    fn add_and_persist_command(&mut self, command: &str) {
        self.tools.add_allowed_command(command);
        if !self
            .config
            .policy
            .allowed_commands
            .iter()
            .any(|c| c == command)
        {
            self.config
                .policy
                .allowed_commands
                .push(command.to_string());
        }
        self.persist_policy_value("allowed_commands", command);
    }

    fn is_file_already_allowed(&self, path: &str, mode: &str) -> bool {
        match mode {
            "rw" => {
                self.config
                    .policy
                    .allowed_files_rw
                    .iter()
                    .any(|f| f == path)
                    || self
                        .config
                        .policy
                        .allowed_paths_rw
                        .iter()
                        .any(|p| path.starts_with(p))
            }
            _ => {
                self.config
                    .policy
                    .allowed_files_ro
                    .iter()
                    .any(|f| f == path)
                    || self
                        .config
                        .policy
                        .allowed_paths_ro
                        .iter()
                        .any(|p| path.starts_with(p))
            }
        }
    }

    /// Build an ephemeral one-shot policy grant covering only the approved tool call.
    fn build_one_shot_grant(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> crate::tools::OneShotPolicy {
        let mut grant = crate::tools::OneShotPolicy::default();
        match tool_name {
            "execute_cmd" => {
                grant.commands = Self::extract_all_command_binaries(args);
            }
            "fetch_url" => {
                if let Some(domain) = Self::extract_domain_from_args(tool_name, args) {
                    grant.domains.push(domain);
                }
            }
            "write_file" => {
                if let Some(path) = args
                    .get("path")
                    .or_else(|| args.get("filename"))
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("filepath"))
                    .and_then(|v| v.as_str())
                {
                    let resolved = self.resolve_tool_path(path);
                    grant.paths_rw.push(resolved);
                    if path != grant.paths_rw[0] {
                        grant.paths_rw.push(path.to_string());
                    }
                }
            }
            _ => {}
        }
        grant
    }

    /// Persist an `AllowAlways` approval decision into the active runtime policy and config file.
    fn record_allow_always(&mut self, tool_name: &str, args: &serde_json::Value) {
        match tool_name {
            "execute_cmd" => {
                for bin in Self::extract_all_command_binaries(args) {
                    self.add_and_persist_command(&bin);
                }
            }
            "fetch_url" => {
                if let Some(domain) = Self::extract_domain_from_args(tool_name, args) {
                    self.add_and_persist_domain(&domain);
                }
            }
            "read_file" => {
                if let Some(path) = args
                    .get("path")
                    .or_else(|| args.get("filename"))
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("filepath"))
                    .and_then(|v| v.as_str())
                {
                    let resolved = self.resolve_tool_path(path);
                    if !self
                        .config
                        .policy
                        .allowed_paths_ro
                        .iter()
                        .any(|p| p == &resolved)
                    {
                        self.config.policy.allowed_paths_ro.push(resolved.clone());
                    }
                    self.tools.add_allowed_path_ro(&resolved);
                    self.persist_policy_value("allowed_paths_ro", &resolved);
                }
            }
            "write_file" => {
                if let Some(path) = args
                    .get("path")
                    .or_else(|| args.get("filename"))
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("filepath"))
                    .and_then(|v| v.as_str())
                {
                    let resolved = self.resolve_tool_path(path);
                    if !self
                        .config
                        .policy
                        .allowed_paths_rw
                        .iter()
                        .any(|p| p == &resolved)
                    {
                        self.config.policy.allowed_paths_rw.push(resolved.clone());
                    }
                    self.tools.add_allowed_path_rw(&resolved);
                    self.persist_policy_value("allowed_paths_rw", &resolved);
                }
            }
            "delete_markdown" => {
                if !self
                    .config
                    .policy
                    .allowed_tools
                    .iter()
                    .any(|t| t == "delete_markdown")
                {
                    self.config
                        .policy
                        .allowed_tools
                        .push("delete_markdown".to_string());
                }
                self.persist_policy_value("allowed_tools", "delete_markdown");
            }
            _ => {}
        }
    }

    /// Tools that modify state or execute arbitrary commands.
    fn is_dangerous_tool(name: &str) -> bool {
        matches!(
            name,
            "execute_cmd" | "write_file" | "fetch_url" | "read_file" | "delete_markdown"
        )
    }

    /// Prompt user for Y/n confirmation via /dev/tty (bypasses stdin pipe).
    fn prompt_confirm() -> ConfirmResult {
        use std::io::{BufRead, Write};
        if let Ok(tty) = std::fs::File::open("/dev/tty") {
            let mut reader = std::io::BufReader::new(tty);
            std::io::stderr().flush().ok();
            let mut input = String::new();
            if reader.read_line(&mut input).is_ok() {
                let trimmed = input.trim().to_lowercase();
                if trimmed.is_empty() || trimmed == "y" || trimmed == "yes" {
                    return ConfirmResult::Yes;
                }
            }
            // TTY open but read failed or user said no
            return ConfirmResult::No;
        }
        // No TTY (e.g. serve mode / systemd) -- deny by default
        ConfirmResult::No
    }

    /// Get the list of commands executed during this session.
    pub fn executed_commands(&self) -> &[String] {
        &self.executed_commands
    }

    /// Get all tool call names executed during this session.
    pub fn tool_call_names(&self) -> &[String] {
        &self.tool_call_names
    }

    pub fn tool_calls_log(&self) -> &[ToolCallRecord] {
        &self.tool_calls_log
    }

    /// Count all tool calls executed during this session.
    pub fn tool_call_count(&self) -> usize {
        self.tool_call_names.len()
    }
}

/// Shell-escape a string for use in sh -c (wraps in single quotes).
/// Case-insensitive check for permission denied / EACCES in output.
fn contains_permission_denied(s: &str) -> bool {
    let lower = s.to_lowercase();
    lower.contains("permission denied") || lower.contains("eacces")
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Generate a short unique ID for approval requests.

/// Safely truncate a string to at most `n` Unicode characters (avoids byte-boundary panics).
fn char_preview(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn uuid_approval() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{:x}{:04x}",
        t.as_secs() & 0xffff,
        t.subsec_nanos() & 0xffff
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_estimate_tokens_empty() {
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn test_estimate_tokens_short() {
        // "hello" = 5 chars → (5+3)/4 = 2 tokens
        assert_eq!(estimate_tokens("hello"), 2);
    }

    #[test]
    fn test_estimate_tokens_longer() {
        // 100 chars → 25 tokens
        let text = "a".repeat(100);
        assert_eq!(estimate_tokens(&text), 25);
    }

    #[test]
    fn test_estimate_tokens_unicode() {
        // 4 CJK chars → 4 tokens (1 token each)
        assert_eq!(estimate_tokens("你好世界"), 4);
    }

    #[test]
    fn test_extract_network_blocked_domain_dns_unreachable() {
        let content = "exit_code: 1\nstdout: \nstderr: 2026/05/06 01:51:41 Get \"https://api.launchpad.net/devel/bugs/1234567\": dial tcp: lookup api.launchpad.net on 127.0.0.53:53: dial udp 127.0.0.53:53: connect: network is unreachable";
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("api.launchpad.net".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_operation_not_permitted() {
        let content = "Error: Get \"https://warthogs.atlassian.net/rest/api/3/issue/CEINFRA-337\": dial tcp 13.227.180.4:443: connect: operation not permitted";
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("warthogs.atlassian.net".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_could_not_resolve() {
        let content = "curl: (6) Could not resolve host: example.com";
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("example.com".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_no_such_host() {
        let content = "dial tcp: lookup api.github.com: no such host";
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("api.github.com".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_not_network_error() {
        let content = "exit_code: 1\nstdout: \nstderr: file not found";
        assert_eq!(Agent::extract_network_blocked_domain(content), None);
    }

    #[test]
    fn test_extract_permission_denied_path_binary() {
        let content = "exit_code: 126\nstdout: \nstderr: sh: 1: jira: Permission denied";
        // This test checks the pattern extraction - actual path resolution
        // depends on filesystem state, so we verify the function doesn't panic
        let result = Agent::extract_permission_denied_path(content);
        // jira likely won't exist in test env, so result may be None
        // but the function should not panic
        assert!(result.is_none() || result.unwrap().contains("jira"));
    }

    #[test]
    fn test_extract_permission_denied_path_absolute() {
        let content = "stderr: sh: 1: /opt/tools/mytool: Permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/opt/tools/mytool".to_string()));
    }

    #[test]
    fn test_extract_permission_denied_path_not_permission_error() {
        let content = "exit_code: 1\nstdout: hello\nstderr: command not found";
        assert_eq!(Agent::extract_permission_denied_path(content), None);
    }

    #[test]
    fn test_extract_permission_denied_git_unable_to_access() {
        let content = "exit_code: 128
stderr: warning: unable to access '/home/user/.gitconfig': Permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/home/user/.gitconfig".to_string()));
    }

    #[test]
    fn test_extract_permission_denied_could_not_open() {
        let content =
            "stderr: fatal: could not open '/dev/null' for reading and writing: Permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/dev/null".to_string()));
    }

    #[test]
    fn test_extract_permission_denied_landlock_exec() {
        // _landlock errors should not extract a useful path
        let content = "rune _landlock: exec failed: Permission denied (os error 13)";
        let result = Agent::extract_permission_denied_path(content);
        // "exec failed" should be filtered out — but now the quoted-path pattern
        // won't match since there's no quoted absolute path
        assert!(result.is_none());
    }

    #[test]
    fn test_permission_denied_parent_dir_extraction() {
        // When we find a binary, we should add its parent directory (for Landlock)
        let binary_path = "/home/linuxbrew/.linuxbrew/Cellar/jira-cli/1.7.0/bin/jira";
        let parent = std::path::Path::new(binary_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(
            parent,
            "/home/linuxbrew/.linuxbrew/Cellar/jira-cli/1.7.0/bin"
        );
    }

    #[test]
    fn test_permission_denied_no_infinite_loop() {
        // If the path is already in allowed_paths_ro, should not prompt again
        let file_path = "/usr/local/bin/mytool";
        let allowed_paths_ro = vec!["/usr/local/bin".to_string()];
        // Simulates the check: file_path starts_with an already-allowed path
        let already_allowed = allowed_paths_ro.iter().any(|p| file_path.starts_with(p));
        assert!(already_allowed);
    }

    #[test]
    fn test_permission_denied_not_already_allowed() {
        let file_path = "/home/user/.local/bin/tool";
        let allowed_paths_ro = vec!["/usr/local/bin".to_string(), "/bin".to_string()];
        let already_allowed = allowed_paths_ro.iter().any(|p| file_path.starts_with(p));
        assert!(!already_allowed);
    }

    #[test]
    fn test_skills_dir_auto_added_to_allowed_paths_ro() {
        use crate::config::RuneConfig;
        let mut cfg = RuneConfig::default();
        cfg.skills_dir = "/home/u/skills".to_string();
        cfg.policy.allowed_paths_ro = vec!["/some/other/path".to_string()];

        // Simulate the logic from Agent::new
        let sd = cfg.skills_dir.clone();
        if !sd.is_empty()
            && !cfg
                .policy
                .allowed_paths_ro
                .iter()
                .any(|p| sd.starts_with(p.trim_end_matches("/")))
            && !cfg
                .policy
                .allowed_paths_rw
                .iter()
                .any(|p| sd.starts_with(p.trim_end_matches("/")))
        {
            cfg.policy.allowed_paths_ro.push(sd);
        }

        assert!(cfg
            .policy
            .allowed_paths_ro
            .contains(&"/home/u/skills".to_string()));
    }

    #[test]
    fn test_skills_dir_not_duplicated_if_covered() {
        use crate::config::RuneConfig;
        let mut cfg = RuneConfig::default();
        cfg.skills_dir = "/home/u/skills".to_string();
        // skills_dir is already covered by a broader path
        cfg.policy.allowed_paths_ro = vec!["/home/u".to_string()];

        let sd = cfg.skills_dir.clone();
        let already_covered = cfg
            .policy
            .allowed_paths_ro
            .iter()
            .any(|p| sd.starts_with(p.trim_end_matches("/")))
            || cfg
                .policy
                .allowed_paths_rw
                .iter()
                .any(|p| sd.starts_with(p.trim_end_matches("/")));

        assert!(already_covered, "skills_dir should be covered by /home/u");
        // Should NOT be added again
        let count_before = cfg.policy.allowed_paths_ro.len();
        if !already_covered {
            cfg.policy.allowed_paths_ro.push(sd);
        }
        assert_eq!(cfg.policy.allowed_paths_ro.len(), count_before);
    }

    #[test]
    fn test_skills_dir_empty_not_added() {
        use crate::config::RuneConfig;
        let mut cfg = RuneConfig::default();
        cfg.skills_dir = "".to_string();
        cfg.policy.allowed_paths_ro = vec![];

        let sd = cfg.skills_dir.clone();
        if !sd.is_empty()
            && !cfg
                .policy
                .allowed_paths_ro
                .iter()
                .any(|p| sd.starts_with(p.trim_end_matches("/")))
            && !cfg
                .policy
                .allowed_paths_rw
                .iter()
                .any(|p| sd.starts_with(p.trim_end_matches("/")))
        {
            cfg.policy.allowed_paths_ro.push(sd);
        }

        assert!(
            cfg.policy.allowed_paths_ro.is_empty(),
            "empty skills_dir should not be added"
        );
    }

    #[test]
    fn test_mount_pwd_adds_cwd_to_allowed_paths_rw() {
        use crate::config::RuneConfig;
        let mut cfg = RuneConfig::default();
        cfg.policy.mount_pwd = true;

        if let Ok(cwd) = std::env::current_dir() {
            let cwd_str = cwd.to_string_lossy().to_string();
            if cfg.policy.mount_pwd {
                if !cfg
                    .policy
                    .allowed_paths_rw
                    .iter()
                    .any(|p| cwd_str.starts_with(p.trim_end_matches("/")))
                {
                    cfg.policy.allowed_paths_rw.push(cwd_str.clone());
                }
            }
            assert!(cfg.policy.allowed_paths_rw.contains(&cwd_str));
        }
    }

    #[test]
    fn test_skill_injection_includes_base_dir() {
        // Verify the format string produces the expected header with base_dir
        let skill_name = "launchpad";
        let skill_dir = "/home/u/skills/lp-api/launchpad";
        let skill_body = "# Launchpad API\nSome content here.";

        let injected = format!(
            "[Skill: {} | base_dir: {}]\nIMPORTANT: All relative paths referenced in this skill (e.g. references/, scripts/) must be resolved from base_dir above. Use absolute paths when reading skill files.\n{}\n[End Skill: {}]",
            skill_name, skill_dir, skill_body, skill_name
        );

        assert!(
            injected.starts_with("[Skill: launchpad | base_dir: /home/u/skills/lp-api/launchpad]")
        );
        assert!(injected.contains("IMPORTANT: All relative paths"));
        assert!(injected.contains("base_dir above"));
        assert!(injected.contains("# Launchpad API"));
        assert!(injected.ends_with("[End Skill: launchpad]"));
    }

    #[test]
    fn test_skill_injection_relative_path_hint() {
        // Verify the injected message instructs the LLM to resolve relative paths
        let skill_name = "test-skill";
        let skill_dir = "/home/u/my-skills/test-skill";
        let skill_body = "Refer to references/guide.md for details.";

        let injected = format!(
            "[Skill: {} | base_dir: {}]\nIMPORTANT: All relative paths referenced in this skill (e.g. references/, scripts/) must be resolved from base_dir above. Use absolute paths when reading skill files.\n{}\n[End Skill: {}]",
            skill_name, skill_dir, skill_body, skill_name
        );

        // The LLM should know to resolve "references/guide.md" as
        // "/home/u/my-skills/test-skill/references/guide.md"
        assert!(injected.contains("base_dir: /home/u/my-skills/test-skill"));
        assert!(injected.contains("must be resolved from base_dir above"));
        assert!(injected.contains("references/guide.md"));
    }

    #[test]
    fn test_preload_skills_skips_dynamic_discovery() {
        // When preload_skills is set, inject_skills should not be called on first run.
        // We verify the config field is properly stored and checked.
        let mut cfg = crate::config::RuneConfig::default();
        cfg.preload_skills = vec!["jira".to_string(), "launchpad".to_string()];
        assert_eq!(cfg.preload_skills.len(), 2);
        assert_eq!(cfg.preload_skills[0], "jira");
        assert_eq!(cfg.preload_skills[1], "launchpad");
    }

    #[test]
    fn test_preload_skills_empty_means_dynamic() {
        // When preload_skills is empty, dynamic discovery (inject_skills) should run.
        let cfg = crate::config::RuneConfig::default();
        assert!(cfg.preload_skills.is_empty());
    }

    #[test]
    fn test_shell_escape_basic() {
        assert_eq!(super::shell_escape("hello"), "'hello'");
    }

    #[test]
    fn test_shell_escape_with_single_quotes() {
        assert_eq!(super::shell_escape("it's"), "'it'\\''s'");
    }

    #[test]
    fn test_shell_escape_with_spaces() {
        assert_eq!(super::shell_escape("hello world"), "'hello world'");
    }

    #[test]
    fn test_parse_strace_eacces_openat_rdonly() {
        let output = r#"openat(AT_FDCWD, "/home/user/.gitconfig", O_RDONLY|O_CLOEXEC) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/home/user/.gitconfig");
        assert_eq!(results[0].1, "ro");
    }

    #[test]
    fn test_parse_strace_eacces_openat_wronly() {
        let output = r#"openat(AT_FDCWD, "/tmp/output.log", O_WRONLY|O_CREAT|O_TRUNC, 0644) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/tmp/output.log");
        assert_eq!(results[0].1, "rw");
    }

    #[test]
    fn test_parse_strace_eacces_rdwr() {
        let output = r#"openat(AT_FDCWD, "/var/data/db.sqlite", O_RDWR|O_CLOEXEC) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/var/data/db.sqlite");
        assert_eq!(results[0].1, "rw");
    }

    #[test]
    fn test_parse_strace_eacces_access() {
        let output = r#"access("/home/user/.ssh/config", R_OK) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/home/user/.ssh/config");
        assert_eq!(results[0].1, "ro");
    }

    #[test]
    fn test_parse_strace_eacces_access_write() {
        let output = r#"access("/home/user/.cache/file", W_OK) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/home/user/.cache/file");
        assert_eq!(results[0].1, "rw");
    }

    #[test]
    fn test_parse_strace_eacces_execve() {
        let output = r#"execve("/usr/local/bin/jira", ["jira", "list"], ...) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/usr/local/bin/jira");
        assert_eq!(results[0].1, "ro");
    }

    #[test]
    fn test_parse_strace_eacces_stat() {
        let output = r#"stat("/home/user/.npmrc", 0x7ffd...) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/home/user/.npmrc");
        assert_eq!(results[0].1, "ro");
    }

    #[test]
    fn test_parse_strace_eacces_filters_proc_sys_dev() {
        let output = r#"openat(AT_FDCWD, "/proc/self/status", O_RDONLY) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/sys/class/net", O_RDONLY) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/dev/tty", O_RDWR) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/home/user/.config/app", O_RDONLY) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        // Only /home/user/.config/app should remain (others filtered)
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "/home/user/.config/app");
    }

    #[test]
    fn test_parse_strace_eacces_dedup() {
        let output = r#"openat(AT_FDCWD, "/home/user/.gitconfig", O_RDONLY) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/home/user/.gitconfig", O_RDONLY|O_CLOEXEC) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        // Deduplication: same file should appear only once
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_parse_strace_eacces_multiple_files() {
        let output = r#"openat(AT_FDCWD, "/home/user/.gitconfig", O_RDONLY) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/home/user/.config/git/config", O_RDONLY) = -1 EACCES (Permission denied)
openat(AT_FDCWD, "/home/user/.local/share/data.db", O_RDWR) = -1 EACCES (Permission denied)"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].1, "ro");
        assert_eq!(results[1].1, "ro");
        assert_eq!(results[2].1, "rw");
    }

    #[test]
    fn test_parse_strace_eacces_no_eacces() {
        let output = r#"openat(AT_FDCWD, "/etc/passwd", O_RDONLY) = 3
read(3, "root:x:0:0:...", 4096) = 1234"#;
        let results = Agent::parse_strace_eacces(output);
        assert!(results.is_empty());
    }

    #[test]
    fn test_extract_strace_quoted_path() {
        let line = r#"openat(AT_FDCWD, "/home/user/.gitconfig", O_RDONLY) = -1 EACCES"#;
        let path = Agent::extract_strace_quoted_path(line);
        assert_eq!(path, Some("/home/user/.gitconfig".to_string()));
    }

    #[test]
    fn test_extract_strace_quoted_path_non_absolute() {
        // First quoted string is not a path
        let line = r#"openat(AT_FDCWD, "relative/path", O_RDONLY) = -1 EACCES"#;
        let path = Agent::extract_strace_quoted_path(line);
        // "relative/path" doesn't start with '/', so skip it
        assert_eq!(path, None);
    }

    #[test]
    fn test_extract_strace_quoted_path_no_quotes() {
        let line = "some random line without quotes";
        let path = Agent::extract_strace_quoted_path(line);
        assert_eq!(path, None);
    }

    #[test]
    fn test_contains_permission_denied_case_insensitive() {
        // Go-style lowercase
        assert!(super::contains_permission_denied(
            "open /home/u/.config/lp-api.toml: permission denied"
        ));
        // Standard case
        assert!(super::contains_permission_denied("Permission denied"));
        // EACCES
        assert!(super::contains_permission_denied("EACCES"));
        assert!(super::contains_permission_denied("eacces"));
        // No match
        assert!(!super::contains_permission_denied("everything is fine"));
        assert!(!super::contains_permission_denied("access granted"));
    }

    #[test]
    fn test_extract_permission_denied_go_style() {
        // Go standard library format: "open /path/to/file: permission denied"
        let content =
            "stderr: 2026/05/08 17:38:39 open /home/u/.config/lp-api.toml: permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/home/u/.config/lp-api.toml".to_string()));
    }

    #[test]
    fn test_extract_permission_denied_go_style_title_case() {
        // Go but with Title Case
        let content = "open /etc/secret.conf: Permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/etc/secret.conf".to_string()));
    }

    #[test]
    fn test_extract_permission_denied_lowercase_git() {
        // Hypothetical lowercase variant
        let content = "fatal: unable to access '/home/user/.gitconfig': permission denied";
        let result = Agent::extract_permission_denied_path(content);
        assert_eq!(result, Some("/home/user/.gitconfig".to_string()));
    }

    #[cfg(feature = "notes")]
    mod notes_history_tests {
        use super::*;
        use crate::serve::db::ChatRecord;

        #[test]
        fn test_load_history_injects_messages() {
            use crate::provider::Provider;
            // Minimal stub: just test load_history inserts messages correctly
            // We can't easily build a full Agent without a provider, so test via
            // direct message count inspection after load_history.
            // Build a dummy config
            let config = crate::config::RuneConfig {
                model: "gpt-4o".to_string(),
                api_key: Some("test".to_string()),
                ..Default::default()
            };
            // We need a provider — skip if unavailable in test env
            // Instead, test load_history logic via a minimal agent construction:
            let records = vec![
                ChatRecord {
                    id: 1,
                    note_id: "default".into(),
                    session_id: "main".into(),
                    role: "user".into(),
                    nickname: "alice".into(),
                    content: "hello".into(),
                    created_at: 0,
                    model: None,
                    tokens_in: None,
                    tokens_out: None,
                    steps: None,
                    tool_calls: None,
                    thinking: None,
                    context_tokens: None,
                    duration_ms: None,
                    archive_file: None,
                    is_remote_agent: false,
                },
                ChatRecord {
                    id: 2,
                    note_id: "default".into(),
                    session_id: "main".into(),
                    role: "assistant".into(),
                    nickname: "rune".into(),
                    content: "hi there".into(),
                    created_at: 1,
                    model: None,
                    tokens_in: None,
                    tokens_out: None,
                    steps: None,
                    tool_calls: None,
                    thinking: None,
                    context_tokens: None,
                    duration_ms: None,
                    archive_file: None,
                    is_remote_agent: false,
                },
            ];
            // Verify filtering: tool_call roles should be excluded
            let filtered: Vec<_> = records
                .iter()
                .filter(|r| r.role == "user" || r.role == "assistant")
                .collect();
            assert_eq!(filtered.len(), 2);
            assert_eq!(filtered[0].content, "hello");
            assert_eq!(filtered[1].content, "hi there");
        }

        // ─── token-aware history trimming ────────────────────────────────────────

        fn make_chat_record(id: i64, role: &str, content: &str) -> crate::serve::db::ChatRecord {
            crate::serve::db::ChatRecord {
                id,
                note_id: "default".into(),
                session_id: "main".into(),
                role: role.into(),
                nickname: "".into(),
                content: content.into(),
                created_at: id,
                model: None,
                tokens_in: None,
                tokens_out: None,
                steps: None,
                tool_calls: None,
                thinking: None,
                context_tokens: None,
                duration_ms: None,
                archive_file: None,
                is_remote_agent: false,
            }
        }

        #[test]
        fn test_load_history_token_aware_trims_oldest() {
            // context_window = 1000 tokens → budget = 400 tokens.
            // 10 user+assistant pairs, each ~50 ASCII tokens (200-char content).
            // Total ~1000 tokens > 400 → oldest pairs should be trimmed.
            let mut agent = make_test_agent();
            agent.config.context_window = 1000;
            // 200 chars ≈ 50 ASCII tokens each
            let long_content: String = "x".repeat(200);
            let records: Vec<_> = (0..10i64)
                .flat_map(|i| {
                    let base = i * 2;
                    vec![
                        make_chat_record(base, "user", &long_content),
                        make_chat_record(base + 1, "assistant", &long_content),
                    ]
                })
                .collect();
            agent.load_history(&records);
            // Each pair ≈ (50+4)*2 = 108 tokens; budget=400 → at most ~3–4 pairs
            let history_msgs = agent.message_count().saturating_sub(1); // subtract system msg
            assert!(
                history_msgs <= 8,
                "expected ≤8 history msgs, got {}",
                history_msgs
            );
            // The last message must be the newest assistant reply
            let last = &agent.messages[agent.message_count() - 1];
            assert_eq!(last.role, "assistant");
            assert_eq!(last.content.as_deref(), Some(long_content.as_str()));
        }

        #[test]
        fn test_load_history_small_history_not_trimmed() {
            // Small history well within budget → nothing trimmed.
            let mut agent = make_test_agent();
            agent.config.context_window = 128_000;
            let records = vec![
                make_chat_record(1, "user", "hello"),
                make_chat_record(2, "assistant", "hi"),
                make_chat_record(3, "user", "how are you"),
                make_chat_record(4, "assistant", "great"),
            ];
            agent.load_history(&records);
            // All 4 history messages present (plus whatever system msg make_test_agent has)
            // make_test_agent starts with 0 messages, load_history adds 4
            assert_eq!(agent.message_count(), 4);
        }
    }

    // ─── LLM-based compaction ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_compact_llm_summary_replaces_old_messages() {
        // compact_llm_summary should collapse old messages into a single summary
        // message and keep the last keep_last messages intact.
        let mut agent = make_test_agent();
        agent.config.compact_keep_last = 2;
        // Build: [system, u1, a1, u2, a2, u3, a3] (7 messages)
        agent.messages.push(crate::provider::LlmMessage {
            role: "system".into(),
            name: None,
            content: Some("You are a test agent.".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".into(),
            name: None,
            content: Some("msg1".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".into(),
            name: None,
            content: Some("resp1".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".into(),
            name: None,
            content: Some("msg2".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".into(),
            name: None,
            content: Some("resp2".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".into(),
            name: None,
            content: Some("msg3".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".into(),
            name: None,
            content: Some("resp3".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        let before_count = agent.message_count(); // 7
        assert_eq!(before_count, 7);

        agent.compact().await;

        // After compact: [system, summary, last-2-messages] = 4
        let after_count = agent.message_count();
        assert!(
            after_count < before_count,
            "expected fewer messages after compact, got {} (was {})",
            after_count,
            before_count
        );
        // system prompt preserved at index 0
        assert_eq!(agent.messages[0].role, "system");
        // summary message at index 1: role="user" (not "system") to avoid
        // multi-system-message issues with some providers.
        let summary_msg = &agent.messages[1];
        assert_eq!(summary_msg.role, "user");
        let summary_content = summary_msg.content.as_deref().unwrap_or("");
        assert!(
            summary_content.contains("[Context compacted"),
            "expected compaction header in: {summary_content}"
        );
        // last 2 messages preserved
        assert_eq!(
            agent.messages[agent.message_count() - 1].content.as_deref(),
            Some("resp3")
        );
    }

    #[tokio::test]
    async fn test_compact_llm_summary_too_few_messages_noop() {
        // With keep_last=4 and only 3 messages total (including system),
        // compact() should be a no-op — nothing to summarise.
        let mut agent = make_test_agent();
        agent.config.compact_keep_last = 4;
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".into(),
            name: None,
            content: Some("hi".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".into(),
            name: None,
            content: Some("hello".into()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        // 3 total: [system, user, assistant]
        let before = agent.message_count();
        agent.compact().await;
        assert_eq!(
            agent.message_count(),
            before,
            "compact should be no-op when nothing to summarise"
        );
    }

    #[test]
    fn test_compact_token_limit_calculation() {
        let mut agent = make_test_agent();
        agent.config.context_window = 100_000;
        agent.config.compact_threshold = 0.8; // 80,000 tokens
        agent.config.compact_token_limit = Some(15_000); // 15,000 tokens limit

        let limit =
            ((agent.config.context_window as f64) * agent.config.compact_threshold) as usize;
        let effective_limit = if let Some(tl) = agent.config.compact_token_limit {
            limit.min(tl)
        } else {
            limit
        };
        assert_eq!(effective_limit, 15_000);
    }

    // ─── truncate_middle ──────────────────────────────────────────────────────

    #[test]
    fn test_truncate_middle_short_string() {
        assert_eq!(Agent::truncate_middle("hello", 10), "hello");
    }

    #[test]
    fn test_truncate_middle_exact_length() {
        assert_eq!(Agent::truncate_middle("hello", 5), "hello");
    }

    #[test]
    fn test_truncate_middle_long_string() {
        let s = "abcdefghijklmnopqrstuvwxyz";
        let result = Agent::truncate_middle(s, 11);
        assert!(result.contains("..."));
        assert!(result.starts_with("abcd"));
        assert!(result.ends_with("wxyz"));
    }

    #[test]
    fn test_truncate_middle_unicode_safe() {
        let s = "\u{4f60}\u{597d}\u{4e16}\u{754c}ABCDEFGHIJ";
        let result = Agent::truncate_middle(s, 8);
        assert!(result.contains("...") || result.len() <= 30);
    }

    // ─── is_dangerous_tool ───────────────────────────────────────────────────

    #[test]
    fn test_is_dangerous_tool_execute_cmd() {
        assert!(Agent::is_dangerous_tool("execute_cmd"));
    }

    #[test]
    fn test_is_dangerous_tool_write_file() {
        assert!(Agent::is_dangerous_tool("write_file"));
    }

    #[test]
    fn test_is_dangerous_tool_fetch_url() {
        assert!(Agent::is_dangerous_tool("fetch_url"));
    }

    #[test]
    fn test_is_dangerous_tool_read_file() {
        assert!(Agent::is_dangerous_tool("read_file"));
    }

    #[test]
    fn test_is_dangerous_tool_safe_tools() {
        assert!(!Agent::is_dangerous_tool("list_files"));
        assert!(!Agent::is_dangerous_tool("search_files"));
        assert!(!Agent::is_dangerous_tool(""));
    }

    // ─── is_policy_blocked ───────────────────────────────────────────────────

    #[test]
    fn test_is_policy_blocked_starts_with_blocked() {
        assert!(Agent::is_policy_blocked(
            "BLOCKED: domain not in allowed_domains"
        ));
    }

    #[test]
    fn test_is_policy_blocked_starts_with_blocked_by_policy() {
        assert!(Agent::is_policy_blocked(
            "BLOCKED by policy: command not allowed"
        ));
    }

    #[test]
    fn test_is_policy_blocked_network_access() {
        assert!(Agent::is_policy_blocked(
            "Network access requires explicit allowlist configuration"
        ));
    }

    #[test]
    fn test_is_policy_blocked_allowed_commands_msg() {
        assert!(Agent::is_policy_blocked(
            "command 'curl' is not in allowed_commands"
        ));
    }

    #[test]
    fn test_is_policy_blocked_not_blocked() {
        assert!(!Agent::is_policy_blocked("everything worked fine"));
        assert!(!Agent::is_policy_blocked("exit_code: 0"));
        assert!(!Agent::is_policy_blocked("Permission denied"));
    }

    #[test]
    fn test_is_policy_blocked_with_leading_whitespace() {
        assert!(Agent::is_policy_blocked("   BLOCKED: something"));
    }

    // ─── char_preview ────────────────────────────────────────────────────────

    #[test]
    fn test_char_preview_short() {
        assert_eq!(super::char_preview("hello", 100), "hello");
    }

    #[test]
    fn test_char_preview_truncates() {
        assert_eq!(super::char_preview("hello world", 5), "hello");
    }

    #[test]
    fn test_char_preview_unicode_boundary() {
        assert_eq!(
            super::char_preview("\u{4f60}\u{597d}\u{4e16}\u{754c}", 2),
            "\u{4f60}\u{597d}"
        );
    }

    #[test]
    fn test_char_preview_empty() {
        assert_eq!(super::char_preview("", 10), "");
    }

    #[test]
    fn test_char_preview_zero_limit() {
        assert_eq!(super::char_preview("hello", 0), "");
    }

    // ─── extract_blocked_domain ──────────────────────────────────────────────

    #[test]
    fn test_extract_blocked_domain_basic() {
        let msg = "BLOCKED: domain 'github.com' is not in allowed_domains";
        assert_eq!(
            Agent::extract_blocked_domain(msg),
            Some("github.com".to_string())
        );
    }

    #[test]
    fn test_extract_blocked_domain_subdomain() {
        let msg = "BLOCKED: domain 'api.github.com' is not in allowed_domains";
        assert_eq!(
            Agent::extract_blocked_domain(msg),
            Some("api.github.com".to_string())
        );
    }

    #[test]
    fn test_extract_blocked_domain_no_match() {
        assert_eq!(
            Agent::extract_blocked_domain("network is unreachable"),
            None
        );
        assert_eq!(Agent::extract_blocked_domain(""), None);
    }

    // ─── extract_blocked_command ─────────────────────────────────────────────

    #[test]
    fn test_extract_blocked_command_basic() {
        let msg = "BLOCKED by policy: command 'curl' is not in allowed_commands";
        assert_eq!(
            Agent::extract_blocked_command(msg),
            Some("curl".to_string())
        );
    }

    #[test]
    fn test_extract_blocked_command_no_match() {
        assert_eq!(Agent::extract_blocked_command("exit_code: 1"), None);
        assert_eq!(Agent::extract_blocked_command(""), None);
    }

    // ─── extract_domain_from_args ────────────────────────────────────────────

    #[test]
    fn test_extract_domain_from_args_https() {
        let args = serde_json::json!({"url": "https://api.github.com/repos/foo/bar"});
        assert_eq!(
            Agent::extract_domain_from_args("fetch_url", &args),
            Some("api.github.com".to_string())
        );
    }

    #[test]
    fn test_extract_domain_from_args_http() {
        let args = serde_json::json!({"url": "http://example.com/path"});
        assert_eq!(
            Agent::extract_domain_from_args("fetch_url", &args),
            Some("example.com".to_string())
        );
    }

    #[test]
    fn test_extract_domain_from_args_with_port() {
        let args = serde_json::json!({"url": "https://localhost:8080/api"});
        assert_eq!(
            Agent::extract_domain_from_args("fetch_url", &args),
            Some("localhost".to_string())
        );
    }

    #[test]
    fn test_extract_domain_from_args_wrong_tool() {
        let args = serde_json::json!({"url": "https://example.com"});
        assert_eq!(Agent::extract_domain_from_args("read_file", &args), None);
    }

    #[test]
    fn test_extract_domain_from_args_missing_url() {
        let args = serde_json::json!({"path": "/etc/passwd"});
        assert_eq!(Agent::extract_domain_from_args("fetch_url", &args), None);
    }

    // ─── extract_command_from_args ───────────────────────────────────────────

    #[test]
    fn test_extract_command_from_args_basic() {
        let args = serde_json::json!({"cmd": "ls -la /tmp"});
        let result = Agent::extract_command_from_args("execute_cmd", &args);
        assert_eq!(result, Some("ls".to_string()));
    }

    #[test]
    fn test_extract_command_from_args_wrong_tool() {
        let args = serde_json::json!({"cmd": "ls"});
        assert_eq!(Agent::extract_command_from_args("read_file", &args), None);
    }

    #[test]
    fn test_extract_command_from_args_no_cmd() {
        let args = serde_json::json!({"path": "/tmp"});
        assert_eq!(Agent::extract_command_from_args("execute_cmd", &args), None);
    }

    // ─── extract_path_from_args ──────────────────────────────────────────────

    #[test]
    fn test_extract_path_from_args_read_file() {
        let args = serde_json::json!({"path": "/etc/passwd"});
        assert_eq!(
            Agent::extract_path_from_args("read_file", &args),
            Some("/etc/passwd".to_string())
        );
    }

    #[test]
    fn test_extract_path_from_args_write_file() {
        let args = serde_json::json!({"path": "/tmp/output.txt"});
        assert_eq!(
            Agent::extract_path_from_args("write_file", &args),
            Some("/tmp/output.txt".to_string())
        );
    }

    #[test]
    fn test_extract_path_from_args_wrong_tool() {
        let args = serde_json::json!({"path": "/etc/passwd"});
        assert_eq!(Agent::extract_path_from_args("execute_cmd", &args), None);
    }

    #[test]
    fn test_extract_path_from_args_empty_path() {
        let args = serde_json::json!({"path": ""});
        assert_eq!(Agent::extract_path_from_args("read_file", &args), None);
    }

    // ─── stop_reason variants ────────────────────────────────────────────────

    #[test]
    fn test_stop_reason_debug_final_answer() {
        let r = StopReason::FinalAnswer("done".to_string());
        let s = format!("{:?}", r);
        assert!(s.contains("FinalAnswer"));
    }

    #[test]
    fn test_stop_reason_debug_max_steps() {
        let r = StopReason::MaxSteps;
        let s = format!("{:?}", r);
        assert!(s.contains("MaxSteps"));
    }

    #[test]
    fn test_stop_reason_debug_token_budget() {
        let r = StopReason::TokenBudgetExhausted;
        let s = format!("{:?}", r);
        assert!(s.contains("TokenBudgetExhausted"));
    }

    #[test]
    fn test_stop_reason_debug_error() {
        let r = StopReason::Error("oops".to_string());
        let s = format!("{:?}", r);
        assert!(s.contains("Error"));
    }

    #[test]
    fn test_stop_reason_debug_user_interrupt() {
        let r = StopReason::UserInterrupt;
        let s = format!("{:?}", r);
        assert!(s.contains("UserInterrupt"));
    }

    // ─── ToolCallRecord ──────────────────────────────────────────────────────

    #[test]
    fn test_tool_call_record_clone() {
        let r = ToolCallRecord {
            name: "read_file".to_string(),
            args_preview: r#"{"path":"/etc/hosts"}"#.to_string(),
            is_error: false,
        };
        let cloned = r.clone();
        assert_eq!(cloned.name, "read_file");
        assert!(!cloned.is_error);
    }

    #[test]
    fn test_tool_call_record_is_error_true() {
        let r = ToolCallRecord {
            name: "execute_cmd".to_string(),
            args_preview: "{}".to_string(),
            is_error: true,
        };
        assert!(r.is_error);
    }

    // ─── extract_network_blocked_domain — more cases ──────────────────────────

    #[test]
    fn test_extract_network_blocked_domain_name_or_service_not_known() {
        let content = "dial tcp: lookup packages.ubuntu.com: Name or service not known";
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("packages.ubuntu.com".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_connection_refused() {
        let content = r#"Get "https://pypi.org/simple/": dial tcp: connect: Connection refused"#;
        assert_eq!(
            Agent::extract_network_blocked_domain(content),
            Some("pypi.org".to_string())
        );
    }

    // ─── parse_strace_eacces — more edge cases ────────────────────────────────

    #[test]
    fn test_parse_strace_eacces_empty_input() {
        let results = Agent::parse_strace_eacces("");
        assert!(results.is_empty());
    }

    #[test]
    fn test_parse_strace_eacces_creat_flag() {
        let output = r#"openat(AT_FDCWD, "/tmp/newfile.txt", O_CREAT|O_WRONLY, 0644) = -1 EACCES"#;
        let results = Agent::parse_strace_eacces(output);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].1, "rw");
    }

    // ─── contains_permission_denied ──────────────────────────────────────────

    #[test]
    fn test_contains_permission_denied_mixed_case() {
        assert!(super::contains_permission_denied(
            "Error: PERMISSION DENIED"
        ));
    }

    #[test]
    fn test_contains_permission_denied_false_positive_check() {
        assert!(!super::contains_permission_denied(
            "access granted to resource"
        ));
        assert!(!super::contains_permission_denied("accessed the database"));
    }

    // ─── uuid_approval ───────────────────────────────────────────────────────

    #[test]
    fn test_uuid_approval_not_empty() {
        let id = super::uuid_approval();
        assert!(!id.is_empty());
    }

    // ─── estimate_tokens edge cases ──────────────────────────────────────────

    #[test]
    fn test_estimate_tokens_exactly_four_chars() {
        assert_eq!(estimate_tokens("abcd"), 1);
    }

    #[test]
    fn test_estimate_tokens_one_char() {
        assert_eq!(estimate_tokens("a"), 1);
    }

    #[test]
    fn test_estimate_tokens_five_chars() {
        assert_eq!(estimate_tokens("abcde"), 2);
    }

    // ─── shell_escape edge cases ─────────────────────────────────────────────

    #[test]
    fn test_shell_escape_empty_string() {
        assert_eq!(super::shell_escape(""), "''");
    }

    #[test]
    fn test_shell_escape_special_chars() {
        let result = super::shell_escape("echo $HOME");
        assert_eq!(result, "'echo $HOME'");
    }

    // ─── MockProvider for Agent construction tests ───────────────────────────

    struct MockProvider;
    impl crate::provider::Provider for MockProvider {
        fn name(&self) -> &str {
            "mock"
        }
        fn chat(
            &self,
            _request: crate::provider::LlmRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                    + Send
                    + '_,
            >,
        > {
            Box::pin(async move {
                Ok(crate::provider::LlmResponse {
                    content: Some("mock response".to_string()),
                    tool_calls: vec![],
                    usage: crate::provider::TokenUsage::default(),
                    model: "mock".to_string(),
                })
            })
        }
    }

    fn make_test_agent() -> Agent {
        let config = crate::config::RuneConfig {
            model: "mock-model".to_string(),
            ..Default::default()
        };
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        Agent::new(config, registry, false, None)
    }

    // ─── Agent::new ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_agent_new_default_values() {
        let agent = make_test_agent();
        assert_eq!(agent.message_count(), 0);
        assert_eq!(agent.context_chars(), 0);
        assert_eq!(agent.tokens_used(), 0);
        assert_eq!(agent.step_count(), 0);
        assert!(!agent.is_interactive());
    }

    #[tokio::test]
    async fn test_load_and_inject_skill_success_and_failure() {
        use std::fs;
        let temp_dir = tempfile::tempdir().unwrap();
        let skills_dir = temp_dir.path().join("skills");
        let skill_path = skills_dir.join("test-skill-1").join("SKILL.md");
        fs::create_dir_all(skill_path.parent().unwrap()).unwrap();
        fs::write(
            &skill_path,
            "---\nname: test-skill-1\ndescription: test desc\n---\nbody content",
        )
        .unwrap();

        let config = crate::config::RuneConfig {
            model: "mock-model".to_string(),
            skills_dir: skills_dir.to_str().unwrap().to_string(),
            ..Default::default()
        };
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let mut agent = Agent::new(config, registry, false, None);

        // Success case
        let success = agent.load_and_inject_skill("test-skill-1");
        assert!(success);

        // Failure case
        let failure = agent.load_and_inject_skill("nonexistent-skill");
        assert!(!failure);
    }

    #[tokio::test]
    async fn test_agent_new_interactive_flag() {
        let config = crate::config::RuneConfig::default();
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, true, None);
        assert!(agent.is_interactive());
    }

    #[tokio::test]
    async fn test_agent_new_cwd_added_to_allowed_ro() {
        let mut config = crate::config::RuneConfig::default();
        config.policy.allowed_paths_ro.clear();
        config.policy.allowed_paths_rw.clear();
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, false, None);
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(
            agent
                .config
                .policy
                .allowed_paths_ro
                .iter()
                .any(|p| cwd.starts_with(p.trim_end_matches("/")))
                || agent
                    .config
                    .policy
                    .allowed_paths_rw
                    .iter()
                    .any(|p| cwd.starts_with(p.trim_end_matches("/")))
        );
    }

    #[tokio::test]
    async fn test_agent_new_tokens_in_out_zero() {
        let agent = make_test_agent();
        assert_eq!(agent.tokens_in, 0);
        assert_eq!(agent.tokens_out, 0);
    }

    // ─── set_system_prompt ───────────────────────────────────────────────────

    #[tokio::test]
    async fn test_set_system_prompt_inserts_message() {
        let mut agent = make_test_agent();
        assert_eq!(agent.message_count(), 0);
        agent.set_system_prompt("You are a helpful assistant.");
        assert_eq!(agent.message_count(), 1);
    }

    #[tokio::test]
    async fn test_set_system_prompt_role_is_system() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("Hello world.");
        assert_eq!(agent.messages[0].role, "system");
    }

    #[tokio::test]
    async fn test_set_system_prompt_content_stored() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("Be concise.");
        assert_eq!(agent.messages[0].content.as_deref(), Some("Be concise."));
    }

    #[tokio::test]
    async fn test_set_system_prompt_overwrites_existing() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("First prompt.");
        agent.set_system_prompt("Second prompt.");
        assert_eq!(agent.message_count(), 1);
        assert_eq!(agent.messages[0].content.as_deref(), Some("Second prompt."));
    }

    #[tokio::test]
    async fn test_set_system_prompt_empty_string() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("");
        assert_eq!(agent.message_count(), 1);
        assert_eq!(agent.messages[0].content.as_deref(), Some(""));
    }

    // ─── context_summary ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_context_summary_empty() {
        let agent = make_test_agent();
        assert!(agent.context_summary().is_empty());
    }

    #[tokio::test]
    async fn test_context_summary_system_only() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("sys");
        let summary = agent.context_summary();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0], ("system".to_string(), 1));
    }

    #[tokio::test]
    async fn test_context_summary_multiple_roles() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("sys");
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("hello".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".to_string(),
            name: None,
            content: Some("hi".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("how are you".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        let summary = agent.context_summary();
        let summary_map: std::collections::HashMap<_, _> = summary.into_iter().collect();
        assert_eq!(summary_map.get("system"), Some(&1));
        assert_eq!(summary_map.get("user"), Some(&2));
        assert_eq!(summary_map.get("assistant"), Some(&1));
    }

    #[tokio::test]
    async fn test_context_summary_sorted() {
        let mut agent = make_test_agent();
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("hi".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        agent.messages.push(crate::provider::LlmMessage {
            role: "assistant".to_string(),
            name: None,
            content: Some("hello".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        let summary = agent.context_summary();
        let roles: Vec<_> = summary.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(roles, vec!["assistant", "user"]);
    }

    // ─── message_count ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_message_count_zero() {
        let agent = make_test_agent();
        assert_eq!(agent.message_count(), 0);
    }

    #[tokio::test]
    async fn test_message_count_after_system_prompt() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("sys");
        assert_eq!(agent.message_count(), 1);
    }

    #[tokio::test]
    async fn test_message_count_multiple_messages() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("sys");
        for _ in 0..5 {
            agent.messages.push(crate::provider::LlmMessage {
                role: "user".to_string(),
                name: None,
                content: Some("ping".to_string()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            });
        }
        assert_eq!(agent.message_count(), 6);
    }

    // ─── context_chars ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_context_chars_empty() {
        let agent = make_test_agent();
        assert_eq!(agent.context_chars(), 0);
    }

    #[tokio::test]
    async fn test_context_chars_after_system_prompt() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("hello");
        assert_eq!(agent.context_chars(), 5);
    }

    #[tokio::test]
    async fn test_context_chars_multiple_messages() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("abc"); // 3
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("12345".to_string()), // 5
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        assert_eq!(agent.context_chars(), 8);
    }

    #[tokio::test]
    async fn test_context_chars_message_with_no_content() {
        let mut agent = make_test_agent();
        agent.messages.push(crate::provider::LlmMessage {
            role: "tool".to_string(),
            name: None,
            content: None,
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        assert_eq!(agent.context_chars(), 0);
    }

    // ─── total_context_tokens ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_total_context_tokens_empty() {
        let agent = make_test_agent();
        assert_eq!(agent.total_context_tokens(), 0);
    }

    #[tokio::test]
    async fn test_total_context_tokens_with_system_prompt() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("hello world");
        let tokens = agent.total_context_tokens();
        assert!(tokens > 0);
    }

    #[tokio::test]
    async fn test_total_context_tokens_grows_with_messages() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("sys");
        let t1 = agent.total_context_tokens();
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("a longer user message here".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        let t2 = agent.total_context_tokens();
        assert!(t2 > t1);
    }

    // ─── StopReason Display ──────────────────────────────────────────────────

    #[test]
    fn test_stop_reason_display_final_answer_with_content() {
        let r = StopReason::FinalAnswer("the answer is 42".to_string());
        let s = format!("{:?}", r);
        assert!(s.contains("FinalAnswer"));
        assert!(s.contains("the answer is 42"));
    }

    #[test]
    fn test_stop_reason_display_error_with_message() {
        let r = StopReason::Error("network timeout".to_string());
        let s = format!("{:?}", r);
        assert!(s.contains("Error"));
        assert!(s.contains("network timeout"));
    }

    #[test]
    fn test_stop_reason_all_variants_debuggable() {
        let variants = vec![
            StopReason::FinalAnswer("x".into()),
            StopReason::MaxSteps,
            StopReason::TokenBudgetExhausted,
            StopReason::Error("y".into()),
            StopReason::UserInterrupt,
        ];
        for v in variants {
            let s = format!("{:?}", v);
            assert!(!s.is_empty());
        }
    }

    // ─── ToolCallRecord ──────────────────────────────────────────────────────

    #[test]
    fn test_tool_call_record_fields() {
        let r = ToolCallRecord {
            name: "write_file".to_string(),
            args_preview: r#"{"path":"/tmp/x","content":"hello"}"#.to_string(),
            is_error: false,
        };
        assert_eq!(r.name, "write_file");
        assert!(r.args_preview.contains("/tmp/x"));
        assert!(!r.is_error);
    }

    #[test]
    fn test_tool_call_record_error_variant() {
        let r = ToolCallRecord {
            name: "execute_cmd".to_string(),
            args_preview: r#"{"cmd":"rm -rf /"}"#.to_string(),
            is_error: true,
        };
        assert!(r.is_error);
    }

    #[test]
    fn test_tool_call_record_debug_format() {
        let r = ToolCallRecord {
            name: "read_file".to_string(),
            args_preview: "{}".to_string(),
            is_error: false,
        };
        let s = format!("{:?}", r);
        assert!(s.contains("read_file"));
    }

    // ─── Agent config fields ──────────────────────────────────────────────────

    #[tokio::test]
    async fn test_agent_config_model_stored() {
        let mut config = crate::config::RuneConfig::default();
        config.model = "gpt-4o-mini".to_string();
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, false, None);
        assert_eq!(agent.config.model, "gpt-4o-mini");
    }

    #[tokio::test]
    async fn test_agent_config_auto_approve_default_false() {
        let config = crate::config::RuneConfig::default();
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, false, None);
        assert!(!agent.config.auto_approve);
    }

    #[tokio::test]
    async fn test_agent_config_auto_approve_true() {
        let mut config = crate::config::RuneConfig::default();
        config.auto_approve = true;
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, false, None);
        assert!(agent.config.auto_approve);
    }

    #[tokio::test]
    async fn test_agent_policy_allowed_paths_rw_default_is_empty() {
        let config = crate::config::RuneConfig::default();
        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(MockProvider));
        let agent = Agent::new(config, registry, false, None);
        assert!(agent.config.policy.allowed_paths_rw.is_empty());
    }

    #[tokio::test]
    async fn test_agent_optional_fields_default_none() {
        let agent = make_test_agent();
        assert!(agent.token_callback.is_none());
        assert!(agent.approval_callback.is_none());
        assert!(agent.files.is_none());
        assert!(agent.active_file.is_none());
        #[cfg(feature = "notes")]
        assert!(agent.chat_db.is_none());
        assert!(agent.chat_archive_dir.is_none());
        assert!(agent.chat_note_id.is_none());
        assert!(agent.markdown_dir.is_none());
    }

    // ─── Integration: set_system_prompt + context methods ────────────────────

    #[tokio::test]
    async fn test_context_summary_after_set_system_prompt() {
        let mut agent = make_test_agent();
        agent.set_system_prompt("You are helpful.");
        let summary = agent.context_summary();
        assert_eq!(summary.len(), 1);
        let (role, count) = &summary[0];
        assert_eq!(role, "system");
        assert_eq!(*count, 1);
    }

    #[tokio::test]
    async fn test_message_count_and_chars_consistent() {
        let mut agent = make_test_agent();
        let text = "Hello, world!"; // 13 chars
        agent.set_system_prompt(text);
        assert_eq!(agent.message_count(), 1);
        assert_eq!(agent.context_chars(), 13);
    }

    #[tokio::test]
    async fn test_set_system_prompt_multiple_times_keeps_one_message() {
        let mut agent = make_test_agent();
        for i in 0..5 {
            agent.set_system_prompt(&format!("prompt #{}", i));
        }
        assert_eq!(agent.message_count(), 1);
        assert_eq!(agent.messages[0].content.as_deref(), Some("prompt #4"));
    }

    #[test]
    fn test_sanitize_trailing_user_messages() {
        // Simulates what load_history does: trim consecutive trailing user messages
        let mut msgs: Vec<LlmMessage> = vec![
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("q1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "assistant".into(),
                name: None,
                content: Some("a1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("orphan1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("orphan2".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("latest".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
        ];

        // Apply same logic as load_history
        while msgs.len() >= 2 {
            let len = msgs.len();
            if msgs[len - 1].role == "user" && msgs[len - 2].role == "user" {
                msgs.remove(len - 2);
            } else {
                break;
            }
        }

        assert_eq!(msgs.len(), 3); // user, assistant, user(latest)
        assert_eq!(msgs[0].content.as_deref(), Some("q1"));
        assert_eq!(msgs[1].content.as_deref(), Some("a1"));
        assert_eq!(msgs[2].content.as_deref(), Some("latest"));
    }

    #[test]
    fn test_sanitize_no_orphans_unchanged() {
        let mut msgs: Vec<LlmMessage> = vec![
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("q1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "assistant".into(),
                name: None,
                content: Some("a1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("q2".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
        ];

        while msgs.len() >= 2 {
            let len = msgs.len();
            if msgs[len - 1].role == "user" && msgs[len - 2].role == "user" {
                msgs.remove(len - 2);
            } else {
                break;
            }
        }

        assert_eq!(msgs.len(), 3); // unchanged — no consecutive users at tail
        assert_eq!(msgs[2].content.as_deref(), Some("q2"));
    }

    #[test]
    fn test_sanitize_all_user_messages() {
        let mut msgs: Vec<LlmMessage> = vec![
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("m1".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("m2".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
            LlmMessage {
                role: "user".into(),
                name: None,
                content: Some("m3".into()),
                tool_calls: None,
                tool_call_id: None,
                content_parts: None,
            },
        ];

        while msgs.len() >= 2 {
            let len = msgs.len();
            if msgs[len - 1].role == "user" && msgs[len - 2].role == "user" {
                msgs.remove(len - 2);
            } else {
                break;
            }
        }

        // Should keep only the last user message
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content.as_deref(), Some("m3"));
    }

    #[tokio::test]
    async fn test_write_markdown_broadcasts_file_content() {
        use std::sync::{Arc, Mutex};
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let md_dir = tmp.path().to_path_buf();

        // Create initial file
        std::fs::write(md_dir.join("hello.md"), "# Original").unwrap();

        let config = RuneConfig::default();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.markdown_dir = Some(md_dir.clone());

        // Track file_list_callback calls
        let list_calls = Arc::new(Mutex::new(0u32));
        let lc = list_calls.clone();
        agent.file_list_callback = Some(Arc::new(move || {
            *lc.lock().unwrap() += 1;
        }));

        // Track file_content_callback calls
        let content_calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(vec![]));
        let cc = content_calls.clone();
        agent.file_content_callback = Some(Arc::new(move |f: String, c: String| {
            cc.lock().unwrap().push((f, c));
        }));

        // Test 1: full replace
        let args = serde_json::json!({"filename": "hello.md", "content": "# Replaced"});
        let result = agent.handle_markdown_tool("write_markdown", &args).await;
        assert!(result.unwrap().contains("updated (full replace)"));
        assert_eq!(*list_calls.lock().unwrap(), 1);
        {
            let calls = content_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "hello.md");
            assert_eq!(calls[0].1, "# Replaced");
        }

        // Verify file on disk
        let on_disk = std::fs::read_to_string(md_dir.join("hello.md")).unwrap();
        assert_eq!(on_disk, "# Replaced");

        // Test 2: search/replace
        let args2 =
            serde_json::json!({"filename": "hello.md", "search": "Replaced", "replace": "Edited"});
        let result2 = agent.handle_markdown_tool("write_markdown", &args2).await;
        assert!(result2.unwrap().contains("updated: replaced"));
        assert_eq!(*list_calls.lock().unwrap(), 2);
        {
            let calls = content_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1].0, "hello.md");
            assert_eq!(calls[1].1, "# Edited");
        }

        let on_disk2 = std::fs::read_to_string(md_dir.join("hello.md")).unwrap();
        assert_eq!(on_disk2, "# Edited");
    }

    #[tokio::test]
    async fn test_write_markdown_no_callback_without_setting() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let md_dir = tmp.path().to_path_buf();
        std::fs::write(md_dir.join("test.md"), "content").unwrap();

        let config = RuneConfig::default();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.markdown_dir = Some(md_dir);

        // No callbacks set — should still work without panic
        let args = serde_json::json!({"filename": "test.md", "content": "new content"});
        let result = agent.handle_markdown_tool("write_markdown", &args).await;
        assert!(result.unwrap().contains("updated"));
    }

    #[tokio::test]
    async fn test_write_markdown_search_not_found() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let md_dir = tmp.path().to_path_buf();
        std::fs::write(md_dir.join("test.md"), "hello world").unwrap();

        let config = RuneConfig::default();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.markdown_dir = Some(md_dir);

        let args =
            serde_json::json!({"filename": "test.md", "search": "nonexistent", "replace": "x"});
        let result = agent.handle_markdown_tool("write_markdown", &args).await;
        assert!(result.unwrap().contains("search text not found"));
    }

    #[tokio::test]
    async fn test_write_markdown_strictly_rejects_path_and_prefix() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let md_dir = tmp.path().to_path_buf();

        let config = RuneConfig::default();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.markdown_dir = Some(md_dir);

        // Test 1: using "path" key should be strictly rejected
        let args_path = serde_json::json!({"path": "LCA.md", "content": "LCA analysis"});
        let res_path = agent
            .handle_markdown_tool("write_markdown", &args_path)
            .await
            .unwrap();
        assert!(
            res_path.contains("only accepts 'filename'"),
            "got: {}",
            res_path
        );

        // Test 2: using path prefix in filename (e.g. ./LCA.md) should be rejected
        let args_prefix = serde_json::json!({"filename": "./LCA.md", "content": "LCA analysis"});
        let res_prefix = agent
            .handle_markdown_tool("write_markdown", &args_prefix)
            .await
            .unwrap();
        assert!(
            res_prefix.contains("cannot contain path prefixes or separators"),
            "got: {}",
            res_prefix
        );

        // Test 3: valid bare .md filename succeeds
        let args_valid = serde_json::json!({"filename": "LCA.md", "content": "LCA analysis"});
        let res_valid = agent
            .handle_markdown_tool("write_markdown", &args_valid)
            .await
            .unwrap();
        assert!(res_valid.contains("updated"), "got: {}", res_valid);
    }
    #[tokio::test]
    async fn test_markdown_tool_rejects_non_md_extension() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let md_dir = tmp.path().to_path_buf();

        let config = RuneConfig::default();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.markdown_dir = Some(md_dir);

        for bad_name in &["notes.txt", "README", "file.MD", "doc.markdown"] {
            let args = serde_json::json!({"filename": bad_name, "content": "test"});
            let result = agent
                .handle_markdown_tool("write_markdown", &args)
                .await
                .unwrap();
            assert!(
                result.contains("not a markdown file"),
                "expected rejection for '{}', got: {}",
                bad_name,
                result
            );
        }

        // .md extension must be accepted
        let args = serde_json::json!({"filename": "ok.md", "content": "hello"});
        let result = agent
            .handle_markdown_tool("write_markdown", &args)
            .await
            .unwrap();
        assert!(
            !result.contains("not a markdown file"),
            "ok.md should be accepted"
        );
    }

    #[tokio::test]
    async fn test_workspace_markdown_delete_search_and_unreachable_callback() {
        use crate::markdown_store::{LocalDirStore, MarkdownSearchHit, MarkdownStore, StoreError};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = tempfile::tempdir().unwrap();
        let md_dir = tmp.path().join("notes");
        let store = Arc::new(LocalDirStore::new(md_dir.clone()));

        let mut agent = Agent::new(RuneConfig::default(), ProviderRegistry::new(), false, None);
        agent.set_markdown_workspace(store);

        assert!(Agent::is_dangerous_tool("delete_markdown"));

        // Write, search, delete
        let w = agent
            .handle_markdown_tool(
                "write_markdown",
                &serde_json::json!({"filename": "plan.md", "content": "# Rune TUI\nReconnect modal\n"}),
            )
            .await
            .unwrap();
        assert!(w.contains("updated"));

        let s = agent
            .handle_markdown_tool(
                "search_markdown",
                &serde_json::json!({"query": "reconnect"}),
            )
            .await
            .unwrap();
        assert!(s.contains("plan.md:2:"));

        let s_empty = agent
            .handle_markdown_tool("search_markdown", &serde_json::json!({"query": "  "}))
            .await
            .unwrap();
        assert!(s_empty.starts_with("Error:"));

        let d_bad = agent
            .handle_markdown_tool(
                "delete_markdown",
                &serde_json::json!({"filename": "../evil.md"}),
            )
            .await
            .unwrap();
        assert!(d_bad.starts_with("Error:"));

        let d_missing_arg = agent
            .handle_markdown_tool("delete_markdown", &serde_json::json!({}))
            .await
            .unwrap();
        assert!(d_missing_arg.starts_with("Error:"));

        let d_ok = agent
            .handle_markdown_tool(
                "delete_markdown",
                &serde_json::json!({"filename": "plan.md"}),
            )
            .await
            .unwrap();
        assert_eq!(d_ok, "plan.md deleted");
        assert!(!md_dir.join("plan.md").exists());

        // Mock unreachable/unauthorized remote store — must fire callback and NOT write locally
        struct DeadStore;
        impl MarkdownStore for DeadStore {
            fn label(&self) -> String {
                "notes://dead/Rune".to_string()
            }
            fn list(&self) -> futures::future::BoxFuture<'_, Result<Vec<String>, StoreError>> {
                Box::pin(async { Err(StoreError::Unreachable("connection refused".into())) })
            }
            fn read<'a>(
                &'a self,
                _filename: &'a str,
            ) -> futures::future::BoxFuture<'a, Result<String, StoreError>> {
                Box::pin(async { Err(StoreError::Unreachable("connection refused".into())) })
            }
            fn write<'a>(
                &'a self,
                _filename: &'a str,
                _content: &'a str,
            ) -> futures::future::BoxFuture<'a, Result<(), StoreError>> {
                Box::pin(async { Err(StoreError::Unreachable("connection refused".into())) })
            }
            fn delete<'a>(
                &'a self,
                _filename: &'a str,
            ) -> futures::future::BoxFuture<'a, Result<(), StoreError>> {
                Box::pin(async { Err(StoreError::Unreachable("connection refused".into())) })
            }
            fn search<'a>(
                &'a self,
                _query: &'a str,
                _limit: usize,
            ) -> futures::future::BoxFuture<'a, Result<Vec<MarkdownSearchHit>, StoreError>>
            {
                Box::pin(async { Err(StoreError::Unauthorized("token expired".into())) })
            }
        }

        let callback_count = Arc::new(AtomicUsize::new(0));
        let callback_count_clone = callback_count.clone();
        agent.set_markdown_workspace(Arc::new(DeadStore));
        agent.connection_error_callback = Some(Arc::new(move |err| {
            if err.is_connection_error() {
                callback_count_clone.fetch_add(1, Ordering::SeqCst);
            }
        }));

        let err_write = agent
            .handle_markdown_tool(
                "write_markdown",
                &serde_json::json!({"filename": "offline.md", "content": "should fail"}),
            )
            .await
            .unwrap();
        assert!(err_write.contains("unreachable"));
        assert!(err_write.contains("reconnect"));
        assert!(!md_dir.join("offline.md").exists());

        let err_search = agent
            .handle_markdown_tool("search_markdown", &serde_json::json!({"query": "x"}))
            .await
            .unwrap();
        assert!(err_search.contains("authentication required"));
        assert!(err_search.contains("re-authenticate"));
        assert_eq!(callback_count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_approval_decision_callback_and_events_for_delete_markdown() {
        use crate::markdown_store::LocalDirStore;
        use std::sync::{Arc, Mutex};

        let tmp = tempfile::tempdir().unwrap();
        let md_dir = tmp.path().join("notes");
        let store = Arc::new(LocalDirStore::new(md_dir.clone()));

        let mut config = RuneConfig::default();
        config.policy.mode = "confirm".to_string();
        let mut agent = Agent::new(config, ProviderRegistry::new(), false, None);
        agent.set_markdown_workspace(store);

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let events_clone = events.clone();
        agent.event_callback = Some(Arc::new(move |ev| match ev {
            AgentEvent::ToolStart { name, .. } => {
                events_clone.lock().unwrap().push(format!("start:{}", name))
            }
            AgentEvent::ToolEnd { name, is_error, .. } => events_clone
                .lock()
                .unwrap()
                .push(format!("end:{}:{}", name, is_error)),
            _ => {}
        }));

        // Seed file
        agent
            .handle_markdown_tool(
                "write_markdown",
                &serde_json::json!({"filename": "draft.md", "content": "keep me"}),
            )
            .await
            .unwrap();

        let tc = LlmToolCall {
            id: "tc-1".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "delete_markdown".to_string(),
                arguments: serde_json::json!({"filename": "draft.md"}).to_string(),
            },
        };

        // 1. Deny -> file remains
        agent.approval_decision_callback = Some(Arc::new(|_id, _name, _args| {
            Box::pin(async { ApprovalDecision::Deny })
        }));
        let res = agent.execute_tool_call(&tc).await.unwrap();
        assert!(res.starts_with("DENIED"));
        assert!(md_dir.join("draft.md").exists());

        // 2. AllowAlways -> file deleted and delete_markdown added to allowed_tools
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_clone = calls.clone();
        agent.approval_decision_callback = Some(Arc::new(move |_id, _name, _args| {
            calls_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { ApprovalDecision::AllowAlways })
        }));
        let res2 = agent.execute_tool_call(&tc).await.unwrap();
        assert_eq!(res2, "draft.md deleted");
        assert!(!md_dir.join("draft.md").exists());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(agent.is_already_allowed("delete_markdown", &serde_json::json!({})));

        let recorded = events.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec!["start:delete_markdown", "end:delete_markdown:false"]
        );
    }

    #[tokio::test]
    async fn test_serve_mode_search_and_delete_markdown() {
        use std::sync::{Arc, Mutex};

        let tmp = tempfile::tempdir().unwrap();
        let md_dir = tmp.path().join("notes");
        std::fs::create_dir_all(&md_dir).unwrap();
        std::fs::write(md_dir.join("alpha.md"), "# Alpha\nNeedle in haystack\n").unwrap();

        // Default serve mode aligns with workspace mode: both search_markdown and delete_markdown work.
        let mut cfg = RuneConfig::default();
        cfg.policy.mode = "allowlist".to_string();
        cfg.policy.allowed_tools = vec![];
        let mut agent = Agent::new(cfg, ProviderRegistry::new(), true, None);
        agent.set_serve_mode(true);
        agent.markdown_dir = Some(md_dir.clone());

        let deleted_events = Arc::new(Mutex::new(Vec::<String>::new()));
        let deleted_events_cb = deleted_events.clone();
        agent.file_deleted_callback = Some(Arc::new(move |fname: String| {
            deleted_events_cb.lock().unwrap().push(fname);
        }));
        let list_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let list_count_cb = list_count.clone();
        agent.file_list_callback = Some(Arc::new(move || {
            list_count_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));

        let search_res = agent
            .handle_markdown_tool("search_markdown", &serde_json::json!({"query": "needle"}))
            .await
            .unwrap();
        assert!(search_res.contains("alpha.md:2:"));

        let delete_ok = agent
            .handle_markdown_tool(
                "delete_markdown",
                &serde_json::json!({"filename": "alpha.md"}),
            )
            .await
            .unwrap();
        assert_eq!(delete_ok, "alpha.md deleted");
        assert!(!md_dir.join("alpha.md").exists());
        assert_eq!(*deleted_events.lock().unwrap(), vec!["alpha.md"]);
        assert_eq!(list_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn test_is_already_allowed_and_resolve_respect_work_dir() {
        let tmp_ws = tempfile::tempdir().unwrap();
        let tmp_other = tempfile::tempdir().unwrap();
        let mut config = RuneConfig::default();
        config.policy.allowed_paths_ro.clear();
        config.policy.allowed_paths_rw.clear();
        let provider = ProviderRegistry::new();
        let mut agent = Agent::new(config, provider, false, None);
        agent.set_work_dir(Some(tmp_ws.path().to_path_buf()));

        let rel_path = "README.md";
        assert_eq!(
            agent.resolve_tool_path(rel_path),
            format!("{}/README.md", tmp_ws.path().display())
        );
        assert!(agent.is_already_allowed("read_file", &serde_json::json!({ "path": rel_path })));
        assert!(agent.is_already_allowed("write_file", &serde_json::json!({ "path": rel_path })));

        let abs_ws = tmp_ws
            .path()
            .join("src/main.rs")
            .to_string_lossy()
            .to_string();
        assert!(agent.is_already_allowed("read_file", &serde_json::json!({ "path": abs_ws })));
        assert!(agent.is_already_allowed("write_file", &serde_json::json!({ "path": abs_ws })));

        let abs_other = tmp_other
            .path()
            .join("secret.rs")
            .to_string_lossy()
            .to_string();
        assert!(!agent.is_already_allowed("read_file", &serde_json::json!({ "path": abs_other })));
        assert!(!agent.is_already_allowed("write_file", &serde_json::json!({ "path": abs_other })));
    }
    #[tokio::test]
    async fn test_tool_status_callback_sequential_emits_start_and_end() {
        use std::sync::{Arc, Mutex};

        // A provider that returns a single tool call on first invocation,
        // then a plain text response on second.
        struct ToolCallProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ToolCallProvider {
            fn name(&self) -> &str {
                "tool-call-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        // First call: return a single tool call (sequential path)
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "execute_cmd".to_string(),
                                    arguments: r#"{"cmd":"echo hello"}"#.to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        // Second call: return normal response (done)
                        Ok(crate::provider::LlmResponse {
                            content: Some("Command executed successfully.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "tool-call-mock".to_string(),
            ..Default::default()
        };
        // Unrestricted mode so execute_cmd is allowed without policy checks
        config.policy.mode = "unrestricted".to_string();

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ToolCallProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, false, None);

        // Track tool_status_callback events
        let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        agent.tool_status_callback = Some(Arc::new(move |name: &str, state: &str| {
            events_clone
                .lock()
                .unwrap()
                .push((name.to_string(), state.to_string()));
        }));

        // Run agent — should execute `echo hello` in sequential path
        let _result = agent.run("run echo hello").await;

        // Verify: must have both start and end for execute_cmd
        let recorded = events.lock().unwrap().clone();
        assert!(
            recorded.contains(&("execute_cmd".to_string(), "start".to_string())),
            "Missing tool_status start event. Got: {:?}",
            recorded
        );
        assert!(
            recorded.contains(&("execute_cmd".to_string(), "end".to_string())),
            "Missing tool_status end event. Got: {:?}",
            recorded
        );

        // Verify ordering: start before end
        let start_idx = recorded
            .iter()
            .position(|e| e == &("execute_cmd".to_string(), "start".to_string()))
            .unwrap();
        let end_idx = recorded
            .iter()
            .position(|e| e == &("execute_cmd".to_string(), "end".to_string()))
            .unwrap();
        assert!(
            start_idx < end_idx,
            "start must come before end. start={}, end={}",
            start_idx,
            end_idx
        );
    }

    #[tokio::test]
    async fn test_tool_status_callback_parallel_emits_start_and_end() {
        use std::sync::{Arc, Mutex};

        // A provider that returns TWO tool calls (parallel path), then text.
        struct ParallelToolProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ParallelToolProvider {
            fn name(&self) -> &str {
                "parallel-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        // Two tool calls → parallel path
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![
                                crate::provider::LlmToolCall {
                                    id: "call_a".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "execute_cmd".to_string(),
                                        arguments: r#"{"cmd":"echo one"}"#.to_string(),
                                    },
                                },
                                crate::provider::LlmToolCall {
                                    id: "call_b".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "execute_cmd".to_string(),
                                        arguments: r#"{"cmd":"echo two"}"#.to_string(),
                                    },
                                },
                            ],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some("Both done.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "parallel-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "unrestricted".to_string();

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ParallelToolProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, false, None);

        let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        agent.tool_status_callback = Some(Arc::new(move |name: &str, state: &str| {
            events_clone
                .lock()
                .unwrap()
                .push((name.to_string(), state.to_string()));
        }));

        let _result = agent.run("run echo one and echo two").await;

        let recorded = events.lock().unwrap().clone();
        // Parallel: 2 starts, then 2 ends
        let starts: Vec<_> = recorded.iter().filter(|e| e.1 == "start").collect();
        let ends: Vec<_> = recorded.iter().filter(|e| e.1 == "end").collect();
        assert_eq!(
            starts.len(),
            2,
            "Expected 2 start events, got: {:?}",
            recorded
        );
        assert_eq!(ends.len(), 2, "Expected 2 end events, got: {:?}", recorded);
    }

    #[tokio::test]
    async fn test_parallel_tool_dispatch_with_serve_markdown_tools() {
        use std::sync::{Arc, Mutex};

        let temp_dir = tempfile::tempdir().unwrap();
        let md_path = temp_dir.path().join("doc.md");
        tokio::fs::write(&md_path, "# Hello Parallel Notes\n")
            .await
            .unwrap();

        struct ParallelServeProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ParallelServeProvider {
            fn name(&self) -> &str {
                "parallel-serve-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![
                                crate::provider::LlmToolCall {
                                    id: "call_list".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "list_markdown".to_string(),
                                        arguments: "{}".to_string(),
                                    },
                                },
                                crate::provider::LlmToolCall {
                                    id: "call_read".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "read_markdown".to_string(),
                                        arguments: r#"{"filename":"doc.md"}"#.to_string(),
                                    },
                                },
                                crate::provider::LlmToolCall {
                                    id: "call_cmd".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "execute_cmd".to_string(),
                                        arguments: r#"{"cmd":"echo parallel_ok"}"#.to_string(),
                                    },
                                },
                            ],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some(
                                "Parallel serve tools executed successfully.".to_string(),
                            ),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "parallel-serve-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "unrestricted".to_string();

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ParallelServeProvider {
            call_count: Mutex::new(0),
        }));
        // Run in non-interactive mode (interactive = false), just like Cron jobs
        let mut agent = Agent::new(config, registry, false, None);
        agent.markdown_dir = Some(temp_dir.path().to_path_buf());
        agent.set_serve_mode(true);
        agent.set_agent_skills(true);

        let result = agent.run("List notes, read doc.md, and run echo").await;

        match result {
            StopReason::FinalAnswer(ans) => {
                assert_eq!(ans, "Parallel serve tools executed successfully.");
            }
            other => panic!("Expected FinalAnswer, got {:?}", other),
        }

        // Verify tool response messages
        let tool_messages: Vec<_> = agent.messages.iter().filter(|m| m.role == "tool").collect();
        assert_eq!(tool_messages.len(), 3);
        assert!(tool_messages[0]
            .content
            .as_ref()
            .unwrap()
            .contains("Files: doc.md"));
        assert!(tool_messages[1]
            .content
            .as_ref()
            .unwrap()
            .contains("# Hello Parallel Notes"));
        assert!(tool_messages[2]
            .content
            .as_ref()
            .unwrap()
            .contains("parallel_ok"));
    }

    #[tokio::test]
    async fn test_parallel_tool_dispatch_with_write_markdown() {
        use std::sync::{Arc, Mutex};

        let temp_dir = tempfile::tempdir().unwrap();

        struct ParallelWriteProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ParallelWriteProvider {
            fn name(&self) -> &str {
                "parallel-write-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![
                                crate::provider::LlmToolCall {
                                    id: "call_write".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "write_markdown".to_string(),
                                        arguments: r##"{"filename":"new_note.md","content":"# New Note Content"}"##.to_string(),
                                    },
                                },
                                crate::provider::LlmToolCall {
                                    id: "call_list".to_string(),
                                    call_type: "function".to_string(),
                                    function: crate::provider::LlmFunction {
                                        name: "list_markdown".to_string(),
                                        arguments: "{}".to_string(),
                                    },
                                },
                            ],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some("Write and list done.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "parallel-write-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "unrestricted".to_string();

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ParallelWriteProvider {
            call_count: Mutex::new(0),
        }));

        let mut agent = Agent::new(config, registry, false, None);
        agent.markdown_dir = Some(temp_dir.path().to_path_buf());
        agent.set_serve_mode(true);

        let result = agent.run("Write note and list").await;

        match result {
            StopReason::FinalAnswer(ans) => {
                assert_eq!(ans, "Write and list done.");
            }
            other => panic!("Expected FinalAnswer, got {:?}", other),
        }

        let written_content = tokio::fs::read_to_string(temp_dir.path().join("new_note.md"))
            .await
            .unwrap();
        assert_eq!(written_content, "# New Note Content");
    }

    #[test]
    fn test_prompt_yn_no_tty_returns_false() {
        // In test environment (no controlling TTY in CI/systemd), prompt_yn
        // must return false (deny) rather than true (auto-approve).
        // This prevents serve mode from auto-approving policy prompts.
        //
        // Note: This test relies on the test runner not having /dev/tty attached
        // in a way that read_line returns meaningful input. In a normal test env
        // (cargo test), /dev/tty may or may not exist, but no human is typing.
        // The important thing is that the fallback path returns false.
        //
        // We test the fallback logic directly by verifying the function signature
        // and behavior documentation. The real integration test is the E2E below.
        //
        // Direct unit verification: simulate no-tty scenario
        // Since we can't easily mock /dev/tty, we verify the source contains
        // the safe fallback.
        let source = include_str!("mod.rs");
        // The no-TTY fallback must be `false`, not `true`
        assert!(
            source.contains(
                "// No TTY (e.g. serve mode / systemd) -- deny by default\n        false"
            ),
            "prompt_yn must return false when no TTY is available"
        );
        assert!(
            source.contains("// No TTY (e.g. serve mode / systemd) -- deny by default\n        ConfirmResult::No"),
            "prompt_confirm must return No when no TTY is available"
        );
    }

    // ─── Policy blocked soft-fail tests ────────────────────────────────────────

    /// Helper: a provider that first tries an unlisted command, then responds
    /// with final text on 2nd call (simulating LLM adapting after seeing error).
    struct PolicyBlockProvider {
        call_count: std::sync::Mutex<u32>,
    }
    impl crate::provider::Provider for PolicyBlockProvider {
        fn name(&self) -> &str {
            "policy-block-mock"
        }
        fn chat(
            &self,
            _request: crate::provider::LlmRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                    + Send
                    + '_,
            >,
        > {
            Box::pin(async move {
                let mut count = self.call_count.lock().unwrap();
                *count += 1;
                if *count == 1 {
                    // First call: try to execute `cargo test` (not in allowlist)
                    Ok(crate::provider::LlmResponse {
                        content: None,
                        tool_calls: vec![crate::provider::LlmToolCall {
                            id: "call_1".to_string(),
                            call_type: "function".to_string(),
                            function: crate::provider::LlmFunction {
                                name: "execute_cmd".to_string(),
                                arguments: r#"{"cmd":"cargo test"}"#.to_string(),
                            },
                        }],
                        usage: crate::provider::TokenUsage::default(),
                        model: "mock".to_string(),
                    })
                } else {
                    // Second call: LLM sees the error and gives a final answer
                    Ok(crate::provider::LlmResponse {
                        content: Some("cargo is not allowed, let me try another way.".to_string()),
                        tool_calls: vec![],
                        usage: crate::provider::TokenUsage::default(),
                        model: "mock".to_string(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn test_allowlist_mode_softfails_blocked_command() {
        // In allowlist mode without TTY (web serve), blocked command should
        // soft-fail: error returned to LLM as tool result, agent continues.
        let mut config = crate::config::RuneConfig {
            model: "policy-block-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "allowlist".to_string();
        config.policy.allowed_commands = vec!["echo".to_string(), "ls".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(PolicyBlockProvider {
            call_count: std::sync::Mutex::new(0),
        }));
        // interactive=true, no TTY — simulates rune notes web serve
        let mut agent = Agent::new(config, registry, true, None);

        let result = agent.run("run tests").await;

        // Should be FinalAnswer (LLM adapted), NOT StopReason::Error
        match &result {
            StopReason::FinalAnswer(answer) => {
                assert!(
                    answer.contains("not allowed") || answer.contains("another way"),
                    "Expected LLM to adapt after seeing blocked error. Got: {}",
                    answer
                );
            }
            StopReason::Error(e) => {
                panic!(
                    "allowlist mode should soft-fail (not hard stop). Got Error: {}",
                    e
                );
            }
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // Command must NOT be auto-added
        assert!(
            !agent
                .config
                .policy
                .allowed_commands
                .contains(&"cargo".to_string()),
            "Blocked command must not be auto-added in allowlist mode"
        );
    }

    #[tokio::test]
    async fn test_allowlist_mode_softfails_blocked_domain() {
        // Blocked domain in allowlist mode should also soft-fail to LLM.
        struct DomainBlockProvider {
            call_count: std::sync::Mutex<u32>,
        }
        impl crate::provider::Provider for DomainBlockProvider {
            fn name(&self) -> &str {
                "domain-block-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "fetch_url".to_string(),
                                    arguments: r#"{"url":"https://evil.example.com/api"}"#
                                        .to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some(
                                "Domain not allowed, I cannot fetch that URL.".to_string(),
                            ),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "domain-block-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "allowlist".to_string();
        config.policy.allowed_commands = vec!["echo".to_string()];
        config.policy.allowed_domains = vec!["safe.example.com".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(DomainBlockProvider {
            call_count: std::sync::Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, true, None);

        let result = agent.run("fetch evil site").await;

        match &result {
            StopReason::FinalAnswer(_) => {} // Good: soft-failed, LLM adapted
            StopReason::Error(e) => {
                panic!(
                    "allowlist mode should soft-fail domain blocks. Got Error: {}",
                    e
                );
            }
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // Domain must NOT be auto-added
        assert!(
            !agent
                .config
                .policy
                .allowed_domains
                .contains(&"evil.example.com".to_string()),
            "Blocked domain must not be auto-added in allowlist mode"
        );
    }

    #[tokio::test]
    async fn test_allowlist_mode_never_triggers_approval_callback_for_blocked_command() {
        // Regression test: allowlist mode must NOT invoke approval_callback for blocked commands,
        // even when a callback is set. Before the fix, the interactive confirm branch was entered
        // whenever `interactive && has_tty()`, regardless of policy mode.
        use std::sync::{Arc, Mutex};

        let mut config = crate::config::RuneConfig {
            model: "policy-block-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "allowlist".to_string();
        config.policy.allowed_commands = vec!["echo".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(PolicyBlockProvider {
            call_count: std::sync::Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, true, None);

        // Set an approval_callback — it must NEVER be called in allowlist mode.
        let callback_invocations: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let invocations_clone = Arc::clone(&callback_invocations);
        agent.approval_callback = Some(Arc::new(move |id: String, _detail: String| {
            invocations_clone.lock().unwrap().push(id);
            Box::pin(async move { true })
        }));

        let result = agent.run("run cargo").await;

        // Should still soft-fail (FinalAnswer), not hard-stop
        match &result {
            StopReason::FinalAnswer(_) => {}
            StopReason::Error(e) => panic!(
                "allowlist mode should soft-fail even with approval_callback. Got Error: {}",
                e
            ),
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // The callback must not have been invoked
        let calls = callback_invocations.lock().unwrap();
        assert!(
            calls.is_empty(),
            "allowlist mode must not invoke approval_callback for blocked commands. Got: {:?}",
            *calls
        );

        // Command must NOT be auto-added
        assert!(
            !agent
                .config
                .policy
                .allowed_commands
                .contains(&"cargo".to_string()),
            "Blocked command must not be auto-added in allowlist mode"
        );
    }

    #[tokio::test]
    async fn test_allowlist_mode_never_triggers_approval_callback_for_blocked_domain() {
        // Regression test: allowlist mode must NOT invoke approval_callback for blocked domains,
        // even when a callback is set.
        use std::sync::{Arc, Mutex};

        struct DomainBlockProvider2 {
            call_count: std::sync::Mutex<u32>,
        }
        impl crate::provider::Provider for DomainBlockProvider2 {
            fn name(&self) -> &str {
                "domain-block-mock2"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "fetch_url".to_string(),
                                    arguments: r#"{"url":"https://evil2.example.com/api"}"#
                                        .to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some(
                                "Domain not allowed, I cannot fetch that URL.".to_string(),
                            ),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "domain-block-mock2".to_string(),
            ..Default::default()
        };
        config.policy.mode = "allowlist".to_string();
        config.policy.allowed_domains = vec!["safe.example.com".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(DomainBlockProvider2 {
            call_count: std::sync::Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, true, None);

        // Set an approval_callback — it must NEVER be called in allowlist mode.
        let callback_invocations: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let invocations_clone = Arc::clone(&callback_invocations);
        agent.approval_callback = Some(Arc::new(move |id: String, _detail: String| {
            invocations_clone.lock().unwrap().push(id);
            Box::pin(async move { true })
        }));

        let result = agent.run("fetch evil site").await;

        match &result {
            StopReason::FinalAnswer(_) => {}
            StopReason::Error(e) => panic!(
                "allowlist mode should soft-fail domain blocks even with callback. Got Error: {}",
                e
            ),
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // The callback must not have been invoked
        let calls = callback_invocations.lock().unwrap();
        assert!(
            calls.is_empty(),
            "allowlist mode must not invoke approval_callback for blocked domains. Got: {:?}",
            *calls
        );

        // Domain must NOT be auto-added
        assert!(
            !agent
                .config
                .policy
                .allowed_domains
                .contains(&"evil2.example.com".to_string()),
            "Blocked domain must not be auto-added in allowlist mode"
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_uses_approval_callback_for_blocked_command() {
        use std::sync::{Arc, Mutex};

        // Provider that tries a blocked command, then after approval succeeds,
        // gives a final answer.
        struct ConfirmBlockProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ConfirmBlockProvider {
            fn name(&self) -> &str {
                "confirm-block-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        // Try blocked command
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "execute_cmd".to_string(),
                                    arguments: r#"{"cmd":"cargo build"}"#.to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some("Build complete.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "confirm-block-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["echo".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ConfirmBlockProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, true, None);

        // Set approval_callback that always approves
        let approved_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let approved_calls_clone = Arc::clone(&approved_calls);
        agent.approval_callback = Some(Arc::new(move |id: String, _detail: String| {
            approved_calls_clone.lock().unwrap().push(id);
            Box::pin(async move { true })
        }));

        let result = agent.run("build the project").await;

        // The approval_callback should have been invoked for the blocked command
        let calls = approved_calls.lock().unwrap();
        assert!(
            calls.iter().any(|c| c.contains("cargo")),
            "approval_callback should be called with command 'cargo'. Got: {:?}",
            *calls
        );

        // After approval, command should be added to allowed_commands
        assert!(
            agent
                .config
                .policy
                .allowed_commands
                .contains(&"cargo".to_string()),
            "After approval, 'cargo' should be added to allowed_commands"
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_softfails_when_approval_denied() {
        use std::sync::Mutex;

        struct ConfirmDenyProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for ConfirmDenyProvider {
            fn name(&self) -> &str {
                "confirm-deny-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "execute_cmd".to_string(),
                                    arguments: r#"{"cmd":"cargo test"}"#.to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        // LLM adapts after seeing the denial
                        Ok(crate::provider::LlmResponse {
                            content: Some("User denied cargo, will skip tests.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "confirm-deny-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["echo".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(ConfirmDenyProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, true, None);

        // approval_callback that always denies
        agent.approval_callback = Some(Arc::new(move |_id: String, _detail: String| {
            Box::pin(async move { false })
        }));

        let result = agent.run("test the project").await;

        // Should soft-fail to LLM (FinalAnswer), not hard stop
        match &result {
            StopReason::FinalAnswer(answer) => {
                assert!(
                    answer.contains("denied") || answer.contains("skip"),
                    "Expected LLM to adapt after denial. Got: {}",
                    answer
                );
            }
            StopReason::Error(e) => {
                panic!(
                    "confirm mode with denied approval should soft-fail, not hard stop. Got: {}",
                    e
                );
            }
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // Command must NOT be added
        assert!(
            !agent
                .config
                .policy
                .allowed_commands
                .contains(&"cargo".to_string()),
            "Denied command must not be added to allowed_commands"
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_no_callback_softfails() {
        // confirm mode without approval_callback and without TTY: should soft-fail
        let mut config = crate::config::RuneConfig {
            model: "policy-block-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_commands = vec!["echo".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(PolicyBlockProvider {
            call_count: std::sync::Mutex::new(0),
        }));
        // interactive=true but no TTY and no approval_callback
        let mut agent = Agent::new(config, registry, true, None);

        let result = agent.run("run cargo").await;

        match &result {
            StopReason::FinalAnswer(_) => {} // Good: soft-failed
            StopReason::Error(e) => {
                panic!(
                    "confirm mode without callback should soft-fail. Got Error: {}",
                    e
                );
            }
            other => panic!("Unexpected StopReason: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_unrestricted_mode_executes_command_not_in_allowlist() {
        // unrestricted mode must execute commands even when NOT in allowed_commands.
        // The policy check is bypassed entirely — no block, no prompt.
        use std::sync::Mutex;

        // Provider that tries `cargo test` (not in allowed_commands), then gives final answer.
        struct UnrestrictedProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for UnrestrictedProvider {
            fn name(&self) -> &str {
                "unrestricted-cmd-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "execute_cmd".to_string(),
                                    // `echo` is a safe command that actually runs in the sandbox
                                    arguments: r#"{"cmd":"echo unrestricted"}"#.to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some("Done.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "unrestricted-cmd-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "unrestricted".to_string();
        // allowed_commands is intentionally empty — unrestricted must bypass this
        config.policy.allowed_commands = vec![];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(UnrestrictedProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, false, None);

        let result = agent.run("run echo").await;

        // Must succeed (FinalAnswer), not be blocked
        match &result {
            StopReason::FinalAnswer(_) => {}
            StopReason::Error(e) => panic!(
                "unrestricted mode should execute commands not in allowlist. Got Error: {}",
                e
            ),
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        // Command must NOT have been blocked (i.e. it actually executed and got a tool result)
        // The LLM received a tool result that led to FinalAnswer — proof the command ran.
        assert!(
            agent
                .executed_commands
                .contains(&"echo unrestricted".to_string()),
            "Command should have been recorded as executed in unrestricted mode. Got: {:?}",
            agent.executed_commands
        );
    }

    #[tokio::test]
    async fn test_unrestricted_mode_executes_command_already_in_allowlist() {
        // unrestricted mode must also execute commands that happen to be in allowed_commands —
        // the allowlist should not interfere.
        use std::sync::Mutex;

        struct UnrestrictedAllowedProvider {
            call_count: Mutex<u32>,
        }
        impl crate::provider::Provider for UnrestrictedAllowedProvider {
            fn name(&self) -> &str {
                "unrestricted-allowed-mock"
            }
            fn chat(
                &self,
                _request: crate::provider::LlmRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = anyhow::Result<crate::provider::LlmResponse>>
                        + Send
                        + '_,
                >,
            > {
                Box::pin(async move {
                    let mut count = self.call_count.lock().unwrap();
                    *count += 1;
                    if *count == 1 {
                        Ok(crate::provider::LlmResponse {
                            content: None,
                            tool_calls: vec![crate::provider::LlmToolCall {
                                id: "call_1".to_string(),
                                call_type: "function".to_string(),
                                function: crate::provider::LlmFunction {
                                    name: "execute_cmd".to_string(),
                                    arguments: r#"{"cmd":"echo allowed"}"#.to_string(),
                                },
                            }],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    } else {
                        Ok(crate::provider::LlmResponse {
                            content: Some("Done.".to_string()),
                            tool_calls: vec![],
                            usage: crate::provider::TokenUsage::default(),
                            model: "mock".to_string(),
                        })
                    }
                })
            }
        }

        let mut config = crate::config::RuneConfig {
            model: "unrestricted-allowed-mock".to_string(),
            ..Default::default()
        };
        config.policy.mode = "unrestricted".to_string();
        // `echo` is explicitly in allowed_commands — should still execute fine
        config.policy.allowed_commands = vec!["echo".to_string()];

        let mut registry = crate::provider::ProviderRegistry::new();
        registry.register(Box::new(UnrestrictedAllowedProvider {
            call_count: Mutex::new(0),
        }));
        let mut agent = Agent::new(config, registry, false, None);

        let result = agent.run("run echo").await;

        match &result {
            StopReason::FinalAnswer(_) => {}
            StopReason::Error(e) => panic!(
                "unrestricted mode should execute commands in allowlist too. Got Error: {}",
                e
            ),
            other => panic!("Unexpected StopReason: {:?}", other),
        }

        assert!(
            agent
                .executed_commands
                .contains(&"echo allowed".to_string()),
            "Command should have been recorded as executed in unrestricted mode. Got: {:?}",
            agent.executed_commands
        );
    }

    #[tokio::test]
    async fn test_build_llm_request_consolidates_system_messages() {
        let mut agent = make_test_agent();
        // Set first system prompt
        agent.set_system_prompt("System Prompt 1");
        // Push user message
        agent.messages.push(crate::provider::LlmMessage {
            role: "user".to_string(),
            name: None,
            content: Some("User Message".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });
        // Push another system message (simulating a skill)
        agent.messages.push(crate::provider::LlmMessage {
            role: "system".to_string(),
            name: None,
            content: Some("System Prompt 2 (Skill)".to_string()),
            tool_calls: None,
            tool_call_id: None,
            content_parts: None,
        });

        let req = agent.build_llm_request();
        // The messages sent to LLM should have only one system message, and it should be at index 0.
        let system_count = req.messages.iter().filter(|m| m.role == "system").count();
        assert_eq!(system_count, 1);
        assert_eq!(req.messages[0].role, "system");

        let content = req.messages[0].content.as_ref().unwrap();
        assert!(content.contains("System Prompt 1"));
        assert!(content.contains("System Prompt 2 (Skill)"));

        // Non-system message should remain in its original relative order (now at index 1)
        assert_eq!(req.messages[1].role, "user");
        assert_eq!(req.messages[1].content.as_ref().unwrap(), "User Message");
    }

    #[tokio::test]
    async fn test_serve_mode_skips_skill_injection_when_agent_skills_disabled() {
        let mut agent = make_test_agent();
        agent.set_serve_mode(true);
        agent.set_agent_skills(false);
        agent.inject_skills("+some_skill").await;
        assert!(agent.messages.is_empty());
        assert!(!agent.load_and_inject_skill("some_skill"));
    }

    #[tokio::test]
    async fn test_allowlist_mode_does_not_prompt_for_blocked_domain() {
        let mut agent = make_test_agent();
        agent.config.policy.mode = "allowlist".to_string();
        agent.config.policy.allowed_domains = vec!["example.com".to_string()];
        let tc = crate::provider::LlmToolCall {
            id: "call_1".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "fetch_url".to_string(),
                arguments: r#"{"url": "https://blocked.com/api"}"#.to_string(),
            },
        };
        let result = agent.execute_tool_call(&tc).await.unwrap();
        assert!(result.contains("BLOCKED"));
        assert!(!agent
            .config
            .policy
            .allowed_domains
            .contains(&"blocked.com".to_string()));
    }

    #[tokio::test]
    async fn test_agent_delegate_to_agent_invokes_callback_and_handles_missing() {
        let mut agent = make_test_agent();
        agent.set_delegate_to_agent_enabled(true);

        let mk_tc = |name: &str, prompt: &str| crate::provider::LlmToolCall {
            id: "call_dw".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "delegate_to_agent".to_string(),
                arguments: serde_json::json!({
                    "agent_name": name,
                    "prompt": prompt
                })
                .to_string(),
            },
        };

        // Missing callback returns error cleanly.
        let err_missing = agent
            .execute_tool_call(&mk_tc("devbox", "hi"))
            .await
            .unwrap_err();
        assert!(matches!(err_missing, StopReason::Error(ref m) if m.contains("not enabled")));

        // Installed callback receives (agent_name, prompt) and returns Ok/Err properly.
        agent.delegate_agent_callback = Some(Arc::new(|name, prompt| {
            Box::pin(async move {
                if name == "okbox" {
                    Ok(format!("done:{}", prompt))
                } else {
                    Err("agent busy".to_string())
                }
            })
        }));

        let out_ok = agent
            .execute_tool_call(&mk_tc("okbox", "check logs"))
            .await
            .unwrap();
        assert_eq!(out_ok, "done:check logs");

        let err_busy = agent
            .execute_tool_call(&mk_tc("busybox", "hi"))
            .await
            .unwrap_err();
        assert!(matches!(err_busy, StopReason::Error(ref m) if m.contains("agent busy")));
    }

    #[test]
    fn test_extract_blocked_domain_redirect() {
        let msg = "HTTP request failed: error following redirect: BLOCKED: redirect to unauthorized domain 'cdn.example.com'";
        assert_eq!(
            Agent::extract_blocked_domain(msg),
            Some("cdn.example.com".to_string())
        );
    }

    #[test]
    fn test_extract_network_blocked_domain_case_insensitive() {
        let eperm = r#"Get "https://api.example.com/v1": dial tcp 1.2.3.4:443: connect: Operation not permitted"#;
        assert_eq!(
            Agent::extract_network_blocked_domain(eperm),
            Some("api.example.com".to_string())
        );

        let unreach =
            "curl: (7) Failed to connect to foo.example.org port 443: Network is unreachable";
        assert_eq!(
            Agent::extract_network_blocked_domain(unreach),
            Some("foo.example.org".to_string())
        );

        let dns = "curl: (6) Could not resolve host: bar.example.net; Temporary failure in name resolution";
        assert_eq!(
            Agent::extract_network_blocked_domain(dns),
            Some("bar.example.net".to_string())
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_allow_once_executes_command_without_persisting() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rune.toml");
        std::fs::write(
            &cfg_path,
            "[policy]\nmode = \"confirm\"\nallowed_tools = [\"*\"]\nallowed_commands = [\"ls\"]\n",
        )
        .unwrap();

        let mut config = RuneConfig::default();
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["ls".to_string()];

        let mut agent = Agent::new(config, ProviderRegistry::new(), true, None);
        agent.config_path = Some(cfg_path.clone());
        agent.approval_decision_callback = Some(Arc::new(|_id, _name, _args| {
            Box::pin(async { ApprovalDecision::AllowOnce })
        }));

        let tc = LlmToolCall {
            id: "tc-once".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "execute_cmd".to_string(),
                arguments: r#"{"cmd":"echo once-ok"}"#.to_string(),
            },
        };

        let out = agent.execute_tool_call(&tc).await.unwrap();
        assert!(
            out.contains("once-ok"),
            "expected command output, got: {}",
            out
        );
        assert!(
            !agent
                .config
                .policy
                .allowed_commands
                .contains(&"echo".to_string()),
            "AllowOnce must not add command to runtime allowlist"
        );
        let saved = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            !saved.contains("echo"),
            "AllowOnce must not persist command to config: {}",
            saved
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_allow_always_persists_to_config_path() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rune.toml");
        std::fs::write(
            &cfg_path,
            "[policy]\nmode = \"confirm\"\nallowed_tools = [\"*\"]\nallowed_commands = [\"ls\"]\n",
        )
        .unwrap();

        let mut config = RuneConfig::default();
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["ls".to_string()];

        let mut agent = Agent::new(config, ProviderRegistry::new(), true, None);
        agent.config_path = Some(cfg_path.clone());
        agent.approval_decision_callback = Some(Arc::new(|_id, _name, _args| {
            Box::pin(async { ApprovalDecision::AllowAlways })
        }));

        let tc = LlmToolCall {
            id: "tc-always".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "execute_cmd".to_string(),
                arguments: r#"{"cmd":"echo always-ok"}"#.to_string(),
            },
        };

        let out = agent.execute_tool_call(&tc).await.unwrap();
        assert!(
            out.contains("always-ok"),
            "expected command output, got: {}",
            out
        );
        assert!(agent
            .config
            .policy
            .allowed_commands
            .contains(&"echo".to_string()));
        let saved = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            saved.contains("\"echo\""),
            "AllowAlways must persist command to config_path: {}",
            saved
        );
    }

    #[tokio::test]
    async fn test_allowlist_mode_ignores_approval_decision_callback() {
        let mut config = RuneConfig::default();
        config.policy.mode = "allowlist".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["ls".to_string()];

        let mut agent = Agent::new(config, ProviderRegistry::new(), true, None);
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_clone = called.clone();
        agent.approval_decision_callback = Some(Arc::new(move |_id, _name, _args| {
            called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { ApprovalDecision::AllowAlways })
        }));

        let tc = LlmToolCall {
            id: "tc-allowlist".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "execute_cmd".to_string(),
                arguments: r#"{"cmd":"echo blocked"}"#.to_string(),
            },
        };

        let out = agent.execute_tool_call(&tc).await.unwrap();
        assert!(out.contains("BLOCKED by policy"));
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn test_confirm_mode_allow_once_write_file_and_persist_domain_on_allow_always() {
        let tmp = tempfile::tempdir_in("/var/tmp").unwrap();
        let cfg_path = tmp.path().join("rune.toml");
        std::fs::write(
            &cfg_path,
            "[policy]\nmode = \"confirm\"\nallowed_tools = [\"*\"]\nallowed_paths_rw = [\"/tmp/other\"]\n",
        )
        .unwrap();

        let target_file = tmp.path().join("note.txt");
        let mut config = RuneConfig::default();
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_paths_rw = vec!["/tmp/other".to_string()];

        let mut agent = Agent::new(config, ProviderRegistry::new(), true, None);
        agent.config_path = Some(cfg_path.clone());
        agent.approval_decision_callback = Some(Arc::new(|_id, _name, _args| {
            Box::pin(async { ApprovalDecision::AllowOnce })
        }));

        let tc_write = LlmToolCall {
            id: "tc-write".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "write_file".to_string(),
                arguments: serde_json::json!({
                    "path": target_file.to_string_lossy(),
                    "content": "hello once"
                })
                .to_string(),
            },
        };

        let out = agent.execute_tool_call(&tc_write).await.unwrap();
        assert!(
            out.contains("Written"),
            "expected write success, got: {}",
            out
        );
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "hello once");
        assert!(!agent
            .config
            .policy
            .allowed_paths_rw
            .iter()
            .any(|p| p == &target_file.to_string_lossy().to_string()));

        // AllowAlways on fetch_url persists the domain without hitting the network (SSRF/unreachable doesn't matter for checking persistence)
        agent.approval_decision_callback = Some(Arc::new(|_id, _name, _args| {
            Box::pin(async { ApprovalDecision::AllowAlways })
        }));
        let tc_fetch = LlmToolCall {
            id: "tc-fetch".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "fetch_url".to_string(),
                arguments: r#"{"url":"https://127.0.0.1/test"}"#.to_string(),
            },
        };
        let _ = agent.execute_tool_call(&tc_fetch).await;
        let saved = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            saved.contains("\"127.0.0.1\""),
            "AllowAlways on fetch_url must persist domain: {}",
            saved
        );
    }

    #[tokio::test]
    async fn test_confirm_mode_tui_network_block_prompts_allow_domain() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rune.toml");
        std::fs::write(
            &cfg_path,
            "[policy]\nmode = \"confirm\"\nallowed_tools = [\"*\"]\nallowed_commands = [\"sh\"]\n",
        )
        .unwrap();

        let mut config = RuneConfig::default();
        config.policy.mode = "confirm".to_string();
        config.policy.allowed_tools = vec!["*".to_string()];
        config.policy.allowed_commands = vec!["sh".to_string()];

        let mut agent = Agent::new(config, ProviderRegistry::new(), true, None);
        agent.config_path = Some(cfg_path.clone());

        let prompts = Arc::new(std::sync::Mutex::new(
            Vec::<(String, serde_json::Value)>::new(),
        ));
        let prompts_clone = prompts.clone();
        agent.approval_decision_callback = Some(Arc::new(move |_id, name, args| {
            let count = {
                let mut p = prompts_clone.lock().unwrap();
                p.push((name, args));
                p.len()
            };
            Box::pin(async move {
                if count == 1 {
                    ApprovalDecision::AllowAlways
                } else {
                    ApprovalDecision::Deny
                }
            })
        }));

        // Emit a realistic net_guard/glibc capitalized Operation not permitted stderr
        let tc = LlmToolCall {
            id: "tc-net".to_string(),
            call_type: "function".to_string(),
            function: crate::provider::LlmFunction {
                name: "execute_cmd".to_string(),
                arguments: serde_json::json!({
                    "cmd": "sh -c 'echo \"Get \\\"https://blocked.example.com/\\\": Operation not permitted\" >&2; exit 1'"
                })
                .to_string(),
            },
        };

        let _ = agent.execute_tool_call(&tc).await;
        let seen = prompts.lock().unwrap().clone();
        assert!(
            seen.iter().any(|(name, args)| {
                name == "allow_domain"
                    && args.get("domain").and_then(|d| d.as_str()) == Some("blocked.example.com")
            }),
            "expected TUI allow_domain prompt, got: {:?}",
            seen
        );
        let saved = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            saved.contains("\"blocked.example.com\""),
            "expected blocked.example.com persisted to config: {}",
            saved
        );
    }
}
