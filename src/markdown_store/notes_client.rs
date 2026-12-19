use std::time::Duration;

use futures::future::BoxFuture;
use reqwest::StatusCode;
use serde::Deserialize;

use super::{validate_md_filename, MarkdownSearchHit, MarkdownStore, StoreError};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Authentication credential attached to `rune notes` API requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotesAuth {
    None,
    Bearer(String),
    Cookie(String),
}

/// Summary metadata returned by `GET /api/notes`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct NoteSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub public: bool,
}

#[derive(Debug, Deserialize)]
struct NotesListResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    notes: Vec<NoteSummary>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FilesListResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    files: Vec<String>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FileGetResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    content: String,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OkResp {
    #[serde(default)]
    ok: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchMatchResp {
    line: usize,
    snippet: String,
}

#[derive(Debug, Deserialize)]
struct SearchFileResp {
    note_id: String,
    filename: String,
    #[serde(default)]
    matches: Vec<SearchMatchResp>,
}

#[derive(Debug, Deserialize)]
struct SearchResp {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    results: Vec<SearchFileResp>,
    error: Option<String>,
}

/// Percent-encode a single URL path segment or query value (RFC 3986 unreserved).
fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// Remote `rune notes` HTTP client implementation of `MarkdownStore`.
#[derive(Debug, Clone)]
pub struct RuneNotesStore {
    base_url: String,
    notebook: String,
    auth: NotesAuth,
    client: reqwest::Client,
}

impl RuneNotesStore {
    pub fn new(
        base_url: impl Into<String>,
        notebook: impl Into<String>,
        auth: NotesAuth,
    ) -> Result<Self, StoreError> {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| StoreError::Io(format!("failed to build HTTP client: {}", e)))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            notebook: notebook.into(),
            auth,
            client,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn notebook(&self) -> &str {
        &self.notebook
    }

    pub fn with_auth(&self, auth: NotesAuth) -> Self {
        Self {
            base_url: self.base_url.clone(),
            notebook: self.notebook.clone(),
            auth,
            client: self.client.clone(),
        }
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.auth {
            NotesAuth::None => req,
            NotesAuth::Bearer(token) => req.bearer_auth(token),
            NotesAuth::Cookie(sid) => {
                req.header(reqwest::header::COOKIE, format!("rune_sid={}", sid))
            }
        }
    }

    fn map_reqwest_err(&self, err: reqwest::Error) -> StoreError {
        if err.is_connect() || err.is_timeout() || err.is_request() {
            StoreError::Unreachable(format!("{} ({})", self.base_url, err))
        } else {
            StoreError::Server(err.to_string())
        }
    }

    fn check_auth_status(&self, status: StatusCode, body: &str) -> Result<(), StoreError> {
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            let detail = if body.trim().is_empty() {
                status.to_string()
            } else {
                body.trim().to_string()
            };
            return Err(StoreError::Unauthorized(detail));
        }
        Ok(())
    }

    /// Lightweight connectivity & auth check against `GET /api/notes`.
    pub async fn ping(&self) -> Result<(), StoreError> {
        let _ = self.list_notebooks().await?;
        Ok(())
    }

    /// List accessible notebooks from the remote `rune notes` server.
    pub async fn list_notebooks(&self) -> Result<Vec<NoteSummary>, StoreError> {
        let url = format!("{}/api/notes", self.base_url);
        let resp = self
            .apply_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| self.map_reqwest_err(e))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
        self.check_auth_status(status, &body)?;
        if !status.is_success() {
            return Err(StoreError::Server(format!("{}: {}", status, body)));
        }
        let parsed: NotesListResp = serde_json::from_str(&body)
            .map_err(|e| StoreError::Server(format!("invalid JSON from /api/notes: {}", e)))?;
        if !parsed.ok {
            return Err(StoreError::Server(
                parsed.error.unwrap_or_else(|| "unknown error".to_string()),
            ));
        }
        Ok(parsed.notes)
    }

    /// Create a new notebook on the remote `rune notes` server.
    pub async fn create_notebook(&self, name: &str) -> Result<(), StoreError> {
        let url = format!("{}/api/notes", self.base_url);
        let resp = self
            .apply_auth(self.client.post(&url))
            .json(&serde_json::json!({ "name": name }))
            .send()
            .await
            .map_err(|e| self.map_reqwest_err(e))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
        self.check_auth_status(status, &body)?;
        if !status.is_success() {
            return Err(StoreError::Server(format!("{}: {}", status, body)));
        }
        let parsed: OkResp = serde_json::from_str(&body)
            .map_err(|e| StoreError::Server(format!("invalid JSON from POST /api/notes: {}", e)))?;
        if !parsed.ok {
            return Err(StoreError::Server(
                parsed.error.unwrap_or_else(|| "unknown error".to_string()),
            ));
        }
        Ok(())
    }
}

impl MarkdownStore for RuneNotesStore {
    fn label(&self) -> String {
        let host = self
            .base_url
            .strip_prefix("https://")
            .or_else(|| self.base_url.strip_prefix("http://"))
            .unwrap_or(&self.base_url);
        format!("notes://{}/{}", host, self.notebook)
    }

