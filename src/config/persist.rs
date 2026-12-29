use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Persist a new domain to the user's ~/.rune/rune.toml allowed_domains list.
/// Best-effort: if the file can't be read/written, silently skip.
pub fn persist_domain(domain: &str) {
    persist_policy_array("allowed_domains", domain);
}

/// Persist a new command to the user's ~/.rune/rune.toml allowed_commands list.
/// Best-effort: if the file can't be read/written, silently skip.
pub fn persist_command(command: &str) {
    persist_policy_array("allowed_commands", command);
}

/// Persist a path to allowed_paths_ro in ~/.rune/rune.toml.
pub fn persist_path_ro(path: &str) {
    persist_policy_array("allowed_paths_ro", path);
}

/// Persist a path to allowed_paths_rw in ~/.rune/rune.toml.
pub fn persist_path_rw(path: &str) {
    persist_policy_array("allowed_paths_rw", path);
}

/// Resolve the active config file that owns `[policy]` for persisting confirm-mode approvals.
///
/// Precedence matches `load_without_clap_path`: explicit path → `./rune.toml` →
/// `./.rune/rune.toml` → `~/.rune/rune.toml`. Among existing files, the first one
/// containing a `[policy]` table wins so we don't accidentally create a shadowing
/// `[policy]` section in a project config that omitted it.
pub fn resolve_policy_config_path(explicit_path: Option<&Path>) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit_path {
        candidates.push(p.to_path_buf());
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("rune.toml"));
        candidates.push(cwd.join(".rune").join("rune.toml"));
    }
    if let Ok(home) = env::var("HOME") {
        candidates.push(PathBuf::from(home).join(".rune").join("rune.toml"));
    }

    if let Some(path) = explicit_path.filter(|p| p.exists()) {
        return path.to_path_buf();
    }

    for candidate in &candidates {
        if let Ok(content) = fs::read_to_string(candidate) {
            if let Ok(doc) = content.parse::<toml::Table>() {
                if doc.contains_key("policy") {
                    return candidate.clone();
                }
            }
        }
    }

    if let Some(existing) = candidates.iter().find(|p| p.exists()) {
        return existing.clone();
    }

    candidates
        .into_iter()
        .last()
        .unwrap_or_else(|| PathBuf::from(".rune").join("rune.toml"))
}

/// Generic helper to persist a value into a policy array field.
pub fn persist_policy_array(field: &str, value: &str) {
    let config_path = match env::var("HOME") {
        Ok(h) => PathBuf::from(h).join(".rune").join("rune.toml"),
        Err(_) => return,
    };
    persist_policy_array_at(&config_path, field, value);
}

/// Inner helper: persist a value into a policy array field at an explicit config path.
/// Used by tests to avoid mutating the global HOME env var (which is not thread-safe).
pub fn persist_policy_array_at(config_path: &Path, field: &str, value: &str) {
    let content = match fs::read_to_string(config_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let mut doc: toml::Table = match content.parse() {
        Ok(d) => d,
        Err(_) => return,
    };

    let policy = doc
        .entry("policy")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut();
    let policy = match policy {
        Some(p) => p,
        None => return,
    };

    let arr = policy
        .entry(field)
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut();
    let arr = match arr {
        Some(a) => a,
        None => return,
    };

    if arr.iter().any(|v| v.as_str() == Some(value)) {
        return;
    }

    arr.push(toml::Value::String(value.to_string()));

    let new_content = doc.to_string();
    let _ = fs::write(config_path, new_content);
}
