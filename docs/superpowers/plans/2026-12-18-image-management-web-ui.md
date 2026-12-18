# 图片管理 Web 界面实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在现有 `rust-img-server` 二进制内提供单页图片管理界面（浏览、复制链接、上传、删除），并新增受 `UPLOAD_TOKEN` 保护的图片列表/删除 API。

**Architecture:** 在 `src/main.rs` 中新增内嵌静态页面路由和管理 API；页面文件位于 `web/` 并通过 `include_str!` 编入二进制。列表/删除扫描 `uploads/` 目录，沿用现有 `UploadAuth` Bearer 鉴权；`POST /upload`、`GET /uploads/*path`、`/healthz`、`/readyz` 行为不变。

**Tech Stack:** Rust 2021、axum 0.3、hyper 0.14、tokio 1、内嵌原生 HTML/CSS/JS（无 Node 构建链、无新增 Cargo 依赖）。

**Spec:** `docs/superpowers/specs/2026-12-18-image-management-web-ui-design.md`

## Global Constraints

- 不新增 Cargo 依赖；保持单二进制，静态资源用 `include_str!("../web/...")` 内嵌。
- 不使用 `unwrap`/`expect` 处理请求路径错误；非法路径/输入返回 4xx，文件系统失败返回 500 或按契约 404。
- 管理 API 必须使用现有 `UploadAuth`：缺失或错误 Bearer token 返回 `401`，token 不进入 URL、日志或响应。
- 删除只允许 `uploads/` 下的普通图片文件；拒绝 `..`、编码穿越、绝对路径、目录和符号链接，非法或不存在统一返回 `404`；清理空日期子目录但不删除 `uploads/` 根目录。
- 静态响应带 `Content-Type`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-cache` 和 CSP：`default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'`。
- 前端只用同源相对路径和 `Authorization` 头；token 存 `sessionStorage`，收到 `401` 清空并回到登录状态；不使用外部 CDN/字体。
- 完成门槛：`cargo fmt --check`、`cargo clippy --bin img-server -- -D warnings`、`cargo test --bin img-server` 全绿。

## Review Focus

- `uploads/` 中非图片文件、符号链接和目录不能被列出或误删；指向 `uploads/` 外部的符号链接不能导致宿主机文件被删除（列表/删除测试）。
- 删除路径对 `..`、`%2e%2e`、`/etc/passwd`、空路径、目录路径均返回 `404`，且既有上传/读取行为不变（删除测试）。
- `uploads/` 目录不存在时列表返回空列表而不是 500（`list_images_in` 测试）。
- 管理 API 无 token、错误 token、非 Bearer scheme 返回 `401`，不泄露列表或执行删除（路由测试）。
- 前端在 401 时清除 token 并显示登录；复制链接使用当前 origin；页面不含外部资源或违反 CSP 的内联脚本/样式（静态资源测试 + 手动检查）。

---

### Task 1: 静态页面路由与 `web/` 最小骨架

**Files:**
- Create: `web/index.html`、`web/app.css`、`web/app.js`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: 现有 `Unauthorized`、`Response`/`Body`/`HeaderValue`。
- Produces:
  - 常量 `INDEX_HTML`、`APP_CSS`、`APP_JS`（`include_str!("../web/...")`）
  - `fn static_response(content_type: &'static str, body: &'static str) -> Response<Body>`
  - `async fn index_html() -> Response<Body>`、`async fn app_css() -> Response<Body>`、`async fn app_js() -> Response<Body>`
  - 路由 `GET /`、`GET /assets/app.css`、`GET /assets/app.js`

- [ ] **Step 1: 写失败测试**

在 `src/main.rs` 的 `tests` 模块新增：

```rust
#[tokio::test]
async fn index_serves_embedded_html_with_security_headers() {
    let request = Request::builder().method("GET").uri("/").body(Body::empty()).unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(header::CONTENT_TYPE).unwrap(), "text/html; charset=utf-8");
    let csp = response.headers().get("content-security-policy").unwrap().to_str().unwrap();
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("script-src 'self'"));
    let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("/assets/app.js"));
    assert!(html.contains("/assets/app.css"));
}

#[tokio::test]
async fn static_assets_serve_css_and_js() {
    let css = Request::builder().method("GET").uri("/assets/app.css").body(Body::empty()).unwrap();
    let response = app_with_token("secret").oneshot(css).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(header::CONTENT_TYPE).unwrap(), "text/css; charset=utf-8");
    assert_eq!(response.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");

    let js = Request::builder().method("GET").uri("/assets/app.js").body(Body::empty()).unwrap();
    let response = app_with_token("secret").oneshot(js).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(header::CONTENT_TYPE).unwrap(), "application/javascript; charset=utf-8");
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --bin img-server index_serves_embedded_html_with_security_headers`
Expected: FAIL（路由或 `web/` 文件不存在，编译/404 失败）

