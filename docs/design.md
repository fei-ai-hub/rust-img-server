# rust-img-server 设计

## 概览

`rust-img-server` 是一个单进程、模块化的 Rust/axum 0.3 图片服务：

- `POST /api/v2/images`：校验 API Key/管理员会话后接收原始二进制图片（`Content-Type` + body ≤ 7 MiB），校验格式/宽高并写入 `uploads/YYYY/MM/DD/<id>.<ext>`，同步写入 SQLite 索引，返回 `201` 与 `id`/`url: /i/{id}` 等元数据。
- `GET /i/{id}`：公开无扩展名统一入口；按源图 MIME 与 `Accept` 返回 `302` 到带后缀 URL（`Cache-Control: no-store`、无 `Vary`）。带后缀 `GET /i/{id}.{ext}` 返回原图或懒生成缓存 WebP，公开缓存 1 天且无 `Vary`，便于 CDN 按 URL 缓存（WebP 通过 `302 → /i/{id}.webp` 走 CDN）。
- `GET /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`：受鉴权保护的新版分页/搜索、删除与 JPEG 缩略图接口；临时迁移接口 `GET /api/v2/images/resolve?path=...` 仅查 SQLite（`images.path` + 临时别名表）把旧 `/uploads/*` 路径解析为新 `/i/{id}` 及带后缀链接，不扫描磁盘，迁移完成后与旧接口一起移除。
- `/api/v2/api-keys`（`GET` 列表、`POST` 创建、`POST /api/v2/api-keys/{id}/revoke`、`DELETE /api/v2/api-keys/{id}`）：仅管理员会话 + CSRF 可管理的 API Key 生命周期接口。
- 旧接口迁移期保留：`POST /api/upload` 与 `POST /upload`（base64 JSON）、`GET /uploads/*path`（降级为固定返回原图，不做 WebP 协商）、`GET /api/thumbnail?path=...`、`GET /api/images`（额外返回 `id`/`url` 映射）、`DELETE /api/images/*path`；旧保护接口只接受管理员会话 Cookie，拒绝 `Authorization`/API Key。
- `GET /healthz`、`GET /readyz`：供 Compose healthcheck 和负载均衡探活。
- `GET /`、`GET /assets/app.css`、`GET /assets/app.js`：内嵌的图片管理 Web 界面静态资源。
- `GET /api/images`、`DELETE /api/images/*path`：旧版受保护列表/删除接口（迁移期保留，列表新增 `id`/`url` 映射，数据来自 SQLite 索引）。
- `GET /api/session`、`POST /api/session`、`POST /api/session/password`、`DELETE /api/session`：账号密码登录、强制改密/主动改密、查询会话与登出。

源码按职责拆分在 `src/`：`main.rs`（启动、配置与路由组装）、`http.rs`（响应辅助、静态资源与缓存层）、`auth.rs`（账号、密码、会话、CSRF、API Key/会话鉴权）、`api_keys.rs`（API Key 存储、哈希、过期/撤销与最近使用时间）、`media.rs`（SQLite 索引、`MediaStore`、缩略图/WebP 缓存）、`uploads.rs`（上传限制与处理）、`public_images.rs`（`/i/*` 与旧 `/uploads/*` 输出）、`api.rs`（管理 API 与路由）；单元测试位于各模块 `#[cfg(test)] mod tests`，共享测试夹具在 `test_support.rs`。

## 架构

