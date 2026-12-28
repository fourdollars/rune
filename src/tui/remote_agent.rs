//! Remote Agent client (SSE control channel + HTTP POST event reporting + isolated Agent runner).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, COOKIE};
use reqwest::StatusCode;
use serde::Deserialize;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::agent::{Agent, AgentEvent, StopReason};
use crate::cli::init_provider;
use crate::config::RuneConfig;
use crate::markdown_store::{NotesAuth, RuneNotesStore};
use crate::notes_auth::CredentialsStore;
use crate::tui::app::{AppMsg, QueuedTaskInfo, RemoteAgentConnStatus, RemoteTaskInfo};
use crate::workspace::{RemoteAgentConfig, ResolvedWorkspace, WorkspaceBackendKind};

pub const TOKEN_BATCH_INTERVAL: Duration = Duration::from_millis(60);
pub const TOKEN_BATCH_BYTES: usize = 256;
pub const MAX_BACKOFF_SECS: u64 = 30;

/// Build an isolated remote-task `RuneConfig` forced to `policy.mode = "allowlist"` (Q2).
/// `work_dir` remains RW through `ToolRegistry::is_path_in_work_dir()` when `write_file` is allowed.
pub fn build_remote_agent_config(base: &RuneConfig, model: &str, thinking: &str) -> RuneConfig {
    let mut cfg = base.clone();
    cfg.model = model.to_string();
    cfg.thinking = Some(thinking.to_string());
    cfg.policy.mode = "allowlist".to_string();
    cfg
}

/// Format the registration notice listing effective remote allowlist rules and `work_dir` RW reminder.
pub fn format_registration_notice(agent_name: &str, cfg: &RuneConfig) -> String {
    let tools = &cfg.policy.allowed_tools;
    let cmds = &cfg.policy.allowed_commands;
    if tools.is_empty() && cmds.is_empty() {
        return format!(
            "[remote] Agent '{}' online. Policy forced to allowlist — currently Default-Deny (no tools/commands allowed).",
            agent_name
        );
    }
    let has_write = tools.iter().any(|t| t == "*" || t == "write_file");
    let rw_note = if has_write {
        " Note: work_dir is RW by default when write_file is allowed."
    } else {
        ""
    };
    format!(
        "[remote] Agent '{}' online (allowlist). allowed_tools=[{}], allowed_commands=[{}].{}",
        agent_name,
        tools.join(", "),
        cmds.join(", "),
        rw_note
    )
}

/// Exponential backoff helper: 1s → 2s → 4s → 8s → 16s → 30s (capped).
pub fn next_backoff_secs(current: u64) -> u64 {
    if current == 0 {
        1
    } else {
        current.saturating_mul(2).min(MAX_BACKOFF_SECS)
    }
}

/// Whether an HTTP status from `/agents/stream` should stop automatic reconnection.
pub fn is_terminal_http_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::CONFLICT
    )
}

/// Parsed SSE frame (`event` + `data`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: String,
    pub data: String,
}

/// Incremental SSE frame parser buffering raw bytes so split multi-byte UTF-8 chars never corrupt.
#[derive(Debug, Default)]
pub struct SseFrameParser {
    buf: Vec<u8>,
    cur_event: Option<String>,
    cur_data: Vec<String>,
}

