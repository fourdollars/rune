use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Storage backend kind for a Rune TUI workspace's markdown files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceBackendKind {
    Notes,
    Local,
}

/// Remote `rune notes` notebook binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotesBinding {
    pub url: String,
    pub notebook: String,
}

/// Local markdown directory binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBinding {
    pub path: String,
}

/// Optional reverse-control remote agent settings for a `Notes`-backed workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAgentConfig {
    /// Whether this workspace registers as a remote agent when connected.
    #[serde(default)]
    pub enabled: bool,
    /// Remote agent identifier used with `!name <prompt>` (1..=32 ASCII chars, `[a-zA-Z0-9._-]`).
    #[serde(default)]
    pub name: String,
    /// Whether other non-Guest users in the same notebook may invoke this remote agent.
    #[serde(default)]
    pub allow_others: bool,
    /// Whether Rune Notes' cloud AI may delegate tasks via `delegate_to_agent` (Phase 2).
    #[serde(default)]
    pub allow_ai: bool,
    /// Optional short label shown in Web UI tooltip/autocomplete (max 80 Unicode scalar values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional task execution timeout in seconds for both `!agent <prompt>` and `delegate_to_agent`.
    /// Unset defaults to 120s on the server; `0` means unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_timeout_secs: Option<u64>,
    /// Optional capability role tags used for Swarm `role`-based routing (e.g. `["rust", "test"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Opt-in: allow other Swarm remote agents to delegate tasks to this agent (default: false).
    #[serde(default)]
    pub allow_peer_delegate: bool,
}

/// Normalize comma-separated or list role tags: trimmed, lowercased, `[a-z0-9._-]`, deduplicated (max 8).
pub fn normalize_remote_agent_roles(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        for part in entry.split(',') {
            let tag = part.trim().to_ascii_lowercase();
            if tag.is_empty() || tag.len() > 24 {
                continue;
            }
            if !tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            {
                continue;
            }
            if !out.contains(&tag) {
                out.push(tag);
                if out.len() >= 8 {
                    return out;
                }
            }
        }
    }
    out
}

/// Validate a remote agent identifier: trimmed, 1..=32 ASCII chars matching `[a-zA-Z0-9._-]`.
pub fn validate_remote_agent_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Agent name cannot be empty".to_string());
    }
    if trimmed.len() > 32 {
        return Err("Agent name must be at most 32 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Agent name may only contain letters, digits, '.', '_', or '-'".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validate optional remote agent description: trimmed empty -> `None`, max 80 Unicode scalar values.
pub fn validate_remote_agent_description(desc: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = desc else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > 80 {
        return Err("Agent description must be at most 80 characters".to_string());
    }
    Ok(Some(trimmed.to_string()))
}

/// Parse optional remote agent task timeout (seconds): blank -> `None`, non-negative integer -> `Some(n)`.
pub fn parse_remote_agent_task_timeout(raw: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse::<u64>().map(Some).map_err(|_| {
        "Timeout must be a non-negative integer (seconds), 0 for unlimited, or blank for 120s"
            .to_string()
    })
}

/// Derive a valid default remote agent name from a workspace name.
pub fn sanitize_remote_agent_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            prev_dash = ch == '-';
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-').to_string();
    if trimmed.is_empty() {
        "agent".to_string()
    } else {
        trimmed
    }
}

/// Serializable workspace configuration (used in both `.rune/workspace.toml` and `~/.rune/workspaces.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub name: String,
    /// Actual working directory for code/file/command tools.
    /// In project `.rune/workspace.toml`, omit to default to the project root (parent of `.rune/`).
    /// In global `~/.rune/workspaces.toml`, omit to default to `~/.rune/workspaces/<name>/work/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    pub backend: WorkspaceBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<NotesBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_agent: Option<RemoteAgentConfig>,
}

/// Global workspace registry stored at `~/.rune/workspaces.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalWorkspacesConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workspace: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceConfig>,
}

/// Where a resolved workspace configuration originated from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceSource {
    Cli,
    ProjectFile(PathBuf),
    GlobalRegistry { name: String, path: PathBuf },
}

/// Optional CLI overrides passed to `rune tui`.
#[derive(Debug, Clone, Default)]
pub struct CliWorkspaceOverride {
    pub name: Option<String>,
    pub notes_url: Option<String>,
    pub notebook: Option<String>,
    pub local_dir: Option<String>,
    pub work_dir: Option<String>,
}

