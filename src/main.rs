use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use async_trait::async_trait;
use axum::{
    body::{Bytes, Empty},
    extract::{Extension, FromRequest, Path, Query, RawQuery, RequestParts},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method},
    response::IntoResponse,
    routing::{delete, get, post},
    AddExtensionLayer, Router,
};
use chrono::Local;
use hyper::{body::HttpBody, Body, Response, StatusCode};
use image::codecs::jpeg::JpegEncoder;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{timeout, Duration};
use tower::util::MapResponseLayer;
use uuid::Uuid;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_CSS: &str = include_str!("../web/app.css");
const APP_JS: &str = include_str!("../web/app.js");
const STATIC_CSP: &str = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'";
const DEFAULT_ADMIN_USERNAME: &str = "admin";
const AUTH_FILE_ENV: &str = "RUST_IMG_SERVER_AUTH_FILE";
const AUTH_FILE_DEFAULT: &str = "data/auth.json";
const MIN_PASSWORD_CHARS: usize = 8;
const MAX_PASSWORD_CHARS: usize = 128;
const SESSION_COOKIE_NAME: &str = "img_server_session";
const SESSION_MAX_AGE_SECS: u64 = 86_400;
const SESSION_TTL: Duration = Duration::from_secs(SESSION_MAX_AGE_SECS);
const LOGIN_FAILURE_LIMIT: usize = 10;
const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);
const COOKIE_SECURE_ENV: &str = "RUST_IMG_SERVER_COOKIE_SECURE";
const SESSION_BODY_LIMIT: usize = 16 * 1024;
const CSRF_HEADER: &str = "x-csrf-token";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct AuthRecord {
    username: String,
    password_hash: Option<String>,
    must_change_password: bool,
}

impl Default for AuthRecord {
    fn default() -> Self {
        Self {
            username: DEFAULT_ADMIN_USERNAME.to_string(),
            password_hash: None,
            must_change_password: true,
        }
    }
}

fn validate_new_password(new_password: &str, current_password: &str) -> Result<(), &'static str> {
    let length = new_password.chars().count();
    if !(MIN_PASSWORD_CHARS..=MAX_PASSWORD_CHARS).contains(&length) {
        return Err("password must be between 8 and 128 characters");
    }
    if new_password == current_password {
        return Err("new password must differ from current password");
    }
    Ok(())
}

fn hash_password(password: &str) -> Result<String, String> {
    let mut salt_bytes = [0u8; 16];
    getrandom::getrandom(&mut salt_bytes)
        .map_err(|error| format!("failed to generate password salt: {}", error))?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|error| format!("failed to encode password salt: {}", error))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| format!("failed to hash password: {}", error))
}

fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

async fn load_auth_record(path: &std::path::Path) -> Result<AuthRecord, String> {
    match fs::read_to_string(path).await {
        Ok(content) => {
            let record: AuthRecord = serde_json::from_str(&content).map_err(|error| {
                format!("failed to parse auth state {}: {}", path.display(), error)
            })?;
            if record.username.trim().is_empty() {
                return Err(format!(
                    "invalid auth state {}: username is empty",
                    path.display()
                ));
            }
            if !record.must_change_password && record.password_hash.is_none() {
                return Err(format!(
                    "invalid auth state {}: password hash missing",
                    path.display()
                ));
            }
            Ok(record)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AuthRecord::default()),
        Err(error) => Err(format!(
            "failed to read auth state {}: {}",
            path.display(),
            error
        )),
    }
}

async fn save_auth_record(path: &std::path::Path, record: &AuthRecord) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).await.map_err(|error| {
                format!(
                    "failed to create auth state directory {}: {}",
                    parent.display(),
                    error
                )
            })?;
        }
    }
    let content = serde_json::to_vec_pretty(record)
        .map_err(|error| format!("failed to serialize auth state: {}", error))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("auth.json");
    let temp_path = path.with_file_name(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));
    write_auth_temp_file(&temp_path, &content).await?;
    if let Err(error) = fs::rename(&temp_path, path).await {
        let _ = fs::remove_file(&temp_path).await;
        return Err(format!(
            "failed to replace auth state {}: {}",
            path.display(),
            error
        ));
    }
    Ok(())
}

async fn write_auth_temp_file(temp_path: &std::path::Path, content: &[u8]) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;

    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(temp_path).await.map_err(|error| {
        format!(
            "failed to create auth state temp file {}: {}",
            temp_path.display(),
            error
        )
    })?;
    let result = async {
        file.write_all(content).await.map_err(|error| {
            format!(
                "failed to write auth state temp file {}: {}",
                temp_path.display(),
                error
            )
        })?;
        file.flush().await.map_err(|error| {
            format!(
                "failed to flush auth state temp file {}: {}",
                temp_path.display(),
                error
            )
        })?;
        Ok::<(), String>(())
    }
    .await;
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(temp_path).await;
    }
    result
}

#[derive(Clone, Debug)]
struct SessionData {
    username: String,
    must_change_password: bool,
    csrf_token: String,
    expires_at: Instant,
}

#[derive(Clone, Debug)]
struct SessionAuth {
    id: String,
    username: String,
    must_change_password: bool,
    csrf_token: String,
}

struct LoginFailureTracker {
    limit: usize,
    window: Duration,
    failures: HashMap<String, Vec<Instant>>,
}

impl LoginFailureTracker {
    fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            failures: HashMap::new(),
        }
    }

    fn check(&mut self, username: &str, now: Instant) -> Option<u64> {
        let failures = self.failures.get_mut(username)?;
        match now.checked_sub(self.window) {
            Some(cutoff) => failures.retain(|time| *time > cutoff),
            None => failures.clear(),
        }
        if failures.is_empty() {
            self.failures.remove(username);
            return None;
        }
        if failures.len() < self.limit {
            return None;
        }
        let oldest = *failures.iter().min()?;
        let retry_after = oldest
            .checked_add(self.window)
            .and_then(|deadline| deadline.checked_duration_since(now))
            .map(|duration| duration.as_secs().max(1))
            .unwrap_or(1);
        Some(retry_after)
    }

    fn record_failure(&mut self, username: &str, now: Instant) {
        let _ = self.check(username, now);
        self.failures
            .entry(username.to_string())
            .or_default()
            .push(now);
    }

    fn clear(&mut self, username: &str) {
        self.failures.remove(username);
    }
}

#[derive(Clone)]
struct AuthState {
    path: Arc<std::path::PathBuf>,
    record: Arc<tokio::sync::Mutex<AuthRecord>>,
    sessions: Arc<tokio::sync::Mutex<HashMap<String, SessionData>>>,
    login_failures: Arc<tokio::sync::Mutex<LoginFailureTracker>>,
    cookie_secure: bool,
}

impl AuthState {
    fn new(path: std::path::PathBuf, record: AuthRecord, cookie_secure: bool) -> Self {
        Self {
            path: Arc::new(path),
            record: Arc::new(tokio::sync::Mutex::new(record)),
            sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            login_failures: Arc::new(tokio::sync::Mutex::new(LoginFailureTracker::new(
                LOGIN_FAILURE_LIMIT,
                LOGIN_FAILURE_WINDOW,
            ))),
            cookie_secure,
        }
    }

    async fn load(path: std::path::PathBuf, cookie_secure: bool) -> Result<Self, String> {
        let record = load_auth_record(&path).await?;
        Ok(Self::new(path, record, cookie_secure))
    }

    async fn record_snapshot(&self) -> AuthRecord {
        self.record.lock().await.clone()
    }

    async fn update_password_hash(&self, new_password: String) -> Result<AuthRecord, String> {
        let password_hash = tokio::task::spawn_blocking(move || hash_password(&new_password))
            .await
            .map_err(|error| format!("password hashing task failed: {}", error))??;
        let mut record = self.record.lock().await;
        let mut updated = record.clone();
        updated.password_hash = Some(password_hash);
        updated.must_change_password = false;
        save_auth_record(&self.path, &updated).await?;
        *record = updated.clone();
        Ok(updated)
    }

    async fn create_session(
        &self,
        username: &str,
        must_change_password: bool,
    ) -> Result<(String, SessionData), String> {
        let id = random_hex(32)?;
        let csrf_token = random_hex(32)?;
        let session = SessionData {
            username: username.to_string(),
            must_change_password,
            csrf_token,
            expires_at: Instant::now() + SESSION_TTL,
        };
        let mut sessions = self.sessions.lock().await;
        let now = Instant::now();
        sessions.retain(|_, stored| stored.expires_at > now);
        sessions.insert(id.clone(), session.clone());
        Ok((id, session))
    }

    async fn session(&self, id: &str) -> Option<SessionData> {
        let mut sessions = self.sessions.lock().await;
        let now = Instant::now();
        if let Some(session) = sessions.get(id) {
            if session.expires_at > now {
                return Some(session.clone());
            }
        }
        sessions.remove(id);
        None
    }

    async fn remove_session(&self, id: &str) {
        self.sessions.lock().await.remove(id);
    }

    async fn remove_sessions_for(&self, username: &str) {
        self.sessions
            .lock()
            .await
            .retain(|_, session| session.username != username);
    }
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer)
        .map_err(|error| format!("failed to generate random token: {}", error))?;
    let mut output = String::with_capacity(bytes * 2);
    for byte in buffer {
        output.push_str(&format!("{:02x}", byte));
    }
    Ok(output)
}

fn session_id_from_cookie(headers: &HeaderMap) -> Option<String> {
    let header = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in header.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("img_server_session=") {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn csrf_matches(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()))
        .unwrap_or(false)
}

fn session_cookie_header(id: &str, secure: bool) -> String {
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        SESSION_COOKIE_NAME,
        id,
        SESSION_MAX_AGE_SECS,
        if secure { "; Secure" } else { "" }
    )
}

fn clear_session_cookie_header(secure: bool) -> String {
    format!(
        "{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
        SESSION_COOKIE_NAME,
        if secure { "; Secure" } else { "" }
    )
}

fn is_safe_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn json_response<T: Serialize>(
    status: StatusCode,
    value: &T,
    cookie: Option<String>,
) -> Response<Body> {
    let body = match serde_json::to_vec(value) {
        Ok(body) => body,
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, None),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(cookie) = cookie {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(header::SET_COOKIE, value);
        }
    }
    response
}

fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error_response(status: StatusCode, error: Option<&str>) -> Response<Body> {
    match error {
        Some(error) => json_response(status, &serde_json::json!({ "error": error }), None),
        None => empty_response(status),
    }
}

fn unauthorized_response() -> Response<Body> {
    let mut response = empty_response(StatusCode::UNAUTHORIZED);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn forbidden_response() -> Response<Body> {
    empty_response(StatusCode::FORBIDDEN)
}

fn too_many_requests_response(retry_after: u64) -> Response<Body> {
    let mut response = empty_response(StatusCode::TOO_MANY_REQUESTS);
    if let Ok(value) = HeaderValue::from_str(&retry_after.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

#[async_trait]
impl<B> FromRequest<B> for SessionAuth
where
    B: Send,
{
    type Rejection = Response<Body>;

    async fn from_request(req: &mut RequestParts<B>) -> Result<Self, Self::Rejection> {
        let auth = req
            .extensions()
            .and_then(|extensions| extensions.get::<AuthState>())
            .cloned()
            .ok_or_else(unauthorized_response)?;
        let method = req.method().clone();
        let headers = req.headers().cloned().ok_or_else(unauthorized_response)?;
        let id = session_id_from_cookie(&headers).ok_or_else(unauthorized_response)?;
        let session = auth.session(&id).await.ok_or_else(unauthorized_response)?;
        if !is_safe_method(&method) && !csrf_matches(&headers, &session.csrf_token) {
            return Err(forbidden_response());
        }
        Ok(Self {
            id,
            username: session.username,
            must_change_password: session.must_change_password,
            csrf_token: session.csrf_token,
        })
    }
}

enum ApiAuth {
    Token,
    Session,
}

#[async_trait]
impl<B> FromRequest<B> for ApiAuth
where
    B: Send,
{
    type Rejection = Response<Body>;

    async fn from_request(req: &mut RequestParts<B>) -> Result<Self, Self::Rejection> {
        let has_authorization = req
            .headers()
            .and_then(|headers| headers.get(header::AUTHORIZATION))
            .is_some();
        if has_authorization {
            UploadAuth::from_request(req)
                .await
                .map_err(|_| unauthorized_response())?;
            return Ok(ApiAuth::Token);
        }

        let auth = req
            .extensions()
            .and_then(|extensions| extensions.get::<AuthState>())
            .cloned()
            .ok_or_else(unauthorized_response)?;
        let method = req.method().clone();
        let headers = req.headers().cloned().ok_or_else(unauthorized_response)?;
        let id = session_id_from_cookie(&headers).ok_or_else(unauthorized_response)?;
        let session = auth.session(&id).await.ok_or_else(unauthorized_response)?;
        if session.must_change_password {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                Some("password_change_required"),
            ));
        }
        if !is_safe_method(&method) && !csrf_matches(&headers, &session.csrf_token) {
            return Err(forbidden_response());
        }
        let _ = (
            id,
            session.username,
            session.must_change_password,
            session.csrf_token,
        );
        Ok(ApiAuth::Session)
    }
}

struct SessionJson<T>(T);

#[async_trait]
impl<T> FromRequest<Body> for SessionJson<T>
where
    T: DeserializeOwned,
{
    type Rejection = StatusCode;

    async fn from_request(req: &mut RequestParts<Body>) -> Result<Self, Self::Rejection> {
        if let Some(length) = req
            .headers()
            .and_then(|headers| headers.get(header::CONTENT_LENGTH))
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            if length > SESSION_BODY_LIMIT as u64 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
        }
        let body = req.take_body().ok_or(StatusCode::BAD_REQUEST)?;
        let data = read_limited(body, SESSION_BODY_LIMIT).await?;
        let value = serde_json::from_slice::<T>(&data).map_err(|_| StatusCode::BAD_REQUEST)?;
        Ok(Self(value))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginReq {
    username: String,
    password: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePasswordReq {
    current_password: String,
    new_password: String,
}

#[derive(Debug, Serialize)]
struct SessionInfo {
    username: String,
    must_change_password: bool,
    csrf_token: String,
}

async fn session_info(session: SessionAuth) -> Response<Body> {
    json_response(
        StatusCode::OK,
        &SessionInfo {
            username: session.username,
            must_change_password: session.must_change_password,
            csrf_token: session.csrf_token,
        },
        None,
    )
}

async fn session_login(
    Extension(auth): Extension<AuthState>,
    SessionJson(req): SessionJson<LoginReq>,
) -> Response<Body> {
    let record = auth.record_snapshot().await;
    let now = Instant::now();
    let limited = {
        let mut tracker = auth.login_failures.lock().await;
        tracker.check(&record.username, now)
    };
    if let Some(retry_after) = limited {
        return too_many_requests_response(retry_after);
    }

    let authenticated = if req.username == record.username {
        match record.password_hash.clone() {
            Some(hash) => {
                let password = req.password.clone();
                tokio::task::spawn_blocking(move || verify_password(&password, &hash))
                    .await
                    .unwrap_or(false)
            }
            None => record.must_change_password && req.password.is_empty(),
        }
    } else {
        false
    };

    if !authenticated {
        auth.login_failures
            .lock()
            .await
            .record_failure(&record.username, Instant::now());
        return unauthorized_response();
    }
    auth.login_failures.lock().await.clear(&record.username);

    match auth
        .create_session(&record.username, record.must_change_password)
        .await
    {
        Ok((id, session)) => json_response(
            StatusCode::OK,
            &SessionInfo {
                username: session.username,
                must_change_password: session.must_change_password,
                csrf_token: session.csrf_token,
            },
            Some(session_cookie_header(&id, auth.cookie_secure)),
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, None),
    }
}

async fn session_change_password(
    Extension(auth): Extension<AuthState>,
    session: SessionAuth,
    SessionJson(req): SessionJson<ChangePasswordReq>,
) -> Response<Body> {
    let record = auth.record_snapshot().await;
    if session.username != record.username {
        return unauthorized_response();
    }
    let current_ok = match record.password_hash.clone() {
        Some(hash) => {
            let current = req.current_password.clone();
            tokio::task::spawn_blocking(move || verify_password(&current, &hash))
                .await
                .unwrap_or(false)
        }
        None => record.must_change_password && req.current_password.is_empty(),
    };
    if !current_ok {
        return error_response(StatusCode::BAD_REQUEST, Some("current_password_incorrect"));
    }
    if validate_new_password(&req.new_password, &req.current_password).is_err() {
        return error_response(StatusCode::BAD_REQUEST, Some("invalid_new_password"));
    }
    let updated = match auth.update_password_hash(req.new_password).await {
        Ok(updated) => updated,
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, None),
    };
    auth.remove_sessions_for(&updated.username).await;
    match auth
        .create_session(&updated.username, updated.must_change_password)
        .await
    {
        Ok((id, new_session)) => json_response(
            StatusCode::OK,
            &SessionInfo {
                username: new_session.username,
                must_change_password: new_session.must_change_password,
                csrf_token: new_session.csrf_token,
            },
            Some(session_cookie_header(&id, auth.cookie_secure)),
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, None),
    }
}

async fn session_logout(
    Extension(auth): Extension<AuthState>,
    session: SessionAuth,
) -> Response<Body> {
    auth.remove_session(&session.id).await;
    let mut response = empty_response(StatusCode::NO_CONTENT);
    if let Ok(value) = HeaderValue::from_str(&clear_session_cookie_header(auth.cookie_secure)) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn static_response(content_type: &'static str, body: &'static str) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(STATIC_CSP),
    );
    response
}

async fn index_html() -> Response<Body> {
    static_response("text/html; charset=utf-8", INDEX_HTML)
}

async fn app_css() -> Response<Body> {
    static_response("text/css; charset=utf-8", APP_CSS)
}

async fn app_js() -> Response<Body> {
    static_response("application/javascript; charset=utf-8", APP_JS)
}

#[derive(Clone)]
struct TokenConfig(Arc<String>);

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn validate_token(raw: Option<String>) -> Result<TokenConfig, &'static str> {
    match raw {
        Some(token) => {
            let token = token.trim();
            if token.is_empty() {
                return Err("UPLOAD_TOKEN environment variable is not set or empty");
            }
            if !token
                .bytes()
                .all(|byte| byte.is_ascii() && !byte.is_ascii_control())
            {
                return Err("UPLOAD_TOKEN must contain only printable ASCII characters");
            }
            Ok(TokenConfig(Arc::new(token.to_string())))
        }
        None => Err("UPLOAD_TOKEN environment variable is not set or empty"),
    }
}