```text
HTTP 请求
  │
  ├── /, /assets/*             → 无鉴权，返回内嵌 HTML/CSS/JS 管理界面
  ├── /healthz, /readyz        → 无鉴权，返回 JSON 状态
  ├── /api/session*            → 账号密码登录/会话/改密/登出
  ├── /api/v2/images           → GET 分页/搜索；POST 二进制上传（校验/限流）→ 落盘 + SQLite
  ├── /api/v2/images/resolve   → GET 临时旧路径解析（仅 SQLite images/别名 → /i/{id}）
  ├── /api/v2/images/:id       → DELETE 删除原图/索引/缓存
  ├── /api/v2/images/:id/thumbnail → GET 受保护 480px JPEG 缩略图
  ├── /api/images*             → 旧版列表/删除（迁移期保留，管理员 Cookie，拒绝 API Key）
  ├── /api/thumbnail?path=...  → 旧版缩略图（迁移期保留，管理员 Cookie）
  ├── /api/upload, /upload     → 旧版 base64 JSON 上传（迁移期保留，管理员 Cookie）
  ├── /thumbnail               → 旧 307 兼容跳转
  ├── /i/{id}                  → 无扩展名统一入口 → 302 到 /i/{id}.{ext}（no-store）
  ├── /i/{id}.{ext}            → 带后缀格式输出（webp/png/jpg/jpeg/gif，公开缓存 1 天）
  └── /uploads/*path           → 旧公开路径（迁移期保留，仅原图字节）
```

API 路由统一通过 `api_router()` 嵌套在 `/api` 下，并由 `MapResponseLayer` 强制所有响应（含错误响应）写入 `Cache-Control: private, no-store`；这保证动态/受保护接口在接入 CDN 时按统一路径分类绕过缓存。完整 CDN 规则见 [docs/cdn.md](cdn.md)。

依赖刻意保持旧版本兼容：`axum 0.3`、`hyper 0.14`、`base64 0.13`、`uuid 0.8`、`tokio 1`；新增 `rusqlite`（bundled SQLite）、`image`（png/jpeg/gif/webp 编解码）与 `webp`（libwebp 编码）。新增代码需遵循 axum 0.3 的 `FromRequest`/`RequestParts`/`AddExtensionLayer` API，不要照搬后续版本的 `State` 写法。

## 鉴权

