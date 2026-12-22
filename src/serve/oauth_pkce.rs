use crate::serve::oauth::{get_cookie, Role};
use crate::serve::ServerState;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect},
    Form, Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

pub const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const AUTH_CODE_TTL_SECS: u64 = 180;
const DEVICE_CODE_TTL_SECS: u64 = 600;
const DEVICE_POLL_INTERVAL_SECS: u64 = 5;
const DEVICE_MAX_PENDING: usize = 256;
const DEVICE_MAX_LOOKUP_FAILURES: u32 = 20;
const DEVICE_FAILURE_WINDOW_SECS: u64 = 60;
/// 32-char alphabet (excludes ambiguous 0/O/1/I); maps 5 random bits uniformly with no modulo bias.
const DEVICE_USER_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Verification of PKCE challenge
pub fn verify_pkce(code_verifier: &str, code_challenge: &str) -> bool {
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let hash = hasher.finalize();
    let computed_challenge = URL_SAFE_NO_PAD.encode(hash);
    computed_challenge == code_challenge
}

pub struct AuthCode {
    pub code: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub role: Role,
    pub login: String,
    pub expires_at: std::time::Instant,
}

#[derive(Clone, Debug)]
pub enum DeviceCodeStatus {
    Pending,
    Approved { role: Role, login: String },
    Denied,
}

#[derive(Clone, Debug)]
pub struct DeviceAuthEntry {
    pub device_code: String,
    pub user_code: String,
    pub client_id: String,
    pub status: DeviceCodeStatus,
    pub interval_secs: u64,
    pub last_poll: Option<std::time::Instant>,
    pub expires_at: std::time::Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DevicePollResult {
    Approved { role: Role, login: String },
    Denied,
    Pending,
    SlowDown,
    Expired,
    Invalid,
}

struct DeviceCodeState {
    by_device_code: HashMap<String, DeviceAuthEntry>,
    by_user_code: HashMap<String, String>,
    failed_lookups: u32,
    failure_window_start: std::time::Instant,
}

impl DeviceCodeState {
    fn new() -> Self {
        Self {
            by_device_code: HashMap::new(),
            by_user_code: HashMap::new(),
            failed_lookups: 0,
            failure_window_start: std::time::Instant::now(),
        }
    }

    fn sweep_expired(&mut self, now: std::time::Instant) {
        self.by_device_code.retain(|_, v| v.expires_at > now);
        self.by_user_code
            .retain(|_, dc| self.by_device_code.contains_key(dc));
    }

    fn remove(&mut self, device_code: &str) {
        if let Some(entry) = self.by_device_code.remove(device_code) {
            self.by_user_code
                .remove(&normalize_user_code(&entry.user_code));
        }
    }
}

pub fn normalize_user_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn generate_user_code() -> String {
    let mut raw = [0u8; 8];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut raw)
        })
        .is_ok();
    if !filled {
        let fallback = crate::serve::oauth::generate_session_id();
        let digest = Sha256::digest(fallback.as_bytes());
        raw.copy_from_slice(&digest[..8]);
    }
    let chars: String = raw
        .iter()
        .map(|b| DEVICE_USER_CODE_ALPHABET[(b & 0x1f) as usize] as char)
        .collect();
    format!("{}-{}", &chars[..4], &chars[4..8])
}

#[derive(Clone)]
pub struct AuthCodeStore {
    codes: Arc<RwLock<HashMap<String, AuthCode>>>,
    device_codes: Arc<RwLock<DeviceCodeState>>,
}

impl AuthCodeStore {
    pub fn new() -> Self {
        Self {
            codes: Arc::new(RwLock::new(HashMap::new())),
            device_codes: Arc::new(RwLock::new(DeviceCodeState::new())),
        }
    }

    pub async fn insert(&self, code: AuthCode) {
        self.codes.write().await.insert(code.code.clone(), code);
    }

    pub async fn get(&self, code: &str) -> Option<AuthCode> {
        let mut store = self.codes.write().await;
        if let Some(c) = store.get(code) {
            if std::time::Instant::now() > c.expires_at {
                store.remove(code);
                None
            } else {
                store.remove(code) // single use
            }
        } else {
            None
        }
    }

