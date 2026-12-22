use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::markdown_store::NotesAuth;

pub const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Error returned when starting the RFC 8628 device authorization flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceCodeError {
    /// Server does not implement `/oauth/device/code` (HTTP 404/405).
    Unsupported(String),
    /// Network, parse, or server error.
    Other(String),
}

impl std::fmt::Display for DeviceCodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(msg) | Self::Other(msg) => write!(f, "{}", msg),
        }
    }
}

/// Detect whether the current terminal session is headless/remote and should not launch a browser.
pub fn is_headless_env() -> bool {
    is_headless_with(|k| std::env::var(k).ok(), cfg!(target_os = "linux"))
}

/// Testable helper for headless/remote detection.
pub fn is_headless_with<F>(getenv: F, check_linux_display: bool) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |k: &str| getenv(k).is_some_and(|v| !v.trim().is_empty());
    if non_empty("SSH_CONNECTION") || non_empty("SSH_CLIENT") || non_empty("SSH_TTY") {
        return true;
    }
    if check_linux_display && !non_empty("DISPLAY") && !non_empty("WAYLAND_DISPLAY") {
        return true;
    }
    false
}

/// Best-effort attempt to open `url` in the system browser. Returns `true` if spawn succeeded.
pub fn open_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().is_ok()
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .is_ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parse manually pasted OAuth callback input.
/// Accepts a full callback URL (`http://127.0.0.1:PORT/callback?code=...&state=...`),
/// a query string (`code=...&state=...`), or a bare authorization code.
pub fn parse_callback_input(input: &str) -> Result<(String, Option<String>), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty callback input".to_string());
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let query = if let Some((_, q)) = without_fragment.split_once('?') {
        Some(q)
    } else if without_fragment.contains('=') {
        Some(without_fragment)
    } else {
        None
    };

    let Some(q) = query else {
        return Ok((trimmed.to_string(), None));
    };

    let mut code = None;
    let mut state = None;
    let mut err = None;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "code" => code = Some(percent_decode(v)),
                "state" => state = Some(percent_decode(v)),
                "error" => err = Some(percent_decode(v)),
                _ => {}
            }
        }
    }
    if let Some(e) = err {
        return Err(format!("authorization error: {}", e));
    }
    let code = code
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing code parameter in callback input".to_string())?;
    Ok((code, state))
}

/// Stored credential type for a `rune notes` server URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    Bearer,
    Cookie,
}

/// Cached authentication credential for one `rune notes` server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialEntry {
    pub kind: AuthKind,
    pub secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl CredentialEntry {
    pub fn to_notes_auth(&self) -> NotesAuth {
        match self.kind {
            AuthKind::Bearer => NotesAuth::Bearer(self.secret.clone()),
            AuthKind::Cookie => NotesAuth::Cookie(self.secret.clone()),
        }
    }
}

/// Persistent credential store at `~/.rune/tui_credentials.json` (mode `0600` on Unix).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CredentialsStore {
    #[serde(default)]
    pub servers: HashMap<String, CredentialEntry>,
}

pub fn default_credentials_path() -> PathBuf {
    crate::config::data_dir().join("tui_credentials.json")
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

impl CredentialsStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in '{}': {}", path.display(), e))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize credentials: {}", e))?;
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

    pub fn get(&self, server_url: &str) -> Option<&CredentialEntry> {
        self.servers.get(&normalize_url(server_url))
    }

    pub fn set(&mut self, server_url: &str, entry: CredentialEntry) {
        self.servers.insert(normalize_url(server_url), entry);
    }

    pub fn remove(&mut self, server_url: &str) -> Option<CredentialEntry> {
        self.servers.remove(&normalize_url(server_url))
    }

    pub fn notes_auth_for(&self, server_url: &str) -> NotesAuth {
        self.get(server_url)
            .map(CredentialEntry::to_notes_auth)
            .unwrap_or(NotesAuth::None)
    }
}

/// Generate a cryptographically random URL-safe PKCE `(code_verifier, code_challenge)` pair (S256).
pub fn generate_pkce_pair() -> Result<(String, String), String> {
    let verifier = random_urlsafe_token(32)?;
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    Ok((verifier, challenge))
}

