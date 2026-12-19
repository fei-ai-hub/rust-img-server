# CDN 加速与接口缓存分类

本服务按“是否允许 CDN / 共享缓存”统一划分请求路径。核心原则：

- **动态与受保护接口统一放在 `/api/*`**：所有 `/api/*` 响应由路由层统一强制加上 `Cache-Control: private, no-store`，CDN 必须对 `/api/*` 不缓存（绕过缓存）。
- **公开图片内容**：统一访问地址为 `GET /i/{id}`（无扩展名，不随 `Accept` 变化、不发送 `Vary`）：PNG/JPEG 源图懒生成并返回 WebP，已有 WebP 原样返回，GIF 保留原动图，转换失败回退原图；`GET /i/{id}/original` 固定返回原图字节与存储 MIME。两条 URL 均可被 CDN 按 URL 长缓存；PNG/JPEG 源图的 WebP 响应直接随 `/i/{id}` 走 CDN 缓存和分发，**无需 HTTP 请求头缓存键**，EdgeOne 免费版可用。旧 `GET /uploads/*path` 仅在迁移期保留，已降级为只返回原图字节。
- **健康检查保留根路径 `/healthz`、`/readyz`**：方便 Compose / 负载均衡探活，响应 `Cache-Control: no-store`，CDN 不缓存。
- **Web 静态资源**：`/` 与 `/assets/*` 源站 `Cache-Control: no-cache`，其中 `index.html` 引用的 CSS/JS 带版本查询参数（如 `?v=1.7.0`），升级后 URL 自动变化。
- **使用 CDN 时必须关闭源站侧 Nginx / OpenResty 反向代理缓存（`proxy_cache`）**：缓存只保留 CDN 一层；Nginx 仅做反向代理/转发，不缓存响应，也不额外添加或覆盖 `Cache-Control` 头。

## 接口分类

| 分类 | 路径 | 鉴权 | 源站 `Cache-Control` | CDN 建议 |
| --- | --- | --- | --- | --- |
| 管理 / 会话 / 图片操作 API（v2 + 旧版） | `GET/POST /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`；`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*` | Bearer token 或会话 Cookie（Cookie 非安全方法需 `X-CSRF-Token`） | `private, no-store` | **不缓存 / 绕过缓存** |
| 旧版兼容别名 | `POST /upload`（同 `/api/upload`）；`GET /thumbnail?path=...`（`307` 跳转到 `/api/thumbnail?path=...`）；`GET /thumbnails/*path`（已移除，返回 `404`） | 同对应正式接口 | `no-store` | **不缓存 / 绕过缓存**；新接入只用 `/api/*` |
| 新公开图片访问 | `GET /i/{id}`（统一最佳格式：PNG/JPEG→WebP、WebP 原样、GIF 保留）、`GET /i/{id}/original`（原图字节） | 无 | `public, max-age=31536000, immutable`（无 `Vary`） | 可长缓存；按 URL 缓存，PNG/JPEG 的 WebP 响应随 `/i/{id}` 走 CDN，无需自定义请求头缓存键 |
| 旧公开图片兼容 | `GET /uploads/*path`（迁移期保留） | 无 | `public, max-age=31536000, immutable`（固定原图，无 `Vary`） | 可长缓存；旧路径最终移除 |
| Web 界面静态资源 | `GET /`、`GET /assets/app.css`、`GET /assets/app.js` | 无 | `no-cache` | `/` 遵循源站或部署后清理；`/assets/*` 按含 `?v=` 的完整 URL 缓存 |
| 健康检查 | `GET /healthz`、`GET /readyz` | 无 | `no-store` | **不缓存** |

### 路径约定

