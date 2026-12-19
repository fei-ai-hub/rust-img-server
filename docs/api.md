# rust-img-server API

基础地址示例：`http://127.0.0.1:3000`

## 接口分类与缓存策略

| 分类 | 路径 | 源站缓存头 | CDN 要求 |
| --- | --- | --- | --- |
| 管理/会话/上传/缩略图 API | `/api/*`（`/api/images`、`/api/images/*path`、`/api/upload`、`/api/thumbnail`、`/api/session*`） | `private, no-store` | **不缓存 / 绕过缓存** |
| 兼容别名 | `POST /upload`（同 `/api/upload`）；`GET /thumbnail?path=...`（`307` 到 `/api/thumbnail?path=...`）；`/thumbnails/*path`（`404`） | `no-store` | 不缓存 |
| 公开图片 | `GET /uploads/*path` | `public, max-age=31536000, immutable`；`Vary: Accept` | 可长缓存，需区分 `Accept` |
| Web 静态资源 | `/`、`/assets/app.css`、`/assets/app.js` | `no-cache` | `/` 遵循源站或部署后清理；`/assets/*` 按含 `?v=` 完整 URL 缓存 |
| 健康检查 | `/healthz`、`/readyz` | `no-store` | 不缓存 |

- 所有 `/api/*` 响应统一带 `Cache-Control: private, no-store`，并已在路由层强制设置；不要把需要绕过 CDN 缓存的接口放在 `/api/` 之外。
- 详细的 CDN/EdgeOne 配置与旧路径迁移见 [docs/cdn.md](cdn.md)。

## 鉴权

