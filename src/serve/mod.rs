//! `rune serve` — built-in HTTP + WebSocket server for the Rune WebUI.
//!
//! Architecture:
//!   - axum HTTP server on configurable port (default 9527)
//!   - Static files embedded via rust-embed (HTML/JS/CSS)
//!   - SSE endpoint for server→client push + REST API for client→server
//!   - Token auth required for non-localhost connections

pub mod admin_config;
pub mod api;
pub mod cron;
pub mod db;
#[cfg(feature = "line")]
pub mod line;
pub mod oauth;
pub mod oauth_pkce;
pub mod persona;
mod static_files;
pub mod swarm_store;
pub mod timezone;
pub use db::ChatDb;
pub use oauth::AuthenticatedUser;

use crate::config::RuneConfig;
use crate::provider::ModelInfo;
use crate::serve::api::NoteRoom;
use axum::{
    extract::{ConnectInfo, State},
    http::{header, StatusCode},
    middleware as axum_mw,
    response::{Html, IntoResponse},
    routing::{delete, get, patch, post, put},
    Router,
};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};
use tracing::{info, warn};

pub use crate::config::data_dir;

/// Get the markdown directory for a session: ~/.rune/notes/<session>/markdown/
pub fn note_markdown_dir(session: &str) -> PathBuf {
    data_dir().join("notes").join(session).join("markdown")
}

/// Get the cron directory for a session: ~/.rune/notes/<session>/cron/
pub fn note_cron_dir(session: &str) -> PathBuf {
    data_dir().join("notes").join(session).join("cron")
}

/// Format duration in milliseconds to human readable string rounded to seconds with no spaces (e.g. "1m45s", "45s", "1h2m3s", "0s").
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ((ms as f64) / 1000.0).round() as u64;
    if total_secs == 0 {
        return "0s".to_string();
    }
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;

    let mut res = String::new();
    if hours > 0 {
        res.push_str(&format!("{}h", hours));
    }
    if minutes > 0 {
        res.push_str(&format!("{}m", minutes));
    }
    if seconds > 0 || res.is_empty() {
        res.push_str(&format!("{}s", seconds));
    }
    res
}

/// CLI sandbox mount overrides preserved across config hot-reloads.
#[derive(Clone, Default, Debug)]
pub struct MountOverrides {
    pub mount_home: Option<String>,
    pub mount_rw: Vec<String>,
    pub mount_ro: Vec<String>,
}

/// Runtime metadata for config file persistence, first-run setup, and reload.
pub struct ConfigMeta {
    pub config_path: PathBuf,
    pub needs_setup: std::sync::atomic::AtomicBool,
    pub setup_token: Option<String>,
    pub bind_is_loopback: bool,
    pub mount_overrides: MountOverrides,
}

impl Default for ConfigMeta {
    fn default() -> Self {
        Self {
            config_path: data_dir().join("rune.toml"),
            needs_setup: std::sync::atomic::AtomicBool::new(false),
            setup_token: None,
            bind_is_loopback: true,
            mount_overrides: MountOverrides::default(),
        }
    }
}

/// Extract the hostname portion of an HTTP `Host` header (stripping optional `:port` and IPv6 brackets).
fn extract_host_name(host: &str) -> &str {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(host)
    } else {
        host.split(':').next().unwrap_or(host)
    }
}

/// Returns true if an incoming request during initial setup requires the one-time console setup token.
/// Required whenever bound to a non-loopback address OR accessed through a reverse proxy / non-localhost Host
/// (e.g., Tailscale Serve, Nginx, Caddy).
pub fn request_requires_setup_token(state: &ServerState, headers: &axum::http::HeaderMap) -> bool {
    if !state.needs_setup() || state.config_meta.setup_token.is_none() {
        return false;
    }
    if !state.config_meta.bind_is_loopback {
        return true;
    }
    for proxy_hdr in [
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
        "forwarded",
    ] {
        if headers.contains_key(proxy_hdr) {
            return true;
        }
    }
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let name = extract_host_name(host).to_ascii_lowercase();
        if !matches!(name.as_str(), "localhost" | "127.0.0.1" | "::1") {
            return true;
        }
    }
    false
}

/// Shared server state.
#[derive(Clone)]
pub struct ServerState {
    pub config: Arc<std::sync::RwLock<RuneConfig>>,
    pub config_meta: Arc<ConfigMeta>,
    /// GitHub OAuth session store.
    pub sessions: oauth::SessionStore,
    /// All markdown files: filename → content.
    pub files: Arc<RwLock<std::collections::HashMap<String, String>>>,
    /// Currently active filename shown in the editor.
    pub active_file: Arc<RwLock<String>>,
    /// All available models (parsed from config.model by comma).
    pub models: Arc<RwLock<Vec<ModelInfo>>>,
    /// Per-note rooms: isolated SSE channel + model + cancel token per note.
    pub rooms: Arc<RwLock<HashMap<String, Arc<NoteRoom>>>>,
    /// Global default model (used when a note has no per-note override).
    pub global_default_model: Arc<RwLock<String>>,
    /// Broadcast to ADMIN clients only (approval requests).
    pub admin_broadcast_tx: broadcast::Sender<String>,
    pub chat_db: ChatDb,
    /// Base data directory (default: ~/.rune). Injectable for testing.
    pub data_dir: PathBuf,
    /// Legacy MCP protocol session store (2025-03-26 ~ 2025-11-25 Streamable HTTP compat).
    pub mcp_sessions: crate::mcp::mcp_session::McpSessionStore,
    /// Provider registry for LLM chat and usage tracking.
    pub provider_registry: Arc<tokio::sync::RwLock<crate::provider::ProviderRegistry>>,
    /// OAuth 2.1 PKCE authorization code store.
    pub oauth_codes: crate::serve::oauth_pkce::AuthCodeStore,
    /// OAuth 2.1 PKCE access token store.
    pub oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore,
    /// Resolved third-party OAuth/OIDC providers keyed by provider name.
    pub oauth_providers: Arc<RwLock<HashMap<String, crate::serve::oauth::ResolvedOAuthProvider>>>,
    /// Currently executing cron jobs (job_id set) to prevent concurrent duplicate execution.
    pub running_cron_jobs: Arc<tokio::sync::RwLock<std::collections::HashSet<String>>>,
    /// Concurrency limiter for full-text markdown note searches.
    pub search_semaphore: Arc<tokio::sync::Semaphore>,
}