impl SseFrameParser {
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<SseFrame> {
        self.push_bytes(chunk.as_bytes())
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut raw_line: Vec<u8> = self.buf.drain(..=pos).collect();
            raw_line.pop(); // trailing '\n'
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            let line = String::from_utf8_lossy(&raw_line);
            if line.is_empty() {
                if !self.cur_data.is_empty() {
                    let event = self
                        .cur_event
                        .take()
                        .unwrap_or_else(|| "message".to_string());
                    let data = self.cur_data.join("\n");
                    self.cur_data.clear();
                    out.push(SseFrame { event, data });
                } else {
                    self.cur_event = None;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(val) = line.strip_prefix("event:") {
                self.cur_event = Some(val.trim().to_string());
            } else if let Some(val) = line.strip_prefix("data:") {
                let data_part = val.strip_prefix(' ').unwrap_or(val);
                self.cur_data.push(data_part.to_string());
            }
        }
        out
    }
}

#[derive(Debug, Deserialize)]
struct WireRegistered {
    agent_id: String,
    #[allow(dead_code)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct WireQueueItem {
    task_id: String,
    session_id: String,
    caller: String,
    origin: String,
    prompt_preview: String,
    position: usize,
}

#[derive(Debug, Deserialize)]
struct WireQueueSync {
    queued_tasks: Vec<WireQueueItem>,
}

#[derive(Debug, Deserialize)]
struct WireTask {
    task_id: String,
    session_id: String,
    caller: String,
    origin: String,
    prompt: String,
    #[serde(default)]
    swarm_id: Option<String>,
    #[serde(default)]
    depth: usize,
    #[serde(default)]
    call_chain: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WireCancel {
    task_id: String,
}

/// Minimal RFC 3986 percent-encoder for query parameters (handles UTF-8 CJK safely).
pub fn pct_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn apply_auth(req: reqwest::RequestBuilder, auth: &NotesAuth) -> reqwest::RequestBuilder {
    match auth {
        NotesAuth::None => req,
        NotesAuth::Bearer(tok) => req.header(AUTHORIZATION, format!("Bearer {}", tok)),
        NotesAuth::Cookie(sid) => req.header(COOKIE, format!("rune_sid={}", sid)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveKey {
    server_url: String,
    notebook: String,
    agent: RemoteAgentConfig,
}

fn build_agent_stream_url(key: &ActiveKey, ws_name: &str) -> String {
    let mut url = format!(
        "{}/api/notes/{}/agents/stream?name={}&allow_others={}&allow_ai={}&workspace={}",
        key.server_url,
        pct_encode(&key.notebook),
        pct_encode(&key.agent.name),
        key.agent.allow_others,
        key.agent.allow_ai,
        pct_encode(ws_name),
    );
    if let Some(ref desc) = key.agent.description {
        if !desc.trim().is_empty() {
            url.push_str("&description=");
            url.push_str(&pct_encode(desc));
        }
    }
    if let Some(secs) = key.agent.task_timeout_secs {
        url.push_str("&task_timeout_secs=");
        url.push_str(&secs.to_string());
    }
    let roles = crate::workspace::normalize_remote_agent_roles(&key.agent.roles);
    if !roles.is_empty() {
        url.push_str("&roles=");
        url.push_str(&pct_encode(&roles.join(",")));
    }
    if key.agent.allow_peer_delegate {
        url.push_str("&allow_peer_delegate=true");
    }
    url
}

/// Per-connection handles so an exiting old connection loop can never clobber a newer one.
struct ConnectionHandle {
    conn_cancel: CancellationToken,
    events_url: Arc<Mutex<Option<String>>>,
    auth: Arc<Mutex<NotesAuth>>,
    active_task_cancel: Arc<Mutex<Option<(String, CancellationToken)>>>,
}

/// Owns the background SSE agent connection and active task cancellation handle.
pub struct RemoteAgentManager {
    active_key: Option<ActiveKey>,
    conn: Option<ConnectionHandle>,
    runtime_model: Arc<std::sync::Mutex<String>>,
    runtime_thinking: Arc<std::sync::Mutex<String>>,
    msg_tx: mpsc::UnboundedSender<AppMsg>,
    credentials_path: std::path::PathBuf,
    base_config: RuneConfig,
    http: reqwest::Client,
}

impl RemoteAgentManager {
    pub fn new(
        msg_tx: mpsc::UnboundedSender<AppMsg>,
        credentials_path: std::path::PathBuf,
        base_config: RuneConfig,
    ) -> Self {
        let initial_model = base_config.model.clone();
        let initial_thinking = base_config
            .thinking
            .clone()
            .unwrap_or_else(|| "off".to_string());
        Self {
            active_key: None,
            conn: None,
            runtime_model: Arc::new(std::sync::Mutex::new(initial_model)),
            runtime_thinking: Arc::new(std::sync::Mutex::new(initial_thinking)),
            msg_tx,
            credentials_path,
            base_config,
            http: reqwest::Client::new(),
        }
    }

    /// Update the live model & thinking level used by subsequent remote tasks without reconnecting.
    pub fn sync_model_thinking(&self, model: &str, thinking: &str) {
        if let Ok(mut m) = self.runtime_model.lock() {
            if *m != model {
                *m = model.to_string();
            }
        }
        if let Ok(mut t) = self.runtime_thinking.lock() {
            if *t != thinking {
                *t = thinking.to_string();
            }
        }
    }

    /// Reconcile the background agent connection against the active workspace.
    pub fn reconcile(
        &mut self,
        workspace: Option<&ResolvedWorkspace>,
        model: &str,
        thinking: &str,
    ) {
        self.sync_model_thinking(model, thinking);
        let next_key = workspace.and_then(|ws| {
            if ws.config.backend != WorkspaceBackendKind::Notes {
                return None;
            }
            let notes = ws.config.notes.as_ref()?;
            let agent = ws.config.remote_agent.as_ref()?;
            if !agent.enabled {
                return None;
            }
            Some(ActiveKey {
                server_url: notes.url.trim_end_matches('/').to_string(),
                notebook: notes.notebook.clone(),
                agent: agent.clone(),
            })
        });

        if self.active_key == next_key {
            return;
        }

        self.stop();

        let (Some(key), Some(ws)) = (next_key, workspace) else {
            return;
        };

        let auth = CredentialsStore::load(&self.credentials_path)
            .map(|c| c.notes_auth_for(&key.server_url))
            .unwrap_or(NotesAuth::None);

        let conn_cancel = CancellationToken::new();
        let events_url_slot = Arc::new(Mutex::new(None));
        let auth_slot = Arc::new(Mutex::new(auth.clone()));
        let active_task_cancel = Arc::new(Mutex::new(None));
        self.active_key = Some(key.clone());
        self.conn = Some(ConnectionHandle {
            conn_cancel: conn_cancel.clone(),
            events_url: Arc::clone(&events_url_slot),
            auth: Arc::clone(&auth_slot),
            active_task_cancel: Arc::clone(&active_task_cancel),
        });
        let msg_tx = self.msg_tx.clone();
        let http = self.http.clone();
        let base_config = self.base_config.clone();
        let work_dir = ws.work_dir.clone();
        let runtime_model = Arc::clone(&self.runtime_model);
        let runtime_thinking = Arc::clone(&self.runtime_thinking);
        let ws_name = ws.config.name.clone();

        tokio::spawn(async move {
            *auth_slot.lock().await = auth.clone();
            let mut backoff = 1u64;

            loop {
                if conn_cancel.is_cancelled() {
                    break;
                }
                let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                    status: RemoteAgentConnStatus::Connecting,
                    name: Some(key.agent.name.clone()),
                });

                let url = build_agent_stream_url(&key, &ws_name);

                let req = apply_auth(http.get(&url), &auth);
                let resp = tokio::select! {
                    _ = conn_cancel.cancelled() => break,
                    r = req.send() => r,
                };

                let resp = match resp {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                            status: RemoteAgentConnStatus::Error(e.to_string()),
                            name: Some(key.agent.name.clone()),
                        });
                        tokio::select! {
                            _ = conn_cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                        }
                        backoff = next_backoff_secs(backoff);
                        continue;
                    }
                };

                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    let notice = match status {
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                            format!(
                                "[remote] Auth failed ({}): run `rune tui login --notes-url {}`",
                                status.as_u16(),
                                key.server_url
                            )
                        }
                        StatusCode::CONFLICT => format!(
                            "[remote] Agent name '{}' is already registered by another user; rename it in workspace settings.",
                            key.agent.name
                        ),
                        _ => format!("[remote] Agent stream failed ({}): {}", status.as_u16(), body),
                    };
                    let _ = msg_tx.send(AppMsg::RemoteAgentNotice(notice));
                    let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                        status: RemoteAgentConnStatus::Error(format!("HTTP {}", status.as_u16())),
                        name: Some(key.agent.name.clone()),
                    });
                    if is_terminal_http_status(status) {
                        break;
                    }
                    tokio::select! {
                        _ = conn_cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                    }
                    backoff = next_backoff_secs(backoff);
                    continue;
                }

