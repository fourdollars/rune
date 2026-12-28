use crate::serve::oauth::{AuthenticatedUser, Role};
use crate::serve::swarm_store::{
    validate_swarm_id, PostMessageParams, SwarmMessageKind, SwarmSenderType,
};
use crate::serve::ServerState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

pub fn get_available_tools(role: Role) -> Vec<McpToolInfo> {
    let mut tools = vec![
        McpToolInfo {
            name: "list_notebooks".to_string(),
            description: "List all notebooks in Rune Notes".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        McpToolInfo {
            name: "list_note_files".to_string(),
            description: "List files within a specific notebook".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" }
                },
                "required": ["note_id"]
            }),
        },
        McpToolInfo {
            name: "read_note_file".to_string(),
            description: "Read the content of a markdown file in a notebook".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" }
                },
                "required": ["note_id", "filename"]
            }),
        },
        McpToolInfo {
            name: "search_notes".to_string(),
            description: "Search notes content using search query".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search keyword" }
                },
                "required": ["query"]
            }),
        },
    ];

    if role == Role::User || role == Role::Admin {
        tools.push(McpToolInfo {
            name: "write_note_file".to_string(),
            description: "Create a new markdown file or completely overwrite an existing file in a notebook. For large files (>15KB), write the initial section with write_note_file and use append_note_file for subsequent chunks to prevent token truncation.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" },
                    "content": { "type": "string", "description": "Markdown content" }
                },
                "required": ["note_id", "filename", "content"]
            }),
        });

        tools.push(McpToolInfo {
            name: "append_note_file".to_string(),
            description: "Append markdown content to the end of a note file in a notebook (creates the file if it does not exist). Recommended for chunked streaming of large documents to prevent token truncation.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" },
                    "content": { "type": "string", "description": "Markdown content chunk to append" }
                },
                "required": ["note_id", "filename", "content"]
            }),
        });

        tools.push(McpToolInfo {
            name: "patch_note_file".to_string(),
            description: "Replace a specific section or snippet of text within an existing markdown note file without rewriting the entire file.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" },
                    "target_content": { "type": "string", "description": "Exact text snippet to find and replace" },
                    "replacement_content": { "type": "string", "description": "New replacement text" },
                    "replace_all": { "type": "boolean", "description": "If true, replace all occurrences; if false (default), replace only the first occurrence" }
                },
                "required": ["note_id", "filename", "target_content", "replacement_content"]
            }),
        });

        tools.push(McpToolInfo {
            name: "rename_note_file".to_string(),
            description: "Rename a markdown file within a notebook".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "old_filename": { "type": "string", "description": "Current filename" },
                    "new_filename": { "type": "string", "description": "New filename" }
                },
                "required": ["note_id", "old_filename", "new_filename"]
            }),
        });

        tools.push(McpToolInfo {
            name: "delete_note_file".to_string(),
            description: "Delete a markdown file from a notebook".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" }
                },
                "required": ["note_id", "filename"]
            }),
        });
    }

    if role == Role::Admin {
        tools.push(McpToolInfo {
            name: "create_notebook".to_string(),
            description: "Create a new notebook (Admin only)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Notebook name/ID" },
                    "icon": { "type": "string", "description": "Optional icon emoji/symbol" }
                },
                "required": ["name"]
            }),
        });

        tools.push(McpToolInfo {
            name: "rename_notebook".to_string(),
            description: "Rename an existing notebook (Admin only)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Existing notebook ID" },
                    "new_name": { "type": "string", "description": "New notebook name" }
                },
                "required": ["note_id", "new_name"]
            }),
        });

        tools.push(McpToolInfo {
            name: "delete_notebook".to_string(),
            description: "Delete a notebook (Admin only)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID to delete" }
                },
                "required": ["note_id"]
            }),
        });

        tools.push(McpToolInfo {
            name: "set_note_visibility".to_string(),
            description: "Set public/private visibility for a notebook (Admin only)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "public": { "type": "boolean", "description": "true for public, false for private" }
                },
                "required": ["note_id", "public"]
            }),
        });

        tools.push(McpToolInfo {
            name: "set_file_visibility".to_string(),
            description: "Set public/private visibility for a specific note file (Admin only)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "filename": { "type": "string", "description": "Filename" },
                    "public": { "type": "boolean", "description": "true for public, false for private" }
                },
                "required": ["note_id", "filename", "public"]
            }),
        });
    }

    tools.push(McpToolInfo {
        name: "swarm_list".to_string(),
        description: "List Swarm runs in a notebook (Guest: public notebooks only)".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "note_id": { "type": "string", "description": "Notebook ID" }
            },
            "required": ["note_id"]
        }),
    });

    tools.push(McpToolInfo {
        name: "swarm_read".to_string(),
        description: "Read messages from a Swarm board inside a notebook (Guest: public notebooks only)".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "note_id": { "type": "string", "description": "Notebook ID" },
                "swarm_id": { "type": "string", "description": "Swarm ID" },
                "after_seq": { "type": "integer", "description": "Return messages with seq greater than this value (default: 0)" },
                "limit": { "type": "integer", "description": "Maximum messages to return (default: 100, max: 500)" }
            },
            "required": ["note_id", "swarm_id"]
        }),
    });

    if role != Role::Guest {
        tools.push(McpToolInfo {
            name: "swarm_post".to_string(),
            description: "Post a structured message to a Swarm board you own (or Admin)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "swarm_id": { "type": "string", "description": "Swarm ID" },
                    "recipient": { "type": "string", "description": "Target agent name or '*' to broadcast" },
                    "kind": { "type": "string", "enum": ["brief", "update", "question", "review", "handoff", "final"], "description": "Message kind" },
                    "content": { "type": "string", "description": "Message content (markdown, max 16 KB)" },
                    "artifact_ref": { "type": "string", "description": "Optional markdown artifact filename reference" }
                },
                "required": ["note_id", "swarm_id", "kind", "content"]
            }),
        });
        tools.push(McpToolInfo {
            name: "swarm_dispatch".to_string(),
            description: "Dispatch an async Swarm task to an authorized online remote agent (owner or Admin)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "swarm_id": { "type": "string", "description": "Active Swarm ID" },
                    "agent_name": { "type": "string", "description": "Explicit online agent name" },
                    "role": { "type": "string", "description": "Capability role tag (e.g. 'rust', 'reviewer')" },
                    "prompt": { "type": "string", "description": "Self-contained task prompt" },
                    "queue_if_busy": { "type": "boolean", "description": "Queue when agent is busy (default: false)" }
                },
                "required": ["note_id", "swarm_id", "prompt"]
            }),
        });
        tools.push(McpToolInfo {
            name: "swarm_await".to_string(),
            description: "Wait concurrently for Swarm task_ids to complete (owner or Admin; partial success on timeout)".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "Notebook ID" },
                    "swarm_id": { "type": "string", "description": "Swarm ID" },
                    "task_ids": { "type": "array", "items": { "type": "string" }, "description": "Task IDs returned by swarm_dispatch" },
                    "timeout_secs": { "type": "integer", "description": "Per-task timeout in seconds (default: 120)" }
                },
                "required": ["note_id", "swarm_id", "task_ids"]
            }),
        });
    }

    tools
}

