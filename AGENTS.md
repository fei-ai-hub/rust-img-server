# rust-img-server 项目 AI 协作约定

本文件补充组织规约，优先级低于 `fei-ai-hub/ai-develop` 中的组织级约定。

## 会话启动

- 每次新会话或新任务开始时执行 `/home/xpf/.config/opencode/sync-skills.sh`，同步组织技能和文档；同步失败必须报告，不得静默跳过。
- 同步后对照组织 `docs/*.md` 检查项目合规性；发现不符合项必须明确报告并按规约修正/对齐，不得静默忽略。
- 修改共享技能仓库 `fei-ai-hub/ai-develop` 前必须取得用户明确确认。

## 项目概览

- 仓库：`fei-ai-hub/rust-img-server`，默认分支 `main`。
- Rust 服务：模块化源码位于 `src/`（Rust 2021，axum 0.3）：`main.rs` 启动/路由组装，`http.rs` 响应与静态资源，`auth.rs` 账号/会话/API Key 鉴权，`media.rs` SQLite 与缓存，`uploads.rs` 上传，`public_images.rs` `/i/*` 与 `/uploads/*`，`api.rs` 管理 API；测试位于各模块 `#[cfg(test)] mod tests`，共享夹具在 `test_support.rs`。
- 版本：`v2.0.1`。版本号来源为 `Cargo.toml`，发布前必须与 `README.md`、`AGENTS.md`、`Dockerfile`、`Makefile`、`compose.yaml`、`compose.dev.yaml`、`docs/operations.md` 保持一致并用 `scripts/check_release_version.py` 校验。
- 文档：`README.md`、`docs/design.md`、`docs/api.md`、`docs/operations.md`、`docs/cdn.md`、`RELEASING.md`。
- Web 管理界面：`web/index.html`、`web/app.css`、`web/app.js` 通过 `include_str!` 内嵌到二进制，浏览器访问 `/` 使用账号密码登录（默认 `admin`，初始密码为空，首次登录强制改密，8–128 字符）后可分页/搜索浏览图片、复制链接、上传和删除图片。账号状态保存在 `data/auth.json`（由 `RUST_IMG_SERVER_AUTH_FILE` 覆盖，不能放到公开的 `uploads/`）。
- 元数据与缓存：SQLite 索引默认 `data/images.db`（`RUST_IMG_SERVER_DB_FILE` 覆盖），缩略图缓存 `data/thumbnails/`（`RUST_IMG_SERVER_THUMB_DIR` 覆盖），WebP 缓存 `data/webp/`（`RUST_IMG_SERVER_WEBP_DIR` 覆盖），API Key 状态默认 `data/api_keys.json`（`RUST_IMG_SERVER_API_KEYS_FILE` 覆盖，只存 Key 哈希、权限 `0600`），均位于 `/opt/work/data` bind mount 内，不能放进公开 `uploads/`；原图仍保存在 `uploads/`。`GET /api/images` 支持 `page`/`page_size`（默认 24，最大 100）/`q`，无分页/搜索参数保持旧全量返回兼容，并返回 `id`/`url` 映射字段。
- API 命名与缓存分类：新管理接口为 `/api/v2/images`（`GET` 分页/搜索、`POST` 二进制上传、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`）、临时迁移接口 `GET /api/v2/images/resolve?path=<旧路径或旧URL>`（仅查 SQLite `images.path` 与临时表 `legacy_image_aliases`，不扫描磁盘，返回新 `/i/{id}`、ID 与可用带后缀链接，迁移后随旧接口移除）及 `/api/v2/api-keys`（`GET` 列表、`POST` 创建、`POST /api/v2/api-keys/{id}/revoke`、`DELETE /api/v2/api-keys/{id}`）；新 v2 接口支持 API Key Bearer 或管理员会话 Cookie，旧 `/api/upload`、`/api/images*`、`/api/thumbnail` 迁移期保留冻结且只接受管理员会话 Cookie（拒绝 Authorization/API Key Bearer）；全部位于 `/api/*` 并由 `api_router()` 强制 `Cache-Control: private, no-store`。新公开访问为 `GET /i/{id}`（无扩展名，按源图格式与 `Accept` 返回 `302` 到带后缀 URL，`Cache-Control: no-store`、无 `Vary`）与 `GET /i/{id}.{ext}`（带后缀 `webp`/`png`/`jpg`/`jpeg`/`gif`，公开缓存 1 天（`public, max-age=86400, immutable`）且无 `Vary`）；`/i/*` 无需新增 EdgeOne 规则（免费版按 URL 可缓存），但若站点有“强制缓存 200”规则则必须保留 `/api/*`、`/thumbnail` 不缓存规则，并将该规则的图片缓存时间设为 1 天或恢复遵循源站 `Cache-Control`；旧 `/uploads/*path` 迁移期仅返回原图字节（同 1 天缓存头、无 WebP、无 `Vary`）；`/healthz`、`/readyz` 用 `no-store`；完整 CDN 规则见 `docs/cdn.md`。
- SQLite `images` 表包含 `id`（唯一）、`mime`、`width`、`height` 等列，旧库启动时自动增量迁移/回填；临时表 `legacy_image_aliases(legacy_path PRIMARY KEY, image_id)` 由启动迁移自动创建，删除/对账时清理孤儿别名，最终随临时解析接口移除。新上传使用 32 位 hex 随机 ID，公开统一入口 `/i/{id}` 不含扩展名，`/i/{id}.{ext}` 仅作带后缀缓存目标。
- 工具链固定为 `rust-toolchain.toml` 的 `1.99.0`，`Cargo.lock` 必须提交。

## 开发命令

```bash
make check          # cargo fmt --check + clippy -D warnings + cargo test
make test           # cargo test --bin img-server
make test-e2e       # 真实进程 HTTP 端到端测试
make test-e2e-build # 构建后运行端到端测试
make build          # cargo build --release --locked --bin img-server
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
```

- 本地运行必须在仓库根目录，`uploads/` 相对当前目录生成；启动无需 token/密钥环境变量，首次使用先通过 Web 管理界面登录改密并在「API Keys」创建 API Key。
- 修复 bug 时先补能复现问题的测试。
- 测试辅助 `MediaStore`/临时目录不得写入仓库 `uploads/`、`data/`；新增用例放在对应模块的 `#[cfg(test)] mod tests`（共享辅助放 `src/test_support.rs`），E2E 覆盖 API Key 鉴权与 v2 接口、旧接口 Cookie-only 限制、分页搜索、缩略图认证/缓存、无后缀重定向、带后缀缓存、API Key 生命周期、临时旧路径解析与删除清理。
- 不提交 `.env`、`uploads/`、`data/`、`target/` 或测试产物。

## 安全约定

- Bearer 鉴权由 `ApiAuth` 提取器处理：请求带 `Authorization` 头时只接受 `Bearer <API Key>`（`ris_` + 64 位小写 hex），通过 `ApiKeyStore` 校验，过期/已撤销/无效 Key、缺失或非 Bearer 方案返回 `401` 并带 `WWW-Authenticate: Bearer`；不带 `Authorization` 时校验有效会话 Cookie。`GET /api/v2/images*`、`POST /api/v2/images`、`DELETE /api/v2/images/{id}`、解析接口和 v2 缩略图使用该双鉴权。
- `GET /i/{id}`、`GET /i/{id}.{ext}`、`GET /uploads/*path`、`/`、`/assets/*`、`/healthz`、`/readyz` 公开；不要把敏感文件放入 `uploads/`。`/healthz`、`/readyz` 响应必须带 `Cache-Control: no-store`。
- 新 v2 接口 `GET /api/v2/images`、`GET /api/v2/images/resolve`、`POST /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail` 必须由有效 API Key Bearer 或有效管理员会话 Cookie 保护；旧接口 `/api/images*`、`POST /api/upload`（及 `/upload` 别名）、`GET /api/thumbnail?path=...` 只接受管理员会话 Cookie，带 `Authorization`/API Key Bearer 访问返回 `401`；API Key 管理 `/api/v2/api-keys*` 同样只接受管理员会话 Cookie + CSRF。解析接口仅查 SQLite（`images.path` + 临时 `legacy_image_aliases`），不做磁盘兜底，非法/缺失输入返回 `400`、未索引返回 `404`，迁移完成后移除；列表忽略符号链接/非图片；删除只允许普通图片文件，拒绝 `..`、目录、符号链接和非图片（返回 `404`），同步删除 SQLite 索引、别名与缩略图/WebP 缓存，清理空日期目录但不删除 `uploads/` 根目录。
- 新上传 `POST /api/v2/images` 接收原始二进制 body（只允许 png/jpeg/webp/gif，≤ 7 MiB），必须校验实际格式与 `Content-Type` 一致且可解码；沿用 8 并发/排队 2 秒/30 秒读取超时与 413/408/429 语义。
- 新公开访问 `GET /i/{id}` 不暴露扩展名并返回 `302` 到带后缀 URL（`Cache-Control: no-store`、无 `Vary`）：PNG/JPEG 源图按 `Accept` 是否显式接受 `image/webp`（q>0）跳 `.webp` 或 `.png`/`.jpg`，已有 WebP 跳 `.webp`，GIF 跳 `.gif`。带后缀 `GET /i/{id}.{ext}` 仅支持 `webp`/`png`/`jpg`/`jpeg`/`gif`：`.webp` 对 png/jpeg 懒生成缓存 WebP（质量 80，保留透明）、转换失败回退原图与原 MIME、已有 WebP 原样、GIF 返回 `406`；其他后缀仅源格式匹配时返回原图，不匹配 `404`；所有 `200` 响应公开缓存 1 天（`public, max-age=86400, immutable`）且无 `Vary`。旧 `GET /uploads/*path` 迁移期固定返回原图字节（同 1 天缓存头、不做 WebP 转换、不发送 `Vary: Accept`）。缩略图（最长边 480px JPEG 质量 75）与 WebP 转换必须在 `spawn_blocking` 执行并共享并发上限 2；缩略图响应 `Cache-Control: private, no-store`，旧 `/thumbnail?path=...` 仅允许 `307` 跳转到 `/api/thumbnail`，旧 `/thumbnails/*path` 路由保持移除。
- 所有 `/api/*` 响应（含错误响应）必须保留 `Cache-Control: private, no-store`；新增动态/受保护接口必须注册在 `api_router()` 的 `/api/*` 下，不要放到根路径或 `/uploads/`。`/i/{id}` 返回 `302` + `no-store`；`/i/{id}.{ext}` 返回公开 1 天缓存（`public, max-age=86400, immutable`）且无 `Vary`；旧 `/uploads/*path` 迁移期固定返回原图（同缓存头、无 `Vary`）；CDN 必须对 `/api/*` 不缓存。
- **启用 CDN 时必须关闭源站 Nginx/OpenResty 等反向代理缓存（`proxy_cache off`）**，只保留 CDN 一层缓存；反代层不得额外添加或覆盖 `Cache-Control`，避免清缓存失效、鉴权响应被反代缓存泄露以及旧输出缓存串用；完整规则见 `docs/cdn.md`。
- 静态资源响应必须保留 `nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-cache` 和严格 CSP；前端不得引入内联脚本/样式、外部 CDN 或把服务端字符串拼进 `innerHTML`；浏览器只使用 `HttpOnly` + `SameSite=Strict` 会话 Cookie，非安全方法附带 `X-CSRF-Token`，不得在浏览器保存 API Key 或静态凭证。
- 账户与密码：默认 `admin`、初始空密码、首次登录强制改密（8–128 字符）；密码使用 Argon2id + 随机盐，状态文件原子写入且 Unix 权限 `0600`，损坏时启动失败不得静默重置。登录失败限流；改密轮换并失效旧会话。`must_change_password=true` 的会话只能访问会话/改密/登出接口，其他受保护接口返回 `403 password_change_required`。
- API Key 与旧接口边界：`POST /api/v2/images`、`GET /api/v2/images*`、`DELETE /api/v2/images/{id}` 支持有效 API Key Bearer（`ris_` + 64 位小写 hex，服务端只存 SHA-256 哈希与前缀）或管理员会话 Cookie；带 `Authorization` 头时只按 API Key Bearer 校验，不回退 Cookie；无效/过期/已撤销 Key 返回 `401` + `WWW-Authenticate: Bearer`。临时解析接口与 v2 缩略图同样适用。旧 `POST /api/upload`（及 `/upload` 别名）、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail?path=...` 只接受管理员会话 Cookie（含 must-change 403 与 CSRF 校验），拒绝任何 `Authorization`/API Key 并返回 `401`。
- API Key 管理：`/api/v2/api-keys*` 只接受有效管理员会话 Cookie（`must_change_password=false`），非安全方法必须校验 `X-CSRF-Token`，拒绝 `Authorization` 头/Bearer；Key 创建时支持 90/180/360 天、永不过期、自定义 1–3650 天，明文只在创建响应返回一次，列表显示前缀、过期时间、状态与最近使用时间（每 Key 最多 60 秒持久化一次）；支持撤销与删除；状态文件 `data/api_keys.json` 原子写入 `0600`，损坏时启动失败。
- 请求路径上禁止 `unwrap/expect`；畸形输入返回 4xx，建目录/写文件失败返回 500。
- 保持上传上限：body ≤ 10 MiB、图片 ≤ 7 MiB、并发 ≤ 8、排队超时 2 秒（429）、body 读取超时 30 秒（408）。
- 路径包含 `..` 或非法组件必须拒绝，避免路径穿越。
- 完整 API Key、Key 哈希、会话 ID 和 CSRF token 不得出现在日志、错误响应、测试输出或镜像层中；API Key 明文仅在创建响应返回一次。

## 部署红线

- 生产部署只使用 `compose.yaml`，镜像必须是 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z`。
- 部署节点只执行 `docker compose pull && docker compose up -d`。禁止 `git clone`、`docker build`、`docker compose build`、`--build` 或项目构建脚本。
- 本地开发使用 `compose.dev.yaml` 或 `make up`，不得把 `build:` 加回生产 `compose.yaml`。
- 持久化上传目录必须 bind mount 到宿主机固定目录，默认 `/srv/rust-img-server/uploads`，通过 `RUST_IMG_SERVER_DATA_DIR` 覆盖；账号状态目录也须 bind mount 到 `/opt/work/data`（默认 `/srv/rust-img-server/data`，`RUST_IMG_SERVER_STATE_DIR` 覆盖），不能放在公开的 `uploads/` 下。禁止命名卷和匿名卷。
- 容器以 uid/gid `1000:1000` 非 root 运行，根文件系统只读，`/tmp` 使用 tmpfs，数据目录属主必须为 `1000:1000`。
- 升级只修改 `compose.yaml` 中的固定 tag，然后重新 `pull` + `up -d`；镜像拉取失败时停止并原样报告错误，不得本地构建或换其他 registry/latest 兜底。
- 默认只绑定 `127.0.0.1`；公网访问必须前置 TLS 反向代理，per-IP 限流和磁盘配额在代理层配置。

## 发布约定

- 发布遵循组织 `release-conventions.md`；默认分支 push/PR 只运行 CI 测试（`test`、`e2e`、`docker-build-amd64`、`docker-build-arm64` 并行，本项目未启用 `:main` 开发镜像，不发布镜像）。
- 稳定版采用 tag 驱动：收到用户/维护者明确发布指令后，先提交并推送版本号变更到 `main`，等待该提交 CI 通过，再创建 annotated tag `vX.Y.Z` 并推送。tag push（或对已有 tag 手动 `workflow_dispatch --ref vX.Y.Z`）触发 `.github/workflows/release.yml`，校验 tag 存在且为稳定版 annotated tag、指向 `main` 提交、版本声明与 tag 一致、该提交 `ci.yml` push 运行中 `test`/`e2e`/`docker-build-amd64`/`docker-build-arm64` 全部成功（未完成时最多等待 30 分钟）后，幂等确保非 draft、非 prerelease 的 GitHub Release 存在，并以 tag ref 调用组织 reusable workflow 发布 `vX.Y.Z` + `latest` 多架构镜像并校验 package Public。
- **禁止自动发布 Release**：未收到用户/维护者明确发布指令前，不得创建或推送 `vX.Y.Z` tag，不得创建或发布 GitHub Release，也不得自动执行发布版本号升级提交；完成开发/修复后应停在默认分支并等待指令。
- 发布统一使用 `fei-ai-hub/.github/.github/workflows/ghcr-publish.yml@main`，不要重复实现 GHCR 登录、多架构构建和 package 可见性校验；镜像库 `ghcr.io/fei-ai-hub/rust-img-server`（GHCR Public）。
- 已发布 tag 不可移动、删除或重打；发布错误时发下一个 PATCH。Release notes 格式按组织模板：标题 `rust-img-server vX.Y.Z`、分类小节、上一 tag 到当前 tag 全部 commit（7 位短 SHA）、compare 链接和镜像地址。
- 发布后匿名拉取验证：`DOCKER_CONFIG=$(mktemp -d) docker pull ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z`。

## 现有取舍

- 服务只做上传大小/并发限制与 API Key/会话鉴权；per-IP 速率限制和磁盘配额在反向代理层配置。
- 尚未实现 Prometheus `/metrics` 和结构化 JSON 日志；当前使用 `env_logger`/stdout 日志与 `/healthz`、`/readyz`。