impl ServerState {
    /// Snapshot the current runtime configuration.
    pub fn config_snapshot(&self) -> RuneConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether the server is awaiting first-run Web UI setup (no `rune.toml` existed at startup).
    pub fn needs_setup(&self) -> bool {
        self.config_meta
            .needs_setup
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Reload configuration from `self.config_meta.config_path`, re-applying CLI mount
    /// overrides and refreshing provider registry, models, and third-party OAuth providers.
    pub async fn reload_config(&self) -> Result<admin_config::ReloadResult, String> {
        let mut new_cfg = crate::config::load_without_clap_from_file(&self.config_meta.config_path)
            .map_err(|e| format!("Failed to load config: {}", e))?;

        crate::config::apply_mount_flags(
            &mut new_cfg.policy,
            self.config_meta.mount_overrides.mount_home.as_deref(),
            &self.config_meta.mount_overrides.mount_rw,
            &self.config_meta.mount_overrides.mount_ro,
        );

        let old_cfg = self.config_snapshot();
        let restart_required =
            old_cfg.notes.port != new_cfg.notes.port || old_cfg.notes.bind != new_cfg.notes.bind;

        let (models, first_model, registry) = discover_models_and_registry(&new_cfg).await;
        let models_count = models.len();

        let resolved_oauth = oauth::resolve_oauth_providers(&new_cfg.notes.oauth).await;
        let oauth_map: HashMap<String, oauth::ResolvedOAuthProvider> = resolved_oauth
            .into_iter()
            .map(|p| (p.name.clone(), p))
            .collect();

        {
            let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
            *guard = new_cfg;
        }
        *self.provider_registry.write().await = registry;
        *self.models.write().await = models.clone();
        *self.global_default_model.write().await = first_model;
        *self.oauth_providers.write().await = oauth_map;
        self.config_meta
            .needs_setup
            .store(false, std::sync::atomic::Ordering::SeqCst);

        // Broadcast updated model list to all connected rooms
        let rooms = self.rooms.read().await;
        for (_, room) in rooms.iter() {
            let model_entries: Vec<crate::serve::api::ModelListEntry> = models
                .iter()
                .map(|m| crate::serve::api::ModelListEntry {
                    id: m.id.clone(),
                    provider: m.provider.clone(),
                    context_window: m.context_window,
                    reasoning_efforts: m.reasoning_efforts.clone(),
                })
                .collect();
            let active = self.effective_model(&room.note_id).await;
            let thinking = self
                .effective_thinking(&room.note_id)
                .await
                .unwrap_or_else(|| "off".to_string());
            let usage = self.provider_registry.read().await.usage();
            let msg = crate::serve::api::SseMsg::ModelList {
                models: model_entries,
                active,
                thinking,
                usage,
            };
            crate::serve::api::broadcast_to_room(room, &msg);
        }

        Ok(admin_config::ReloadResult {
            restart_required,
            models_count,
        })
    }

    /// Returns the markdown directory for a given note session.
    pub fn note_markdown_dir(&self, session: &str) -> PathBuf {
        self.data_dir.join("notes").join(session).join("markdown")
    }

    /// Returns the cron logs directory for a given note session.
    pub fn note_cron_dir(&self, session: &str) -> PathBuf {
        self.data_dir.join("notes").join(session).join("cron")
    }

    /// Returns the append-only Swarm JSONL directory for a given note.
    pub fn note_swarms_dir(&self, session: &str) -> PathBuf {
        self.data_dir.join("notes").join(session).join("swarms")
    }

    /// Get existing room or lazy-create one for the given note_id.
    /// Uses double-checked locking: read first, write only on miss.
    pub async fn get_or_create_room(&self, note_id: &str) -> Arc<NoteRoom> {
        // Fast path: read lock
        {
            let rooms = self.rooms.read().await;
            if let Some(room) = rooms.get(note_id) {
                return Arc::clone(room);
            }
        }
        // Slow path: write lock, re-check
        let mut rooms = self.rooms.write().await;
        if let Some(room) = rooms.get(note_id) {
            return Arc::clone(room);
        }
        let room = Arc::new(NoteRoom::new(note_id.to_string()));
        room.swarm_store
            .write()
            .await
            .set_dir(self.note_swarms_dir(note_id));
        // Load persisted model_override from DB (fallback to None = global default)
        if let Some(model) = self.chat_db.get_note_model(note_id) {
            *room.model_override.write().await = Some(model);
        }
        // Load persisted thinking_override from DB
        if let Some(thinking) = self.chat_db.get_note_thinking(note_id) {
            *room.thinking_override.write().await = Some(thinking);
        }
        rooms.insert(note_id.to_string(), Arc::clone(&room));
        room
    }

    /// Effective model for a note: per-note override if set and allowed, else global default.
    pub async fn effective_model(&self, note_id: &str) -> String {
        let room = self.get_or_create_room(note_id).await;
        let override_model = room.model_override.read().await;
        let models = self.models.read().await;
        if let Some(ref m) = *override_model {
            if !m.is_empty() && (models.is_empty() || models.iter().any(|model| model.id == *m)) {
                return m.clone();
            }
        }
        self.global_default_model.read().await.clone()
    }

    /// Effective thinking for a note: per-note override if set, else config.thinking, or "low" for openrouter/auto.
    pub async fn effective_thinking(&self, note_id: &str) -> Option<String> {
        let room = self.get_or_create_room(note_id).await;
        let override_val = room.thinking_override.read().await;
        if let Some(ref t) = *override_val {
            return Some(t.clone());
        }
        if let Some(ref t) = self.config_snapshot().thinking {
            return Some(t.clone());
        }
        let effective_model = self.effective_model(note_id).await;
        if effective_model.starts_with("openrouter/auto") {
            return Some("low".to_string());
        }
        None
    }

    /// Effective model for a specific session: per-session override if set and allowed, else note-level effective model.
    pub async fn effective_model_for_session(&self, note_id: &str, session_id: &str) -> String {
        if let Some((Some(model), _)) = self
            .chat_db
            .get_session_meta_async(note_id.to_string(), session_id.to_string())
            .await
        {
            let models = self.models.read().await;
            if !model.is_empty() && (models.is_empty() || models.iter().any(|m| m.id == model)) {
                return model;
            }
        }
        self.effective_model(note_id).await
    }

    /// Effective thinking for a specific session: per-session override if set, else note-level effective thinking.
    pub async fn effective_thinking_for_session(
        &self,
        note_id: &str,
        session_id: &str,
    ) -> Option<String> {
        if let Some((_, Some(thinking))) = self
            .chat_db
            .get_session_meta_async(note_id.to_string(), session_id.to_string())
            .await
        {
            if !thinking.is_empty() {
                return Some(thinking);
            }
        }
        self.effective_thinking(note_id).await
    }
}

/// Options for `rune serve`.
pub struct NotesOptions {
    pub port: u16,
    pub bind: IpAddr,
    pub config_path: PathBuf,
    pub mount_overrides: MountOverrides,
}

impl Default for NotesOptions {
    fn default() -> Self {
        Self {
            port: 9527,
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            config_path: data_dir().join("rune.toml"),
            mount_overrides: MountOverrides::default(),
        }
    }
}

async fn auto_detect_openrouter_model() -> String {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap_or_default();
    if let Ok(resp) = client
        .get("https://openrouter.ai/api/v1/models")
        .send()
        .await
    {
        #[derive(serde::Deserialize)]
        struct TempResponse {
            data: Vec<TempModel>,
        }
        #[derive(serde::Deserialize)]
        struct TempModel {
            id: String,
        }
        if let Ok(body) = resp.json::<TempResponse>().await {
            let model_ids: Vec<String> = body.data.into_iter().map(|m| m.id).collect();
            let model_set: std::collections::HashSet<String> = model_ids.iter().cloned().collect();
            let mut filtered = Vec::new();
            for m in &model_ids {
                if !m.ends_with(":free") {
                    let free = format!("{}:free", m);
                    if model_set.contains(&free) {
                        filtered.push(m.clone());
                    }
                }
            }
            filtered.sort();
            if let Some(pos) = filtered.iter().position(|m| m == "openrouter/auto") {
                let auto = filtered.remove(pos);
                filtered.insert(0, auto);
            } else {
                filtered.insert(0, "openrouter/auto".to_string());
            }
            if let Some(first) = filtered.first() {
                return first.clone();
            }
        }
    }
    // Fallback if network fails
    "openrouter/auto".to_string()
}

/// Build the provider registry and discover/enrich available models from `config`.
async fn discover_models_and_registry(
    config: &RuneConfig,
) -> (Vec<ModelInfo>, String, crate::provider::ProviderRegistry) {
    let serve_model = if let Some(ref m) = config.notes.model {
        if m.is_empty() {
            auto_detect_openrouter_model().await
        } else {
            m.clone()
        }
    } else {
        auto_detect_openrouter_model().await
    };

    let default_reasoning_efforts: Vec<String> = {
        let is_custom_openai = !matches!(
            config.provider.as_deref(),
            Some("openrouter") | Some("gemini") | Some("anthropic") | Some("github-copilot")
        ) && config
            .base_url
            .as_ref()
            .map(|u| !u.is_empty() && !u.contains("api.openai.com") && !u.contains("openrouter.ai"))
            .unwrap_or(false);
        if is_custom_openai {
            vec![
                "none".to_string(),
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
            ]
        } else {
            vec![]
        }
    };

    let mut models: Vec<ModelInfo> = if config
        .notes
        .model
        .as_ref()
        .map(|m| m.trim().is_empty())
        .unwrap_or(true)
    {
        Vec::new()
    } else {
        serve_model
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|id| {
                let reasoning_efforts = if id.starts_with("openrouter/auto") {
                    vec![
                        "low".to_string(),
                        "medium".to_string(),
                        "high".to_string(),
                        "xhigh".to_string(),
                        "max".to_string(),
                    ]
                } else {
                    default_reasoning_efforts.clone()
                };
                ModelInfo {
                    id,
                    provider: None,
                    context_window: None,
                    reasoning_efforts,
                    supported_endpoints: vec![],
                }
            })
            .collect()
    };