fn load_token_from(
    env_token: Option<String>,
    file_path: Option<String>,
) -> Result<TokenConfig, String> {
    if let Some(path) = file_path {
        let path = path.trim();
        if !path.is_empty() {
            let contents = std::fs::read_to_string(path)
                .map_err(|error| format!("failed to read UPLOAD_TOKEN_FILE {}: {}", path, error))?;
            return validate_token(Some(contents)).map_err(str::to_string);
        }
    }
    validate_token(env_token).map_err(str::to_string)
}

fn load_token() -> Result<TokenConfig, String> {
    load_token_from(
        std::env::var("UPLOAD_TOKEN").ok(),
        std::env::var("UPLOAD_TOKEN_FILE").ok(),
    )
}

struct Unauthorized;

impl IntoResponse for Unauthorized {
    type Body = Empty<Bytes>;
    type BodyError = Infallible;

    fn into_response(self) -> Response<Self::Body> {
        let mut headers = HeaderMap::new();
        headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        (StatusCode::UNAUTHORIZED, headers, ()).into_response()
    }
}

fn parse_bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    Some(token.trim_start_matches(' '))
}

struct UploadAuth;

#[async_trait]
impl<B> FromRequest<B> for UploadAuth
where
    B: Send,
{
    type Rejection = Unauthorized;

    async fn from_request(req: &mut RequestParts<B>) -> Result<Self, Self::Rejection> {
        let expected = req
            .extensions()
            .and_then(|ext| ext.get::<TokenConfig>())
            .ok_or(Unauthorized)?
            .0
            .clone();

        let provided = req
            .headers()
            .and_then(|headers| headers.get(header::AUTHORIZATION))
            .and_then(|value| value.to_str().ok())
            .and_then(parse_bearer_token)
            .ok_or(Unauthorized)?;

        if constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            Ok(UploadAuth)
        } else {
            Err(Unauthorized)
        }
    }
}

fn content_type_for(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

fn not_found() -> Response<Body> {
    let mut response = Response::new(Body::from("Not Found"));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn strip_wildcard_prefix(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path)
}

fn sanitize_upload_path(path: &str) -> Option<std::path::PathBuf> {
    // 保持原有语义：任何包含 ".."、NUL 或绝对路径的输入都拒绝。
    if path.contains("..") || path.contains('\0') || path.is_empty() || path.starts_with('/') {
        return None;
    }

    // 按路径组件再检查一次，避免 Windows 根路径/盘符覆盖 uploads 前缀。
    let relative_path = std::path::Path::new(path);
    if relative_path.components().any(|component| {
        matches!(
            component,
            std::path::Component::CurDir
                | std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return None;
    }
    Some(relative_path.to_path_buf())
}

async fn resolve_existing_upload_file(
    root: &std::path::Path,
    relative: &std::path::Path,
) -> Result<PathBuf, StatusCode> {
    let components: Vec<_> = relative.components().collect();
    if components.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(part) = component else {
            return Err(StatusCode::NOT_FOUND);
        };
        current.push(part);
        let metadata = match fs::symlink_metadata(&current).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StatusCode::NOT_FOUND);
            }
            Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let file_type = metadata.file_type();
        if index + 1 < components.len() {
            if !file_type.is_dir() || file_type.is_symlink() {
                return Err(StatusCode::NOT_FOUND);
            }
        } else if !file_type.is_file() || file_type.is_symlink() {
            return Err(StatusCode::NOT_FOUND);
        }
    }
    Ok(current)
}

fn accepts_webp(headers: &HeaderMap) -> bool {
    for value in headers.get_all(header::ACCEPT).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for item in text.split(',') {
            let mut parts = item.split(';');
            let media = parts.next().unwrap_or_default().trim();
            if !media.eq_ignore_ascii_case("image/webp") {
                continue;
            }
            let mut quality = 1.0_f32;
            for parameter in parts {
                let Some((key, value)) = parameter.trim().split_once('=') else {
                    continue;
                };
                if key.trim().eq_ignore_ascii_case("q") {
                    if let Ok(parsed) = value.trim().parse::<f32>() {
                        quality = parsed;
                    }
                }
            }
            if quality > 0.0 {
                return true;
            }
        }
    }
    false
}

async fn stream_original_file(full_path: &std::path::Path, content_type: &str) -> Response<Body> {
    let metadata = match fs::metadata(full_path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return not_found(),
    };
    let mut file = match fs::File::open(full_path).await {
        Ok(file) => file,
        Err(_) => return not_found(),
    };
    let (mut sender, body) = Body::channel();
    tokio::spawn(async move {
        let mut buffer = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        loop {
            match file.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => {
                    if sender
                        .send_data(Bytes::copy_from_slice(&buffer[..read]))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => {
                    sender.abort();
                    break;
                }
            }
        }
    });

    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(metadata.len()));
    let content_type_value = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type_value);
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    response
}

async fn serve_image(
    Extension(store): Extension<MediaStore>,
    Path(path): Path<String>,
) -> Response<Body> {
    let relative_path = match sanitize_upload_path(strip_wildcard_prefix(&path)) {
        Some(path) => path,
        None => return not_found(),
    };
    let full_path = store.uploads_root.join(&relative_path);
    let content_type = content_type_for(relative_path.to_str().unwrap_or_default());
    stream_original_file(&full_path, content_type).await
}

fn record_mime(record: &MediaRecord) -> String {
    if record.mime.is_empty() {
        mime_for_format(&record.format).to_string()
    } else {
        record.mime.clone()
    }
}

fn split_public_image_path(raw: &str) -> Option<(&str, Option<&str>)> {
    let raw = strip_wildcard_prefix(raw);
    match raw.split_once('.') {
        None => Some((raw, None)),
        Some((id, ext)) => {
            if id.is_empty() || ext.is_empty() || ext.contains('.') {
                None
            } else {
                Some((id, Some(ext)))
            }
        }
    }
}

async fn resolve_record_relative_path(
    store: &MediaStore,
    record: &MediaRecord,
) -> Result<PathBuf, StatusCode> {
    let relative_path = sanitize_upload_path(&record.path).ok_or(StatusCode::NOT_FOUND)?;
    resolve_existing_upload_file(&store.uploads_root, &relative_path).await?;
    Ok(relative_path)
}