- **`/api/*`**：只放管理、鉴权、上传、缩略图等需要动态处理/鉴权的接口；不要把受保护接口放到根路径或其他可被静态规则命中的路径。
- **`/api/v2/images`**：新的图片管理 API：`POST` 二进制上传（`Content-Type` 为图片类型，body ≤ 7 MiB）、`GET` 分页/搜索；`DELETE /api/v2/images/{id}` 删除；`GET /api/v2/images/{id}/thumbnail` 缩略图。全部位于 `/api/*` 下，禁止 CDN 缓存。
- **`/i/{id}`**：统一公开图片访问地址，无扩展名、无 `Vary`、不随 `Accept` 变化。PNG/JPEG 源图懒生成缓存 WebP（质量 80，保留透明），成功返回 `image/webp`，失败回退原图；已有 WebP 原样返回；GIF 保留原动图 `image/gif`。用户复制链接和前端统一使用该 URL，无需知道是否存在 WebP 变体。CDN 按该 URL 缓存并直接分发 WebP 响应。
- **`/i/{id}/original`**：固定返回原始文件字节与存储 MIME（不转换、不随 `Accept` 变化），同样无 `Vary`、公开长缓存；供脚本或需要原图的调用方使用。不提供独立的 `/i/{id}/webp` 变体路由（访问返回 `404`）。
- **`/api/thumbnail?path=<urlencoded>`**：旧版缩略图接口（迁移期保留）。旧 `/thumbnail?path=...` 返回 `307` 到 `/api/thumbnail?path=...`；旧 `/thumbnails/*path` 已移除。
- **`/api/upload` 与 `/upload`**：旧版 base64 JSON 上传接口（迁移期保留，不新增能力）；新接入使用 `POST /api/v2/images`。
- **`/uploads/*path`**：旧公开图片路径，仅在迁移期保留并固定返回原图字节；不要把 API 或敏感文件放到 `uploads/`。
- **`/healthz`、`/readyz`**：运维探活路径，不迁入 `/api/`，但响应禁止缓存。

## 源站 Nginx / OpenResty 反代缓存（使用 CDN 时必须关闭）

**启用 CDN（如 EdgeOne）加速时，必须关闭源站侧 Nginx / OpenResty / Caddy 等反向代理的缓存（`proxy_cache`），不能让 Nginx 与 CDN 同时缓存。**

原因：

1. **绕过 CDN 清理**：CDN 控制台“清除缓存”只清 CDN 节点，不会清源站 Nginx 缓存，发布、删除图片或改密后仍可能拿到旧响应。
2. **鉴权泄漏**：Nginx `proxy_cache` 默认按 URL 缓存，不看 `Authorization`、Cookie 会话或 CSRF，容易缓存已鉴权的 `200` 响应并返回给未鉴权请求。
3. **缓存状态混淆**：Nginx 常添加 `X-Cache: HIT`，而 EdgeOne 自带 `EO-Cache-Status`；两者不一致时很难判断缓存发生在哪一层。
4. **旧输出串缓存**：`/i/{id}` 的输出会随版本演进（例如 PNG/JPEG 源图从返回原图改为返回 WebP）；若 Nginx 或 CDN 保留了旧缓存，可能在 `immutable` 长缓存期内继续返回旧格式，发布后需要清缓存。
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

## CDN 配置建议（EdgeOne / Nginx 通用）

CDN 的缓存规则优先级高于源站响应头。**不能只依赖源站的 `Cache-Control: private, no-store`**；如果在 CDN 上配置了“忽略源站 Cache-Control”或“缓存全部 200 响应”，已鉴权的 `/api/images`、`/api/thumbnail` 响应可能被边缘缓存并返回给未鉴权请求。

### 推荐规则（按优先级从高到低）

1. **`/api/*`：不缓存（绕过 CDN 缓存，强制回源）**
   - 匹配路径前缀 `/api/`，缓存行为设为“不缓存”，不要开启“忽略源站 Cache-Control”。
   - 覆盖：`/api/v2/images*`、`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*`。
2. **旧兼容路径：不缓存**
   - `/upload`、`/thumbnail`（`307`）、`/thumbnails/*`（`404`）全部绕过缓存。
3. **`/healthz`、`/readyz`：不缓存**
4. **`/`：遵循源站 `no-cache`，或不缓存**
   - 如果设置为短 TTL，每次发布后必须清理 `/` 缓存，否则旧 HTML 可能继续引用旧版本静态资源。
5. **`/assets/*`：按完整 URL（包含查询串）缓存**
   - 保留查询串作为缓存键的一部分（`app.js?v=...`）；每次发布新版本会更换 `?v=`，无需清理旧 JS/CSS。
   - 不要忽略查询串，否则会命中旧版本脚本。
