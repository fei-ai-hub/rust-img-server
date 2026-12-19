use crate::api_keys::{unix_now, ApiKeyStore};
use crate::http::*;
use crate::uploads::*;
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use async_trait::async_trait;
use axum::{
    extract::{Extension, FromRequest, RequestParts},
    http::{header, HeaderMap, HeaderValue, Method},
};
use hyper::{Body, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::fs;
use tokio::time::Duration;
use uuid::Uuid;

pub(crate) const DEFAULT_ADMIN_USERNAME: &str = "admin";
pub(crate) const AUTH_FILE_ENV: &str = "RUST_IMG_SERVER_AUTH_FILE";
pub(crate) const AUTH_FILE_DEFAULT: &str = "data/auth.json";
pub(crate) const MIN_PASSWORD_CHARS: usize = 8;
pub(crate) const MAX_PASSWORD_CHARS: usize = 128;
pub(crate) const SESSION_COOKIE_NAME: &str = "img_server_session";
pub(crate) const SESSION_MAX_AGE_SECS: u64 = 86_400;
pub(crate) const SESSION_TTL: Duration = Duration::from_secs(SESSION_MAX_AGE_SECS);
pub(crate) const LOGIN_FAILURE_LIMIT: usize = 10;
pub(crate) const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);
pub(crate) const COOKIE_SECURE_ENV: &str = "RUST_IMG_SERVER_COOKIE_SECURE";
pub(crate) const SESSION_BODY_LIMIT: usize = 16 * 1024;
pub(crate) const CSRF_HEADER: &str = "x-csrf-token";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]

pub(crate) struct AuthRecord {
    pub(crate) username: String,
    pub(crate) password_hash: Option<String>,
    pub(crate) must_change_password: bool,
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

pub(crate) fn validate_new_password(
    new_password: &str,
    current_password: &str,
) -> Result<(), &'static str> {
    let length = new_password.chars().count();
    if !(MIN_PASSWORD_CHARS..=MAX_PASSWORD_CHARS).contains(&length) {
        return Err("password must be between 8 and 128 characters");
    }
    if new_password == current_password {
        return Err("new password must differ from current password");
    }
    Ok(())
}

