# CDN 加速与接口缓存分类

本服务按“是否允许 CDN / 共享缓存”统一划分请求路径。核心原则：

- **动态与受保护接口统一放在 `/api/*`**：所有 `/api/*` 响应由路由层统一强制加上 `Cache-Control: private, no-store`，CDN 必须对 `/api/*` 不缓存（绕过缓存）。
- **公开图片内容**：新访问地址为 `GET /i/{id}`（无扩展名），可被 CDN 长缓存；响应带 `Vary: Accept`，CDN 必须区分 WebP 与原图表示。旧 `GET /uploads/*path` 仅在迁移期保留，已降级为只返回原图字节（不做 WebP 协商、不发送 `Vary: Accept`）。
- **健康检查保留根路径 `/healthz`、`/readyz`**：方便 Compose / 负载均衡探活，响应 `Cache-Control: no-store`，CDN 不缓存。
- **Web 静态资源**：`/` 与 `/assets/*` 源站 `Cache-Control: no-cache`，其中 `index.html` 引用的 CSS/JS 带版本查询参数（如 `?v=1.7.0`），升级后 URL 自动变化。
- **使用 CDN 时必须关闭源站侧 Nginx / OpenResty 反向代理缓存（`proxy_cache`）**：缓存只保留 CDN 一层；Nginx 仅做反向代理/转发，不缓存响应，也不额外添加或覆盖 `Cache-Control` 头。

## 接口分类

| 分类 | 路径 | 鉴权 | 源站 `Cache-Control` | CDN 建议 |
| --- | --- | --- | --- | --- |
| 管理 / 会话 / 图片操作 API（v2 + 旧版） | `GET/POST /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`；`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*` | Bearer token 或会话 Cookie（Cookie 非安全方法需 `X-CSRF-Token`） | `private, no-store` | **不缓存 / 绕过缓存** |
| 旧版兼容别名 | `POST /upload`（同 `/api/upload`）；`GET /thumbnail?path=...`（`307` 跳转到 `/api/thumbnail?path=...`）；`GET /thumbnails/*path`（已移除，返回 `404`） | 同对应正式接口 | `no-store` | **不缓存 / 绕过缓存**；新接入只用 `/api/*` |
| 新公开图片访问 | `GET /i/{id}` | 无 | `public, max-age=31536000, immutable`；`Vary: Accept` | 可长缓存，**必须区分 `Accept`（WebP/原图）** |
| 旧公开图片兼容 | `GET /uploads/*path`（迁移期保留） | 无 | `public, max-age=31536000, immutable`；不返回 `Vary: Accept`（固定原图） | 可长缓存；旧路径最终移除 |
| Web 界面静态资源 | `GET /`、`GET /assets/app.css`、`GET /assets/app.js` | 无 | `no-cache` | `/` 遵循源站或部署后清理；`/assets/*` 按含 `?v=` 的完整 URL 缓存 |
| 健康检查 | `GET /healthz`、`GET /readyz` | 无 | `no-store` | **不缓存** |

### 路径约定

- **`/api/*`**：只放管理、鉴权、上传、缩略图等需要动态处理/鉴权的接口；不要把受保护接口放到根路径或其他可被静态规则命中的路径。
- **`/api/v2/images`**：新的图片管理 API：`POST` 二进制上传（`Content-Type` 为图片类型，body ≤ 7 MiB）、`GET` 分页/搜索；`DELETE /api/v2/images/{id}` 删除；`GET /api/v2/images/{id}/thumbnail` 缩略图。全部位于 `/api/*` 下，禁止 CDN 缓存。
- **`/i/{id}`**：新的公开图片访问路径，无扩展名；按 `Accept` 返回原图或 WebP，支持 CDN 长缓存。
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
4. **WebP 协商串缓存**：Nginx 默认不会按 `Vary: Accept` 区分缓存对象，可能把 WebP 和原图混用。
5. **响应头被改写**：Nginx/OpenResty 若配置了 `add_header Cache-Control`、`more_set_headers`、`expires -1` 或 Lua `header_filter_by_lua*` 改写 `Cache-Control`，可能给响应统一插入 `no-cache`，导致 `/uploads/*` 无法被 CDN 缓存。禁用 Nginx 自身缓存请用 `proxy_cache off`，不要用 `expires -1` 或添加 `Cache-Control: no-cache` 代替。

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

故障特征：域名响应同时出现 `EO-Cache-Status: MISS` 和 `X-Cache: HIT`，或鉴权 `200` 响应被未鉴权请求复用，或 `/uploads/*` 响应被插入 `no-cache`，优先排查 Nginx/反代层缓存及响应头改写。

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
6. **`/i/*`：新公开图片可长缓存（例如 7–30 天）**
   - **必须正确处理 `Vary: Accept`**：本服务会按 `Accept` 返回 WebP（`image/webp`）或原图。请在 CDN 缓存键中纳入 `Accept`（至少区分“包含 `image/webp`”与“其他”），或选择对 `/i/*` 不缓存，避免把 WebP 响应发给不支持 WebP 的客户端或反之。
   - 如果 CDN 的缓存键配置不支持请求头，请先对 `/i/*` 关闭强制缓存，确认后再调整。
