# SQLite 分页、缩略图与原图 WebP 协商实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用 SQLite 元数据索引实现分页/搜索，管理页使用服务端缩略图，并在原图 `/uploads/*path` 上对支持 WebP 的客户端返回懒生成缓存的 WebP。

**Architecture:** `MediaStore` 持有 SQLite 连接、uploads/缩略图/webp 目录和转换信号量，启动时对账 `uploads/`；`GET /api/images` 走 SQLite `LIMIT/OFFSET` 与搜索；新增 `GET /thumbnails/*path`；`GET /uploads/*path` 保留原图语义并按 `Accept` 协商 WebP。转换使用 `image`（解码/缩放/JPEG 编码）与 `webp`（有损 WebP 编码，libwebp），通过 `spawn_blocking` + 有限并发执行，缓存文件放 `data/`。

**Tech Stack:** Rust 2021、axum 0.3、tokio 1、`rusqlite = { version = "0.44", features = ["bundled"] }`、`image = { version = "0.25", default-features = false, features = ["png","jpeg","gif","webp"] }`、`webp = "0.3"`、既有 argon2 认证体系。

**Spec:** `docs/superpowers/specs/2026-12-18-sqlite-pagination-webp-design.md`

## Global Constraints

- 原图 `GET /uploads/*path` 对不带显式 `image/webp` 的客户端保持原始字节、Content-Type 和现有行为；所有原图图片响应加 `Vary: Accept`。
- `/thumbnails/*path` 使用现有 `ApiAuth`（Cookie 会话或 Bearer token），不得开放未鉴权访问；`/api/images` 仍使用 `ApiAuth`。
- SQLite 文件/缓存目录位于 `data/`（现有 `/opt/work/data` bind mount），不得放入公开 `uploads/`；默认 `data/images.db`、`data/thumbnails`、`data/webp`，可通过环境变量覆盖。
- 数据对账忽略符号链接、非图片、非法路径；原图/缩略图/WebP 路径校验沿用 `sanitize_upload_path` 并拒绝祖先符号链接。删除原图同时清理缩略图与 WebP 缓存和 SQLite 行。
- 图片转换在 `spawn_blocking` 中执行且总并发不超过 2；转换或缓存写失败时回退原图/返回错误，不阻断原图读取。
- 完成门槛：`cargo fmt --check`、`cargo clippy --bin img-server -- -D warnings`、`cargo test --bin img-server`、`python3 scripts/e2e_test.py --build` 全绿；Dockerfile 增加跨架构 C 编译工具（rusqlite bundled/libwebp）配置且本地 `cargo check --target aarch64-unknown-linux-gnu` 尽量验证。

## Review Focus

- 无分页/搜索参数的 `GET /api/images` 仍返回全部图片（兼容旧调用）；带 `page`/`page_size`/`q` 时正确分页/过滤且 total/total_pages 正确，`page`/`page_size` 越界被夹紧/处理。
- 新上传立即出现在列表，删除立即从列表消失且缓存文件被清理；启动对账能补录既有 `uploads/` 文件并移除已不存在的记录；损坏/不可用数据库启动失败或明确报错。
- `/thumbnails/*path` 未鉴权/错 token 返回 401；缩略图实际为 JPEG 且尺寸不超过 480px；源图 mtime 更新后缓存重建；符号链接/路径穿越返回 404。
- `/uploads/*path` 对 `Accept: image/webp` 返回 `image/webp` 且 `Vary: Accept`；对无 Accept/`*/*`/`image/webp;q=0` 返回原图原始字节和原 Content-Type；源 webp 原样返回；gif 不转换；WebP 生成失败/缓存目录不可写时回退原图。
- 管理页请求带 `page`/`page_size`/`q`，每次只渲染当前页，默认 24 张；缩略图懒加载且失败回退原图；分页按钮/搜索重置页码/删除后页数边界正确。

---

### Task 1: 依赖、SQLite 索引与分页 API

**Files:**
- Modify: `Cargo.toml`、`Cargo.lock`、`Dockerfile`
- Modify: `src/main.rs`

**Interfaces:**
- `struct MediaStore { uploads_root: Arc<PathBuf>, db: Arc<std::sync::Mutex<rusqlite::Connection>>, thumb_dir: Arc<PathBuf>, webp_dir: Arc<PathBuf>, transform_semaphore: Arc<tokio::sync::Semaphore> }`
- `MediaStore::open(uploads_root, db_path, thumb_dir, webp_dir) -> Result<Self,String>`（建目录/表/索引、WAL、0600 db、启动对账）
- `MediaStore::in_memory(uploads_root, thumb_dir, webp_dir) -> Result<Self,String>`（测试用）
- `MediaStore::query_images(&self, page: Option<u32>, page_size: Option<u32>, query: Option<&str>) -> Result<ImageListResp,String>`
- `MediaStore::index_relative(&self, relative: &str) -> Result<(),String>` / `remove_relative(&self, relative)`（索引/删除）
- `ImageItem { path, uri, thumbnail_uri, size, modified }`；`ImageListResp { items, total, page, page_size, total_pages }`
- `list_images` 解析 `Query<ImageListQuery{page,page_size,q}>`，无参数/空 q 保持全量兼容。