/// Generate a random URL-safe state/nonce string from OS randomness.
pub fn random_urlsafe_token(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom: {}", e))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read randomness: {}", e))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Build the `rune notes` OAuth PKCE authorization URL matching `src/serve/oauth_pkce.rs`.
pub fn build_authorize_url(
    base_url: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
) -> String {
    let base = normalize_url(base_url);
    format!(
        "{}/oauth/authorize?response_type=code&client_id=rune-tui&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state={}",
        base,
        percent_encode(redirect_uri),
        percent_encode(code_challenge),
        percent_encode(state),
    )
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
}

/// Exchange an OAuth authorization code + PKCE verifier for a Bearer access token.
pub async fn exchange_code_for_token(
    base_url: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<CredentialEntry, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))?;
    let url = format!("{}/oauth/token", normalize_url(base_url));
    let body_encoded = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&code_verifier={}",
        percent_encode(code),
        percent_encode(redirect_uri),
        percent_encode(code_verifier),
    );
    let resp = client
        .post(&url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body_encoded)
        .send()
        .await
        .map_err(|e| format!("token exchange request failed: {}", e))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("failed to read token response: {}", e))?;
    if !status.is_success() {
        return Err(format!("token exchange failed ({}): {}", status, body));
    }
    let parsed: TokenResponse =
        serde_json::from_str(&body).map_err(|e| format!("invalid token response JSON: {}", e))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expires_at = parsed.expires_in.map(|secs| now + secs);
    Ok(CredentialEntry {
        kind: AuthKind::Bearer,
        secret: parsed.access_token,
        login: None,
        expires_at,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceAuthorizationResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default = "default_device_poll_interval")]
    pub interval: u64,
}

fn default_device_poll_interval() -> u64 {
    5
}

#[derive(Debug, Deserialize)]
struct OAuthErrorResponse {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

/// Start RFC 8628 device authorization via `POST /oauth/device/code`.
pub async fn request_device_code(
    base_url: &str,
    client_id: &str,
) -> Result<DeviceAuthorizationResponse, DeviceCodeError> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| DeviceCodeError::Other(format!("failed to build HTTP client: {}", e)))?;
    let url = format!("{}/oauth/device/code", normalize_url(base_url));
    let body_encoded = format!("client_id={}", percent_encode(client_id));
    let resp = client
        .post(&url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(body_encoded)
        .send()
        .await
        .map_err(|e| DeviceCodeError::Other(format!("device code request failed: {}", e)))?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| {
        DeviceCodeError::Other(format!("failed to read device code response: {}", e))
    })?;
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
    {
        return Err(DeviceCodeError::Unsupported(format!(
            "server does not support device authorization ({})",
            status
        )));
    }
    if !status.is_success() {
        return Err(DeviceCodeError::Other(format!(
            "device code request failed ({}): {}",
            status, body
        )));
    }
    serde_json::from_str(&body)
        .map_err(|e| DeviceCodeError::Other(format!("invalid device code response JSON: {}", e)))
}

/// Poll `POST /oauth/token` using RFC 8628 device_code grant until approved, denied, or expired.
pub async fn poll_device_token(
    base_url: &str,
    device_code: &str,
    initial_interval_secs: u64,
    expires_in_secs: u64,
) -> Result<CredentialEntry, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))?;
    let url = format!("{}/oauth/token", normalize_url(base_url));
    let body_encoded = format!(
        "grant_type={}&device_code={}",
        percent_encode(DEVICE_CODE_GRANT_TYPE),
        percent_encode(device_code),
    );
    let mut interval_secs = initial_interval_secs.clamp(1, 30);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(expires_in_secs);

    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("device authorization timed out".to_string());
        }
        let sleep_dur = std::time::Duration::from_secs(interval_secs)
            .min(deadline.saturating_duration_since(tokio::time::Instant::now()));
        tokio::time::sleep(sleep_dur).await;

        let resp = client
            .post(&url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body_encoded.clone())
            .send()
            .await
            .map_err(|e| format!("device token poll failed: {}", e))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("failed to read token response: {}", e))?;
        if status.is_success() {
            let parsed: TokenResponse = serde_json::from_str(&body)
                .map_err(|e| format!("invalid token response JSON: {}", e))?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let expires_at = parsed.expires_in.map(|secs| now + secs);
            return Ok(CredentialEntry {
                kind: AuthKind::Bearer,
                secret: parsed.access_token,
                login: None,
                expires_at,
            });
        }
        if let Ok(err) = serde_json::from_str::<OAuthErrorResponse>(&body) {
            match err.error.as_str() {
                "authorization_pending" => continue,
                "slow_down" => {
                    interval_secs = (interval_secs + 5).min(30);
                    continue;
                }
                "access_denied" => return Err("authorization denied by user".to_string()),
                "expired_token" => return Err("device authorization code expired".to_string()),
                _ => {
                    let detail = err.error_description.unwrap_or(err.error);
                    return Err(format!("device authorization failed: {}", detail));
                }
            }
        }
        return Err(format!("device token poll failed ({}): {}", status, body));
    }
}