    pub async fn insert_device_code(
        &self,
        client_id: String,
        ttl_secs: u64,
        interval_secs: u64,
    ) -> Result<DeviceAuthEntry, &'static str> {
        let mut state = self.device_codes.write().await;
        let now = std::time::Instant::now();
        state.sweep_expired(now);
        if state.by_device_code.len() >= DEVICE_MAX_PENDING {
            return Err("too many pending device authorization requests");
        }
        let device_code = crate::notes_auth::random_urlsafe_token(32)
            .unwrap_or_else(|_| crate::serve::oauth::generate_session_id());
        let mut user_code = generate_user_code();
        while state
            .by_user_code
            .contains_key(&normalize_user_code(&user_code))
        {
            user_code = generate_user_code();
        }
        let entry = DeviceAuthEntry {
            device_code: device_code.clone(),
            user_code: user_code.clone(),
            client_id,
            status: DeviceCodeStatus::Pending,
            interval_secs,
            last_poll: None,
            expires_at: now + std::time::Duration::from_secs(ttl_secs),
        };
        state
            .by_user_code
            .insert(normalize_user_code(&user_code), device_code.clone());
        state.by_device_code.insert(device_code, entry.clone());
        Ok(entry)
    }

    pub async fn find_pending_device_by_user_code(
        &self,
        raw_user_code: &str,
    ) -> Option<DeviceAuthEntry> {
        let normalized = normalize_user_code(raw_user_code);
        if normalized.is_empty() {
            return None;
        }
        let state = self.device_codes.read().await;
        let dc = state.by_user_code.get(&normalized)?;
        let entry = state.by_device_code.get(dc)?;
        if std::time::Instant::now() > entry.expires_at {
            return None;
        }
        if matches!(entry.status, DeviceCodeStatus::Pending) {
            Some(entry.clone())
        } else {
            None
        }
    }

    pub async fn resolve_device_by_user_code(
        &self,
        raw_user_code: &str,
        approve: bool,
        role: Role,
        login: String,
    ) -> Result<DeviceAuthEntry, &'static str> {
        let mut state = self.device_codes.write().await;
        let now = std::time::Instant::now();
        state.sweep_expired(now);
        if now.duration_since(state.failure_window_start)
            >= std::time::Duration::from_secs(DEVICE_FAILURE_WINDOW_SECS)
        {
            state.failed_lookups = 0;
            state.failure_window_start = now;
        }
        if state.failed_lookups >= DEVICE_MAX_LOOKUP_FAILURES {
            return Err("Too many invalid attempts. Please wait a minute and try again.");
        }
        let normalized = normalize_user_code(raw_user_code);
        let Some(dc) = state.by_user_code.get(&normalized).cloned() else {
            state.failed_lookups += 1;
            return Err("Invalid or expired code.");
        };
        let Some(entry) = state.by_device_code.get_mut(&dc) else {
            state.by_user_code.remove(&normalized);
            state.failed_lookups += 1;
            return Err("Invalid or expired code.");
        };
        if !matches!(entry.status, DeviceCodeStatus::Pending) {
            state.by_user_code.remove(&normalized);
            state.failed_lookups += 1;
            return Err("This code has already been used.");
        }
        entry.status = if approve {
            DeviceCodeStatus::Approved { role, login }
        } else {
            DeviceCodeStatus::Denied
        };
        let result = entry.clone();
        state.by_user_code.remove(&normalized);
        Ok(result)
    }

    pub async fn poll_device_code(&self, device_code: &str) -> DevicePollResult {
        let mut state = self.device_codes.write().await;
        let now = std::time::Instant::now();
        let Some(entry) = state.by_device_code.get_mut(device_code) else {
            return DevicePollResult::Invalid;
        };
        if now > entry.expires_at {
            state.remove(device_code);
            return DevicePollResult::Expired;
        }
        match entry.status.clone() {
            DeviceCodeStatus::Approved { role, login } => {
                state.remove(device_code);
                DevicePollResult::Approved { role, login }
            }
            DeviceCodeStatus::Denied => {
                state.remove(device_code);
                DevicePollResult::Denied
            }
            DeviceCodeStatus::Pending => {
                let min_gap = entry.interval_secs.saturating_sub(1);
                if let Some(last) = entry.last_poll {
                    if min_gap > 0
                        && now.duration_since(last) < std::time::Duration::from_secs(min_gap)
                    {
                        entry.interval_secs = (entry.interval_secs + 5).min(30);
                        entry.last_poll = Some(now);
                        return DevicePollResult::SlowDown;
                    }
                }
                entry.last_poll = Some(now);
                DevicePollResult::Pending
            }
        }
    }

    pub async fn sweep_expired(&self) {
        let now = std::time::Instant::now();
        self.codes.write().await.retain(|_, v| v.expires_at > now);
        self.device_codes.write().await.sweep_expired(now);
    }
}

impl Default for AuthCodeStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct OAuthAccessToken {
    pub token: String,
    pub role: Role,
    pub login: String,
    pub expires_at: i64,
}

#[derive(Clone)]
pub struct OAuthTokenStore {
    inner: Arc<RwLock<HashMap<String, OAuthAccessToken>>>,
    db: Option<crate::serve::db::ChatDb>,
}

impl OAuthTokenStore {
    pub fn new() -> Self {
        Self::new_with_db(None)
    }

    pub fn new_with_db(db: Option<crate::serve::db::ChatDb>) -> Self {
        let mut map = HashMap::new();
        if let Some(ref db) = db {
            if let Ok(records) = db.load_active_oauth_tokens() {
                for (token, role_str, login, expires_at) in records {
                    let role = Role::from_str(&role_str);
                    map.insert(
                        token.clone(),
                        OAuthAccessToken {
                            token,
                            role,
                            login,
                            expires_at,
                        },
                    );
                }
            }
        }
        Self {
            inner: Arc::new(RwLock::new(map)),
            db,
        }
    }

    pub async fn insert(&self, token: OAuthAccessToken) {
        if let Some(ref db) = self.db {
            let role_str = token.role.as_str().to_string();
            let _ = db.save_oauth_token(&token.token, &role_str, &token.login, token.expires_at);
        }
        self.inner.write().await.insert(token.token.clone(), token);
    }

    pub async fn get(&self, token: &str) -> Option<OAuthAccessToken> {
        let mut store = self.inner.write().await;
        if let Some(t) = store.get(token) {
            let now = crate::serve::db::now_secs();
            if now > t.expires_at {
                if let Some(ref db) = self.db {
                    let _ = db.remove_oauth_token(token);
                }
                store.remove(token);
                None
            } else {
                Some(t.clone())
            }
        } else {
            None
        }
    }

    /// Revoke (delete) an access token immediately, e.g. on user-initiated
    /// logout from an OAuth client such as the browser extension. Returns
    /// true if a token was actually present and removed.
    pub async fn remove(&self, token: &str) -> bool {
        if let Some(ref db) = self.db {
            let _ = db.remove_oauth_token(token);
        }
        self.inner.write().await.remove(token).is_some()
    }

