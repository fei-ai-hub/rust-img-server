# 账户密码登录与强制改密实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 Web 管理界面增加账号密码登录（默认 `admin`、初始空密码、首次登录强制改密、Argon2id 持久化），同时完整保留 `UPLOAD_TOKEN` Bearer API 的现有业务兼容性。

**Architecture:** 在 `src/main.rs` 增加 `AuthRecord`/`AuthState`（持久化 `data/auth.json`、Argon2id 哈希、内存会话与登录限流），新增 Cookie+CSRF 的会话接口；`ApiAuth` 提取器先接受现有 Bearer `UPLOAD_TOKEN`，再接受会话 Cookie，所有既有上传/管理 API 保持 token 行为不变；`web/` 改为账号密码登录、强制改密界面，使用 Cookie 会话 + `X-CSRF-Token`。

**Tech Stack:** Rust 2021、axum 0.3、hyper 0.14、tokio 1、serde/serde_json、`argon2 = "0.5"`（Argon2id）、`getrandom = "0.2"`；原生内嵌 HTML/CSS/JS。

**Spec:** `docs/superpowers/specs/2026-12-18-account-password-login-design.md`

## Global Constraints

- 不引入数据库或额外常驻服务；保持单二进制部署；除 `argon2`、`getrandom` 外不新增其他 Cargo 依赖。
- 密码最短 8 个字符、最长 128 个字符（按 Unicode 字符数）；不能与当前密码相同；使用 Argon2id + 随机盐（PHC 字符串），禁止手写密码学。
- 默认账号 `admin`；`data/auth.json` 不存在时视为初始空密码且 `must_change_password=true`；文件存在但 JSON 无法解析时启动失败，不能静默重置。
- 状态文件默认 `data/auth.json`（可用 `RUST_IMG_SERVER_AUTH_FILE` 覆盖）；禁止放到公开的 `uploads/`；写入使用临时文件+原子 rename，Unix 权限 `0600`。
- 会话 Cookie 名 `img_server_session`，默认有效期 24 小时，属性 `Path=/; HttpOnly; SameSite=Strict; Max-Age=86400`；`RUST_IMG_SERVER_COOKIE_SECURE=true` 时额外带 `Secure`。会话和登录限流存内存。
- 使用 Cookie 会话的非 `GET`/`HEAD`/`OPTIONS` 请求必须校验 `X-CSRF-Token`（常量时间比较）；Bearer token 请求不需要 CSRF。
- `must_change_password=true` 的会话除 `/api/session`、`/api/session/password`、`DELETE /api/session` 外，`POST /upload`、`GET /api/images`、`DELETE /api/images/*path` 返回 `403`（JSON `{"error":"password_change_required"}`）。
- 保留 `Authorization: Bearer <UPLOAD_TOKEN>` 对 `/upload`、`GET /api/images`、`DELETE /api/images/*path` 的原有状态码和 `WWW-Authenticate: Bearer` 行为；若请求带 `Authorization` 头则只按 Bearer token 校验，不回退到 Cookie 会话。
- 请求路径上禁止 `unwrap`/`expect` 处理用户输入错误；会话 JSON 请求体上限 16 KiB；不记录密码、哈希、会话 ID、CSRF token。
- 完成门槛：`cargo fmt --check`、`cargo clippy --bin img-server -- -D warnings`、`cargo test --bin img-server` 全绿；`docker compose -f compose.yaml config` 可解析。

## Review Focus