/// Authenticate using `POST /auth/local` and extract the `rune_sid` session cookie.
pub async fn local_login(
    base_url: &str,
    username: &str,
    password: &str,
) -> Result<CredentialEntry, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))?;
    let url = format!("{}/auth/local", normalize_url(base_url));
    let resp = client
        .post(&url)
        .json(&serde_json::json!({ "username": username, "password": password }))
        .send()
        .await
        .map_err(|e| format!("local login request failed: {}", e))?;
    let status = resp.status();

    let cookie_sid = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|s| {
            let first = s.split(';').next()?.trim();
            first.strip_prefix("rune_sid=").map(str::to_string)
        });

    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("local login failed ({}): {}", status, body));
    }
    let sid = cookie_sid
        .ok_or_else(|| "local login succeeded but missing rune_sid cookie".to_string())?;
    Ok(CredentialEntry {
        kind: AuthKind::Cookie,
        secret: sid,
        login: Some(username.to_string()),
        expires_at: None,
    })
}

/// Bind a one-shot loopback HTTP callback server on `127.0.0.1:0` for OAuth PKCE.
/// Returns `(redirect_uri, receiver_of_code_and_state)`.
pub async fn start_loopback_callback() -> Result<
    (
        String,
        tokio::sync::oneshot::Receiver<Result<(String, String), String>>,
    ),
    String,
> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind loopback callback: {}", e))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("failed to get loopback address: {}", e))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{}/callback", port);
    let (tx, rx) = tokio::sync::oneshot::channel();

    tokio::spawn(async move {
        let result = match listener.accept().await {
            Ok((mut stream, _)) => {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("");
                let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                let mut code = None;
                let mut state = None;
                let mut err = None;
                for pair in query.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "code" => code = Some(v.to_string()),
                            "state" => state = Some(v.to_string()),
                            "error" => err = Some(v.to_string()),
                            _ => {}
                        }
                    }
                }
                let (html, res) = if let Some(e) = err {
                    (
                        format!(
                            "<html><body><h3>Authorization failed: {}</h3></body></html>",
                            e
                        ),
                        Err(format!("authorization error: {}", e)),
                    )
                } else if let (Some(c), Some(s)) = (code, state) {
                    (
                        "<html><body><h3>Rune TUI authorized! You may close this tab.</h3></body></html>".to_string(),
                        Ok((c, s)),
                    )
                } else {
                    (
                        "<html><body><h3>Missing authorization code or state.</h3></body></html>"
                            .to_string(),
                        Err("missing code or state in callback".to_string()),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                res
            }
            Err(e) => Err(format!("loopback accept failed: {}", e)),
        };
        let _ = tx.send(result);
    });

    Ok((redirect_uri, rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pkce_pair_and_authorize_url() {
        let (verifier, challenge) = generate_pkce_pair().unwrap();
        assert!(verifier.len() >= 40);
        assert!(!challenge.is_empty());
        // Verify S256 relationship
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);

        let url = build_authorize_url(
            "http://localhost:9527/",
            "http://127.0.0.1:41234/callback",
            &challenge,
            "state-xyz",
        );
        assert!(url.starts_with("http://localhost:9527/oauth/authorize?"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state-xyz"));
    }

    #[test]
    fn test_credentials_store_round_trip_and_url_normalization() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tui_credentials.json");

        let mut store = CredentialsStore::default();
        store.set(
            "http://localhost:9527/",
            CredentialEntry {
                kind: AuthKind::Bearer,
                secret: "tok-123".to_string(),
                login: Some("sylee".to_string()),
                expires_at: Some(9999999999),
            },
        );
        store.save(&path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "credentials file must be 0600");
        }

        let loaded = CredentialsStore::load(&path).unwrap();
        assert_eq!(
            loaded.notes_auth_for("http://localhost:9527"),
            NotesAuth::Bearer("tok-123".to_string())
        );
        assert_eq!(loaded.notes_auth_for("http://other:9527"), NotesAuth::None);
    }

    #[test]
    fn test_is_headless_with() {
        let env_from = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            }
        };

        // Desktop Linux with DISPLAY
        assert!(!is_headless_with(env_from(&[("DISPLAY", ":0")]), true));
        // Desktop Linux with Wayland
        assert!(!is_headless_with(
            env_from(&[("WAYLAND_DISPLAY", "wayland-0")]),
            true
        ));
        // Headless Linux without DISPLAY/WAYLAND_DISPLAY
        assert!(is_headless_with(env_from(&[]), true));
        // macOS without DISPLAY (not headless)
        assert!(!is_headless_with(env_from(&[]), false));
        // SSH session on any platform
        assert!(is_headless_with(
            env_from(&[
                ("DISPLAY", ":0"),
                ("SSH_CONNECTION", "1.2.3.4 22 5.6.7.8 22")
            ]),
            true
        ));
        assert!(is_headless_with(
            env_from(&[("SSH_CLIENT", "1.2.3.4 22 22")]),
            false
        ));
        assert!(is_headless_with(
            env_from(&[("SSH_TTY", "/dev/pts/0")]),
            false
        ));
    }

    #[test]
    fn test_parse_callback_input() {
        assert_eq!(
            parse_callback_input("http://127.0.0.1:38683/callback?code=abc123&state=st%2D1")
                .unwrap(),
            ("abc123".to_string(), Some("st-1".to_string()))
        );
        assert_eq!(
            parse_callback_input("?code=xyz&state=s1#frag").unwrap(),
            ("xyz".to_string(), Some("s1".to_string()))
        );
        assert_eq!(
            parse_callback_input("code=xyz&state=s2").unwrap(),
            ("xyz".to_string(), Some("s2".to_string()))
        );
        assert_eq!(
            parse_callback_input("  bare_code_99  ").unwrap(),
            ("bare_code_99".to_string(), None)
        );
        assert!(parse_callback_input("   ").is_err());
        assert!(parse_callback_input("http://127.0.0.1:1/callback?error=access_denied").is_err());
        assert!(parse_callback_input("http://127.0.0.1:1/callback?state=only_state").is_err());
    }

    #[tokio::test]
    async fn test_request_device_code_unsupported_on_404() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        crate::provider::init_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let err = request_device_code(&format!("http://{}", addr), "rune-tui")
            .await
            .unwrap_err();
        assert!(matches!(err, DeviceCodeError::Unsupported(_)));
    }

    #[tokio::test]
    async fn test_poll_device_token_pending_slow_down_then_success() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        crate::provider::init_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let responses = [
                (
                    "400 Bad Request",
                    r#"{"error":"authorization_pending","error_description":"pending"}"#,
                ),
                (
                    "200 OK",
                    r#"{"access_token":"dev-tok-99","token_type":"Bearer","expires_in":3600}"#,
                ),
            ];
            for (status, body) in responses {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });
        let entry = poll_device_token(&format!("http://{}", addr), "dc-1", 1, 15)
            .await
            .unwrap();
        assert_eq!(entry.kind, AuthKind::Bearer);
        assert_eq!(entry.secret, "dev-tok-99");
        assert!(entry.expires_at.is_some());
    }

    #[tokio::test]
    async fn test_poll_device_token_access_denied() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        crate::provider::init_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let body = r#"{"error":"access_denied","error_description":"denied"}"#;
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        let err = poll_device_token(&format!("http://{}", addr), "dc-2", 1, 15)
            .await
            .unwrap_err();
        assert!(err.contains("denied"));
    }

    #[tokio::test]
    async fn test_loopback_callback_receives_code_and_state() {
        crate::provider::init_crypto_provider();
        let (redirect_uri, rx) = start_loopback_callback().await.unwrap();
        let hit_url = format!("{}?code=abc123&state=xyz789", redirect_uri);
        let resp = reqwest::get(&hit_url).await.unwrap();
        assert!(resp.status().is_success());
        let (code, state) = rx.await.unwrap().unwrap();
        assert_eq!(code, "abc123");
        assert_eq!(state, "xyz789");
    }
}