    pub async fn sweep_expired(&self) {
        let now = crate::serve::db::now_secs();
        if let Some(ref db) = self.db {
            let _ = db.sweep_expired_auth();
        }
        self.inner.write().await.retain(|_, v| v.expires_at > now);
    }
}

impl Default for OAuthTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    pub response_type: String,
    pub client_id: Option<String>,
    pub redirect_uri: String,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub state: Option<String>,
    pub scope: Option<String>,
}

pub async fn oauth_authorize_handler(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<AuthorizeQuery>,
) -> impl IntoResponse {
    let state_param = query.state.clone().unwrap_or_default();

    let error_redirect = |err: &str, desc: &str| {
        let url = format!(
            "{}?error={}&error_description={}&state={}",
            query.redirect_uri,
            err,
            crate::serve::oauth::urlencod(desc),
            crate::serve::oauth::urlencod(&state_param)
        );
        Redirect::to(&url).into_response()
    };

    if query.response_type != "code" {
        return error_redirect(
            "unsupported_response_type",
            "Only code response type is supported",
        );
    }

    let ccm = query.code_challenge_method.as_deref().unwrap_or("S256");
    if ccm != "S256" && ccm != "plain" {
        return error_redirect("invalid_request", "Unsupported code_challenge_method");
    }

    let sid = get_cookie(&headers, "rune_sid");
    let session = match sid {
        Some(ref id) => state.sessions.get(id).await,
        None => None,
    };

    if let Some(sess) = session {
        let code = crate::serve::oauth::generate_session_id();
        let auth_code = AuthCode {
            code: code.clone(),
            client_id: query.client_id.clone().unwrap_or_default(),
            redirect_uri: query.redirect_uri.clone(),
            code_challenge: query.code_challenge.clone().unwrap_or_default(),
            role: sess.role.clone(),
            login: sess.login.clone(),
            expires_at: std::time::Instant::now()
                + std::time::Duration::from_secs(AUTH_CODE_TTL_SECS),
        };
        state.oauth_codes.insert(auth_code).await;

        let redirect_url = format!(
            "{}?code={}&state={}",
            query.redirect_uri,
            code,
            crate::serve::oauth::urlencod(&state_param)
        );
        Redirect::to(&redirect_url).into_response()
    } else {
        // Not logged in -> Redirect to login page / with `next` parameter preserving the authorize URL
        let mut authorize_uri = format!(
            "/oauth/authorize?response_type={}&redirect_uri={}",
            crate::serve::oauth::urlencod(&query.response_type),
            crate::serve::oauth::urlencod(&query.redirect_uri)
        );
        if let Some(ref cid) = query.client_id {
            authorize_uri.push_str(&format!(
                "&client_id={}",
                crate::serve::oauth::urlencod(cid)
            ));
        }
        if let Some(ref cc) = query.code_challenge {
            authorize_uri.push_str(&format!(
                "&code_challenge={}",
                crate::serve::oauth::urlencod(cc)
            ));
        }
        if let Some(ref ccm_val) = query.code_challenge_method {
            authorize_uri.push_str(&format!(
                "&code_challenge_method={}",
                crate::serve::oauth::urlencod(ccm_val)
            ));
        }
        if let Some(ref st) = query.state {
            authorize_uri.push_str(&format!("&state={}", crate::serve::oauth::urlencod(st)));
        }
        if let Some(ref sc) = query.scope {
            authorize_uri.push_str(&format!("&scope={}", crate::serve::oauth::urlencod(sc)));
        }

        let login_url = format!("/?next={}", crate::serve::oauth::urlencod(&authorize_uri));
        Redirect::to(&login_url).into_response()
    }
}

#[derive(Deserialize)]
pub struct TokenRequest {
    pub grant_type: String,
    pub code: Option<String>,
    pub device_code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub code_verifier: Option<String>,
}

#[derive(Serialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
}

#[derive(Serialize)]
pub struct TokenError {
    pub error: String,
    pub error_description: String,
}

async fn issue_access_token(
    state: &ServerState,
    role: Role,
    login: String,
) -> axum::response::Response {
    let token = crate::serve::oauth::generate_session_id();
    let expires_in: u64 = 30 * 24 * 3600; // 30 days
    let expires_at = crate::serve::db::now_secs() + expires_in as i64;
    let access_token = OAuthAccessToken {
        token: token.clone(),
        role,
        login,
        expires_at,
    };

    state.oauth_tokens.insert(access_token).await;

    Json(TokenResponse {
        access_token: token,
        token_type: "Bearer".to_string(),
        expires_in,
    })
    .into_response()
}