- 初始空密码只在 `must_change_password=true && password_hash=None` 时允许登录；改密后空密码必须返回 `401`，重启加载状态文件后仍拒绝空密码（持久化测试）。
- `must_change_password=true` 的会话 Cookie 访问 `GET /api/images`、`DELETE /api/images/*path`、`POST /upload` 均返回 `403 password_change_required`；Bearer `UPLOAD_TOKEN` 在同时存在未改密账号时仍可正常上传/列表/删除（兼容测试）。
- Cookie 会话的 `POST`/`DELETE` 缺 `X-CSRF-Token` 或 token 错误返回 `403` 且不执行改密/删除/上传；Bearer token 不受 CSRF 影响。
- 登录连续失败达到阈值返回 `429` + `Retry-After`；正确登录后清除该账号失败记录；退出登录/改密后旧会话立即失效。
- 状态文件缺失时启动并视为初始状态；损坏 JSON 启动失败；文件不可写/父目录不可创建时改密返回 `500` 且内存中的旧密码不被错误替换；`data/` 不位于公开 `uploads/`。
- 前端不再出现/保存 `UPLOAD_TOKEN`；Cookie 会话收到 `401` 回到登录页、收到 `403 password_change_required` 进入强制改密页；登录/强制改密/主动改密/退出流程和复制/上传/删除仍可用。

---

### Task 1: 认证状态持久化与 Argon2id 密码原语

**Files:**
- Modify: `Cargo.toml`、`Cargo.lock`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `serde::{Serialize, Deserialize}`、`tokio::sync::Mutex`、`uuid::Uuid`、`tokio::fs`。
- Produces:
  - 常量 `DEFAULT_ADMIN_USERNAME = "admin"`、`AUTH_FILE_ENV = "RUST_IMG_SERVER_AUTH_FILE"`、`AUTH_FILE_DEFAULT = "data/auth.json"`、`MIN_PASSWORD_CHARS = 8`、`MAX_PASSWORD_CHARS = 128`
  - `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)] struct AuthRecord { username: String, password_hash: Option<String>, must_change_password: bool }`，`impl Default`（admin / None / true）
  - `fn validate_new_password(new_password: &str, current_password: &str) -> Result<(), &'static str>`
  - `fn hash_password(password: &str) -> Result<String, String>`
  - `fn verify_password(password: &str, hash: &str) -> bool`
  - `async fn load_auth_record(path: &std::path::Path) -> Result<AuthRecord, String>`
  - `async fn save_auth_record(path: &std::path::Path, record: &AuthRecord) -> Result<(), String>`
  - `#[derive(Clone)] struct AuthState { path: Arc<std::path::PathBuf>, record: Arc<tokio::sync::Mutex<AuthRecord>>, cookie_secure: bool }`
  - `impl AuthState { fn new(path: PathBuf, record: AuthRecord, cookie_secure: bool) -> Self; async fn load(path: PathBuf, cookie_secure: bool) -> Result<Self, String>; async fn record_snapshot(&self) -> AuthRecord; async fn update_password_hash(&self, new_password: String) -> Result<AuthRecord, String>; }`

- [ ] **Step 1: 添加依赖与失败测试**

在 `Cargo.toml` 添加 `argon2 = "0.5"`、`getrandom = "0.2"`（运行 `cargo fetch` 更新 `Cargo.lock`）。在 `src/main.rs` 的 `tests` 模块新增：

```rust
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
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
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
    let updated = state.update_password_hash("my-new-pass".to_string()).await.unwrap();
    assert!(!updated.must_change_password);
    let reloaded = load_auth_record(&path).await.unwrap();
    assert_eq!(reloaded, updated);
    assert!(verify_password("my-new-pass", reloaded.password_hash.as_deref().unwrap()));
    let _ = tokio::fs::remove_dir_all(&dir).await;
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --bin img-server auth_`
Expected: FAIL（函数/类型不存在）。

- [ ] **Step 3: 实现认证原语和持久化**