- [ ] **Step 3: 创建最小 `web/` 文件并实现静态路由**

创建 `web/index.html`（含 `<link rel="stylesheet" href="/assets/app.css">` 和 `<script src="/assets/app.js" defer></script>` 的最小页面），以及占位的 `web/app.css`、`web/app.js`。在 `src/main.rs`：

- 声明 `INDEX_HTML` / `APP_CSS` / `APP_JS` 常量。
- 实现 `static_response`：设置 `Content-Type`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-cache`、`content-security-policy`（header 名称用 `HeaderName::from_static`）。
- 添加 `index_html` / `app_css` / `app_js` handler，并在 `main` 和测试辅助函数 `app_with_token_and_limiter` 注册三个 GET 路由。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --bin img-server static`
Expected: `index_serves_embedded_html_with_security_headers`、`static_assets_serve_css_and_js` 均 PASS。

- [ ] **Step 5: 提交**

```bash
git add src/main.rs web/index.html web/app.css web/app.js
git commit -m "feat: 添加内嵌静态页面路由"
```

---

### Task 2: 受保护的图片列表 API

**Files:**
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `UploadAuth`、`TokenConfig` 测试辅助函数；`tokio::fs`。
- Produces:
  - `struct ImageItem { path: String, uri: String, size: u64, modified: u64 }`（`Debug, Serialize`）
  - `struct ImageListResp { items: Vec<ImageItem> }`（`Debug, Serialize`）
  - `async fn list_images_in(root: &std::path::Path) -> Result<Vec<ImageItem>, StatusCode>`
  - `async fn list_images(_auth: UploadAuth) -> Result<Json<ImageListResp>, StatusCode>`
  - 路由 `GET /api/images`

- [ ] **Step 1: 写失败测试**

在 `src/main.rs` 的 `tests` 模块新增（使用独立临时目录，避免依赖工作区 `uploads/`）：

```rust
#[tokio::test]
async fn list_images_requires_auth() {
    let request = Request::builder().method("GET").uri("/api/images").body(Body::empty()).unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let request = Request::builder()
        .method("GET")
        .uri("/api/images")
        .header(header::AUTHORIZATION, "Bearer wrong")
        .body(Body::empty())
        .unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let request = Request::builder()
        .method("GET")
        .uri("/api/images")
        .header(header::AUTHORIZATION, "Basic secret")
        .body(Body::empty())
        .unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_images_returns_supported_images_sorted_and_ignores_others() {
    let dir = std::env::temp_dir().join(format!("img-server-list-{}", Uuid::new_v4()));
    fs::create_dir_all(dir.join("2026/12/18")).await.unwrap();
    fs::write(dir.join("2026/12/18/old.png"), b"a").await.unwrap();
    fs::write(dir.join("2026/12/18/new.jpg"), b"bb").await.unwrap();
    fs::write(dir.join("2026/12/18/note.txt"), b"ignored").await.unwrap();

    let items = list_images_in(&dir).await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), vec!["2026/12/18/new.jpg", "2026/12/18/old.png"]);
    assert_eq!(items[0].uri, "/uploads/2026/12/18/new.jpg");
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
```

（排序断言按修改时间倒序；如文件系统时间戳相同可先设置不同内容长度或使用 `path` 顺序兜底，测试中通过分别写入后设置不同 mtime 保证确定性。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --bin img-server list_images`
Expected: FAIL（路由/函数不存在）

- [ ] **Step 3: 实现列表 API**

在 `src/main.rs`：
- 定义 `ImageItem`、`ImageListResp`。
- 实现 `list_images_in(root)`：用异步栈扫描目录，忽略符号链接与非图片扩展名（png/webp/jpg/jpeg/gif，大小写不敏感）；相对路径用 `/` 拼接；`metadata` 读取 `size` 与 `modified`（Unix 秒，失败 0）；按 `(modified 降序, path 升序)` 排序；根目录不存在返回 `Ok(vec![])`；其他读目录/元数据错误返回 `Err(StatusCode::INTERNAL_SERVER_ERROR)`。
- 实现 `list_images(_auth: UploadAuth)` 返回 `Json(ImageListResp{items: list_images_in(Path::new("uploads")).await?})`。
- 在 `main` 和测试辅助 Router 注册 `.route("/api/images", get(list_images))`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --bin img-server list_images`
Expected: 三个列表测试 PASS。

- [ ] **Step 5: 提交**

```bash
git add src/main.rs
git commit -m "feat: 添加受保护的图片列表 API"
```

---

### Task 3: 受保护的删除图片 API 与共享路径校验