pub async fn oauth_token_handler(
    State(state): State<ServerState>,
    Form(req): Form<TokenRequest>,
) -> impl IntoResponse {
    let err = |error: &str, desc: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(TokenError {
                error: error.to_string(),
                error_description: desc.to_string(),
            }),
        )
            .into_response()
    };

    match req.grant_type.as_str() {
        "authorization_code" => {
            let code = match req.code.as_deref().filter(|s| !s.is_empty()) {
                Some(c) => c,
                None => return err("invalid_request", "Missing authorization code"),
            };

            let auth_code = match state.oauth_codes.get(code).await {
                Some(c) => c,
                None => return err("invalid_grant", "Invalid or expired authorization code"),
            };

            // client_id is not validated — no pre-registration required.

            if let Some(ref req_uri) = req.redirect_uri {
                if !auth_code.redirect_uri.is_empty() && &auth_code.redirect_uri != req_uri {
                    return err("invalid_grant", "Redirect URI mismatch");
                }
            }

            let verifier = req.code_verifier.as_deref().unwrap_or_default();
            if !auth_code.code_challenge.is_empty()
                && !verify_pkce(verifier, &auth_code.code_challenge)
            {
                return err("invalid_grant", "PKCE verification failed");
            }

            issue_access_token(&state, auth_code.role, auth_code.login).await
        }
        DEVICE_CODE_GRANT_TYPE => {
            let device_code = match req.device_code.as_deref().filter(|s| !s.is_empty()) {
                Some(dc) => dc,
                None => return err("invalid_request", "Missing device_code"),
            };

            match state.oauth_codes.poll_device_code(device_code).await {
                DevicePollResult::Approved { role, login } => {
                    issue_access_token(&state, role, login).await
                }
                DevicePollResult::Pending => err(
                    "authorization_pending",
                    "The authorization request is still pending",
                ),
                DevicePollResult::SlowDown => err(
                    "slow_down",
                    "Polling too frequently; increase your polling interval",
                ),
                DevicePollResult::Denied => {
                    err("access_denied", "The authorization request was denied")
                }
                DevicePollResult::Expired => err("expired_token", "The device_code has expired"),
                DevicePollResult::Invalid => err("invalid_grant", "Invalid device_code"),
            }
        }
        _ => err(
            "unsupported_grant_type",
            "Supported grant types are authorization_code and device_code",
        ),
    }
}

fn request_base_url(headers: &HeaderMap) -> String {
    let proto = crate::serve::oauth::detect_proto(headers);
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("localhost:9527");
    format!("{}://{}", proto, host)
}

fn is_same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let origin_host = origin
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or(origin);
    let expected_host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .unwrap_or("");
    !expected_host.is_empty() && origin_host.eq_ignore_ascii_case(expected_host)
}

fn parse_device_client_id(headers: &HeaderMap, body: &[u8]) -> String {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let parsed = if ct.contains("application/json") {
        serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("client_id")?.as_str().map(str::to_string))
    } else {
        let s = std::str::from_utf8(body).unwrap_or("");
        s.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "client_id").then(|| v.replace('+', " "))
        })
    };
    parsed
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "rune-tui".to_string())
}