impl CliWorkspaceOverride {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.notes_url.is_none()
            && self.notebook.is_none()
            && self.local_dir.is_none()
            && self.work_dir.is_none()
    }
}

/// Fully resolved workspace ready to attach to `Agent` and `ToolRegistry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkspace {
    pub config: WorkspaceConfig,
    pub source: WorkspaceSource,
    /// Actual local directory for `read_file`/`write_file`/`list_dir`/`execute_cmd`.
    pub work_dir: PathBuf,
    /// Resolved local markdown directory when `backend == Local`.
    pub local_notes_dir: Option<PathBuf>,
}

/// Default global workspaces registry path: `~/.rune/workspaces.toml`.
pub fn default_global_workspaces_path() -> PathBuf {
    crate::config::data_dir().join("workspaces.toml")
}

/// Expand a leading `~` or `~/` using `HOME`.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

/// Default working directory for a global workspace: `~/.rune/workspaces/<name>/work`.
pub fn default_global_work_dir(name: &str) -> PathBuf {
    crate::config::data_dir()
        .join("workspaces")
        .join(sanitize_workspace_dir_name(name))
        .join("work")
}

/// Default local markdown directory for a global workspace: `~/.rune/workspaces/<name>/notes`.
pub fn default_global_notes_dir(name: &str) -> PathBuf {
    crate::config::data_dir()
        .join("workspaces")
        .join(sanitize_workspace_dir_name(name))
        .join("notes")
}

fn sanitize_workspace_dir_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "default".to_string()
    } else {
        cleaned
    }
}

/// Walk upward from `start_dir` looking for `.rune/workspace.toml`.
/// Returns `(project_root, config_file_path)`.
pub fn find_project_workspace_file(start_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = Some(start_dir);
    while let Some(current) = dir {
        let candidate = current.join(".rune").join("workspace.toml");
        if candidate.is_file() {
            return Some((current.to_path_buf(), candidate));
        }
        dir = current.parent();
    }
    None
}

/// Load a `WorkspaceConfig` TOML file.
pub fn load_workspace_file(path: &Path) -> Result<WorkspaceConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    toml::from_str(&raw).map_err(|e| format!("invalid TOML in '{}': {}", path.display(), e))
}

/// Atomically save a project-scoped `.rune/workspace.toml`.
pub fn save_project_workspace(
    project_root: &Path,
    cfg: &WorkspaceConfig,
) -> Result<PathBuf, String> {
    let rune_dir = project_root.join(".rune");
    std::fs::create_dir_all(&rune_dir)
        .map_err(|e| format!("failed to create '{}': {}", rune_dir.display(), e))?;
    let path = rune_dir.join("workspace.toml");
    let body = toml::to_string_pretty(cfg)
        .map_err(|e| format!("failed to serialize workspace config: {}", e))?;
    atomic_write_sync(&path, body.as_bytes())?;
    Ok(path)
}

/// Load the global workspaces registry (`~/.rune/workspaces.toml`).
/// Returns an empty default config if the file does not exist.
pub fn load_global_workspaces(path: &Path) -> Result<GlobalWorkspacesConfig, String> {
    if !path.exists() {
        return Ok(GlobalWorkspacesConfig::default());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    toml::from_str(&raw).map_err(|e| format!("invalid TOML in '{}': {}", path.display(), e))
}

/// Insert or replace a workspace entry in `~/.rune/workspaces.toml`, optionally setting it as default.
pub fn upsert_global_workspace(
    path: &Path,
    cfg: WorkspaceConfig,
    set_default: bool,
) -> Result<(), String> {
    let mut global = load_global_workspaces(path)?;
    if set_default {
        global.default_workspace = Some(cfg.name.clone());
    }
    if let Some(existing) = global.workspaces.iter_mut().find(|w| w.name == cfg.name) {
        *existing = cfg;
    } else {
        global.workspaces.push(cfg);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
    }
    let body = toml::to_string_pretty(&global)
        .map_err(|e| format!("failed to serialize global workspaces: {}", e))?;
    atomic_write_sync(path, body.as_bytes())
}

/// Remove a workspace entry by name from `~/.rune/workspaces.toml`.
/// Clears `default_workspace` if it pointed to the removed workspace.
/// Does NOT delete the workspace's `work_dir`, local notes, or remote `rune notes` notebook.
pub fn remove_global_workspace(path: &Path, name: &str) -> Result<bool, String> {
    let mut global = load_global_workspaces(path)?;
    let before = global.workspaces.len();
    global.workspaces.retain(|w| w.name != name);
    if global.workspaces.len() == before {
        return Ok(false);
    }
    if global.default_workspace.as_deref() == Some(name) {
        global.default_workspace = None;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
    }
    let body = toml::to_string_pretty(&global)
        .map_err(|e| format!("failed to serialize global workspaces: {}", e))?;
    atomic_write_sync(path, body.as_bytes())?;
    Ok(true)
}

fn atomic_write_sync(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, bytes)
        .map_err(|e| format!("failed to write '{}': {}", tmp.display(), e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        format!(
            "failed to rename '{}' to '{}': {}",
            tmp.display(),
            path.display(),
            e
        )
    })
}