在 `src/main.rs` 实现上述类型/函数：
- `validate_new_password` 用 `chars().count()` 在 8..=128 之间且 `new_password != current_password`。
- `hash_password` 使用 Argon2id 与 `OsRng` 随机盐生成 PHC 字符串；`verify_password` 解析 PHC 并校验，解析或校验失败返回 `false`。
- `load_auth_record`：缺失文件返回 `AuthRecord::default()`；读取/JSON 解析错误返回 `Err`；校验用户名非空，若 `!must_change_password && password_hash.is_none()` 返回 `Err`。
- `save_auth_record`：创建父目录，写唯一临时文件、Unix `0600` 权限、`rename` 到目标路径后返回。
- `AuthState::load` 加载记录并初始化；`update_password_hash` 在 `spawn_blocking`/`tokio::task::spawn_blocking` 中计算哈希，克隆更新记录，先 `save_auth_record` 成功后再替换内存记录（写失败返回 `Err` 且保留旧记录）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --bin img-server auth_ && cargo test --bin img-server validate_new_password && cargo test --bin img-server hash_password`
Expected: 新增测试全部 PASS。

- [ ] **Step 5: 提交**

```bash
git add Cargo.toml Cargo.lock src/main.rs
git commit -m "feat: 添加账户状态持久化与密码哈希"
```

---

### Task 2: 会话存储、Cookie/CSRF 提取器与登录接口

**Files:**
- Modify: `src/main.rs`（含测试模块）

**Interfaces:**
- Consumes: Task 1 的 `AuthState`、`AuthRecord`、`hash_password`/`verify_password`/`validate_new_password`、`load_auth_record`。
- Produces:
  - 常量 `SESSION_COOKIE_NAME = "img_server_session"`、`SESSION_MAX_AGE_SECS = 86400`、`SESSION_TTL = Duration::from_secs(86400)`、`LOGIN_FAILURE_LIMIT = 10`、`LOGIN_FAILURE_WINDOW = Duration::from_secs(60)`、`COOKIE_SECURE_ENV = "RUST_IMG_SERVER_COOKIE_SECURE"`、`SESSION_BODY_LIMIT = 16 * 1024`、`CSRF_HEADER = "x-csrf-token"`
  - `#[derive(Clone, Debug)] struct SessionData { username: String, must_change_password: bool, csrf_token: String, expires_at: std::time::Instant }`
  - `#[derive(Clone, Debug)] struct SessionAuth { id: String, username: String, must_change_password: bool, csrf_token: String }`
  - `struct LoginFailureTracker { limit: usize, window: Duration, failures: HashMap<String, Vec<std::time::Instant>> }`，方法 `new(limit, window)`、`check(&mut self, username: &str, now: Instant) -> Option<u64>`、`record_failure(&mut self, username, now)`、`clear(&mut self, username)`
  - 扩展 `AuthState` 字段 `sessions: Arc<tokio::sync::Mutex<HashMap<String, SessionData>>>`、`login_failures: Arc<tokio::sync::Mutex<LoginFailureTracker>>`；保留 `new/load`（初始化空 sessions/tracker）
  - 方法 `AuthState::create_session(&self, username, must_change_password) -> Result<(String, SessionData), String>`、`session(&self, id) -> Option<SessionData>`、`remove_session(&self, id)`、`remove_sessions_for(&self, username)`；
  - 提取器 `SessionAuth`：`impl<B: Send> FromRequest<B> for SessionAuth`（rejection `Response<Body>`），读取 Cookie，校验会话和过期，按方法对 `POST`/`DELETE` 校验 CSRF；`Extension<AuthState>` 来自请求扩展；
  - helper `fn session_id_from_cookie(headers: &HeaderMap) -> Option<String>`、`fn csrf_matches(headers: &HeaderMap, expected: &str) -> bool`、`fn session_cookie_header(id: &str, secure: bool) -> String`、`fn clear_session_cookie_header(secure: bool) -> String`；
  - `struct SessionJson<T>(T)` 自定义 JSON 提取器（≤16 KiB，失败 `400`/`413`）；
  - 请求/响应结构 `LoginReq { username, password }`、`ChangePasswordReq { current_password, new_password }`、`SessionInfo { username, must_change_password, csrf_token }`（`deny_unknown_fields`）；
  - handlers：`session_info`（GET `/api/session`）、`session_login`（POST `/api/session`）、`session_change_password`（POST `/api/session/password`）、`session_logout`（DELETE `/api/session`）
  - `AuthState` 的 `verify_login` 逻辑可用 `spawn_blocking` 校验哈希；主函数/测试 Router 通过 `AddExtensionLayer::new(auth_state)` 注入。