6. **`/i/*`：公开图片可长缓存（例如 7–30 天）**
   - `/i/{id}` 返回统一最佳格式（PNG/JPEG 源图输出 WebP），CDN 直接按 `/i/{id}` 这个 URL 缓存响应即可：首次回源拿到 WebP 后，后续请求由 CDN 边缘直接返回 WebP；**无需配置自定义 Cache Key 请求头**，EdgeOne 免费版的默认 URL+查询字符串缓存策略即可正常工作。
   - `/i/{id}/original` 固定输出原图，也按 URL 独立缓存；不要把 `/original` 重写到 `/i/{id}`。
   - 不要配置忽略路径或改写 `Content-Type`；如发布新版本改变了 `/i/{id}` 的输出格式（例如从原图改为 WebP），必须清理 `/i/*` 缓存，避免旧缓存继续命中。
7. **`/uploads/*`：迁移期旧公开图片**
   - 固定返回原图字节（无 `Vary`），可按原图 URL 直接缓存；旧接口流量归零后按迁移计划关闭。

### EdgeOne 检查清单

- [ ] **源站 Nginx/OpenResty 反代缓存已关闭（`proxy_cache off`），且未额外注入/覆盖 `Cache-Control` 头。**
- [ ] `/api/*` 规则为“不缓存 / 绕过缓存”，且没有开启“忽略源站 Cache-Control”。
- [ ] `/thumbnail`、`/upload`、`/healthz`、`/readyz` 不缓存。
- [ ] `/assets/*` 缓存键包含查询串（保留 `?v=`）。
- [ ] `/i/{id}` 按默认 URL 缓存即可，PNG/JPEG 的 WebP 响应随该 URL 走 CDN；无需自定义请求头缓存键（EdgeOne 免费版可用）；`/i/{id}/original` 按 URL 独立缓存。
- [ ] 修改规则或升级改变 `/i/{id}` 输出格式后清理一次 `/i/*` 站点缓存（尤其旧 `/i/*` 原图/Accept 协商缓存、旧 `/thumbnails/*`、`/thumbnail`、`/api/*` 已缓存响应）。
- [ ] 发布后验证未鉴权请求 `/api/images`、`/api/thumbnail?path=...` 始终返回 `401`，不会在鉴权请求之后命中缓存返回 `200`。

### EdgeOne 配置说明（免费版可用，WebP 走 CDN）

格式已由服务端自动决定，**不需要把 `Accept` 请求头加入自定义 Cache Key**，因此 EdgeOne 免费版套餐也可以让 WebP 通过 CDN 缓存和分发：

- `/i/{id}`：统一公开链接；PNG/JPEG 源图在首次回源（或缓存未命中）时由源站懒生成 WebP，CDN 把返回的 WebP 响应按 `/i/{id}` URL 缓存，后续命中直接从 CDN 边缘返回 `Content-Type: image/webp`。
- `/i/{id}/original`：固定原图字节，按 URL 独立缓存。
- 响应均无 `Vary`；不要把 `/i/{id}` 或 `/original` 重写合并，也不要在 Nginx/边缘层按 `Accept` 改写或覆盖 `Content-Type`、`Cache-Control`。
- 如果之前缓存过旧版 `/i/*`（原图或按 `Accept` 协商的响应），升级后必须清一次 `/i/*` 缓存，避免 `immutable` 长缓存继续返回旧格式。

### 快速自检命令

```bash
# 0) 源站 Nginx 反代缓存应为关闭状态
nginx -T 2>/dev/null | grep -nE 'proxy_cache|add_header Cache-Control|more_set_headers' || true

# 1) 健康检查不可缓存
curl -sSI https://<domain>/healthz | grep -i cache-control   # no-store

# 2) 管理 API 未鉴权必须 401，且响应带 private, no-store
curl -sSI https://<domain>/api/images | grep -iE 'HTTP/|cache-control|www-authenticate'
curl -sSI 'https://<domain>/api/thumbnail?path=x.png' | grep -iE 'HTTP/|cache-control'

# 3) 先鉴权请求 200，再未鉴权请求必须仍是 401（防止共享缓存泄漏）
# 4) /i/{id} 输出最佳格式（PNG/JPEG 源图为 image/webp），无 Vary；连续请求观察 EO-Cache-Status
curl -sSI https://<domain>/i/<id> | grep -iE 'content-type|cache-control|vary|eo-cache-status'
curl -sSI https://<domain>/i/<id> | grep -iE 'content-type|eo-cache-status'
# 5) /i/{id}/original 固定原图，无 Vary
curl -sSI https://<domain>/i/<id>/original | grep -iE 'content-type|cache-control|vary'
```
