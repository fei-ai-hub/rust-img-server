# rust-img-server

[![CI](https://github.com/fei-ai-hub/rust-img-server/actions/workflows/ci.yml/badge.svg)](https://github.com/fei-ai-hub/rust-img-server/actions/workflows/ci.yml)

当前版本：`v2.0.1`。

一个 Rust/axum 图片上传与读取服务（代码按职责拆分在 `src/` 模块中）：新上传接口 `POST /api/v2/images` 校验 API Key 或管理员会话后接收原始二进制图片并落盘；公开统一入口 `GET /i/{id}` 不带扩展名，按源图格式与 `Accept` 返回 `302` 重定向到可被 CDN 缓存的带后缀 URL（`/i/{id}.webp`、`.png`、`.jpg`、`.jpeg`、`.gif`）；临时迁移接口 `GET /api/v2/images/resolve?path=...` 仅从 SQLite 把旧 `/uploads/*` 路径解析为新 `/i/{id}` 地址；旧 `POST /api/upload`、`POST /upload`、`GET /uploads/*path` 等在迁移期保留（旧 `/uploads` 降级为只返回原图）。内置 `/` Web 管理界面（账号密码登录、首次登录强制改密）通过 SQLite 元数据索引分页/搜索图片，卡片使用服务端懒生成缩略图，并支持复制链接、复制 Markdown 链接、上传和删除。

- 接口参考：[docs/api.md](docs/api.md)
- CDN 与接口缓存分类：[docs/cdn.md](docs/cdn.md)
- 设计说明：[docs/design.md](docs/design.md)
- 部署运维：[docs/operations.md](docs/operations.md)
- 性能测试报告：[docs/reports/2026-12-19-tx-gz-v2.0.0-performance.md](docs/reports/2026-12-19-tx-gz-v2.0.0-performance.md)
- 发布流程：[RELEASING.md](RELEASING.md)

## 配置

| 变量 | 说明 | 默认值 |
| --- | --- | --- |
| `RUST_IMG_SERVER_AUTH_FILE` | 账号状态文件（保存 Argon2id 密码哈希），不能放在公开的 `uploads/` 下 | `data/auth.json` |
| `RUST_IMG_SERVER_API_KEYS_FILE` | API Key 状态文件（保存 Key 哈希、过期/撤销/最近使用时间，权限 `0600`），不能放在公开的 `uploads/` 下 | `data/api_keys.json` |
| `RUST_IMG_SERVER_COOKIE_SECURE` | 设为 `true` 时会话 Cookie 增加 `Secure`（HTTPS 反代场景）；直接 HTTP 保持 `false` | `false` |
| `RUST_IMG_SERVER_DB_FILE` | SQLite 元数据索引文件（放在 `/opt/work/data` 挂载内） | `data/images.db` |
| `RUST_IMG_SERVER_THUMB_DIR` | 缩略图缓存目录（JPEG，最长边 480px） | `data/thumbnails` |
| `RUST_IMG_SERVER_WEBP_DIR` | 原图 WebP 转换缓存目录 | `data/webp` |
| `RUST_IMG_SERVER_STATE_DIR` | Compose 宿主机状态目录（bind mount 到容器 `/opt/work/data`；保存 `auth.json`、`images.db`、`thumbnails/`、`webp/`） | `./data` |
| `RUST_IMG_SERVER_BIND_ADDR` | Compose 宿主机监听地址 | `127.0.0.1` |
| `RUST_IMG_SERVER_PORT` | Compose 宿主机端口 | `3000` |
| `RUST_IMG_SERVER_DATA_DIR` | 宿主机上传数据目录（bind mount 到容器 `/opt/work/uploads`） | `./uploads` |
| `RUST_IMG_SERVER_MEM_LIMIT` | Compose 内存限制 | `1g` |
| `RUST_IMG_SERVER_CPUS` | Compose CPU 限制 | `2.0` |

启动不再需要配置上传 token 环境变量。API Key 在 Web 管理界面「API Keys」面板创建（格式 `ris_` + 64 位小写十六进制，明文只显示一次），用于 Bearer API 鉴权并保存于 `data/api_keys.json`（只存哈希）。

新管理 API `POST /api/v2/images`、`GET /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail` 支持 `Authorization: Bearer <API Key>` 或 Web 会话 Cookie（Cookie 非安全方法需 `X-CSRF-Token`）；无效、过期或已撤销 API Key 返回 `401` 并带 `WWW-Authenticate: Bearer`。临时迁移接口 `GET /api/v2/images/resolve?path=<旧路径或旧URL>` 沿用同一鉴权，只查 SQLite（`images.path` 与临时 `legacy_image_aliases` 表）返回新 `/i/{id}`/带后缀链接，不做磁盘兜底，迁移完成后与旧接口一起移除。API Key 管理接口 `/api/v2/api-keys*` 只接受管理员会话 Cookie 并校验 CSRF。旧管理接口 `POST /api/upload`、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail?path=...` 在迁移期保留并冻结，**只接受管理员会话 Cookie**，带 `Authorization`/API Key 访问返回 `401`；`POST /upload` 为旧兼容别名，`GET /thumbnail?path=...` 以 `307` 跳转到 `/api/thumbnail?path=...`。`GET /i/{id}`、`GET /i/{id}.{ext}`、`GET /uploads/*path`、`/`、`/assets/*`、`/healthz`、`/readyz` 无需鉴权。日志和响应中不会输出完整 API Key 或哈希。

### CDN 缓存分类

- **使用 CDN 时必须关闭源站 Nginx/OpenResty 反向代理缓存（`proxy_cache off`）**，只保留 CDN 一层缓存；Nginx 仅做转发，不额外注入/覆盖 `Cache-Control`。
- 所有动态/受保护管理 API 统一在 **`/api/*`** 下，源站响应强制 `Cache-Control: private, no-store`；使用 CDN 时必须对 `/api/*` 配置**不缓存/绕过缓存**。
- 新公开入口 `GET /i/{id}`（无扩展名）返回 `302` + `Cache-Control: no-store`，不缓存；带后缀的 `/i/{id}.{ext}` 返回 `200` + `public, max-age=86400, immutable`（1 天），无 `Vary`，CDN 按 URL 缓存 1 天。**`/i/*` 无需新增 EdgeOne 规则**（免费版可用），默认策略或现有强制缓存 200 规则下 `302` 都不缓存、带后缀图片走 CDN（含 WebP）；但若站点有“忽略源站 Cache-Control 强制缓存 200”的规则（当前生产域名有），必须保留 `/api/*`、`/thumbnail` 不缓存规则，并将该规则的图片缓存时间设为 1 天或恢复遵循源站 `Cache-Control`，否则实际缓存时长仍由规则决定。
- 升级后若旧版 `/i/{id}` 或旧 1 年缓存已存在，需清理一次 CDN `/i/*` 缓存（必要时含 `/uploads/*`），并移除/修正旧的 `/i/*` 覆盖规则，避免旧 1 年响应继续命中。
- 旧 `GET /uploads/*path` 迁移期保留并固定返回原图字节（同 1 天公开缓存、不协商 WebP、无 `Vary`），迁移完成后移除。
- `/healthz`、`/readyz` 响应 `no-store`；`/` 与 `/assets/*` 源站为 `no-cache`，其中静态资源使用 `?v=<version>` 版本化查询参数。
- 完整分类表、EdgeOne 推荐规则与自检命令见 [docs/cdn.md](docs/cdn.md)。

新公开访问 `GET /i/{id}` 不带扩展名：服务端按源图格式与 `Accept` 返回 `302` 到带后缀 URL，无 `Vary`、`Cache-Control: no-store`。PNG/JPEG 源图在客户端显式接受 `image/webp`（q>0）时跳 `/i/{id}.webp`，否则跳 `/i/{id}.png` 或 `.jpg`；已有 WebP 跳 `.webp`；GIF 跳 `.gif`。带后缀 URL 严格返回对应格式：`.webp` 懒生成并缓存 WebP（质量 80、保留透明，转换失败回退原图与原 MIME），已有 WebP 原样返回，GIF `.webp` 返回 `406`，`.png`/`.jpg`/`.jpeg`/`.gif` 仅源格式匹配时返回原图（不匹配 `404`），成功响应无 `Vary`、公开缓存 1 天（`public, max-age=86400, immutable`）。旧 `GET /uploads/*path` 迁移期保留但降级为只返回原图字节（同 1 天公开缓存、无 `Vary`）。

> 上传接口只限制请求大小和并发；per-IP 速率限制、磁盘配额和请求总超时建议放在 TLS 反向代理层配置。公网部署不要把 3000 端口直接暴露到公网。

## 上传限制

- 旧 base64 JSON 上传请求 body ≤ **10 MiB**（含 base64 编码开销）
- 新 `POST /api/v2/images` 原始二进制 body ≤ **7 MiB**；解码后的图片同样 ≤ **7 MiB**
- 同时处理的上传请求 ≤ **8** 个；超过时最多排队 2 秒，仍无空闲返回 `429 Too Many Requests`（带 `Retry-After: 1`）
- 上传 body 读取超过 **30 秒**返回 `408 Request Timeout`
- 超限返回 `413 Payload Too Large`，不会落盘
- 支持类型：png / webp / jpg / jpeg / gif

## Web 管理界面

浏览器访问 `http://127.0.0.1:3000/`（或部署后的实际地址），使用账号密码登录管理界面：

- 默认账号 `admin`，**初始密码为空**；首次登录后必须设置新密码（8–128 个字符），设置前不能访问图片管理功能；该初始密码提示只在文档中说明，登录界面不显示
- 密码使用 Argon2id 哈希并保存在持久化状态文件 `data/auth.json`（容器内 `/opt/work/data/auth.json`，需挂载状态目录）
- 登录后使用 `HttpOnly` + `SameSite=Strict` 会话 Cookie，非 GET 请求自动附带 CSRF token；可在顶栏修改密码或退出登录
- 「API Keys」面板：创建 API Key 时可选 90 天 / 180 天 / 360 天 / 永不过期 / 自定义天数（1–3650 天），名称与过期时间列表展示，显示最近使用时间（从未使用显示「从未使用」）与状态；创建时明文只显示一次并支持复制，支持撤销/删除（使用页面内弹框确认）
- 通过 v2 接口分页/搜索浏览图片（每页 24 张，可切换 48/96）与路径搜索防抖；卡片懒加载服务端缩略图（失败回退 `/i/{id}`），新窗口打开图片统一地址（自动重定向到带后缀 CDN 缓存 URL）
- 复制图片的无扩展名绝对访问 URL（`/i/{id}`），或复制 Markdown 图片链接（`![图片](https://<host>/i/{id})`）
- 拖拽或选择多张图片依次二进制上传（PNG / WebP / JPG / GIF，单张 ≤ 7 MiB）
- 删除图片（使用页面内弹框二次确认）；Cookie 会话收到 `401` 回到登录页，收到 `403 password_change_required` 进入强制改密页

管理界面和静态资源已内嵌在二进制中，不需要额外的 Node 构建链或静态文件服务。静态页面本身公开但不包含图片数据；管理界面使用 `/api/v2/images` 系列接口（缩略图、上传、删除、分页搜索）和 `/i/{id}` 图片链接，同时保留旧 `/api/*` 接口供迁移期已有调用使用。旧 `GET /api/images` 支持 `page`、`page_size`（默认 24，最大 100）和 `q` 路径搜索，不传分页/搜索参数时仍返回全量以兼容旧调用，并返回 `id`/`url` 映射字段。删除只允许 `uploads/` 下的普通图片文件，拒绝路径穿越、目录和符号链接，并同步删除 SQLite 索引、缩略图和 WebP 缓存。租用/忘记密码时停止容器并删除状态目录中的 `auth.json` 即可重置为初始空密码。

SQLite 索引默认位于 `data/images.db`，缩略图缓存位于 `data/thumbnails/`，WebP 缓存位于 `data/webp/`，API Key 状态位于 `data/api_keys.json`（均随现有 `/opt/work/data` bind mount 持久化，可用上表环境变量覆盖）；启动时对账 `uploads/`，图片原文件仍只保存在 `uploads/`。临时别名表保存在 `images.db` 的 `legacy_image_aliases` 表中，仅用于旧路径解析，随临时接口一起移除。

## 快速开始（Docker Compose + GHCR）

生产部署只拉取已发布镜像，不在部署节点构建源码。默认仅监听 `127.0.0.1:3000`；公网访问必须前置 Caddy、Nginx 等 TLS 反向代理。

镜像在 `compose.yaml` 中固定为 `ghcr.io/fei-ai-hub/rust-img-server:v2.0.1`，不要使用 `latest` 或省略 tag。

```bash
cp .env.example .env
chmod 600 .env
# 编辑 .env：
#   RUST_IMG_SERVER_DATA_DIR=/srv/rust-img-server/uploads
#   RUST_IMG_SERVER_STATE_DIR=/srv/rust-img-server/data

# 数据目录与账号状态目录属主匹配容器内 UID/GID 1000:1000
sudo mkdir -p /srv/rust-img-server/uploads /srv/rust-img-server/data
sudo chown 1000:1000 /srv/rust-img-server/uploads /srv/rust-img-server/data
sudo chmod 755 /srv/rust-img-server/uploads /srv/rust-img-server/data

docker compose pull
docker compose up -d
docker compose ps
curl http://127.0.0.1:3000/readyz
```

升级时只修改 `compose.yaml` 中的固定 tag，然后执行 `docker compose pull && docker compose up -d`；详细升级、回滚、备份步骤见 [docs/operations.md](docs/operations.md)。

## 本地开发与测试

工具链版本固定在 `rust-toolchain.toml`（`1.99.0`），`Cargo.lock` 已提交。

```bash
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
cargo build --release

# 端到端 HTTP 测试（真实启动进程，覆盖登录/强制改密/API 分类缓存头、API Key 鉴权与旧接口 Cookie 限制、上传/读取/删除、分页搜索、缩略图、无后缀重定向/带后缀缓存）
make test-e2e
# 或构建后运行：
python3 scripts/e2e_test.py --build

# 或使用 Makefile
make check
```

本地运行（需在仓库根目录，`uploads/` 相对当前目录生成；启动无需 token 环境变量）：

```bash
cargo run --bin img-server
```

本地构建镜像使用 `compose.dev.yaml` 覆盖文件（生产 `compose.yaml` 不含 `build:`）：

```bash
make docker-build
# 或
docker compose -f compose.yaml -f compose.dev.yaml up -d --build
```

## 镜像与发布

- 镜像库：`ghcr.io/fei-ai-hub/rust-img-server`（GHCR，Public，多架构 `linux/amd64` + `linux/arm64`）
- 日常开发：push `main` / PR 只运行 `ci.yml`（`test` 与 amd64/arm64 并行镜像构建检查，带 Cargo/GHA 缓存），不发布镜像。
- 稳定版发布：采用 tag 驱动流程。维护者在收到明确发布指令后提交版本号变更并推送 `main`，等待 CI 通过后创建 annotated tag `vX.Y.Z` 并推送；`.github/workflows/release.yml` 校验 tag、版本声明和默认分支 CI 后创建 GitHub Release，并通过组织 reusable workflow 发布 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z` + `latest`。
- 发布后可在未登录 GHCR 的环境验证匿名拉取：

```bash
DOCKER_CONFIG=$(mktemp -d) docker pull ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z
```

详细步骤和检查项见 [RELEASING.md](RELEASING.md)。
