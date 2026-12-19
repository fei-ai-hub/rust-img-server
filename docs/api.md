# rust-img-server API

基础地址示例：`http://127.0.0.1:3000`

## 接口分类与缓存策略

| 分类 | 路径 | 源站缓存头 | CDN 要求 |
| --- | --- | --- | --- |
| 管理/会话/上传/缩略图/API Key API（v2 + 旧版） | `/api/*`（`/api/v2/images*`、`/api/v2/api-keys*`、`/api/images*`、`/api/upload`、`/api/thumbnail`、`/api/session*`） | `private, no-store` | **不缓存 / 绕过缓存** |
| 兼容别名 | `POST /upload`（同 `/api/upload`）；`GET /thumbnail?path=...`（`307` 到 `/api/thumbnail?path=...`）；`/thumbnails/*path`（`404`） | `no-store` | 不缓存 |
| 公开图片统一入口（无后缀） | `GET /i/{id}`（`302` 重定向到带后缀 URL） | `no-store`（无 `Vary`） | 不缓存 |
| 公开图片缓存目标（带后缀） | `GET /i/{id}.webp`、`.png`、`.jpg`、`.jpeg`、`.gif` | `public, max-age=86400, immutable`（无 `Vary`） | 缓存 1 天（86400 秒）；无需请求头缓存键 |
| 旧公开图片（迁移期） | `GET /uploads/*path` | `public, max-age=86400, immutable`；固定原图、无 `Vary` | 缓存 1 天（86400 秒），迁移完成后移除 |
| Web 静态资源 | `/`、`/assets/app.css`、`/assets/app.js` | `no-cache` | `/` 遵循源站或部署后清理；`/assets/*` 按含 `?v=` 完整 URL 缓存 |
| 健康检查 | `/healthz`、`/readyz` | `no-store` | 不缓存 |

- 所有 `/api/*` 响应统一带 `Cache-Control: private, no-store`，并已在路由层强制设置；不要把需要绕过 CDN 缓存的接口放在 `/api/` 之外。
- 详细的 CDN/EdgeOne 配置与旧路径迁移见 [docs/cdn.md](cdn.md)。

## 鉴权