pub(crate) fn hash_password(password: &str) -> Result<String, String> {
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

pub(crate) fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

pub(crate) async fn load_auth_record(path: &std::path::Path) -> Result<AuthRecord, String> {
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

pub(crate) async fn save_auth_record(
    path: &std::path::Path,
    record: &AuthRecord,
) -> Result<(), String> {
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

pub(crate) async fn write_auth_temp_file(
    temp_path: &std::path::Path,
    content: &[u8],
) -> Result<(), String> {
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
pub(crate) struct SessionData {
    pub(crate) username: String,
    pub(crate) must_change_password: bool,
    pub(crate) csrf_token: String,
    pub(crate) expires_at: Instant,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionAuth {
    pub(crate) id: String,
    pub(crate) username: String,
    pub(crate) must_change_password: bool,
    pub(crate) csrf_token: String,
}

pub(crate) struct LoginFailureTracker {
    pub(crate) limit: usize,
    pub(crate) window: Duration,
    pub(crate) failures: HashMap<String, Vec<Instant>>,
}

impl LoginFailureTracker {
    pub(crate) fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            failures: HashMap::new(),
        }
    }

    pub(crate) fn check(&mut self, username: &str, now: Instant) -> Option<u64> {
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

    pub(crate) fn record_failure(&mut self, username: &str, now: Instant) {
        let _ = self.check(username, now);
        self.failures
            .entry(username.to_string())
            .or_default()
            .push(now);
    }

    pub(crate) fn clear(&mut self, username: &str) {
        self.failures.remove(username);
    }
}

#[derive(Clone)]
pub(crate) struct AuthState {
    pub(crate) path: Arc<std::path::PathBuf>,
    pub(crate) record: Arc<tokio::sync::Mutex<AuthRecord>>,
    pub(crate) sessions: Arc<tokio::sync::Mutex<HashMap<String, SessionData>>>,
    pub(crate) login_failures: Arc<tokio::sync::Mutex<LoginFailureTracker>>,
    pub(crate) cookie_secure: bool,
}

impl AuthState {
    pub(crate) fn new(path: std::path::PathBuf, record: AuthRecord, cookie_secure: bool) -> Self {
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

    pub(crate) async fn load(
        path: std::path::PathBuf,
        cookie_secure: bool,
    ) -> Result<Self, String> {
        let record = load_auth_record(&path).await?;
        Ok(Self::new(path, record, cookie_secure))
    }

    pub(crate) async fn record_snapshot(&self) -> AuthRecord {
        self.record.lock().await.clone()
    }

    pub(crate) async fn update_password_hash(
        &self,
        new_password: String,
    ) -> Result<AuthRecord, String> {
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

    pub(crate) async fn create_session(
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

    pub(crate) async fn session(&self, id: &str) -> Option<SessionData> {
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

    pub(crate) async fn remove_session(&self, id: &str) {
        self.sessions.lock().await.remove(id);
    }

    pub(crate) async fn remove_sessions_for(&self, username: &str) {
        self.sessions
            .lock()
            .await
            .retain(|_, session| session.username != username);
    }
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer)
        .map_err(|error| format!("failed to generate random token: {}", error))?;
    let mut output = String::with_capacity(bytes * 2);
    for byte in buffer {
        output.push_str(&format!("{:02x}", byte));
    }
    Ok(output)
}

pub(crate) fn session_id_from_cookie(headers: &HeaderMap) -> Option<String> {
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

pub(crate) fn csrf_matches(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()))
        .unwrap_or(false)
}

pub(crate) fn session_cookie_header(id: &str, secure: bool) -> String {
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        SESSION_COOKIE_NAME,
        id,
        SESSION_MAX_AGE_SECS,
        if secure { "; Secure" } else { "" }
    )
}

pub(crate) fn clear_session_cookie_header(secure: bool) -> String {
    format!(
        "{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
        SESSION_COOKIE_NAME,
        if secure { "; Secure" } else { "" }
    )
}

pub(crate) fn is_safe_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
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

pub(crate) enum ApiAuth {
    ApiKey,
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
            let provided = req
                .headers()
                .and_then(|headers| headers.get(header::AUTHORIZATION))
                .and_then(|value| value.to_str().ok())
                .and_then(parse_bearer_token)
                .ok_or_else(unauthorized_response)?;
            let store = req
                .extensions()
                .and_then(|extensions| extensions.get::<ApiKeyStore>())
                .cloned()
                .ok_or_else(unauthorized_response)?;
            if store.authenticate(provided, unix_now()).await.is_some() {
                return Ok(ApiAuth::ApiKey);
            }
            return Err(unauthorized_response());
        }

        let session = cookie_session_from_request(req).await?;
        Ok(session)
    }
}

#[allow(clippy::result_large_err)]
async fn cookie_session_from_request<B>(
    req: &mut RequestParts<B>,
) -> Result<ApiAuth, Response<Body>>
where
    B: Send,
{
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

pub(crate) struct AdminSession;

#[async_trait]
impl<B> FromRequest<B> for AdminSession
where
    B: Send,
{
    type Rejection = Response<Body>;

    async fn from_request(req: &mut RequestParts<B>) -> Result<Self, Self::Rejection> {
        if req
            .headers()
            .and_then(|headers| headers.get(header::AUTHORIZATION))
            .is_some()
        {
            return Err(unauthorized_response());
        }
        let session = SessionAuth::from_request(req).await?;
        if session.must_change_password {
            return Err(error_response(
                StatusCode::FORBIDDEN,
                Some("password_change_required"),
            ));
        }
        let _ = session;
        Ok(Self)
    }
}

pub(crate) struct SessionJson<T>(pub(crate) T);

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
pub(crate) struct LoginReq {
    pub(crate) username: String,
    pub(crate) password: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangePasswordReq {
    pub(crate) current_password: String,
    pub(crate) new_password: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionInfo {
    pub(crate) username: String,
    pub(crate) must_change_password: bool,
    pub(crate) csrf_token: String,
}

pub(crate) async fn session_info(session: SessionAuth) -> Response<Body> {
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

pub(crate) async fn session_login(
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

pub(crate) async fn session_change_password(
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

pub(crate) async fn session_logout(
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

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn parse_bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    Some(token.trim_start_matches(' '))
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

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
    fn parse_bearer_token_accepts_standard_forms() {
        assert_eq!(parse_bearer_token("Bearer secret"), Some("secret"));
        assert_eq!(parse_bearer_token("bearer secret"), Some("secret"));
        assert_eq!(parse_bearer_token("Bearer   secret"), Some("secret"));
        assert_eq!(parse_bearer_token("Basic secret"), None);
        assert_eq!(parse_bearer_token("secret"), None);
        assert_eq!(parse_bearer_token("Bearer "), Some(""));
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
    async fn api_key_bearer_authenticates_on_v2_and_is_rejected_on_legacy() {
        let (api_keys, base) = temp_api_key_store().await;
        let created = api_keys
            .create("api-test", Some(90), unix_now())
            .await
            .unwrap();
        let app = app_with_api_keys(
            "secret",
            test_auth_state(),
            test_media_store(),
            api_keys.clone(),
        );

        let request = Request::builder()
            .method("GET")
            .uri("/api/v2/images?page=1&page_size=24")
            .header(header::AUTHORIZATION, format!("Bearer {}", created.key))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listed = api_keys.list(unix_now()).await;
        assert!(listed[0].last_used_at.is_some());

        for path in ["/api/images", "/api/thumbnail?path=missing.png"] {
            let request = Request::builder()
                .method("GET")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {}", created.key))
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(
                response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
                "Bearer"
            );
        }

        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header(header::AUTHORIZATION, format!("Bearer {}", created.key))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let request = Request::builder()
            .method("GET")
            .uri("/api/v2/images?page=1&page_size=24")
            .header(header::AUTHORIZATION, "Bearer ris_invalid")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );

        let request = Request::builder()
            .method("GET")
            .uri("/api/v2/images?page=1&page_size=24")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        api_keys.revoke(&created.item.id, unix_now()).await.unwrap();
        let request = Request::builder()
            .method("GET")
            .uri("/api/v2/images?page=1&page_size=24")
            .header(header::AUTHORIZATION, format!("Bearer {}", created.key))
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn legacy_endpoints_require_admin_cookie_session() {
        let state = test_auth_state();
        let (cookie, csrf) = admin_session_cookie(&state).await;
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            store,
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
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
                    .uri("/api/images")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/thumbnail?path=missing.png")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let upload_body = r#"{"base64_img":"data:image/png;base64,iVBORw0KGgo="}"#;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie)
                    .body(Body::from(upload_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from("not-json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn must_change_session_is_blocked_but_api_key_still_works_on_v2() {
        let state = test_auth_state();
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            store,
        );
        let (_, cookie, _) = login_request(&app, "admin", "").await;
        let cookie_pair = cookie.unwrap().split(';').next().unwrap().to_string();

        for uri in ["/api/v2/images?page=1&page_size=24", "/api/images"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .header(header::COOKIE, &cookie_pair)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            assert!(String::from_utf8_lossy(&body).contains("password_change_required"));
        }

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

        let response = app
            .clone()
            .oneshot(v2_upload_request(Some("image/png"), sample_png(2, 2)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = created["id"].as_str().unwrap().to_string();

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
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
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
        let _ = fs::remove_dir_all(&base).await;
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

        // 带 Authorization 头时旧接口不回落会话 Cookie；有效 API Key 也不行
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::COOKIE, &new_cookie)
                    .header(header::AUTHORIZATION, "Bearer secret")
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
