use crate::serve::oauth::Role;
use crate::serve::ServerState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResourceInfo {
    pub uri: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
}

pub async fn list_resources(state: &ServerState, role: Role) -> Vec<McpResourceInfo> {
    let is_guest = role == Role::Guest;
    let notes = state.chat_db.list_notes().unwrap_or_default();
    let mut resources = Vec::new();

    resources.push(McpResourceInfo {
        uri: "rune://notebooks".to_string(),
        name: "All Notebooks".to_string(),
        description: Some("JSON summary of all available notebooks".to_string()),
        mime_type: Some("application/json".to_string()),
    });

    for n in notes {
        if is_guest && !n.public {
            continue;
        }
        let public_files = if is_guest {
            Some(
                state
                    .chat_db
                    .list_public_files(&n.id)
                    .into_iter()
                    .collect::<std::collections::HashSet<String>>(),
            )
        } else {
            None
        };

        resources.push(McpResourceInfo {
            uri: format!("rune://notes/{}", n.id),
            name: format!("Notebook: {}", n.name),
            description: Some(format!("FileList for notebook {}", n.name)),
            mime_type: Some("application/json".to_string()),
        });

        let md_dir = state.note_markdown_dir(&n.id);
        if let Ok(mut rd) = tokio::fs::read_dir(&md_dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                let fname = entry.file_name().to_string_lossy().to_string();
                if !fname.ends_with(".md") {
                    continue;
                }
                if let Some(ref allowed) = public_files {
                    if !allowed.contains(&fname) {
                        continue;
                    }
                }
                resources.push(McpResourceInfo {
                    uri: format!("rune://notes/{}/{}", n.id, fname),
                    name: format!("{}/{}", n.name, fname),
                    description: Some(format!("Markdown content of {} in {}", fname, n.name)),
                    mime_type: Some("text/markdown".to_string()),
                });
            }
        }
    }

    resources
}