                backoff = 1;
                let mut stream = resp.bytes_stream();
                let mut parser = SseFrameParser::default();
                let mut agent_id: Option<String> = None;
                let mut replaced = false;

                loop {
                    let next = tokio::select! {
                        _ = conn_cancel.cancelled() => {
                            if let Some((_, ttok)) = active_task_cancel.lock().await.take() {
                                ttok.cancel();
                            }
                            break;
                        }
                        item = stream.next() => item,
                    };
                    let Some(item) = next else {
                        break;
                    };
                    let Ok(bytes) = item else {
                        break;
                    };
                    for frame in parser.push_bytes(&bytes) {
                        match frame.event.as_str() {
                            "agent_registered" => {
                                if let Ok(reg) = serde_json::from_str::<WireRegistered>(&frame.data)
                                {
                                    let ev_url = format!(
                                        "{}/api/notes/{}/agents/{}/events",
                                        key.server_url,
                                        pct_encode(&key.notebook),
                                        pct_encode(&reg.agent_id),
                                    );
                                    *events_url_slot.lock().await = Some(ev_url);
                                    agent_id = Some(reg.agent_id);
                                    let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                                        status: RemoteAgentConnStatus::Online,
                                        name: Some(key.agent.name.clone()),
                                    });
                                    let remote_cfg = {
                                        let cur_model = runtime_model
                                            .lock()
                                            .map(|s| s.clone())
                                            .unwrap_or_else(|_| base_config.model.clone());
                                        let cur_thinking = runtime_thinking
                                            .lock()
                                            .map(|s| s.clone())
                                            .unwrap_or_else(|_| "off".to_string());
                                        build_remote_agent_config(
                                            &base_config,
                                            &cur_model,
                                            &cur_thinking,
                                        )
                                    };
                                    let _ = msg_tx.send(AppMsg::RemoteAgentNotice(
                                        format_registration_notice(&key.agent.name, &remote_cfg),
                                    ));
                                }
                            }
                            "agent_queue_sync" => {
                                if let Ok(sync) = serde_json::from_str::<WireQueueSync>(&frame.data)
                                {
                                    let items = sync
                                        .queued_tasks
                                        .into_iter()
                                        .map(|q| QueuedTaskInfo {
                                            task_id: q.task_id,
                                            session_id: q.session_id,
                                            caller: q.caller,
                                            origin: q.origin,
                                            prompt_preview: q.prompt_preview,
                                            position: q.position,
                                        })
                                        .collect();
                                    let _ = msg_tx.send(AppMsg::RemoteAgentQueueSync(items));
                                }
                            }
                            "agent_replaced" => {
                                replaced = true;
                                let _ = msg_tx.send(AppMsg::RemoteAgentNotice(format!(
                                    "[remote] Agent '{}' was replaced by another connection with the same account; auto-reconnect stopped.",
                                    key.agent.name
                                )));
                                let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                                    status: RemoteAgentConnStatus::Offline,
                                    name: None,
                                });
                                break;
                            }
                            "agent_cancel" => {
                                if let Ok(c) = serde_json::from_str::<WireCancel>(&frame.data) {
                                    let mut guard = active_task_cancel.lock().await;
                                    if guard.as_ref().is_some_and(|(id, _)| id == &c.task_id) {
                                        if let Some((_, tok)) = guard.take() {
                                            tok.cancel();
                                        }
                                    }
                                }
                            }
                            "agent_task" => {
                                if let Ok(task) = serde_json::from_str::<WireTask>(&frame.data) {
                                    if let Some(ref wid) = agent_id {
                                        let ev_url = format!(
                                            "{}/api/notes/{}/agents/{}/events",
                                            key.server_url,
                                            pct_encode(&key.notebook),
                                            pct_encode(wid),
                                        );
                                        if active_task_cancel.lock().await.is_some() {
                                            let _ = post_agent_event(
                                                &http,
                                                &ev_url,
                                                &auth,
                                                serde_json::json!({
                                                    "type": "error",
                                                    "task_id": task.task_id,
                                                    "message": "Agent busy"
                                                }),
                                            )
                                            .await;
                                            continue;
                                        }
                                        let task_tok = CancellationToken::new();
                                        *active_task_cancel.lock().await =
                                            Some((task.task_id.clone(), task_tok.clone()));

                                        let http_t = http.clone();
                                        let auth_t = auth.clone();
                                        let msg_tx_t = msg_tx.clone();
                                        let active_slot_t = Arc::clone(&active_task_cancel);
                                        let base_cfg_t = base_config.clone();
                                        let model_t = runtime_model
                                            .lock()
                                            .map(|s| s.clone())
                                            .unwrap_or_else(|_| base_config.model.clone());
                                        let thinking_t = runtime_thinking
                                            .lock()
                                            .map(|s| s.clone())
                                            .unwrap_or_else(|_| "off".to_string());
                                        let work_dir_t = work_dir.clone();
                                        let server_url_t = key.server_url.clone();
                                        let notebook_t = key.notebook.clone();
                                        let wname_t = key.agent.name.clone();

                                        tokio::spawn(async move {
                                            run_remote_task(
                                                http_t,
                                                ev_url,
                                                auth_t,
                                                msg_tx_t,
                                                active_slot_t,
                                                task_tok,
                                                base_cfg_t,
                                                model_t,
                                                thinking_t,
                                                work_dir_t,
                                                server_url_t,
                                                notebook_t,
                                                wname_t,
                                                task,
                                            )
                                            .await;
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if replaced {
                        break;
                    }
                }

                *events_url_slot.lock().await = None;
                if replaced || conn_cancel.is_cancelled() {
                    break;
                }
                let _ = msg_tx.send(AppMsg::RemoteAgentStatus {
                    status: RemoteAgentConnStatus::Offline,
                    name: Some(key.agent.name.clone()),
                });
                tokio::select! {
                    _ = conn_cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                }
                backoff = next_backoff_secs(backoff);
            }
        });
    }

    /// Cancel an active remote task from the TUI Queue panel (own, others', or AI — Q11).
    pub fn cancel_active(&self, task_id: String) {
        let Some(ref conn) = self.conn else {
            return;
        };
        let active_slot = Arc::clone(&conn.active_task_cancel);
        let events_url = Arc::clone(&conn.events_url);
        let auth = Arc::clone(&conn.auth);
        let http = self.http.clone();
        tokio::spawn(async move {
            {
                let mut guard = active_slot.lock().await;
                if guard.as_ref().is_some_and(|(id, _)| id == &task_id) {
                    if let Some((_, tok)) = guard.take() {
                        tok.cancel();
                    }
                }
            }
            if let Some(url) = events_url.lock().await.clone() {
                let auth_val = auth.lock().await.clone();
                let _ = post_agent_event(
                    &http,
                    &url,
                    &auth_val,
                    serde_json::json!({
                        "type": "task_cancelled",
                        "task_id": task_id
                    }),
                )
                .await;
            }
        });
    }

    /// Cancel a queued remote task from the TUI Queue panel (`Delete` key — Q3, Q11).
    pub fn cancel_queued(&self, task_id: String) {
        let Some(ref conn) = self.conn else {
            return;
        };
        let events_url = Arc::clone(&conn.events_url);
        let auth = Arc::clone(&conn.auth);
        let http = self.http.clone();
        tokio::spawn(async move {
            if let Some(url) = events_url.lock().await.clone() {
                let auth_val = auth.lock().await.clone();
                let _ = post_agent_event(
                    &http,
                    &url,
                    &auth_val,
                    serde_json::json!({
                        "type": "queue_cancelled",
                        "task_id": task_id
                    }),
                )
                .await;
            }
        });
    }

    /// Stop the current SSE connection and cancel any active task.
    pub fn stop(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.conn_cancel.cancel();
        }
        self.active_key = None;
        let _ = self.msg_tx.send(AppMsg::RemoteAgentQueueSync(Vec::new()));
        let _ = self.msg_tx.send(AppMsg::RemoteAgentStatus {
            status: RemoteAgentConnStatus::Offline,
            name: None,
        });
    }
}

