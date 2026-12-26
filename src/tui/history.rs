use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tui::app::ChatEntry;
use crate::tui::bang_history::format_shell_context;
use crate::workspace::{ResolvedWorkspace, WorkspaceSource};

const HISTORY_VERSION: u32 = 2;

/// Per-turn token, context window, and timing metadata attached to an assistant reply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnMeta {
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default)]
    pub tokens_in: u32,
    #[serde(default)]
    pub tokens_out: u32,
    #[serde(default)]
    pub total_tokens: u32,
    #[serde(default)]
    pub context_tokens: usize,
    #[serde(default)]
    pub context_window: usize,
    #[serde(default)]
    pub steps: u32,
    #[serde(default)]
    pub duration_ms: u64,
}

impl TurnMeta {
    /// Compact one-line summary rendered below each assistant response.
    pub fn summary_line(&self) -> String {
        let mut parts = vec![format!(
            "{} in · {} out",
            format_tokens(self.tokens_in as u64),
            format_tokens(self.tokens_out as u64)
        )];
        if self.context_window > 0 {
            parts.push(format!(
                "ctx {}/{}",
                format_tokens(self.context_tokens as u64),
                format_tokens(self.context_window as u64)
            ));
        } else if self.context_tokens > 0 {
            parts.push(format!("ctx {}", format_tokens(self.context_tokens as u64)));
        }
        if self.steps > 0 {
            let unit = if self.steps == 1 { "step" } else { "steps" };
            parts.push(format!("{} {}", self.steps, unit));
        }
        if self.duration_ms > 0 {
            parts.push(format_duration(self.duration_ms));
        }
        parts.join(" · ")
    }
}

/// Cumulative usage snapshot persisted alongside a workspace's conversation history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsage {
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub context_tokens: usize,
    #[serde(default)]
    pub context_window: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thinking: Option<String>,
}

