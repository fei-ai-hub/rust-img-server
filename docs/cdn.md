# CDN 加速与接口缓存分类

本服务按“是否允许 CDN / 共享缓存”统一划分请求路径。核心原则：

- **动态与受保护接口统一放在 `/api/*`**：所有 `/api/*` 响应由路由层统一强制加上 `Cache-Control: private, no-store`，CDN 必须对 `/api/*` 不缓存（绕过缓存）。
- **公开图片内容**：
  - `GET /i/{id}`（无后缀，统一复制链接）：动态入口，按源图格式与 `Accept` 返回 `302` 重定向到带后缀 URL，响应 `Cache-Control: no-store`，不缓存、无 `Vary`。
  - `GET /i/{id}.{ext}`（带后缀，`ext` 为 `webp`/`png`/`jpg`/`jpeg`/`gif`）：实际图片内容，`Cache-Control: public, max-age=86400, immutable`（1 天），无 `Vary`，CDN 按 URL 缓存 1 天。
  - **`/i/*` 图片路径无需新增 EdgeOne 规则**：默认策略或现有“强制缓存 200 GET”规则下，`302` 都因非 `200/206` 不缓存，带后缀的 `200` 按 URL 缓存；WebP 通过 `302 → /i/{id}.webp` 自然走 CDN。EdgeOne 免费版可用（仅按 URL 缓存，不依赖 HTTP 请求头 Cache Key）。若站点已有忽略源站 `Cache-Control` 的强制缓存 200 规则，需把图片缓存时间设为 1 天或恢复遵循源站响应头，否则实际 TTL 由规则决定。
  - 旧 `GET /uploads/*path` 仅在迁移期保留，已降级为只返回原图字节（源站同 1 天公开缓存、无 `Vary`）。
- **健康检查保留根路径 `/healthz`、`/readyz`**：方便 Compose / 负载均衡探活，响应 `Cache-Control: no-store`，CDN 不缓存。
- **Web 静态资源**：`/` 与 `/assets/*` 源站 `Cache-Control: no-cache`，其中 `index.html` 引用的 CSS/JS 带版本查询参数（如 `?v=2.0.0`），升级后 URL 自动变化。
- **使用 CDN 时必须关闭源站侧 Nginx / OpenResty 反向代理缓存（`proxy_cache`）**：缓存只保留 CDN 一层；Nginx 仅做反向代理/转发，不缓存响应，也不额外添加或覆盖 `Cache-Control` 头。

## 接口分类