- [ ] **Step 1: 写失败测试**

新增测试辅助：

```rust
fn test_auth_state() -> AuthState {
    AuthState::new(
        std::env::temp_dir().join(format!("img-server-auth-{}.json", Uuid::new_v4())),
        AuthRecord::default(),
        false,
    )
}

async fn app_with_auth(token: &str, auth: AuthState) -> Router {
    app_with_token_and_limiter_and_auth(token, UploadLimiter::new(MAX_CONCURRENT_UPLOADS), auth)
}
```

新增路由级测试（用 `Body`/`Request` 发送 JSON，读取 `set-cookie` 头保存 Cookie）：

```rust
#[tokio::test]
async fn session_login_initial_empty_password_sets_cookie_and_requires_change() {
    let state = test_auth_state();
    let response = app_with_auth("secret", state)
        .oneshot(Request::builder().method("POST").uri("/api/session")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"username":"admin","password":""}"#)).unwrap())
        .await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
    assert!(cookie.contains("img_server_session="));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(cookie.contains("Max-Age=86400"));
    let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["username"], "admin");
    assert_eq!(info["must_change_password"], true);
    assert!(!info["csrf_token"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn password_change_requires_csrf_and_valid_password_then_persists() {
    // 登录拿到 cookie + csrf token
    // 缺/错 CSRF -> 403；7 位新密码 -> 400；
    // 正确 CSRF + 8 位新密码 -> 200 must_change_password=false + 新 Set-Cookie；
    // 重新从状态文件 load -> verify_password(new_password, hash) 为 true
    // 之后用空密码登录 -> 401；用新密码登录 -> 200 must_change_password=false
}

#[tokio::test]
async fn session_logout_invalidates_cookie_and_clears_it() {
    // 登录后 DELETE /api/session + Cookie + CSRF -> 204，Set-Cookie 含 Max-Age=0
    // 再用同一 Cookie GET /api/session -> 401
}

#[tokio::test]
async fn login_failures_are_rate_limited() {
    // 初始状态：连续 10 次 POST /api/session {"username":"admin","password":"wrong"} -> 401
    // 第 11 次 -> 429，Retry-After 头存在
}

#[tokio::test]
async fn cookie_secure_env_flag_adds_secure_attribute() {
    let state = AuthState::new(temp_path(), AuthRecord::default(), true);
    // POST /api/session 空密码 -> Set-Cookie 包含 "; Secure"
}

#[test]
fn login_failure_tracker_prunes_old_attempts() {
    // 用显式 Instant 测试 limit/window 边界和 clear
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --bin img-server session_ login_failure`
Expected: FAIL（接口/类型缺失）。

- [ ] **Step 3: 实现会话与登录接口**