async fn post_agent_event(
    http: &reqwest::Client,
    events_url: &str,
    auth: &NotesAuth,
    payload: serde_json::Value,
) -> Result<(), String> {
    let req = apply_auth(http.post(events_url).json(&payload), auth);
    req.send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_task(
    http: reqwest::Client,
    events_url: String,
    auth: NotesAuth,
    msg_tx: mpsc::UnboundedSender<AppMsg>,
    active_slot: Arc<Mutex<Option<(String, CancellationToken)>>>,
    task_tok: CancellationToken,
    base_config: RuneConfig,
    model: String,
    thinking: String,
    work_dir: std::path::PathBuf,
    server_url: String,
    notebook: String,
    agent_name: String,
    task: WireTask,
) {
    let started = Instant::now();
    let is_ai_delegate = task.origin == "ai_delegate";
    let prefix = if let Some(ref sw_id) = task.swarm_id {
        let short_sw: String = sw_id.chars().take(6).collect();
        let chain = if task.call_chain.is_empty() {
            agent_name.clone()
        } else {
            task.call_chain.join(" -> ")
        };
        format!(
            "[swarm #{} d{}] {} ({}) -> !{}: {}",
            short_sw, task.depth, task.caller, chain, agent_name, task.prompt
        )
    } else if is_ai_delegate {
        format!(
            "[remote:ai] {}'s AI → !{}: {}",
            task.caller, agent_name, task.prompt
        )
    } else {
        format!(
            "[remote] {} → !{}: {}",
            task.caller, agent_name, task.prompt
        )
    };
    let _ = msg_tx.send(AppMsg::RemoteAgentTaskStarted(RemoteTaskInfo {
        task_id: task.task_id.clone(),
        session_id: task.session_id.clone(),
        caller: task.caller.clone(),
        origin: task.origin.clone(),
        prompt: task.prompt.clone(),
        started_at: started,
        swarm_id: task.swarm_id.clone(),
        depth: task.depth,
        call_chain: task.call_chain.clone(),
    }));
    let _ = msg_tx.send(AppMsg::RemoteAgentNotice(prefix));

    let remote_cfg = build_remote_agent_config(&base_config, &model, &thinking);
    let provider = init_provider(&remote_cfg);
    let mut agent = Agent::new(remote_cfg, provider, true, None);
    agent.set_work_dir(Some(work_dir));
    if let Ok(store) = RuneNotesStore::new(&server_url, &notebook, auth.clone()) {
        agent.set_markdown_workspace(Arc::new(store));
    }
    // Enable bounded peer delegation ONLY inside Swarm tasks (server enforces all guardrails).
    if task.swarm_id.is_some() {
        let peer_url = events_url
            .strip_suffix("/events")
            .map(|base| format!("{}/peer-delegate", base))
            .unwrap_or_else(|| format!("{}/peer-delegate", events_url));
        let http_p = http.clone();
        let auth_p = auth.clone();
        let parent_tid = task.task_id.clone();
        agent.set_delegate_to_agent_enabled(true);
        agent.delegate_agent_callback =
            Some(Arc::new(move |target_agent: String, prompt: String| {
                let http_c = http_p.clone();
                let auth_c = auth_p.clone();
                let url_c = peer_url.clone();
                let parent_c = parent_tid.clone();
                Box::pin(async move {
                    let req = apply_auth(
                        http_c.post(&url_c).json(&serde_json::json!({
                            "parent_task_id": parent_c,
                            "target_agent": target_agent,
                            "prompt": prompt,
                        })),
                        &auth_c,
                    );
                    let resp = req.send().await.map_err(|e| e.to_string())?;
                    let status = resp.status();
                    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
                    if !status.is_success() || !body["ok"].as_bool().unwrap_or(false) {
                        return Err(body["error"]
                            .as_str()
                            .unwrap_or("Peer delegation failed")
                            .to_string());
                    }
                    let summary = body["task"]["summary"].as_str().unwrap_or("");
                    let art = body["task"]["artifact_ref"].as_str();
                    if let Some(a) = art {
                        Ok(format!("{} (artifact: {})", summary, a))
                    } else {
                        Ok(summary.to_string())
                    }
                })
            }));
    }
    agent.approval_decision_callback = None;
    agent.approval_callback = None;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<(bool, String)>();
    if !is_ai_delegate {
        // Human task: stream tokens batched every 60ms / 256 bytes.
        let tok_tx = ev_tx.clone();
        agent.token_callback = Some(Arc::new(move |tok: &str| {
            let _ = tok_tx.send((true, tok.to_string()));
        }));
    }
    let http_tool = http.clone();
    let url_tool = events_url.clone();
    let auth_tool = auth.clone();
    let tid_tool = task.task_id.clone();
    agent.event_callback = Some(Arc::new(move |ev: AgentEvent| {
        if let AgentEvent::ToolStart { name, .. } = ev {
            let http_c = http_tool.clone();
            let url_c = url_tool.clone();
            let auth_c = auth_tool.clone();
            let tid_c = tid_tool.clone();
            let _ = ev_tx.send((false, String::new()));
            tokio::spawn(async move {
                let _ = post_agent_event(
                    &http_c,
                    &url_c,
                    &auth_c,
                    serde_json::json!({
                        "type": "tool_status",
                        "task_id": tid_c,
                        "tool": name,
                        "state": "start"
                    }),
                )
                .await;
            });
        }
    }));

    // Batching uploader task (flushes on 60ms tick, >= 256 bytes, or tool boundary signal).
    let http_up = http.clone();
    let url_up = events_url.clone();
    let auth_up = auth.clone();
    let tid_up = task.task_id.clone();
    let uploader = tokio::spawn(async move {
        let mut buf = String::new();
        let mut tick = tokio::time::interval(TOKEN_BATCH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                msg = ev_rx.recv() => {
                    match msg {
                        Some((true, chunk)) => {
                            buf.push_str(&chunk);
                            if buf.len() >= TOKEN_BATCH_BYTES {
                                let payload = std::mem::take(&mut buf);
                                let _ = post_agent_event(
                                    &http_up,
                                    &url_up,
                                    &auth_up,
                                    serde_json::json!({
                                        "type": "token",
                                        "task_id": tid_up,
                                        "content": payload
                                    }),
                                ).await;
                            }
                        }
                        Some((false, _)) => {
                            if !buf.is_empty() {
                                let payload = std::mem::take(&mut buf);
                                let _ = post_agent_event(
                                    &http_up,
                                    &url_up,
                                    &auth_up,
                                    serde_json::json!({
                                        "type": "token",
                                        "task_id": tid_up,
                                        "content": payload
                                    }),
                                ).await;
                            }
                        }
                        None => {
                            if !buf.is_empty() {
                                let payload = std::mem::take(&mut buf);
                                let _ = post_agent_event(
                                    &http_up,
                                    &url_up,
                                    &auth_up,
                                    serde_json::json!({
                                        "type": "token",
                                        "task_id": tid_up,
                                        "content": payload
                                    }),
                                ).await;
                            }
                            break;
                        }
                    }
                }
                _ = tick.tick() => {
                    if !buf.is_empty() {
                        let payload = std::mem::take(&mut buf);
                        let _ = post_agent_event(
                            &http_up,
                            &url_up,
                            &auth_up,
                            serde_json::json!({
                                "type": "token",
                                "task_id": tid_up,
                                "content": payload
                            }),
                        ).await;
                    }
                }
            }
        }
    });

    let outcome = tokio::select! {
        stop = agent.run(&task.prompt) => Some(stop),
        _ = task_tok.cancelled() => None,
    };

    // Drop callbacks so uploader drains and exits before Meta/Done are sent.
    agent.token_callback = None;
    agent.event_callback = None;
    let _ = uploader.await;

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let elapsed_s = elapsed_ms as f64 / 1000.0;
    let tag = if is_ai_delegate {
        "[remote:ai]"
    } else {
        "[remote]"
    };

    match outcome {
        None => {
            let _ = msg_tx.send(AppMsg::RemoteAgentNotice(format!("{} cancelled", tag)));
        }
        Some(stop) => {
            if !is_ai_delegate {
                let _ = post_agent_event(
                    &http,
                    &events_url,
                    &auth,
                    serde_json::json!({
                        "type": "meta",
                        "task_id": task.task_id,
                        "model": agent.config.model,
                        "thinking": agent.config.thinking,
                        "tokens_in": agent.tokens_in,
                        "tokens_out": agent.tokens_out,
                        "context_tokens": agent.context_tokens(),
                        "context_window": agent.config.context_window,
                        "steps": agent.step_count(),
                        "tool_calls": agent.tool_call_count(),
                        "duration_ms": elapsed_ms
                    }),
                )
                .await;
            }
            match stop {
                StopReason::FinalAnswer(ans) => {
                    let _ = post_agent_event(
                        &http,
                        &events_url,
                        &auth,
                        serde_json::json!({
                            "type": "done",
                            "task_id": task.task_id,
                            "final_text": ans
                        }),
                    )
                    .await;
                    let _ = msg_tx.send(AppMsg::RemoteAgentNotice(format!(
                        "{} done ({:.1}s)",
                        tag, elapsed_s
                    )));
                }
                StopReason::Error(err) => {
                    let _ = post_agent_event(
                        &http,
                        &events_url,
                        &auth,
                        serde_json::json!({
                            "type": "error",
                            "task_id": task.task_id,
                            "message": err
                        }),
                    )
                    .await;
                    let _ =
                        msg_tx.send(AppMsg::RemoteAgentNotice(format!("{} error: {}", tag, err)));
                }
                other => {
                    let msg = format!("{:?}", other);
                    let _ = post_agent_event(
                        &http,
                        &events_url,
                        &auth,
                        serde_json::json!({
                            "type": "error",
                            "task_id": task.task_id,
                            "message": msg
                        }),
                    )
                    .await;
                    let _ = msg_tx.send(AppMsg::RemoteAgentNotice(format!(
                        "{} stopped: {}",
                        tag, msg
                    )));
                }
            }
        }
    }

    {
        let mut guard = active_slot.lock().await;
        if guard.as_ref().is_some_and(|(id, _)| id == &task.task_id) {
            guard.take();
        }
    }
    let _ = msg_tx.send(AppMsg::RemoteAgentTaskEnded(task.task_id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_remote_agent_config_forces_allowlist() {
        let mut base = RuneConfig::default();
        base.policy.mode = "confirm".to_string();
        let r1 = build_remote_agent_config(&base, "m1", "high");
        assert_eq!(r1.policy.mode, "allowlist");
        assert_eq!(r1.model, "m1");
        assert_eq!(r1.thinking.as_deref(), Some("high"));

        base.policy.mode = "unrestricted".to_string();
        let r2 = build_remote_agent_config(&base, "m2", "off");
        assert_eq!(r2.policy.mode, "allowlist");
    }

    #[test]
    fn test_sse_frame_parser_agent_events() {
        let mut parser = SseFrameParser::default();
        assert!(parser.push_chunk(": keep-alive\n\n").is_empty());

        let frames1 = parser.push_chunk("event: agent_registered\r\ndata: {\"agent_id\":\"abc\"");
        assert!(frames1.is_empty());
        let frames2 = parser.push_chunk(",\"name\":\"dev\"}\r\n\r\n");
        assert_eq!(frames2.len(), 1);
        assert_eq!(frames2[0].event, "agent_registered");
        assert_eq!(frames2[0].data, r#"{"agent_id":"abc","name":"dev"}"#);

        let frames3 = parser.push_chunk(
            "event: agent_replaced\ndata: {\"type\":\"agent_replaced\"}\n\n\
             event: agent_cancel\ndata: {\"task_id\":\"t1\"}\n\n",
        );
        assert_eq!(frames3.len(), 2);
        assert_eq!(frames3[0].event, "agent_replaced");
        assert_eq!(frames3[1].event, "agent_cancel");
    }

    #[test]
    fn test_backoff_and_terminal_statuses() {
        let mut b = 1;
        let seq: Vec<u64> = (0..7)
            .map(|_| {
                let cur = b;
                b = next_backoff_secs(b);
                cur
            })
            .collect();
        assert_eq!(seq, vec![1, 2, 4, 8, 16, 30, 30]);

        assert!(is_terminal_http_status(StatusCode::UNAUTHORIZED));
        assert!(is_terminal_http_status(StatusCode::FORBIDDEN));
        assert!(is_terminal_http_status(StatusCode::CONFLICT));
        assert!(!is_terminal_http_status(StatusCode::BAD_GATEWAY));
        assert!(!is_terminal_http_status(StatusCode::INTERNAL_SERVER_ERROR));
    }

    #[test]
    fn test_registration_notice_warns_default_deny_and_rw_work_dir() {
        let cfg_empty = RuneConfig::default();
        let n1 = format_registration_notice("devbox", &cfg_empty);
        assert!(n1.contains("Default-Deny"));

        let mut cfg_rw = RuneConfig::default();
        cfg_rw.policy.allowed_tools = vec!["read_file".to_string(), "write_file".to_string()];
        let n2 = format_registration_notice("devbox", &cfg_rw);
        assert!(n2.contains("work_dir is RW by default"));
    }

    #[test]
    fn test_pct_encode_unicode() {
        assert_eq!(pct_encode("Ops/Log 測試"), "Ops%2FLog%20%E6%B8%AC%E8%A9%A6");
    }

    #[test]
    fn test_sse_frame_parser_handles_split_utf8_bytes() {
        let raw = "event: agent_task\r\ndata: {\"prompt\":\"你好世界🚀\"}\r\n\r\n";
        let bytes = raw.as_bytes();
        // Split right inside multi-byte UTF-8 sequence of '你' (3 bytes) and '🚀' (4 bytes)
        let mid_cjk = raw.find('你').unwrap() + 1;
        let mid_emoji = raw.find('🚀').unwrap() + 2;

        let mut parser = SseFrameParser::default();
        assert!(parser.push_bytes(&bytes[..mid_cjk]).is_empty());
        assert!(parser.push_bytes(&bytes[mid_cjk..mid_emoji]).is_empty());
        let frames = parser.push_bytes(&bytes[mid_emoji..]);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].event, "agent_task");
        assert_eq!(frames[0].data, "{\"prompt\":\"你好世界🚀\"}");
    }

    #[test]
    fn test_sync_model_thinking_updates_without_reconnect() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mgr = RemoteAgentManager::new(
            tx,
            std::path::PathBuf::from("/tmp/unused-creds.json"),
            RuneConfig::default(),
        );
        mgr.sync_model_thinking("openrouter/auto", "medium");
        assert_eq!(
            mgr.runtime_model.lock().unwrap().as_str(),
            "openrouter/auto"
        );
        assert_eq!(mgr.runtime_thinking.lock().unwrap().as_str(), "medium");

        mgr.sync_model_thinking("gemini-2.5-pro", "high");
        assert_eq!(mgr.runtime_model.lock().unwrap().as_str(), "gemini-2.5-pro");
        assert_eq!(mgr.runtime_thinking.lock().unwrap().as_str(), "high");
    }

    #[test]
    fn test_build_agent_stream_url_task_timeout_param() {
        let mk = |secs: Option<u64>| ActiveKey {
            server_url: "https://notes.example.com".to_string(),
            notebook: "Rune".to_string(),
            agent: RemoteAgentConfig {
                enabled: true,
                name: "devbox".to_string(),
                allow_others: false,
                allow_ai: true,
                description: None,
                task_timeout_secs: secs,
                roles: Vec::new(),
                allow_peer_delegate: false,
            },
        };

        let url_none = build_agent_stream_url(&mk(None), "ws");
        assert!(!url_none.contains("task_timeout_secs"));

        let url_zero = build_agent_stream_url(&mk(Some(0)), "ws");
        assert!(url_zero.ends_with("&task_timeout_secs=0"));

        let url_custom = build_agent_stream_url(&mk(Some(300)), "ws");
        assert!(url_custom.ends_with("&task_timeout_secs=300"));
    }
}