fn redirect_location_for_record(
    record: &MediaRecord,
    mime: &str,
    headers: &HeaderMap,
) -> Option<String> {
    let extension = match mime {
        "image/png" => {
            if accepts_webp(headers) {
                "webp"
            } else {
                "png"
            }
        }
        "image/jpeg" => {
            if accepts_webp(headers) {
                "webp"
            } else {
                "jpg"
            }
        }
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    Some(format!("/i/{}.{}", record.id, extension))
}

fn webp_bytes_response(bytes: Vec<u8>) -> Response<Body> {
    let len = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    response
}

async fn serve_suffixed_image(
    store: &MediaStore,
    relative_path: &std::path::Path,
    mime: &str,
    extension: &str,
) -> Response<Body> {
    let full_path = store.uploads_root.join(relative_path);
    match extension {
        "webp" => {
            if matches!(mime, "image/png" | "image/jpeg") {
                if let Ok(webp_path) = store.cached_webp(relative_path.to_path_buf()).await {
                    if let Ok(bytes) = fs::read(&webp_path).await {
                        return webp_bytes_response(bytes);
                    }
                }
            } else if mime != "image/webp" {
                return empty_response(StatusCode::NOT_ACCEPTABLE);
            }
            stream_original_file(&full_path, mime).await
        }
        "png" if mime == "image/png" => stream_original_file(&full_path, "image/png").await,
        "jpg" | "jpeg" if mime == "image/jpeg" => {
            stream_original_file(&full_path, "image/jpeg").await
        }
        "gif" if mime == "image/gif" => stream_original_file(&full_path, "image/gif").await,
        _ => not_found(),
    }
}

async fn serve_public_image(
    Extension(store): Extension<MediaStore>,
    Path(raw_path): Path<String>,
    headers: HeaderMap,
) -> Response<Body> {
    let Some((id, suffix)) = split_public_image_path(&raw_path) else {
        return not_found();
    };
    let record = match store.lookup_by_id(id) {
        Ok(Some(record)) => record,
        Ok(None) => return not_found(),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let relative_path = match resolve_record_relative_path(&store, &record).await {
        Ok(path) => path,
        Err(status) => return empty_response(status),
    };
    let mime = record_mime(&record);
    match suffix {
        None => {
            let Some(location) = redirect_location_for_record(&record, &mime, &headers) else {
                return not_found();
            };
            let Ok(location_value) = HeaderValue::from_str(&location) else {
                return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let mut response = empty_response(StatusCode::FOUND);
            response
                .headers_mut()
                .insert(header::LOCATION, location_value);
            response
        }
        Some(extension) => serve_suffixed_image(&store, &relative_path, &mime, extension).await,
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct UploadResp {
    uri: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct UploadReq {
    base64_img: String,
}

/// 单次请求的 JSON body 上限（含 base64 编码开销）。
const MAX_UPLOAD_BODY_BYTES: usize = 10 * 1024 * 1024;
/// 解码后的图片大小上限。
const MAX_IMAGE_BYTES: usize = 7 * 1024 * 1024;
/// 同时处理的上传请求数上限，约等于内存峰值的除数。
const MAX_CONCURRENT_UPLOADS: usize = 8;
/// 拿不到上传许可时的最长排队时间，超时返回 429。
const UPLOAD_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
/// 读取上传 body 的最长时间，避免慢速连接长期占用上传许可。
const MAX_UPLOAD_READ_TIME: Duration = Duration::from_secs(30);
/// 流式返回文件时每次读取的块大小。
const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct UploadLimiter {
    semaphore: Arc<Semaphore>,
    queue_timeout: Duration,
}

impl UploadLimiter {
    fn new(permits: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            queue_timeout: UPLOAD_QUEUE_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(permits: usize, queue_timeout: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            queue_timeout,
        }
    }
}

enum UploadRejection {
    Busy,
    Misconfigured,
}

impl IntoResponse for UploadRejection {
    type Body = Empty<Bytes>;
    type BodyError = Infallible;

    fn into_response(self) -> Response<Self::Body> {
        match self {
            Self::Busy => {
                let mut headers = HeaderMap::new();
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                (StatusCode::TOO_MANY_REQUESTS, headers, ()).into_response()
            }
            Self::Misconfigured => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
}

/// 上传并发许可：在读取 body 之前获取，避免大请求无限制地同时进内存。
struct UploadPermit(#[allow(dead_code)] OwnedSemaphorePermit);

#[async_trait]
impl FromRequest<Body> for UploadPermit {
    type Rejection = UploadRejection;

    async fn from_request(req: &mut RequestParts<Body>) -> Result<Self, Self::Rejection> {
        let limiter = req
            .extensions()
            .and_then(|ext| ext.get::<UploadLimiter>())
            .cloned()
            .ok_or(UploadRejection::Misconfigured)?;

        match timeout(
            limiter.queue_timeout,
            limiter.semaphore.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(Self(permit)),
            Ok(Err(_)) => Err(UploadRejection::Misconfigured),
            Err(_) => Err(UploadRejection::Busy),
        }
    }
}

/// 带上限的请求体：先看 `Content-Length`，再按实际读取量兜底，超限返回 413。
struct UploadBody(Vec<u8>);

#[async_trait]
impl FromRequest<Body> for UploadBody {
    type Rejection = StatusCode;

    async fn from_request(req: &mut RequestParts<Body>) -> Result<Self, Self::Rejection> {
        if let Some(length) = req
            .headers()
            .and_then(|headers| headers.get(header::CONTENT_LENGTH))
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            if length > MAX_UPLOAD_BODY_BYTES as u64 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
        }

        let body = req.take_body().ok_or(StatusCode::BAD_REQUEST)?;
        Ok(Self(read_limited(body, MAX_UPLOAD_BODY_BYTES).await?))
    }
}

async fn read_limited(body: Body, max: usize) -> Result<Vec<u8>, StatusCode> {
    read_limited_with_timeout(body, max, MAX_UPLOAD_READ_TIME).await
}

async fn read_limited_with_timeout(
    body: Body,
    max: usize,
    limit: Duration,
) -> Result<Vec<u8>, StatusCode> {
    match timeout(limit, read_limited_inner(body, max)).await {
        Ok(result) => result,
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

async fn read_limited_inner(mut body: Body, max: usize) -> Result<Vec<u8>, StatusCode> {
    let mut data = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if data.len() + chunk.len() > max {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn decode_image(payload: &str, max: usize) -> Result<Vec<u8>, StatusCode> {
    let data = base64::decode(payload).map_err(|_| StatusCode::BAD_REQUEST)?;
    if data.len() > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(data)
}

fn mime_from_content_type(headers: &HeaderMap) -> Option<&'static str> {
    let raw = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let mime = raw.split(';').next()?.trim().to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

fn inspect_image_bytes(
    body: &[u8],
    declared_mime: &str,
) -> Result<(&'static str, &'static str, u32, u32), StatusCode> {
    if body.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let format = image::guess_format(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (extension, actual_mime) = match format {
        image::ImageFormat::Png => ("png", "image/png"),
        image::ImageFormat::Jpeg => ("jpg", "image/jpeg"),
        image::ImageFormat::Gif => ("gif", "image/gif"),
        image::ImageFormat::WebP => ("webp", "image/webp"),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if actual_mime != declared_mime {
        return Err(StatusCode::BAD_REQUEST);
    }
    let image = image::load_from_memory(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if image.width() == 0 || image.height() == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((extension, actual_mime, image.width(), image.height()))
}

async fn upload_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    _permit: UploadPermit,
    headers: HeaderMap,
    UploadBody(body): UploadBody,
) -> Response<Body> {
    let declared_mime = match mime_from_content_type(&headers) {
        Some(mime) => mime,
        None => return empty_response(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    };
    if body.len() > MAX_IMAGE_BYTES {
        return empty_response(StatusCode::PAYLOAD_TOO_LARGE);
    }
    match upload_v2_inner(store, &body, declared_mime).await {
        Ok(item) => json_response(StatusCode::CREATED, &item, None),
        Err(status) => empty_response(status),
    }
}

async fn upload_v2_inner(
    store: MediaStore,
    body: &[u8],
    declared_mime: &'static str,
) -> Result<ImageV2Item, StatusCode> {
    let (extension, mime, width, height) = inspect_image_bytes(body, declared_mime)?;
    let now = Local::now()
        .format("%Y-%m-%d")
        .to_string()
        .replace('-', "/");
    let id = Uuid::new_v4().to_simple().to_string();
    let file_name = format!("{}.{}", id, extension);
    let relative = format!("{}/{}", now, file_name);
    let base_path = store.uploads_root.join(&now);
    fs::create_dir_all(&base_path).await.map_err(|error| {
        eprintln!(
            "failed to create upload directory {}: {}",
            base_path.display(),
            error
        );
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let file_path = base_path.join(&file_name);
    fs::write(&file_path, body).await.map_err(|error| {
        eprintln!("failed to write {}: {}", file_path.display(), error);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let metadata = match fs::metadata(&file_path).await {
        Ok(metadata) => metadata,
        Err(error) => {
            eprintln!("failed to stat {}: {}", file_path.display(), error);
            let _ = fs::remove_file(&file_path).await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let size = metadata.len();
    let modified = modified_seconds(&metadata);
    let store_for_insert = store.clone();
    let id_for_insert = id.clone();
    let relative_for_insert = relative.clone();
    let result = tokio::task::spawn_blocking(move || {
        store_for_insert.insert_media_record(
            &id_for_insert,
            &relative_for_insert,
            mime,
            extension,
            size,
            modified,
            width,
            height,
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Err(error) = result {
        eprintln!("failed to index uploaded image: {}", error);
        let _ = fs::remove_file(&file_path).await;
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(ImageV2Item::from_record(MediaRecord {
        id,
        path: relative,
        format: extension.to_string(),
        mime: mime.to_string(),
        size,
        modified,
        width,
        height,
    }))
}

async fn upload(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    _permit: UploadPermit,
    UploadBody(body): UploadBody,
) -> Response<Body> {
    match upload_inner(store, body).await {
        Ok(uri) => json_response(StatusCode::OK, &UploadResp { uri }, None),
        Err(status) => empty_response(status),
    }
}

async fn upload_inner(store: MediaStore, body: Vec<u8>) -> Result<String, StatusCode> {
    let payload: UploadReq = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    // 解析出 JSON 后不再需要原始 body，尽早释放以降低并发上传的内存峰值。
    drop(body);

    let base64_img = payload.base64_img;
    let suffix = get_img_type(&base64_img).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (_, encoded) = base64_img.split_once(',').ok_or(StatusCode::BAD_REQUEST)?;
    let image = decode_image(encoded, MAX_IMAGE_BYTES)?;

    // 统一使用 "/"，Linux/Windows/macOS 的路径解析都接受；URI 也直接复用。
    let now = Local::now()
        .format("%Y-%m-%d")
        .to_string()
        .replace('-', "/");
    let base_path = store.uploads_root.join(&now);
    fs::create_dir_all(&base_path).await.map_err(|error| {
        eprintln!(
            "failed to create upload directory {}: {}",
            base_path.display(),
            error
        );
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let file_name = format!("{}.{}", Uuid::new_v4(), suffix);
    let file_path = base_path.join(&file_name);
    fs::write(&file_path, image).await.map_err(|error| {
        eprintln!("failed to write {}: {}", file_path.display(), error);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let relative = format!("{}/{}", now, file_name);
    let store_for_index = store.clone();
    let relative_for_index = relative.clone();
    tokio::task::spawn_blocking(move || store_for_index.index_relative(&relative_for_index))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|error| {
            eprintln!("failed to index uploaded image: {}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(format!("/uploads/{}", relative))
}

fn get_img_type(base64_img: &str) -> Result<String, String> {
    let img_type = base64_img
        .split(';')
        .next()
        .and_then(|value| value.split(':').nth(1))
        .ok_or_else(|| "invalid data URL".to_string())?;
    let suffix = img_type
        .split('/')
        .nth(1)
        .ok_or_else(|| "invalid data URL".to_string())?;
    if ["png", "webp", "jpg", "jpeg", "gif"].contains(&suffix) {
        Ok(suffix.to_string())
    } else {
        Err(format!("Unsupported image type: {}", suffix))
    }
}

fn is_supported_image_path(path: &std::path::Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "png" | "webp" | "jpg" | "jpeg" | "gif"
    )
}

const DEFAULT_PAGE_SIZE: u32 = 24;
const MAX_PAGE_SIZE: u32 = 100;
const THUMBNAIL_MAX_SIDE: u32 = 480;
const THUMBNAIL_JPEG_QUALITY: u8 = 75;
const WEBP_QUALITY: f32 = 80.0;
const TRANSFORM_CONCURRENCY: usize = 2;

fn mime_for_format(format: &str) -> &'static str {
    match format.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

fn legacy_id_for_path(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    match Uuid::parse_str(stem) {
        Ok(uuid) => uuid.to_simple().to_string(),
        Err(_) => Uuid::new_v4().to_simple().to_string(),
    }
}

fn is_valid_media_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn modified_seconds(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn file_dimensions(path: &std::path::Path) -> (u32, u32) {
    image::image_dimensions(path).unwrap_or((0, 0))
}

#[derive(Debug, Serialize)]
struct ImageItem {
    id: String,
    path: String,
    uri: String,
    url: String,
    thumbnail_uri: String,
    size: u64,
    modified: u64,
}

impl ImageItem {
    fn new(id: String, path: String, size: u64, modified: u64) -> Self {
        let url = format!("/i/{}", id);
        Self {
            uri: format!("/uploads/{}", path),
            thumbnail_uri: format!("/api/thumbnail?path={}", encode_query_value(&path)),
            path,
            url,
            id,
            size,
            modified,
        }
    }
}

#[derive(Debug, Clone)]
struct MediaRecord {
    id: String,
    path: String,
    format: String,
    mime: String,
    size: u64,
    modified: u64,
    width: u32,
    height: u32,
}

#[derive(Debug, Serialize)]
struct ImageV2Item {
    id: String,
    url: String,
    thumbnail_url: String,
    path: String,
    legacy_uri: String,
    content_type: String,
    size: u64,
    width: u32,
    height: u32,
    created_at: u64,
}

impl ImageV2Item {
    fn from_record(record: MediaRecord) -> Self {
        let content_type = if record.mime.is_empty() {
            mime_for_format(&record.format).to_string()
        } else {
            record.mime
        };
        Self {
            url: format!("/i/{}", record.id),
            thumbnail_url: format!("/api/v2/images/{}/thumbnail", record.id),
            legacy_uri: format!("/uploads/{}", record.path),
            content_type,
            size: record.size,
            width: record.width,
            height: record.height,
            created_at: record.modified,
            path: record.path,
            id: record.id,
        }
    }
}

#[derive(Debug, Serialize)]
struct ImageListV2Resp {
    items: Vec<ImageV2Item>,
    total: u64,
    page: u32,
    page_size: u32,
    total_pages: u32,
}

fn encode_query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

#[derive(Debug, Serialize)]
struct ImageListResp {
    items: Vec<ImageItem>,
    total: u64,
    page: u32,
    page_size: u32,
    total_pages: u32,
}

#[derive(Debug, Default, Deserialize)]
struct ImageListQuery {
    page: Option<u32>,
    page_size: Option<u32>,
    q: Option<String>,
}

type StoredMediaRow = (i64, i64, String, Option<String>, Option<String>, i64, i64);

#[derive(Clone)]
struct MediaStore {
    uploads_root: Arc<PathBuf>,
    db: Arc<std::sync::Mutex<Connection>>,
    thumb_dir: Arc<PathBuf>,
    webp_dir: Arc<PathBuf>,
    transform_semaphore: Arc<Semaphore>,
}

fn configure_media_connection(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|error| format!("failed to set sqlite busy timeout: {}", error))?;
    let _: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(|error| format!("failed to enable sqlite WAL: {}", error))?;
    conn.execute_batch(
        "PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS images (
             path TEXT PRIMARY KEY,
             size INTEGER NOT NULL,
             modified INTEGER NOT NULL,
             format TEXT NOT NULL,
             id TEXT,
             mime TEXT,
             width INTEGER NOT NULL DEFAULT 0,
             height INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_images_order
             ON images(modified DESC, path ASC);",
    )
    .map_err(|error| format!("failed to initialize sqlite schema: {}", error))?;
    migrate_media_columns(conn)?;
    Ok(())
}

fn migrate_media_columns(conn: &Connection) -> Result<(), String> {
    let mut columns = HashSet::new();
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(images)")
            .map_err(|error| format!("failed to inspect images schema: {}", error))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| format!("failed to read images schema: {}", error))?;
        for row in rows {
            columns.insert(row.map_err(|error| format!("failed to read schema row: {}", error))?);
        }
    }
    let migrations = [
        ("id", "ALTER TABLE images ADD COLUMN id TEXT"),
        ("mime", "ALTER TABLE images ADD COLUMN mime TEXT"),
        (
            "width",
            "ALTER TABLE images ADD COLUMN width INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "height",
            "ALTER TABLE images ADD COLUMN height INTEGER NOT NULL DEFAULT 0",
        ),
    ];
    for (column, sql) in migrations {
        if !columns.contains(column) {
            conn.execute(sql, [])
                .map_err(|error| format!("failed to add images.{} column: {}", column, error))?;
        }
    }
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_images_id ON images(id)",
        [],
    )
    .map_err(|error| format!("failed to create images id index: {}", error))?;
    Ok(())
}

fn scan_upload_files(root: &std::path::Path) -> Result<Vec<(String, i64, i64, String)>, String> {
    let mut result = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("failed to read {}: {}", dir.display(), error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("failed to read dir entry: {}", error))?;
            let file_type = entry
                .file_type()
                .map_err(|error| format!("failed to read file type: {}", error))?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() || !is_supported_image_path(&path) {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|error| format!("failed to strip upload root: {}", error))?;
            let mut parts = Vec::new();
            let mut valid = true;
            for component in relative.components() {
                match component {
                    std::path::Component::Normal(part) => match part.to_str() {
                        Some(part) => parts.push(part.to_string()),
                        None => {
                            valid = false;
                            break;
                        }
                    },
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || parts.is_empty() {
                continue;
            }
            let relative_path = parts.join("/");
            if sanitize_upload_path(&relative_path).is_none() {
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| format!("failed to read metadata: {}", error))?;
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0);
            let format = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            result.push((relative_path, metadata.len() as i64, modified, format));
        }
    }
    Ok(result)
}

impl MediaStore {
    fn open(
        uploads_root: PathBuf,
        db_path: PathBuf,
        thumb_dir: PathBuf,
        webp_dir: PathBuf,
    ) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "failed to create media db directory {}: {}",
                        parent.display(),
                        error
                    )
                })?;
            }
        }
        std::fs::create_dir_all(&thumb_dir).map_err(|error| {
            format!(
                "failed to create thumbnail directory {}: {}",
                thumb_dir.display(),
                error
            )
        })?;
        std::fs::create_dir_all(&webp_dir).map_err(|error| {
            format!(
                "failed to create webp directory {}: {}",
                webp_dir.display(),
                error
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&db_path)
                .map_err(|error| {
                    format!(
                        "failed to create media db file {}: {}",
                        db_path.display(),
                        error
                    )
                })?;
        }
        let conn = Connection::open(&db_path)
            .map_err(|error| format!("failed to open media db {}: {}", db_path.display(), error))?;
        configure_media_connection(&conn)?;
        let store = Self {
            uploads_root: Arc::new(uploads_root),
            db: Arc::new(std::sync::Mutex::new(conn)),
            thumb_dir: Arc::new(thumb_dir),
            webp_dir: Arc::new(webp_dir),
            transform_semaphore: Arc::new(Semaphore::new(TRANSFORM_CONCURRENCY)),
        };
        if store.uploads_root.exists() {
            store.reconcile()?;
        }
        Ok(store)
    }

    #[cfg(test)]
    fn in_memory(
        uploads_root: PathBuf,
        thumb_dir: PathBuf,
        webp_dir: PathBuf,
    ) -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|error| format!("failed to open in-memory media db: {}", error))?;
        configure_media_connection(&conn)?;
        Ok(Self {
            uploads_root: Arc::new(uploads_root),
            db: Arc::new(std::sync::Mutex::new(conn)),
            thumb_dir: Arc::new(thumb_dir),
            webp_dir: Arc::new(webp_dir),
            transform_semaphore: Arc::new(Semaphore::new(TRANSFORM_CONCURRENCY)),
        })
    }

    fn reconcile(&self) -> Result<(), String> {
        let live = scan_upload_files(&self.uploads_root)?;
        let live_by_path: HashMap<String, (i64, i64, String)> = live
            .into_iter()
            .map(|(path, size, modified, format)| (path, (size, modified, format)))
            .collect();
        let mut conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|error| format!("failed to start sqlite transaction: {}", error))?;
        let mut existing: HashMap<String, StoredMediaRow> = HashMap::new();
        {
            let mut stmt = tx
                .prepare("SELECT path, size, modified, format, id, mime, width, height FROM images")
                .map_err(|error| format!("failed to query images: {}", error))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, i64>(7)?,
                        ),
                    ))
                })
                .map_err(|error| format!("failed to read images: {}", error))?;
            for row in rows {
                let (path, value) =
                    row.map_err(|error| format!("failed to read row: {}", error))?;
                existing.insert(path, value);
            }
        }
        for path in existing.keys() {
            if !live_by_path.contains_key(path) {
                tx.execute("DELETE FROM images WHERE path = ?1", params![path])
                    .map_err(|error| format!("failed to delete stale image {}: {}", path, error))?;
            }
        }
        let mut used_ids: HashSet<String> = existing
            .iter()
            .filter(|(path, _)| live_by_path.contains_key(*path))
            .filter_map(|(_, value)| value.3.clone())
            .filter(|id| !id.is_empty())
            .collect();
        for (path, (size, modified, format)) in &live_by_path {
            let old = existing.get(path);
            let old_id = old
                .and_then(|value| value.3.clone())
                .filter(|id| !id.is_empty());
            let id = match old_id {
                Some(id) => id,
                None => {
                    let mut candidate = legacy_id_for_path(path);
                    if used_ids.contains(&candidate) {
                        candidate = Uuid::new_v4().to_simple().to_string();
                    }
                    candidate
                }
            };
            let mime = match old {
                Some(value)
                    if value.2 == *format
                        && value.4.as_deref().map(|m| !m.is_empty()).unwrap_or(false) =>
                {
                    value.4.clone().unwrap_or_default()
                }
                _ => mime_for_format(format).to_string(),
            };
            let dimensions_changed = old
                .map(|value| {
                    value.0 != *size
                        || value.1 != *modified
                        || value.2 != *format
                        || value.5 <= 0
                        || value.6 <= 0
                })
                .unwrap_or(true);
            let (width, height) = if dimensions_changed {
                file_dimensions(&self.uploads_root.join(path))
            } else if let Some(value) = old {
                (value.5.max(0) as u32, value.6.max(0) as u32)
            } else {
                (0, 0)
            };
            let changed = old
                .map(|value| {
                    value.0 != *size
                        || value.1 != *modified
                        || value.2 != *format
                        || value.3.as_deref() != Some(id.as_str())
                        || value.4.as_deref() != Some(mime.as_str())
                        || value.5 != width as i64
                        || value.6 != height as i64
                })
                .unwrap_or(true);
            if changed {
                tx.execute(
                    "INSERT INTO images(path, size, modified, format, id, mime, width, height)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(path) DO UPDATE SET
                         size = excluded.size,
                         modified = excluded.modified,
                         format = excluded.format,
                         id = excluded.id,
                         mime = excluded.mime,
                         width = excluded.width,
                         height = excluded.height",
                    params![path, size, modified, format, id, mime, width, height],
                )
                .map_err(|error| format!("failed to upsert image {}: {}", path, error))?;
            }
            used_ids.insert(id);
        }
        tx.commit()
            .map_err(|error| format!("failed to commit reconcile: {}", error))?;
        Ok(())
    }

    fn index_relative(&self, relative: &str) -> Result<(), String> {
        let relative_path = sanitize_upload_path(relative)
            .ok_or_else(|| format!("invalid upload path: {}", relative))?;
        let full_path = self.uploads_root.join(&relative_path);
        let metadata = std::fs::metadata(&full_path).map_err(|error| {
            format!(
                "failed to stat uploaded file {}: {}",
                full_path.display(),
                error
            )
        })?;
        if !metadata.is_file() {
            return Err(format!("uploaded path is not a file: {}", relative));
        }
        let modified = modified_seconds(&metadata) as i64;
        let format = relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mime = mime_for_format(&format);
        let (width, height) = file_dimensions(&full_path);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT COALESCE(id, '') FROM images WHERE path = ?1",
                params![relative],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("failed to read existing image id: {}", error))?;
        let id = existing_id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| legacy_id_for_path(relative));
        conn.execute(
            "INSERT INTO images(path, size, modified, format, id, mime, width, height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
                 size = excluded.size,
                 modified = excluded.modified,
                 format = excluded.format,
                 id = excluded.id,
                 mime = excluded.mime,
                 width = excluded.width,
                 height = excluded.height",
            params![
                relative,
                metadata.len() as i64,
                modified,
                format,
                id,
                mime,
                width,
                height
            ],
        )
        .map_err(|error| format!("failed to index uploaded image {}: {}", relative, error))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_media_record(
        &self,
        id: &str,
        relative: &str,
        mime: &str,
        format: &str,
        size: u64,
        modified: u64,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO images(path, size, modified, format, id, mime, width, height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                relative,
                size as i64,
                modified as i64,
                format,
                id,
                mime,
                width,
                height
            ],
        )
        .map_err(|error| format!("failed to insert media record {}: {}", id, error))?;
        Ok(())
    }

    fn lookup_by_id(&self, id: &str) -> Result<Option<MediaRecord>, String> {
        if !is_valid_media_id(id) {
            return Ok(None);
        }
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let record = conn
            .query_row(
                "SELECT id, path, format, COALESCE(mime, ''), size, modified,
                        COALESCE(width, 0), COALESCE(height, 0)
                 FROM images WHERE id = ?1",
                params![id],
                |row| {
                    Ok(MediaRecord {
                        id: row.get(0)?,
                        path: row.get(1)?,
                        format: row.get(2)?,
                        mime: row.get(3)?,
                        size: row.get::<_, i64>(4)?.max(0) as u64,
                        modified: row.get::<_, i64>(5)?.max(0) as u64,
                        width: row.get::<_, i64>(6)?.max(0) as u32,
                        height: row.get::<_, i64>(7)?.max(0) as u32,
                    })
                },
            )
            .optional()
            .map_err(|error| format!("failed to lookup media id {}: {}", id, error))?;
        Ok(record.map(|mut record| {
            if record.mime.is_empty() {
                record.mime = mime_for_format(&record.format).to_string();
            }
            record
        }))
    }

    fn remove_relative(&self, relative: &str) {
        if let Some(relative_path) = sanitize_upload_path(relative) {
            if let Ok(conn) = self.db.lock() {
                let _ = conn.execute("DELETE FROM images WHERE path = ?1", params![relative]);
            }
            let _ = std::fs::remove_file(cache_file_path(&self.thumb_dir, &relative_path, "jpg"));
            let _ = std::fs::remove_file(cache_file_path(&self.webp_dir, &relative_path, "webp"));
        }
    }

    fn query_images(&self, query: &ImageListQuery) -> Result<ImageListResp, String> {
        let trimmed_q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let legacy = query.page.is_none() && query.page_size.is_none() && trimmed_q.is_none();
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query
            .page_size
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;

        let map_item = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ImageItem> {
            let id = row.get::<_, Option<String>>(3)?.unwrap_or_default();
            let id = if id.is_empty() {
                // 旧库兼容兜底；正常启动迁移后不应出现空 ID。
                Uuid::new_v4().to_simple().to_string()
            } else {
                id
            };
            Ok(ImageItem::new(
                id,
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
                row.get::<_, i64>(2)?.max(0) as u64,
            ))
        };

        if legacy {
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images ORDER BY modified DESC, path ASC",
                )
                .map_err(|error| format!("failed to prepare image query: {}", error))?;
            let rows = stmt
                .query_map([], map_item)
                .map_err(|error| format!("failed to query images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            let total = items.len() as u64;
            return Ok(ImageListResp {
                total,
                items,
                page: 1,
                page_size: total.min(u32::MAX as u64) as u32,
                total_pages: if total == 0 { 0 } else { 1 },
            });
        }

        let (total, items) = if let Some(q) = trimmed_q {
            let pattern = format!("%{}%", escape_like(q));
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM images WHERE path LIKE ?1 ESCAPE '\\'",
                    params![pattern],
                    |row| row.get(0),
                )
                .map_err(|error| format!("failed to count images: {}", error))?;
            let offset = (page as i64 - 1) * page_size as i64;
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images
                     WHERE path LIKE ?1 ESCAPE '\\'
                     ORDER BY modified DESC, path ASC LIMIT ?2 OFFSET ?3",
                )
                .map_err(|error| format!("failed to prepare searched query: {}", error))?;
            let rows = stmt
                .query_map(params![pattern, page_size as i64, offset], map_item)
                .map_err(|error| format!("failed to query searched images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        } else {
            let total: i64 = conn
                .query_row("SELECT COUNT(*) FROM images", [], |row| row.get(0))
                .map_err(|error| format!("failed to count images: {}", error))?;
            let offset = (page as i64 - 1) * page_size as i64;
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images
                     ORDER BY modified DESC, path ASC LIMIT ?1 OFFSET ?2",
                )
                .map_err(|error| format!("failed to prepare paged query: {}", error))?;
            let rows = stmt
                .query_map(params![page_size as i64, offset], map_item)
                .map_err(|error| format!("failed to query paged images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        };
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(page_size as u64) as u32
        };
        Ok(ImageListResp {
            items,
            total,
            page,
            page_size,
            total_pages,
        })
    }

    fn query_images_v2(&self, query: &ImageListQuery) -> Result<ImageListV2Resp, String> {
        let trimmed_q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query
            .page_size
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<MediaRecord> {
            let id = row.get::<_, Option<String>>(0)?.unwrap_or_default();
            let path = row.get::<_, String>(1)?;
            let id = if id.is_empty() {
                legacy_id_for_path(&path)
            } else {
                id
            };
            Ok(MediaRecord {
                id,
                path,
                format: row.get(2)?,
                mime: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                size: row.get::<_, i64>(4)?.max(0) as u64,
                modified: row.get::<_, i64>(5)?.max(0) as u64,
                width: row.get::<_, i64>(6)?.max(0) as u32,
                height: row.get::<_, i64>(7)?.max(0) as u32,
            })
        };
        let offset = (page as i64 - 1) * page_size as i64;
        let (total, rows) = if let Some(q) = trimmed_q {
            let pattern = format!("%{}%", escape_like(q));
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM images
                     WHERE path LIKE ?1 ESCAPE '\\' OR COALESCE(id, '') LIKE ?1 ESCAPE '\\'",
                    params![pattern],
                    |row| row.get(0),
                )
                .map_err(|error| format!("failed to count images: {}", error))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, path, format, mime, size, modified, width, height FROM images
                     WHERE path LIKE ?1 ESCAPE '\\' OR COALESCE(id, '') LIKE ?1 ESCAPE '\\'
                     ORDER BY modified DESC, path ASC LIMIT ?2 OFFSET ?3",
                )
                .map_err(|error| format!("failed to prepare searched query: {}", error))?;
            let rows = stmt
                .query_map(params![pattern, page_size as i64, offset], map_row)
                .map_err(|error| format!("failed to query searched images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        } else {
            let total: i64 = conn
                .query_row("SELECT COUNT(*) FROM images", [], |row| row.get(0))
                .map_err(|error| format!("failed to count images: {}", error))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, path, format, mime, size, modified, width, height FROM images
                     ORDER BY modified DESC, path ASC LIMIT ?1 OFFSET ?2",
                )
                .map_err(|error| format!("failed to prepare paged query: {}", error))?;
            let rows = stmt
                .query_map(params![page_size as i64, offset], map_row)
                .map_err(|error| format!("failed to query paged images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        };
        let items = rows.into_iter().map(ImageV2Item::from_record).collect();
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(page_size as u64) as u32
        };
        Ok(ImageListV2Resp {
            items,
            total,
            page,
            page_size,
            total_pages,
        })
    }

    async fn cached_derived(
        &self,
        cache_dir: Arc<PathBuf>,
        relative: PathBuf,
        suffix: &'static str,
        generator: fn(&std::path::Path, &std::path::Path) -> Result<(), String>,
    ) -> Result<PathBuf, StatusCode> {
        let cache_path = cache_file_path(&cache_dir, &relative, suffix);
        let source_path = self.uploads_root.join(&relative);
        let cache_check = cache_path.clone();
        let source_check = source_path.clone();
        let fresh =
            tokio::task::spawn_blocking(move || cache_is_fresh(&cache_check, &source_check))
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if fresh {
            return Ok(cache_path);
        }
        let _permit = self
            .transform_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let cache_path_clone = cache_path.clone();
        let source_clone = source_path.clone();
        let result = tokio::task::spawn_blocking(move || {
            if cache_is_fresh(&cache_path_clone, &source_clone) {
                return Ok(());
            }
            generator(&source_clone, &cache_path_clone)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        result.map_err(|error| {
            eprintln!("image transform failed: {}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        Ok(cache_path)
    }

    async fn cached_thumbnail(&self, relative: PathBuf) -> Result<PathBuf, StatusCode> {
        self.cached_derived(
            self.thumb_dir.clone(),
            relative,
            "jpg",
            generate_thumbnail_file,
        )
        .await
    }

    async fn cached_webp(&self, relative: PathBuf) -> Result<PathBuf, StatusCode> {
        self.cached_derived(self.webp_dir.clone(), relative, "webp", generate_webp_file)
            .await
    }
}

fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(character);
            }
            _ => escaped.push(character),
        }
    }
    escaped
}

fn cache_file_path(
    base_dir: &std::path::Path,
    relative: &std::path::Path,
    suffix: &str,
) -> PathBuf {
    let mut name = relative.to_string_lossy().replace('\\', "/");
    name.push('.');
    name.push_str(suffix);
    base_dir.join(name)
}

fn cache_is_fresh(cache: &std::path::Path, source: &std::path::Path) -> bool {
    let Ok(cache_meta) = std::fs::metadata(cache) else {
        return false;
    };
    if cache_meta.len() == 0 {
        return false;
    }
    let Ok(source_meta) = std::fs::metadata(source) else {
        return false;
    };
    match (source_meta.modified(), cache_meta.modified()) {
        (Ok(source_time), Ok(cache_time)) => cache_time >= source_time,
        _ => false,
    }
}

fn write_cache_file(dest: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed to create cache directory {}: {}",
                parent.display(),
                error
            )
        })?;
    }
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache");
    let temp_path = dest.with_file_name(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));
    if let Err(error) = std::fs::write(&temp_path, bytes) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "failed to write cache temp file {}: {}",
            temp_path.display(),
            error
        ));
    }
    if let Err(error) = std::fs::rename(&temp_path, dest) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "failed to replace cache file {}: {}",
            dest.display(),
            error
        ));
    }
    Ok(())
}

fn flatten_to_rgb(image: &image::DynamicImage) -> image::RgbImage {
    if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
        for (x, y, pixel) in rgba.enumerate_pixels() {
            let alpha = pixel[3] as u32;
            let inverse = 255 - alpha;
            let blend =
                |channel: u8| -> u8 { ((channel as u32 * alpha + 255 * inverse) / 255) as u8 };
            rgb.put_pixel(
                x,
                y,
                image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
            );
        }
        rgb
    } else {
        image.to_rgb8()
    }
}

fn generate_thumbnail_file(source: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(source)
        .map_err(|error| format!("failed to read source {}: {}", source.display(), error))?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| format!("failed to decode source {}: {}", source.display(), error))?;
    let thumbnail = if image.width() > THUMBNAIL_MAX_SIDE || image.height() > THUMBNAIL_MAX_SIDE {
        image.thumbnail(THUMBNAIL_MAX_SIDE, THUMBNAIL_MAX_SIDE)
    } else {
        image
    };
    let rgb = flatten_to_rgb(&thumbnail);
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut output, THUMBNAIL_JPEG_QUALITY);
    encoder
        .encode_image(&rgb)
        .map_err(|error| format!("failed to encode thumbnail: {}", error))?;
    write_cache_file(dest, &output)
}

fn generate_webp_file(source: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(source)
        .map_err(|error| format!("failed to read source {}: {}", source.display(), error))?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| format!("failed to decode source {}: {}", source.display(), error))?;
    let output = if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
        encoder
            .encode_simple(false, WEBP_QUALITY)
            .map_err(|error| format!("failed to encode webp: {:?}", error))?
    } else {
        let rgb = image.to_rgb8();
        let encoder = webp::Encoder::from_rgb(rgb.as_raw(), rgb.width(), rgb.height());
        encoder
            .encode_simple(false, WEBP_QUALITY)
            .map_err(|error| format!("failed to encode webp: {:?}", error))?
    };
    let data: &[u8] = &output;
    if data.is_empty() {
        return Err("webp encoder produced empty output".to_string());
    }
    write_cache_file(dest, data)
}