- 管理 API 统一使用 `/api/*`：`POST /api/upload`、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail?path=...`，继续支持请求头 `Authorization: Bearer <UPLOAD_TOKEN>`，状态码和 `WWW-Authenticate: Bearer` 行为保持不变；同时支持 Web 会话 Cookie（详见“会话与账户”）。
- 兼容别名：`POST /upload` 等价于 `POST /api/upload`（保留给已有脚本，新接入使用 `/api/upload`）；`GET /thumbnail?path=...` 返回 `307` 到 `/api/thumbnail?path=...`；旧 `/thumbnails/*path` 已移除（`404`）。
- 使用 Cookie 会话的 `POST`/`DELETE` 请求必须携带 `X-CSRF-Token: <csrf_token>`；Bearer token 请求不需要 CSRF。
- 如果请求带有 `Authorization` 头，则只按 Bearer token 校验，不会回退到 Cookie 会话。
- 会话处于 `must_change_password=true` 时，访问 `GET /api/images`、`DELETE /api/images/*path`、`POST /api/upload`（及 `/upload` 别名）返回 `403` 和 `{"error":"password_change_required"}`。
- 所有 `/api/*` 响应（含错误响应）均带 `Cache-Control: private, no-store`；`/healthz`、`/readyz` 带 `Cache-Control: no-store`。
- `GET /uploads/*path`、`GET /`、`GET /assets/app.css`、`GET /assets/app.js`、`GET /healthz`、`GET /readyz` 无需鉴权。
- 元数据索引默认 `data/images.db`（`RUST_IMG_SERVER_DB_FILE` 覆盖），缩略图缓存默认 `data/thumbnails/`（`RUST_IMG_SERVER_THUMB_DIR` 覆盖），WebP 缓存默认 `data/webp/`（`RUST_IMG_SERVER_WEBP_DIR` 覆盖）；这些文件不属于公开上传目录。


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

### `POST /api/upload`

> 兼容别名：`POST /upload` 保留并共享同一处理器与鉴权逻辑，已有脚本可继续使用；新接入请使用 `/api/upload`。该接口属于动态管理 API，响应带 `Cache-Control: private, no-store`。

请求头：

```http
Authorization: Bearer <token>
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
| `401 Unauthorized` | 未提供 token、非 `Bearer` 方案或 token 不匹配（带 `WWW-Authenticate: Bearer`） |
| `408 Request Timeout` | 上传请求体读取超过 30 秒 |
| `413 Payload Too Large` | 请求体超过 10 MiB 或解码后图片超过 7 MiB |
| `429 Too Many Requests` | 并发上传已满且排队 2 秒仍无空闲（带 `Retry-After: 1`） |
| `500 Internal Server Error` | 创建上传目录或写入文件失败 |

## 读取图片

### `GET /uploads/*path`

公开接口，无需鉴权。`path` 相对于服务端 `uploads/` 目录。

成功响应 `200 OK`：

- 响应体为文件流，带 `Content-Length`
- `Content-Type` 按扩展名映射：`png` → `image/png`，`webp` → `image/webp`，`jpg`/`jpeg` → `image/jpeg`，`gif` → `image/gif`，其他 → `application/octet-stream`
- `X-Content-Type-Options: nosniff`
- `Cache-Control: public, max-age=31536000, immutable`
- `Vary: Accept`
- 内容协商：仅当请求 `Accept` 显式包含 `image/webp` 且 `q > 0`、源文件扩展名为 `png`/`jpg`/`jpeg` 时，返回懒生成并缓存的 WebP（`Content-Type: image/webp`，有损质量 80，保留透明通道）；未带 `Accept`、`Accept: */*`、`Accept: image/webp;q=0` 等请求始终返回原始文件字节和原始 `Content-Type`。GIF 不转换；已有 `.webp` 文件原样返回。WebP 转换或缓存写入失败时自动回退原文件。
- 缩略图与 WebP 转换在阻塞线程池执行，总并发上限为 2。

错误响应：

| 状态码 | 场景 |
| --- | --- |
| `404 Not Found` | 文件不存在、不是普通文件、路径包含 `..` 或 `ParentDir`/`RootDir`/`Prefix` 非法路径组件 |

`404` 响应为 `text/plain; charset=utf-8`，同样带 `X-Content-Type-Options: nosniff`。

## 读取缩略图

### `GET /api/thumbnail?path=<urlencoded>`

需要 `Authorization: Bearer <token>` 或有效会话 Cookie；`path` 为 `uploads/` 下的相对图片路径（URL 编码，例如 `2026%2F12%2F18%2Fxxx.png`）。使用无图片扩展名的查询参数路径，避免 CDN/反向代理把受鉴权缩略图当作静态图片缓存；旧的 `/thumbnail?path=...` 返回 `307` 到本接口，`/thumbnails/*path` 已移除（`404`）。首次访问时解码原图并按需生成 JPEG 缩略图（缩放至最长边 480px，质量 75，透明背景合成白底），缓存到 `data/thumbnails/`，源文件修改时间更新后重新生成。

成功响应 `200 OK`：

- `Content-Type: image/jpeg`
- `X-Content-Type-Options: nosniff`
- `Cache-Control: private, no-store`
- 响应体为 JPEG 字节

错误响应：

| 状态码 | 场景 |
| --- | --- |
| `401 Unauthorized` | 未鉴权或 token 错误 |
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

### `GET /api/images`

需要 `Authorization: Bearer <token>` 或有效会话 Cookie；通过 SQLite 索引返回 `uploads/` 下的图片列表（只包含 png/webp/jpg/jpeg/gif 普通文件，忽略符号链接和非图片文件），按修改时间倒序、路径升序排序；`uploads/` 目录不存在时返回空列表。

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
      "path": "2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "uri": "/uploads/2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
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

### `DELETE /api/images/*path`

需要 `Authorization: Bearer <token>` 或有效会话 Cookie（Cookie 会话需 `X-CSRF-Token`）。`path` 为 `uploads/` 下的相对路径（例如 `2026/12/18/xxx.png`），只允许删除受支持的普通图片文件：

- 成功返回 `204 No Content`，同时删除 SQLite 索引记录和对应的缩略图/WebP 缓存文件，并尝试清理空的日期子目录（不删除 `uploads/` 根目录）。
- `404 Not Found`：文件不存在、非图片扩展名、是目录或符号链接，或路径包含 `..` / 非法路径组件。
- `401 Unauthorized`：鉴权失败。
- `500 Internal Server Error`：删除文件失败。