    let mut config_for_discovery = config.clone();
    config_for_discovery.model = serve_model.clone();
    let initial_registry = match crate::serve::api::build_provider_pub(&config_for_discovery) {
        Ok(registry) => {
            match registry.list_models().await {
                Ok(discovered) if !discovered.is_empty() => {
                    if models.is_empty() {
                        eprintln!("  ✓ Discovered {} models from provider", discovered.len());
                        models = discovered;
                    } else {
                        let fallback_efforts = discovered[0].reasoning_efforts.clone();
                        for model in &mut models {
                            if let Some(found) = discovered.iter().find(|d| d.id == model.id) {
                                model.reasoning_efforts = found.reasoning_efforts.clone();
                                model.context_window = found.context_window;
                                model.provider = found.provider.clone();
                                model.supported_endpoints = found.supported_endpoints.clone();
                            } else if !fallback_efforts.is_empty() {
                                model.reasoning_efforts = fallback_efforts.clone();
                            }
                            if model.provider.is_none() {
                                model.provider = discovered
                                    .first()
                                    .and_then(|d| d.provider.clone())
                                    .or_else(|| config.provider.clone());
                            }
                        }
                    }
                }
                Ok(_) => {
                    if models.is_empty() {
                        eprintln!("  ⚠ Provider returned no models, using default");
                        let fallback_efforts = if serve_model.starts_with("openrouter/auto") {
                            vec![
                                "low".to_string(),
                                "medium".to_string(),
                                "high".to_string(),
                                "xhigh".to_string(),
                                "max".to_string(),
                            ]
                        } else {
                            vec![]
                        };
                        models = vec![ModelInfo {
                            id: serve_model.clone(),
                            provider: None,
                            context_window: None,
                            reasoning_efforts: fallback_efforts,
                            supported_endpoints: vec![],
                        }];
                    }
                }
                Err(e) => {
                    if models.is_empty() {
                        eprintln!("  ⚠ Failed to discover models: {}", e);
                        let fallback_efforts = if serve_model.starts_with("openrouter/auto") {
                            vec![
                                "low".to_string(),
                                "medium".to_string(),
                                "high".to_string(),
                                "xhigh".to_string(),
                                "max".to_string(),
                            ]
                        } else {
                            vec![]
                        };
                        models = vec![ModelInfo {
                            id: serve_model.clone(),
                            provider: None,
                            context_window: None,
                            reasoning_efforts: fallback_efforts,
                            supported_endpoints: vec![],
                        }];
                    }
                }
            }
            registry
        }
        Err(e) => {
            if models.is_empty() {
                eprintln!("  ⚠ Cannot build provider for model discovery: {}", e);
                let fallback_efforts = if serve_model.starts_with("openrouter/auto") {
                    vec![
                        "low".to_string(),
                        "medium".to_string(),
                        "high".to_string(),
                        "xhigh".to_string(),
                        "max".to_string(),
                    ]
                } else {
                    vec![]
                };
                models = vec![ModelInfo {
                    id: serve_model.clone(),
                    provider: None,
                    context_window: None,
                    reasoning_efforts: fallback_efforts,
                    supported_endpoints: vec![],
                }];
            }
            crate::serve::api::build_provider_pub(config)
                .unwrap_or_else(|_| crate::provider::ProviderRegistry::new())
        }
    };

    let first_model = models
        .first()
        .map(|m| m.id.clone())
        .unwrap_or_else(|| serve_model.clone());

    (models, first_model, initial_registry)
}