    fn list(&self) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        Box::pin(async move {
            let url = format!(
                "{}/api/notes/{}/files",
                self.base_url,
                url_encode(&self.notebook)
            );
            let resp = self
                .apply_auth(self.client.get(&url))
                .send()
                .await
                .map_err(|e| self.map_reqwest_err(e))?;
            let status = resp.status();
            let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
            self.check_auth_status(status, &body)?;
            if status == StatusCode::NOT_FOUND {
                return Err(StoreError::NotFound(format!(
                    "notebook '{}'",
                    self.notebook
                )));
            }
            if !status.is_success() {
                return Err(StoreError::Server(format!("{}: {}", status, body)));
            }
            let parsed: FilesListResp = serde_json::from_str(&body)
                .map_err(|e| StoreError::Server(format!("invalid JSON from files list: {}", e)))?;
            if !parsed.ok {
                return Err(StoreError::Server(
                    parsed.error.unwrap_or_else(|| "unknown error".to_string()),
                ));
            }
            Ok(parsed.files)
        })
    }

    fn read<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<String, StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            let url = format!(
                "{}/api/notes/{}/files/{}",
                self.base_url,
                url_encode(&self.notebook),
                url_encode(filename)
            );
            let resp = self
                .apply_auth(self.client.get(&url))
                .send()
                .await
                .map_err(|e| self.map_reqwest_err(e))?;
            let status = resp.status();
            let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
            self.check_auth_status(status, &body)?;
            if status == StatusCode::NOT_FOUND {
                return Err(StoreError::NotFound(filename.to_string()));
            }
            if status == StatusCode::BAD_REQUEST {
                return Err(StoreError::InvalidFilename(body));
            }
            if !status.is_success() {
                return Err(StoreError::Server(format!("{}: {}", status, body)));
            }
            let parsed: FileGetResp = serde_json::from_str(&body)
                .map_err(|e| StoreError::Server(format!("invalid JSON from file get: {}", e)))?;
            if !parsed.ok {
                return Err(StoreError::Server(
                    parsed.error.unwrap_or_else(|| "unknown error".to_string()),
                ));
            }
            Ok(parsed.content)
        })
    }

    fn write<'a>(
        &'a self,
        filename: &'a str,
        content: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            let url = format!(
                "{}/api/notes/{}/files/{}",
                self.base_url,
                url_encode(&self.notebook),
                url_encode(filename)
            );
            let resp = self
                .apply_auth(self.client.put(&url))
                .json(&serde_json::json!({ "content": content }))
                .send()
                .await
                .map_err(|e| self.map_reqwest_err(e))?;
            let status = resp.status();
            let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
            self.check_auth_status(status, &body)?;
            if !status.is_success() {
                return Err(StoreError::Server(format!("{}: {}", status, body)));
            }
            let parsed: OkResp = serde_json::from_str(&body)
                .map_err(|e| StoreError::Server(format!("invalid JSON from file put: {}", e)))?;
            if !parsed.ok {
                let err = parsed.error.unwrap_or_else(|| "unknown error".to_string());
                if err.to_lowercase().contains("invalid") {
                    return Err(StoreError::InvalidFilename(err));
                }
                return Err(StoreError::Server(err));
            }
            Ok(())
        })
    }

    fn delete<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            let url = format!(
                "{}/api/notes/{}/files/{}",
                self.base_url,
                url_encode(&self.notebook),
                url_encode(filename)
            );
            let resp = self
                .apply_auth(self.client.delete(&url))
                .send()
                .await
                .map_err(|e| self.map_reqwest_err(e))?;
            let status = resp.status();
            let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
            self.check_auth_status(status, &body)?;
            if status == StatusCode::NOT_FOUND {
                return Err(StoreError::NotFound(filename.to_string()));
            }
            if !status.is_success() {
                return Err(StoreError::Server(format!("{}: {}", status, body)));
            }
            let parsed: OkResp = serde_json::from_str(&body)
                .map_err(|e| StoreError::Server(format!("invalid JSON from file delete: {}", e)))?;
            if !parsed.ok {
                let err = parsed.error.unwrap_or_else(|| "unknown error".to_string());
                if err.to_lowercase().contains("invalid") {
                    return Err(StoreError::InvalidFilename(err));
                }
                return Err(StoreError::Server(err));
            }
            Ok(())
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MarkdownSearchHit>, StoreError>> {
        Box::pin(async move {
            let trimmed = query.trim();
            if trimmed.is_empty() {
                return Ok(Vec::new());
            }
            let url = format!(
                "{}/api/notes/search?q={}&note={}&limit={}",
                self.base_url,
                url_encode(trimmed),
                url_encode(&self.notebook),
                limit.clamp(1, 200)
            );
            let resp = self
                .apply_auth(self.client.get(&url))
                .send()
                .await
                .map_err(|e| self.map_reqwest_err(e))?;
            let status = resp.status();
            let body = resp.text().await.map_err(|e| self.map_reqwest_err(e))?;
            self.check_auth_status(status, &body)?;
            if !status.is_success() {
                return Err(StoreError::Server(format!("{}: {}", status, body)));
            }
            let parsed: SearchResp = serde_json::from_str(&body)
                .map_err(|e| StoreError::Server(format!("invalid JSON from search: {}", e)))?;
            if !parsed.ok {
                return Err(StoreError::Server(
                    parsed.error.unwrap_or_else(|| "unknown error".to_string()),
                ));
            }
            let mut hits = Vec::new();
            for file in parsed.results {
                if file.note_id != self.notebook {
                    continue;
                }
                for m in file.matches {
                    hits.push(MarkdownSearchHit {
                        note_id: file.note_id.clone(),
                        filename: file.filename.clone(),
                        line: m.line,
                        snippet: m.snippet,
                    });
                }
            }
            Ok(hits)
        })
    }
}