实现 Cookie/CSRF/Session 存储与 handlers：
- `SessionAuth::from_request` 从 `Cookie` 头读取 `img_server_session`，查 `AuthState.sessions`，过期则删除并返回 `401`；非安全方法要求 `x-csrf-token` 常量时间匹配；成功返回会话信息。
- `SessionJson<T>` 读取 `Content-Length` 与流式 `read_limited(body, SESSION_BODY_LIMIT)`，超限 `413`，非法 JSON `400`。
- `session_login`：对 `username` 检查 `LoginFailureTracker::check`，受限返回 `429` + `Retry-After`；哈希校验在 `spawn_blocking` 中执行；用户名必须等于 `auth.record_snapshot().username`，且初始仅当 `must_change_password && password_hash.is_none()` 且 `password == ""` 才通过，否则验证 `password_hash`；失败记录失败并返回 `401`；成功后 `create_session`，返回 JSON `SessionInfo` + `Set-Cookie`。
- `session_info`：返回当前会话 `SessionInfo` JSON（不含会话 ID）。
- `session_change_password`：校验 `validate_new_password`；若当前状态 `must_change_password && password_hash.is_none()` 允许空当前密码，否则必须 `verify_password(current_password, hash)`；新密码哈希用 `spawn_blocking`；调用 `update_password_hash` 持久化失败返回 `500` 且不改内存；成功后 `remove_sessions_for(username)` 并创建新会话，返回新 `SessionInfo` + `Set-Cookie`。
- `session_logout`：删除会话，返回 `204` + 清除 Cookie。
- 在 `main` 加载 `AuthState`（路径读 `RUST_IMG_SERVER_AUTH_FILE`，默认 `data/auth.json`；`RUST_IMG_SERVER_COOKIE_SECURE` 解析 `true/1/yes`），启动失败打印 stderr 并 `exit(1)`；注入 `AddExtensionLayer`；注册 4 个路由。测试辅助 Router 也注册同样路由和 `AuthState` 扩展。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --bin img-server session_ login_failure`
Expected: 新增会话/登录/限流测试全部 PASS。

- [ ] **Step 5: 提交**

```bash
git add src/main.rs
git commit -m "feat: 添加会话登录与强制改密接口"
```

---

### Task 3: 双鉴权兼容、前端登录/强制改密界面与测试

**Files:**
- Modify: `src/main.rs`
- Modify: `web/index.html`、`web/app.css`、`web/app.js`

**Interfaces:**
- Consumes: Task 1/2 的 `AuthState`、`SessionAuth`、`SessionJson`、`SET_COOKIE` 辅助、`AuthRecord`、`update_password_hash`、`ApiAuth` 相关类型。
- Produces:
  - `enum ApiAuth { Token, Session(SessionAuth) }`
  - `impl<B: Send> FromRequest<B> for ApiAuth`（rejection `Response<Body>`）：若请求存在 `Authorization` 头，只走 Bearer token 校验（保持原 401 + `WWW-Authenticate: Bearer`），成功返回 `ApiAuth::Token`；否则走 Cookie 会话：不存在/过期 `401`，`must_change_password=true` 返回 `403` JSON `{"error":"password_change_required"}`，非安全方法 CSRF 失败 `403`，否则返回 `ApiAuth::Session`;
  - `upload`、`list_images`、`delete_image` 第一参数从 `UploadAuth` 改为 `ApiAuth`；`UploadAuth` 保留给既有 extractor 单元测试；
  - 前端 `login-form`（`#username-input`、`#password-input`）、`password-form`（`#current-password-input`、`#new-password-input`、`#confirm-password-input`）、`#password-panel`、`#login-panel`、`#manager-panel`、`#change-password-button`、`#logout-button`，移除 `UPLOAD_TOKEN`/`sessionStorage` 客户端令牌流程。

- [ ] **Step 1: 写失败测试**

新增测试：

```rust
#[tokio::test]
async fn must_change_session_is_blocked_but_bearer_token_still_works() {
    // 初始状态登录 admin/"" 得到 must_change Cookie
    // Cookie 会话 GET /api/images -> 403，body 含 "password_change_required"
    // Bearer token POST /upload -> 200 并返回 uri
    // Bearer token GET /api/images -> 200 且包含上传图片
    // Bearer token DELETE /api/images/<path> -> 204
}

#[tokio::test]
async fn bearer_token_does_not_fall_back_to_session_and_is_not_csrf_protected() {
    // 登录并改密得到完整会话
    // 带 Cookie + Authorization: Bearer wrong 请求 /api/images -> 401（不回退 Cookie）
    // 带 Cookie 的 DELETE /api/images/<path> 缺 X-CSRF-Token -> 403
    // 带 Cookie + 正确 CSRF 的 DELETE -> 204
}
```

