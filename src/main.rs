use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use async_trait::async_trait;
use axum::{
    body::{Bytes, Empty},
    extract::{Extension, FromRequest, Path, RequestParts},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method},
    response::IntoResponse,
    routing::{delete, get, post},
    AddExtensionLayer, Json, Router,
};
use chrono::Local;
use hyper::{body::HttpBody, Body, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{timeout, Duration};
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
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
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
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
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

async fn serve_image(Path(path): Path<String>) -> Response<Body> {
    let relative_path = match sanitize_upload_path(strip_wildcard_prefix(&path)) {
        Some(path) => path,
        None => return not_found(),
    };

    let full_path = std::path::Path::new("uploads").join(&relative_path);
    let metadata = match fs::metadata(&full_path).await {
        Ok(metadata) => metadata,
        Err(_) => return not_found(),
    };
    if !metadata.is_file() {
        return not_found();
    }
    let mut file = match fs::File::open(&full_path).await {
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
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for(relative_path.to_str().unwrap_or_default())),
    );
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

async fn upload(
    _auth: ApiAuth,
    _permit: UploadPermit,
    UploadBody(body): UploadBody,
) -> Result<Json<UploadResp>, StatusCode> {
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
    let base_path = std::path::Path::new("uploads").join(&now);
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

    let uri = format!("/uploads/{}/{}", now, file_name);
    Ok(Json(UploadResp { uri }))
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

#[derive(Debug, Serialize)]
struct ImageItem {
    path: String,
    uri: String,
    size: u64,
    modified: u64,
}

#[derive(Debug, Serialize)]
struct ImageListResp {
    items: Vec<ImageItem>,
}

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
            items.push(ImageItem {
                uri: format!("/uploads/{}", relative_path),
                path: relative_path,
                size: metadata.len(),
                modified,
            });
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

async fn list_images(_auth: ApiAuth) -> Result<Json<ImageListResp>, StatusCode> {
    let items = list_images_in(std::path::Path::new("uploads")).await?;
    Ok(Json(ImageListResp { items }))
}

async fn delete_image_in(root: &std::path::Path, path: &str) -> Result<(), StatusCode> {
    let relative = sanitize_upload_path(path).ok_or(StatusCode::NOT_FOUND)?;
    if !is_supported_image_path(&relative) {
        return Err(StatusCode::NOT_FOUND);
    }
    let components: Vec<_> = relative.components().collect();
    if components.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut full_path = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(part) = component else {
            return Err(StatusCode::NOT_FOUND);
        };
        full_path.push(part);
        let metadata = match fs::symlink_metadata(&full_path).await {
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

async fn delete_image(_auth: ApiAuth, Path(path): Path<String>) -> Result<StatusCode, StatusCode> {
    delete_image_in(
        std::path::Path::new("uploads"),
        strip_wildcard_prefix(&path),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn readyz() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ready" }))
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

    let app = Router::new()
        .route("/", get(index_html))
        .route("/assets/app.css", get(app_css))
        .route("/assets/app.js", get(app_js))
        .route("/api/images", get(list_images))
        .route("/api/images/*path", delete(delete_image))
        .route(
            "/api/session",
            get(session_info).post(session_login).delete(session_logout),
        )
        .route("/api/session/password", post(session_change_password))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/upload", post(upload))
        .route("/uploads/*path", get(serve_image))
        .layer(AddExtensionLayer::new(token))
        .layer(AddExtensionLayer::new(auth_state))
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

    fn app_with_token_and_limiter_and_auth(
        token: &str,
        limiter: UploadLimiter,
        auth_state: AuthState,
    ) -> Router {
        Router::new()
            .route("/", get(index_html))
            .route("/assets/app.css", get(app_css))
            .route("/assets/app.js", get(app_js))
            .route("/api/images", get(list_images))
            .route("/api/images/*path", delete(delete_image))
            .route(
                "/api/session",
                get(session_info).post(session_login).delete(session_logout),
            )
            .route("/api/session/password", post(session_change_password))
            .route("/healthz", get(healthz))
            .route("/readyz", get(readyz))
            .route("/upload", post(upload))
            .route("/uploads/*path", get(serve_image))
            .layer(AddExtensionLayer::new(TokenConfig(Arc::new(
                token.to_string(),
            ))))
            .layer(AddExtensionLayer::new(limiter))
            .layer(AddExtensionLayer::new(auth_state))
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
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"status":"ready"}"#);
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
        assert!(html.contains("/assets/app.js"));
        assert!(html.contains("/assets/app.css"));
        assert!(html.contains("id=\"image-grid\""));
        assert!(html.contains("id=\"login-form\""));
        assert!(html.contains("id=\"password-form\""));
        assert!(html.contains("id=\"upload-input\""));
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
}