/// Start the serve mode.
pub async fn run(config: RuneConfig, opts: NotesOptions) {
    // GitHub OAuth replaces token auth — no early token check needed.

    // Files are loaded per-session on client connect/switch; start empty
    let initial_files = std::collections::HashMap::new();

    let (admin_broadcast_tx, _) = broadcast::channel(64);

    let db_path = data_dir().join("chat.db");
    let chat_db = ChatDb::open_lazy(&db_path).unwrap_or_else(|e| {
        eprintln!("warning: failed to open chat db: {}", e);
        // Fallback: pure in-memory without deferred path
        ChatDb::open(std::path::Path::new(":memory:")).expect("in-memory db failed")
    });

    // Auto-discover notes: scan ~/.rune/notes/ and register any missing sessions.
    // Only register if markdown/ subdirectory exists and contains at least one file.
    {
        let notes_root = data_dir().join("notes");
        if let Ok(entries) = std::fs::read_dir(&notes_root) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let note_id = entry.file_name().to_string_lossy().to_string();
                    let md_dir = entry.path().join("markdown");
                    let has_files = std::fs::read_dir(&md_dir)
                        .map(|mut rd| rd.next().is_some())
                        .unwrap_or(false);
                    if has_files {
                        let _ = chat_db.create_note(&note_id, &note_id, None);
                    }
                }
            }
        }
        // Persist DB to disk if any notes were discovered
        let _ = chat_db.ensure_persistent();
    }

    let needs_setup = !opts.config_path.exists();
    let setup_token = if needs_setup {
        Some(oauth::generate_session_id())
    } else {
        None
    };

    let (models, first_model, initial_registry) = if needs_setup {
        (
            Vec::new(),
            String::new(),
            crate::provider::ProviderRegistry::new(),
        )
    } else {
        discover_models_and_registry(&config).await
    };

    let provider_registry = Arc::new(tokio::sync::RwLock::new(initial_registry));
    let resolved_oauth = oauth::resolve_oauth_providers(&config.notes.oauth).await;
    let oauth_providers = resolved_oauth
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect::<HashMap<_, _>>();

    let state = ServerState {
        config: Arc::new(std::sync::RwLock::new(config.clone())),
        config_meta: Arc::new(ConfigMeta {
            config_path: opts.config_path.clone(),
            needs_setup: std::sync::atomic::AtomicBool::new(needs_setup),
            setup_token: setup_token.clone(),
            bind_is_loopback: opts.bind.is_loopback(),
            mount_overrides: opts.mount_overrides.clone(),
        }),
        sessions: oauth::SessionStore::new_with_db(Some(chat_db.clone())),
        files: Arc::new(RwLock::new(initial_files)),
        active_file: Arc::new(RwLock::new(String::new())),
        models: Arc::new(RwLock::new(models)),
        rooms: Arc::new(RwLock::new(HashMap::new())),
        global_default_model: Arc::new(RwLock::new(first_model)),
        admin_broadcast_tx,
        chat_db: chat_db.clone(),
        data_dir: data_dir(),
        oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
        oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new_with_db(Some(chat_db.clone())),
        oauth_providers: Arc::new(RwLock::new(oauth_providers)),
        mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
        provider_registry,
        running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
        search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
    };

    // Session sweep (every 5 minutes, removes expired sessions)
    {
        let sessions_clone = state.sessions.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                interval.tick().await;
                sessions_clone.sweep_expired().await;
            }
        });
    }

    // MCP legacy session sweep (every 5 minutes, removes expired legacy MCP sessions)
    {
        let mcp_sessions_clone = state.mcp_sessions.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                interval.tick().await;
                mcp_sessions_clone.sweep_expired().await;
            }
        });
    }

    // OAuth PKCE sweep (every 5 minutes)
    {
        let oauth_codes_clone = state.oauth_codes.clone();
        let oauth_tokens_clone = state.oauth_tokens.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(300));
            loop {
                interval.tick().await;
                oauth_codes_clone.sweep_expired().await;
                oauth_tokens_clone.sweep_expired().await;
            }
        });
    }

    // Background model refresh (every 30 minutes, only when notes model is not explicitly configured)
    {
        let state_clone = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1800));
            interval.tick().await; // skip first immediate tick
            loop {
                interval.tick().await;
                let current_cfg = state_clone.config_snapshot();
                let has_configured_notes_model = current_cfg
                    .notes
                    .model
                    .as_ref()
                    .map(|m| !m.trim().is_empty())
                    .unwrap_or(false);
                if has_configured_notes_model || state_clone.needs_setup() {
                    continue;
                }
                if let Ok(registry) = crate::serve::api::build_provider_pub(&current_cfg) {
                    if let Ok(new_models) = registry.list_models().await {
                        if !new_models.is_empty() {
                            eprintln!("  ✓ Model refresh: {} models discovered", new_models.len());
                            *state_clone.models.write().await = new_models.clone();
                            // Broadcast updated model list to all connected rooms
                            let updated_models = state_clone.models.read().await.clone();
                            let rooms = state_clone.rooms.read().await;
                            for (_, room) in rooms.iter() {
                                let model_entries: Vec<crate::serve::api::ModelListEntry> =
                                    updated_models
                                        .iter()
                                        .map(|m| crate::serve::api::ModelListEntry {
                                            id: m.id.clone(),
                                            provider: m.provider.clone(),
                                            context_window: m.context_window,
                                            reasoning_efforts: m.reasoning_efforts.clone(),
                                        })
                                        .collect();
                                let active = state_clone.effective_model(&room.note_id).await;
                                let thinking = state_clone
                                    .effective_thinking(&room.note_id)
                                    .await
                                    .unwrap_or_else(|| "off".to_string());
                                let usage = state_clone.provider_registry.read().await.usage();
                                let msg = crate::serve::api::SseMsg::ModelList {
                                    models: model_entries,
                                    active,
                                    thinking,
                                    usage,
                                };
                                crate::serve::api::broadcast_to_room(room, &msg);
                            }
                        }
                    }
                }
            }
        });
    }

    // Auth middleware — accepts either a `rune_sid` session cookie (browser
    // WebUI) or an `Authorization: Bearer <access_token>` header (OAuth 2.1
    // PKCE clients such as the browser extension / CLI tools). Cookie is
    // tried first since it's the common case; Bearer is the fallback.
    async fn auth_middleware(
        axum::extract::State(state): axum::extract::State<ServerState>,
        ConnectInfo(_addr): ConnectInfo<SocketAddr>,
        mut req: axum::http::Request<axum::body::Body>,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        // 1. Try session cookie first.
        let sid = crate::serve::oauth::get_cookie(req.headers(), "rune_sid");
        let cookie_session = match sid {
            Some(ref id) => state.sessions.get(id).await,
            None => None,
        };

        // 2. Fall back to `Authorization: Bearer <token>` against the OAuth
        //    access token store (issued via /oauth/token, PKCE-verified).
        let bearer_token = if cookie_session.is_none() {
            req.headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        let bearer_token_entry = match bearer_token {
            Some(token) => state.oauth_tokens.get(&token).await,
            None => None,
        };

        let (is_admin, is_guest, login) = match (&cookie_session, &bearer_token_entry) {
            (Some(s), _) => (s.is_admin(), s.is_guest(), s.login.clone()),
            (None, Some(token_info)) => (
                token_info.role == crate::serve::oauth::Role::Admin,
                token_info.role == crate::serve::oauth::Role::Guest,
                if token_info.login.is_empty() {
                    "user".to_string()
                } else {
                    token_info.login.clone()
                },
            ),
            (None, None) => {
                let body = axum::Json(
                    serde_json::json!({"ok": false, "error": "Authentication required"}),
                );
                return (StatusCode::UNAUTHORIZED, body).into_response();
            }
        };

        let authenticated_role = if is_admin {
            crate::serve::oauth::Role::Admin
        } else if is_guest {
            crate::serve::oauth::Role::Guest
        } else {
            crate::serve::oauth::Role::User
        };

        req.extensions_mut().insert(AuthenticatedUser {
            login,
            role: authenticated_role,
        });

        // Guest: block all mutations (only allow GET and session selection)
        if is_guest && req.method() != axum::http::Method::GET {
            let path = req.uri().path().to_string();
            let is_session_put = path == "/api/session" && req.method() == axum::http::Method::PUT;
            if !is_session_put {
                let body = axum::Json(
                    serde_json::json!({"ok": false, "error": "Guest access is read-only"}),
                );
                return (StatusCode::FORBIDDEN, body).into_response();
            }
        }

        // Admin-only endpoints: note create/delete, note patch (rename/model/visibility), file patch (visibility/rename), system prompt PUT, persona init, cron jobs
        if !is_admin && is_admin_only_mutation(req.uri().path(), req.method()) {
            let body =
                axum::Json(serde_json::json!({"ok": false, "error": "Admin privileges required"}));
            return (StatusCode::FORBIDDEN, body).into_response();
        }
        next.run(req).await
    }

    // API routes with auth middleware
    let api_routes = Router::new()
        // Notes
        .route(
            "/api/notes",
            get(api::notes_list_json_handler).post(api::note_create_handler),
        )
        .route("/api/notes/search", get(api::notes_search_handler))
        .route(
            "/api/notes/{note}",
            patch(api::note_patch_handler).delete(api::note_delete_handler),
        )
        .route(
            "/api/notes/{note}/files",
            get(api::files_list_handler).post(api::file_create_handler),
        )
        .route(
            "/api/notes/{note}/files/{file}",
            get(api::file_get_handler)
                .put(api::file_update_handler)
                .patch(api::file_patch_handler)
                .delete(api::file_delete_handler),
        )
        .route(
            "/api/notes/{note}/system-prompt",
            get(api::system_prompt_get_handler).put(api::system_prompt_handler),
        )
        // Persona Files
        .route(
            "/api/notes/{note}/persona/init",
            post(api::persona_init_handler),
        )
        .route(
            "/api/notes/{note}/persona/status",
            get(api::persona_status_handler),
        )
        // Remote Agents
        .route(
            "/api/notes/{note}/agents/stream",
            get(api::remote_agent_stream_handler),
        )
        .route(
            "/api/notes/{note}/agents/{agent_id}/events",
            post(api::remote_agent_events_handler),
        )
        .route(
            "/api/notes/{note}/agents/{agent_id}/peer-delegate",
            post(api::remote_agent_peer_delegate_handler),
        )
        .route(
            "/api/notes/{note}/agents/{name}/queue/{task_id}",
            axum::routing::delete(api::remote_agent_queue_cancel_handler),
        )
        // Swarm Message Board
        .route(
            "/api/notes/{note}/swarms",
            get(api::swarms_list_handler).post(api::swarms_create_handler),
        )
        .route(
            "/api/notes/{note}/swarms/{swarm_id}/cancel",
            post(api::swarm_cancel_handler),
        )
        .route(
            "/api/notes/{note}/swarms/{swarm_id}/export",
            post(api::swarm_export_handler),
        )
        .route(
            "/api/notes/{note}/swarms/{swarm_id}/messages",
            get(api::swarm_messages_get_handler).post(api::swarm_messages_post_handler),
        )
        .route(
            "/api/notes/{note}/swarms/{swarm_id}/tasks",
            get(api::swarm_tasks_list_handler),
        )
        .route(
            "/api/notes/{note}/swarms/{swarm_id}/tasks/{task_id}/cancel",
            post(api::swarm_task_cancel_handler),
        )
        // Scheduled Jobs (Cron)
        .route(
            "/api/notes/{note}/jobs",
            get(api::cron_jobs_list_handler).post(api::cron_job_create_handler),
        )
        .route(
            "/api/notes/{note}/jobs/{job_id}",
            get(api::cron_job_get_handler)
                .put(api::cron_job_update_handler)
                .delete(api::cron_job_delete_handler),
        )
        .route(
            "/api/notes/{note}/jobs/{job_id}/logs",
            get(api::cron_job_logs_handler),
        )
        .route(
            "/api/notes/{note}/jobs/{job_id}/run",
            post(api::cron_job_run_handler),
        )
        // Session (active note/file for SSE stream & session config)
        .route("/api/session", put(api::session_handler))
        .route(
            "/api/notes/{note}/session/config",
            post(api::session_config_handler),
        )
        // Chat
        .route(
            "/api/chat",
            post(api::chat_handler).delete(api::chat_cancel_handler),
        )
        .route(
            "/api/chat/session/rename",
            post(api::session_rename_handler),
        )
        .route("/api/chat/archive", post(api::archive_handler))
        .route("/api/chat/restore", post(api::restore_handler))
        .route("/api/chat/search", post(api::search_handler))
        // Goal
        .route(
            "/api/goal",
            put(api::goal_set_handler).delete(api::goal_clear_handler),
        )
        // Tool callbacks
        .route("/api/approval", post(api::approval_handler))
        .route("/api/dirs", get(api::dir_browse_handler))
        .route("/api/skills", get(api::skills_handler))
        // Admin configuration & hot-reload
        .route(
            "/api/admin/config",
            get(admin_config::admin_config_get_handler).put(admin_config::admin_config_put_handler),
        )
        .route(
            "/api/admin/config/reload",
            post(admin_config::admin_config_reload_handler),
        )
        .route(
            "/api/admin/copilot/start",
            post(admin_config::admin_copilot_start_handler),
        )
        .route(
            "/api/admin/copilot/poll",
            post(admin_config::admin_copilot_poll_handler),
        )
        .route(
            "/api/admin/models",
            post(admin_config::admin_models_handler),
        )
        .layer(axum_mw::from_fn_with_state(state.clone(), auth_middleware));

    async fn cors_middleware(
        req: axum::http::Request<axum::body::Body>,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        let is_options = req.method() == axum::http::Method::OPTIONS;
        let mut response = if is_options {
            StatusCode::NO_CONTENT.into_response()
        } else {
            next.run(req).await
        };

        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header::HeaderValue::from_static("*"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::HeaderValue::from_static("GET, POST, OPTIONS, DELETE, PUT, PATCH"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            header::HeaderValue::from_static("*"),
        );
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            header::HeaderValue::from_static("*"),
        );

        response
    }

    // Static + SSE routes (SSE has its own auth logic inside the handler)
    let app = Router::new()
        .route("/", get(login_handler))
        .route("/api/events", get(api::events_handler))
        .route("/api/me", get(api::me_handler))
        .route("/api/usage", get(api::usage_handler))
        .route("/api/auth/config", get(oauth::auth_config_handler))
        .route(
            "/api/setup/complete",
            post(admin_config::setup_complete_handler),
        )
        .route(
            "/api/setup/verify-token",
            post(admin_config::setup_verify_token_handler),
        )
        .route(
            "/api/setup/models",
            post(admin_config::setup_models_handler),
        )
        .route(
            "/api/setup/copilot/start",
            post(admin_config::setup_copilot_start_handler),
        )
        .route(
            "/api/setup/copilot/poll",
            post(admin_config::setup_copilot_poll_handler),
        )
        .route("/auth/github", get(oauth::oauth_start_handler))
        .route("/auth/github/callback", get(oauth::oauth_callback_handler))
        .route(
            "/auth/oauth/{name}",
            get(oauth::oauth_generic_start_handler),
        )
        .route(
            "/auth/oauth/{name}/callback",
            get(oauth::oauth_generic_callback_handler),
        )
        .route("/auth/local", post(oauth::local_login_handler))
        .route("/auth/logout", get(oauth::logout_handler))
        .route("/auth/denied", get(oauth::denied_handler))
        .route("/favicon.ico", get(favicon_handler))
        .route("/favicon.svg", get(favicon_handler))
        .route("/assets/{*path}", get(static_handler))
        .route("/assets-bin/{*path}", get(binary_asset_handler))
        // SPA routes — authenticated editor (client-side routing handles note/file within)
        .route("/edit", get(index_handler))
        .route("/edit/", get(index_handler))
        .route("/edit/{note}", get(index_handler))
        .route("/edit/{note}/", get(index_handler))
        .route("/edit/{note}/{file}", get(index_handler))
        // Public (no-auth) routes
        .route("/notes", get(api::public_notes_list_handler))
        .route("/notes/", get(api::public_notes_list_handler))
        .route("/notes/{note}", get(api::public_note_index_handler))
        .route("/notes/{note}/", get(api::public_note_index_handler))
        .route("/notes/{note}/{file}", get(api::public_preview_handler))
        .route("/raw/{note}/{file}", get(api::public_raw_handler))
        .route(
            "/mcp",
            post(crate::mcp::streamable_http::handle_mcp_post)
                .get(crate::mcp::streamable_http::handle_mcp_get)
                .delete(crate::mcp::streamable_http::handle_mcp_delete),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth_pkce::oauth_metadata_handler),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth_pkce::oauth_protected_resource_handler),
        )
        .route("/oauth/authorize", get(oauth_pkce::oauth_authorize_handler))
        .route("/oauth/device", get(oauth_pkce::oauth_device_page_handler))
        .route(
            "/oauth/device/code",
            post(oauth_pkce::oauth_device_code_handler),
        )
        .route(
            "/oauth/device/approve",
            post(oauth_pkce::oauth_device_approve_handler),
        )
        .route("/oauth/token", post(oauth_pkce::oauth_token_handler))
        .route("/oauth/register", post(oauth_pkce::oauth_register_handler))
        .route("/oauth/revoke", post(oauth_pkce::oauth_revoke_handler));

    #[cfg(feature = "line")]
    let app = app.route(
        "/webhook/line/{nickname}",
        post(line::line_webhook_named_handler),
    );

    async fn setup_guard_middleware(
        State(state): State<ServerState>,
        req: axum::http::Request<axum::body::Body>,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        if !state.needs_setup() {
            return next.run(req).await;
        }
        let path = req.uri().path();
        let allowed = path == "/"
            || path == "/api/auth/config"
            || path == "/api/setup/complete"
            || path == "/api/setup/verify-token"
            || path == "/api/setup/models"
            || path == "/api/setup/copilot/start"
            || path == "/api/setup/copilot/poll"
            || path == "/favicon.ico"
            || path == "/favicon.svg"
            || path.starts_with("/assets/")
            || path.starts_with("/assets-bin/");
        if allowed {
            return next.run(req).await;
        }
        if path.starts_with("/api/")
            || path.starts_with("/mcp")
            || path.starts_with("/oauth/")
            || path.starts_with("/.well-known/")
            || path.starts_with("/webhook/")
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({
                    "ok": false,
                    "error": "Initial setup required"
                })),
            )
                .into_response();
        }
        axum::response::Redirect::temporary("/").into_response()
    }

    let app = app
        .merge(api_routes)
        .layer(axum_mw::from_fn_with_state(
            state.clone(),
            setup_guard_middleware,
        ))
        .layer(axum_mw::from_fn(cors_middleware))
        .with_state(state.clone());

    let addr = SocketAddr::new(opts.bind, opts.port);
    info!("Rune notes starting on http://{}", addr);

    println!("  ᚱ Rune Notes → http://{}", addr);
    if needs_setup {
        println!(
            "  ⚙ Initial setup required (no config found at {})",
            opts.config_path.display()
        );
        println!(
            "    Open http://{} in your browser to configure Rune Notes.",
            addr
        );
        if let Some(ref token) = setup_token {
            println!(
                "  🔑 One-time Setup Token (required for non-localhost / proxied access): {}",
                token
            );
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
    }
    #[cfg(feature = "line")]
    if !config.notes.line.is_empty() {
        let active_bots: Vec<_> = config
            .notes
            .line
            .iter()
            .filter(|b| !b.channel_secret.is_empty() && !b.nickname.is_empty())
            .collect();
        if !active_bots.is_empty() {
            println!(
                "  📱 LINE Webhook configured ({} bot(s)) → /webhook/line/{{nickname}}",
                active_bots.len()
            );
            for bot in &active_bots {
                println!(
                    "     • {} → /webhook/line/{} ({} keywords, {} groups, {} admins, {} users, {} guests)",
                    bot.nickname,
                    bot.nickname,
                    bot.keywords.len(),
                    bot.groups.len(),
                    bot.admins.len(),
                    bot.users.len(),
                    bot.guests.len()
                );
            }
        }
    }
    if let Some(ref oauth) = config.notes.github {
        if oauth.client_id.is_empty() || oauth.client_secret.is_empty() {
            println!("  ⚠ GitHub OAuth not fully configured (missing Client ID or Client Secret)");
        } else {
            println!("  🔒 GitHub OAuth configured");
        }
    } else {
        println!("  ⚠ GitHub OAuth not configured");
    }
    if let Some(ref local) = config.notes.local {
        println!(
            "  🔒 Local authentication configured ({} admins, {} users, {} guests)",
            local.admins.len(),
            local.users.len(),
            local.guests.len()
        );
    }
    if !config.notes.oauth.is_empty() {
        let provider_count = state.oauth_providers.read().await.len();
        println!(
            "  🔒 Third-party OAuth configured ({} providers resolved)",
            provider_count
        );
    }

    // Ignore SIGHUP so server stays up when SSH session ends
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut hup = signal(SignalKind::hangup()).expect("failed to register SIGHUP handler");
        tokio::spawn(async move {
            loop {
                hup.recv().await;
                info!("Received SIGHUP, ignoring (server continues)");
            }
        });
    }

    // Start background scheduled cron jobs worker (if enabled)
    let cancel_token = tokio_util::sync::CancellationToken::new();
    cron::start_cron_scheduler(state.clone(), cancel_token);

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind address");

    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        eprintln!("Server error: {}", e);
    }
}