**Files:**
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `UploadAuth`、`get`/`delete` 路由、`std::path::{Path, PathBuf}`。
- Produces:
  - `fn sanitize_upload_path(path: &str) -> Option<PathBuf>`（供 `serve_image` 和删除复用；保持原 `serve_image` 拒绝语义）
  - `async fn delete_image_in(root: &std::path::Path, path: &str) -> Result<(), StatusCode>`
  - `async fn delete_image(_auth: UploadAuth, Path(path): Path<String>) -> Result<StatusCode, StatusCode>`（成功 `204 No Content`）
  - 路由 `DELETE /api/images/*path`

- [ ] **Step 1: 写失败测试**

新增测试（临时目录用例，确保不触碰仓库文件）：

```rust
#[tokio::test]
async fn delete_image_requires_auth() {
    let request = Request::builder().method("DELETE").uri("/api/images/a.png").body(Body::empty()).unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let request = Request::builder()
        .method("DELETE")
        .uri("/api/images/a.png")
        .header(header::AUTHORIZATION, "Bearer wrong")
        .body(Body::empty())
        .unwrap();
    let response = app_with_token("secret").oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[cfg(unix)]
#[tokio::test]
async fn delete_image_in_rejects_symlinks_without_touching_target() {
    let dir = std::env::temp_dir().join(format!("img-server-del-link-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).await.unwrap();
    let outside = dir.with_extension("outside.png");
    fs::write(&outside, b"keep").await.unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();

    assert_eq!(delete_image_in(&dir, "link.png").await.unwrap_err(), StatusCode::NOT_FOUND);
    assert!(outside.exists());
    assert!(dir.join("link.png").exists());
    let _ = fs::remove_file(&outside).await;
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
    assert_eq!(delete_image_in(&dir, "2026/12/18/a.png").await.unwrap_err(), StatusCode::NOT_FOUND);
    let _ = fs::remove_dir_all(&dir).await;
}

#[tokio::test]
async fn delete_image_in_rejects_traversal_and_directories() {
    let dir = std::env::temp_dir().join(format!("img-server-del-guard-{}", Uuid::new_v4()));
    fs::create_dir_all(dir.join("sub")).await.unwrap();
    let outside = dir.with_extension("outside");
    fs::write(&outside, b"keep").await.unwrap();
    assert_eq!(delete_image_in(&dir, "../outside.png").await.unwrap_err(), StatusCode::NOT_FOUND);
    assert_eq!(delete_image_in(&dir, "sub").await.unwrap_err(), StatusCode::NOT_FOUND);
    assert!(outside.exists());
    let _ = fs::remove_dir_all(&dir).await;
    let _ = fs::remove_file(&outside).await;
}

#[tokio::test]
async fn delete_route_handles_valid_request_and_encoded_traversal() {
    let dir_name = format!("test-{}", Uuid::new_v4());
    fs::create_dir_all(Path::new("uploads").join(&dir_name)).await.unwrap();
    let rel = format!("{}/a.png", dir_name);
    fs::write(Path::new("uploads").join(&rel), b"x").await.unwrap();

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
    let _ = fs::remove_dir_all(Path::new("uploads").join(&dir_name)).await;
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --bin img-server delete`
Expected: FAIL（路由/函数不存在）

- [ ] **Step 3: 实现共享路径校验和删除 API**

- 抽出 `sanitize_upload_path`：保留 `path.contains("..")` 检查；`trim_start_matches('/')` 后拒绝空路径和 `ParentDir`/`RootDir`/`Prefix` 组件；`serve_image` 改用它并保持返回 `404` 行为不变。
- 实现 `delete_image_in`：
  - `sanitize_upload_path(path).ok_or(NOT_FOUND)?`；拼接 `root.join(relative)`；
  - 用 `tokio::fs::symlink_metadata` 检查 `file_type().is_file()`（符号链接/目录均 `NOT_FOUND`）；
  - 校验扩展名为支持图片类型（与列表一致），否则 `NOT_FOUND`；
  - `tokio::fs::remove_file`，失败映射 `INTERNAL_SERVER_ERROR`（不存在已在 metadata 返回 404）；
  - 循环尝试删除空父目录，直到 `root` 为止，**不删除 root 本身**。
- `delete_image` 调用 `delete_image_in(Path::new("uploads"), &path)` 并返回 `StatusCode::NO_CONTENT`。
- 导入 `routing::delete`；在 `main` 和测试辅助 Router 注册 `.route("/api/images/*path", delete(delete_image))`。

- [ ] **Step 4: 运行测试确认通过**

Run: `cargo test --bin img-server delete`
Expected: 删除测试全部 PASS；再跑一次既有 `uploads_route_rejects_encoded_traversal` 确保重构无回归。

- [ ] **Step 5: 提交**

```bash
git add src/main.rs
git commit -m "feat: 添加受保护的图片删除 API"
```

---

### Task 4: 完整管理前端与文档

