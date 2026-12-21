pub mod app;
pub mod history;
pub mod keymap;
pub mod ui;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};

use crate::agent::{Agent, AgentEvent, ApprovalDecision};
use crate::cli::init_provider;
use crate::config;
use crate::markdown_store::{LocalDirStore, MarkdownStore, NotesAuth, RuneNotesStore};
use crate::notes_auth::{
    build_authorize_url, default_credentials_path, exchange_code_for_token, generate_pkce_pair,
    local_login, random_urlsafe_token, start_loopback_callback, CredentialsStore,
};
use crate::tui::app::{ActorCmd, App, AppMsg, UiAction};
use crate::workspace::{
    default_global_workspaces_path, resolve_workspace, CliWorkspaceOverride, WorkspaceBackendKind,
};

#[derive(Debug, Default)]
pub struct TuiCliArgs {
    pub is_login: bool,
    pub config_path: Option<PathBuf>,
    pub ws_override: CliWorkspaceOverride,
    pub local_login: bool,
    pub username: Option<String>,
}

pub fn parse_args(args: &[String]) -> TuiCliArgs {
    let mut parsed = TuiCliArgs::default();
    let mut i = 0;
    if args.first().map(|s| s.as_str()) == Some("login") {
        parsed.is_login = true;
        i = 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" if i + 1 < args.len() => {
                parsed.config_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--workspace" | "-w" if i + 1 < args.len() => {
                parsed.ws_override.name = Some(args[i + 1].clone());
                i += 1;
            }
            "--notes-url" if i + 1 < args.len() => {
                parsed.ws_override.notes_url = Some(args[i + 1].clone());
                i += 1;
            }
            "--notebook" if i + 1 < args.len() => {
                parsed.ws_override.notebook = Some(args[i + 1].clone());
                i += 1;
            }
            "--local-dir" if i + 1 < args.len() => {
                parsed.ws_override.local_dir = Some(args[i + 1].clone());
                i += 1;
            }
            "--work-dir" if i + 1 < args.len() => {
                parsed.ws_override.work_dir = Some(args[i + 1].clone());
                i += 1;
            }
            "--local" => {
                parsed.local_login = true;
            }
            "--username" | "-u" if i + 1 < args.len() => {
                parsed.username = Some(args[i + 1].clone());
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    parsed
}

pub fn format_tui_help() -> &'static str {
    "Usage: rune tui [OPTIONS]
       rune tui login --notes-url <url> [OPTIONS]

Launch the full-screen workspace TUI backed by Rune Notes or a local directory.

Commands:
  login  Authenticate with a Rune Notes server (OAuth PKCE or local login)

Options:
  -c, --config <path>      Path to rune.toml config file
  -w, --workspace <name>   Select workspace by name
      --notes-url <url>    Rune Notes server URL
      --notebook <name>    Remote Rune Notes notebook name
      --local-dir <path>   Local directory for markdown storage
      --work-dir <path>    Local working directory for file/shell tools
  -h, --help               Print help

Workspace precedence:
  CLI flags > nearest .rune/workspace.toml > ~/.rune/workspaces.toml (default_workspace) > onboarding modal
"
}

pub fn format_tui_login_help() -> &'static str {
    "Usage: rune tui login --notes-url <url> [OPTIONS]

Authenticate with a Rune Notes server and save credentials (mode 0600).

Options:
      --notes-url <url>    Rune Notes server base URL (required)
      --local              Use local username/password login instead of OAuth PKCE
  -u, --username <user>    Username for local login (prompted if omitted)
  -h, --help               Print help
"
}

pub async fn run_cli(raw_args: &[String]) -> Result<(), String> {
    if raw_args.first().map(|s| s.as_str()) == Some("login") {
        if config::loader::wants_help(&raw_args[1..]) {
            print!("{}", format_tui_login_help());
            return Ok(());
        }
    } else if config::loader::wants_help(raw_args) {
        print!("{}", format_tui_help());
        return Ok(());
    }

    let args = parse_args(raw_args);
    if args.is_login {
        return run_login_cli(&args).await;
    }
    run_tui(args).await
}