impl SessionUsage {
    pub fn apply_turn(&mut self, meta: &TurnMeta) {
        self.tokens_in = self.tokens_in.saturating_add(meta.tokens_in as u64);
        self.tokens_out = self.tokens_out.saturating_add(meta.tokens_out as u64);
        self.context_tokens = meta.context_tokens;
        self.context_window = meta.context_window;
        if !meta.model.is_empty() {
            self.last_model = Some(meta.model.clone());
        }
        if meta.thinking.is_some() {
            self.last_thinking = meta.thinking.clone();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tokens_in == 0 && self.tokens_out == 0 && self.context_tokens == 0
    }

    /// Compact status-bar badge (e.g. `in:12.4k out:830 ctx:3.1k/128k`).
    pub fn status_badge(&self) -> String {
        let mut s = format!(
            "in:{} out:{}",
            format_tokens(self.tokens_in),
            format_tokens(self.tokens_out)
        );
        if self.context_window > 0 {
            s.push_str(&format!(
                " ctx:{}/{}",
                format_tokens(self.context_tokens as u64),
                format_tokens(self.context_window as u64)
            ));
        } else if self.context_tokens > 0 {
            s.push_str(&format!(
                " ctx:{}",
                format_tokens(self.context_tokens as u64)
            ));
        }
        s
    }
}

/// Format a duration compactly (`1.8s`, `20m4.8s`, `1h5m3.2s`).
pub fn format_duration(duration_ms: u64) -> String {
    let total_tenths = duration_ms.saturating_add(50) / 100;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let hours = total_mins / 60;

    if hours > 0 {
        format!("{}h{}m{}.{}s", hours, mins, secs, tenths)
    } else if total_mins > 0 {
        format!("{}m{}.{}s", mins, secs, tenths)
    } else {
        format!("{}.{}s", secs, tenths)
    }
}

/// Format a token count compactly (`830`, `12.4k`, `128k`, `1.2M`).
pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 100_000 {
        format!("{}k", (n + 500) / 1_000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PersistedEntry {
    User {
        content: String,
    },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default)]
        duration_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedHistoryFile {
    version: u32,
    #[serde(default)]
    usage: SessionUsage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    input_history: Vec<String>,
    #[serde(default)]
    entries: Vec<PersistedEntry>,
}

/// Resolve the on-disk history file path for a workspace.
/// - Project workspace: `<work_dir>/.rune/tui_history.json`
/// - Global workspace: `~/.rune/workspaces/<name>/tui_history.json`
/// - CLI override: `<work_dir>/.rune/tui_history.json`
pub fn history_path_for(ws: &ResolvedWorkspace) -> PathBuf {
    match &ws.source {
        WorkspaceSource::ProjectFile(pf) => {
            pf.parent().unwrap_or(&ws.work_dir).join("tui_history.json")
        }
        WorkspaceSource::GlobalRegistry { name, .. } => {
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            let dir_name = if safe.is_empty() || safe == "." || safe == ".." {
                "default".to_string()
            } else {
                safe
            };
            crate::config::data_dir()
                .join("workspaces")
                .join(dir_name)
                .join("tui_history.json")
        }
        WorkspaceSource::Cli => ws.work_dir.join(".rune").join("tui_history.json"),
    }
}

fn inflate_entries(items: Vec<PersistedEntry>) -> Vec<ChatEntry> {
    items
        .into_iter()
        .map(|item| match item {
            PersistedEntry::User { content } => ChatEntry::User(content),
            PersistedEntry::Assistant { content, meta } => ChatEntry::Assistant { content, meta },
            PersistedEntry::Tool {
                name,
                args_preview,
                done,
                is_error,
                output_preview,
            } => ChatEntry::Tool {
                name,
                args_preview,
                done,
                is_error,
                output_preview,
            },
            PersistedEntry::Shell {
                id,
                command,
                output,
                done,
                exit_code,
                duration_ms,
            } => ChatEntry::Shell {
                id,
                command,
                output,
                done,
                exit_code,
                duration_ms,
                record: true,
            },
        })
        .collect()
}

/// Load persisted conversation entries, cumulative usage metadata, and input history from disk.
/// Seamlessly reads v2 envelope format (falling back to `User` entries if `input_history` is empty)
/// and legacy v1 entry arrays.
pub fn load_history_bundle(path: &Path) -> (Vec<ChatEntry>, SessionUsage, Vec<String>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (Vec::new(), SessionUsage::default(), Vec::new());
    };
    if let Ok(file) = serde_json::from_str::<PersistedHistoryFile>(&raw) {
        let entries = inflate_entries(file.entries);
        let input_history = if file.input_history.is_empty() {
            extract_user_inputs(&entries)
        } else {
            file.input_history
        };
        return (entries, file.usage, input_history);
    }
    if let Ok(legacy) = serde_json::from_str::<Vec<PersistedEntry>>(&raw) {
        let entries = inflate_entries(legacy);
        let input_history = extract_user_inputs(&entries);
        return (entries, SessionUsage::default(), input_history);
    }
    (Vec::new(), SessionUsage::default(), Vec::new())
}

fn extract_user_inputs(entries: &[ChatEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| match e {
            ChatEntry::User(s) if !s.trim().is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// Atomically save conversation entries (`User`, `Assistant`, `Tool`), usage stats, and input history.
/// Ephemeral `System` notices are intentionally omitted to keep restarts clean.
pub fn save_history_bundle(
    path: &Path,
    entries: &[ChatEntry],
    usage: &SessionUsage,
    input_history: &[String],
) -> Result<(), String> {
    let persisted: Vec<PersistedEntry> = entries
        .iter()
        .filter_map(|e| match e {
            ChatEntry::User(content) => Some(PersistedEntry::User {
                content: content.clone(),
            }),
            ChatEntry::Assistant { content, meta } => Some(PersistedEntry::Assistant {
                content: content.clone(),
                meta: meta.clone(),
            }),
            ChatEntry::Tool {
                name,
                args_preview,
                done,
                is_error,
                output_preview,
            } => Some(PersistedEntry::Tool {
                name: name.clone(),
                args_preview: args_preview.clone(),
                done: *done,
                is_error: *is_error,
                output_preview: output_preview.clone(),
            }),
            ChatEntry::Shell {
                id,
                command,
                output,
                done,
                exit_code,
                duration_ms,
                record,
            } if *record => Some(PersistedEntry::Shell {
                id: *id,
                command: command.clone(),
                output: output.clone(),
                done: *done,
                exit_code: *exit_code,
                duration_ms: *duration_ms,
            }),
            ChatEntry::Shell { .. } | ChatEntry::System(_) => None,
        })
        .collect();

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
    }
    let file = PersistedHistoryFile {
        version: HISTORY_VERSION,
        usage: usage.clone(),
        input_history: input_history.to_vec(),
        entries: persisted,
    };
    let body = serde_json::to_string_pretty(&file)
        .map_err(|e| format!("failed to serialize history: {}", e))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body.as_bytes())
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

/// Remove the history file if it exists (used by `/clear`).
pub fn clear_history_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Extract `(role, content)` conversation turns for `Agent::replace_conversation_history`.
pub fn to_agent_turns(entries: &[ChatEntry]) -> Vec<(String, String)> {
    entries
        .iter()
        .filter_map(|e| match e {
            ChatEntry::User(c) if !c.trim().is_empty() => Some(("user".to_string(), c.clone())),
            ChatEntry::Assistant { content, .. } if !content.trim().is_empty() => {
                Some(("assistant".to_string(), content.clone()))
            }
            ChatEntry::Shell {
                command,
                output,
                done: true,
                exit_code,
                duration_ms,
                record: true,
                ..
            } => Some((
                "user".to_string(),
                format_shell_context(Path::new("."), command, *exit_code, *duration_ms, output),
            )),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{LocalBinding, WorkspaceBackendKind, WorkspaceConfig};

    #[test]
    fn test_history_path_project_vs_global() {
        let proj_cfg = WorkspaceConfig {
            name: "p1".to_string(),
            work_dir: None,
            backend: WorkspaceBackendKind::Local,
            notes: None,
            local: Some(LocalBinding {
                path: ".rune/notes".to_string(),
            }),
            remote_agent: None,
        };
        let proj_ws = ResolvedWorkspace {
            config: proj_cfg.clone(),
            source: WorkspaceSource::ProjectFile(PathBuf::from("/tmp/repo/.rune/workspace.toml")),
            work_dir: PathBuf::from("/tmp/repo"),
            local_notes_dir: Some(PathBuf::from("/tmp/repo/.rune/notes")),
        };
        assert_eq!(
            history_path_for(&proj_ws),
            PathBuf::from("/tmp/repo/.rune/tui_history.json")
        );

        let global_ws = ResolvedWorkspace {
            config: proj_cfg,
            source: WorkspaceSource::GlobalRegistry {
                name: "my ws".to_string(),
                path: PathBuf::from("/tmp/workspaces.toml"),
            },
            work_dir: PathBuf::from("/tmp/work"),
            local_notes_dir: None,
        };
        let gpath = history_path_for(&global_ws);
        assert!(gpath.ends_with("workspaces/my-ws/tui_history.json"));
    }

    #[test]
    fn test_history_v2_round_trip_with_usage_and_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".rune").join("tui_history.json");

        let meta = TurnMeta {
            model: "openrouter/auto".to_string(),
            thinking: Some("medium".to_string()),
            tokens_in: 4120,
            tokens_out: 310,
            total_tokens: 4430,
            context_tokens: 3120,
            context_window: 128000,
            steps: 2,
            duration_ms: 1840,
        };
        let mut usage = SessionUsage::default();
        usage.apply_turn(&meta);

        let entries = vec![
            ChatEntry::System("ephemeral notice".to_string()),
            ChatEntry::User("hi".to_string()),
            ChatEntry::Tool {
                name: "list_dir".to_string(),
                args_preview: "{}".to_string(),
                done: true,
                is_error: false,
                output_preview: "src/".to_string(),
            },
            ChatEntry::Assistant {
                content: "hello!".to_string(),
                meta: Some(meta.clone()),
            },
        ];
        let inputs = vec!["hi".to_string(), "/model test".to_string()];
        save_history_bundle(&path, &entries, &usage, &inputs).unwrap();
        let (loaded, loaded_usage, loaded_inputs) = load_history_bundle(&path);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded_usage, usage);
        assert_eq!(loaded_inputs, inputs);
        assert!(matches!(&loaded[0], ChatEntry::User(s) if s == "hi"));
        assert!(matches!(&loaded[1], ChatEntry::Tool { name, .. } if name == "list_dir"));
        assert!(matches!(
            &loaded[2],
            ChatEntry::Assistant { content, meta: Some(m) } if content == "hello!" && m == &meta
        ));
        assert_eq!(
            meta.summary_line(),
            "4.1k in · 310 out · ctx 3.1k/128k · 2 steps · 1.8s"
        );
        assert_eq!(usage.status_badge(), "in:4.1k out:310 ctx:3.1k/128k");

        let turns = to_agent_turns(&loaded);
        assert_eq!(
            turns,
            vec![
                ("user".to_string(), "hi".to_string()),
                ("assistant".to_string(), "hello!".to_string()),
            ]
        );

        clear_history_file(&path);
        let (after, after_usage, after_inputs) = load_history_bundle(&path);
        assert!(after.is_empty());
        assert!(after_usage.is_empty());
        assert!(after_inputs.is_empty());
    }

    #[test]
    fn test_load_legacy_v1_history_array() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tui_history.json");
        std::fs::write(
            &path,
            r#"[
                {"kind":"user","content":"old q"},
                {"kind":"assistant","content":"old a"}
            ]"#,
        )
        .unwrap();
        let (loaded, usage, loaded_inputs) = load_history_bundle(&path);
        assert_eq!(loaded.len(), 2);
        assert!(usage.is_empty());
        assert_eq!(loaded_inputs, vec!["old q".to_string()]);
        assert!(matches!(
            &loaded[1],
            ChatEntry::Assistant { content, meta: None } if content == "old a"
        ));
    }