更新静态断言测试：
- `index_serves_embedded_html_with_security_headers`：断言 `id="login-form"`、`id="password-form"`、`id="image-grid"`、`method="post"`，且 HTML 不包含 `UPLOAD_TOKEN`。
- `static_assets_have_no_inline_script_or_external_cdn`：追加 JS 不包含 `sessionStorage`、`UPLOAD_TOKEN`、`Authorization` 外链等；并断言 JS 包含 `/api/session`、`X-CSRF-Token`。

Run: `cargo test --bin img-server must_change_session_is_blocked_but_bearer_token_still_works`
Expected: FAIL（ApiAuth/新前端标记缺失）。

- [ ] **Step 2: 实现双鉴权与 handler 改造**

- 实现 `ApiAuth` 提取器及错误响应 helper（401 带 `WWW-Authenticate: Bearer`；403 空响应或 JSON `password_change_required`）；保持 `UploadAuth` 原实现及测试通过。
- `upload`、`list_images`、`delete_image` 改用 `ApiAuth`；不要改变 Bearer token 路径的成功/失败状态与响应头。
- 更新测试辅助函数：Router 同时注入 `AuthState` 和 `session` 路由；保持旧 `app_with_token` / `app_with_token_and_limiter` 行为不变（使用 `test_auth_state()`）。

- [ ] **Step 3: 更新前端页面与脚本**

- `web/index.html`：替换 token 表单为账号密码登录表单 `#login-form`（默认 `value="admin"`、无 `UPLOAD_TOKEN` 文本、`method="post"`）；新增强制/主动改密面板 `#password-panel`/`#password-form`（当前密码、新密码、确认密码，首次强制时当前密码组隐藏）；保留 `#manager-panel`、`#image-grid`、工具栏、上传区域；顶栏提供 `#change-password-button`、`#logout-button`。
- `web/app.js`：
  - 移除 `TOKEN_KEY`/`sessionStorage`/`UPLOAD_TOKEN` 相关逻辑；使用 `csrfToken`、`mustChangePassword` 状态。
  - 页面加载 `GET /api/session`（same-origin Cookie）：200 时 if `must_change_password` 显示改密面板（隐藏当前密码组）否则显示管理面板并 `loadImages()`；401 显示登录面板。
  - `apiFetch` 对非安全的 `POST`/`DELETE` 自动带 `X-CSRF-Token`，不再带 `Authorization`；`401` 统一回到登录；`403` 解析 `password_change_required` 时切到强制改密面板。
  - 登录提交 `POST /api/session` JSON；改密提交 `POST /api/session/password` JSON（强制时 `current_password` 为空）；主动改密按钮显示当前密码组；退出 `DELETE /api/session` 后显示登录；上传/删除/刷新/搜索/复制链接保持原功能并适配会话。
  - 不引入内联脚本/样式/外部资源，所有动态文本用 `textContent`。
- `web/app.css`：补充登录/改密面板、隐藏当前密码组和按钮样式，保持响应式/无外链。

- [ ] **Step 4: 运行测试与本地冒烟**

Run: `cargo fmt --check && cargo clippy --bin img-server -- -D warnings && cargo test --bin img-server`
Expected: 全部 PASS（既有 61 个测试 + 新增测试）。

本地冒烟：启动临时目录的 `target/debug/img-server`（`UPLOAD_TOKEN=secret`、`RUST_IMG_SERVER_AUTH_FILE=<tmp>/auth.json`），用 `curl -c cookies -b cookies` 验证：
1. `POST /api/session` `{"username":"admin","password":""}` → 200 `must_change_password=true`；
2. 未改密时 `GET /api/images` 带 Cookie → 403 `password_change_required`；
3. `POST /api/session/password` 带 CSRF + `new_password=12345678` → 200 `must_change_password=false`；
4. 带 Cookie `GET /api/images` → 200；
5. Bearer token `POST /upload` → 200。

- [ ] **Step 5: 提交**