/// Serve the login page (/).
async fn login_handler(State(state): State<ServerState>) -> impl IntoResponse {
    match static_files::get("login.html") {
        Some(content) => {
            let mut html = content;
            let cfg = state.config_snapshot();
            if let Some(ref title) = cfg.notes.title {
                html = html.replace(
                    "<title>ᚱᚢᚾᛖ — Sign In</title>",
                    &format!("<title>{}</title>", api::html_escape(title)),
                );
            }
            if let Some(ref desc) = cfg.notes.desc {
                html = html.replace(
                    r#"<meta name="description" content="Sign in to Rune Notes">"#,
                    &format!(
                        r#"<meta name="description" content="{}">"#,
                        api::html_escape(desc)
                    ),
                );
            }
            let mut resp = Html(html).into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store, max-age=0"),
            );
            resp
        }
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Serve the main SPA (index.html).
async fn index_handler() -> impl IntoResponse {
    match static_files::get("index.html") {
        Some(content) => {
            let mut resp = Html(content).into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store, max-age=0"),
            );
            resp
        }
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Static asset handler.
fn mime_for(path: &str) -> &'static str {
    if path.ends_with(".js") {
        "text/javascript"
    } else if path.ends_with(".css") {
        "text/css"
    } else if path.ends_with(".html") {
        "text/html"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

const STATIC_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";

fn accepts_zstd(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|val| {
            val.split(',').any(|part| {
                part.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("zstd")
            })
        })
        .unwrap_or(false)
}

fn matches_if_none_match(headers: &axum::http::HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    raw.split(',').any(|candidate| {
        let c = candidate.trim();
        c == "*" || c == etag || c.strip_prefix("W/") == Some(etag)
    })
}

fn serve_static_asset(
    req_headers: &axum::http::HeaderMap,
    path: &str,
    cache_control: &'static str,
) -> axum::response::Response {
    let Some(asset) = static_files::get_asset(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    if matches_if_none_match(req_headers, &asset.etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        if let Ok(etag_val) = header::HeaderValue::from_str(&asset.etag) {
            headers.insert(header::ETAG, etag_val);
        }
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static(cache_control),
        );
        headers.insert(
            header::VARY,
            header::HeaderValue::from_static("Accept-Encoding"),
        );
        return resp;
    }

    let mime = mime_for(path);
    let use_zstd = accepts_zstd(req_headers);
    let body: &'static [u8] = if use_zstd {
        asset.zstd_bytes
    } else {
        asset.bytes.as_slice()
    };

    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static(cache_control),
    );
    headers.insert(
        header::VARY,
        header::HeaderValue::from_static("Accept-Encoding"),
    );
    if let Ok(etag_val) = header::HeaderValue::from_str(&asset.etag) {
        headers.insert(header::ETAG, etag_val);
    }
    if use_zstd {
        headers.insert(
            header::CONTENT_ENCODING,
            header::HeaderValue::from_static("zstd"),
        );
    }
    resp
}