- [ ] **Step 1: 写失败测试**：`sqlite_index_reconciles_and_ignores_invalid_files`、`image_pagination_and_search_return_expected_slices`、`image_list_without_query_keeps_full_list`、`upload_and_delete_update_sqlite_index`（使用临时 uploads/db/thumb/webp 目录）；运行确认失败。
- [ ] **Step 2:** 添加依赖并实现 `MediaStore`、数据库表/索引/对账、分页/搜索 SQL（`LIKE` 转义）、upload/delete 同步索引；测试 helper 注入默认测试 store（`uploads` 根 + 临时缓存/内存 db）。
- [ ] **Step 3: 运行测试确认通过**，提交 `feat: 引入 SQLite 图片索引与分页查询`。

### Task 2: 缩略图与 WebP 原图协商

**Files:**
- Modify: `src/main.rs`、`Dockerfile`

**Interfaces:**
- `async fn thumbnail_image(Extension(store), _auth: ApiAuth, Path(path)) -> Response<Body>`，路由 `GET /thumbnails/*path`
- `async fn serve_image(Extension(store), Path(path), headers: HeaderMap) -> Response<Body>` 增加 Accept 协商；helper `fn accepts_webp(headers)->bool`
- `MediaStore::thumbnail_for(&self, relative, source_meta) -> Result<PathBuf,...>` 与 `MediaStore::webp_for(&self, relative, source_meta) -> Result<PathBuf,...>`，JPEG 缩略图最长边 480 quality 75，WebP quality 80；原子写缓存并清理旧缓存。

- [ ] **Step 1: 写失败测试**：`thumbnail_requires_auth_and_is_cached_as_jpeg`、`thumbnail_cache_refreshes_when_source_changes`、`original_respects_accept_webp_and_vary_header`（Accept webp 返回 `image/webp`，无 Accept/`*/*`/`q=0` 返回原 png 字节，gif 保持原样，源 webp 原样）、`delete_removes_thumbnail_and_webp_caches`；测试使用最小合法 PNG 字节与固定临时目录。
- [ ] **Step 2:** 实现缩略图/WebP 转换缓存与信号量、路由、Accept 解析、Vary 头、删除清理；更新 Dockerfile 交叉编译 C 依赖环境变量（`CC_aarch64_unknown_linux_gnu`/`AR_aarch64_unknown_linux_gnu` 等）。
- [ ] **Step 3: 运行测试确认通过**，提交 `feat: 增加服务端缩略图与原图 WebP 协商`。

### Task 3: 前端分页/缩略图、E2E 与文档

**Files:**
- Modify: `web/index.html`、`web/app.css`、`web/app.js`
- Modify: `scripts/e2e_test.py`
- Modify: `README.md`、`docs/api.md`、`docs/design.md`、`docs/operations.md`、`AGENTS.md`

**Interfaces:**
- 前端 `page=1, pageSize=24, query=""` 状态；`GET /api/images?page=&page_size=&q=`；分页控件 `#pagination`、上一页/下一页/页码/每页数量、搜索 250ms 防抖并重置第一页；卡片 `<img src="/thumbnails/...">` 懒加载，error 回退 `/uploads/...`；删除/上传后刷新当前页并修正越界页。

- [ ] **Step 1: 扩展 E2E**：登录改密后创建多于 2 页图片（或使用 25 张），验证 `page_size=24` 返回 24 条、分页第二页、搜索 q、响应含 thumbnail_uri；验证缩略图需认证、返回 JPEG、`Accept: image/webp` 返回 WebP 且 `Vary: Accept`、普通请求返回原图字节；`q=0` 回退原图。
- [ ] **Step 2:** 更新前端分页/缩略图/防抖搜索及 CSS/HTML；更新 API/设计/运维/README/AGENTS 文档（环境变量、SQLite、缩略图、WebP 兼容说明）。
- [ ] **Step 3: 全量验证**：`cargo fmt --check && cargo clippy --bin img-server -- -D warnings && cargo test --bin img-server && python3 scripts/e2e_test.py --build`，`node --check web/app.js`，`docker compose config`；提交 `feat: 管理界面上线分页与缩略图`、`docs: 补充 SQLite 分页与 WebP 说明`（可合并提交）。
