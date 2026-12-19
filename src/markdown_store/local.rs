use std::path::{Path, PathBuf};

use futures::future::BoxFuture;

use super::{validate_md_filename, MarkdownSearchHit, MarkdownStore, StoreError};

const MAX_MATCHES_PER_FILE: usize = 10;
const SNIPPET_MAX_CHARS: usize = 120;

/// Local directory implementation of `MarkdownStore`.
#[derive(Debug, Clone)]
pub struct LocalDirStore {
    dir: PathBuf,
    note_id: String,
}

impl LocalDirStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let note_id = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("local")
            .to_string();
        Self { dir, note_id }
    }

    pub fn with_note_id(dir: impl Into<PathBuf>, note_id: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            note_id: note_id.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn build_snippet(line: &str, needle_lower: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= SNIPPET_MAX_CHARS {
        return trimmed.to_string();
    }
    let lower = trimmed.to_lowercase();
    let match_char_idx = lower
        .find(needle_lower)
        .map(|byte_idx| lower[..byte_idx].chars().count())
        .unwrap_or(0);
    let total_chars = trimmed.chars().count();
    let half = SNIPPET_MAX_CHARS / 2;
    let start_char = match_char_idx.saturating_sub(half);
    let end_char = (start_char + SNIPPET_MAX_CHARS).min(total_chars);
    let slice: String = trimmed
        .chars()
        .skip(start_char)
        .take(end_char - start_char)
        .collect();
    let mut out = String::new();
    if start_char > 0 {
        out.push_str("...");
    }
    out.push_str(&slice);
    if end_char < total_chars {
        out.push_str("...");
    }
    out
}

impl MarkdownStore for LocalDirStore {
    fn label(&self) -> String {
        format!("local:{}", self.dir.display())
    }

    fn list(&self) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        Box::pin(async move {
            let mut names = Vec::new();
            match tokio::fs::read_dir(&self.dir).await {
                Ok(mut rd) => {
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.ends_with(".md") {
                            names.push(name);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(StoreError::Io(e.to_string())),
            }
            names.sort();
            Ok(names)
        })
    }

    fn read<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<String, StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            let path = self.dir.join(filename);
            match tokio::fs::read_to_string(&path).await {
                Ok(content) => Ok(content),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err(StoreError::NotFound(filename.to_string()))
                }
                Err(e) => Err(StoreError::Io(e.to_string())),
            }
        })
    }

    fn write<'a>(
        &'a self,
        filename: &'a str,
        content: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            tokio::fs::create_dir_all(&self.dir)
                .await
                .map_err(|e| StoreError::Io(e.to_string()))?;
            let path = self.dir.join(filename);
            crate::tools::atomic_write_file(&path, content)
                .await
                .map_err(|e| StoreError::Io(e.to_string()))
        })
    }

    fn delete<'a>(&'a self, filename: &'a str) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            validate_md_filename(filename)?;
            let path = self.dir.join(filename);
            match tokio::fs::remove_file(&path).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Err(StoreError::NotFound(filename.to_string()))
                }
                Err(e) => Err(StoreError::Io(e.to_string())),
            }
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
            let max_hits = limit.max(1);
            let needle_lower = trimmed.to_lowercase();
            let files = self.list().await?;
            let mut hits = Vec::new();

            for fname in files {
                if hits.len() >= max_hits {
                    break;
                }
                let content = match tokio::fs::read_to_string(self.dir.join(&fname)).await {
                    Ok(c) => c,
                    Err(_) => continue,
                };
                let mut file_hits = 0usize;
                for (idx, line) in content.lines().enumerate() {
                    if line.to_lowercase().contains(&needle_lower) {
                        hits.push(MarkdownSearchHit {
                            note_id: self.note_id.clone(),
                            filename: fname.clone(),
                            line: idx + 1,
                            snippet: build_snippet(line, &needle_lower),
                        });
                        file_hits += 1;
                        if file_hits >= MAX_MATCHES_PER_FILE || hits.len() >= max_hits {
                            break;
                        }
                    }
                }
            }

            Ok(hits)
        })
    }
}