async fn favicon_handler(req_headers: axum::http::HeaderMap) -> impl IntoResponse {
    serve_static_asset(&req_headers, "favicon.svg", STATIC_CACHE_CONTROL)
}

async fn binary_asset_handler(
    req_headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> impl IntoResponse {
    serve_static_asset(&req_headers, &path, STATIC_CACHE_CONTROL)
}

async fn static_handler(
    req_headers: axum::http::HeaderMap,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> impl IntoResponse {
    serve_static_asset(&req_headers, &path, STATIC_CACHE_CONTROL)
}

fn is_localhost(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4 == Ipv4Addr::LOCALHOST || v4 == Ipv4Addr::new(127, 0, 0, 1),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Whether a route mutation requires `Role::Admin` in `auth_middleware`.
pub fn is_admin_only_mutation(path: &str, method: &axum::http::Method) -> bool {
    (path == "/api/notes" && method == axum::http::Method::POST)
        || (path.starts_with("/api/notes/")
            && !path.contains("/files")
            && !path.contains("/system-prompt")
            && !path.contains("/persona")
            && !path.contains("/jobs")
            && !is_agent_queue_cancel_path(path)
            && method == axum::http::Method::DELETE)
        || (path.starts_with("/api/notes/")
            && !path.contains("/files")
            && !path.contains("/system-prompt")
            && !path.contains("/persona")
            && !path.contains("/jobs")
            && method == axum::http::Method::PATCH)
        || (path.starts_with("/api/notes/")
            && path.contains("/files/")
            && method == axum::http::Method::PATCH)
        || (path.ends_with("/system-prompt") && method == axum::http::Method::PUT)
        || (path.contains("/persona/init") && method == axum::http::Method::POST)
        || (path.contains("/jobs") && method != axum::http::Method::GET)
}

/// Match `DELETE /api/notes/{note}/agents/{name}/queue/{task_id}` exactly by path segments.
pub fn is_agent_queue_cancel_path(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segs.len() == 7
        && segs[0] == "api"
        && segs[1] == "notes"
        && segs[3] == "agents"
        && segs[5] == "queue"
}

#[cfg(all(test, feature = "notes"))]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    // Serialise all tests that mutate HOME env to avoid race conditions.
    // Any test touching std::env::{set_var,remove_var}("HOME") must hold this lock.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // ──────────────────────────────────────────────
    // data_dir / note_markdown_dir
    // ──────────────────────────────────────────────

    #[test]
    fn test_data_dir_uses_home_env() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/fake_home");
        let d = data_dir();
        assert_eq!(d, std::path::PathBuf::from("/tmp/fake_home/.rune"));
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    #[test]
    fn test_data_dir_fallback_when_no_home() {
        let _lock = ENV_LOCK.lock().unwrap();
        // Temporarily remove HOME
        let orig = std::env::var("HOME").ok();
        std::env::remove_var("HOME");
        let d = data_dir();
        assert_eq!(d, std::path::PathBuf::from("./.rune"));
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    #[test]
    fn test_note_markdown_dir_structure() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/fake_home");
        let d = note_markdown_dir("my-session");
        assert_eq!(
            d,
            std::path::PathBuf::from("/tmp/fake_home/.rune/notes/my-session/markdown")
        );
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    #[test]
    fn test_note_markdown_dir_special_chars() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/fake_home");
        let d = note_markdown_dir("session-123_abc");
        assert!(d.to_string_lossy().contains("session-123_abc"));
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    // ──────────────────────────────────────────────
    // is_localhost
    // ──────────────────────────────────────────────

    #[test]
    fn test_is_localhost_ipv4_loopback() {
        assert!(is_localhost(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[test]
    fn test_is_localhost_ipv4_127_0_0_1() {
        assert!(is_localhost(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    }

    #[test]
    fn test_is_localhost_ipv4_non_local() {
        assert!(!is_localhost(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
        assert!(!is_localhost(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!is_localhost(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    }

    #[test]
    fn test_is_localhost_ipv6_loopback() {
        assert!(is_localhost(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn test_is_localhost_ipv6_non_local() {
        assert!(!is_localhost(IpAddr::V6(Ipv6Addr::new(
            0x2001, 0xdb8, 0, 0, 0, 0, 0, 1
        ))));
    }

    // ──────────────────────────────────────────────
    // mime_for
    // ──────────────────────────────────────────────

    #[test]
    fn test_mime_for_js() {
        assert_eq!(mime_for("bundle.js"), "text/javascript");
        assert_eq!(mime_for("path/to/main.js"), "text/javascript");
    }

    #[test]
    fn test_mime_for_css() {
        assert_eq!(mime_for("style.css"), "text/css");
    }

    #[test]
    fn test_mime_for_html() {
        assert_eq!(mime_for("index.html"), "text/html");
    }

    #[test]
    fn test_mime_for_svg() {
        assert_eq!(mime_for("icon.svg"), "image/svg+xml");
    }

    #[test]
    fn test_mime_for_unknown() {
        assert_eq!(mime_for("file.wasm"), "application/octet-stream");
        assert_eq!(mime_for("data.bin"), "application/octet-stream");
        assert_eq!(mime_for("README.md"), "application/octet-stream");
    }

    // ──────────────────────────────────────────────
    // NotesOptions defaults
    // ──────────────────────────────────────────────

    #[test]
    fn test_serve_options_default() {
        let opts = NotesOptions::default();
        assert_eq!(opts.port, 9527);
        assert_eq!(opts.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    // ──────────────────────────────────────────────
    // ServerState model parsing
    // ──────────────────────────────────────────────

    #[test]
    fn test_model_list_parsing_single() {
        let model_str = "gpt-4o";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(models, vec!["gpt-4o"]);
    }

    #[test]
    fn test_model_list_parsing_multiple() {
        let model_str = "gpt-4o, claude-3-5-sonnet, gemini-1.5-pro";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(
            models,
            vec!["gpt-4o", "claude-3-5-sonnet", "gemini-1.5-pro"]
        );
    }

    #[test]
    fn test_model_list_parsing_empty_parts_filtered() {
        let model_str = "gpt-4o,,claude-3-5-sonnet, ";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(models, vec!["gpt-4o", "claude-3-5-sonnet"]);
    }

    #[test]
    fn test_first_model_fallback_when_empty() {
        let models: Vec<String> = ""
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let config_model = "fallback-model".to_string();
        let first = models
            .first()
            .cloned()
            .unwrap_or_else(|| config_model.clone());
        assert_eq!(first, "fallback-model");
    }

    #[tokio::test]
    async fn test_serve_model_selection_empty_or_none() {
        let mut config = RuneConfig::default();
        config.notes.model = Some("".to_string());
        let serve_model = if let Some(ref m) = config.notes.model {
            if m.is_empty() {
                auto_detect_openrouter_model().await
            } else {
                m.clone()
            }
        } else {
            auto_detect_openrouter_model().await
        };
        assert!(!serve_model.is_empty());

        config.notes.model = None;
        let serve_model_none = if let Some(ref m) = config.notes.model {
            if m.is_empty() {
                auto_detect_openrouter_model().await
            } else {
                m.clone()
            }
        } else {
            auto_detect_openrouter_model().await
        };
        assert!(!serve_model_none.is_empty());

        config.notes.model = Some("my-custom-serve-model".to_string());
        let serve_model_explicit = if let Some(ref m) = config.notes.model {
            if m.is_empty() {
                auto_detect_openrouter_model().await
            } else {
                m.clone()
            }
        } else {
            auto_detect_openrouter_model().await
        };
        assert_eq!(serve_model_explicit, "my-custom-serve-model");
    }

    // ──────────────────────────────────────────────
    // HTTP handler integration tests (via tower)
    // ──────────────────────────────────────────────

    fn test_server_state(config: RuneConfig) -> ServerState {
        use std::sync::Arc;
        use tokio::sync::{broadcast, RwLock};

        let (admin_broadcast_tx, _) = broadcast::channel(64);
        let db = ChatDb::open(std::path::Path::new(":memory:")).expect("in-memory db");

        ServerState {
            config: std::sync::Arc::new(std::sync::RwLock::new(config)),
            config_meta: std::sync::Arc::new(crate::serve::ConfigMeta::default()),
            sessions: oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new(String::new())),
            models: Arc::new(RwLock::new(vec![])),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            global_default_model: Arc::new(RwLock::new(String::new())),
            admin_broadcast_tx,
            chat_db: db,
            data_dir: std::path::PathBuf::from("/tmp/rune-test"),
            oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
            oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new(),
            oauth_providers: Arc::new(RwLock::new(HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(tokio::sync::RwLock::new(
                crate::provider::ProviderRegistry::new(),
            )),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }

    #[tokio::test]
    async fn test_index_handler_returns_html_or_500() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        // Test login_handler (/) and index_handler (/edit/) separately
        let state = test_server_state(RuneConfig::default());
        let app = Router::new()
            .route("/", get(login_handler))
            .route("/edit/", get(index_handler))
            .with_state(state);
        let req = Request::builder()
            .uri("/")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        // Either 200 (embedded file found) or 500 (no embed in test binary)
        assert!(
            resp.status() == StatusCode::OK || resp.status() == StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected status for login_handler: {}",
            resp.status()
        );
        let req2 = Request::builder()
            .uri("/edit/")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp2 = app.oneshot(req2).await.unwrap();
        assert!(
            resp2.status() == StatusCode::OK || resp2.status() == StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected status for index_handler: {}",
            resp2.status()
        );
    }

    #[tokio::test]
    async fn test_login_handler_custom_title_and_desc() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let mut config = RuneConfig::default();
        config.notes.title = Some("Custom Portal".to_string());
        config.notes.desc = Some("Custom Login Portal Description".to_string());
        let state = test_server_state(config);

        let app = Router::new()
            .route("/", get(login_handler))
            .with_state(state);

        let req = Request::builder()
            .uri("/")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes())
            .to_string();

        assert!(
            body.contains("<title>Custom Portal</title>"),
            "login.html should have custom title"
        );
        assert!(
            body.contains(r#"<meta name="description" content="Custom Login Portal Description">"#),
            "login.html should have custom meta description"
        );
    }

    #[tokio::test]
    async fn test_favicon_handler_returns_svg_or_404() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/favicon.ico", get(favicon_handler));
        let req = Request::builder()
            .uri("/favicon.ico")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(
            resp.status() == StatusCode::OK || resp.status() == StatusCode::NOT_FOUND,
            "unexpected status: {}",
            resp.status()
        );
        if resp.status() == StatusCode::OK {
            let ct = resp
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(ct, "image/svg+xml");
        }
    }

    #[tokio::test]
    async fn test_static_handler_js_returns_ok_or_404() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/assets/{*path}", get(static_handler));
        let req = Request::builder()
            .uri("/assets/js/main.js")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(
            resp.status() == StatusCode::OK || resp.status() == StatusCode::NOT_FOUND,
            "unexpected status: {}",
            resp.status()
        );
        if resp.status() == StatusCode::OK {
            let ct = resp
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(ct, "text/javascript");
        }
    }

    #[tokio::test]
    async fn test_static_handler_css_returns_ok_or_404() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/assets/{*path}", get(static_handler));
        let req = Request::builder()
            .uri("/assets/style.css")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(resp.status() == StatusCode::OK || resp.status() == StatusCode::NOT_FOUND,);
    }

    #[tokio::test]
    async fn test_static_handler_svg_returns_ok_or_404() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/assets/{*path}", get(static_handler));
        let req = Request::builder()
            .uri("/assets/icon.svg")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(resp.status() == StatusCode::OK || resp.status() == StatusCode::NOT_FOUND,);
    }

    #[tokio::test]
    async fn test_static_handler_octet_fallback() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/assets/{*path}", get(static_handler));
        let req = Request::builder()
            .uri("/assets/data.bin")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert!(resp.status() == StatusCode::OK || resp.status() == StatusCode::NOT_FOUND,);
    }

    #[tokio::test]
    async fn test_binary_asset_handler_not_found() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        // Auth middleware for POST API endpoints
        async fn auth_middleware(
            axum::extract::State(state): axum::extract::State<ServerState>,
            ConnectInfo(addr): ConnectInfo<SocketAddr>,
            req: axum::http::Request<axum::body::Body>,
            next: axum::middleware::Next,
        ) -> axum::response::Response {
            // Extract token from header OR query param
            let from_header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(|s| s.to_string());
            let from_query = req.uri().query().and_then(|q| {
                q.split('&')
                    .find(|p| p.starts_with("token="))
                    .map(|p| p.trim_start_matches("token=").to_string())
            });
            let provided = from_header.or(from_query);

            // Stub: auth now handled by GitHub OAuth (Task 3+)
            next.run(req).await
        }

        let app = Router::new().route("/assets-bin/{*path}", get(binary_asset_handler));
        let req = Request::builder()
            .uri("/assets-bin/nonexistent.wasm")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_static_handler_etag_cache_control_and_304() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use tower::ServiceExt;

        let app = Router::new().route("/assets/{*path}", get(static_handler));
        let req = Request::builder()
            .uri("/assets/js/main.js")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("missing ETag header")
            .to_string();
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some(STATIC_CACHE_CONTROL)
        );
        assert_eq!(
            resp.headers()
                .get(header::VARY)
                .and_then(|v| v.to_str().ok()),
            Some("Accept-Encoding")
        );

        let req_304 = Request::builder()
            .uri("/assets/js/main.js")
            .header(header::IF_NONE_MATCH, etag.as_str())
            .body(axum::body::Body::empty())
            .unwrap();
        let resp_304 = app.oneshot(req_304).await.unwrap();
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            resp_304
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag.as_str())
        );
    }

    #[tokio::test]
    async fn test_binary_asset_handler_zstd_and_caching() {
        use axum::http::{Request, StatusCode};
        use axum::{routing::get, Router};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let app = Router::new().route("/assets-bin/{*path}", get(binary_asset_handler));
        let req = Request::builder()
            .uri("/assets-bin/mermaid.min.js")
            .header(header::ACCEPT_ENCODING, "gzip, deflate, br, zstd")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("zstd")
        );
        assert!(resp.headers().contains_key(header::ETAG));
        assert!(resp.headers().contains_key(header::CACHE_CONTROL));
        let compressed_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let raw_len = static_files::get_asset("mermaid.min.js")
            .unwrap()
            .bytes
            .len();
        assert!(
            compressed_bytes.len() < raw_len / 2,
            "zstd payload ({}) should be much smaller than raw ({})",
            compressed_bytes.len(),
            raw_len
        );
    }

    // ──────────────────────────────────────────────
    // mime_for — additional edge cases
    // ──────────────────────────────────────────────

    #[test]
    fn test_mime_for_path_with_directory() {
        assert_eq!(mime_for("assets/deep/path/bundle.js"), "text/javascript");
        assert_eq!(mime_for("assets/theme/dark.css"), "text/css");
    }

    #[test]
    fn test_mime_for_dotfile() {
        assert_eq!(mime_for(".hidden"), "application/octet-stream");
    }

    #[test]
    fn test_mime_for_empty_string() {
        assert_eq!(mime_for(""), "application/octet-stream");
    }

    // ──────────────────────────────────────────────
    // data_dir — additional edge cases
    // ──────────────────────────────────────────────

    #[test]
    fn test_data_dir_ends_with_rune() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/some/path");
        let d = data_dir();
        assert_eq!(d.file_name().unwrap(), ".rune");
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    #[test]
    fn test_note_markdown_dir_ends_with_markdown() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp");
        let d = note_markdown_dir("sess");
        assert_eq!(d.file_name().unwrap(), "markdown");
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    // ──────────────────────────────────────────────
    // NotesOptions — custom construction
    // ──────────────────────────────────────────────

    #[test]
    fn test_serve_options_custom_port() {
        let opts = NotesOptions {
            port: 8080,
            bind: IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            ..Default::default()
        };
        assert_eq!(opts.port, 8080);
        assert_eq!(opts.bind, IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)));
    }

    // ──────────────────────────────────────────────
    // is_localhost — additional edge cases
    // ──────────────────────────────────────────────

    #[test]
    fn test_is_localhost_ipv4_all_zeros() {
        assert!(!is_localhost(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))));
    }

    #[test]
    fn test_is_localhost_ipv4_broadcast() {
        assert!(!is_localhost(IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255))));
    }

    #[test]
    fn test_is_localhost_ipv6_all_zeros() {
        assert!(!is_localhost(IpAddr::V6(Ipv6Addr::new(
            0, 0, 0, 0, 0, 0, 0, 0
        ))));
    }

    // ──────────────────────────────────────────────
    // ServerState construction
    // ──────────────────────────────────────────────

    #[tokio::test]
    async fn test_server_state_construction() {
        use crate::config::RuneConfig;
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::{broadcast, RwLock};

        let (admin_broadcast_tx, _) = broadcast::channel(64);
        let db = ChatDb::open(std::path::Path::new(":memory:")).expect("in-memory db");

        let config = RuneConfig::default();
        let models: Vec<ModelInfo> = config
            .model
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|id| ModelInfo {
                id,
                provider: None,
                context_window: None,
                reasoning_efforts: vec![],
                supported_endpoints: vec![],
            })
            .collect();
        let first_model = models
            .first()
            .map(|m| m.id.clone())
            .unwrap_or_else(|| config.model.clone());

        let state = ServerState {
            config: std::sync::Arc::new(std::sync::RwLock::new(config.clone())),
            config_meta: std::sync::Arc::new(crate::serve::ConfigMeta::default()),
            sessions: oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new(String::new())),
            models: Arc::new(RwLock::new(models.clone())),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            global_default_model: Arc::new(RwLock::new(first_model.clone())),
            admin_broadcast_tx,
            chat_db: db,
            data_dir: std::path::PathBuf::from("/tmp/rune-test"),
            oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
            oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new(),
            oauth_providers: Arc::new(RwLock::new(HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(tokio::sync::RwLock::new(
                crate::provider::ProviderRegistry::new(),
            )),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        };

        assert_eq!(*state.global_default_model.read().await, first_model);
    }

    #[tokio::test]
    async fn test_server_state_with_token() {
        use crate::config::RuneConfig;
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::{broadcast, RwLock};

        let (admin_broadcast_tx, _) = broadcast::channel(64);
        let db = ChatDb::open(std::path::Path::new(":memory:")).expect("in-memory db");

        let state = ServerState {
            config: std::sync::Arc::new(std::sync::RwLock::new(RuneConfig::default())),
            config_meta: std::sync::Arc::new(crate::serve::ConfigMeta::default()),
            sessions: oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new("main.md".into())),
            models: Arc::new(RwLock::new(vec![ModelInfo {
                id: "gpt-4o".into(),
                provider: None,
                context_window: None,
                reasoning_efforts: vec![],
                supported_endpoints: vec![],
            }])),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            global_default_model: Arc::new(RwLock::new("gpt-4o".into())),
            admin_broadcast_tx,
            chat_db: db,
            data_dir: std::path::PathBuf::from("/tmp/rune-test"),
            oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
            oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new(),
            oauth_providers: Arc::new(RwLock::new(HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(tokio::sync::RwLock::new(
                crate::provider::ProviderRegistry::new(),
            )),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        };

        assert_eq!(*state.active_file.read().await, "main.md");
    }

    #[tokio::test]
    async fn test_server_state_room_broadcast() {
        use crate::config::RuneConfig;
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::{broadcast, RwLock};

        let (admin_broadcast_tx, _) = broadcast::channel(64);
        let db = ChatDb::open(std::path::Path::new(":memory:")).expect("in-memory db");

        let state = ServerState {
            config: std::sync::Arc::new(std::sync::RwLock::new(RuneConfig::default())),
            config_meta: std::sync::Arc::new(crate::serve::ConfigMeta::default()),
            sessions: oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new(String::new())),
            models: Arc::new(RwLock::new(vec![])),
            rooms: Arc::new(RwLock::new(HashMap::new())),
            global_default_model: Arc::new(RwLock::new(String::new())),
            admin_broadcast_tx,
            chat_db: db,
            data_dir: std::path::PathBuf::from("/tmp/rune-test"),
            oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
            oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new(),
            oauth_providers: Arc::new(RwLock::new(HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(tokio::sync::RwLock::new(
                crate::provider::ProviderRegistry::new(),
            )),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        };

        // Verify per-room broadcast channel is functional
        let room = state.get_or_create_room("test-room").await;
        let mut rx = room.broadcast_tx.subscribe();
        room.broadcast_tx.send("hello".into()).unwrap();
        let msg = rx.recv().await.unwrap();
        assert_eq!(msg, "hello");
    }

    #[tokio::test]
    async fn test_data_dir_db_path() {
        let _lock = ENV_LOCK.lock().unwrap();
        let orig = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/testrun");
        let db_path = data_dir().join("chat.db");
        assert_eq!(
            db_path,
            std::path::PathBuf::from("/tmp/testrun/.rune/chat.db")
        );
        if let Some(v) = orig {
            std::env::set_var("HOME", v);
        } else {
            std::env::remove_var("HOME");
        }
    }

    // ──────────────────────────────────────────────
    // run() — startup smoke test (cancelled quickly)
    // ──────────────────────────────────────────────

    /// Smoke-test: call `run()` on a random port and immediately cancel it.
    /// This covers the initialization path (db open, model parse, state build,
    /// router construction, addr setup, token/admin prints) without actually
    /// waiting for HTTP traffic.
    #[tokio::test]
    async fn test_run_startup_and_cancel() {
        use crate::config::RuneConfig;
        use std::net::{IpAddr, Ipv4Addr};
        use tokio::time::{timeout, Duration};

        let _lock = ENV_LOCK.lock().unwrap();

        let config = RuneConfig::default();
        let opts = NotesOptions {
            port: 19527, // Use a fixed high port unlikely to conflict
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..Default::default()
        };

        // run() binds and serves; we cancel after 100ms
        let result = timeout(Duration::from_millis(100), run(config, opts)).await;

        // Timeout means the server started listening (good);
        // an Err(Elapsed) is expected and correct.
        assert!(result.is_err(), "expected timeout, got early return");
    }

    #[ignore = "stub: no-token early return removed in GitHub OAuth migration"]
    #[tokio::test]
    async fn test_run_no_token_startup() {
        // This test relied on run() returning early when no tokens are set.
        // That check has been removed as part of the GitHub OAuth migration.
    }

    #[test]
    fn test_model_list_empty_triggers_discovery_path() {
        // Verify: empty model string → empty Vec after split/filter
        let model_str = "";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert!(
            models.is_empty(),
            "empty model config should yield empty list"
        );
    }

    #[test]
    fn test_model_list_populated_skips_discovery() {
        let model_str = "gpt-5-mini, claude-sonnet-4.6";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], "gpt-5-mini");
        assert_eq!(models[1], "claude-sonnet-4.6");
    }

    #[test]
    fn test_model_list_single_model() {
        let model_str = "openrouter/auto";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0], "openrouter/auto");
    }

    #[test]
    fn test_model_list_multiple_models_trimmed() {
        let model_str = " openrouter/auto , deepseek/deepseek-chat ";
        let models: Vec<String> = model_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], "openrouter/auto");
        assert_eq!(models[1], "deepseek/deepseek-chat");
    }

    #[test]
    fn test_has_configured_notes_model() {
        let mut config = RuneConfig::default();
        config.notes.model = None;
        let has_configured = config
            .notes
            .model
            .as_ref()
            .map(|m| !m.trim().is_empty())
            .unwrap_or(false);
        assert!(!has_configured);

        config.notes.model = Some("".to_string());
        let has_configured = config
            .notes
            .model
            .as_ref()
            .map(|m| !m.trim().is_empty())
            .unwrap_or(false);
        assert!(!has_configured);

        config.notes.model = Some("   ".to_string());
        let has_configured = config
            .notes
            .model
            .as_ref()
            .map(|m| !m.trim().is_empty())
            .unwrap_or(false);
        assert!(!has_configured);

        config.notes.model = Some("openrouter/auto,deepseek/deepseek-chat".to_string());
        let has_configured = config
            .notes
            .model
            .as_ref()
            .map(|m| !m.trim().is_empty())
            .unwrap_or(false);
        assert!(has_configured);
    }
    // ─────────────────────────────────────────────────────────────────────────
    // Regression: guest GET /api/notes (login probe) must not return 403.
    // Before the fix, the guest mutation guard used a path whitelist and
    // blocked ALL non-whitelisted routes — including GET /api/notes — with 403.
    // login.html probes GET /api/notes to validate the token, so the result
    // was that every guest token login attempt failed.
    // ─────────────────────────────────────────────────────────────────────────

    #[ignore = "stub: test uses removed guest_token field; will be rewritten in Task 3"]
    #[tokio::test]
    async fn test_guest_get_api_notes_allowed() {
        // This test relied on ServerState.guest_token which was removed.
        // It will be rewritten as part of the GitHub OAuth integration (Task 3).
    }

    #[test]
    fn test_format_duration_ms() {
        assert_eq!(format_duration_ms(0), "0s");
        assert_eq!(format_duration_ms(450), "0s");
        assert_eq!(format_duration_ms(600), "1s");
        assert_eq!(format_duration_ms(12345), "12s");
        assert_eq!(format_duration_ms(45000), "45s");
        assert_eq!(format_duration_ms(60000), "1m");
        assert_eq!(format_duration_ms(80123), "1m20s");
        assert_eq!(format_duration_ms(104578), "1m45s");
        assert_eq!(format_duration_ms(3600000), "1h");
        assert_eq!(format_duration_ms(3665000), "1h1m5s");
    }

    #[test]
    fn test_is_agent_queue_cancel_path_segment_aware() {
        assert!(is_agent_queue_cancel_path(
            "/api/notes/Rune/agents/devbox/queue/task-123"
        ));
        assert!(!is_agent_queue_cancel_path("/api/notes/Rune"));
        assert!(!is_agent_queue_cancel_path(
            "/api/notes/Rune/agents/devbox/queue"
        ));
        assert!(!is_agent_queue_cancel_path(
            "/api/notes/agents/foo/bar/queue/extra"
        ));
        assert!(!is_agent_queue_cancel_path(
            "/api/notes/Rune/notagents/devbox/queue/t1"
        ));
    }
}