- 新管理 API 使用 `/api/v2/images*`：`POST /api/v2/images`（二进制上传）、`GET /api/v2/images`、`DELETE /api/v2/images/{id}`、`GET /api/v2/images/{id}/thumbnail`，支持 `Authorization: Bearer <API Key>` 或有效管理员会话 Cookie（详见“会话与账户”）。
- 临时迁移接口 `GET /api/v2/images/resolve?path=<旧路径或旧URL>` 沿用新 API 鉴权，仅从 SQLite 解析旧 `/uploads/*` 路径到新 `/i/{id}` 地址、ID 和带后缀链接；不扫描磁盘，迁移完成后与旧接口一起移除。
- 旧管理接口 `POST /api/upload`（及 `/upload` 别名）、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail?path=...` 在迁移期保留并冻结，**只接受管理员会话 Cookie**；带 `Authorization` 头或 API Key Bearer 访问返回 `401` 并带 `WWW-Authenticate: Bearer`。
- Bearer 仅接受 `/api/v2/api-keys` 创建的有效 API Key（格式 `ris_` + 64 位小写十六进制）；过期、已撤销、无效 Key 或非 Bearer 方案返回 `401` 并带 `WWW-Authenticate: Bearer`。`POST /api/v2/images`、`GET /api/v2/images*`、`DELETE /api/v2/images/{id}`、临时解析接口与 v2 缩略图均支持 API Key。
- `/api/v2/api-keys*` 只接受有效管理员会话 Cookie（`must_change_password=false`），非安全方法必须携带 `X-CSRF-Token`；带 `Authorization` 头或使用 Bearer/API Key 访问返回 `401`，未改密会话返回 `403 {"error":"password_change_required"}`。
- 兼容别名：`POST /upload` 等价于 `POST /api/upload`；`GET /thumbnail?path=...` 返回 `307` 到 `/api/thumbnail?path=...`；旧 `/thumbnails/*path` 已移除（`404`）。
- 使用 Cookie 会话的 `POST`/`DELETE` 请求必须携带 `X-CSRF-Token: <csrf_token>`；API Key 请求不需要 CSRF。
- 新 v2 接口带 `Authorization` 头时只按 API Key Bearer 校验，不会回退到 Cookie 会话；旧接口带 `Authorization` 头直接返回 `401`。
- 会话处于 `must_change_password=true` 时，访问 `/api/*` 业务接口（含 `/api/v2/images*`、`GET /api/images`、`DELETE /api/images/*path`、`POST /api/upload` 及 `/upload` 别名）返回 `403` 和 `{"error":"password_change_required"}`。
- 所有 `/api/*` 响应（含错误响应）均带 `Cache-Control: private, no-store`；`/healthz`、`/readyz` 带 `Cache-Control: no-store`。
- `GET /i/{id}`、`GET /i/{id}.{ext}`、`GET /uploads/*path`、`GET /`、`GET /assets/app.css`、`GET /assets/app.js`、`GET /healthz`、`GET /readyz` 无需鉴权。
- 元数据索引默认 `data/images.db`（`RUST_IMG_SERVER_DB_FILE` 覆盖），缩略图缓存默认 `data/thumbnails/`（`RUST_IMG_SERVER_THUMB_DIR` 覆盖），WebP 缓存默认 `data/webp/`（`RUST_IMG_SERVER_WEBP_DIR` 覆盖），API Key 状态默认 `data/api_keys.json`（`RUST_IMG_SERVER_API_KEYS_FILE` 覆盖，权限 `0600`）；这些文件不属于公开上传目录。SQLite 中临时别名表 `legacy_image_aliases` 仅服务临时旧路径解析接口，随接口一起删除。


## 会话与账户

Web 管理界面使用账号密码登录，默认账号 `admin`，初始密码为空，首次登录后必须修改密码（8–128 个字符）。密码以 Argon2id 哈希保存在 `data/auth.json`（可用 `RUST_IMG_SERVER_AUTH_FILE` 覆盖；不能放在公开的 `uploads/` 下）。

### `GET /api/session`

读取当前 Cookie 会话（Cookie 名 `img_server_session`，`Path=/; HttpOnly; SameSite=Strict; Max-Age=86400`，`RUST_IMG_SERVER_COOKIE_SECURE=true` 时带 `Secure`）。

成功响应 `200 OK`：

```json
{"username":"admin","must_change_password":true,"csrf_token":"..."}
```

无会话、会话过期或已登出返回 `401 Unauthorized`。

### `POST /api/session`

请求体：

```json
{"username":"admin","password":""}
```

- 初次登录且尚未设置密码时允许空密码；设置密码后空密码返回 `401`。
- 成功返回 `200 OK`、`Set-Cookie: img_server_session=...` 及与 `GET /api/session` 相同结构的 JSON；首次登录时 `must_change_password` 为 `true`。
- 用户名或密码错误返回 `401`；JSON 非法或超过 16 KiB 返回 `400`/`413`；连续登录失败达到限制返回 `429` 并带 `Retry-After` 头。

### `POST /api/session/password`

需要会话 Cookie 和非安全方法 `X-CSRF-Token`。请求体：

```json
{"current_password":"","new_password":"new-password-123"}
```

- 必须改密阶段允许 `current_password` 为空字符串；正常修改密码时必须提供正确的当前密码。
- 新密码长度 8–128 个字符且不能与当前密码相同。
- 成功返回 `200 OK`、新的会话 Cookie 和 JSON（`must_change_password=false`）；旧会话立即失效。
- `400`：当前密码错误/新密码不合规；`401`：会话无效；`403`：缺失或错误 CSRF；`500`：状态文件写入失败。

### `DELETE /api/session`

需要会话 Cookie 和 `X-CSRF-Token`。删除当前会话，返回 `204 No Content` 并清除 Cookie（`Max-Age=0`）。

## API Key 管理

API Key 用于 `Authorization: Bearer <key>` 访问 v2 业务接口（上传、列表、删除、缩略图、临时旧路径解析等）。API Key **不能**访问旧管理接口（`POST /api/upload`、`/upload`、`/api/images*`、`/api/thumbnail`）和 API Key 管理接口。

- 明文格式：`ris_` + 32 字节随机数的 64 位小写 hex（共 68 字符）。
- 创建时明文只返回一次；服务端仅在 `data/api_keys.json` 保存 `prefix`（`ris_` + 前 8 位 hex）与 SHA-256 `key_hash`，不保存明文，日志/列表中不出现完整 Key。
- 有效期选项：`expires_in_days = 90`、`180`、`360`、`null`（永不过期）、或自定义整数 `1..=3650`；`expires_at = created_at + days * 86400`（Unix 秒）。
- 状态：`active`（有效）、`expired`（`expires_at <= now`）、`revoked`（已撤销，优先于过期）。
- `last_used_at`：每次 API Key 鉴权成功后更新；为减少写入，每个 Key 最多每 60 秒持久化一次（从未使用为 `null`）。
- 所有接口需要管理员会话 Cookie；非安全方法（`POST`/`DELETE`）需 `X-CSRF-Token`；Bearer/API Key 不能管理 Key。

API Key item 结构：

```json
{
  "id": "77bf6b4110714b798b9b77259e3e1356",
  "name": "上传脚本",
  "prefix": "ris_1a2b3c4d",
  "created_at": 1766000000,
  "expires_at": 1773776000,
  "last_used_at": null,
  "revoked_at": null,
  "status": "active"
}
```

### `GET /api/v2/api-keys`

返回全部 Key（按 `created_at` 倒序、`id` 升序），不返回 `key`/`key_hash`：

```json
{"items": [{"id": "77bf6b4110714b798b9b77259e3e1356", "name": "上传脚本", "prefix": "ris_1a2b3c4d", "created_at": 1766000000, "expires_at": 1773776000, "last_used_at": null, "revoked_at": null, "status": "active"}]}
```

### `POST /api/v2/api-keys`

请求体：

```json
{"name": "上传脚本", "expires_in_days": 90}
```

- `name`：trim 后 1–64 个 Unicode 字符，拒绝控制字符；必填。
- `expires_in_days`：`null`（永不过期）或 `1..=3650` 的整数；其他/缺失/未知字段返回 `400`。
- 成功 `201 Created`，返回 item 及仅此一次的明文 `key`：

```json
{
  "item": {
    "id": "77bf6b4110714b798b9b77259e3e1356",
    "name": "上传脚本",
    "prefix": "ris_1a2b3c4d",
    "created_at": 1766000000,
    "expires_at": 1773776000,
    "last_used_at": null,
    "revoked_at": null,
    "status": "active"
  },
  "key": "ris_<64位hex>"
}
```

### `POST /api/v2/api-keys/{id}/revoke`

设置 `revoked_at`，支持幂等（已撤销时保持原撤销时间）；成功 `200 OK` 返回 item；未知 `id` 返回 `404`。

### `DELETE /api/v2/api-keys/{id}`

永久删除记录；成功 `204 No Content`；未知 `id` 返回 `404`。

## 健康检查

### `GET /healthz`

无需鉴权，表示进程存活，响应带 `Cache-Control: no-store`（不得被 CDN 缓存）。

```json
{"status":"ok"}
```

### `GET /readyz`

无需鉴权，返回就绪状态（Compose healthcheck 使用），响应带 `Cache-Control: no-store`。

```json
{"status":"ready"}
```

## 上传图片

### `POST /api/v2/images`

新上传接口，接收**原始图片二进制 body**。

请求头：

```http
Authorization: Bearer <API Key>
Content-Type: image/png | image/jpeg | image/webp | image/gif
```

- 支持格式：`image/png`、`image/jpeg`（兼容 `image/jpg`）、`image/webp`、`image/gif`。
- 请求体上限 **7 MiB**；超限 `413`；并发许可 8、排队 2 秒（`429`）、body 读取 30 秒超时（`408`）与旧上传一致。
- 服务端校验实际图片格式与 `Content-Type` 一致且可解码，非法/不匹配返回 `400`，缺失或不支持的 `Content-Type` 返回 `415`。
- 服务端使用本地时区生成 `YYYY/MM/DD` 目录，文件保存为 `uploads/YYYY/MM/DD/<id>.<ext>`，其中 `<id>` 是 32 位 hex 随机 UUID；数据库记录 MIME/宽高。

成功响应 `201 Created`（`Cache-Control: private, no-store`）：

```json
{
  "id": "77bf6b4110714b798b9b77259e3e1356",
  "url": "/i/77bf6b4110714b798b9b77259e3e1356",
  "thumbnail_url": "/api/v2/images/77bf6b4110714b798b9b77259e3e1356/thumbnail",
  "path": "2026/12/19/77bf6b4110714b798b9b77259e3e1356.png",
  "legacy_uri": "/uploads/2026/12/19/77bf6b4110714b798b9b77259e3e1356.png",
  "content_type": "image/png",
  "size": 12345,
  "width": 800,
  "height": 600,
  "created_at": 1766000000
}
```

错误响应：`400`（空 body、格式非法、与 Content-Type 不匹配）、`401`（鉴权失败）、`408 / 413 / 429`（同旧上传限制）、`415`（Content-Type 不支持/缺失）、`500`（落盘或索引失败）。

### `POST /api/upload`（旧版兼容）

> 迁移期保留，行为不变；新接入使用 `POST /api/v2/images`。兼容别名 `POST /upload` 保留并共享同一处理器。仅支持管理员会话 Cookie，API Key/Bearer 访问返回 `401`。

请求头：

```http
Cookie: img_server_session=...
X-CSRF-Token: <csrf_token>
Content-Type: application/json
```

请求体：

```json
{
  "base64_img": "data:image/png;base64,iVBORw0KGgo="
}
```

- `base64_img` 必须是 `data:image/<type>;base64,<data>` 形式，支持 `png`、`webp`、`jpg`、`jpeg`、`gif`。
- 请求体（含 base64 编码开销）上限 10 MiB；解码后的图片上限 7 MiB。
- 上传请求并发上限 8；满载时最多排队 2 秒，仍无空位返回 `429`。
- 服务端使用本地时区生成 `YYYY/MM/DD` 目录，统一以 `/` 分隔，文件名使用随机 UUID。

成功响应 `200 OK`：

```json
{
  "uri": "/uploads/2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png"
}
```

错误响应：

| 状态码 | 场景 |
| --- | --- |
| `400 Bad Request` | JSON 非法、缺少 `base64_img`、data URL 格式非法、base64 解码失败、图片类型不支持 |
| `401 Unauthorized` | 未提供有效管理员会话 Cookie、带 `Authorization` 头或会话无效（带 `WWW-Authenticate: Bearer`） |
| `403 Forbidden` | 会话未完成改密（`password_change_required`）或非安全方法缺少/错误 `X-CSRF-Token` |
| `408 Request Timeout` | 上传请求体读取超过 30 秒 |
| `413 Payload Too Large` | 请求体超过 10 MiB 或解码后图片超过 7 MiB |
| `429 Too Many Requests` | 并发上传已满且排队 2 秒仍无空闲（带 `Retry-After: 1`） |
| `500 Internal Server Error` | 创建上传目录或写入文件失败 |

## 读取图片

### `GET /i/{id}`（无后缀统一入口，重定向）

公开接口，无需鉴权。`id` 为数据库中的 32 位 hex 图片 ID（无扩展名 URL）。不返回图片内容，而是按源图格式与 `Accept` 返回 `302 Found`：

| 源图 MIME | 客户端 `Accept` | `Location` |
| --- | --- | --- |
| `image/png` | 显式包含 `image/webp` 且 `q > 0` | `/i/{id}.webp` |
| `image/png` | 其他（无 Accept、`*/*`、`q=0` 等） | `/i/{id}.png` |
| `image/jpeg` | 显式包含 `image/webp` 且 `q > 0` | `/i/{id}.webp` |
| `image/jpeg` | 其他 | `/i/{id}.jpg` |
| `image/webp` | 任意 | `/i/{id}.webp` |
| `image/gif` | 任意（GIF 不转 WebP） | `/i/{id}.gif` |

成功响应 `302 Found`：

- `Location: /i/{id}.{ext}`（相对路径）
- `Cache-Control: no-store`（浏览器与 CDN 均不缓存该跳转；禁止 `301/308`）
- `X-Content-Type-Options: nosniff`
- 空 body，不带 `Vary`

错误响应：`404`（ID 不存在/非法、文件不存在或非普通文件）、`500`（数据库/元数据读取失败）。

### `GET /i/{id}.{ext}`（带后缀缓存地址）

公开接口，无需鉴权。`id` 为 32 位 hex 图片 ID，`ext` 仅支持小写 `webp`、`png`、`jpg`、`jpeg`、`gif`，且 ID 与后缀之间只允许一个点；非法路径、未知后缀或格式不匹配返回 `404`。

成功响应 `200 OK` 统一带：实际 `Content-Type`、`Content-Length`、`X-Content-Type-Options: nosniff`、`Cache-Control: public, max-age=86400, immutable`（公开缓存 1 天），不带 `Vary`。

- `.webp`：
  - 源图为 `image/png`/`image/jpeg`：懒生成并缓存 WebP（质量 80，保留透明，缓存 `data/webp/`），成功返回 `image/webp`；转换/缓存写入失败回退原始文件字节与原 MIME
  - 源图已是 `image/webp`：原样返回 `image/webp`
  - 源图为 GIF 或其他不可转换格式：返回 `406 Not Acceptable`（不返回图片缓存头）
- `.png`：仅 `image/png` 源图返回原图字节与 `image/png`，否则 `404`
- `.jpg` / `.jpeg`：仅 `image/jpeg` 源图返回原图字节与 `image/jpeg`，否则 `404`
- `.gif`：仅 `image/gif` 源图返回原图字节与 `image/gif`，否则 `404`
- 缩略图与 WebP 转换仍共享 `spawn_blocking` 和总并发上限 2
- 无后缀入口与带后缀缓存 URL 均由 v2 API 返回的 `url: /i/{id}` 驱动；客户端跟随 `302` 后落到带后缀 URL，CDN 按该 URL 缓存。

### `GET /uploads/*path`（旧版兼容，迁移期保留）

公开接口，无需鉴权；`path` 相对于服务端 `uploads/` 目录。**旧接口已降级为只返回原图字节**：不做 WebP 转换、不发送 `Vary: Accept`；`Content-Type` 按扩展名映射（`png`→`image/png`、`webp`→`image/webp`、`jpg`/`jpeg`→`image/jpeg`、`gif`→`image/gif`）。

响应带 `Content-Length`、`X-Content-Type-Options: nosniff`、`Cache-Control: public, max-age=86400, immutable`（公开缓存 1 天）。路径包含 `..` 或非法组件、文件不存在/非普通文件返回 `404`（`text/plain; charset=utf-8`，带 `nosniff`）。

旧 `/uploads/*path` 在迁移完成后移除；新链接统一使用 `/i/{id}`。

## 读取缩略图

### `GET /api/v2/images/{id}/thumbnail`

需要 `Authorization: Bearer <API Key>` 或有效会话 Cookie；按图片 ID 读取 480px JPEG 缩略图（最长边 480px，质量 75，透明背景合成白底，缓存 `data/thumbnails/`，源图修改后重建）。响应 `Content-Type: image/jpeg`、`Cache-Control: private, no-store`；ID 不存在返回 `404`。

### `GET /api/thumbnail?path=<urlencoded>`（旧版兼容，迁移期保留）

仅接受管理员会话 Cookie（API Key/Bearer 返回 `401`）；`path` 为 `uploads/` 下的相对图片路径（URL 编码）。行为同旧缩略图接口，响应 `Content-Type: image/jpeg`、`Cache-Control: private, no-store`；旧 `/thumbnail?path=...` 返回 `307` 到本接口，`/thumbnails/*path` 已移除（`404`）。

成功响应 `200 OK`：

- `Content-Type: image/jpeg`
- `X-Content-Type-Options: nosniff`
- `Cache-Control: private, no-store`
- 响应体为 JPEG 字节

错误响应：

| 状态码 | 场景 |
| --- | --- |
| `401 Unauthorized` | 未鉴权、带 `Authorization` 头（包括 API Key）或会话无效 |
| `404 Not Found` | 文件不存在、非普通文件、路径非法/包含 `..`、符号链接或非支持图片扩展名 |
| `500 Internal Server Error` | 图片解码/缩放/缓存写入失败 |

## Web 管理界面

### `GET /`

返回内嵌的单页图片管理界面（`text/html; charset=utf-8`），页面本身不含图片数据，通过下方的管理 API 登录后加载列表。

### `GET /assets/app.css`、`GET /assets/app.js`

返回内嵌管理界面的静态样式和脚本，内容类型分别为 `text/css; charset=utf-8` 和 `application/javascript; charset=utf-8`。

静态资源响应统一带：

- `X-Content-Type-Options: nosniff`
- `Referrer-Policy: no-referrer`
- `Cache-Control: no-cache`
- `Content-Security-Policy: default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'`

## 管理图片

### `GET /api/v2/images`

需要 `Authorization: Bearer <API Key>` 或有效会话 Cookie；通过 SQLite 返回图片分页列表。查询参数：`page`（默认 1）、`page_size`（默认 24，最大 100）、`q`（匹配 `path` 或 `id` 子串，`%`/`_` 按字面量处理）。v2 列表固定分页语义，不保留无参全量返回。

成功响应 `200 OK`：

```json
{
  "items": [
    {
      "id": "77bf6b4110714b798b9b77259e3e1356",
      "url": "/i/77bf6b4110714b798b9b77259e3e1356",
      "thumbnail_url": "/api/v2/images/77bf6b4110714b798b9b77259e3e1356/thumbnail",
      "path": "2026/12/19/77bf6b4110714b798b9b77259e3e1356.png",
      "legacy_uri": "/uploads/2026/12/19/77bf6b4110714b798b9b77259e3e1356.png",
      "content_type": "image/png",
      "size": 12345,
      "width": 800,
      "height": 600,
      "created_at": 1766000000
    }
  ],
  "total": 1,
  "page": 1,
  "page_size": 24,
  "total_pages": 1
}
```

错误响应：`400`（分页参数非法）、`401`（鉴权失败）、`500`（索引失败）。

### `GET /api/v2/images/resolve?path=<旧路径或旧URL>`（临时迁移接口）

需要 `Authorization: Bearer <API Key>` 或有效会话 Cookie；仅从 SQLite 解析旧 `/uploads/*` 路径，**不扫描磁盘、不对未入 SQLite 的文件兜底**。迁移完成后与本接口一起移除别名表和旧接口。

- `path` 必填，接受以下形式并规范化到相对 `uploads/` 路径：
  - `img/2021/06/16/20210616171819.image`
  - `/uploads/img/2021/06/16/20210616171819.image`
  - `uploads/img/2021/06/16/20210616171819.image`
  - `https://pic.feilewu.cn/uploads/img/2021/06/16/20210616171819.image`（取 URL path）
- 去除首尾空白；拒绝空值、`..`、NUL、非 `/uploads/` 绝对路径及非法路径组件。
- 查询顺序：先匹配 `images.path`，再通过临时表 `legacy_image_aliases(legacy_path, image_id)` 关联 `images.id`（供 7 张改名图片等旧路径别名使用）。

成功响应 `200 OK`（`Cache-Control: private, no-store`）：

```json
{
  "legacy_path": "img/2021/06/16/20210616171819.image",
  "legacy_uri": "/uploads/img/2021/06/16/20210616171819.image",
  "path": "img/2021/06/16/20210616171819.png",
  "id": "0123456789abcdef0123456789abcdef",
  "url": "/i/0123456789abcdef0123456789abcdef",
  "content_type": "image/png",
  "urls": {
    "png": "/i/0123456789abcdef0123456789abcdef.png",
    "webp": "/i/0123456789abcdef0123456789abcdef.webp"
  }
}
```

- `path` 为 SQLite 中的规范路径；`legacy_path`/`legacy_uri` 为本次查询的旧路径。
- `urls` 按实际 MIME 返回可用带后缀链接：PNG 为 `png`/`webp`；JPEG 为 `jpg`/`jpeg`/`webp`；WebP 为 `webp`；GIF 为 `gif`。
- 错误响应：`400`（缺少/空 `path` 或路径非法）、`401`（鉴权失败，带 `WWW-Authenticate: Bearer`）、`403`（未改密会话）、`404`（未入 SQLite 或不存在）、`500`（查询/元数据失败）；所有错误响应保持 `private, no-store`。

### `DELETE /api/v2/images/{id}`

需要 `Authorization: Bearer <API Key>` 或有效会话 Cookie（Cookie 会话需 `X-CSRF-Token`）。按 ID 删除原图、SQLite 记录、缩略图与 WebP 缓存并清理空日期目录；成功 `204 No Content`；ID 不存在或文件缺失 `404`；鉴权失败 `401`；删除失败 `500`。

### `GET /api/images`（旧版兼容，迁移期保留）

仅接受管理员会话 Cookie（API Key/Bearer 返回 `401`）；通过 SQLite 索引返回 `uploads/` 下的图片列表（只包含 png/webp/jpg/jpeg/gif 普通文件，忽略符号链接和非图片文件），按修改时间倒序、路径升序排序；`uploads/` 目录不存在时返回空列表。迁移期响应项新增 `id`、`url`（新 `/i/{id}` 地址）字段，原 `path`/`uri`/`thumbnail_uri` 保持不变。

查询参数（均可选）：

| 参数 | 说明 |
| --- | --- |
| `page` | 页码，从 1 开始，默认 1；小于 1 夹紧为 1 |
| `page_size` | 每页数量，默认 24，范围 1–100；越界夹紧 |
| `q` | 路径子串搜索（不区分大小写由 SQLite LIKE 决定，`%`/`_` 按字面量匹配）；空字符串视为未搜索 |

- 带任一 `page`/`page_size`/`q` 参数（非空 `q`）时按分页返回。
- **不传 `page`、`page_size`、`q`（或 `q` 为空）时保持旧的全量返回兼容**：返回全部图片，响应仍包含 `total`、`page`、`page_size`、`total_pages` 字段。

成功响应 `200 OK`：

```json
{
  "items": [
    {
      "id": "5f0c2a5e6e0a4a0d9c7a0a0b0c0d0e0f",
      "path": "2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "uri": "/uploads/2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "url": "/i/5f0c2a5e6e0a4a0d9c7a0a0b0c0d0e0f",
      "thumbnail_uri": "/api/thumbnail?path=2026%2F12%2F18%2F5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "size": 12345,
      "modified": 1766000000
    }
  ],
  "total": 1,
  "page": 1,
  "page_size": 24,
  "total_pages": 1
}
```

- `thumbnail_uri` 为受鉴权保护的缩略图接口路径（已做 URL 编码，`Cache-Control: private, no-store`，不应被共享缓存/CDN 缓存）。
- `modified` 为文件修改时间（Unix 秒）；无法读取时为 `0`。
- 错误响应：`400 Bad Request`（分页参数非法）、`401 Unauthorized`（鉴权失败）、`500 Internal Server Error`（索引查询失败）。

### `DELETE /api/images/*path`（旧版兼容，迁移期保留）

仅接受管理员会话 Cookie（API Key/Bearer 返回 `401`，Cookie 会话需 `X-CSRF-Token`）。`path` 为 `uploads/` 下的相对路径（例如 `2026/12/18/xxx.png`），只允许删除受支持的普通图片文件：

- 成功返回 `204 No Content`，同时删除 SQLite 索引记录和对应的缩略图/WebP 缓存文件，并尝试清理空的日期子目录（不删除 `uploads/` 根目录）。
- `404 Not Found`：文件不存在、非图片扩展名、是目录或符号链接，或路径包含 `..` / 非法路径组件。
- `401 Unauthorized`：鉴权失败。
- `500 Internal Server Error`：删除文件失败。
