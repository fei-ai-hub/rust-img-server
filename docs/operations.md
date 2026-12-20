# rust-img-server 部署与运维

## 1. 部署前提

- Docker Engine + Docker Compose v2
- 能访问 `ghcr.io/fei-ai-hub/rust-img-server`（GHCR Public，无需登录）
- 生产数据目录，例如 `/srv/rust-img-server/uploads`（图片原文件）和 `/srv/rust-img-server/data`（账号状态 `auth.json`、API Key 状态 `api_keys.json`、SQLite 索引 `images.db`、缩略图缓存 `thumbnails/`、WebP 缓存 `webp/`，不能放在公开的 uploads 下），容器内 UID/GID 为 `1000:1000`
- 首次启动后通过 Web 管理界面登录、完成强制改密并创建 API Key（用于 v2 API 的 Bearer 鉴权；旧接口仅接受管理员会话 Cookie）

生产节点**只拉取已发布镜像**，不允许 `git clone`、`docker build`、`docker compose build`、`docker compose up --build` 或调用项目构建脚本。镜像拉取失败（401/403、tag 不存在、架构不匹配、网络失败等）时停止部署并原样报告错误，不得改用本地构建、其他 registry、`latest` 或旧镜像绕过。

## 2. 首次部署

```bash
# 1. 准备配置
cp .env.example .env
chmod 600 .env
# 编辑 .env（无需 token 环境变量）：
#   RUST_IMG_SERVER_DATA_DIR=/srv/rust-img-server/uploads
#   RUST_IMG_SERVER_STATE_DIR=/srv/rust-img-server/data
#   RUST_IMG_SERVER_BIND_ADDR=127.0.0.1

# 2. 准备数据目录与账号状态目录（容器内 UID/GID 为 1000:1000）
sudo mkdir -p /srv/rust-img-server/uploads /srv/rust-img-server/data
sudo chown 1000:1000 /srv/rust-img-server/uploads /srv/rust-img-server/data
sudo chmod 755 /srv/rust-img-server/uploads /srv/rust-img-server/data

# 3. 拉取并启动固定版本镜像
docker compose pull
docker compose up -d
docker compose ps
curl http://127.0.0.1:3000/readyz
```

然后在浏览器打开管理界面，使用默认账号 `admin`（初始密码为空）登录并完成首次改密，再在「API Keys」面板创建 API Key。API Key 明文只显示一次，请妥善保存后填入调用方配置。

镜像 tag 写在 `compose.yaml` 中，例如：

```yaml
image: ghcr.io/fei-ai-hub/rust-img-server:v2.1.0
```

不要使用 `latest`，也不要省略 tag。`compose.yaml` 默认只绑定 `127.0.0.1:3000`；公网访问必须前置 Caddy、Nginx 等 TLS 反向代理，并在代理层配置 per-IP 限流与磁盘配额。

## 3. 鉴权与 API Key 配置

服务启动不再需要静态上传 token 环境变量（旧版本遗留的 token 环境变量可删除，当前版本不会读取）。

- **管理员会话 Cookie**：Web 管理界面登录后使用 `HttpOnly` + `SameSite=Strict` 会话 Cookie；旧管理接口（`POST /api/upload`、`/upload`、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail`）和 `/api/v2/api-keys*` 只接受管理员会话 Cookie（非安全方法需 CSRF）。
- **API Key Bearer**：在 Web 管理界面「API Keys」面板创建，格式为 `ris_` + 64 位小写十六进制；用于 `Authorization: Bearer <API Key>` 访问 `/api/v2/images*`、临时解析接口和 v2 缩略图。
- API Key 不能访问旧接口或管理其他 API Key；无效、过期、已撤销 Key 返回 `401` 并带 `WWW-Authenticate: Bearer`。
- API Key 明文在创建时只显示一次；状态文件保存 Key 的 SHA-256 哈希、前缀、过期/撤销与最近使用时间，Unix 权限 `0600`。不要把完整 API Key 写入镜像、日志或提交到仓库。

可选存储路径（相对容器工作目录 `/opt/work`，默认均位于持久化的 `/opt/work/data` bind mount 内）：

| 环境变量 | 说明 | 默认值 |
| --- | --- | --- |
| `RUST_IMG_SERVER_DB_FILE` | SQLite 元数据索引文件 | `data/images.db` |
| `RUST_IMG_SERVER_THUMB_DIR` | JPEG 缩略图缓存目录 | `data/thumbnails` |
| `RUST_IMG_SERVER_WEBP_DIR` | 原图 WebP 缓存目录 | `data/webp` |
| `RUST_IMG_SERVER_API_KEYS_FILE` | API Key 状态文件（只存哈希、过期/最近使用时间，`0600`） | `data/api_keys.json` |

生产部署无需修改这些变量；如覆盖，路径必须位于 `/opt/work/data` 挂载下且对 uid/gid `1000:1000` 可写。`data/auth.json` 与 `data/api_keys.json` 随数据目录一起备份。

## 4. 升级

```bash
# 1. 备份数据目录与账号状态目录
sudo tar -C /srv/rust-img-server -czf /srv/rust-img-server/backup-$(date +%Y%m%d-%H%M%S).tar.gz uploads data