7. **`/uploads/*`：迁移期旧公开图片**
   - 已固定返回原图字节（不协商 WebP，不发 `Vary: Accept`），可按原图 URL 直接缓存；旧接口流量归零后按迁移计划关闭。

### EdgeOne 检查清单

- [ ] **源站 Nginx/OpenResty 反代缓存已关闭（`proxy_cache off`），且未额外注入/覆盖 `Cache-Control` 头。**
- [ ] `/api/*` 规则为“不缓存 / 绕过缓存”，且没有开启“忽略源站 Cache-Control”。
- [ ] `/thumbnail`、`/upload`、`/healthz`、`/readyz` 不缓存。
- [ ] `/assets/*` 缓存键包含查询串（保留 `?v=`）。
- [ ] `/i/*` 缓存键区分 `Accept`，或关闭缓存；`/uploads/*` 迁移期可按固定原图缓存。
- [ ] 修改规则后清理一次站点缓存（尤其旧 `/thumbnails/*`、`/thumbnail`、`/api/*` 已缓存响应）。
- [ ] 发布后验证未鉴权请求 `/api/images`、`/api/thumbnail?path=...` 始终返回 `401`，不会在鉴权请求之后命中缓存返回 `200`。

### EdgeOne 规则引擎：为 `/i/*` 配置自定义 Cache Key（加入 `Accept`）

> **套餐限制**：EdgeOne 免费版套餐的自定义 Cache Key 仅支持查询字符串（保留/忽略所有参数）和忽略大小写，**不支持 HTTP 请求头、Cookie 或请求协议**；需升级个人版及以上才支持把 `Accept` 请求头加入缓存键。免费版若无法升级，应把 `/i/*` 配置为不缓存，或改用按 URL 参数区分格式的方案，避免 WebP/原图串缓存。

EdgeOne 站点级“自定义 Cache Key”只支持查询字符串和忽略大小写；要把 HTTP 请求头加入缓存键，必须使用**规则引擎**：

1. 登录 EdgeOne 控制台，进入站点 `pic.feilewu.cn` → **站点加速** → **规则引擎**。
2. 单击**创建规则** → **新增空白规则**。
3. 匹配条件：
   - Host 匹配 `pic.feilewu.cn`
   - 并且 URL Path 匹配 `/i/*`（只作用于新的无扩展名公开访问接口）
4. 单击**操作** → 选择 **自定义 Cache Key**。
5. 在“HTTP 请求头”类型下添加请求头 **`Accept`**（保持查询字符串默认全部保留或不影响 `/i/{id}`；只把 `Accept` 加入缓存键，不要配置成固定值）。
6. 单击**保存并发布**（只保存不发布不会生效）。
7. **清除缓存**：清理整个站点缓存，或至少清理 `/i/*` 的旧缓存（之前按 URL-only 缓存的 PNG/WebP 必须先清掉）。
8. 验证（使用两个不同 `Accept`，顺序可反）：

   ```bash
   # 应返回 image/webp，Vary: Accept
   curl -sSI -H 'Accept: image/webp' https://pic.feilewu.cn/i/<id> \
     | grep -iE 'HTTP/|content-type|vary|eo-cache-status'

   # 再次请求不带 Accept 应返回原始 image/png，而不是 WebP
   curl -sSI https://pic.feilewu.cn/i/<id> \
     | grep -iE 'HTTP/|content-type|vary|eo-cache-status'

   # 重复一次应分别命中各自缓存（第二次开始 EO-Cache-Status: HIT）
   ```

说明：

- 若把完整 `Accept` 原样加入缓存键，不同浏览器/版本的 `Accept` 字符串会产生多个缓存变体，功能正确但命中率可能下降；仍需保证至少 WebP 与不支持 WebP 的请求不会串用。
- 若后续要求更高缓存命中率，可以再引入规范化表示（例如按明确格式的查询参数/独立路径），但这会改变“仅 URL+Accept 协商”的约定。
- 如果 EdgeOne 套餐/控制台不提供自定义 Cache Key 的 HTTP 请求头能力，则对 `/i/*` 配置“不缓存”，只让公开图片走源站，避免 WebP/原图串用。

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
# 4) 新公开 /i/{id} 带/不带 Accept: image/webp 的 Content-Type 与 Vary 正确
curl -sSI https://<domain>/i/<id> | grep -iE 'content-type|vary|cache-control'
curl -sSI -H 'Accept: image/webp' https://<domain>/i/<id> | grep -iE 'content-type|vary'
```