| 分类 | 路径 | 鉴权 | 源站 `Cache-Control` | CDN 建议 |
| --- | --- | --- | --- | --- |
| 管理 / 会话 / 图片操作 API（v2 + 旧版） | `GET/POST /api/v2/images`、`GET /api/v2/images/resolve`（临时旧路径解析）、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`；`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*` | v2：API Key Bearer 或会话 Cookie；旧接口与 `/api/v2/api-keys*`：仅管理员会话 Cookie（Cookie 非安全方法需 `X-CSRF-Token`，旧接口拒绝 API Key） | `private, no-store` | **不缓存 / 绕过缓存** |
| 旧版兼容别名 | `POST /upload`（同 `/api/upload`）；`GET /thumbnail?path=...`（`307` 跳转到 `/api/thumbnail?path=...`）；`GET /thumbnails/*path`（已移除，返回 `404`） | 同对应正式接口 | `no-store` | **不缓存 / 绕过缓存**；新接入只用 `/api/*` |
| 公开图片统一入口（无后缀） | `GET /i/{id}` | 无 | `no-store`（`302` 重定向） | 不缓存；默认缓存策略不会缓存 302 |
| 公开图片缓存目标（带后缀） | `GET /i/{id}.webp`、`.png`、`.jpg`、`.jpeg`、`.gif` | 无 | `public, max-age=86400, immutable`（1 天，无 `Vary`） | 按 URL 缓存 1 天；无需请求头/自定义 Cache Key |
| 旧公开图片兼容 | `GET /uploads/*path`（迁移期保留） | 无 | `public, max-age=86400, immutable`（1 天，固定原图，无 `Vary`） | 缓存 1 天；旧路径最终移除 |
| Web 界面静态资源 | `GET /`、`GET /assets/app.css`、`GET /assets/app.js` | 无 | `no-cache` | `/` 遵循源站或部署后清理；`/assets/*` 按含 `?v=` 的完整 URL 缓存 |
| 健康检查 | `GET /healthz`、`GET /readyz` | 无 | `no-store` | **不缓存** |

### 路径约定

- **`/api/*`**：只放管理、鉴权、上传、缩略图等需要动态处理/鉴权的接口；不要把受保护接口放到根路径或其他可被静态规则命中的路径。
- **`/api/v2/images`**：新的图片管理 API：`POST` 二进制上传（`Content-Type` 为图片类型，body ≤ 7 MiB）、`GET` 分页/搜索；`GET /api/v2/images/resolve?path=...` 为临时旧路径解析接口（仅查 SQLite，迁移后移除）；`DELETE /api/v2/images/{id}` 删除；`GET /api/v2/images/{id}/thumbnail` 缩略图。全部位于 `/api/*` 下，禁止 CDN 缓存。
- **`/i/{id}`**：无扩展名统一入口，不缓存；查数据库并确认原文件存在后按源 MIME 与 `Accept` 返回 `302 Found` 到带后缀 URL，无 `Vary`：
  - PNG：接受 `image/webp`（`q > 0`）→ `.webp`，否则 `.png`
  - JPEG：接受 `image/webp` → `.webp`，否则 `.jpg`
  - 已有 WebP → `.webp`
  - GIF → `.gif`（不转 WebP）
- **`/i/{id}.{ext}`**：带后缀缓存目标，`ext` 仅支持小写 `webp`、`png`、`jpg`、`jpeg`、`gif`：
  - `.webp`：PNG/JPEG 源图懒生成并缓存 WebP（质量 80，保留透明），失败回退原图与原 MIME；已有 WebP 原样返回；GIF/其他返回 `406`
  - `.png`：仅 PNG 源图返回原图；不匹配 `404`
  - `.jpg`/`.jpeg`：仅 JPEG 源图返回原图；不匹配 `404`
  - `.gif`：仅 GIF 源图返回原图；不匹配 `404`
  - 所有成功响应均带 `Content-Length`、`X-Content-Type-Options: nosniff`、`Cache-Control: public, max-age=86400, immutable`（1 天），无 `Vary`
- **`/api/thumbnail?path=<urlencoded>`**：旧版缩略图接口（迁移期保留）。旧 `/thumbnail?path=...` 返回 `307` 到 `/api/thumbnail?path=...`；旧 `/thumbnails/*path` 已移除。
- **`/api/upload` 与 `/upload`**：旧版 base64 JSON 上传接口（迁移期保留，不新增能力）；新接入使用 `POST /api/v2/images`。
- **`/uploads/*path`**：旧公开图片路径，仅在迁移期保留并固定返回原图字节（源站 1 天公开缓存、无 `Vary`）；不要把 API 或敏感文件放到 `uploads/`。
- **`/healthz`、`/readyz`**：运维探活路径，不迁入 `/api/`，但响应禁止缓存。

## 源站 Nginx / OpenResty 反代缓存（使用 CDN 时必须关闭）

**启用 CDN（如 EdgeOne）加速时，必须关闭源站侧 Nginx / OpenResty / Caddy 等反向代理的缓存（`proxy_cache`），不能让 Nginx 与 CDN 同时缓存。**

原因：

1. **绕过 CDN 清理**：CDN 控制台“清除缓存”只清 CDN 节点，不会清源站 Nginx 缓存，发布、删除图片或改密后仍可能拿到旧响应。
2. **鉴权泄漏**：Nginx `proxy_cache` 默认按 URL 缓存，不看 `Authorization`、Cookie 会话或 CSRF，容易缓存已鉴权的 `200` 响应并返回给未鉴权请求。
3. **缓存状态混淆**：Nginx 常添加 `X-Cache: HIT`，而 EdgeOne 自带 `EO-Cache-Status`；两者不一致时很难判断缓存发生在哪一层。
4. **旧输出串缓存**：`/i/{id}.{ext}` 的输出或重定向目标可能随版本演进；若 Nginx 或 CDN 保留旧缓存，可能在 1 天缓存期内继续返回旧格式，发布后需要清缓存。
5. **响应头被改写**：Nginx/OpenResty 若配置了 `add_header Cache-Control`、`more_set_headers`、`expires -1` 或 Lua `header_filter_by_lua*` 改写 `Cache-Control`，可能给响应统一插入 `no-cache`，导致 `/uploads/*`、`/i/*` 无法被 CDN 正常缓存。禁用 Nginx 自身缓存请用 `proxy_cache off`，不要用 `expires -1` 或添加 `Cache-Control: no-cache` 代替。

### 正确做法

- 使用 CDN 时，源站 Nginx 只做反向代理（TLS 终结/转发/客户端 IP 透传），**关闭缓存**：
  ```nginx
  location / {
      proxy_pass http://img-server:3000;
      proxy_cache off;          # 或直接删除该 location 的 proxy_cache 配置
      proxy_buffering on;
      # 不要额外添加 Cache-Control: no-cache
      # 如需在代理层限流/超时，可保留对应配置
  }
  ```
- 如果因故必须保留源站 Nginx 缓存，至少要对 `/api/*`、`/thumbnail`、`/upload`、`/healthz`、`/readyz` 完全关闭，并对带 Authorization/Cookie 的请求绕过；但**推荐直接关闭 Nginx 缓存，由 CDN 单层处理**：
  ```nginx
  proxy_cache off;
  # 若确实无法 off，至少：
  proxy_cache_bypass $http_authorization $cookie_img_server_session;
  proxy_no_cache $http_authorization $cookie_img_server_session;
  ```
- 不要把 Nginx 的 `Cache-Control` 头改写配置与源站策略混用；源站头已经按接口分类，CDN 负责按 CDN 规则执行。
- 修改后清理 Nginx 缓存目录（如有）并 reload；再清一次 CDN 缓存。

检查源站是否存在反代缓存：

```bash
nginx -T | grep -nE 'proxy_cache|proxy_cache_path|proxy_cache_key|proxy_cache_bypass|proxy_no_cache|proxy_ignore_headers|add_header|expires|more_set_headers|header_filter_by_lua|body_filter_by_lua|Cache-Control|x-cache'
# OpenResty 如使用独立 Lua 文件，也搜索：
grep -RInE 'Cache-Control|no-cache|X-Cache|proxy_cache|ngx\.header' /etc/nginx /etc/openresty /usr/local/openresty 2>/dev/null
```

故障特征：域名响应同时出现 `EO-Cache-Status: MISS` 和 `X-Cache: HIT`，或鉴权 `200` 响应被未鉴权请求复用，或 `/uploads/*`、`/i/*` 响应被插入 `no-cache`，优先排查 Nginx/反代层缓存及响应头改写。

## EdgeOne 图片缓存：`/i/*` 无需新增规则（须保留既有 API 防护）

本项目采用“无后缀 302 重定向 + 带后缀 URL 缓存”的设计，**不需要为 `/i/*` 新增规则引擎规则或自定义 Cache Key**；EdgeOne 免费版即可按 URL 缓存带后缀图片。带后缀图片源站头为 `Cache-Control: public, max-age=86400, immutable`（1 天）。注意：免新增规则仅针对图片路径；如果站点已有“忽略源站 `Cache-Control`、强制缓存 200 GET”的规则（当前生产 `pic.feilewu.cn` 即如此），**必须继续保留 `/api/*`、`/thumbnail` 等不缓存规则**，不能依赖源站 `private, no-store` 来阻止强制缓存；同时把该规则对图片的缓存时间设为 1 天或恢复遵循源站 `max-age`，否则源站 1 天设置会被规则覆盖。

EdgeOne 默认缓存策略的行为：

1. 缓存规则只对源站 `200/206` 生效；`404` 默认缓存 10 秒；其他状态码（包括 `302/307`）不缓存。
2. 源站响应带 `Cache-Control: private`、`no-store` 或 `no-cache` 时不缓存；带 `s-maxage`、`max-age` 或 `Expires` 时按对应时间缓存。
3. 默认 Cache Key 为请求 URL + 查询字符串，不包含 `Accept` 等请求头。

对应到本服务：

- `GET /i/{id}` 返回 `302` + `Cache-Control: no-store` → EdgeOne 不缓存该重定向：默认策略因非 `200/206` 不缓存；即使站点配置了“强制缓存 200 GET”规则，`302` 不是 200 也不会被缓存。`no-store` 同时阻止浏览器缓存。
- `GET /i/{id}.webp` / `.png` / `.jpg` / `.jpeg` / `.gif` 返回 `200` + `Cache-Control: public, max-age=86400, immutable` → 默认策略按 `max-age` 缓存 1 天；若站点已有强制缓存 200 GET 规则，则该 200 按站点规则缓存（若规则忽略源站头，需把 TTL 设为 1 天或恢复遵循源站）。两种情况下 URL 本身都区分格式，无需自定义 Cache Key。
- 浏览器每次访问无后缀链接会先拿到一个不缓存的 `302`，随后请求带后缀 URL；第二次起带后缀 URL 由 CDN 直接返回（可观察 `EO-Cache-Status: HIT`），WebP 由此走 CDN 缓存与分发。

### 前提条件（避免覆盖图片缓存或削弱 API 防护）

- 检查 EdgeOne 的全局节点缓存策略与已有规则：
  - 全局保持默认（遵循源站 `Cache-Control`）时可直接工作；若改为“忽略源站 Cache-Control / 缓存全部 200”，必须确保图片 TTL 为 1 天且不破坏 `/api/*`、`/thumbnail` 不缓存规则。
  - 如果已有“忽略源站 `Cache-Control`、强制缓存 200 GET”的规则（当前生产 `pic.feilewu.cn` 即如此），`302` 仍不会缓存，带后缀 `200` 可被缓存；**必须确认 `/api/*`、`/thumbnail` 的既有不缓存规则继续生效**，否则已鉴权的 200 响应（如 `/api/images`）会被强制缓存并可能泄露给未鉴权访问；同时把图片缓存 TTL 配置为 1 天或恢复遵循源站 `max-age`，不要继续使用 1 年。不要为本次方案删除这些防护规则。
- **不要存在 `/i/*` 的“不缓存”或“强制缓存”规则/自定义 Cache Key 规则**；如果之前配置过（例如为旧的 `Accept` 协商配置的规则），需删除，否则会覆盖带后缀 URL 的缓存策略。
- 源站 Nginx/OpenResty 必须关闭 `proxy_cache`，不得额外注入或覆盖 `Cache-Control`（尤其不要注入 `no-cache`）。
- **升级后清一次旧缓存**：发布前 `/i/{id}` 可能已缓存了 `200` 响应或旧的按 `Accept` 协商响应，且旧图片可能按 1 年 TTL 缓存；部署后必须清理 `/i/*` 缓存（必要时含 `/uploads/*` 或整个站点缓存），并确认/调整忽略源站的强制缓存 200 规则为 1 天或遵循源站，之后 `/i/*` 按 URL 缓存 1 天且无需新增规则。
- 默认 `404` 缓存 10 秒；不存在的 ID/后缀返回 `404` 时最多缓存 10 秒，不影响正常图片。
- **WebP 转换失败回退**：`.webp` 转换/缓存失败时返回原图字节与原 MIME，但仍为 `200` + `immutable`（`max-age=86400`），CDN 会按该 `.webp` URL 缓存原图响应直到缓存过期；修复缓存目录/源图问题后需清理对应 URL 缓存。

### EdgeOne 检查清单

- [ ] **源站 Nginx/OpenResty 反代缓存已关闭（`proxy_cache off`），且未额外注入/覆盖 `Cache-Control` 头。**
- [ ] EdgeOne 全局节点缓存策略为默认（遵循源站 `Cache-Control`），或已确认现有“忽略源站 `Cache-Control`、强制缓存 200 GET”规则的图片 TTL 为 1 天（或恢复遵循源站）且与 `/api/*`、`/thumbnail` 不缓存规则并存。
- [ ] 没有针对 `/i/*` 的不缓存/强制缓存/自定义 Cache Key 规则覆盖图片缓存策略（旧的 `Accept` 缓存规则已清理）。
- [ ] `/api/*` 响应不会命中缓存：未鉴权访问 `/api/images` 始终 `401`，不会在鉴权请求之后命中缓存返回 `200`；`/thumbnail` 不缓存。
- [ ] `/assets/*` 缓存键包含查询串（保留 `?v=`）；`/upload`、`/healthz`、`/readyz` 不缓存。
- [ ] 升级后已清理 `/i/*` 旧缓存（必要时含 `/uploads/*`），`/i/{id}` 返回 `302` + `no-store`，`/i/{id}.{ext}` 返回 `200` + `public, max-age=86400, immutable`（1 天）且后续命中 CDN。
- [ ] EdgeOne 免费版按 URL 缓存即可（不使用 HTTP 请求头 Cache Key）。

### 快速自检命令

```bash
# 0) 源站 Nginx 反代缓存应为关闭状态
nginx -T 2>/dev/null | grep -nE 'proxy_cache|add_header Cache-Control|more_set_headers' || true

# 1) 无后缀入口：302 到带后缀 URL，且不缓存、无 Vary
curl -sSI https://<domain>/i/<id> | grep -iE 'HTTP/|location|cache-control|vary'
curl -sSI -H 'Accept: image/webp' https://<domain>/i/<id> | grep -iE 'HTTP/|location|cache-control|vary'

# 2) 带后缀缓存目标：200、缓存 1 天、无 Vary；查看 EO-Cache-Status 是否由 MISS 变 HIT
curl -sSI https://<domain>/i/<id>.png | grep -iE 'HTTP/|content-type|cache-control|vary|eo-cache-status'
curl -sSI https://<domain>/i/<id>.webp | grep -iE 'HTTP/|content-type|cache-control|vary|eo-cache-status'

# 3) 健康检查不可缓存
curl -sSI https://<domain>/healthz | grep -i cache-control   # no-store

# 4) 管理 API 未鉴权必须 401，且响应带 private, no-store
curl -sSI https://<domain>/api/images | grep -iE 'HTTP/|cache-control|www-authenticate'
curl -sSI 'https://<domain>/api/thumbnail?path=x.png' | grep -iE 'HTTP/|cache-control'
```

## 显式 CDN 规则（按站点策略保留/补充）

`/i/*` 图片路径不需要额外规则。但若站点存在“忽略源站 `Cache-Control`、强制缓存 200 GET”的规则（当前生产站点即如此），以下 `/api/*`、`/thumbnail` 不缓存规则是**必需**的，不是可选项；其他规则可按需补充（不要覆盖 `/i/*` 的缓存行为）：

1. **`/api/*`：不缓存（绕过 CDN 缓存，强制回源）**，覆盖 `/api/v2/images*`、`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*`。
2. **旧兼容路径：不缓存**：`/upload`、`/thumbnail`（`307`）、`/thumbnails/*`（`404`）。
3. **`/healthz`、`/readyz`：不缓存**。
4. **`/assets/*`：按完整 URL（包含查询串）缓存**；`/` 遵循源站 `no-cache` 或部署后清理。
5. **`/i/*`：保持默认策略即可**；如确需规则，仅针对带后缀 URL（`.webp`/`.png`/`.jpg`/`.jpeg`/`.gif`）设置 1 天缓存，且不要覆盖无后缀 `/i/{id}` 的 `302`/`no-store` 行为；若已有忽略源站的强制缓存 200 规则，将其 TTL 设为 1 天或恢复遵循源站。
6. **`/uploads/*`：迁移期旧公开图片**固定返回原图字节（无 `Vary`，源站 1 天公开缓存），可按 URL 缓存；旧接口流量归零后关闭。