```bash
git add src/main.rs web/index.html web/app.css web/app.js
git commit -m "feat: Web 界面改为账号密码登录并兼容 token API"
```

---

### Task 4: 持久化目录配置、文档与最终验证

**Files:**
- Modify: `compose.yaml`、`compose.dev.yaml`、`.env.example`
- Modify: `README.md`、`docs/api.md`、`docs/design.md`、`docs/operations.md`、`AGENTS.md`

**Interfaces:**
- Consumes: 实现完成的 `AuthState`/会话接口/环境变量名。
- Produces: 生产 compose 状态目录 bind mount 与配置模板、用户/运维文档。

- [ ] **Step 1: 更新 compose 与 `.env.example`**

- `compose.yaml`：在现有 `uploads` bind mount 旁新增
  `- "${RUST_IMG_SERVER_STATE_DIR:-./data}:/opt/work/data"`；可选新增环境变量
  `RUST_IMG_SERVER_COOKIE_SECURE: "${RUST_IMG_SERVER_COOKIE_SECURE:-false}"`；
  保持无顶层 `volumes:`、无 `build:`。
- `compose.dev.yaml`：本地覆盖继续使用该挂载（必要时显式传入相同环境变量）。
- `.env.example`：新增 `RUST_IMG_SERVER_STATE_DIR=./data`（说明首次部署前 `mkdir -p` 并 `chown 1000:1000`）、`# RUST_IMG_SERVER_COOKIE_SECURE=false`、`# RUST_IMG_SERVER_AUTH_FILE=...`。

- [ ] **Step 2: 更新文档**

- `README.md`：
  - 配置表增加 `RUST_IMG_SERVER_AUTH_FILE`、`RUST_IMG_SERVER_COOKIE_SECURE`、`RUST_IMG_SERVER_STATE_DIR`；
  - Web 管理界面章节改为账号密码登录：默认账号 `admin`、初始密码为空、首次登录强制改密（8–128 字符）、退出登录；管理 API 同时支持 Cookie 会话与原有 Bearer token，现有业务调用方式不变；
  - 部署步骤增加 `sudo mkdir -p /srv/rust-img-server/data && sudo chown 1000:1000 ...`。
- `docs/api.md`：新增 `/api/session`、`POST /api/session`、`POST /api/session/password`、`DELETE /api/session` 的请求/响应/错误（400/401/403/429/500）、Cookie 属性、CSRF 要求；说明既有 `/upload`、`/api/images` 同时接受 Bearer token 或 Cookie 会话，Bearer 兼容行为不变。
- `docs/design.md`：记录 AuthState 文件（默认 `data/auth.json`、0600、原子写入、损坏 fail-fast）、Argon2id、内存会话 24h、CSRF/强制改密拦截、Cookie Secure 配置、登录限流、双鉴权顺序。
- `docs/operations.md`：增加状态目录权限/备份恢复（`data/` 与 `uploads/` 一起备份）、首次登录/强制改密、忘记密码重置（停止容器删除 `data/auth.json` 后初始空密码重启）、HTTPS 下设置 `RUST_IMG_SERVER_COOKIE_SECURE=true`、tx-gz 部署时需补挂载。
- `AGENTS.md`：补充账号状态/密码/会话/CSRF/强制改密/兼容 Bearer token 约定，状态目录不得放到 `uploads/`。

- [ ] **Step 3: 校验 compose 与最终测试**

Run:
```bash
docker compose -f compose.yaml config >/dev/null
docker compose -f compose.yaml -f compose.dev.yaml config >/dev/null
bash -n scripts/container_smoke_test.sh
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
git diff --check
```
Expected: 全部通过，无未跟踪临时文件/密钥。

- [ ] **Step 4: 提交**

```bash
git add compose.yaml compose.dev.yaml .env.example README.md docs/api.md docs/design.md docs/operations.md AGENTS.md
git commit -m "docs: 补充账号登录状态目录与运维说明"
```