pub async fn read_resource(state: &ServerState, uri: &str, role: Role) -> Result<Value, String> {
    let is_guest = role == Role::Guest;

    if uri == "rune://notebooks" {
        let notes = state.chat_db.list_notes().map_err(|e| e.to_string())?;
        let res: Vec<_> = notes
            .into_iter()
            .filter(|n| !is_guest || n.public)
            .map(|n| json!({"id": n.id, "name": n.name}))
            .collect();
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&res).unwrap_or_default()
            }]
        }));
    }

    let prefix = "rune://notes/";
    if let Some(path) = uri.strip_prefix(prefix) {
        let parts: Vec<&str> = path.splitn(2, '/').collect();
        if parts.len() == 1 {
            let note_id = parts[0];
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            if is_guest && !state.chat_db.is_note_public(note_id) {
                return Err("Forbidden: notebook is private".to_string());
            }
            let md_dir = state.note_markdown_dir(note_id);
            let mut files = Vec::new();
            if let Ok(mut rd) = tokio::fs::read_dir(&md_dir).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    let fname = entry.file_name().to_string_lossy().to_string();
                    if fname.ends_with(".md")
                        && (!is_guest || state.chat_db.is_file_public(note_id, &fname))
                    {
                        files.push(fname);
                    }
                }
            }
            files.sort();
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&files).unwrap_or_default()
                }]
            }));
        } else if parts.len() == 2 {
            let note_id = parts[0];
            let filename = parts[1];
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            if !crate::serve::api::is_valid_filename(filename) {
                return Err(format!("Invalid filename: {}", filename));
            }
            if is_guest
                && (!state.chat_db.is_note_public(note_id)
                    || !state.chat_db.is_file_public(note_id, filename))
            {
                return Err("Forbidden: note or file is private".to_string());
            }
            let file_path = state.note_markdown_dir(note_id).join(filename);
            let content = tokio::fs::read_to_string(&file_path)
                .await
                .map_err(|e| format!("Resource file not found: {}", e))?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": content
                }]
            }));
        }
    }

    Err(format!("Resource not found: {}", uri))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RuneConfig;
    use crate::serve::db::ChatDb;
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::sync::{broadcast, RwLock};

    fn test_state(tmp: &TempDir) -> ServerState {
        let (admin_broadcast_tx, _) = broadcast::channel(256);
        let db_path = tmp.path().join("test.db");
        let db = ChatDb::open(&db_path).unwrap();
        ServerState {
            config: Arc::new(std::sync::RwLock::new(RuneConfig::default())),
            config_meta: Arc::new(crate::serve::ConfigMeta::default()),
            sessions: crate::serve::oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new(String::new())),
            models: Arc::new(RwLock::new(vec![])),
            rooms: Arc::new(RwLock::new(std::collections::HashMap::new())),
            global_default_model: Arc::new(RwLock::new("gpt-5-mini".into())),
            admin_broadcast_tx,
            chat_db: db,
            data_dir: tmp.path().join(".rune"),
            oauth_codes: crate::serve::oauth_pkce::AuthCodeStore::new(),
            oauth_tokens: crate::serve::oauth_pkce::OAuthTokenStore::new(),
            oauth_providers: Arc::new(RwLock::new(std::collections::HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(RwLock::new(crate::provider::ProviderRegistry::new())),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }

    #[tokio::test]
    async fn test_mcp_resources_enforce_visibility_for_guest() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        state
            .chat_db
            .create_note("priv-note", "Private Note", None)
            .unwrap();
        state.chat_db.set_note_public("priv-note", false).unwrap();
        let priv_dir = state.note_markdown_dir("priv-note");
        tokio::fs::create_dir_all(&priv_dir).await.unwrap();
        tokio::fs::write(priv_dir.join("secret.md"), "# SECRET")
            .await
            .unwrap();
        tokio::fs::write(priv_dir.join("flagged-pub.md"), "# STILL PRIVATE")
            .await
            .unwrap();
        state
            .chat_db
            .set_file_public("priv-note", "flagged-pub.md", true)
            .unwrap();

        state
            .chat_db
            .create_note("pub-note", "Public Note", None)
            .unwrap();
        state.chat_db.set_note_public("pub-note", true).unwrap();
        let pub_dir = state.note_markdown_dir("pub-note");
        tokio::fs::create_dir_all(&pub_dir).await.unwrap();
        tokio::fs::write(pub_dir.join("open.md"), "# OPEN")
            .await
            .unwrap();
        tokio::fs::write(pub_dir.join("hidden.md"), "# HIDDEN")
            .await
            .unwrap();
        state
            .chat_db
            .set_file_public("pub-note", "open.md", true)
            .unwrap();
        state
            .chat_db
            .set_file_public("pub-note", "hidden.md", false)
            .unwrap();

        // Guest list_resources
        let guest_uris: Vec<String> = list_resources(&state, Role::Guest)
            .await
            .into_iter()
            .map(|r| r.uri)
            .collect();
        assert!(guest_uris.contains(&"rune://notebooks".to_string()));
        assert!(guest_uris.contains(&"rune://notes/pub-note".to_string()));
        assert!(guest_uris.contains(&"rune://notes/pub-note/open.md".to_string()));
        assert!(!guest_uris.iter().any(|u| u.contains("priv-note")));
        assert!(!guest_uris.contains(&"rune://notes/pub-note/hidden.md".to_string()));

        // Guest read_resource on notebooks list
        let nb = read_resource(&state, "rune://notebooks", Role::Guest)
            .await
            .unwrap();
        let notes: Vec<Value> =
            serde_json::from_str(nb["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0]["id"], "pub-note");

        // Guest read_resource on private note list & private files denied
        assert!(read_resource(&state, "rune://notes/priv-note", Role::Guest)
            .await
            .is_err());
        assert!(
            read_resource(&state, "rune://notes/priv-note/secret.md", Role::Guest)
                .await
                .is_err()
        );
        assert!(
            read_resource(&state, "rune://notes/priv-note/flagged-pub.md", Role::Guest)
                .await
                .is_err()
        );
        assert!(
            read_resource(&state, "rune://notes/pub-note/hidden.md", Role::Guest)
                .await
                .is_err()
        );

        // Guest read_resource on public note list filters to public files
        let pub_list = read_resource(&state, "rune://notes/pub-note", Role::Guest)
            .await
            .unwrap();
        let files: Vec<String> =
            serde_json::from_str(pub_list["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(files, vec!["open.md"]);

        // Guest read_resource on public file allowed
        let open = read_resource(&state, "rune://notes/pub-note/open.md", Role::Guest)
            .await
            .unwrap();
        assert_eq!(open["contents"][0]["text"], "# OPEN");

        // User and Admin keep full access
        for role in [Role::User, Role::Admin] {
            let uris: Vec<String> = list_resources(&state, role.clone())
                .await
                .into_iter()
                .map(|r| r.uri)
                .collect();
            assert!(uris.contains(&"rune://notes/priv-note/secret.md".to_string()));
            let secret = read_resource(&state, "rune://notes/priv-note/secret.md", role)
                .await
                .unwrap();
            assert_eq!(secret["contents"][0]["text"], "# SECRET");
        }

        // Invalid note_id / filename rejected
        assert!(read_resource(&state, "rune://notes/../escape", Role::Admin)
            .await
            .is_err());
        assert!(
            read_resource(&state, "rune://notes/pub-note/../secret.md", Role::Admin)
                .await
                .is_err()
        );
    }
}