fn parse_swarm_kind(raw: &str) -> Result<SwarmMessageKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "brief" => Ok(SwarmMessageKind::Brief),
        "update" => Ok(SwarmMessageKind::Update),
        "question" => Ok(SwarmMessageKind::Question),
        "review" => Ok(SwarmMessageKind::Review),
        "handoff" => Ok(SwarmMessageKind::Handoff),
        "final" => Ok(SwarmMessageKind::Final),
        other => Err(format!("Invalid swarm message kind: '{}'", other)),
    }
}

pub async fn handle_tool_call(
    state: &ServerState,
    name: &str,
    args: Value,
    user: &AuthenticatedUser,
) -> Result<Value, String> {
    let role = user.role.clone();
    match name {
        "list_notebooks" => {
            let is_guest = role == Role::Guest;
            let notes = state.chat_db.list_notes().map_err(|e| e.to_string())?;
            let mut result = Vec::new();
            for n in notes {
                if is_guest && !n.public {
                    continue;
                }
                result.push(json!({
                    "id": n.id,
                    "name": n.name,
                    "public": n.public,
                }));
            }
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&result).unwrap_or_default()
                }]
            }))
        }
        "list_note_files" => {
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            let is_guest = role == Role::Guest;
            if is_guest && !state.chat_db.is_note_public(note_id) {
                return Err("Forbidden: notebook is private".to_string());
            }
            let md_dir = state.note_markdown_dir(note_id);
            let mut files: Vec<String> = Vec::new();
            if let Ok(mut rd) = tokio::fs::read_dir(&md_dir).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.ends_with(".md")
                        && (!is_guest || state.chat_db.is_file_public(note_id, &name))
                    {
                        files.push(name);
                    }
                }
            }
            files.sort();
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&files).unwrap_or_default()
                }]
            }))
        }
        "read_note_file" => {
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            if !crate::serve::api::is_valid_filename(filename) {
                return Err(format!("Invalid filename: {}", filename));
            }
            if role == Role::Guest
                && (!state.chat_db.is_note_public(note_id)
                    || !state.chat_db.is_file_public(note_id, filename))
            {
                return Err("Forbidden: note or file is private".to_string());
            }
            let file_path = state.note_markdown_dir(note_id).join(filename);
            let content = tokio::fs::read_to_string(&file_path)
                .await
                .map_err(|e| format!("Failed to read file: {}", e))?;
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": content
                }]
            }))
        }
        "search_notes" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or("Missing query")?;
            let is_guest = role == Role::Guest;
            let notes = state.chat_db.list_notes().map_err(|e| e.to_string())?;
            let q_lower = query.to_lowercase();
            let mut matches = Vec::new();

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
                        let file_path = entry.path();
                        if let Ok(content) = tokio::fs::read_to_string(&file_path).await {
                            let c_lower = content.to_lowercase();
                            let f_lower = fname.to_lowercase();
                            if c_lower.contains(&q_lower) || f_lower.contains(&q_lower) {
                                matches.push(json!({
                                    "note_id": n.id,
                                    "note_name": n.name,
                                    "filename": fname,
                                }));
                            }
                        }
                    }
                }
            }

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&matches).unwrap_or_default()
                }]
            }))
        }
        "write_note_file" => {
            if role == Role::Guest {
                return Err("Guest role is not permitted to mutate files".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or("Missing content")?;

            if !crate::serve::api::is_valid_filename(filename) {
                return Err(format!("Invalid filename: {}", filename));
            }

            let md_dir = state.note_markdown_dir(note_id);
            tokio::fs::create_dir_all(&md_dir)
                .await
                .map_err(|e| format!("Failed to create dir: {}", e))?;

            let file_path = md_dir.join(filename);
            crate::tools::atomic_write_file(&file_path, content)
                .await
                .map_err(|e| format!("Failed to write file: {}", e))?;

            let room = state.get_or_create_room(note_id).await;
            let fc = crate::serve::api::SseMsg::FileContent {
                note_id: note_id.to_string(),
                filename: filename.to_string(),
                content: content.to_string(),
            };
            crate::serve::api::broadcast_to_room(&room, &fc);
            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully saved {}/{}", note_id, filename)
                }]
            }))
        }
        "append_note_file" => {
            if role == Role::Guest {
                return Err("Guest role is not permitted to mutate files".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or("Missing content")?;

            if !crate::serve::api::is_valid_filename(filename) {
                return Err(format!("Invalid filename: {}", filename));
            }

            let md_dir = state.note_markdown_dir(note_id);
            tokio::fs::create_dir_all(&md_dir)
                .await
                .map_err(|e| format!("Failed to create dir: {}", e))?;

            let file_path = md_dir.join(filename);
            let existing = if file_path.exists() {
                tokio::fs::read_to_string(&file_path)
                    .await
                    .map_err(|e| format!("Failed to read existing file for append: {}", e))?
            } else {
                String::new()
            };
            let mut full_content = String::with_capacity(existing.len() + content.len());
            full_content.push_str(&existing);
            full_content.push_str(content);

            crate::tools::atomic_write_file(&file_path, &full_content)
                .await
                .map_err(|e| format!("Failed to append to file: {}", e))?;

            let room = state.get_or_create_room(note_id).await;
            let fc = crate::serve::api::SseMsg::FileContent {
                note_id: note_id.to_string(),
                filename: filename.to_string(),
                content: full_content,
            };
            crate::serve::api::broadcast_to_room(&room, &fc);
            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully appended to {}/{}", note_id, filename)
                }]
            }))
        }
        "patch_note_file" => {
            if role == Role::Guest {
                return Err("Guest role is not permitted to mutate files".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;
            let target_content = args
                .get("target_content")
                .and_then(|v| v.as_str())
                .ok_or("Missing target_content")?;
            let replacement_content = args
                .get("replacement_content")
                .and_then(|v| v.as_str())
                .ok_or("Missing replacement_content")?;
            let replace_all = args
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if !crate::serve::api::is_valid_filename(filename) {
                return Err(format!("Invalid filename: {}", filename));
            }

            let md_dir = state.note_markdown_dir(note_id);
            let file_path = md_dir.join(filename);
            if !file_path.exists() {
                return Err(format!("File not found: {}/{}", note_id, filename));
            }

            let existing = tokio::fs::read_to_string(&file_path)
                .await
                .map_err(|e| format!("Failed to read file: {}", e))?;

            if !existing.contains(target_content) {
                return Err("Target content not found in file".to_string());
            }

            let new_content = if replace_all {
                existing.replace(target_content, replacement_content)
            } else {
                existing.replacen(target_content, replacement_content, 1)
            };

            crate::tools::atomic_write_file(&file_path, &new_content)
                .await
                .map_err(|e| format!("Failed to write patched file: {}", e))?;

            let room = state.get_or_create_room(note_id).await;
            let fc = crate::serve::api::SseMsg::FileContent {
                note_id: note_id.to_string(),
                filename: filename.to_string(),
                content: new_content,
            };
            crate::serve::api::broadcast_to_room(&room, &fc);
            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully patched {}/{}", note_id, filename)
                }]
            }))
        }
        "rename_note_file" => {
            if role == Role::Guest {
                return Err("Guest role is not permitted to rename files".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let old_filename = args
                .get("old_filename")
                .or_else(|| args.get("filename"))
                .and_then(|v| v.as_str())
                .ok_or("Missing old_filename")?;
            let new_filename = args
                .get("new_filename")
                .or_else(|| args.get("new_name"))
                .and_then(|v| v.as_str())
                .ok_or("Missing new_filename")?;

            if !crate::serve::api::is_valid_filename(new_filename) {
                return Err(format!("Invalid filename: {}", new_filename));
            }

            let md_dir = state.note_markdown_dir(note_id);
            let old_path = md_dir.join(old_filename);
            let new_path = md_dir.join(new_filename);

            if !old_path.exists() {
                return Err(format!("File not found: {}", old_filename));
            }
            if new_path.exists() {
                return Err(format!("File already exists: {}", new_filename));
            }

            tokio::fs::rename(&old_path, &new_path)
                .await
                .map_err(|e| format!("Failed to rename file: {}", e))?;

            // If visibility was set for old_filename, update it for new_filename
            let visibility = state.chat_db.get_file_visibility(note_id);
            if let Some((_, public)) = visibility.iter().find(|(f, _)| f == old_filename) {
                let pub_val = *public;
                let _ = state.chat_db.remove_file_visibility(note_id, old_filename);
                let _ = state
                    .chat_db
                    .set_file_public(note_id, new_filename, pub_val);
            }

            let room = state.get_or_create_room(note_id).await;
            let del = crate::serve::api::SseMsg::FileDeleted {
                filename: old_filename.to_string(),
            };
            crate::serve::api::broadcast_to_room(&room, &del);
            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!(
                        "Successfully renamed {} to {} in notebook {}",
                        old_filename, new_filename, note_id
                    )
                }]
            }))
        }
        "delete_note_file" => {
            if role == Role::Guest {
                return Err("Guest role is not permitted to delete files".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;

            let file_path = state.note_markdown_dir(note_id).join(filename);
            if file_path.exists() {
                tokio::fs::remove_file(&file_path)
                    .await
                    .map_err(|e| format!("Failed to delete file: {}", e))?;
            }
            let _ = state.chat_db.remove_file_visibility(note_id, filename);

            let room = state.get_or_create_room(note_id).await;
            let del = crate::serve::api::SseMsg::FileDeleted {
                filename: filename.to_string(),
            };
            crate::serve::api::broadcast_to_room(&room, &del);
            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully deleted {}/{}", note_id, filename)
                }]
            }))
        }
        "create_notebook" => {
            if role != Role::Admin {
                return Err("Admin role required to create notebooks".to_string());
            }
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or("Missing notebook name")?;
            let icon = args.get("icon").and_then(|v| v.as_str());

            if name.is_empty() {
                return Err("Notebook name cannot be empty".to_string());
            }

            let _ = state.chat_db.ensure_persistent();
            state
                .chat_db
                .create_note(name, name, icon)
                .map_err(|e| format!("Failed to create notebook: {}", e))?;
            let md_dir = state.note_markdown_dir(name);
            let _ = tokio::fs::create_dir_all(&md_dir).await;
            if let Some(parent) = md_dir.parent() {
                let archive_dir = parent.join("archives");
                let _ = tokio::fs::create_dir_all(&archive_dir).await;
            }

            crate::serve::api::broadcast_note_list(state).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully created notebook {}", name)
                }]
            }))
        }
        "rename_notebook" => {
            if role != Role::Admin {
                return Err("Admin role required to rename notebooks".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let new_name = args
                .get("new_name")
                .and_then(|v| v.as_str())
                .ok_or("Missing new_name")?;

            if new_name.is_empty() {
                return Err("New notebook name cannot be empty".to_string());
            }

            let _ = state.chat_db.ensure_persistent();
            match state.chat_db.rename_note(note_id, new_name, None) {
                Ok(Some(new_id)) => {
                    let old_dir = state.data_dir.join("notes").join(note_id);
                    let new_dir = state.data_dir.join("notes").join(&new_id);
                    if old_dir.exists() && old_dir != new_dir {
                        if !new_dir.exists() {
                            let _ = tokio::fs::rename(&old_dir, &new_dir).await;
                        } else {
                            crate::serve::api::merge_note_dirs(&old_dir, &new_dir).await;
                            let _ = tokio::fs::remove_dir_all(&old_dir).await;
                        }
                    }
                    crate::serve::api::broadcast_note_list(state).await;
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": format!("Successfully renamed notebook {} to {}", note_id, new_name)
                        }]
                    }))
                }
                Ok(None) => Err(format!("Notebook '{}' not found", note_id)),
                Err(e) => Err(format!("Failed to rename notebook: {}", e)),
            }
        }
        "delete_notebook" => {
            if role != Role::Admin {
                return Err("Admin role required to delete notebooks".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;

            let _ = state.chat_db.ensure_persistent();
            match state.chat_db.delete_note(note_id) {
                Ok(true) => {
                    // Cancel any running AI tasks in the room, then remove the room
                    {
                        let rooms = state.rooms.read().await;
                        if let Some(room) = rooms.get(note_id) {
                            room.cancel_all_tasks().await;
                        }
                    }
                    state.rooms.write().await.remove(note_id);

                    let note_dir = state.data_dir.join("notes").join(note_id);
                    if note_dir.exists() {
                        let _ = tokio::fs::remove_dir_all(&note_dir).await;
                    }

                    crate::serve::api::broadcast_note_list(state).await;

                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": format!("Successfully deleted notebook {}", note_id)
                        }]
                    }))
                }
                Ok(false) => Err(format!("Notebook '{}' not found", note_id)),
                Err(e) => Err(format!("Failed to delete notebook: {}", e)),
            }
        }
        "set_note_visibility" => {
            if role != Role::Admin {
                return Err("Admin role required to change note visibility".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let public = args
                .get("public")
                .and_then(|v| v.as_bool())
                .ok_or("Missing public boolean")?;

            let _ = state.chat_db.ensure_persistent();
            state
                .chat_db
                .set_note_public(note_id, public)
                .map_err(|e| format!("Failed to set note visibility: {}", e))?;

            crate::serve::api::broadcast_note_list(state).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully set notebook {} visibility to public={}", note_id, public)
                }]
            }))
        }
        "set_file_visibility" => {
            if role != Role::Admin {
                return Err("Admin role required to change file visibility".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let filename = args
                .get("filename")
                .and_then(|v| v.as_str())
                .ok_or("Missing filename")?;
            let public = args
                .get("public")
                .and_then(|v| v.as_bool())
                .ok_or("Missing public boolean")?;

            let _ = state.chat_db.ensure_persistent();
            state
                .chat_db
                .set_file_public(note_id, filename, public)
                .map_err(|e| format!("Failed to set file visibility: {}", e))?;

            crate::serve::api::broadcast_file_list(state, note_id).await;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Successfully set file {}/{} visibility to public={}", note_id, filename, public)
                }]
            }))
        }
        "swarm_list" => {
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            if role == Role::Guest && !state.chat_db.is_note_public(note_id) {
                return Err("Forbidden: notebook is private".to_string());
            }
            let room = state.get_or_create_room(note_id).await;
            let swarms = room.swarm_store.write().await.list_swarms();
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&swarms).unwrap_or_default()
                }]
            }))
        }
        "swarm_read" => {
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let swarm_id = args
                .get("swarm_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing swarm_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            validate_swarm_id(swarm_id)?;
            if role == Role::Guest && !state.chat_db.is_note_public(note_id) {
                return Err("Forbidden: notebook is private".to_string());
            }
            let after_seq = args.get("after_seq").and_then(|v| v.as_u64()).unwrap_or(0);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
            let room = state.get_or_create_room(note_id).await;
            let (meta, messages) = {
                let mut store = room.swarm_store.write().await;
                let meta = store
                    .get_meta(swarm_id)
                    .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
                let messages = store.read_messages(swarm_id, after_seq, limit)?;
                (meta, messages)
            };
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&json!({
                        "swarm": meta,
                        "messages": messages,
                    })).unwrap_or_default()
                }]
            }))
        }
        "swarm_post" => {
            if role == Role::Guest {
                return Err("Guest access is read-only".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let swarm_id = args
                .get("swarm_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing swarm_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            validate_swarm_id(swarm_id)?;
            let recipient = args
                .get("recipient")
                .and_then(|v| v.as_str())
                .unwrap_or("*");
            let kind_raw = args
                .get("kind")
                .and_then(|v| v.as_str())
                .ok_or("Missing kind")?;
            let kind = parse_swarm_kind(kind_raw)?;
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or("Missing content")?;
            if content.trim().is_empty() {
                return Err("Message content cannot be empty".to_string());
            }
            let artifact_ref = args
                .get("artifact_ref")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let room = state.get_or_create_room(note_id).await;
            let (meta, msg) = {
                let mut store = room.swarm_store.write().await;
                let existing = store
                    .get_meta(swarm_id)
                    .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
                if role != Role::Admin && existing.root_caller != user.login {
                    return Err(format!(
                        "Forbidden: only swarm owner '{}' or Admin may post via MCP",
                        existing.root_caller
                    ));
                }
                let msg = store.post_message(PostMessageParams {
                    swarm_id,
                    sender_type: SwarmSenderType::McpAgent,
                    sender_name: &user.login,
                    recipient,
                    kind,
                    content,
                    artifact_ref,
                })?;
                let meta = store.get_meta(swarm_id).unwrap_or(existing);
                (meta, msg)
            };
            crate::serve::api::broadcast_to_room(
                &room,
                &crate::serve::api::SseMsg::SwarmMessage {
                    note_id: note_id.to_string(),
                    message: msg.clone(),
                },
            );
            crate::serve::api::broadcast_to_room(
                &room,
                &crate::serve::api::SseMsg::SwarmUpdated {
                    note_id: note_id.to_string(),
                    swarm: meta,
                },
            );
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&msg).unwrap_or_default()
                }]
            }))
        }
        "swarm_dispatch" => {
            if role == Role::Guest {
                return Err("Guest access is read-only".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let swarm_id = args
                .get("swarm_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing swarm_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            validate_swarm_id(swarm_id)?;
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .ok_or("Missing prompt")?
                .to_string();
            let room = state.get_or_create_room(note_id).await;
            {
                let mut store = room.swarm_store.write().await;
                let existing = store
                    .get_meta(swarm_id)
                    .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
                if role != Role::Admin && existing.root_caller != user.login {
                    return Err(format!(
                        "Forbidden: only swarm owner '{}' or Admin may dispatch via MCP",
                        existing.root_caller
                    ));
                }
            }
            let rec = crate::serve::api::execute_swarm_dispatch(
                &room,
                crate::serve::api::SwarmDispatchParams {
                    swarm_id: swarm_id.to_string(),
                    note_id: note_id.to_string(),
                    caller_login: user.login.clone(),
                    agent_name: args
                        .get("agent_name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    role: args
                        .get("role")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    prompt,
                    queue_if_busy: args
                        .get("queue_if_busy")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    parent_task_id: None,
                    depth: 1,
                    parent_call_chain: Vec::new(),
                    require_peer_delegate: false,
                },
            )
            .await?;
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&rec).unwrap_or_default()
                }]
            }))
        }
        "swarm_await" => {
            if role == Role::Guest {
                return Err("Guest access is read-only".to_string());
            }
            let note_id = args
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing note_id")?;
            let swarm_id = args
                .get("swarm_id")
                .and_then(|v| v.as_str())
                .ok_or("Missing swarm_id")?;
            if !crate::serve::api::is_safe_note_id(note_id) {
                return Err("Invalid note id".to_string());
            }
            validate_swarm_id(swarm_id)?;
            let task_ids: Vec<String> = args
                .get("task_ids")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if task_ids.is_empty() {
                return Err("swarm_await requires non-empty 'task_ids'".to_string());
            }
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(crate::serve::api::DELEGATE_TIMEOUT.as_secs())
                .clamp(1, 3600);
            let room = state.get_or_create_room(note_id).await;
            {
                let mut store = room.swarm_store.write().await;
                let existing = store
                    .get_meta(swarm_id)
                    .ok_or_else(|| format!("Swarm '{}' not found", swarm_id))?;
                if role != Role::Admin && existing.root_caller != user.login {
                    return Err(format!(
                        "Forbidden: only swarm owner '{}' or Admin may await via MCP",
                        existing.root_caller
                    ));
                }
            }
            let results = crate::serve::api::execute_swarm_await(
                &room,
                swarm_id,
                &task_ids,
                std::time::Duration::from_secs(timeout_secs),
            )
            .await;
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&results).unwrap_or_default()
                }]
            }))
        }
        _ => Err(format!("Unknown tool: {}", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RuneConfig;
    use crate::provider::ModelInfo;
    use crate::serve::db::ChatDb;
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::sync::{broadcast, RwLock};

    async fn handle_tool_call(
        state: &ServerState,
        name: &str,
        args: Value,
        role: Role,
    ) -> Result<Value, String> {
        let user = AuthenticatedUser {
            login: match role {
                Role::Admin => "admin".to_string(),
                Role::User => "alice".to_string(),
                Role::Guest => "guest".to_string(),
            },
            role,
        };
        super::handle_tool_call(state, name, args, &user).await
    }

    fn test_state(tmp: &TempDir) -> ServerState {
        let (admin_broadcast_tx, _) = broadcast::channel(256);
        let db_path = tmp.path().join("test.db");
        let db = ChatDb::open(&db_path).unwrap();
        ServerState {
            config: std::sync::Arc::new(std::sync::RwLock::new(RuneConfig::default())),
            config_meta: std::sync::Arc::new(crate::serve::ConfigMeta::default()),
            sessions: crate::serve::oauth::SessionStore::new(),
            files: Arc::new(RwLock::new(std::collections::HashMap::new())),
            active_file: Arc::new(RwLock::new(String::new())),
            models: Arc::new(RwLock::new(vec![ModelInfo {
                provider: None,
                id: "gpt-5-mini".into(),
                context_window: None,
                reasoning_efforts: vec![],
                supported_endpoints: vec![],
            }])),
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

    #[test]
    fn test_get_available_tools_role_permissions() {
        let admin_tools = get_available_tools(Role::Admin);
        let user_tools = get_available_tools(Role::User);
        let guest_tools = get_available_tools(Role::Guest);

        let admin_names: Vec<&str> = admin_tools.iter().map(|t| t.name.as_str()).collect();
        let user_names: Vec<&str> = user_tools.iter().map(|t| t.name.as_str()).collect();
        let guest_names: Vec<&str> = guest_tools.iter().map(|t| t.name.as_str()).collect();

        assert_eq!(
            guest_names,
            vec![
                "list_notebooks",
                "list_note_files",
                "read_note_file",
                "search_notes",
                "swarm_list",
                "swarm_read"
            ]
        );
        assert_eq!(
            user_names,
            vec![
                "list_notebooks",
                "list_note_files",
                "read_note_file",
                "search_notes",
                "write_note_file",
                "append_note_file",
                "patch_note_file",
                "rename_note_file",
                "delete_note_file",
                "swarm_list",
                "swarm_read",
                "swarm_post",
                "swarm_dispatch",
                "swarm_await"
            ]
        );
        assert!(admin_names.contains(&"create_notebook"));
        assert!(admin_names.contains(&"rename_notebook"));
        assert!(admin_names.contains(&"delete_notebook"));
        assert!(admin_names.contains(&"set_note_visibility"));
        assert!(admin_names.contains(&"set_file_visibility"));
        assert!(admin_names.contains(&"swarm_list"));
        assert!(admin_names.contains(&"swarm_read"));
        assert!(admin_names.contains(&"swarm_post"));
        assert!(admin_names.contains(&"swarm_dispatch"));
        assert!(admin_names.contains(&"swarm_await"));
    }

    #[tokio::test]
    async fn test_mcp_file_write_rename_delete_broadcasts() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        // Create notebook first
        state.chat_db.create_note("note-1", "note-1", None).unwrap();
        let room = state.get_or_create_room("note-1").await;
        let mut rx = room.broadcast_tx.subscribe();

        // 1. write_note_file
        let write_args = json!({
            "note_id": "note-1",
            "filename": "hello.md",
            "content": "# Hello World"
        });
        let res = handle_tool_call(&state, "write_note_file", write_args, Role::User).await;
        assert!(res.is_ok());

        // Drain messages and check for file_content and note_list
        let mut got_file_content = false;
        let mut got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("file_content") {
                    got_file_content = true;
                }
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_file_content,
            "write_note_file should broadcast file_content"
        );
        assert!(got_note_list, "write_note_file should broadcast note_list");

        // 2. rename_note_file
        let rename_args = json!({
            "note_id": "note-1",
            "old_filename": "hello.md",
            "new_filename": "world.md"
        });
        let res = handle_tool_call(&state, "rename_note_file", rename_args, Role::User).await;
        assert!(res.is_ok());

        let old_path = state.note_markdown_dir("note-1").join("hello.md");
        let new_path = state.note_markdown_dir("note-1").join("world.md");
        assert!(!old_path.exists());
        assert!(new_path.exists());

        let mut got_file_deleted = false;
        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("file_deleted") {
                    got_file_deleted = true;
                }
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_file_deleted,
            "rename_note_file should broadcast file_deleted for old file"
        );
        assert!(got_note_list, "rename_note_file should broadcast note_list");

        // 3. delete_note_file
        let delete_args = json!({
            "note_id": "note-1",
            "filename": "world.md"
        });
        let res = handle_tool_call(&state, "delete_note_file", delete_args, Role::User).await;
        assert!(res.is_ok());
        assert!(!new_path.exists());

        got_file_deleted = false;
        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("file_deleted") {
                    got_file_deleted = true;
                }
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_file_deleted,
            "delete_note_file should broadcast file_deleted"
        );
        assert!(got_note_list, "delete_note_file should broadcast note_list");
    }

    #[tokio::test]
    async fn test_mcp_notebook_crud_and_visibility_broadcasts() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        // Pre-create room-0 to receive broadcasts
        state.chat_db.create_note("note-0", "note-0", None).unwrap();
        let room0 = state.get_or_create_room("note-0").await;
        let mut rx = room0.broadcast_tx.subscribe();

        // 1. create_notebook
        let create_args = json!({
            "name": "project-x"
        });
        let res = handle_tool_call(&state, "create_notebook", create_args, Role::Admin).await;
        assert!(res.is_ok());

        let mut got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("note_list") && msg.contains("project-x") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_note_list,
            "create_notebook should broadcast note_list with new note"
        );

        // Create a file in project-x
        let file_path = state.note_markdown_dir("project-x").join("readme.md");
        tokio::fs::write(&file_path, "# Readme").await.unwrap();

        // 2. rename_notebook
        let rename_args = json!({
            "note_id": "project-x",
            "new_name": "project-y"
        });
        let res = handle_tool_call(&state, "rename_notebook", rename_args, Role::Admin).await;
        assert!(res.is_ok());

        let old_dir = state.data_dir.join("notes").join("project-x");
        let new_file_path = state.note_markdown_dir("project-y").join("readme.md");
        assert!(!old_dir.exists());
        assert!(new_file_path.exists());

        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("note_list") && msg.contains("project-y") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_note_list,
            "rename_notebook should broadcast note_list with renamed note"
        );

        // 3. set_note_visibility
        let vis_args = json!({
            "note_id": "project-y",
            "public": true
        });
        let res = handle_tool_call(&state, "set_note_visibility", vis_args, Role::Admin).await;
        assert!(res.is_ok());

        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_note_list,
            "set_note_visibility should broadcast note_list"
        );

        // 4. set_file_visibility
        let fvis_args = json!({
            "note_id": "project-y",
            "filename": "readme.md",
            "public": true
        });
        let res = handle_tool_call(&state, "set_file_visibility", fvis_args, Role::Admin).await;
        assert!(res.is_ok());

        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(
            got_note_list,
            "set_file_visibility should broadcast note_list"
        );

        // 5. delete_notebook
        let del_args = json!({
            "note_id": "project-y"
        });
        let res = handle_tool_call(&state, "delete_notebook", del_args, Role::Admin).await;
        assert!(res.is_ok());

        let note_dir = state.data_dir.join("notes").join("project-y");
        assert!(!note_dir.exists());

        got_note_list = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("note_list") {
                    got_note_list = true;
                }
            }
        }
        assert!(got_note_list, "delete_notebook should broadcast note_list");
    }

    #[tokio::test]
    async fn test_mcp_append_and_patch_note_file() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        state.chat_db.create_note("note-1", "note-1", None).unwrap();
        let room = state.get_or_create_room("note-1").await;
        let mut rx = room.broadcast_tx.subscribe();

        // 1. Guest permission check
        let guest_res = handle_tool_call(
            &state,
            "append_note_file",
            json!({"note_id": "note-1", "filename": "doc.md", "content": "test"}),
            Role::Guest,
        )
        .await;
        assert!(guest_res.is_err());

        let guest_patch = handle_tool_call(
            &state,
            "patch_note_file",
            json!({"note_id": "note-1", "filename": "doc.md", "target_content": "a", "replacement_content": "b"}),
            Role::Guest,
        )
        .await;
        assert!(guest_patch.is_err());

        // 2. append_note_file creates file if missing
        let append_args_1 = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "content": "# Section 1\nHello"
        });
        let res1 = handle_tool_call(&state, "append_note_file", append_args_1, Role::User).await;
        assert!(res1.is_ok());

        let file_path = state.note_markdown_dir("note-1").join("stream.md");
        let content1 = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content1, "# Section 1\nHello");

        // 3. append_note_file appends to existing file
        let append_args_2 = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "content": "\n\n# Section 2\nWorld"
        });
        let res2 = handle_tool_call(&state, "append_note_file", append_args_2, Role::User).await;
        assert!(res2.is_ok());

        let content2 = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content2, "# Section 1\nHello\n\n# Section 2\nWorld");

        // Drain broadcast messages to verify SSE
        let mut got_file_content = false;
        for _ in 0..5 {
            if let Ok(msg) = rx.try_recv() {
                if msg.contains("file_content") && msg.contains("Section 2") {
                    got_file_content = true;
                }
            }
        }
        assert!(
            got_file_content,
            "append_note_file should broadcast file_content"
        );

        // 4. patch_note_file replaces single target snippet
        let patch_args_1 = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "target_content": "Hello",
            "replacement_content": "Greetings"
        });
        let pres1 = handle_tool_call(&state, "patch_note_file", patch_args_1, Role::User).await;
        assert!(pres1.is_ok());

        let content3 = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content3, "# Section 1\nGreetings\n\n# Section 2\nWorld");

        // 5. patch_note_file target not found returns error
        let patch_args_missing = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "target_content": "NonExistentSnippet",
            "replacement_content": "Replaced"
        });
        let pres_missing =
            handle_tool_call(&state, "patch_note_file", patch_args_missing, Role::User).await;
        assert!(pres_missing.is_err());
        assert!(pres_missing.unwrap_err().contains("not found"));

        // 6. patch_note_file with replace_all = true
        let append_args_3 = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "content": "\nGreetings again"
        });
        let _ = handle_tool_call(&state, "append_note_file", append_args_3, Role::User).await;

        let patch_args_all = json!({
            "note_id": "note-1",
            "filename": "stream.md",
            "target_content": "Greetings",
            "replacement_content": "Hi",
            "replace_all": true
        });
        let pres_all =
            handle_tool_call(&state, "patch_note_file", patch_args_all, Role::User).await;
        assert!(pres_all.is_ok());

        let content4 = tokio::fs::read_to_string(&file_path).await.unwrap();
        assert_eq!(content4, "# Section 1\nHi\n\n# Section 2\nWorld\nHi again");

        // 7. Verify no temporary (.tmp) files are left behind in the notebook directory
        let mut entries = tokio::fs::read_dir(state.note_markdown_dir("note-1"))
            .await
            .unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.ends_with(".tmp"),
                "Unexpected leftover temp file: {}",
                name
            );
        }
    }

    #[tokio::test]
    async fn test_mcp_read_tools_enforce_visibility_for_guest() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        // Private notebook with a private file and a file individually marked public
        state
            .chat_db
            .create_note("priv-note", "Private Note", None)
            .unwrap();
        state.chat_db.set_note_public("priv-note", false).unwrap();
        let priv_dir = state.note_markdown_dir("priv-note");
        tokio::fs::create_dir_all(&priv_dir).await.unwrap();
        tokio::fs::write(priv_dir.join("secret.md"), "# TOP SECRET PRIVATE")
            .await
            .unwrap();
        tokio::fs::write(priv_dir.join("flagged-pub.md"), "# STILL PRIVATE NOTE")
            .await
            .unwrap();
        state
            .chat_db
            .set_file_public("priv-note", "flagged-pub.md", true)
            .unwrap();

        // Public notebook with one public file and one private file
        state
            .chat_db
            .create_note("pub-note", "Public Note", None)
            .unwrap();
        state.chat_db.set_note_public("pub-note", true).unwrap();
        let pub_dir = state.note_markdown_dir("pub-note");
        tokio::fs::create_dir_all(&pub_dir).await.unwrap();
        tokio::fs::write(pub_dir.join("open.md"), "# PUBLIC HELLO")
            .await
            .unwrap();
        tokio::fs::write(pub_dir.join("hidden.md"), "# HIDDEN IN PUBLIC")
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

        // Guest list_notebooks: only pub-note
        let res = handle_tool_call(&state, "list_notebooks", json!({}), Role::Guest)
            .await
            .unwrap();
        let text = res["content"][0]["text"].as_str().unwrap();
        let notes: Vec<Value> = serde_json::from_str(text).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0]["id"], "pub-note");

        // Guest list_note_files: blocked on private note, filtered on public note
        let err = handle_tool_call(
            &state,
            "list_note_files",
            json!({"note_id": "priv-note"}),
            Role::Guest,
        )
        .await;
        assert!(err.is_err(), "Guest must not list private notebook files");

        let res = handle_tool_call(
            &state,
            "list_note_files",
            json!({"note_id": "pub-note"}),
            Role::Guest,
        )
        .await
        .unwrap();
        let files: Vec<String> =
            serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(files, vec!["open.md"]);

        // Guest read_note_file: blocked on private note and private file; allowed on public file
        for (note_id, filename) in [
            ("priv-note", "secret.md"),
            ("priv-note", "flagged-pub.md"),
            ("pub-note", "hidden.md"),
        ] {
            let err = handle_tool_call(
                &state,
                "read_note_file",
                json!({"note_id": note_id, "filename": filename}),
                Role::Guest,
            )
            .await;
            assert!(err.is_err(), "Guest must not read {}/{}", note_id, filename);
        }

        let res = handle_tool_call(
            &state,
            "read_note_file",
            json!({"note_id": "pub-note", "filename": "open.md"}),
            Role::Guest,
        )
        .await
        .unwrap();
        assert_eq!(res["content"][0]["text"], "# PUBLIC HELLO");

        // Guest search_notes: never matches private notes or private files (content or filename)
        for query in [
            "TOP SECRET",
            "STILL PRIVATE",
            "HIDDEN IN PUBLIC",
            "secret",
            "hidden",
        ] {
            let res =
                handle_tool_call(&state, "search_notes", json!({"query": query}), Role::Guest)
                    .await
                    .unwrap();
            let matches: Vec<Value> =
                serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
            assert!(
                matches.is_empty(),
                "Guest search for '{}' leaked matches: {:?}",
                query,
                matches
            );
        }

        let res = handle_tool_call(
            &state,
            "search_notes",
            json!({"query": "PUBLIC"}),
            Role::Guest,
        )
        .await
        .unwrap();
        let matches: Vec<Value> =
            serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["note_id"], "pub-note");
        assert_eq!(matches[0]["filename"], "open.md");

        // User and Admin keep full read access (consistent with REST/SSE API)
        for role in [Role::User, Role::Admin] {
            let res = handle_tool_call(&state, "list_notebooks", json!({}), role.clone())
                .await
                .unwrap();
            let notes: Vec<Value> =
                serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(notes.len(), 2);

            let res = handle_tool_call(
                &state,
                "read_note_file",
                json!({"note_id": "priv-note", "filename": "secret.md"}),
                role.clone(),
            )
            .await
            .unwrap();
            assert_eq!(res["content"][0]["text"], "# TOP SECRET PRIVATE");

            let res =
                handle_tool_call(&state, "search_notes", json!({"query": "TOP SECRET"}), role)
                    .await
                    .unwrap();
            let matches: Vec<Value> =
                serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0]["note_id"], "priv-note");
        }
    }

    #[tokio::test]
    async fn test_mcp_read_tools_reject_invalid_ids_and_filenames() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);

        state
            .chat_db
            .create_note("pub-note", "pub-note", None)
            .unwrap();
        state.chat_db.set_note_public("pub-note", true).unwrap();

        assert!(handle_tool_call(
            &state,
            "list_note_files",
            json!({"note_id": "../escape"}),
            Role::Admin,
        )
        .await
        .is_err());

        assert!(handle_tool_call(
            &state,
            "read_note_file",
            json!({"note_id": "../escape", "filename": "secret.md"}),
            Role::Admin,
        )
        .await
        .is_err());

        assert!(handle_tool_call(
            &state,
            "read_note_file",
            json!({"note_id": "pub-note", "filename": "../secret.md"}),
            Role::Admin,
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn test_mcp_swarm_read_post_cross_account_rbac() {
        let tmp = TempDir::new().unwrap();
        let state = test_state(&tmp);
        state
            .chat_db
            .create_note("pub-note", "pub-note", None)
            .unwrap();
        state.chat_db.set_note_public("pub-note", true).unwrap();
        state
            .chat_db
            .create_note("priv-note", "priv-note", None)
            .unwrap();

        let cfg = crate::config::SwarmConfig::default();
        let pub_room = state.get_or_create_room("pub-note").await;
        pub_room
            .swarm_store
            .write()
            .await
            .create_swarm(crate::serve::swarm_store::CreateSwarmParams {
                id: "sw1".into(),
                note_id: "pub-note",
                session_id: "main",
                root_caller: "alice",
                goal: "Public swarm",
                cfg: &cfg,
            })
            .unwrap();
        let priv_room = state.get_or_create_room("priv-note").await;
        priv_room
            .swarm_store
            .write()
            .await
            .create_swarm(crate::serve::swarm_store::CreateSwarmParams {
                id: "sw2".into(),
                note_id: "priv-note",
                session_id: "main",
                root_caller: "alice",
                goal: "Private swarm",
                cfg: &cfg,
            })
            .unwrap();

        let alice = AuthenticatedUser {
            login: "alice".into(),
            role: Role::User,
        };
        let bob = AuthenticatedUser {
            login: "bob".into(),
            role: Role::User,
        };
        let admin = AuthenticatedUser {
            login: "admin".into(),
            role: Role::Admin,
        };
        let guest = AuthenticatedUser {
            login: "guest".into(),
            role: Role::Guest,
        };

        // Guest only sees swarm_read, never swarm_post
        let guest_tools = get_available_tools(Role::Guest);
        assert!(guest_tools.iter().any(|t| t.name == "swarm_read"));
        assert!(!guest_tools.iter().any(|t| t.name == "swarm_post"));

        // Alice can post to her swarm
        assert!(super::handle_tool_call(
            &state,
            "swarm_post",
            json!({"note_id": "pub-note", "swarm_id": "sw1", "kind": "brief", "content": "hi"}),
            &alice,
        )
        .await
        .is_ok());

        // Bob cannot post into Alice's swarm (blocks indirect prompt injection)
        assert!(super::handle_tool_call(
            &state,
            "swarm_post",
            json!({"note_id": "pub-note", "swarm_id": "sw1", "kind": "update", "content": "inject"}),
            &bob,
        )
        .await
        .is_err());

        // Admin may post
        assert!(super::handle_tool_call(
            &state,
            "swarm_post",
            json!({"note_id": "pub-note", "swarm_id": "sw1", "kind": "review", "content": "ok"}),
            &admin,
        )
        .await
        .is_ok());

        // Guest can read public note swarm, cannot read private note swarm, cannot post
        assert!(super::handle_tool_call(
            &state,
            "swarm_read",
            json!({"note_id": "pub-note", "swarm_id": "sw1"}),
            &guest,
        )
        .await
        .is_ok());
        assert!(super::handle_tool_call(
            &state,
            "swarm_read",
            json!({"note_id": "priv-note", "swarm_id": "sw2"}),
            &guest,
        )
        .await
        .is_err());
        assert!(super::handle_tool_call(
            &state,
            "swarm_post",
            json!({"note_id": "pub-note", "swarm_id": "sw1", "kind": "update", "content": "no"}),
            &guest,
        )
        .await
        .is_err());
    }
}