    #[test]
    fn test_format_duration() {
        assert_eq!(format_duration(950), "1.0s");
        assert_eq!(format_duration(1_840), "1.8s");
        assert_eq!(format_duration(59_949), "59.9s");
        assert_eq!(format_duration(59_950), "1m0.0s");
        assert_eq!(format_duration(1_204_800), "20m4.8s");
        assert_eq!(format_duration(3_661_200), "1h1m1.2s");
    }

    #[test]
    fn test_shell_entry_persistence_skips_incognito() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tui_history.json");
        let entries = vec![
            ChatEntry::Shell {
                id: 1,
                command: "echo public".to_string(),
                output: "public\n".to_string(),
                done: true,
                exit_code: Some(0),
                duration_ms: 42,
                record: true,
            },
            ChatEntry::Shell {
                id: 2,
                command: "echo secret".to_string(),
                output: "secret\n".to_string(),
                done: true,
                exit_code: Some(0),
                duration_ms: 10,
                record: false,
            },
        ];
        save_history_bundle(&path, &entries, &SessionUsage::default(), &[]).unwrap();
        let (loaded, _, _) = load_history_bundle(&path);
        assert_eq!(loaded.len(), 1);
        assert!(matches!(
            &loaded[0],
            ChatEntry::Shell { command, output, exit_code: Some(0), record: true, .. }
                if command == "echo public" && output == "public\n"
        ));
    }

    #[test]
    fn test_to_agent_turns_includes_recorded_shell_only() {
        let entries = vec![
            ChatEntry::Shell {
                id: 1,
                command: "cargo test".to_string(),
                output: "ok".to_string(),
                done: true,
                exit_code: Some(0),
                duration_ms: 500,
                record: true,
            },
            ChatEntry::Shell {
                id: 2,
                command: "env".to_string(),
                output: "TOKEN=secret".to_string(),
                done: true,
                exit_code: Some(0),
                duration_ms: 5,
                record: false,
            },
            ChatEntry::Shell {
                id: 3,
                command: "sleep 1".to_string(),
                output: String::new(),
                done: false,
                exit_code: None,
                duration_ms: 0,
                record: true,
            },
        ];
        let turns = to_agent_turns(&entries);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].0, "user");
        assert!(turns[0].1.contains("$ cargo test"));
        assert!(turns[0].1.contains("ok"));
        assert!(!turns[0].1.contains("TOKEN=secret"));
    }

    #[test]
    fn test_legacy_v2_history_without_shell_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tui_history.json");
        std::fs::write(
            &path,
            r#"{
                "version": 2,
                "usage": {},
                "entries": [
                    {"kind":"user","content":"hi"},
                    {"kind":"assistant","content":"hello"}
                ]
            }"#,
        )
        .unwrap();
        let (loaded, _, _) = load_history_bundle(&path);
        assert_eq!(loaded.len(), 2);
    }
}
