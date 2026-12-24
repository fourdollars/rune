use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const MAX_BANG_HISTORY: usize = 500;
pub const DEFAULT_SHELL_OUTPUT_LIMIT: usize = 32 * 1024;
pub const DEFAULT_SHELL_CONTEXT_LIMIT: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BangInput {
    NotBang,
    Empty,
    Command { command: String, record: bool },
}

/// Parse raw input **before** calling `trim()` so `! ` (incognito) is detected accurately.
pub fn parse_bang_input(raw: &str) -> BangInput {
    let Some(rest) = raw.strip_prefix('!') else {
        return BangInput::NotBang;
    };
    let record = !rest.chars().next().is_some_and(|c| c.is_whitespace());
    let command = rest.trim().to_string();
    if command.is_empty() {
        return BangInput::Empty;
    }
    BangInput::Command { command, record }
}

pub fn default_bang_history_path() -> PathBuf {
    crate::config::data_dir().join("tui_bang_history.json")
}

pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Truncate `s` to at most `max_bytes` strictly on a UTF-8 char boundary.
/// Returns `(truncated_string, was_truncated)`.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

/// Format a completed user-initiated `!` shell command for AI conversation context.
pub fn format_shell_context(
    work_dir: &Path,
    command: &str,
    exit_code: Option<i32>,
    duration_ms: u64,
    output: &str,
) -> String {
    let code_str = match exit_code {
        Some(c) => c.to_string(),
        None => "unknown".to_string(),
    };
    let (body, truncated) = truncate_utf8_bytes(output, DEFAULT_SHELL_CONTEXT_LIMIT);
    let body_trimmed = body.trim_end_matches('\n');
    let mut msg = format!(
        "[Local shell command executed by user in {}]\n$ {}\n(exit code: {}, duration: {}ms)",
        work_dir.display(),
        command,
        code_str,
        duration_ms
    );
    if body_trimmed.is_empty() {
        msg.push_str("\n(no output)");
    } else {
        msg.push_str("\n```\n");
        msg.push_str(body_trimmed);
        msg.push_str("\n```");
        if truncated {
            msg.push_str("\n...(output truncated for context)");
        }
    }
    msg
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BangEntry {
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub last_used_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BangHistory {
    #[serde(default)]
    pub entries: Vec<BangEntry>,
}

impl BangHistory {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize bang history: {}", e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body.as_bytes())
            .map_err(|e| format!("failed to write '{}': {}", tmp.display(), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            format!(
                "failed to rename '{}' to '{}': {}",
                tmp.display(),
                path.display(),
                e
            )
        })
    }

    pub fn record(
        &mut self,
        cmd: &str,
        workspace: Option<&str>,
        exit_code: Option<i32>,
        now_secs: u64,
    ) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.cmd == trimmed) {
            existing.count = existing.count.saturating_add(1);
            existing.last_used_at = now_secs;
            existing.last_exit_code = exit_code;
            if let Some(ws) = workspace {
                existing.workspace = Some(ws.to_string());
            }
        } else {
            self.entries.push(BangEntry {
                cmd: trimmed.to_string(),
                workspace: workspace.map(|s| s.to_string()),
                count: 1,
                last_used_at: now_secs,
                last_exit_code: exit_code,
            });
        }
        if self.entries.len() > MAX_BANG_HISTORY {
            self.entries
                .sort_by_key(|e| (Reverse(e.last_used_at), Reverse(e.count)));
            self.entries.truncate(MAX_BANG_HISTORY);
        }
    }

    pub fn remove(&mut self, cmd: &str) -> bool {
        let trimmed = cmd.trim();
        let before = self.entries.len();
        self.entries.retain(|e| e.cmd != trimmed);
        self.entries.len() != before
    }

    /// Filter entries with case-insensitive multi-word AND matching.
    /// Ranked by `(prefix_match desc, same_workspace desc, last_used_at desc, count desc)`.
    pub fn filter(&self, query: &str, current_workspace: Option<&str>) -> Vec<&BangEntry> {
        let q_lower = query.trim().to_lowercase();
        let tokens: Vec<&str> = q_lower.split_whitespace().collect();
        let mut matched: Vec<(bool, bool, &BangEntry)> = self
            .entries
            .iter()
            .filter_map(|e| {
                let cmd_lower = e.cmd.to_lowercase();
                if !tokens.is_empty() && !tokens.iter().all(|tok| cmd_lower.contains(tok)) {
                    return None;
                }
                let is_prefix = !q_lower.is_empty() && cmd_lower.starts_with(&q_lower);
                let same_ws = current_workspace
                    .map(|ws| e.workspace.as_deref() == Some(ws))
                    .unwrap_or(false);
                Some((is_prefix, same_ws, e))
            })
            .collect();

        matched.sort_by_key(|(is_prefix, same_ws, e)| {
            (
                !*is_prefix,
                !*same_ws,
                Reverse(e.last_used_at),
                Reverse(e.count),
            )
        });
        matched.into_iter().map(|(_, _, e)| e).collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_bang_input_variants() {
        assert_eq!(parse_bang_input("hello"), BangInput::NotBang);
        assert_eq!(parse_bang_input("  !echo"), BangInput::NotBang);
        assert_eq!(parse_bang_input("!"), BangInput::Empty);
        assert_eq!(parse_bang_input("!   \t "), BangInput::Empty);
        assert_eq!(
            parse_bang_input("!ls -la"),
            BangInput::Command {
                command: "ls -la".to_string(),
                record: true,
            }
        );
        assert_eq!(
            parse_bang_input("! echo secret"),
            BangInput::Command {
                command: "echo secret".to_string(),
                record: false,
            }
        );
        assert_eq!(
            parse_bang_input("!\tls"),
            BangInput::Command {
                command: "ls".to_string(),
                record: false,
            }
        );
    }

    #[test]
    fn test_record_dedup_cap_and_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tui_bang_history.json");

        let mut hist = BangHistory::default();
        hist.record("git status", Some("/proj/a"), Some(0), 100);
        hist.record("git status", Some("/proj/b"), Some(1), 200);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist.entries[0].count, 2);
        assert_eq!(hist.entries[0].last_used_at, 200);
        assert_eq!(hist.entries[0].last_exit_code, Some(1));
        assert_eq!(hist.entries[0].workspace.as_deref(), Some("/proj/b"));

        for i in 0..(MAX_BANG_HISTORY + 25) {
            hist.record(
                &format!("cmd-{}", i),
                Some("/proj/a"),
                Some(0),
                300 + i as u64,
            );
        }
        assert_eq!(hist.len(), MAX_BANG_HISTORY);
        assert!(hist.entries.iter().all(|e| e.cmd != "git status"));

        hist.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let reloaded = BangHistory::load(&path);
        assert_eq!(reloaded.len(), MAX_BANG_HISTORY);
        assert_eq!(reloaded.entries[0].cmd, hist.entries[0].cmd);
    }

    #[test]
    fn test_remove_deletes_exact_command() {
        let mut hist = BangHistory::default();
        hist.record("git status", Some("/proj/a"), Some(0), 100);
        hist.record("git status -s", Some("/proj/a"), Some(0), 101);
        assert!(!hist.remove("git"));
        assert_eq!(hist.len(), 2);
        assert!(hist.remove("git status"));
        assert_eq!(hist.len(), 1);
        assert_eq!(hist.entries[0].cmd, "git status -s");
        assert!(!hist.remove("git status"));
    }

    #[test]
    fn test_filter_multiword_and_ranking() {
        let mut hist = BangHistory::default();
        hist.record("echo cargo test", Some("/proj/a"), Some(0), 500);
        hist.record("cargo test --features tui", Some("/proj/b"), Some(0), 400);
        hist.record("cargo test --lib", Some("/proj/a"), Some(0), 300);
        hist.record("git status -s", Some("/proj/a"), Some(0), 600);

        // Empty query: same workspace first, then recency.
        let all = hist.filter("", Some("/proj/a"));
        assert_eq!(all[0].cmd, "git status -s");
        assert_eq!(all[1].cmd, "echo cargo test");
        assert_eq!(all[2].cmd, "cargo test --lib");
        assert_eq!(all[3].cmd, "cargo test --features tui");

        // Multi-word AND + prefix priority + same workspace tie-breaker.
        let filtered = hist.filter("cargo t", Some("/proj/a"));
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0].cmd, "cargo test --lib");
        assert_eq!(filtered[1].cmd, "cargo test --features tui");
        assert_eq!(filtered[2].cmd, "echo cargo test");

        // Case-insensitive token matching across words.
        let tui = hist.filter("CARGO TUI", Some("/proj/a"));
        assert_eq!(tui.len(), 1);
        assert_eq!(tui[0].cmd, "cargo test --features tui");
    }

    #[test]
    fn test_truncate_utf8_bytes_respects_char_boundary() {
        let s = "你好世界🚀abc";
        let (out, truncated) = truncate_utf8_bytes(s, 7);
        assert!(truncated);
        assert_eq!(out, "你好");

        let (full, not_truncated) = truncate_utf8_bytes("short", 100);
        assert!(!not_truncated);
        assert_eq!(full, "short");
    }

    #[test]
    fn test_format_shell_context_truncates_and_labels() {
        let big = "a".repeat(DEFAULT_SHELL_CONTEXT_LIMIT + 500);
        let msg = format_shell_context(Path::new("/tmp/ws"), "cat big", Some(0), 120, &big);
        assert!(msg.contains("/tmp/ws"));
        assert!(msg.contains("$ cat big"));
        assert!(msg.contains("exit code: 0"));
        assert!(msg.contains("120ms"));
        assert!(msg.contains("output truncated for context"));

        let empty = format_shell_context(Path::new("/tmp/ws"), "true", Some(0), 5, "");
        assert!(empty.contains("(no output)"));
    }
}