# 2. 修改 compose.yaml 中的固定 tag，例如 v1.4.0 -> v1.4.1
# 3. 拉取并重建
docker compose pull
docker compose up -d

# 4. 验证
docker compose ps
curl http://127.0.0.1:3000/readyz
docker compose logs --tail=100 rust-img-server
```

升级只允许修改固定 tag，然后 `pull` + `up -d`，不得在部署节点重新构建。升级默认保留上传目录内容，不得清空或重建。

## 5. 回滚

1. 把 `compose.yaml` 中的镜像 tag 改回上一个固定版本。
2. `docker compose pull && docker compose up -d`。
3. 如数据有问题，停止容器并用升级前备份恢复数据目录，再启动旧版本。
4. 检查 `/readyz`、日志和一次上传/读取链路。

已发布 tag 不可移动、删除或重打；发布错误时发下一个 PATCH 版本。

## 6. 备份与恢复

数据目录是纯 bind mount，直接对宿主机目录操作，不需要 `docker volume` 导出。

```bash
# 备份（建议先停止写入）
docker compose stop rust-img-server
sudo tar -C /srv/rust-img-server -czf /srv/rust-img-server/backup-$(date +%Y%m%d-%H%M%S).tar.gz uploads data
docker compose start rust-img-server

# 恢复
docker compose stop rust-img-server
sudo rm -rf /srv/rust-img-server/uploads /srv/rust-img-server/data
sudo tar -C /srv/rust-img-server -xzf /srv/rust-img-server/backup-YYYYmmdd-HHMMSS.tar.gz
sudo chown -R 1000:1000 /srv/rust-img-server/uploads /srv/rust-img-server/data
docker compose start rust-img-server
```

恢复后验证 `/readyz` 和一次上传/读取测试。

## 7. CDN 加速配置

本服务可能部署在 CDN（如腾讯云 EdgeOne、https://pic.feilewu.cn/）之后。接口已按缓存策略统一分类：

| 分类 | 路径 | 源站缓存头 | CDN 要求 |
| --- | --- | --- | --- |
| 管理/鉴权/上传/缩略图 API（含 v2） | `/api/*` | `private, no-store` | **不缓存 / 绕过缓存** |
| 公开图片入口（无后缀） | `/i/{id}` | `no-store`（`302` 到带后缀 URL，无 `Vary`） | 不缓存 |
| 公开图片缓存目标（带后缀） | `/i/{id}.webp`、`.png`、`.jpg`、`.jpeg`、`.gif` | `public, max-age=86400, immutable`（无 `Vary`） | 缓存 1 天；`/i/*` 无需新增规则（免费版可用） |
| 旧公开图片（迁移期） | `/uploads/*path` | `public, max-age=86400, immutable`（固定原图，无 `Vary`） | 缓存 1 天，迁移后移除 |
| Web 静态资源 | `/`、`/assets/*` | `no-cache` | `/assets/*` 按含 `?v=` 的完整 URL 缓存；`/` 遵循源站或部署后清理 |
| 健康检查 | `/healthz`、`/readyz` | `no-store` | 不缓存 |

- **关键要求**：使用 CDN 时必须关闭源站 Nginx/OpenResty 反向代理缓存（`proxy_cache off`），只保留 CDN 一层缓存；Nginx 只做转发，不要额外添加/覆盖 `Cache-Control` 头。两层缓存并存会导致 CDN 清缓存无效、已鉴权响应被 Nginx 缓存后泄露、旧版本输出缓存串用。
- **本方案不需要为 `/i/*` 新增 EdgeOne 规则**：EdgeOne 默认缓存策略只对 `200/206` 应用缓存规则、`302` 等状态码不缓存，且识别 `Cache-Control: no-store`/`max-age`；即使站点已有“忽略源站 `Cache-Control`、强制缓存 200 GET”规则（当前生产域名即如此），`302` 也不会缓存，`/i/{id}.{ext}` 的 `200 + public, max-age=86400, immutable` 按 URL 缓存 1 天，WebP 通过 `302 → /i/{id}.webp` 走 CDN。若忽略源站的强制缓存 200 规则未跟随源站 TTL，必须把图片规则的缓存时间设为 1 天或恢复遵循源站响应头，否则实际 TTL 仍由规则决定。前提是没有覆盖 `/i/*` 的不缓存/强制缓存规则；**现有 `/api/*`、`/thumbnail` 不缓存规则必须继续保留**，不能依赖源站 `private, no-store` 去对抗强制缓存 200 规则，否则已鉴权响应可能被边缘缓存并泄露给未鉴权访问。EdgeOne 免费版可用（按 URL 缓存，不依赖请求头 Cache Key）。
- 排查时注意区分：`EO-Cache-Status` 是 EdgeOne 缓存状态，`X-Cache` 往往来自 Nginx/OpenResty 反代缓存；`EO-Cache-Status: MISS` 同时出现 `X-Cache: HIT` 基本可确定存在上游反代缓存。
- EdgeOne 推荐规则、旧路径迁移和自检命令见 [docs/cdn.md](cdn.md)；每次发布后确认 `/` 已刷新到新的 `?v=` 静态资源版本。
- 升级到 v2 版本时启动会对现有 `data/images.db` 自动执行增量列迁移/回填（`id`/`mime`/宽高）并创建临时表 `legacy_image_aliases`（仅服务临时旧路径解析接口），升级前仍按流程备份 `uploads` 与 `data`；旧 `/uploads/*path` 在迁移期只返回原图字节，旧接口和临时解析接口/别名表需等业务迁移完成后再移除。
- 移除静态 token 的版本升级后，不再读取 token 环境变量；请从 `compose.yaml`/`.env` 删除旧 token 配置，并将仍使用静态 token 的客户端迁移为 API Key + v2 接口。旧管理接口只接受管理员会话 Cookie，API Key 访问会返回 `401`；已有 `data/api_keys.json` 中的 API Key 保持有效。
- **升级后清理 CDN `/i/*` 旧缓存并确认规则**：旧版 `/i/{id}` 可能已缓存 `200` 响应（含旧的按 `Accept` 协商内容或原图），旧图片响应可能按 1 年 TTL 缓存；部署后必须清一次 `/i/*` 缓存（必要时含 `/uploads/*`），移除或修正旧的 `/i/*` 缓存规则，确认 `/i/{id}` 返回 `302 + no-store`、`/i/{id}.{ext}` 返回 `200 + public, max-age=86400, immutable` 并由 CDN 缓存 1 天；同时确认 `/api/*` 与 `/thumbnail` 不缓存规则仍生效，忽略源站的强制缓存 200 规则已把图片 TTL 设为 1 天或恢复遵循源站。

## 8. 健康检查与排障

```bash
docker compose logs -f --tail=100 rust-img-server
curl http://127.0.0.1:3000/healthz
curl http://127.0.0.1:3000/readyz
```

- 容器启动失败：服务不再需要 token 环境变量；检查 `data/auth.json`、`data/api_keys.json` 是否为合法 JSON、数据目录是否可写，以及日志中的 SQLite/目录错误。
- 上传返回 500：确认宿主机上传目录属主为 `1000:1000` 且可写。
- 上传返回 401：v2 接口检查 `Authorization: Bearer <API Key>` 是否有效、未过期且未撤销；旧接口检查是否使用管理员会话 Cookie（API Key 不能访问旧接口），以及会话是否过期。
- 管理界面返回 `403 password_change_required`：当前账号尚未完成首次改密，先设置新密码；返回 403（非改密提示）：检查 Cookie 会话与 `X-CSRF-Token`。
- 首次改密提示保存失败/500：确认 `/srv/rust-img-server/data` 存在且属主为 `1000:1000` 可写。
- 启动失败且日志提示 media db / sqlite / 创建目录失败：确认 `/srv/rust-img-server/data` 属主为 `1000:1000` 且可写；数据库损坏时不要静默删除，先停止容器并保留现场，用备份恢复数据目录，或确认可重建索引后删除 `images.db`（启动会扫描 `uploads/` 重新对账，但账号状态 `auth.json` 不在此文件）。
- 缩略图返回 500：多为原图损坏或无法解码，或 `data/thumbnails` 不可写；检查容器日志中的 `image transform failed` 与磁盘空间。原图请求仍可用；WebP 转换失败会自动回退原图。
- CDN 后出现未鉴权访问 `/api/*` 返回 200 或旧页面/旧脚本：检查源站 Nginx/OpenResty 是否仍启用 `proxy_cache` 或改写 `Cache-Control`（使用 CDN 时必须关闭反代缓存），再检查 CDN 是否为 `/api/*` 配置了不缓存、是否缓存了旧 `/` 或忽略静态资源查询串；按 [docs/cdn.md](cdn.md) 修正并清理两层缓存。
- 缓存占用排查：`du -sh /srv/rust-img-server/data/thumbnails /srv/rust-img-server/data/webp`；缓存随删除原图自动清理，可停机后手工清理这两个缓存目录（会自动重新生成）。
- 拉取镜像失败：原样报告错误并停止，不要改用本地构建或其他 registry。
- Compose healthcheck 使用镜像内的 `wget -qO- http://127.0.0.1:3000/readyz`。