**Files:**
- Modify: `web/index.html`、`web/app.css`、`web/app.js`
- Modify: `docs/api.md`、`docs/design.md`、`README.md`、`AGENTS.md`

**Interfaces:**
- Consumes: `GET /`、`GET /assets/app.css`、`GET /assets/app.js`、`GET /api/images`、`DELETE /api/images/*path`、既有 `POST /upload`、`GET /uploads/*path`。
- Produces: 可用的图片管理页面与文档。

- [ ] **Step 1: 扩展静态资源测试（失败）**

更新 `index_serves_embedded_html_with_security_headers` 断言页面包含 `id="image-grid"`、`id="token-form"`、`id="upload-input"`，并新增 `static_assets_have_no_inline_script_or_external_cdn` 断言 HTML 不含 `onclick=`、`<script>` 内联脚本且资源不含 `http://`/`https://` 外链；Run: `cargo test --bin img-server static`，Expected: FAIL。

- [ ] **Step 2: 实现 `web/index.html`、`web/app.css`、`web/app.js`**

- HTML：系统字体、标题、token 表单（输入框 + 连接/退出按钮）、顶部工具栏（刷新按钮、搜索框、上传按钮）、拖拽上传区、图片网格容器 `#image-grid`、空/加载/提示区域；通过 `defer` 引用 `/assets/app.js`；所有交互事件由 JS 绑定，不写内联 `onclick`。
- CSS：响应式卡片网格、缩略图、按钮、拖拽高亮、移动端单列、暗色/浅色变量，纯本地样式无外链。
- JS：
  - token 存 `sessionStorage`（键 `img-server-token`）；未设置时显示 token 表单，提交后加载列表。
  - `apiFetch` 统一附带 `Authorization: Bearer <token>`；请求返回 401 时清除 token、隐藏列表、显示登录表单和提示。
  - `loadImages()` 调用 `GET /api/images`，按服务端顺序渲染卡片：缩略图 `<img src="/uploads/{encoded uri}">`、相对路径、格式化大小/时间、新窗口打开、复制绝对 URL（`navigator.clipboard` + 降级提示）、删除按钮（`confirm()` 后 `DELETE /api/images/<path>`，成功后移除卡片/刷新）。
  - 上传：选择文件或拖拽多文件，过滤类型（png/webp/jpg/jpeg/gif）与大小 ≤ 7 MiB，逐个用 `FileReader.readAsDataURL` 构造 `{"base64_img": dataUrl}` `POST /upload`，更新进度/结果并刷新列表；单文件失败显示错误但继续后续文件。
  - 搜索框前端按路径过滤；空状态和错误提示；URL 编码路径每段用 `encodeURIComponent` 拼接，避免特殊字符破坏请求。
  - 不使用 `eval`/`innerHTML` 注入服务端路径（用 `textContent` 和 DOM API 构建卡片）。

- [ ] **Step 3: 验证前端与静态测试**

Run:
```bash
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
```
Expected: 全部 PASS（含新增静态测试和既有 47+ 测试）。
若本机有 `node`，运行 `node --check web/app.js` 确认语法。

Run 本地冒烟（在临时目录启动编译产物，避免污染工作区 `uploads/`）：
```bash
work=$(mktemp -d)
cd "$work"
UPLOAD_TOKEN=secret "$OLDPWD/target/debug/img-server" &
pid=$!
sleep 1
curl -fsS http://127.0.0.1:3000/ | grep -q 'id="image-grid"'
curl -fsS -H 'Authorization: Bearer secret' http://127.0.0.1:3000/api/images
curl -fsS http://127.0.0.1:3000/assets/app.js >/dev/null
kill "$pid"
```
Expected: 均成功返回，最后清理临时目录。

- [ ] **Step 4: 更新文档**

- `README.md`：说明浏览器访问 `/` 的 Web 管理界面（输入 `UPLOAD_TOKEN` 后可浏览/复制/上传/删除），列出新增管理 API 权限。
- `docs/api.md`：补充 `GET /api/images`、`DELETE /api/images/*path`、`/` 静态页面及响应示例/错误码。
- `docs/design.md`：补充内嵌 Web 界面、目录扫描、符号链接/路径安全与 CSP 设计。
- `AGENTS.md`：项目概览补充 `web/` 目录与 `/` 管理界面，安全约定补充管理 API 鉴权、删除拒绝符号链接、静态 CSP 约束。

- [ ] **Step 5: 最终验证与提交**

Run: `cargo fmt --check && cargo clippy --bin img-server -- -D warnings && cargo test --bin img-server && git diff --check`
Expected: 全部通过，无未跟踪临时文件。

```bash
git add web/index.html web/app.css web/app.js src/main.rs README.md docs/api.md docs/design.md AGENTS.md
git commit -m "feat: 添加图片管理 Web 界面"
```