fn resolve_from_config(
    cfg: WorkspaceConfig,
    source: WorkspaceSource,
    base_dir: Option<&Path>,
) -> ResolvedWorkspace {
    let work_dir = match cfg.work_dir.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let expanded = expand_tilde(raw.trim());
            if expanded.is_absolute() {
                expanded
            } else if let Some(base) = base_dir {
                base.join(expanded)
            } else {
                expanded
            }
        }
        _ => match base_dir {
            Some(base) => base.to_path_buf(),
            None => default_global_work_dir(&cfg.name),
        },
    };

    let local_notes_dir = if cfg.backend == WorkspaceBackendKind::Local {
        let dir = match cfg.local.as_ref().map(|l| l.path.trim()) {
            Some(raw) if !raw.is_empty() => {
                let expanded = expand_tilde(raw);
                if expanded.is_absolute() {
                    expanded
                } else {
                    work_dir.join(expanded)
                }
            }
            _ => match base_dir {
                Some(_) => work_dir.join(".rune").join("notes"),
                None => default_global_notes_dir(&cfg.name),
            },
        };
        Some(dir)
    } else {
        None
    };

    ResolvedWorkspace {
        config: cfg,
        source,
        work_dir,
        local_notes_dir,
    }
}

/// Resolve the active workspace following the finalized precedence order:
/// 1. CLI overrides (`--notes-url`/`--notebook`, `--local-dir`, or `--workspace <name>`)
/// 2. Nearest `.rune/workspace.toml` searching upward from `cwd`
/// 3. Global `~/.rune/workspaces.toml` entry whose explicit `work_dir` is the deepest match for `cwd`
///    (preferring `default_workspace` on identical `work_dir` ties)
/// 4. `~/.rune/workspaces.toml` `default_workspace`
/// 5. `None` (no workspace configured yet — TUI opens onboarding/selector)
pub fn resolve_workspace(
    cwd: &Path,
    global_path: &Path,
    cli: &CliWorkspaceOverride,
) -> Result<Option<ResolvedWorkspace>, String> {
    // 1. Explicit CLI overrides
    if !cli.is_empty() {
        // 1a. Named workspace lookup from global registry
        if let Some(ref name) = cli.name {
            if cli.notes_url.is_none() && cli.notebook.is_none() && cli.local_dir.is_none() {
                let global = load_global_workspaces(global_path)?;
                let found = global
                    .workspaces
                    .into_iter()
                    .find(|w| w.name == *name)
                    .ok_or_else(|| {
                        format!(
                            "workspace '{}' not found in {}",
                            name,
                            global_path.display()
                        )
                    })?;
                let mut resolved = resolve_from_config(
                    found,
                    WorkspaceSource::GlobalRegistry {
                        name: name.clone(),
                        path: global_path.to_path_buf(),
                    },
                    None,
                );
                if let Some(ref wd) = cli.work_dir {
                    resolved.work_dir = expand_tilde(wd);
                }
                return Ok(Some(resolved));
            }
        }

        // 1b. Direct notes binding override
        if let (Some(url), Some(notebook)) = (cli.notes_url.as_ref(), cli.notebook.as_ref()) {
            let cfg = WorkspaceConfig {
                name: cli.name.clone().unwrap_or_else(|| notebook.clone()),
                work_dir: cli.work_dir.clone(),
                backend: WorkspaceBackendKind::Notes,
                notes: Some(NotesBinding {
                    url: url.clone(),
                    notebook: notebook.clone(),
                }),
                local: None,
                remote_agent: None,
            };
            return Ok(Some(resolve_from_config(
                cfg,
                WorkspaceSource::Cli,
                Some(cwd),
            )));
        }

        // 1c. Direct local directory override
        if let Some(ref local_dir) = cli.local_dir {
            let name = cli.name.clone().unwrap_or_else(|| {
                cwd.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("local")
                    .to_string()
            });
            let cfg = WorkspaceConfig {
                name,
                work_dir: cli.work_dir.clone(),
                backend: WorkspaceBackendKind::Local,
                notes: None,
                local: Some(LocalBinding {
                    path: local_dir.clone(),
                }),
                remote_agent: None,
            };
            return Ok(Some(resolve_from_config(
                cfg,
                WorkspaceSource::Cli,
                Some(cwd),
            )));
        }

        return Err(
            "incomplete workspace CLI flags: provide --workspace <name>, both --notes-url and --notebook, or --local-dir"
                .to_string(),
        );
    }

    // 2. Project `.rune/workspace.toml` (highest config-file priority)
    if let Some((project_root, file_path)) = find_project_workspace_file(cwd) {
        let cfg = load_workspace_file(&file_path)?;
        return Ok(Some(resolve_from_config(
            cfg,
            WorkspaceSource::ProjectFile(file_path),
            Some(&project_root),
        )));
    }

    // 3. Global `~/.rune/workspaces.toml`:
    //    3a. Deepest explicit `work_dir` matching `cwd` (component-aware prefix match)
    //    3b. Fall back to `default_workspace`
    let global = load_global_workspaces(global_path)?;
    let cwd_canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let default_name = global.default_workspace.clone();

    let best_match = global
        .workspaces
        .iter()
        .enumerate()
        .filter_map(|(idx, cfg)| {
            let raw = cfg.work_dir.as_deref()?.trim();
            if raw.is_empty() {
                return None;
            }
            let expanded = expand_tilde(raw);
            if !expanded.is_absolute() {
                return None;
            }
            let wd_canon = std::fs::canonicalize(&expanded).unwrap_or(expanded);
            if cwd_canon.starts_with(&wd_canon) {
                let depth = wd_canon.components().count();
                let is_default = default_name.as_deref() == Some(cfg.name.as_str());
                Some((idx, depth, is_default))
            } else {
                None
            }
        })
        .max_by_key(|&(_, depth, is_default)| (depth, is_default));

    if let Some((idx, _, _)) = best_match {
        let cfg = global.workspaces.into_iter().nth(idx).unwrap();
        let name = cfg.name.clone();
        return Ok(Some(resolve_from_config(
            cfg,
            WorkspaceSource::GlobalRegistry {
                name,
                path: global_path.to_path_buf(),
            },
            None,
        )));
    }

    if let Some(default_name) = default_name {
        if let Some(cfg) = global
            .workspaces
            .into_iter()
            .find(|w| w.name == default_name)
        {
            return Ok(Some(resolve_from_config(
                cfg,
                WorkspaceSource::GlobalRegistry {
                    name: default_name,
                    path: global_path.to_path_buf(),
                },
                None,
            )));
        }
    }

    // 5. None configured
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_precedence_project_over_global_and_cli_over_project() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("my-repo");
        let subdir = project.join("src").join("nested");
        std::fs::create_dir_all(&subdir).unwrap();
        let global_path = tmp.path().join("workspaces.toml");

        // Save global default
        let global_ws = WorkspaceConfig {
            name: "global-default".to_string(),
            work_dir: Some(tmp.path().join("global-work").to_string_lossy().to_string()),
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: tmp
                    .path()
                    .join("global-notes")
                    .to_string_lossy()
                    .to_string(),
            }),
            remote_agent: None,
        };
        upsert_global_workspace(&global_path, global_ws, true).unwrap();

        // Without project file -> picks global default
        let r = resolve_workspace(&subdir, &global_path, &CliWorkspaceOverride::default())
            .unwrap()
            .unwrap();
        assert_eq!(r.config.name, "global-default");
        assert!(matches!(r.source, WorkspaceSource::GlobalRegistry { .. }));

        // Add project `.rune/workspace.toml` -> overrides global, work_dir inferred as project root
        let proj_ws = WorkspaceConfig {
            name: "rune-dev".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "http://localhost:9527".to_string(),
                notebook: "Rune".to_string(),
            }),
            local: None,
            remote_agent: None,
        };
        let proj_file = save_project_workspace(&project, &proj_ws).unwrap();
        let r2 = resolve_workspace(&subdir, &global_path, &CliWorkspaceOverride::default())
            .unwrap()
            .unwrap();
        assert_eq!(r2.config.name, "rune-dev");
        assert_eq!(r2.work_dir, project);
        assert_eq!(r2.local_notes_dir, None);
        assert_eq!(r2.source, WorkspaceSource::ProjectFile(proj_file));

        // CLI override wins over project file
        let cli = CliWorkspaceOverride {
            local_dir: Some(".tmp-notes".to_string()),
            ..Default::default()
        };
        let r3 = resolve_workspace(&subdir, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r3.source, WorkspaceSource::Cli);
        assert_eq!(r3.config.backend, WorkspaceBackendKind::Local);
        assert_eq!(r3.local_notes_dir, Some(subdir.join(".tmp-notes")));
    }

    #[test]
    fn test_resolve_project_local_relative_path() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let global_path = tmp.path().join("workspaces.toml");

        let cfg = WorkspaceConfig {
            name: "offline-proj".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        save_project_workspace(&project, &cfg).unwrap();

        let resolved = resolve_workspace(&project, &global_path, &CliWorkspaceOverride::default())
            .unwrap()
            .unwrap();
        assert_eq!(resolved.work_dir, project);
        assert_eq!(
            resolved.local_notes_dir,
            Some(project.join(".rune").join("notes"))
        );
    }

    #[test]
    fn test_resolve_none_when_unconfigured() {
        let tmp = tempfile::tempdir().unwrap();
        let global_path = tmp.path().join("workspaces.toml");
        let resolved =
            resolve_workspace(tmp.path(), &global_path, &CliWorkspaceOverride::default()).unwrap();
        assert!(resolved.is_none());
    }

    #[test]
    fn test_remove_global_workspace_clears_default() {
        let tmp = tempfile::tempdir().unwrap();
        let global_path = tmp.path().join("workspaces.toml");
        let ws1 = WorkspaceConfig {
            name: "alpha".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        let ws2 = WorkspaceConfig {
            name: "beta".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "http://localhost:9527".to_string(),
                notebook: "Rune".to_string(),
            }),
            local: None,
            remote_agent: None,
        };
        upsert_global_workspace(&global_path, ws1, true).unwrap();
        upsert_global_workspace(&global_path, ws2, false).unwrap();

        assert!(remove_global_workspace(&global_path, "alpha").unwrap());
        assert!(!remove_global_workspace(&global_path, "missing").unwrap());

        let loaded = load_global_workspaces(&global_path).unwrap();
        assert_eq!(loaded.default_workspace, None);
        assert_eq!(loaded.workspaces.len(), 1);
        assert_eq!(loaded.workspaces[0].name, "beta");
    }

    #[test]
    fn test_resolve_global_workspace_matches_cwd_over_default() {
        let tmp = tempfile::tempdir().unwrap();
        let global_path = tmp.path().join("workspaces.toml");

        let rune_dir = tmp.path().join("side").join("rune");
        let rune_sub = rune_dir.join("src").join("tui");
        let rune_sibling = tmp.path().join("side").join("rune-extra");
        let nested_dir = rune_dir.join("vendor").join("subproj");
        let pipelines_dir = tmp.path().join("work").join("concourse-pipelines");
        let elsewhere = tmp.path().join("other");

        for d in [
            &rune_sub,
            &rune_sibling,
            &nested_dir,
            &pipelines_dir,
            &elsewhere,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mk_ws = |name: &str, dir: &Path| WorkspaceConfig {
            name: name.to_string(),
            work_dir: Some(dir.to_string_lossy().to_string()),
            backend: WorkspaceBackendKind::Notes,
            notes: Some(NotesBinding {
                url: "https://example.com".to_string(),
                notebook: name.to_string(),
            }),
            local: None,
            remote_agent: None,
        };

        upsert_global_workspace(&global_path, mk_ws("rune", &rune_dir), false).unwrap();
        upsert_global_workspace(&global_path, mk_ws("subproj", &nested_dir), false).unwrap();
        // concourse-pipelines is the default_workspace
        upsert_global_workspace(
            &global_path,
            mk_ws("concourse-pipelines", &pipelines_dir),
            true,
        )
        .unwrap();

        let cli = CliWorkspaceOverride::default();

        // In rune/src/tui -> matches `rune` even though default_workspace is concourse-pipelines
        let r_rune = resolve_workspace(&rune_sub, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_rune.config.name, "rune");

        // In nested subproj -> deepest match `subproj` wins over `rune`
        let r_sub = resolve_workspace(&nested_dir, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_sub.config.name, "subproj");

        // Sibling prefix collision `rune-extra` must NOT match `rune` -> falls back to default
        let r_sib = resolve_workspace(&rune_sibling, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_sib.config.name, "concourse-pipelines");

        // Unrelated directory -> falls back to default_workspace
        let r_other = resolve_workspace(&elsewhere, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_other.config.name, "concourse-pipelines");

        // Tie on identical work_dir -> prefers default_workspace
        upsert_global_workspace(&global_path, mk_ws("rune-alt", &rune_dir), true).unwrap();
        let r_tie = resolve_workspace(&rune_dir, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_tie.config.name, "rune-alt");

        // Project .rune/workspace.toml still beats global work_dir matching
        let proj_cfg = WorkspaceConfig {
            name: "proj-override".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        save_project_workspace(&rune_dir, &proj_cfg).unwrap();
        let r_proj = resolve_workspace(&rune_sub, &global_path, &cli)
            .unwrap()
            .unwrap();
        assert_eq!(r_proj.config.name, "proj-override");
    }

    #[test]
    fn test_remote_agent_config_toml_roundtrip_and_backward_compat() {
        let legacy_toml = r#"
name = "legacy"
backend = "notes"

[notes]
url = "https://notes.example.com"
notebook = "Ops"
"#;
        let legacy: WorkspaceConfig = toml::from_str(legacy_toml).unwrap();
        assert!(legacy.remote_agent.is_none());

        let with_defaults_toml = r#"
name = "ops"
backend = "notes"

[notes]
url = "https://notes.example.com"
notebook = "Ops"

[remote_agent]
enabled = true
name = "workbox"
"#;
        let parsed: WorkspaceConfig = toml::from_str(with_defaults_toml).unwrap();
        let w = parsed
            .remote_agent
            .clone()
            .expect("remote_agent section parsed");
        assert!(w.enabled);
        assert_eq!(w.name, "workbox");
        assert!(!w.allow_others);
        assert!(!w.allow_ai);
        assert!(w.description.is_none());

        let roundtrip = toml::to_string(&parsed).unwrap();
        let reparsed: WorkspaceConfig = toml::from_str(&roundtrip).unwrap();
        assert_eq!(reparsed, parsed);

        let with_desc_toml = r#"
name = "ops"
backend = "notes"

[notes]
url = "https://notes.example.com"
notebook = "Ops"

[remote_agent]
enabled = true
name = "workbox"
allow_others = true
allow_ai = true
description = "Prod log viewer"
"#;
        let parsed_full: WorkspaceConfig = toml::from_str(with_desc_toml).unwrap();
        let wf = parsed_full.remote_agent.unwrap();
        assert!(wf.allow_others);
        assert!(wf.allow_ai);
        assert_eq!(wf.description.as_deref(), Some("Prod log viewer"));
    }

    #[test]
    fn test_validate_remote_agent_name_rules() {
        assert_eq!(validate_remote_agent_name("workbox").unwrap(), "workbox");
        assert_eq!(
            validate_remote_agent_name("  dev.box_1-a  ").unwrap(),
            "dev.box_1-a"
        );
        assert!(validate_remote_agent_name(&"a".repeat(32)).is_ok());

        assert!(validate_remote_agent_name("").is_err());
        assert!(validate_remote_agent_name("   ").is_err());
        assert!(validate_remote_agent_name("bad name").is_err());
        assert!(validate_remote_agent_name("a/b").is_err());
        assert!(validate_remote_agent_name("工作站").is_err());
        assert!(validate_remote_agent_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn test_validate_remote_agent_description_unicode_scalar_limit() {
        assert_eq!(validate_remote_agent_description(None).unwrap(), None);
        assert_eq!(
            validate_remote_agent_description(Some("   ")).unwrap(),
            None
        );
        assert_eq!(
            validate_remote_agent_description(Some("  Prod logs  ")).unwrap(),
            Some("Prod logs".to_string())
        );

        let cjk_60 = "中".repeat(60); // 180 bytes, 60 Unicode scalar values -> OK
        assert_eq!(cjk_60.len(), 180);
        assert_eq!(
            validate_remote_agent_description(Some(&cjk_60)).unwrap(),
            Some(cjk_60)
        );

        let cjk_80 = "字".repeat(80);
        assert!(validate_remote_agent_description(Some(&cjk_80)).is_ok());

        let cjk_81 = "字".repeat(81);
        assert!(validate_remote_agent_description(Some(&cjk_81)).is_err());

        let ascii_81 = "a".repeat(81);
        assert!(validate_remote_agent_description(Some(&ascii_81)).is_err());
    }

    #[test]
    fn test_sanitize_remote_agent_name() {
        let s = sanitize_remote_agent_name("My Ops/Box!");
        assert_eq!(s, "My-Ops-Box");
        assert!(validate_remote_agent_name(&s).is_ok());

        let empty = sanitize_remote_agent_name("///");
        assert!(validate_remote_agent_name(&empty).is_ok());

        let long = sanitize_remote_agent_name(&"x".repeat(45));
        assert_eq!(long.len(), 32);
        assert!(validate_remote_agent_name(&long).is_ok());
    }

    #[test]
    fn test_parse_remote_agent_task_timeout_and_serde() {
        assert_eq!(parse_remote_agent_task_timeout("").unwrap(), None);
        assert_eq!(parse_remote_agent_task_timeout("   ").unwrap(), None);
        assert_eq!(parse_remote_agent_task_timeout("0").unwrap(), Some(0));
        assert_eq!(parse_remote_agent_task_timeout(" 300 ").unwrap(), Some(300));
        assert!(parse_remote_agent_task_timeout("-5").is_err());
        assert!(parse_remote_agent_task_timeout("abc").is_err());
        assert!(parse_remote_agent_task_timeout("12.5").is_err());

        let none_cfg = RemoteAgentConfig {
            enabled: true,
            name: "devbox".to_string(),
            task_timeout_secs: None,
            ..Default::default()
        };
        let none_toml = toml::to_string(&none_cfg).unwrap();
        assert!(!none_toml.contains("task_timeout_secs"));
        let decoded_none: RemoteAgentConfig = toml::from_str(&none_toml).unwrap();
        assert_eq!(decoded_none.task_timeout_secs, None);

        let zero_cfg = RemoteAgentConfig {
            enabled: true,
            name: "devbox".to_string(),
            task_timeout_secs: Some(0),
            ..Default::default()
        };
        let zero_toml = toml::to_string(&zero_cfg).unwrap();
        assert!(zero_toml.contains("task_timeout_secs = 0"));
        let decoded_zero: RemoteAgentConfig = toml::from_str(&zero_toml).unwrap();
        assert_eq!(decoded_zero.task_timeout_secs, Some(0));

        let custom_cfg = RemoteAgentConfig {
            enabled: true,
            name: "devbox".to_string(),
            task_timeout_secs: Some(600),
            ..Default::default()
        };
        let custom_toml = toml::to_string(&custom_cfg).unwrap();
        assert!(custom_toml.contains("task_timeout_secs = 600"));
        let decoded_custom: RemoteAgentConfig = toml::from_str(&custom_toml).unwrap();
        assert_eq!(decoded_custom.task_timeout_secs, Some(600));
    }

    #[test]
    fn test_remote_agent_roles_normalize_and_serde() {
        let legacy: RemoteAgentConfig = toml::from_str("enabled = true\nname = \"dev\"\n").unwrap();
        assert!(legacy.roles.is_empty());

        let parsed: RemoteAgentConfig =
            toml::from_str("enabled = true\nname = \"dev\"\nroles = [\"Rust\", \"test\"]\n")
                .unwrap();
        assert_eq!(parsed.roles, vec!["Rust", "test"]);
        assert_eq!(
            normalize_remote_agent_roles(&[" Rust, test ".into(), "rust".into(), "bad/tag".into()]),
            vec!["rust", "test"]
        );
        assert!(!legacy.allow_peer_delegate);
        let peer: RemoteAgentConfig =
            toml::from_str("enabled = true\nname = \"rev\"\nallow_peer_delegate = true\n").unwrap();
        assert!(peer.allow_peer_delegate);
    }
}