/// `POST /oauth/device/code` — RFC 8628 device authorization endpoint.
pub async fn oauth_device_code_handler(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let client_id = parse_device_client_id(&headers, &body);
    let entry = match state
        .oauth_codes
        .insert_device_code(client_id, DEVICE_CODE_TTL_SECS, DEVICE_POLL_INTERVAL_SECS)
        .await
    {
        Ok(e) => e,
        Err(msg) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(TokenError {
                    error: "slow_down".to_string(),
                    error_description: msg.to_string(),
                }),
            )
                .into_response();
        }
    };

    let base_url = request_base_url(&headers);
    let verification_uri = format!("{}/oauth/device", base_url);
    let verification_uri_complete = format!(
        "{}?user_code={}",
        verification_uri,
        crate::serve::oauth::urlencod(&entry.user_code)
    );

    Json(serde_json::json!({
        "device_code": entry.device_code,
        "user_code": entry.user_code,
        "verification_uri": verification_uri,
        "verification_uri_complete": verification_uri_complete,
        "expires_in": DEVICE_CODE_TTL_SECS,
        "interval": entry.interval_secs,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct DevicePageQuery {
    pub user_code: Option<String>,
}

fn device_html_response(status: StatusCode, body_html: String) -> axum::response::Response {
    let page = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Rune — Device Authorization</title>
  <style>
    body {{ font-family: system-ui, -apple-system, sans-serif; background: #0f172a; color: #e2e8f0; display: flex; align-items: center; justify-content: center; min-height: 100vh; margin: 0; padding: 1rem; }}
    .card {{ background: #1e293b; border: 1px solid #334155; border-radius: 12px; max-width: 420px; width: 100%; padding: 1.75rem; box-shadow: 0 20px 40px rgba(0,0,0,0.35); }}
    h1 {{ font-size: 1.25rem; margin: 0 0 0.75rem; }}
    p {{ font-size: 0.92rem; line-height: 1.5; color: #cbd5e1; margin: 0.5rem 0; }}
    .warn {{ background: rgba(245, 158, 11, 0.12); border: 1px solid rgba(245, 158, 11, 0.35); color: #fde68a; border-radius: 8px; padding: 0.65rem 0.85rem; font-size: 0.85rem; margin: 1rem 0; }}
    .err {{ background: rgba(239, 68, 68, 0.12); border: 1px solid rgba(239, 68, 68, 0.4); color: #fecaca; border-radius: 8px; padding: 0.65rem 0.85rem; font-size: 0.85rem; margin: 1rem 0; }}
    .ok {{ background: rgba(34, 197, 94, 0.12); border: 1px solid rgba(34, 197, 94, 0.4); color: #bbf7d0; border-radius: 8px; padding: 0.65rem 0.85rem; font-size: 0.9rem; margin: 1rem 0; }}
    input[type="text"] {{ width: 100%; box-sizing: border-box; font-family: ui-monospace, SFMono-Regular, monospace; font-size: 1.35rem; letter-spacing: 0.12em; text-align: center; text-transform: uppercase; padding: 0.7rem; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f8fafc; margin: 0.5rem 0 1rem; }}
    .btns {{ display: flex; gap: 0.75rem; margin-top: 0.5rem; }}
    button {{ flex: 1; padding: 0.65rem 1rem; border-radius: 8px; border: none; font-size: 0.95rem; font-weight: 600; cursor: pointer; }}
    .approve {{ background: #22c55e; color: #052e16; }}
    .deny {{ background: #334155; color: #f8fafc; }}
    a {{ color: #7dd3fc; }}
    code {{ font-family: ui-monospace, SFMono-Regular, monospace; color: #f8fafc; }}
  </style>
</head>
<body>
  <div class="card">
    {body_html}
  </div>
</body>
</html>"#
    );
    (status, [(header::CACHE_CONTROL, "no-store")], Html(page)).into_response()
}

/// `GET /oauth/device` — user verification page for RFC 8628 device flow.
pub async fn oauth_device_page_handler(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Query(query): Query<DevicePageQuery>,
) -> impl IntoResponse {
    let sid = get_cookie(&headers, "rune_sid");
    let session = match sid {
        Some(ref id) => state.sessions.get(id).await,
        None => None,
    };

    let Some(sess) = session else {
        let mut next = "/oauth/device".to_string();
        if let Some(ref uc) = query.user_code {
            let trimmed = uc.trim();
            if !trimmed.is_empty() {
                next.push_str(&format!(
                    "?user_code={}",
                    crate::serve::oauth::urlencod(trimmed)
                ));
            }
        }
        let login_url = format!("/?next={}", crate::serve::oauth::urlencod(&next));
        return Redirect::to(&login_url).into_response();
    };

    let prefill = query.user_code.as_deref().unwrap_or("").trim();
    let esc_login = crate::serve::api::html_escape(&sess.login);
    let esc_prefill = crate::serve::api::html_escape(prefill);

    let info_html = if !prefill.is_empty() {
        if let Some(entry) = state
            .oauth_codes
            .find_pending_device_by_user_code(prefill)
            .await
        {
            format!(
                r#"<div class="warn">Client: <code>{}</code><br>Verify that this code matches what is shown in your terminal before approving.</div>"#,
                crate::serve::api::html_escape(&entry.client_id)
            )
        } else {
            r#"<div class="err">This code is invalid, expired, or has already been used. Double-check the code shown in your terminal.</div>"#.to_string()
        }
    } else {
        r#"<div class="warn">Enter the code shown in your terminal. Only approve requests that you initiated.</div>"#.to_string()
    };

    let body = format!(
        r#"<h1>Authorize Device</h1>
<p>Signed in as <strong>{esc_login}</strong>.</p>
{info_html}
<form method="post" action="/oauth/device/approve">
  <label for="user_code" style="font-size:0.85rem;color:#94a3b8;">Device Code</label>
  <input id="user_code" name="user_code" type="text" value="{esc_prefill}" placeholder="XXXX-XXXX" maxlength="16" autocomplete="off" required>
  <div class="btns">
    <button type="submit" name="action" value="deny" class="deny">Deny</button>
    <button type="submit" name="action" value="approve" class="approve">Authorize</button>
  </div>
</form>"#
    );
    device_html_response(StatusCode::OK, body)
}

#[derive(Deserialize)]
pub struct DeviceApproveForm {
    pub user_code: String,
    pub action: String,
}

/// `POST /oauth/device/approve` — approve or deny a pending device code.
pub async fn oauth_device_approve_handler(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Form(form): Form<DeviceApproveForm>,
) -> impl IntoResponse {
    if !is_same_origin(&headers) {
        return device_html_response(
            StatusCode::FORBIDDEN,
            r#"<h1>Forbidden</h1><div class="err">Cross-origin authorization request rejected.</div>"#.to_string(),
        );
    }

    let sid = get_cookie(&headers, "rune_sid");
    let session = match sid {
        Some(ref id) => state.sessions.get(id).await,
        None => None,
    };

    let Some(sess) = session else {
        let login_url = format!("/?next={}", crate::serve::oauth::urlencod("/oauth/device"));
        return Redirect::to(&login_url).into_response();
    };

    let approve = match form.action.as_str() {
        "approve" => true,
        "deny" => false,
        _ => {
            return device_html_response(
                StatusCode::BAD_REQUEST,
                r#"<h1>Invalid Request</h1><div class="err">Missing or invalid action.</div><p><a href="/oauth/device">Try again</a></p>"#.to_string(),
            );
        }
    };

    match state
        .oauth_codes
        .resolve_device_by_user_code(&form.user_code, approve, sess.role, sess.login)
        .await
    {
        Ok(entry) if approve => device_html_response(
            StatusCode::OK,
            format!(
                r#"<h1>Device Authorized</h1><div class="ok">Client <code>{}</code> (code <code>{}</code>) has been authorized. You may close this tab and return to your terminal.</div>"#,
                crate::serve::api::html_escape(&entry.client_id),
                crate::serve::api::html_escape(&entry.user_code)
            ),
        ),
        Ok(entry) => device_html_response(
            StatusCode::OK,
            format!(
                r#"<h1>Authorization Denied</h1><div class="err">Denied request for <code>{}</code> (code <code>{}</code>). You may close this tab.</div>"#,
                crate::serve::api::html_escape(&entry.client_id),
                crate::serve::api::html_escape(&entry.user_code)
            ),
        ),
        Err(msg) => device_html_response(
            StatusCode::BAD_REQUEST,
            format!(
                r#"<h1>Authorization Failed</h1><div class="err">{}</div><p><a href="/oauth/device">Back to device authorization</a></p>"#,
                crate::serve::api::html_escape(msg)
            ),
        ),
    }
}

#[derive(Deserialize)]
pub struct RevokeRequest {
    pub token: String,
}

/// `POST /oauth/revoke` — RFC 7009 style token revocation. Always returns
/// 200 regardless of whether the token existed (per spec, to avoid leaking
/// whether a given token string is/was valid). Used by OAuth clients such as
/// the browser extension to implement an explicit "Logout" action, since
/// otherwise a leaked/forgotten access_token would remain valid for its full
/// (currently 30-day) lifetime with no way to invalidate it server-side.
pub async fn oauth_revoke_handler(
    State(state): State<ServerState>,
    Form(req): Form<RevokeRequest>,
) -> impl IntoResponse {
    let removed = state.oauth_tokens.remove(&req.token).await;
    if removed {
        info!("[oauth] token revoked");
    }
    StatusCode::OK
}

pub async fn oauth_metadata_handler(headers: HeaderMap) -> impl IntoResponse {
    let base_url = request_base_url(&headers);

    let metadata = serde_json::json!({
        "issuer": base_url,
        "authorization_endpoint": format!("{}/oauth/authorize", base_url),
        "device_authorization_endpoint": format!("{}/oauth/device/code", base_url),
        "token_endpoint": format!("{}/oauth/token", base_url),
        "registration_endpoint": format!("{}/oauth/register", base_url),
        "grant_types_supported": ["authorization_code", DEVICE_CODE_GRANT_TYPE],
        "code_challenge_methods_supported": ["S256"],
        "response_types_supported": ["code"],
        "token_endpoint_auth_methods_supported": ["none"],
    });

    Json(metadata).into_response()
}

/// `GET /.well-known/oauth-protected-resource` — RFC 9728 protected resource metadata.
/// Tells OAuth clients which authorization server protects this resource.
pub async fn oauth_protected_resource_handler(headers: HeaderMap) -> impl IntoResponse {
    let proto = crate::serve::oauth::detect_proto(&headers);
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:9527");

    let base_url = format!("{}://{}", proto, host);

    let metadata = serde_json::json!({
        "resource": format!("{}/mcp", base_url),
        "authorization_servers": [base_url],
        "bearer_methods_supported": ["header"],
    });

    Json(metadata).into_response()
}

/// `POST /oauth/register` — RFC 7591 Dynamic Client Registration.
/// Accepts any registration without validation (open-client model: security
/// comes from PKCE + user session, not client identity).
#[derive(Deserialize, Default)]
pub struct RegistrationRequest {
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub grant_types: Vec<String>,
    #[serde(default)]
    pub response_types: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub code_challenge_method: Option<String>,
    // Accept but ignore any extra fields from the client
    #[serde(default)]
    pub client_id: Option<String>,
}

pub async fn oauth_register_handler(Json(req): Json<RegistrationRequest>) -> impl IntoResponse {
    // Issue a client_id (reuse the one the client sent, or generate a new one)
    let client_id = req
        .client_id
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::serve::oauth::generate_session_id());

    let redirect_uris = if req.redirect_uris.is_empty() {
        serde_json::Value::Array(vec![])
    } else {
        serde_json::Value::Array(
            req.redirect_uris
                .iter()
                .map(|u| serde_json::Value::String(u.clone()))
                .collect(),
        )
    };

    let response = serde_json::json!({
        "client_id": client_id,
        "client_name": req.client_name.unwrap_or_else(|| "MCP Client".to_string()),
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "code_challenge_method": "S256",
    });

    (StatusCode::CREATED, Json(response)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_verify_pkce() {
        // verifier: "test_verifier_123"
        let verifier = "test_verifier_123";
        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let hash = hasher.finalize();
        let challenge = URL_SAFE_NO_PAD.encode(hash);

        assert!(verify_pkce(verifier, &challenge));
        assert!(!verify_pkce("wrong_verifier", &challenge));
        assert!(!verify_pkce(verifier, "wrong_challenge"));
    }

    #[tokio::test]
    async fn test_auth_code_store() {
        let store = AuthCodeStore::new();
        let code = AuthCode {
            code: "test_code".to_string(),
            client_id: "test_client".to_string(),
            redirect_uri: "http://localhost".to_string(),
            code_challenge: "challenge".to_string(),
            role: Role::Admin,
            login: "alice".to_string(),
            expires_at: std::time::Instant::now()
                + std::time::Duration::from_secs(AUTH_CODE_TTL_SECS),
        };

        store.insert(code).await;

        let retrieved = store.get("test_code").await;
        assert!(retrieved.is_some());
        assert_eq!(retrieved.as_ref().unwrap().login, "alice");

        // Single use check
        let retrieved_again = store.get("test_code").await;
        assert!(retrieved_again.is_none());
    }

    #[tokio::test]
    async fn test_oauth_token_store() {
        let store = OAuthTokenStore::new();
        let token = OAuthAccessToken {
            token: "test_token".to_string(),
            role: Role::Admin,
            login: "alice".to_string(),
            expires_at: crate::serve::db::now_secs() + 3600,
        };

        store.insert(token).await;

        let token_info = store.get("test_token").await;
        assert!(token_info.is_some());
        assert_eq!(token_info.as_ref().unwrap().role, Role::Admin);
        assert_eq!(token_info.as_ref().unwrap().login, "alice");

        // Token persists
        let token_again = store.get("test_token").await;
        assert!(token_again.is_some());
    }

    #[tokio::test]
    async fn test_oauth_token_store_persistence_across_restarts() {
        let db = crate::serve::db::ChatDb::open(std::path::Path::new(":memory:")).unwrap();

        // 1. Create first store with DB, insert token & session
        let store1 = OAuthTokenStore::new_with_db(Some(db.clone()));
        let session_store1 = crate::serve::oauth::SessionStore::new_with_db(Some(db.clone()));

        let token = OAuthAccessToken {
            token: "restart_token_123".to_string(),
            role: Role::Admin,
            login: "bob".to_string(),
            expires_at: crate::serve::db::now_secs() + 2592000,
        };
        store1.insert(token).await;

        let session = crate::serve::oauth::Session {
            id: "restart_session_456".to_string(),
            login: "alice".to_string(),
            role: Role::User,
            avatar_url: "https://example.com/avatar".to_string(),
            expires_at: crate::serve::db::now_secs() + 2592000,
        };
        session_store1.insert(session).await;

        // 2. Simulate server restart: create new store from SAME DB connection
        let store2 = OAuthTokenStore::new_with_db(Some(db.clone()));
        let session_store2 = crate::serve::oauth::SessionStore::new_with_db(Some(db.clone()));

        // 3. Verify token and session were restored from DB
        let token_info = store2.get("restart_token_123").await;
        assert!(token_info.is_some());
        assert_eq!(token_info.as_ref().unwrap().role, Role::Admin);
        assert_eq!(token_info.as_ref().unwrap().login, "bob");

        let restored_session = session_store2.get("restart_session_456").await;
        assert!(restored_session.is_some());
        assert_eq!(restored_session.unwrap().login, "alice");
    }

    #[test]
    fn test_device_user_code_format_and_normalize() {
        let code = generate_user_code();
        assert_eq!(code.len(), 9);
        assert_eq!(code.as_bytes()[4], b'-');
        for (i, b) in code.bytes().enumerate() {
            if i != 4 {
                assert!(
                    DEVICE_USER_CODE_ALPHABET.contains(&b),
                    "unexpected char '{}' in user code '{}'",
                    b as char,
                    code
                );
            }
        }
        assert_eq!(normalize_user_code("abcd-efgh"), "ABCDEFGH");
        assert_eq!(normalize_user_code(" ab cd ef gh "), "ABCDEFGH");
    }

    #[tokio::test]
    async fn test_device_code_store_approve_and_single_use() {
        let store = AuthCodeStore::new();
        let entry = store
            .insert_device_code("rune-tui".to_string(), 600, 5)
            .await
            .unwrap();
        assert!(store
            .find_pending_device_by_user_code(&entry.user_code.to_lowercase())
            .await
            .is_some());

        // First poll -> Pending
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::Pending
        );
        // Immediate second poll -> SlowDown
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::SlowDown
        );

        // Approve using lowercase code without dash
        let compact = entry.user_code.replace('-', "").to_lowercase();
        let resolved = store
            .resolve_device_by_user_code(&compact, true, Role::User, "alice".to_string())
            .await
            .unwrap();
        assert_eq!(resolved.user_code, entry.user_code);

        // User code cannot be reused
        assert!(store
            .resolve_device_by_user_code(&entry.user_code, true, Role::Admin, "eve".to_string())
            .await
            .is_err());

        // Poll returns Approved once, then Invalid
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::Approved {
                role: Role::User,
                login: "alice".to_string()
            }
        );
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::Invalid
        );
    }

    #[tokio::test]
    async fn test_device_code_store_deny_and_rate_limit() {
        let store = AuthCodeStore::new();
        let entry = store
            .insert_device_code("rune-tui".to_string(), 600, 5)
            .await
            .unwrap();
        store
            .resolve_device_by_user_code(&entry.user_code, false, Role::User, "alice".to_string())
            .await
            .unwrap();
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::Denied
        );
        assert_eq!(
            store.poll_device_code(&entry.device_code).await,
            DevicePollResult::Invalid
        );

        // Exhaust invalid lookup attempts
        for _ in 0..DEVICE_MAX_LOOKUP_FAILURES {
            let _ = store
                .resolve_device_by_user_code("XXXX-YYYY", true, Role::User, "alice".to_string())
                .await;
        }
        let err = store
            .resolve_device_by_user_code("XXXX-YYYY", true, Role::User, "alice".to_string())
            .await
            .unwrap_err();
        assert!(err.contains("Too many invalid attempts"));
    }

    fn test_server_state() -> (ServerState, crate::serve::oauth::SessionStore) {
        let (admin_broadcast_tx, _) = tokio::sync::broadcast::channel(16);
        let sessions = crate::serve::oauth::SessionStore::new();
        let state = ServerState {
            config: Arc::new(std::sync::RwLock::new(crate::config::RuneConfig::default())),
            config_meta: Arc::new(crate::serve::ConfigMeta::default()),
            sessions: sessions.clone(),
            files: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            active_file: Arc::new(tokio::sync::RwLock::new(String::new())),
            models: Arc::new(tokio::sync::RwLock::new(vec![])),
            rooms: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            global_default_model: Arc::new(tokio::sync::RwLock::new(String::new())),
            admin_broadcast_tx,
            chat_db: crate::serve::db::ChatDb::open(std::path::Path::new(":memory:")).unwrap(),
            data_dir: std::path::PathBuf::from("/tmp/rune-test"),
            oauth_codes: AuthCodeStore::new(),
            oauth_tokens: OAuthTokenStore::new(),
            oauth_providers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            mcp_sessions: crate::mcp::mcp_session::McpSessionStore::new(),
            provider_registry: Arc::new(tokio::sync::RwLock::new(
                crate::provider::ProviderRegistry::new(),
            )),
            running_cron_jobs: Arc::new(tokio::sync::RwLock::new(std::collections::HashSet::new())),
            search_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
        };
        (state, sessions)
    }

    #[tokio::test]
    async fn test_device_flow_http_handlers_end_to_end() {
        use http_body_util::BodyExt;

        let (state, sessions) = test_server_state();
        let sid = "dev-flow-sid".to_string();
        sessions
            .insert(crate::serve::oauth::Session {
                id: sid.clone(),
                login: "alice".to_string(),
                role: Role::Admin,
                avatar_url: String::new(),
                expires_at: crate::serve::db::now_secs() + 3600,
            })
            .await;

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::HOST, "rune.example.com".parse().unwrap());
        req_headers.insert("x-forwarded-proto", "https".parse().unwrap());
        req_headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );

        // 1. Metadata advertises device_authorization_endpoint and grant type
        let meta_resp = oauth_metadata_handler(req_headers.clone())
            .await
            .into_response();
        assert_eq!(meta_resp.status(), StatusCode::OK);
        let meta_bytes = meta_resp.into_body().collect().await.unwrap().to_bytes();
        let meta_json: serde_json::Value = serde_json::from_slice(&meta_bytes).unwrap();
        assert_eq!(
            meta_json["device_authorization_endpoint"],
            "https://rune.example.com/oauth/device/code"
        );

        // 2. Request device code
        let dc_resp = oauth_device_code_handler(
            State(state.clone()),
            req_headers.clone(),
            Bytes::from_static(b"client_id=rune-tui"),
        )
        .await
        .into_response();
        assert_eq!(dc_resp.status(), StatusCode::OK);
        let dc_bytes = dc_resp.into_body().collect().await.unwrap().to_bytes();
        let dc_json: serde_json::Value = serde_json::from_slice(&dc_bytes).unwrap();
        let device_code = dc_json["device_code"].as_str().unwrap().to_string();
        let user_code = dc_json["user_code"].as_str().unwrap().to_string();
        assert_eq!(
            dc_json["verification_uri"],
            "https://rune.example.com/oauth/device"
        );
        assert!(dc_json["verification_uri_complete"]
            .as_str()
            .unwrap()
            .contains(&user_code));

        // 3. Unauthenticated GET /oauth/device redirects to login preserving ?next=
        let unauth_resp = oauth_device_page_handler(
            State(state.clone()),
            HeaderMap::new(),
            Query(DevicePageQuery {
                user_code: Some(user_code.clone()),
            }),
        )
        .await
        .into_response();
        assert_eq!(unauth_resp.status(), StatusCode::SEE_OTHER);
        let loc = unauth_resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(loc.starts_with("/?next=%2Foauth%2Fdevice"));

        // 4. Authenticated GET /oauth/device renders form with prefilled user_code
        let mut auth_headers = req_headers.clone();
        auth_headers.insert(header::COOKIE, format!("rune_sid={}", sid).parse().unwrap());
        let page_resp = oauth_device_page_handler(
            State(state.clone()),
            auth_headers.clone(),
            Query(DevicePageQuery {
                user_code: Some(user_code.clone()),
            }),
        )
        .await
        .into_response();
        assert_eq!(page_resp.status(), StatusCode::OK);
        let page_html = String::from_utf8(
            page_resp
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(page_html.contains(&user_code));
        assert!(page_html.contains("alice"));

        // 5. Cross-origin POST /oauth/device/approve is rejected
        let mut csrf_headers = auth_headers.clone();
        csrf_headers.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        let csrf_resp = oauth_device_approve_handler(
            State(state.clone()),
            csrf_headers,
            Form(DeviceApproveForm {
                user_code: user_code.clone(),
                action: "approve".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);

        // 6. Poll before approval -> authorization_pending
        let pending_resp = oauth_token_handler(
            State(state.clone()),
            Form(TokenRequest {
                grant_type: DEVICE_CODE_GRANT_TYPE.to_string(),
                code: None,
                device_code: Some(device_code.clone()),
                redirect_uri: None,
                client_id: None,
                code_verifier: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(pending_resp.status(), StatusCode::BAD_REQUEST);
        let pending_bytes = pending_resp.into_body().collect().await.unwrap().to_bytes();
        let pending_json: serde_json::Value = serde_json::from_slice(&pending_bytes).unwrap();
        assert_eq!(pending_json["error"], "authorization_pending");

        // 7. Same-origin authenticated approve succeeds
        auth_headers.insert(header::ORIGIN, "https://rune.example.com".parse().unwrap());
        let approve_resp = oauth_device_approve_handler(
            State(state.clone()),
            auth_headers,
            Form(DeviceApproveForm {
                user_code: user_code.clone(),
                action: "approve".to_string(),
            }),
        )
        .await
        .into_response();
        assert_eq!(approve_resp.status(), StatusCode::OK);

        // 8. Poll after approval -> Bearer token stored in oauth_tokens
        let tok_resp = oauth_token_handler(
            State(state.clone()),
            Form(TokenRequest {
                grant_type: DEVICE_CODE_GRANT_TYPE.to_string(),
                code: None,
                device_code: Some(device_code.clone()),
                redirect_uri: None,
                client_id: None,
                code_verifier: None,
            }),
        )
        .await
        .into_response();
        assert_eq!(tok_resp.status(), StatusCode::OK);
        let tok_bytes = tok_resp.into_body().collect().await.unwrap().to_bytes();
        let tok_json: serde_json::Value = serde_json::from_slice(&tok_bytes).unwrap();
        let token = tok_json["access_token"].as_str().unwrap();
        let stored = state.oauth_tokens.get(token).await.unwrap();
        assert_eq!(stored.login, "alice");
        assert_eq!(stored.role, Role::Admin);
    }
}