- 启动不再读取或校验任何静态上传 token 或 token 环境变量。
- `ApiAuth` 用于新 v2 业务接口（`/api/v2/images*`、v2 缩略图、临时解析接口）：请求存在 `Authorization` 头时只接受 `Bearer <API Key>`，通过 `ApiKeyStore::authenticate` 接受未过期且未撤销的有效 Key，不匹配或格式错误返回 `401` 并带 `WWW-Authenticate: Bearer`，不回退 Cookie；否则校验 `img_server_session` Cookie 会话，必须是已改密会话且非安全方法带正确 `X-CSRF-Token`。
- 旧保护接口（`POST /api/upload`、`/upload`、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail?path=...`）与 API Key 管理接口（`/api/v2/api-keys*`）统一使用 `AdminSession`：仅接受管理员会话 Cookie（拒绝任何 `Authorization` 头与 `must_change_password=true`，非安全方法校验 CSRF）；因此 API Key 不能访问旧接口或管理 Key。
- `GET /i/{id}`、`GET /i/{id}.{ext}`、`GET /uploads/*path`、`/`、`/assets/*`、`/healthz`、`/readyz` 不挂鉴权；`/healthz`、`/readyz` 响应 `Cache-Control: no-store`。

## 上传流程与资源限制

1. `UploadPermit` 在读取 body 前获取并发许可（`MAX_CONCURRENT_UPLOADS = 8`）；最多排队 `UPLOAD_QUEUE_TIMEOUT = 2s`，超时返回 `429` + `Retry-After: 1`，许可随 future drop 自动释放。
2. `UploadBody` 先检查 `Content-Length`，再以流式计数兜底，限制请求体 `MAX_UPLOAD_BODY_BYTES = 10 MiB`，超限返回 `413`；`read_limited` 附带 `MAX_UPLOAD_READ_TIME = 30s` 超时，超时返回 `408`。
3. 旧上传（`/api/upload`、`/upload`）解析 JSON base64 data URL，仅支持 png/webp/jpg/jpeg/gif，非法返回 `400`，解码后 ≤ 7 MiB。
4. 新上传（`POST /api/v2/images`）直接读取原始二进制 body；`Content-Type` 仅允许 `image/png`、`image/jpeg`（含 `image/jpg`）、`image/webp`、`image/gif`，缺失/不支持返回 `415`；body 超过 `MAX_IMAGE_BYTES = 7 MiB` 返回 `413`；校验实际图片格式与声明一致、可解码且宽高非 0，否则返回 `400`。
5. 按服务器本地时区生成 `YYYY/MM/DD` 日期目录（统一使用 `/`）并写入文件；新上传文件名为 `<id>.<ext>`，旧上传保持 `<uuid>.<ext>`。落盘/建目录失败返回 `500` 并写 stderr；新上传索引失败时尝试删除已写文件。
6. 旧上传返回 `{"uri":"/uploads/YYYY/MM/DD/<uuid>.<ext>"}`；新上传返回 `201` 及 `ImageV2Item`（`id`、`url: /i/{id}`、`thumbnail_url`、`path`、`legacy_uri`、`content_type`、`size`、`width`、`height`、`created_at`）。

请求路径上禁止 `unwrap`/`expect`，避免恶意输入导致进程 panic。

## 元数据存储与索引

- `MediaStore` 持有 `uploads/` 根目录、SQLite 连接（`Arc<Mutex<Connection>>`）、缩略图目录、WebP 缓存目录和转换信号量（`Semaphore(2)`），通过 `AddExtensionLayer` 注入相关 handler。
- 默认路径：`data/images.db`、`data/thumbnails/`、`data/webp/`，均在现有 `/opt/work/data` bind mount 下；可用 `RUST_IMG_SERVER_DB_FILE`、`RUST_IMG_SERVER_THUMB_DIR`、`RUST_IMG_SERVER_WEBP_DIR` 覆盖。DB 目录/缓存目录启动时创建，Unix 上 DB 文件权限 `0600`；数据库启用 WAL 与 `synchronous=NORMAL`、`busy_timeout=5s`。
- 表 `images(path TEXT PRIMARY KEY, size INTEGER, modified INTEGER, format TEXT, id TEXT UNIQUE, mime TEXT, width INTEGER, height INTEGER)` 与索引 `idx_images_order(modified DESC, path ASC)`、`idx_images_id(id)`；`path` 为相对 `uploads/` 的统一 `/` 路径。已有库启动时通过 `PRAGMA table_info(images)` 增量加列并创建唯一索引。
- 临时表 `legacy_image_aliases(legacy_path TEXT PRIMARY KEY, image_id TEXT NOT NULL)` + `idx_legacy_image_aliases_image_id(image_id)` 由启动时增量创建，仅服务临时 `GET /api/v2/images/resolve`：先查 `images.path`，再通过别名关联 `images.id`；不扫描磁盘、不对未入 SQLite 的文件兜底。删除图片或启动对账时删除无对应 `images.id` 的别名；后续移除临时接口时一并删除该表和代码。
- 启动时扫描 `uploads/` 增量对账：忽略符号链接、非支持图片、非法路径，补齐缺失的 `id`（标准旧 UUID 文件名去连字符，其他文件名生成随机 32 位 hex UUID，冲突时重新生成）、MIME 和宽高，插入/更新变化项并删除已不存在记录。旧上传/新上传成功落盘后写入完整索引；删除成功删除文件后清理索引行与缩略图/WebP 缓存。
- 旧 `GET /api/images` 带 `page`/`page_size`/`q` 时执行 SQL 分页和路径搜索，不带参数时走旧的全量查询；响应项新增 `id`、`url` 映射字段并保留 `path`/`uri`/`thumbnail_uri`。新 `GET /api/v2/images` 固定分页/搜索（默认每页 24、最大 100），`q` 同时匹配 `path` 或 `id`。
- 元数据接口失败返回 `500`；启动阶段无法创建/打开/初始化 DB 或目录时 stderr 报错并以退出码 1 终止。

## API Key 管理与存储

- 状态文件默认 `data/api_keys.json`（可用 `RUST_IMG_SERVER_API_KEYS_FILE` 覆盖），位于 `/opt/work/data` 内，Unix 权限 `0600`，与 `auth.json` 一样采用同目录临时文件 + rename 原子写入；文件缺失为空，JSON/字段非法启动失败。
- JSON 保存 `keys` 数组：`id`（32 位 hex）、`name`（trim 后 1–64 字符）、`prefix`（`ris_` + 前 8 位 hex）、`key_hash`（完整明文 Key 的 SHA-256 hex）、`created_at`、`expires_at`（可空）、`last_used_at`（可空）、`revoked_at`（可空）。
- 创建时生成 `ris_` + 32 字节随机数 64 位 hex（共 68 字符），明文仅在创建响应返回一次；列表/错误/日志均不输出完整 Key 或哈希。
- 有效期支持 `90`/`180`/`360` 天、`null` 永不过期、自定义 `1..=3650` 天；`expires_at = created_at + days * 86400`。状态动态计算：已撤销优先，其次 `expires_at <= now` 为过期，否则有效。
- 成功 Bearer 鉴权后更新 `last_used_at`，每个 Key 最多每 60 秒持久化一次；写失败只记录 stderr，不阻断当前请求；无效/过期/撤销 Key 不更新使用时间。API Key 仅用于 v2 业务接口，访问旧接口、API Key 管理或会话接口不生效。
- 管理面板位于 Web 管理界面「API Keys」，展示名称、前缀、创建时间、过期时间、最近使用时间、状态，支持创建（含一次清明文显示/复制）、撤销与删除。

## 缩略图与带后缀图片输出

- 缩略图：新 `GET /api/v2/images/{id}/thumbnail` 按 ID 查路径并使用 `ApiAuth`（API Key 或会话 Cookie）；旧 `GET /api/thumbnail?path=...` 按路径查且仅接受管理员会话 Cookie（API Key/Bearer 返回 `401`）；均拒绝符号链接/祖先符号链接/非法组件/非图片。首次访问在 `spawn_blocking` 中解码原图，等比缩放至最长边 480px，透明图合成白底后以 JPEG 质量 75 编码，原子写入 `data/thumbnails/<relative>.jpg`；后续访问按缓存大于等于源修改时间判断复用，源更新后重建。响应带 `private, no-store`；旧 `/thumbnail?path=...` 返回 `307` 到 `/api/thumbnail`。
- 无后缀重定向与带后缀输出：`GET /i/{id}` 查记录并确认原文件存在后，按 MIME 与 `Accept` 返回 `302 Found`：PNG/JPEG 在有显式 `image/webp`（q>0）时跳 `.webp`，否则跳 `.png`/`.jpg`；已有 WebP 跳 `.webp`；GIF 跳 `.gif`。响应只带 `Location`、`Cache-Control: no-store`、`nosniff`，无 `Vary`、无 body。
- `GET /i/{id}.{ext}` 仅接受 `webp`/`png`/`jpg`/`jpeg`/`gif`：`.webp` 对 PNG/JPEG 源图在 `spawn_blocking` 中解码并以 libwebp 有损质量 80 编码（RGBA 源保留透明通道），原子写入 `data/webp/<relative>.webp` 后返回 `image/webp`，转换/缓存失败回退原图与原 MIME；已有 WebP 原样返回；GIF 等不可转换格式返回 `406`。`.png`/`.jpg`/`.jpeg`/`.gif` 仅在源 MIME 匹配时返回原图字节与对应 `Content-Type`，否则 `404`。所有成功响应带 `Content-Length`、`Cache-Control: public, max-age=86400, immutable`（1 天）、`nosniff`，不带 `Vary`。
- 旧 `GET /uploads/*path` 迁移期保留但降级为固定返回原图字节（同 1 天公开缓存、不做 WebP 转换、不发 `Vary: Accept`）。
- 缩略图与 WebP 生成共用 `Semaphore(2)` 限制并行转换数，转换与缓存读写不阻塞异步运行时。

## 图片读取

- 为避免路径穿越，拒绝任何包含 `..` 的路径，并按 `Path::components()` 额外拒绝 `ParentDir`/`RootDir`/`Prefix`。
- 仅返回 `uploads/` 下的普通文件；不存在或非文件返回 `404` plain text。
- 原图读取使用 `Body::channel` 按 `64 KiB` 分块流式返回，响应带 `Content-Length`、`Content-Type`、`X-Content-Type-Options: nosniff` 和 1 天公开缓存头 `Cache-Control: public, max-age=86400, immutable`（`immutable`）；`/i/{id}.{ext}` 与旧 `/uploads/*path` 均不带 `Vary`，`/i/{id}` 只返回 `302` + `no-store`。
- 当前 `serve_image` 不拒绝 symlink；删除与缩略图路径逐级使用 `symlink_metadata` 拒绝符号链接。如需更强隔离可在后续为原图读取增加 canonicalize 前缀校验。

## Web 管理界面与管理 API

- 静态页面位于 `web/index.html`、`web/app.css`、`web/app.js`，通过 `include_str!` 编进二进制。静态响应统一带 `nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-cache` 和严格 CSP（只允许同源脚本/样式，图片允许同源及 data/blob）；`index.html` 引用带 `?v=<version>` 的 CSS/JS 以绕过 CDN 旧资源缓存。
- 页面首次打开显示账号密码登录表单（默认账号 `admin`、初始密码为空；登录界面不提示初始密码为空，该信息仅保留在文档中）；登录成功后服务端下发 `HttpOnly` + `SameSite=Strict` 会话 Cookie，非安全请求由前端附带 `X-CSRF-Token`。未完成首次改密的会话只能进入强制改密界面，服务端对业务接口返回 `403 password_change_required`；前端收到 `401` 回到登录面板。前端只用 `textContent`/DOM API 渲染路径，不把服务端字符串拼进 `innerHTML`，也不使用外部 CDN、字体或内联脚本/样式。
- 管理界面使用 v2 接口：`GET /api/v2/images?page=&page_size=&q=` 分页/搜索（默认每页 24，可选 48/96），搜索 250ms 防抖并重置第一页，分页按钮在首页/末页禁用；`POST /api/v2/images` 直接发送二进制 `File`（不再 base64）；`DELETE /api/v2/images/{id}`；`GET /api/v2/images/{id}/thumbnail`。卡片 `<img>` 懒加载 `thumbnail_url`，失败回退 `/i/{id}`；链接与「复制链接」统一使用 `/i/{id}`（访问时由服务端 `302` 到带后缀缓存 URL），旁边「复制 Markdown」复制 `![图片](<绝对 /i/{id} URL>)`。
- 图片删除、API Key 撤销与删除均使用页面内 `<dialog>` 弹框确认（默认聚焦取消按钮，支持 Esc 或点击遮罩取消，不使用浏览器原生 `confirm`），确认后才发送对应 `DELETE`/撤销请求。
- `sanitize_upload_path` 用于校验相对路径：拒绝包含 `..`、NUL、空路径、绝对路径以及 `CurDir`/`ParentDir`/`RootDir`/`Prefix` 组件；路由层只剥离 axum 通配符自带的一个前导 `/` 后再校验。SQLite 对账、缩略图路由和删除也复用同一校验。
- 删除操作逐级用 `symlink_metadata` 校验 `uploads/` 下所有祖先目录必须是真实目录（拒绝符号链接/目录/非图片），最终目标必须是普通图片文件；删除后循环清理空父目录但绝不删除 `uploads/` 根目录。

## 账户密码与会话

- 账号状态文件默认 `data/auth.json`（可用 `RUST_IMG_SERVER_AUTH_FILE` 覆盖，禁止放在公开 `uploads/` 下）：JSON 保存 `username`（默认 `admin`）、Argon2id PHC `password_hash`、`must_change_password`。文件不存在按初始空密码/必须改密处理；存在但 JSON 或字段非法时启动失败，不静默重置。写入使用同目录临时文件 + rename 原子替换，Unix 权限 `0600`，写失败保留旧内存状态。
- 密码策略：8–128 个 Unicode 字符，不能与当前密码相同；`hash_password`/`verify_password` 使用 `argon2` crate 的 Argon2id 和随机盐（`getrandom`），不手写密码学。
- 会话存放在内存 `HashMap<session_id, SessionData>`，有效期 24 小时；每次登录生成随机会话 ID 和 CSRF token。Cookie 默认 `Path=/; HttpOnly; SameSite=Strict; Max-Age=86400`，`RUST_IMG_SERVER_COOKIE_SECURE=true` 时追加 `Secure`。登出删除当前会话；改密成功后清除该用户全部旧会话并下发新 Cookie。
- `must_change_password=true` 的会话允许访问 `/api/session`、`/api/session/password`、`DELETE /api/session`，其他受保护接口返回 `403 {"error":"password_change_required"}`。登录失败按账号窗口限流（10 次/60 秒，429 + `Retry-After`），成功登录清除失败计数。
- 会话 JSON 请求体由 `SessionJson` 限制在 16 KiB 且拒绝未知字段；密码、哈希、会话 ID、CSRF token 不写日志/响应 JSON（仅会话接口返回当前 CSRF token）。

## 健康检查与可观测性

- `/healthz` 返回 `{"status":"ok"}`，`/readyz` 返回 `{"status":"ready"}`，Compose healthcheck 使用 `/readyz`。
- 日志使用 `env_logger`/stderr；上传失败错误只记录路径与错误原因，不记录 API Key、Key 哈希、会话 ID 或 CSRF。
- 接口缓存分类：`/api/*`（含 `/api/v2/*`、`/api/v2/api-keys*`）为禁止共享缓存的动态/受保护 API（`private, no-store`）；`/i/{id}` 为不缓存的 `302` 重定向（`no-store`，无 `Vary`），`/i/{id}.{ext}` 为可 CDN 按 URL 缓存的公开图片（1 天，`public, max-age=86400, immutable`，无 `Vary`）；旧 `/uploads/*path` 迁移期固定返回原图（同 1 天缓存）；`/healthz`、`/readyz` 为 `no-store` 运维探活；`/` 与 `/assets/*` 为源站 `no-cache` 的 Web 静态资源。CDN 配置规范见 `docs/cdn.md`；使用 CDN 时源站 Nginx/OpenResty 反代必须关闭 `proxy_cache`，只保留 CDN 单层缓存。
- 尚未实现 Prometheus `/metrics`、结构化 JSON 日志、请求 ID；这些作为后续可观测性改进项。

## 容器与部署设计

- `Dockerfile` 为多阶段构建：`rust:1.99.0-bookworm` 编译，arm64 交叉构建安装 `gcc-aarch64-linux-gnu`/`libc6-dev-arm64-cross` 并设置 `CC_aarch64_unknown_linux_gnu`、`AR_aarch64_unknown_linux_gnu` 与 linker 以编译 bundled SQLite 和 libwebp；`debian:bookworm-slim` 运行镜像仅包含二进制、证书、时区、wget 和 `/opt/work/uploads`。
- 容器以 uid/gid `1000:1000` 运行，默认工作目录 `/opt/work`。
- 生产 `compose.yaml` 固定镜像 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z`，只从 GHCR 拉取，不含 `build:` 段；上传目录挂载到 `/opt/work/uploads`，账号状态目录挂载到 `/opt/work/data`（保存 `auth.json`、`images.db`、`thumbnails/`、`webp/`，均为宿主机 bind mount，禁止命名卷）。
- 容器加固：只读根文件系统、`/tmp` tmpfs、`cap_drop: ALL`、`no-new-privileges`、PID/内存/CPU 限制、JSON 日志轮转。
- `compose.dev.yaml` 仅用于本地源码构建，不用于生产。

## 已知取舍

- 单实例本地文件存储，无分布式共享存储；上传目录备份直接针对宿主机 bind mount 目录操作。
- 未实现 per-IP 速率限制、磁盘配额、API Key 自动轮换；生产通过 TLS 反向代理补充限流和配额。
- 管理界面未实现批量删除或图片编辑。SQLite 只存元数据，原图仍以文件系统为准；缩略图和 WebP 缓存随对应原图删除，但未实现容量上限/LRU 清理；重建索引可在停机后删除 `images.db` 由启动对账重新生成。
- 并发上传许可在完整处理（含解码与落盘）期间持有，防止大请求同时进入内存；峰值内存受 body 上限 × 并发数约束。
