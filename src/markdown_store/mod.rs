pub mod local;
pub mod notes_client;

use futures::future::BoxFuture;
pub use local::LocalDirStore;
pub use notes_client::{NoteSummary, NotesAuth, RuneNotesStore};

/// Unified error type for workspace markdown storage backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    NotFound(String),
    InvalidFilename(String),
    Unauthorized(String),
    Unreachable(String),
    Io(String),
    Server(String),
}

impl StoreError {
    /// Returns true when the failure indicates a lost connection or expired auth
    /// that requires user intervention (reconnect / re-authenticate).
    pub fn is_connection_error(&self) -> bool {
        matches!(self, Self::Unreachable(_) | Self::Unauthorized(_))
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "file not found: {}", msg),
            Self::InvalidFilename(msg) => write!(f, "invalid filename: {}", msg),
            Self::Unauthorized(msg) => write!(f, "authentication required: {}", msg),
            Self::Unreachable(msg) => write!(f, "rune notes server unreachable: {}", msg),
            Self::Io(msg) => write!(f, "io error: {}", msg),
            Self::Server(msg) => write!(f, "server error: {}", msg),
        }
    }
}

impl std::error::Error for StoreError {}

/// Single line match returned by `MarkdownStore::search`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSearchHit {
    pub note_id: String,
    pub filename: String,
    pub line: usize,
    pub snippet: String,
}