async fn run_login_cli(args: &TuiCliArgs) -> Result<(), String> {
    let base_url = args.ws_override.notes_url.clone().ok_or_else(|| {
        "usage: rune tui login --notes-url <url> [--local --username <user>]".to_string()
    })?;
    let creds_path = default_credentials_path();
    let mut store = CredentialsStore::load(&creds_path)?;

    let entry = if args.local_login {
        let username = match args.username.clone() {
            Some(u) => u,
            None => {
                eprint!("Username: ");
                let mut line = String::new();
                io::stdin()
                    .read_line(&mut line)
                    .map_err(|e| format!("failed to read username: {}", e))?;
                line.trim().to_string()
            }
        };
        eprint!("Password: ");
        let mut password = String::new();
        io::stdin()
            .read_line(&mut password)
            .map_err(|e| format!("failed to read password: {}", e))?;
        local_login(&base_url, &username, password.trim()).await?
    } else {
        let (verifier, challenge) = generate_pkce_pair()?;
        let state = random_urlsafe_token(16)?;
        let (redirect_uri, rx) = start_loopback_callback().await?;
        let auth_url = build_authorize_url(&base_url, &redirect_uri, &challenge, &state);
        println!(
            "Open this URL in your browser to authorize Rune TUI:\n\n  {}\n",
            auth_url
        );
        let _ = std::process::Command::new("xdg-open")
            .arg(&auth_url)
            .spawn();

        let (code, returned_state) = tokio::time::timeout(Duration::from_secs(180), rx)
            .await
            .map_err(|_| "authorization timed out after 180s".to_string())?
            .map_err(|_| "authorization callback channel closed".to_string())??;
        if returned_state != state {
            return Err("OAuth state mismatch — aborting".to_string());
        }
        exchange_code_for_token(&base_url, &code, &redirect_uri, &verifier).await?
    };

    store.set(&base_url, entry);
    store.save(&creds_path)?;
    println!(
        "Saved credentials for {} to {}",
        base_url,
        creds_path.display()
    );
    Ok(())
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen);
}

/// Guard that redirects fd 2 (stderr) to `/dev/null` while the TUI alternate screen
/// is active, preventing any stray `eprintln!`, tracing, or subprocess noise from
/// corrupting the ratatui layout. Restores original stderr on drop or explicit restore.
#[cfg(unix)]
struct StderrSuppressor {
    saved_fd: Option<libc::c_int>,
}

#[cfg(unix)]
impl StderrSuppressor {
    fn acquire() -> Self {
        unsafe {
            let saved = libc::dup(2);
            if saved < 0 {
                return Self { saved_fd: None };
            }
            let devnull = libc::open(
                b"/dev/null\0".as_ptr() as *const libc::c_char,
                libc::O_WRONLY,
            );
            if devnull >= 0 {
                let _ = libc::dup2(devnull, 2);
                let _ = libc::close(devnull);
            }
            Self {
                saved_fd: Some(saved),
            }
        }
    }

    fn restore(&mut self) {
        if let Some(saved) = self.saved_fd.take() {
            unsafe {
                let _ = libc::dup2(saved, 2);
                let _ = libc::close(saved);
            }
        }
    }
}

#[cfg(unix)]
impl Drop for StderrSuppressor {
    fn drop(&mut self) {
        self.restore();
    }
}

fn build_workspace_system_prompt(work_dir: &std::path::Path, store_label: &str) -> String {
    format!(
        "You are Rune, an AI coding and research assistant running in TUI workspace mode.\n\n\
## Active Workspace\n\
- **Local working directory (`work_dir`, read-write)**: `{}`\n\
  Use `list_dir`, `read_file`, `write_file`, and `execute_cmd` for local project files and commands.\n\
  When listing the current working directory, pass `path: \".\"` (or omit `path`).\n\
- **Markdown notebook/workspace (`markdown_store`)**: `{}`\n\
  Use `list_markdown`, `read_markdown`, `write_markdown`, `delete_markdown`, and `search_markdown` \
  for working markdown notes stored in this notebook.\n\n\
Do not confuse the local working directory with the markdown notebook: \
when the user asks about the current working directory or local codebase, use `list_dir`/`read_file`/`write_file`; \
when they ask about notes, plans, or markdown documents in the notebook, use `*_markdown`.",
        work_dir.display(),
        store_label
    )
}