#[derive(Debug, Deserialize)]
struct ThumbnailQuery {
    path: String,
}

async fn thumbnail_image_impl(store: &MediaStore, raw_path: &str) -> Response<Body> {
    let relative_path = match sanitize_upload_path(raw_path) {
        Some(path) => path,
        None => return not_found(),
    };
    if !is_supported_image_path(&relative_path) {
        return not_found();
    }
    if let Err(status) = resolve_existing_upload_file(&store.uploads_root, &relative_path).await {
        return empty_response(status);
    }
    match store.cached_thumbnail(relative_path).await {
        Ok(cache_path) => match fs::read(&cache_path).await {
            Ok(bytes) => {
                let mut response = Response::new(Body::from(bytes));
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
                response.headers_mut().insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                );
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                response
            }
            Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
        },
        Err(status) => empty_response(status),
    }
}

async fn thumbnail_image(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Query(query): Query<ThumbnailQuery>,
) -> Response<Body> {
    thumbnail_image_impl(&store, &query.path).await
}

async fn legacy_thumbnail_redirect(RawQuery(query): RawQuery) -> Response<Body> {
    let location = match query {
        Some(query) if !query.is_empty() => format!("/api/thumbnail?{}", query),
        _ => "/api/thumbnail".to_string(),
    };
    let mut response = empty_response(StatusCode::TEMPORARY_REDIRECT);
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

fn force_api_no_store(
    mut response: Response<axum::body::BoxBody>,
) -> Response<axum::body::BoxBody> {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

fn api_router() -> Router {
    Router::new()
        .route("/images", get(list_images))
        .route("/images/*path", delete(delete_image))
        .route("/upload", post(upload))
        .route("/thumbnail", get(thumbnail_image))
        .route("/v2/images", get(list_images_v2).post(upload_v2))
        .route("/v2/images/:id", delete(delete_image_v2))
        .route("/v2/images/:id/thumbnail", get(thumbnail_image_v2))
        .route(
            "/session",
            get(session_info).post(session_login).delete(session_logout),
        )
        .route("/session/password", post(session_change_password))
        .layer(MapResponseLayer::new(force_api_no_store))
}

#[cfg(test)]
async fn list_images_in(root: &std::path::Path) -> Result<Vec<ImageItem>, StatusCode> {
    let mut stack = vec![root.to_path_buf()];
    let mut items = Vec::new();

    while let Some(dir) = stack.pop() {
        let mut entries = match fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            let file_type = entry
                .file_type()
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() || !is_supported_image_path(&path) {
                continue;
            }

            let metadata = entry
                .metadata()
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let relative = path
                .strip_prefix(root)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let mut parts = Vec::new();
            let mut valid = true;
            for component in relative.components() {
                match component {
                    std::path::Component::Normal(part) => match part.to_str() {
                        Some(part) => parts.push(part.to_string()),
                        None => {
                            valid = false;
                            break;
                        }
                    },
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || parts.is_empty() {
                continue;
            }
            let relative_path = parts.join("/");
            if sanitize_upload_path(&relative_path).is_none() {
                continue;
            }
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            items.push(ImageItem::new(
                legacy_id_for_path(&relative_path),
                relative_path,
                metadata.len(),
                modified,
            ));
        }
    }

    items.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(items)
}

async fn list_images(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Query(query): Query<ImageListQuery>,
) -> Response<Body> {
    match store.query_images(&query) {
        Ok(response) => json_response(StatusCode::OK, &response, None),
        Err(error) => {
            eprintln!("failed to list images: {}", error);
            empty_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn delete_image_in(root: &std::path::Path, path: &str) -> Result<(), StatusCode> {
    let relative = sanitize_upload_path(path).ok_or(StatusCode::NOT_FOUND)?;
    if !is_supported_image_path(&relative) {
        return Err(StatusCode::NOT_FOUND);
    }
    let full_path = resolve_existing_upload_file(root, &relative).await?;
    match fs::remove_file(&full_path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
    let mut parent = full_path.parent();
    while let Some(dir) = parent {
        if dir == root {
            break;
        }
        if fs::remove_dir(dir).await.is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

async fn delete_image(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Path(path): Path<String>,
) -> Response<Body> {
    let relative_input = strip_wildcard_prefix(&path).to_string();
    if let Err(status) = delete_image_in(&store.uploads_root, &relative_input).await {
        return empty_response(status);
    }
    if let Some(relative) = sanitize_upload_path(&relative_input) {
        let store_for_cleanup = store.clone();
        let relative_string = relative.to_string_lossy().into_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store_for_cleanup.remove_relative(&relative_string);
        })
        .await;
    }
    empty_response(StatusCode::NO_CONTENT)
}

async fn list_images_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Query(query): Query<ImageListQuery>,
) -> Response<Body> {
    match store.query_images_v2(&query) {
        Ok(response) => json_response(StatusCode::OK, &response, None),
        Err(error) => {
            eprintln!("failed to list v2 images: {}", error);
            empty_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn delete_image_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Path(id): Path<String>,
) -> Response<Body> {
    let record = match store.lookup_by_id(&id) {
        Ok(Some(record)) => record,
        Ok(None) => return empty_response(StatusCode::NOT_FOUND),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    if let Err(status) = delete_image_in(&store.uploads_root, &record.path).await {
        return empty_response(status);
    }
    let store_for_cleanup = store.clone();
    let path_for_cleanup = record.path.clone();
    let _ =
        tokio::task::spawn_blocking(move || store_for_cleanup.remove_relative(&path_for_cleanup))
            .await;
    empty_response(StatusCode::NO_CONTENT)
}

async fn thumbnail_image_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Path(id): Path<String>,
) -> Response<Body> {
    let record = match store.lookup_by_id(&id) {
        Ok(Some(record)) => record,
        Ok(None) => return empty_response(StatusCode::NOT_FOUND),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    thumbnail_image_impl(&store, &record.path).await
}

fn health_response(value: serde_json::Value) -> Response<Body> {
    let mut response = json_response(StatusCode::OK, &value, None);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn healthz() -> Response<Body> {
    health_response(serde_json::json!({ "status": "ok" }))
}

async fn readyz() -> Response<Body> {
    health_response(serde_json::json!({ "status": "ready" }))
}

#[tokio::main]
async fn main() {
    env_logger::init();

    let token = match load_token() {
        Ok(token) => token,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };
    let auth_path = std::env::var(AUTH_FILE_ENV)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(AUTH_FILE_DEFAULT));
    let cookie_secure = std::env::var(COOKIE_SECURE_ENV)
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let auth_state = match AuthState::load(auth_path, cookie_secure).await {
        Ok(state) => state,
        Err(error) => {
            eprintln!("{}", error);
            std::process::exit(1);
        }
    };
    let db_path = std::env::var("RUST_IMG_SERVER_DB_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/images.db"));
    let thumb_dir = std::env::var("RUST_IMG_SERVER_THUMB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/thumbnails"));
    let webp_dir = std::env::var("RUST_IMG_SERVER_WEBP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/webp"));
    let media_store = match MediaStore::open(PathBuf::from("uploads"), db_path, thumb_dir, webp_dir)
    {
        Ok(store) => store,
        Err(error) => {
            eprintln!("{}", error);
            std::process::exit(1);
        }
    };

    let app = Router::new()
        .route("/", get(index_html))
        .route("/assets/app.css", get(app_css))
        .route("/assets/app.js", get(app_js))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/upload", post(upload))
        .route("/thumbnail", get(legacy_thumbnail_redirect))
        .route("/uploads/*path", get(serve_image))
        .route("/i/*id", get(serve_public_image))
        .nest("/api", api_router())
        .layer(AddExtensionLayer::new(token))
        .layer(AddExtensionLayer::new(auth_state))
        .layer(AddExtensionLayer::new(media_store))
        .layer(AddExtensionLayer::new(UploadLimiter::new(
            MAX_CONCURRENT_UPLOADS,
        )));

    let addr = SocketAddr::from(([0, 0, 0, 0], 3000));
    println!("Listening on http://{}", addr);
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn encode_query_value_escapes_reserved_bytes() {
        assert_eq!(
            encode_query_value("a b+c/图.png"),
            "a%20b%2Bc%2F%E5%9B%BE.png"
        );
    }

    #[test]
    fn constant_time_eq_matches_equal() {
        assert!(constant_time_eq(b"secret", b"secret"));
    }

    #[test]
    fn constant_time_eq_rejects_different_same_len() {
        assert!(!constant_time_eq(b"secret", b"secreT"));
    }

    #[test]
    fn constant_time_eq_rejects_different_len() {
        assert!(!constant_time_eq(b"secret", b"secre"));
    }

    #[test]
    fn constant_time_eq_matches_empty() {
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn validate_token_accepts_non_empty() {
        let config = validate_token(Some("abc123".to_string())).unwrap();
        assert_eq!(*config.0, "abc123".to_string());
    }

    #[test]
    fn validate_token_trims_surrounding_whitespace() {
        let config = validate_token(Some("  secret  ".to_string())).unwrap();
        assert_eq!(*config.0, "secret".to_string());
    }

    #[test]
    fn validate_token_rejects_none() {
        assert!(validate_token(None).is_err());
    }

    #[test]
    fn validate_token_rejects_empty() {
        assert!(validate_token(Some(String::new())).is_err());
    }

    #[test]
    fn validate_token_rejects_whitespace_only() {
        assert!(validate_token(Some("   ".to_string())).is_err());
    }

    #[test]
    fn validate_token_rejects_non_ascii() {
        assert!(validate_token(Some("密码".to_string())).is_err());
    }

    #[test]
    fn validate_token_rejects_control_characters() {
        assert!(validate_token(Some("sec\nret".to_string())).is_err());
        assert!(validate_token(Some("sec\tret".to_string())).is_err());
    }

    fn request_with_auth(value: Option<&str>) -> RequestParts<Body> {
        let mut builder = Request::builder().method("POST").uri("/upload");
        if let Some(v) = value {
            builder = builder.header(header::AUTHORIZATION, v);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(TokenConfig(Arc::new("secret".to_string())));
        RequestParts::new(req)
    }

    #[tokio::test]
    async fn extractor_accepts_valid_token() {
        let mut parts = request_with_auth(Some("Bearer secret"));
        assert!(UploadAuth::from_request(&mut parts).await.is_ok());
    }

    #[tokio::test]
    async fn extractor_rejects_missing_header() {
        let mut parts = request_with_auth(None);
        assert!(UploadAuth::from_request(&mut parts).await.is_err());
    }

    #[tokio::test]
    async fn extractor_rejects_wrong_token() {
        let mut parts = request_with_auth(Some("Bearer wrong"));
        assert!(UploadAuth::from_request(&mut parts).await.is_err());
    }

    #[tokio::test]
    async fn extractor_rejects_non_bearer_scheme() {
        let mut parts = request_with_auth(Some("Basic secret"));
        assert!(UploadAuth::from_request(&mut parts).await.is_err());
    }

    #[tokio::test]
    async fn extractor_rejects_bare_token_without_scheme() {
        let mut parts = request_with_auth(Some("secret"));
        assert!(UploadAuth::from_request(&mut parts).await.is_err());
    }

    #[tokio::test]
    async fn extractor_rejects_empty_token() {
        let mut parts = request_with_auth(Some("Bearer "));
        assert!(UploadAuth::from_request(&mut parts).await.is_err());
    }

    #[tokio::test]
    async fn extractor_accepts_lowercase_bearer_scheme() {
        let mut parts = request_with_auth(Some("bearer secret"));
        assert!(UploadAuth::from_request(&mut parts).await.is_ok());
    }

    #[tokio::test]
    async fn extractor_accepts_multiple_spaces_after_scheme() {
        let mut parts = request_with_auth(Some("Bearer   secret"));
        assert!(UploadAuth::from_request(&mut parts).await.is_ok());
    }

    fn app_with_token(token: &str) -> Router {
        app_with_token_and_limiter(token, UploadLimiter::new(MAX_CONCURRENT_UPLOADS))
    }

    fn app_with_token_and_limiter(token: &str, limiter: UploadLimiter) -> Router {
        app_with_token_and_limiter_and_auth(
            token,
            limiter,
            AuthState::new(
                std::env::temp_dir().join(format!("img-server-auth-{}.json", Uuid::new_v4())),
                AuthRecord::default(),
                false,
            ),
        )
    }

    fn test_media_store() -> MediaStore {
        let base = std::env::temp_dir().join(format!("img-server-media-{}", Uuid::new_v4()));
        MediaStore::in_memory(
            PathBuf::from("uploads"),
            base.join("thumbnails"),
            base.join("webp"),
        )
        .expect("in-memory media store")
    }

    fn app_with_token_and_limiter_and_auth(
        token: &str,
        limiter: UploadLimiter,
        auth_state: AuthState,
    ) -> Router {
        app_with_token_limiter_auth_media(token, limiter, auth_state, test_media_store())
    }

    fn app_with_token_limiter_auth_media(
        token: &str,
        limiter: UploadLimiter,
        auth_state: AuthState,
        media_store: MediaStore,
    ) -> Router {
        Router::new()
            .route("/", get(index_html))
            .route("/assets/app.css", get(app_css))
            .route("/assets/app.js", get(app_js))
            .route("/healthz", get(healthz))
            .route("/readyz", get(readyz))
            .route("/upload", post(upload))
            .route("/thumbnail", get(legacy_thumbnail_redirect))
            .route("/uploads/*path", get(serve_image))
            .route("/i/*id", get(serve_public_image))
            .nest("/api", api_router())
            .layer(AddExtensionLayer::new(TokenConfig(Arc::new(
                token.to_string(),
            ))))
            .layer(AddExtensionLayer::new(limiter))
            .layer(AddExtensionLayer::new(auth_state))
            .layer(AddExtensionLayer::new(media_store))
    }

    #[test]
    fn load_token_prefers_file_over_env() {
        let path = std::env::temp_dir().join(format!("img-server-token-{}.txt", Uuid::new_v4()));
        std::fs::write(&path, "file-secret\n").unwrap();
        let config = load_token_from(
            Some("env-secret".to_string()),
            Some(path.to_string_lossy().into_owned()),
        )
        .unwrap();
        assert_eq!(*config.0, "file-secret");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_token_falls_back_to_env_when_file_path_blank() {
        let config =
            load_token_from(Some("env-secret".to_string()), Some("   ".to_string())).unwrap();
        assert_eq!(*config.0, "env-secret");
    }

    #[test]
    fn load_token_rejects_missing_file() {
        let missing =
            std::env::temp_dir().join(format!("img-server-missing-token-{}.txt", Uuid::new_v4()));
        let result = load_token_from(
            Some("env-secret".to_string()),
            Some(missing.to_string_lossy().into_owned()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn load_token_rejects_empty_file() {
        let path =
            std::env::temp_dir().join(format!("img-server-empty-token-{}.txt", Uuid::new_v4()));
        std::fs::write(&path, "  \n").unwrap();
        let result = load_token_from(
            Some("env-secret".to_string()),
            Some(path.to_string_lossy().into_owned()),
        );
        assert!(result.is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn healthz_returns_ok_without_auth() {
        let request = Request::builder()
            .method("GET")
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"status":"ok"}"#);
    }

    #[tokio::test]
    async fn readyz_returns_ready_without_auth() {
        let request = Request::builder()
            .method("GET")
            .uri("/readyz")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"status":"ready"}"#);
    }

    #[tokio::test]
    async fn api_routes_are_private_no_store_and_aliases_work() {
        let app = app_with_token("secret");

        for (method, uri, body) in [
            ("GET", "/api/images", Body::empty()),
            ("GET", "/api/session", Body::empty()),
            ("GET", "/api/thumbnail?path=nope.png", Body::empty()),
            ("POST", "/api/upload", Body::from("{}")),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{uri}"
            );
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/upload")
                    .header("content-type", "application/json")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::from("not-json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        for (uri, expected_location) in [
            (
                "/thumbnail?path=2026%2F12%2F18%2Fa.png",
                "/api/thumbnail?path=2026%2F12%2F18%2Fa.png",
            ),
            ("/thumbnail", "/api/thumbnail"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
            assert_eq!(
                response
                    .headers()
                    .get(header::LOCATION)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                expected_location
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }
    }

    #[tokio::test]
    async fn index_serves_embedded_html_with_security_headers() {
        let request = Request::builder()
            .method("GET")
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        let csp = response
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("script-src 'self'"));
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("/assets/app.js?v="));
        assert!(html.contains("/assets/app.css?v="));
        assert!(html.contains("id=\"image-grid\""));
        assert!(html.contains("id=\"login-form\""));
        assert!(html.contains("id=\"password-form\""));
        assert!(html.contains("id=\"upload-input\""));
        assert!(html.contains("id=\"pagination\""));
        assert!(html.contains("method=\"post\""));
        assert!(!html.contains("UPLOAD_TOKEN"));
    }

    #[tokio::test]
    async fn static_assets_have_no_inline_script_or_external_cdn() {
        let html_response = app_with_token("secret")
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let html = hyper::body::to_bytes(html_response.into_body())
            .await
            .unwrap();
        let html = std::str::from_utf8(&html).unwrap();
        assert!(!html.contains("onclick="));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<style"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));

        for uri in ["/assets/app.css", "/assets/app.js"] {
            let response = app_with_token("secret")
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let text = std::str::from_utf8(&body).unwrap();
            assert!(!text.contains("http://"), "external url in {uri}");
            assert!(!text.contains("https://"), "external url in {uri}");
            if uri.ends_with(".js") {
                assert!(!text.contains("sessionStorage"));
                assert!(!text.contains("UPLOAD_TOKEN"));
                assert!(text.contains("/api/session"));
                assert!(text.contains("X-CSRF-Token"));
                assert!(text.contains("function loadSession("));
                assert!(text.contains("loadSession();"));
                assert!(text.contains("item.thumbnail_url"));
                assert!(text.contains("/api/v2/images"));
                assert!(text.contains("/i/"));
                assert!(!text.contains("base64_img"));
            }
        }
    }

    #[tokio::test]
    async fn static_assets_serve_css_and_js() {
        let css = Request::builder()
            .method("GET")
            .uri("/assets/app.css")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(css).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/css; charset=utf-8"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );

        let js = Request::builder()
            .method("GET")
            .uri("/assets/app.js")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(js).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
    }

    #[tokio::test]
    async fn list_images_requires_auth() {
        let canary = format!("canary-{}.png", Uuid::new_v4());
        fs::create_dir_all("uploads").await.unwrap();
        let canary_path = std::path::Path::new("uploads").join(&canary);
        fs::write(&canary_path, b"x").await.unwrap();

        for auth in [None, Some("Bearer wrong"), Some("Basic secret")] {
            let mut builder = Request::builder().method("GET").uri("/api/images");
            if let Some(value) = auth {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let response = app_with_token("secret")
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
                "Bearer"
            );
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains(&canary));
        }

        assert!(canary_path.exists());
        let _ = fs::remove_file(&canary_path).await;
    }

    #[tokio::test]
    async fn list_images_returns_supported_images_sorted_and_ignores_others() {
        let dir = std::env::temp_dir().join(format!("img-server-list-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("2026/12/18")).await.unwrap();
        let old = dir.join("2026/12/18/old.png");
        let new = dir.join("2026/12/18/new.jpg");
        let ignored = dir.join("2026/12/18/note.txt");
        fs::write(&old, b"a").await.unwrap();
        fs::write(&new, b"bb").await.unwrap();
        fs::write(&ignored, b"ignored").await.unwrap();

        use std::time::{Duration, SystemTime};
        for (path, secs) in [(&old, 1000), (&new, 2000)] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }

        let items = list_images_in(&dir).await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(),
            vec!["2026/12/18/new.jpg", "2026/12/18/old.png"]
        );
        assert_eq!(items[0].uri, "/uploads/2026/12/18/new.jpg");
        assert_eq!(items[0].modified, 2000);
        assert_eq!(items[1].size, 1);
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_images_in_ignores_symlinks() {
        let dir = std::env::temp_dir().join(format!("img-server-list-link-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let outside = dir.with_extension("outside.png");
        fs::write(&outside, b"x").await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();

        assert!(list_images_in(&dir).await.unwrap().is_empty());
        let _ = fs::remove_file(&outside).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn list_images_in_missing_root_returns_empty() {
        let missing = std::env::temp_dir().join(format!("img-server-missing-{}", Uuid::new_v4()));
        assert!(list_images_in(&missing).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_image_requires_auth() {
        let canary = format!("canary-{}.png", Uuid::new_v4());
        fs::create_dir_all("uploads").await.unwrap();
        let canary_path = std::path::Path::new("uploads").join(&canary);
        fs::write(&canary_path, b"x").await.unwrap();

        for auth in [None, Some("Bearer wrong"), Some("Basic secret")] {
            let mut builder = Request::builder()
                .method("DELETE")
                .uri(format!("/api/images/{}", canary));
            if let Some(value) = auth {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let response = app_with_token("secret")
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
                "Bearer"
            );
        }

        assert!(canary_path.exists());
        let _ = fs::remove_file(&canary_path).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_image_in_rejects_symlinks_without_touching_target() {
        let dir = std::env::temp_dir().join(format!("img-server-del-link-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let outside = dir.with_extension("outside.png");
        fs::write(&outside, b"keep").await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();

        assert_eq!(
            delete_image_in(&dir, "link.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(outside.exists());
        assert!(dir.join("link.png").exists());
        let _ = fs::remove_file(&outside).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_image_in_rejects_symlinked_parent_directory() {
        let dir = std::env::temp_dir().join(format!("img-server-del-parent-{}", Uuid::new_v4()));
        let outside = dir.with_extension("outside-dir");
        fs::create_dir_all(outside.join("nested")).await.unwrap();
        fs::write(outside.join("a.png"), b"keep").await.unwrap();
        fs::write(outside.join("nested/b.png"), b"keep")
            .await
            .unwrap();
        fs::create_dir_all(&dir).await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("evil")).unwrap();

        assert_eq!(
            delete_image_in(&dir, "evil/a.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "evil/nested/b.png")
                .await
                .unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(outside.join("a.png").exists());
        assert!(outside.join("nested/b.png").exists());
        assert!(dir.join("evil").exists());
        let _ = fs::remove_dir_all(&dir).await;
        let _ = fs::remove_dir_all(&outside).await;
    }

    #[tokio::test]
    async fn delete_image_in_rejects_absolute_path_even_if_target_exists() {
        let dir = std::env::temp_dir().join(format!("img-server-del-abs-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("etc")).await.unwrap();
        let target = dir.join("etc/passwd.png");
        fs::write(&target, b"keep").await.unwrap();

        assert_eq!(
            delete_image_in(&dir, "/etc/passwd.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(target.exists());
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn delete_image_in_removes_file_and_prunes_empty_dirs() {
        let dir = std::env::temp_dir().join(format!("img-server-del-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("2026/12/18")).await.unwrap();
        let file = dir.join("2026/12/18/a.png");
        fs::write(&file, b"x").await.unwrap();

        delete_image_in(&dir, "2026/12/18/a.png").await.unwrap();
        assert!(!file.exists());
        assert!(!dir.join("2026/12/18").exists());
        assert!(dir.exists());
        assert_eq!(
            delete_image_in(&dir, "2026/12/18/a.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn delete_image_in_rejects_traversal_and_directories() {
        let dir = std::env::temp_dir().join(format!("img-server-del-guard-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("sub")).await.unwrap();
        let outside = dir.with_extension("outside");
        fs::write(&outside, b"keep").await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "../outside.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "sub").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "/etc/passwd").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "a\0.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        fs::write(dir.join("note.txt"), b"keep").await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "note.txt").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(dir.join("note.txt").exists());
        fs::create_dir_all(dir.join("fake.png")).await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "fake.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(dir.join("fake.png").is_dir());
        assert!(outside.exists());
        let _ = fs::remove_dir_all(&dir).await;
        let _ = fs::remove_file(&outside).await;
    }

    #[tokio::test]
    async fn delete_route_handles_valid_request_and_encoded_traversal() {
        let dir_name = format!("test-{}", Uuid::new_v4());
        fs::create_dir_all(std::path::Path::new("uploads").join(&dir_name))
            .await
            .unwrap();
        let rel = format!("{}/a.png", dir_name);
        fs::write(std::path::Path::new("uploads").join(&rel), b"x")
            .await
            .unwrap();

        let request = Request::builder()
            .method("DELETE")
            .uri(format!("/api/images/{}", rel))
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let request = Request::builder()
            .method("DELETE")
            .uri("/api/images/%2e%2e/Cargo.toml")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(std::path::Path::new("Cargo.toml").exists());
        let _ = fs::remove_dir_all(std::path::Path::new("uploads").join(&dir_name)).await;
    }

    #[tokio::test]
    async fn upload_route_rejects_missing_token() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn upload_route_rejects_wrong_token() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer wrong")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn upload_route_accepts_valid_token_and_reaches_handler() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::from("not-json"))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn uploads_route_stays_public_without_token() {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/uploads/missing-{}.png", Uuid::new_v4()))
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn uploads_route_rejects_encoded_traversal() {
        let request = Request::builder()
            .method("GET")
            .uri("/uploads/%2e%2e/Cargo.toml")
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn serve_image_streams_file_with_content_type() {
        fs::create_dir_all("uploads").await.unwrap();
        let file_name = format!("test-{}.png", Uuid::new_v4());
        let file_path = std::path::Path::new("uploads").join(&file_name);
        fs::write(&file_path, b"png-bytes").await.unwrap();

        let request = Request::builder()
            .method("GET")
            .uri(format!("/uploads/{}", file_name))
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(response.headers().get(header::CONTENT_LENGTH).unwrap(), "9");
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], b"png-bytes");

        let _ = fs::remove_file(&file_path).await;
    }

    #[test]
    fn get_img_type_accepts_supported_types() {
        for mime in ["png", "webp", "jpg", "jpeg", "gif"] {
            let input = format!("data:image/{};base64,AAAA", mime);
            assert_eq!(get_img_type(&input).unwrap(), mime);
        }
    }

    #[test]
    fn get_img_type_rejects_unsupported_type() {
        assert!(get_img_type("data:image/bmp;base64,AAAA").is_err());
    }

    #[test]
    fn get_img_type_rejects_malformed_data_url() {
        assert!(get_img_type("not-a-data-url").is_err());
        assert!(get_img_type("data:image;base64,AAAA").is_err());
    }

    #[test]
    fn content_type_for_maps_supported_extensions() {
        assert_eq!(content_type_for("a.png"), "image/png");
        assert_eq!(content_type_for("a.webp"), "image/webp");
        assert_eq!(content_type_for("a.jpg"), "image/jpeg");
        assert_eq!(content_type_for("a.jpeg"), "image/jpeg");
        assert_eq!(content_type_for("a.gif"), "image/gif");
        assert_eq!(content_type_for("a.PNG"), "image/png");
        assert_eq!(content_type_for("a.bin"), "application/octet-stream");
    }

    fn upload_request(body: &'static str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn upload_route_rejects_missing_comma() {
        let request = upload_request(r#"{"base64_img":"data:image/png;base64"}"#);
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_unsupported_type() {
        let request = upload_request(r#"{"base64_img":"data:image/bmp;base64,AAAA"}"#);
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_invalid_base64() {
        let request = upload_request(r#"{"base64_img":"data:image/png;base64,@@@@"}"#);
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_oversized_content_length() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer secret")
            .header(
                header::CONTENT_LENGTH,
                (MAX_UPLOAD_BODY_BYTES + 1).to_string(),
            )
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn read_limited_rejects_body_over_limit() {
        let body = Body::from(vec![0u8; 32]);
        assert_eq!(
            read_limited(body, 16).await.unwrap_err(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn read_limited_accepts_body_within_limit() {
        let body = Body::from(vec![0u8; 8]);
        assert_eq!(read_limited(body, 16).await.unwrap().len(), 8);
    }

    #[tokio::test]
    async fn read_limited_times_out_when_body_stalls() {
        let (_sender, body) = Body::channel();
        assert_eq!(
            read_limited_with_timeout(body, 16, std::time::Duration::from_millis(50))
                .await
                .unwrap_err(),
            StatusCode::REQUEST_TIMEOUT
        );
    }

    #[test]
    fn decode_image_rejects_image_over_limit() {
        let payload = base64::encode(vec![0u8; 32]);
        assert_eq!(
            decode_image(&payload, 16).unwrap_err(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[test]
    fn decode_image_accepts_image_within_limit() {
        let payload = base64::encode(vec![0u8; 32]);
        assert_eq!(decode_image(&payload, 32).unwrap().len(), 32);
    }

    #[tokio::test]
    async fn upload_route_returns_429_when_all_permits_are_held() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_millis(50));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let app = app_with_token_and_limiter("secret", limiter);

        let request = upload_request(r#"{"base64_img":"data:image/png;base64,AAAA"}"#);
        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers().get(header::RETRY_AFTER).unwrap(), "1");
        drop(held);
    }

    #[tokio::test]
    async fn upload_waits_for_permit_and_then_proceeds() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_secs(1));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let app = app_with_token_and_limiter("secret", limiter);

        let handle = tokio::spawn(async move {
            let request = upload_request(r#"{"base64_img":"data:image/png;base64,@@@@"}"#);
            app.oneshot(request).await.unwrap().status()
        });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(held);

        assert_eq!(handle.await.unwrap(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unauthorized_upload_does_not_take_a_permit() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_millis(50));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let app = app_with_token_and_limiter("secret", limiter);

        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        drop(held);
    }

    #[test]
    fn validate_new_password_enforces_length_and_difference() {
        assert!(validate_new_password("1234567", "").is_err());
        assert!(validate_new_password("12345678", "").is_ok());
        assert!(validate_new_password(&"a".repeat(128), "").is_ok());
        assert!(validate_new_password(&"a".repeat(129), "").is_err());
        assert!(validate_new_password("12345678", "12345678").is_err());
        assert!(validate_new_password("密码密码密码密码", "").is_ok());
    }

    #[test]
    fn hash_password_verifies_and_uses_unique_salt() {
        let first = hash_password("correct horse").unwrap();
        let second = hash_password("correct horse").unwrap();
        assert_ne!(first, second);
        assert!(verify_password("correct horse", &first));
        assert!(!verify_password("wrong horse", &first));
    }

    #[tokio::test]
    async fn auth_record_missing_file_defaults_to_empty_password_admin() {
        let path = std::env::temp_dir().join(format!("img-auth-missing-{}.json", Uuid::new_v4()));
        let record = load_auth_record(&path).await.unwrap();
        assert_eq!(record, AuthRecord::default());
        assert_eq!(record.username, "admin");
        assert!(record.password_hash.is_none());
        assert!(record.must_change_password);
    }

    #[tokio::test]
    async fn auth_record_save_and_load_roundtrip_with_0600_permissions() {
        let dir = std::env::temp_dir().join(format!("img-auth-dir-{}", Uuid::new_v4()));
        let path = dir.join("auth.json");
        let mut record = AuthRecord::default();
        record.password_hash = Some(hash_password("newpass123").unwrap());
        record.must_change_password = false;
        save_auth_record(&path, &record).await.unwrap();
        assert_eq!(load_auth_record(&path).await.unwrap(), record);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn auth_record_invalid_json_is_an_error() {
        let path = std::env::temp_dir().join(format!("img-auth-bad-{}.json", Uuid::new_v4()));
        tokio::fs::write(&path, b"{not-json").await.unwrap();
        assert!(load_auth_record(&path).await.is_err());
        let _ = tokio::fs::remove_file(&path).await;
    }

    #[tokio::test]
    async fn auth_state_update_password_hash_persists_and_clears_must_change() {
        let dir = std::env::temp_dir().join(format!("img-auth-state-{}", Uuid::new_v4()));
        let path = dir.join("auth.json");
        let state = AuthState::load(path.clone(), false).await.unwrap();
        let updated = state
            .update_password_hash("my-new-pass".to_string())
            .await
            .unwrap();
        assert!(!updated.must_change_password);
        let reloaded = load_auth_record(&path).await.unwrap();
        assert_eq!(reloaded, updated);
        assert!(verify_password(
            "my-new-pass",
            reloaded.password_hash.as_deref().unwrap()
        ));
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    fn test_auth_state() -> AuthState {
        AuthState::new(
            std::env::temp_dir().join(format!("img-server-auth-{}.json", Uuid::new_v4())),
            AuthRecord::default(),
            false,
        )
    }

    fn app_with_auth_state(token: &str, auth: AuthState) -> Router {
        app_with_token_and_limiter_and_auth(token, UploadLimiter::new(MAX_CONCURRENT_UPLOADS), auth)
    }

    async fn login_request(
        app: &Router,
        username: &str,
        password: &str,
    ) -> (StatusCode, Option<String>, serde_json::Value) {
        let body = serde_json::json!({ "username": username, "password": password }).to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, cookie, json)
    }

    #[tokio::test]
    async fn session_login_initial_empty_password_sets_cookie_and_requires_change() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        let (status, cookie, _) = login_request(&app, "admin", "").await;
        assert_eq!(status, StatusCode::OK);
        let cookie = cookie.expect("missing set-cookie");
        let first = cookie.split(';').next().unwrap().to_string();
        assert!(first.starts_with("img_server_session="));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Max-Age=86400"));
        assert!(!cookie.contains("Secure"));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/session")
                    .header(header::COOKIE, &first)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(info["username"], "admin");
        assert_eq!(info["must_change_password"], true);
        assert!(!info["csrf_token"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn password_change_requires_csrf_and_valid_password_then_persists() {
        let dir = std::env::temp_dir().join(format!("img-server-auth-flow-{}", Uuid::new_v4()));
        let path = dir.join("auth.json");
        let state = AuthState::new(path.clone(), AuthRecord::default(), false);
        let app = app_with_auth_state("secret", state);

        let (status, cookie, info) = login_request(&app, "admin", "").await;
        assert_eq!(status, StatusCode::OK);
        let cookie = cookie.expect("missing cookie");
        let cookie_pair = cookie.split(';').next().unwrap().to_string();
        let csrf = info["csrf_token"].as_str().unwrap().to_string();

        let change_body = r#"{"current_password":"","new_password":"12345678"}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session/password")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie_pair)
                    .body(Body::from(change_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let weak_body = r#"{"current_password":"","new_password":"1234567"}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session/password")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie_pair)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from(weak_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let wrong_current_body = r#"{"current_password":"wrong","new_password":"12345678"}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session/password")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie_pair)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from(wrong_current_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session/password")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie_pair)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from(change_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let new_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let new_body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let new_info: serde_json::Value = serde_json::from_slice(&new_body).unwrap();
        assert_eq!(new_info["must_change_password"], false);
        assert_ne!(new_cookie, cookie_pair);

        let old_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/session")
                    .header(header::COOKIE, &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(old_response.status(), StatusCode::UNAUTHORIZED);

        let reloaded = load_auth_record(&path).await.unwrap();
        assert!(!reloaded.must_change_password);
        assert!(verify_password(
            "12345678",
            reloaded.password_hash.as_deref().unwrap()
        ));

        let (status, _, _) = login_request(&app, "admin", "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, info) = login_request(&app, "admin", "12345678").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(info["must_change_password"], false);
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn session_logout_invalidates_cookie_and_clears_it() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        let (_, cookie, info) = login_request(&app, "admin", "").await;
        let cookie_pair = cookie.unwrap().split(';').next().unwrap().to_string();
        let csrf = info["csrf_token"].as_str().unwrap().to_string();

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/session")
                    .header(header::COOKIE, &cookie_pair)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let cleared = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cleared.contains("Max-Age=0"));

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/session")
                    .header(header::COOKIE, &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_failures_are_rate_limited() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        for _ in 0..10 {
            let (status, _, _) = login_request(&app, "admin", "wrong").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let body = serde_json::json!({ "username": "admin", "password": "wrong" }).to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(header::RETRY_AFTER).is_some());

        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        for _ in 0..9 {
            let (status, _, _) = login_request(&app, "admin", "wrong").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _, _) = login_request(&app, "admin", "").await;
        assert_eq!(status, StatusCode::OK);
        for _ in 0..9 {
            let (status, _, _) = login_request(&app, "admin", "wrong").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn cookie_secure_env_flag_adds_secure_attribute() {
        let state = AuthState::new(
            std::env::temp_dir().join(format!("img-server-auth-secure-{}.json", Uuid::new_v4())),
            AuthRecord::default(),
            true,
        );
        let app = app_with_auth_state("secret", state);
        let (status, cookie, _) = login_request(&app, "admin", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(cookie.unwrap().contains("; Secure"));
    }

    #[tokio::test]
    async fn session_body_over_limit_is_rejected() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        let body = format!(
            r#"{{"username":"admin","password":"{}"}}"#,
            "a".repeat(SESSION_BODY_LIMIT)
        );
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn login_failure_tracker_prunes_old_attempts() {
        let base = std::time::Instant::now();
        let mut tracker = LoginFailureTracker::new(2, std::time::Duration::from_secs(60));
        assert_eq!(tracker.check("admin", base), None);
        tracker.record_failure("admin", base);
        assert_eq!(tracker.check("admin", base), None);
        tracker.record_failure("admin", base + std::time::Duration::from_secs(1));
        assert!(tracker
            .check("admin", base + std::time::Duration::from_secs(1))
            .is_some());
        assert_eq!(
            tracker.check("admin", base + std::time::Duration::from_secs(61)),
            None
        );
        tracker.record_failure("admin", base + std::time::Duration::from_secs(62));
        tracker.clear("admin");
        assert_eq!(
            tracker.check("admin", base + std::time::Duration::from_secs(62)),
            None
        );
    }

    #[tokio::test]
    async fn must_change_session_is_blocked_but_bearer_token_still_works() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        let (_, cookie, _) = login_request(&app, "admin", "").await;
        let cookie_pair = cookie.unwrap().split(';').next().unwrap().to_string();

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::COOKIE, &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("password_change_required"));

        let upload_body = r#"{"base64_img":"data:image/png;base64,iVBORw0KGgo="}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .header("content-type", "application/json")
                    .body(Body::from(upload_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let upload_info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let uri = upload_info["uri"].as_str().unwrap().to_string();
        let rel = uri.trim_start_matches("/uploads/").to_string();

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let list: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["path"] == rel));

        let response = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/images/{}", rel))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let _ = tokio::fs::remove_file(std::path::Path::new("uploads").join(&rel)).await;
    }

    #[tokio::test]
    async fn bearer_token_does_not_fall_back_to_session_and_is_not_csrf_protected() {
        let state = test_auth_state();
        let app = app_with_auth_state("secret", state);
        let (_, cookie, info) = login_request(&app, "admin", "").await;
        let cookie_pair = cookie.unwrap().split(';').next().unwrap().to_string();
        let csrf = info["csrf_token"].as_str().unwrap().to_string();
        let change_body = r#"{"current_password":"","new_password":"12345678"}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session/password")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie_pair)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from(change_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let new_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let new_body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let new_info: serde_json::Value = serde_json::from_slice(&new_body).unwrap();
        let new_csrf = new_info["csrf_token"].as_str().unwrap().to_string();

        let dir_name = format!("test-{}", Uuid::new_v4());
        let rel = format!("{}/a.png", dir_name);
        fs::create_dir_all(std::path::Path::new("uploads").join(&dir_name))
            .await
            .unwrap();
        fs::write(std::path::Path::new("uploads").join(&rel), b"x")
            .await
            .unwrap();

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::COOKIE, &new_cookie)
                    .header(header::AUTHORIZATION, "Bearer wrong")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/images/{}", rel))
                    .header(header::COOKIE, &new_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(std::path::Path::new("uploads").join(&rel).exists());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/images/{}", rel))
                    .header(header::COOKIE, &new_cookie)
                    .header(CSRF_HEADER, &new_csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let upload_body = r#"{"base64_img":"data:image/png;base64,iVBORw0KGgo="}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &new_cookie)
                    .header(CSRF_HEADER, &new_csrf)
                    .body(Body::from(upload_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let upload_info: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let uploaded_rel = upload_info["uri"]
            .as_str()
            .unwrap()
            .trim_start_matches("/uploads/")
            .to_string();
        let _ = fs::remove_file(std::path::Path::new("uploads").join(&uploaded_rel)).await;
        let _ = fs::remove_dir_all(std::path::Path::new("uploads").join(&dir_name)).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auth_temp_file_is_created_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("img-auth-temp-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let temp_path = dir.join("auth.tmp");
        write_auth_temp_file(&temp_path, b"secret").await.unwrap();
        assert_eq!(
            std::fs::metadata(&temp_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn save_auth_record_cleans_temp_file_when_rename_fails() {
        let dir = std::env::temp_dir().join(format!("img-auth-rename-{}", Uuid::new_v4()));
        let target = dir.join("auth.json");
        fs::create_dir_all(&target).await.unwrap();
        let result = save_auth_record(&target, &AuthRecord::default()).await;
        assert!(result.is_err());
        let mut entries = Vec::new();
        let mut reader = fs::read_dir(&dir).await.unwrap();
        while let Some(entry) = reader.next_entry().await.unwrap() {
            entries.push(entry.file_name());
        }
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "auth.json");
        let _ = fs::remove_dir_all(&dir).await;
    }

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
        let mut output = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut output, image::ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    async fn get_with_accept(
        app: &Router,
        uri: &str,
        accept: Option<&str>,
    ) -> Response<axum::body::BoxBody> {
        let mut builder = Request::builder().method("GET").uri(uri);
        if let Some(accept) = accept {
            builder = builder.header(header::ACCEPT, accept);
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn temp_media_store() -> (MediaStore, PathBuf) {
        let base = std::env::temp_dir().join(format!("img-media-test-{}", Uuid::new_v4()));
        let uploads = base.join("uploads");
        std::fs::create_dir_all(&uploads).unwrap();
        let store = MediaStore::open(
            uploads.clone(),
            base.join("images.db"),
            base.join("thumbnails"),
            base.join("webp"),
        )
        .unwrap();
        (store, base)
    }

    #[tokio::test]
    async fn sqlite_reconcile_paginates_searches_and_keeps_legacy_full_list() {
        let base = std::env::temp_dir().join(format!("img-media-page-{}", Uuid::new_v4()));
        let uploads = base.join("uploads");
        let dir = uploads.join("2026/12/18");
        fs::create_dir_all(&dir).await.unwrap();
        use std::time::{Duration as StdDuration, SystemTime};
        for index in 0..5u64 {
            let name = if index == 2 {
                "special_needle.png".to_string()
            } else {
                format!("image-{}.png", index)
            };
            let path = dir.join(&name);
            fs::write(&path, sample_png(2, 2)).await.unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + StdDuration::from_secs(1000 + index))
                .unwrap();
        }
        fs::write(dir.join("note.txt"), b"not image").await.unwrap();
        let store = MediaStore::open(
            uploads,
            base.join("images.db"),
            base.join("thumbnails"),
            base.join("webp"),
        )
        .unwrap();

        let legacy = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(legacy.total, 5);
        assert_eq!(legacy.items.len(), 5);
        assert_eq!(legacy.items[0].path, "2026/12/18/image-4.png");
        assert!(legacy.items[0]
            .thumbnail_uri
            .starts_with("/api/thumbnail?path="));
        assert!(!legacy.items[0].thumbnail_uri.contains("/thumbnails/"));
        assert!(legacy.items[0].uri.starts_with("/uploads/"));

        let page1 = store
            .query_images(&ImageListQuery {
                page: Some(1),
                page_size: Some(2),
                q: None,
            })
            .unwrap();
        assert_eq!(page1.total, 5);
        assert_eq!(page1.total_pages, 3);
        assert_eq!(page1.page_size, 2);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].path, "2026/12/18/image-4.png");
        assert_eq!(page1.items[1].path, "2026/12/18/image-3.png");

        let page3 = store
            .query_images(&ImageListQuery {
                page: Some(3),
                page_size: Some(2),
                q: None,
            })
            .unwrap();
        assert_eq!(page3.items.len(), 1);
        assert_eq!(page3.items[0].path, "2026/12/18/image-0.png");

        let search = store
            .query_images(&ImageListQuery {
                page: Some(1),
                page_size: Some(24),
                q: Some("needle".to_string()),
            })
            .unwrap();
        assert_eq!(search.total, 1);
        assert_eq!(search.items[0].path, "2026/12/18/special_needle.png");

        let clamped = store
            .query_images(&ImageListQuery {
                page: Some(0),
                page_size: Some(0),
                q: None,
            })
            .unwrap();
        assert_eq!(clamped.page, 1);
        assert_eq!(clamped.page_size, 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(base.join("images.db"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn media_store_index_remove_and_cache_cleanup() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/18/a.png";
        let source = store.uploads_root.join(relative);
        fs::create_dir_all(source.parent().unwrap()).await.unwrap();
        fs::write(&source, sample_png(2, 2)).await.unwrap();
        store.index_relative(relative).unwrap();
        let listed = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.items[0].path, relative);

        let thumb = cache_file_path(&store.thumb_dir, std::path::Path::new(relative), "jpg");
        let webp = cache_file_path(&store.webp_dir, std::path::Path::new(relative), "webp");
        fs::create_dir_all(thumb.parent().unwrap()).await.unwrap();
        fs::create_dir_all(webp.parent().unwrap()).await.unwrap();
        fs::write(&thumb, b"thumb").await.unwrap();
        fs::write(&webp, b"webp").await.unwrap();
        store.remove_relative(relative);
        assert!(!thumb.exists());
        assert!(!webp.exists());
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn http_images_pagination_and_search_use_sqlite() {
        let (store, base) = temp_media_store();
        let dir = store.uploads_root.join("2026/12/18");
        fs::create_dir_all(&dir).await.unwrap();
        for index in 0..3 {
            let relative = format!("2026/12/18/file-{}.png", index);
            let path = store.uploads_root.join(&relative);
            fs::write(&path, sample_png(2, 2)).await.unwrap();
            store.index_relative(&relative).unwrap();
        }
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store,
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images?page=1&page_size=2&q=file-1")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["total"], 1);
        assert_eq!(json["page_size"], 2);
        assert_eq!(json["items"][0]["path"], "2026/12/18/file-1.png");
        assert!(json["items"][0]["thumbnail_uri"]
            .as_str()
            .unwrap()
            .starts_with("/api/thumbnail?path="));

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["items"].as_array().unwrap().len(), 3);
        assert_eq!(json["total"], 3);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn thumbnail_requires_auth_caches_jpeg_and_cleans_on_delete() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/18/big.png";
        let source = store.uploads_root.join(relative);
        fs::create_dir_all(source.parent().unwrap()).await.unwrap();
        fs::write(&source, sample_png(900, 600)).await.unwrap();
        store.index_relative(relative).unwrap();
        let v2_list = store.query_images_v2(&ImageListQuery::default()).unwrap();
        let media_id = v2_list.items[0].id.clone();
        let media_uri = format!("/i/{}", media_id);
        let v2_thumb_uri = format!("/api/v2/images/{}/thumbnail", media_id);
        let thumb_path = cache_file_path(&store.thumb_dir, std::path::Path::new(relative), "jpg");
        let webp_path = cache_file_path(&store.webp_dir, std::path::Path::new(relative), "webp");
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );
        let thumbnail_uri = format!("/api/thumbnail?path={}", encode_query_value(relative));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/thumbnails/2026/12/18/big.png")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/thumbnail?path={}", encode_query_value(relative)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/api/thumbnail?path={}", encode_query_value(relative))
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.starts_with(&[0xFF, 0xD8]));
        let thumb = image::load_from_memory(&body).unwrap();
        assert!(thumb.width() <= THUMBNAIL_MAX_SIDE && thumb.height() <= THUMBNAIL_MAX_SIDE);
        assert_eq!(thumb.width(), THUMBNAIL_MAX_SIDE);
        assert!(thumb_path.exists());

        // v2 缩略图鉴权与返回
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&v2_thumb_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&v2_thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        // source updated -> regenerate
        fs::write(&source, sample_png(100, 50)).await.unwrap();
        use std::time::{Duration as StdDuration, SystemTime};
        std::fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + StdDuration::from_secs(2_000_000_000))
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let thumb = image::load_from_memory(&body).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (100, 50));

        // 旧 /uploads 路径降级为只返回原图，不再协商 WebP 或发送 Vary
        let original = fs::read(&source).await.unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/uploads/{}", relative))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/uploads/{}", relative))
                    .header(header::ACCEPT, "image/webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());
        assert!(!webp_path.exists());

        // 新 /i/{id}：无后缀返回 302，按 Accept 与源格式指向带后缀 URL
        let response = get_with_accept(&app, &media_uri, None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.png", media_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert!(response.headers().get("vary").is_none());

        for accept in ["*/*", "image/webp;q=0", "image/png,image/*;q=0.8"] {
            let response = get_with_accept(&app, &media_uri, Some(accept)).await;
            assert_eq!(response.status(), StatusCode::FOUND);
            assert_eq!(
                response.headers().get(header::LOCATION).unwrap(),
                format!("/i/{}.png", media_id).as_str()
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }

        let response = get_with_accept(&app, &media_uri, Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", media_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(response.headers().get("vary").is_none());

        // 带后缀：PNG 原图与 WebP 输出均长期缓存且无 Vary
        let webp_uri = format!("/i/{}.webp", media_id);
        let response = get_with_accept(&app, &webp_uri, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let content_length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let webp_body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(content_length, webp_body.len());
        assert!(webp_body.len() >= 12);
        assert_eq!(&webp_body[0..4], b"RIFF");
        assert_eq!(&webp_body[8..12], b"WEBP");
        assert!(webp_path.exists());

        let png_uri = format!("/i/{}.png", media_id);
        let response = get_with_accept(&app, &png_uri, Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v2/images/{}", media_id))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!thumb_path.exists());
        assert!(!webp_path.exists());
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&media_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&v2_thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn suffixed_image_routes_cover_formats_and_fallback() {
        let (store, base) = temp_media_store();
        let gif_relative = "2026/12/18/anim.gif";
        let gif_path = store.uploads_root.join(gif_relative);
        fs::create_dir_all(gif_path.parent().unwrap())
            .await
            .unwrap();
        let gif_bytes = base64::decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==").unwrap();
        fs::write(&gif_path, &gif_bytes).await.unwrap();
        store.index_relative(gif_relative).unwrap();

        let webp_relative = "2026/12/18/already.webp";
        let already = webp::Encoder::from_rgb(&[255, 0, 0], 1, 1)
            .encode_simple(false, 80.0)
            .unwrap();
        let already_bytes: &[u8] = &already;
        let webp_path = store.uploads_root.join(webp_relative);
        fs::write(&webp_path, already_bytes).await.unwrap();
        store.index_relative(webp_relative).unwrap();

        let jpeg_relative = "2026/12/18/photo.jpg";
        let jpeg_image = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 100, 50]));
        let mut jpeg_bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg_bytes, 85)
            .encode_image(&jpeg_image)
            .unwrap();
        let jpeg_path = store.uploads_root.join(jpeg_relative);
        fs::write(&jpeg_path, &jpeg_bytes).await.unwrap();
        store.index_relative(jpeg_relative).unwrap();

        let items = store
            .query_images_v2(&ImageListQuery::default())
            .unwrap()
            .items;
        let gif_id = items
            .iter()
            .find(|item| item.path == gif_relative)
            .unwrap()
            .id
            .clone();
        let webp_id = items
            .iter()
            .find(|item| item.path == webp_relative)
            .unwrap()
            .id
            .clone();
        let jpeg_id = items
            .iter()
            .find(|item| item.path == jpeg_relative)
            .unwrap()
            .id
            .clone();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );

        // GIF：无后缀总是跳 .gif，即使 Accept 支持 WebP；.webp 返回 406
        let response = get_with_accept(&app, &format!("/i/{}", gif_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.gif", gif_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&app, &format!("/i/{}.gif", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/gif"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], gif_bytes.as_slice());
        let response = get_with_accept(&app, &format!("/i/{}.webp", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        let response = get_with_accept(&app, &format!("/i/{}.png", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // 已有 WebP：无后缀跳 .webp，.webp 原样返回，.png 不匹配
        let response = get_with_accept(&app, &format!("/i/{}", webp_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", webp_id).as_str()
        );
        let response = get_with_accept(&app, &format!("/i/{}.webp", webp_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], already_bytes);
        let response = get_with_accept(&app, &format!("/i/{}.png", webp_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // JPEG：无 Accept 跳 .jpg，支持 WebP 时跳 .webp；.jpg/.jpeg 返回原图
        let response = get_with_accept(&app, &format!("/i/{}", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.jpg", jpeg_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&app, &format!("/i/{}", jpeg_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", jpeg_id).as_str()
        );
        for ext in ["jpg", "jpeg"] {
            let response = get_with_accept(&app, &format!("/i/{}.{}", jpeg_id, ext), None).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                "image/jpeg"
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "public, max-age=31536000, immutable"
            );
            assert!(response.headers().get("vary").is_none());
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            assert_eq!(&body[..], jpeg_bytes.as_slice());
        }
        let response = get_with_accept(&app, &format!("/i/{}.webp", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.len() >= 12);
        assert_eq!(&body[0..4], b"RIFF");
        assert_eq!(&body[8..12], b"WEBP");
        let response = get_with_accept(&app, &format!("/i/{}.png", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // 不支持后缀与多点路径返回 404
        let response = get_with_accept(&app, &format!("/i/{}.bmp", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = get_with_accept(&app, &format!("/i/{}.webp.png", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // cache directory blocked by a file -> fall back to original png
        let blocker = base.join("blocked-webp");
        fs::write(&blocker, b"not a dir").await.unwrap();
        let bad_store = MediaStore::in_memory(
            store.uploads_root.as_ref().clone(),
            base.join("thumbnails"),
            blocker,
        )
        .unwrap();
        let png_relative = "2026/12/18/fail.png";
        let png_path = store.uploads_root.join(png_relative);
        let png_bytes = sample_png(4, 4);
        fs::write(&png_path, &png_bytes).await.unwrap();
        bad_store.index_relative(png_relative).unwrap();
        let png_id = bad_store
            .query_images_v2(&ImageListQuery::default())
            .unwrap()
            .items[0]
            .id
            .clone();
        let bad_app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            bad_store,
        );
        let response =
            get_with_accept(&bad_app, &format!("/i/{}", png_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", png_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&bad_app, &format!("/i/{}.webp", png_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png_bytes.as_slice());
        let response = get_with_accept(&bad_app, &format!("/i/{}.png", png_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png_bytes.as_slice());
        let _ = fs::remove_dir_all(&base).await;
    }

    fn v2_upload_request(content_type: Option<&str>, body: Vec<u8>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/v2/images")
            .header(header::AUTHORIZATION, "Bearer secret");
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        builder.body(Body::from(body)).unwrap()
    }

    #[tokio::test]
    async fn v2_upload_list_access_thumbnail_and_delete() {
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );
        let png = sample_png(900, 600);
        let response = app
            .clone()
            .oneshot(v2_upload_request(Some("image/png"), png.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = json["id"].as_str().unwrap().to_string();
        assert!(is_valid_media_id(&id));
        assert_eq!(json["url"], format!("/i/{}", id));
        assert_eq!(
            json["thumbnail_url"],
            format!("/api/v2/images/{}/thumbnail", id)
        );
        assert_eq!(json["content_type"], "image/png");
        assert_eq!(json["size"], png.len() as u64);
        assert_eq!(json["width"], 900);
        assert_eq!(json["height"], 600);
        let path = json["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(&format!("{}.png", id)));
        assert_eq!(json["legacy_uri"], format!("/uploads/{}", path));

        // 无后缀 302 到 .png；带后缀缓存目标
        let response = get_with_accept(&app, &format!("/i/{}", id), None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.png", id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(response.headers().get("vary").is_none());

        let response = get_with_accept(&app, &format!("/i/{}.png", id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png.as_slice());

        let response = get_with_accept(&app, &format!("/i/{}", id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let response = get_with_accept(&app, &format!("/i/{}.webp", id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.len() >= 12);
        assert_eq!(&body[0..4], b"RIFF");
        assert_eq!(&body[8..12], b"WEBP");

        // v2 列表鉴权与元数据
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/images")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/images?page=1&page_size=24")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["total"], 1);
        assert_eq!(json["page"], 1);
        assert_eq!(json["page_size"], 24);
        assert_eq!(json["total_pages"], 1);
        assert_eq!(json["items"][0]["id"], id);
        assert_eq!(json["items"][0]["url"], format!("/i/{}", id));
        assert_eq!(
            json["items"][0]["thumbnail_url"],
            format!("/api/v2/images/{}/thumbnail", id)
        );
        assert_eq!(json["items"][0]["content_type"], "image/png");
        assert_eq!(json["items"][0]["width"], 900);
        assert_eq!(json["items"][0]["height"], 600);
        assert_eq!(json["items"][0]["path"], path);

        for query in [
            format!("/api/v2/images?q={}", id),
            format!("/api/v2/images?q={}", encode_query_value(&path)),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(query)
                        .header(header::AUTHORIZATION, "Bearer secret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["total"], 1);
        }

        // v2 缩略图
        let thumb_uri = format!("/api/v2/images/{}/thumbnail", id);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        // v2 删除清理记录与原图
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v2/images/{}", id))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/i/{}", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn v2_upload_rejects_bad_content_type_body_and_size() {
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store,
        );
        for (content_type, body, expected, label) in [
            (
                None,
                sample_png(2, 2),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "missing content type",
            ),
            (
                Some("application/json"),
                sample_png(2, 2),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json content type",
            ),
            (
                Some("image/png"),
                b"not-an-image".to_vec(),
                StatusCode::BAD_REQUEST,
                "invalid png bytes",
            ),
            (
                Some("image/jpeg"),
                sample_png(2, 2),
                StatusCode::BAD_REQUEST,
                "mismatched mime",
            ),
            (
                Some("image/png"),
                Vec::new(),
                StatusCode::BAD_REQUEST,
                "empty body",
            ),
            (
                Some("image/png"),
                vec![0u8; MAX_IMAGE_BYTES + 1],
                StatusCode::PAYLOAD_TOO_LARGE,
                "oversized body",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(v2_upload_request(content_type, body))
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{label}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{label}"
            );
        }
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn sqlite_migration_backfills_legacy_media_ids_and_mime() {
        let base = std::env::temp_dir().join(format!("img-migrate-test-{}", Uuid::new_v4()));
        let uploads = base.join("uploads");
        let date_dir = uploads.join("2026/10/18");
        fs::create_dir_all(&date_dir).await.unwrap();
        let uuid_name = "294c2ed1-b93e-45af-a5a1-970777114f5a.png";
        let png = sample_png(12, 7);
        fs::write(date_dir.join(uuid_name), &png).await.unwrap();
        let legacy_png = date_dir.join("legacy.png");
        fs::write(&legacy_png, &png).await.unwrap();
        let db_path = base.join("images.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (
                    path TEXT PRIMARY KEY,
                    size INTEGER NOT NULL,
                    modified INTEGER NOT NULL,
                    format TEXT NOT NULL
                );",
            )
            .unwrap();
            for (path, modified) in [
                (format!("2026/10/18/{}", uuid_name), 100_i64),
                ("2026/10/18/legacy.png".to_string(), 200_i64),
            ] {
                conn.execute(
                    "INSERT INTO images(path, size, modified, format) VALUES (?1, ?2, ?3, 'png')",
                    params![path, png.len() as i64, modified],
                )
                .unwrap();
            }
        }
        let store =
            MediaStore::open(uploads, db_path, base.join("thumbnails"), base.join("webp")).unwrap();
        let record = store
            .lookup_by_id("294c2ed1b93e45afa5a1970777114f5a")
            .unwrap()
            .expect("backfilled legacy uuid id");
        assert_eq!(record.path, format!("2026/10/18/{}", uuid_name));
        assert_eq!(record.mime, "image/png");
        assert_eq!((record.width, record.height), (12, 7));
        assert_eq!(record.size, png.len() as u64);

        let v2 = store.query_images_v2(&ImageListQuery::default()).unwrap();
        assert_eq!(v2.total, 2);
        assert_eq!(v2.items.len(), 2);
        for item in &v2.items {
            assert!(is_valid_media_id(&item.id));
            assert_eq!(item.url, format!("/i/{}", item.id));
            assert_eq!(item.content_type, "image/png");
            assert_eq!(item.width, 12);
            assert_eq!(item.height, 7);
        }
        let legacy_id = v2
            .items
            .iter()
            .find(|item| item.path == "2026/10/18/legacy.png")
            .unwrap()
            .id
            .clone();
        assert!(store.lookup_by_id(&legacy_id).unwrap().is_some());
        let old = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(old.total, 2);
        assert!(old
            .items
            .iter()
            .any(|item| item.id == "294c2ed1b93e45afa5a1970777114f5a"
                && item.url == "/i/294c2ed1b93e45afa5a1970777114f5a"));
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn legacy_upload_exposes_id_mapping_and_old_access_is_original_only() {
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );
        let png = sample_png(4, 3);
        let body = serde_json::json!({
            "base64_img": format!("data:image/png;base64,{}", base64::encode(&png))
        })
        .to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/upload")
                    .header("content-type", "application/json")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let uri = json["uri"].as_str().unwrap().to_string();
        let relative = uri.trim_start_matches("/uploads/").to_string();

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = json["items"][0]["id"].as_str().unwrap().to_string();
        assert!(is_valid_media_id(&id));
        assert_eq!(json["items"][0]["url"], format!("/i/{}", id));
        assert_eq!(json["items"][0]["uri"], uri);
        let stem = std::path::Path::new(&relative)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap();
        assert_eq!(Uuid::parse_str(stem).unwrap().to_simple().to_string(), id);

        // 旧路径只返回原图，不协商 WebP
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&uri)
                    .header(header::ACCEPT, "image/webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png.as_slice());

        // 同一旧上传文件可通过无后缀 /i/{id} 跳转到带后缀缓存 URL
        let response = get_with_accept(&app, &format!("/i/{}", id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&app, &format!("/i/{}.webp", id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[0..4], b"RIFF");
        let _ = fs::remove_dir_all(&base).await;
    }
}