/// Compute a short deterministic revision token (first 12 hex chars of SHA-256) for markdown content.
pub fn compute_md_rev(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(content.as_bytes());
    let mut out = String::with_capacity(12);
    for b in &digest[..6] {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// Validate a bare markdown filename (no path separators or traversal).
pub fn validate_md_filename(name: &str) -> Result<(), StoreError> {
    if name.is_empty() {
        return Err(StoreError::InvalidFilename(
            "filename cannot be empty".to_string(),
        ));
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(StoreError::InvalidFilename(
            "filename cannot contain path prefixes or separators. Use a bare .md filename only (e.g. 'notes.md').".to_string(),
        ));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(StoreError::InvalidFilename(
            "filename cannot contain control characters".to_string(),
        ));
    }
    if !name.ends_with(".md") {
        return Err(StoreError::InvalidFilename(format!(
            "'{}' is not a markdown file. filename must end with .md (e.g. 'notes.md').",
            name
        )));
    }
    Ok(())
}

/// Backend-agnostic storage interface for workspace markdown files.
pub trait MarkdownStore: Send + Sync {
    /// Human-readable backend label (e.g. `local:/path` or `notes://host/Rune`).
    fn label(&self) -> String;

    /// List all markdown filenames (sorted ascending).
    fn list(&self) -> BoxFuture<'_, Result<Vec<String>, StoreError>>;

    /// Read a markdown file's full UTF-8 content.
    fn read<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<String, StoreError>>;

    /// Create or overwrite a markdown file with full UTF-8 content.
    fn write<'a>(
        &'a self,
        filename: &'a str,
        content: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Delete a markdown file.
    fn delete<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Case-insensitive full-text search across markdown files in this workspace.
    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MarkdownSearchHit>, StoreError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_md_rev_deterministic_and_sensitive() {
        let r1 = compute_md_rev("hello world");
        let r2 = compute_md_rev("hello world");
        let r3 = compute_md_rev("hello world!");
        assert_eq!(r1.len(), 12);
        assert_eq!(r1, r2);
        assert_ne!(r1, r3);
    }

    #[test]
    fn test_validate_md_filename() {
        assert!(validate_md_filename("notes.md").is_ok());
        assert!(validate_md_filename("2026-12-19-規劃.md").is_ok());
        assert!(validate_md_filename("").is_err());
        assert!(validate_md_filename("notes.txt").is_err());
        assert!(validate_md_filename("../secret.md").is_err());
        assert!(validate_md_filename("dir/notes.md").is_err());
        assert!(validate_md_filename("dir\\notes.md").is_err());
        assert!(validate_md_filename("bad\nname.md").is_err());
    }

    #[tokio::test]
    async fn test_local_dir_store_crud_and_search() {
        let tmp = tempfile::tempdir().unwrap();
        let store = LocalDirStore::new(tmp.path().join("notes"));

        // Non-existent dir lists empty
        assert!(store.list().await.unwrap().is_empty());

        // Write & read
        store
            .write("b.md", "# Beta\nHello Rust\nAnother line\n")
            .await
            .unwrap();
        store
            .write(
                "a.md",
                &format!(
                    "# Alpha\n{} oauth token here {}\n",
                    "x".repeat(120),
                    "y".repeat(60)
                ),
            )
            .await
            .unwrap();
        assert_eq!(store.list().await.unwrap(), vec!["a.md", "b.md"]);
        assert!(store.read("b.md").await.unwrap().contains("Hello Rust"));
        assert!(matches!(
            store.read("missing.md").await,
            Err(StoreError::NotFound(_))
        ));

        // Search case-insensitive + snippet truncation + limit
        let hits = store.search("OAUTH", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].filename, "a.md");
        assert_eq!(hits[0].line, 2);
        assert!(hits[0].snippet.contains("oauth"));
        assert!(hits[0].snippet.starts_with("..."));

        let limited = store.search("l", 1).await.unwrap();
        assert_eq!(limited.len(), 1);

        // Delete
        store.delete("b.md").await.unwrap();
        assert_eq!(store.list().await.unwrap(), vec!["a.md"]);
        assert!(matches!(
            store.delete("b.md").await,
            Err(StoreError::NotFound(_))
        ));
    }

    #[cfg(feature = "notes")]
    #[tokio::test]
    async fn test_notes_client_crud_search_and_error_mapping() {
        crate::provider::init_crypto_provider();
        use axum::extract::{Path, Query};
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::{get, put};
        use axum::{Json, Router};
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::Mutex;

        let files: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        let files_list = files.clone();
        let files_get = files.clone();
        let files_put = files.clone();
        let files_del = files.clone();
        let files_search = files.clone();

        fn check_bearer(headers: &HeaderMap) -> bool {
            headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                == Some("Bearer test-token")
        }

        let app = Router::new()
            .route(
                "/api/notes",
                get(|headers: HeaderMap| async move {
                    if !check_bearer(&headers) {
                        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false})));
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "ok": true,
                            "notes": [{"id": "Rune", "name": "Rune", "public": false}]
                        })),
                    )
                }),
            )
            .route(
                "/api/notes/{note}/files",
                get(move |headers: HeaderMap, Path(note): Path<String>| {
                    let store = files_list.clone();
                    async move {
                        if !check_bearer(&headers) {
                            return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false})));
                        }
                        let mut names: Vec<String> = store.lock().await.keys().cloned().collect();
                        names.sort();
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({"ok": true, "note_id": note, "files": names})),
                        )
                    }
                }),
            )
            .route(
                "/api/notes/{note}/files/{file}",
                get(move |headers: HeaderMap, Path((_n, f)): Path<(String, String)>| {
                    let store = files_get.clone();
                    async move {
                        if !check_bearer(&headers) {
                            return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"ok": false})));
                        }
                        match store.lock().await.get(&f).cloned() {
                            Some(content) => (
                                StatusCode::OK,
                                Json(serde_json::json!({"ok": true, "filename": f, "content": content})),
                            ),
                            None => (StatusCode::NOT_FOUND, Json(serde_json::json!({"ok": false}))),
                        }
                    }
                })
                .put(
                    move |headers: HeaderMap,
                          Path((_n, f)): Path<(String, String)>,
                          Json(body): Json<serde_json::Value>| {
                        let store = files_put.clone();
                        async move {
                            if !check_bearer(&headers) {
                                return (
                                    StatusCode::UNAUTHORIZED,
                                    Json(serde_json::json!({"ok": false})),
                                );
                            }
                            let c = body["content"].as_str().unwrap_or("").to_string();
                            store.lock().await.insert(f, c);
                            (StatusCode::OK, Json(serde_json::json!({"ok": true})))
                        }
                    },
                )
                .delete(move |headers: HeaderMap, Path((_n, f)): Path<(String, String)>| {
                    let store = files_del.clone();
                    async move {
                        if !check_bearer(&headers) {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(serde_json::json!({"ok": false})),
                            );
                        }
                        store.lock().await.remove(&f);
                        (StatusCode::OK, Json(serde_json::json!({"ok": true})))
                    }
                }),
            )
            .route(
                "/api/notes/search",
                get(
                    move |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| {
                        let store = files_search.clone();
                        async move {
                            if !check_bearer(&headers) {
                                return (
                                    StatusCode::UNAUTHORIZED,
                                    Json(serde_json::json!({"ok": false})),
                                );
                            }
                            let q = params.get("q").cloned().unwrap_or_default().to_lowercase();
                            let map = store.lock().await;
                            let mut results = Vec::new();
                            for (fname, content) in map.iter() {
                                if content.to_lowercase().contains(&q) {
                                    results.push(serde_json::json!({
                                        "note_id": "Rune",
                                        "filename": fname,
                                        "matches": [{"line": 1, "snippet": content}]
                                    }));
                                }
                            }
                            (
                                StatusCode::OK,
                                Json(serde_json::json!({"ok": true, "results": results})),
                            )
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base_url = format!("http://{}", addr);
        let store = RuneNotesStore::new(
            &base_url,
            "Rune",
            NotesAuth::Bearer("test-token".to_string()),
        )
        .unwrap();

        assert!(store.ping().await.is_ok());
        assert_eq!(store.list_notebooks().await.unwrap()[0].id, "Rune");
        store.write("plan.md", "# TUI Plan").await.unwrap();
        assert_eq!(store.list().await.unwrap(), vec!["plan.md"]);
        assert_eq!(store.read("plan.md").await.unwrap(), "# TUI Plan");
        let hits = store.search("tui", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].filename, "plan.md");
        assert!(matches!(
            store.read("nope.md").await,
            Err(StoreError::NotFound(_))
        ));
        store.delete("plan.md").await.unwrap();
        assert!(store.list().await.unwrap().is_empty());

        // Unauthorized mapping
        let bad_auth = store.with_auth(NotesAuth::Bearer("wrong".to_string()));
        assert!(matches!(
            bad_auth.list().await,
            Err(StoreError::Unauthorized(_))
        ));

        // Unreachable mapping (shut down server)
        server.abort();
        let _ = server.await;
        let dead = RuneNotesStore::new("http://127.0.0.1:1", "Rune", NotesAuth::None).unwrap();
        assert!(matches!(dead.ping().await, Err(StoreError::Unreachable(_))));
    }
}