async fn run_tui(args: TuiCliArgs) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("failed to get cwd: {}", e))?;
    let cfg_path = args
        .config_path
        .or_else(|| std::env::var("RUNE_CONFIG").ok().map(PathBuf::from))
        .unwrap_or_else(|| config::data_dir().join("rune.toml"));
    let cfg = config::load_without_clap_path(Some(cfg_path.as_path()))
        .unwrap_or_else(|_| config::RuneConfig::default());

    let active_model = cfg.model.clone();
    let thinking_level = cfg.thinking.clone().unwrap_or_else(|| "off".to_string());
    let policy_mode = cfg.policy.mode.clone();

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ActorCmd>();
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<AppMsg>();
    let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(0u64);

    // Build Agent in background actor task (interactive=true so recoverable tool errors
    // like file-not-found soft-fail back to the LLM instead of aborting the turn;
    // raw TTY prompts remain disabled because `approval_decision_callback` is registered).
    let provider = init_provider(&cfg);
    let mut agent = Agent::new(cfg, provider, true, None);
    let skills: Vec<String> = Vec::new();

    let msg_tx_tokens = msg_tx.clone();
    agent.token_callback = Some(Arc::new(move |tok: &str| {
        let _ = msg_tx_tokens.send(AppMsg::AgentEvent(AgentEvent::TextToken(tok.to_string())));
    }));

    let msg_tx_events = msg_tx.clone();
    agent.event_callback = Some(Arc::new(move |ev: AgentEvent| {
        let _ = msg_tx_events.send(AppMsg::AgentEvent(ev));
    }));

    let msg_tx_approval = msg_tx.clone();
    agent.approval_decision_callback = Some(Arc::new(move |id, tool_name, args| {
        let tx = msg_tx_approval.clone();
        Box::pin(async move {
            let (resp_tx, resp_rx) = oneshot::channel();
            if tx
                .send(AppMsg::ApprovalNeeded {
                    id,
                    tool_name,
                    args,
                    responder: resp_tx,
                })
                .is_err()
            {
                return ApprovalDecision::Deny;
            }
            resp_rx.await.unwrap_or(ApprovalDecision::Deny)
        })
    }));

    let msg_tx_actor = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                ActorCmd::AttachWorkspace { work_dir, store } => {
                    let store_label = store.label();
                    let prompt = build_workspace_system_prompt(&work_dir, &store_label);
                    agent.set_work_dir(Some(work_dir));
                    agent.set_markdown_workspace(store);
                    agent.set_system_prompt(&prompt);
                }
                ActorCmd::RestoreHistory(turns) => {
                    agent.replace_conversation_history(turns);
                }
                ActorCmd::ClearHistory => {
                    agent.clear_conversation_history();
                }
                ActorCmd::FetchModels => {
                    let res = agent.list_models().await.map_err(|e| e.to_string());
                    let _ = msg_tx_actor.send(AppMsg::ModelsLoaded(res));
                }
                ActorCmd::SetModel {
                    model,
                    context_window,
                } => {
                    agent.config.model = model;
                    if let Some(cw) = context_window {
                        agent.config.context_window = cw;
                    }
                }
                ActorCmd::SetThinking(level) => {
                    agent.config.thinking = Some(level);
                }
                ActorCmd::SendPrompt(prompt) => {
                    let _ = cancel_rx.borrow_and_update();
                    let in_before = agent.tokens_in;
                    let out_before = agent.tokens_out;
                    let started = std::time::Instant::now();
                    let outcome = tokio::select! {
                        stop = agent.run(&prompt) => Some(stop),
                        _ = cancel_rx.changed() => None,
                    };
                    if let Some(stop) = outcome {
                        let tokens_in = agent.tokens_in.saturating_sub(in_before);
                        let tokens_out = agent.tokens_out.saturating_sub(out_before);
                        let meta = history::TurnMeta {
                            model: agent.config.model.clone(),
                            thinking: agent.config.thinking.clone(),
                            tokens_in,
                            tokens_out,
                            total_tokens: tokens_in.saturating_add(tokens_out),
                            context_tokens: agent.context_tokens(),
                            context_window: agent.config.context_window,
                            steps: agent.step_count(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                        let _ = msg_tx_actor.send(AppMsg::TurnMetrics(meta));
                        let _ = msg_tx_actor.send(AppMsg::AgentEvent(AgentEvent::Done(stop)));
                        let _ = msg_tx_actor.send(AppMsg::AgentFinished);
                    }
                }
            }
        }
    });

    let mut app = App::new(
        cwd.clone(),
        active_model,
        thinking_level,
        policy_mode,
        skills,
        cmd_tx,
        msg_tx,
    );
    app.set_cancel_sender(cancel_tx);

    // Resolve initial workspace following finalized precedence:
    // CLI > .rune/workspace.toml (walking up) > ~/.rune/workspaces.toml default > onboarding modal
    let global_path = default_global_workspaces_path();
    match resolve_workspace(&cwd, &global_path, &args.ws_override) {
        Ok(Some(ws)) => app.activate_workspace(ws),
        Ok(None) => app.open_workspace_modal(),
        Err(e) => {
            app.entries
                .push(app::ChatEntry::System(format!("Workspace error: {}", e)));
            app.open_workspace_modal();
        }
    }

    // Install panic hook to guarantee terminal restoration on crash
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev_hook(info);
    }));

    #[cfg(unix)]
    let mut stderr_guard = StderrSuppressor::acquire();
    enable_raw_mode().map_err(|e| format!("failed to enable raw mode: {}", e))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)
        .map_err(|e| format!("failed to enter alternate screen: {}", e))?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("failed to initialize terminal: {}", e))?;

    let result = run_event_loop(&mut terminal, &mut app, &mut msg_rx).await;

    app.persist_history();
    restore_terminal();
    #[cfg(unix)]
    stderr_guard.restore();
    result
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    msg_rx: &mut mpsc::UnboundedReceiver<AppMsg>,
) -> Result<(), String> {
    loop {
        while let Ok(msg) = msg_rx.try_recv() {
            app.handle_msg(msg);
        }

        let mut max_scroll = 0u16;
        terminal
            .draw(|f| {
                max_scroll = ui::draw(f, app);
            })
            .map_err(|e| format!("draw failed: {}", e))?;
        app.scroll_from_bottom = app.scroll_from_bottom.min(max_scroll);

        if app.should_quit {
            break;
        }

        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            if let Ok(Event::Key(key)) = event::read() {
                if key.kind == KeyEventKind::Press {
                    match app.handle_key(key) {
                        UiAction::None => {}
                        UiAction::Quit => break,
                        UiAction::OpenEditor { filename } => {
                            open_markdown_in_editor(terminal, app, &filename).await;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

async fn open_markdown_in_editor(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    filename: &str,
) {
    let Some(ws) = app.workspace.clone() else {
        return;
    };
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());

    let outcome = match ws.config.backend {
        WorkspaceBackendKind::Local => {
            let notes_dir = ws
                .local_notes_dir
                .unwrap_or_else(|| ws.work_dir.join(".rune").join("notes"));
            let path = notes_dir.join(filename);
            restore_terminal();
            let status = std::process::Command::new(&editor).arg(&path).status();
            let _ = enable_raw_mode();
            let _ = execute!(io::stdout(), EnterAlternateScreen);
            let _ = terminal.clear();
            match status {
                Ok(s) if s.success() => Ok(format!("Edited local note '{}'", filename)),
                Ok(s) => Err(format!("editor exited with status {}", s)),
                Err(e) => Err(format!("failed to launch '{}': {}", editor, e)),
            }
        }
        WorkspaceBackendKind::Notes => {
            let Some(binding) = ws.config.notes else {
                return;
            };
            let auth = CredentialsStore::load(&app.credentials_path)
                .map(|c| c.notes_auth_for(&binding.url))
                .unwrap_or(NotesAuth::None);
            let store = match RuneNotesStore::new(&binding.url, &binding.notebook, auth) {
                Ok(s) => s,
                Err(e) => {
                    app.handle_msg(AppMsg::EditorResult(Err(e.to_string())));
                    return;
                }
            };
            let original = match store.read(filename).await {
                Ok(c) => c,
                Err(e) => {
                    if e.is_connection_error() {
                        app.handle_msg(AppMsg::AgentEvent(AgentEvent::ConnectionLost(e)));
                    } else {
                        app.handle_msg(AppMsg::EditorResult(Err(e.to_string())));
                    }
                    return;
                }
            };
            let tmp_path = std::env::temp_dir().join(format!("rune-tui-{}", filename));
            if let Err(e) = std::fs::write(&tmp_path, &original) {
                app.handle_msg(AppMsg::EditorResult(Err(e.to_string())));
                return;
            }
            restore_terminal();
            let status = std::process::Command::new(&editor).arg(&tmp_path).status();
            let _ = enable_raw_mode();
            let _ = execute!(io::stdout(), EnterAlternateScreen);
            let _ = terminal.clear();
            match status {
                Ok(s) if s.success() => {
                    let updated = std::fs::read_to_string(&tmp_path).unwrap_or_default();
                    let _ = std::fs::remove_file(&tmp_path);
                    if updated == original {
                        Ok(format!("No changes to '{}'", filename))
                    } else {
                        match store.write(filename, &updated).await {
                            Ok(()) => Ok(format!("Saved '{}' back to {}", filename, store.label())),
                            Err(e) => {
                                if e.is_connection_error() {
                                    app.handle_msg(AppMsg::AgentEvent(AgentEvent::ConnectionLost(
                                        e.clone(),
                                    )));
                                }
                                Err(e.to_string())
                            }
                        }
                    }
                }
                Ok(s) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    Err(format!("editor exited with status {}", s))
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    Err(format!("failed to launch '{}': {}", editor, e))
                }
            }
        }
    };

    app.handle_msg(AppMsg::EditorResult(outcome));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tui_args() {
        let raw: Vec<String> = vec![
            "--notes-url",
            "http://localhost:9527",
            "--notebook",
            "Rune",
            "--work-dir",
            "/tmp/proj",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_args(&raw);
        assert!(!parsed.is_login);
        assert_eq!(
            parsed.ws_override.notes_url.as_deref(),
            Some("http://localhost:9527")
        );
        assert_eq!(parsed.ws_override.notebook.as_deref(), Some("Rune"));
        assert_eq!(parsed.ws_override.work_dir.as_deref(), Some("/tmp/proj"));

        let login_raw: Vec<String> = vec![
            "login",
            "--notes-url",
            "http://localhost:9527",
            "--local",
            "--username",
            "admin",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let login = parse_args(&login_raw);
        assert!(login.is_login);
        assert!(login.local_login);
        assert_eq!(login.username.as_deref(), Some("admin"));
    }

    #[test]
    fn test_format_tui_help_texts() {
        let help = format_tui_help();
        assert!(help.contains("Usage: rune tui [OPTIONS]"));
        assert!(help.contains("\n  login  "));
        assert!(help.contains("\n      --notes-url"));
        assert!(help.contains("\n      --work-dir"));

        let login_help = format_tui_login_help();
        assert!(login_help.contains("Usage: rune tui login --notes-url <url> [OPTIONS]"));
        assert!(login_help.contains("\n      --local"));
        assert!(login_help.contains("\n  -u, --username"));
    }

    #[tokio::test]
    async fn test_run_cli_help_flags_return_ok() {
        assert!(run_cli(&["--help".to_string()]).await.is_ok());
        assert!(run_cli(&["-h".to_string()]).await.is_ok());
        assert!(run_cli(&["login".to_string(), "--help".to_string()])
            .await
            .is_ok());
        assert!(run_cli(&["login".to_string(), "-h".to_string()])
            .await
            .is_ok());
    }
}
