# rust-img-server API

基础地址示例：`http://127.0.0.1:3000`

## 鉴权

- `POST /upload`、`GET /api/images`、`DELETE /api/images/*path` 需要请求头 `Authorization: Bearer <UPLOAD_TOKEN>`。
- token 缺失、格式错误或不匹配返回 `401 Unauthorized`；`POST /upload` 的 `401` 响应带 `WWW-Authenticate: Bearer`。
- `GET /uploads/*path`、`GET /`、`GET /assets/app.css`、`GET /assets/app.js`、`GET /healthz`、`GET /readyz` 无需鉴权。

## 健康检查

### `GET /healthz`

无需鉴权，表示进程存活。

```json
{"status":"ok"}
```

### `GET /readyz`

无需鉴权，返回就绪状态（Compose healthcheck 使用）。

```json
{"status":"ready"}
```

## 上传图片

### `POST /upload`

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

错误响应：

| 状态码 | 场景 |
| --- | --- |
| `404 Not Found` | 文件不存在、不是普通文件、路径包含 `..` 或 `ParentDir`/`RootDir`/`Prefix` 非法路径组件 |

`404` 响应为 `text/plain; charset=utf-8`，同样带 `X-Content-Type-Options: nosniff`。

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

需要 `Authorization: Bearer <token>`，返回 `uploads/` 下的图片列表（只包含 png/webp/jpg/jpeg/gif 普通文件，忽略符号链接和非图片文件），按修改时间倒序、路径升序排序；`uploads/` 目录不存在时返回空列表。

成功响应 `200 OK`：

```json
{
  "items": [
    {
      "path": "2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "uri": "/uploads/2026/12/18/5f0c2a5e-6e0a-4a0d-9c7a-0a0b0c0d0e0f.png",
      "size": 12345,
      "modified": 1766000000
    }
  ]
}
```

- `modified` 为文件修改时间（Unix 秒）；无法读取时为 `0`。
- 错误响应：`401 Unauthorized`（鉴权失败）、`500 Internal Server Error`（扫描目录失败）。

### `DELETE /api/images/*path`

需要 `Authorization: Bearer <token>`。`path` 为 `uploads/` 下的相对路径（例如 `2026/12/18/xxx.png`），只允许删除受支持的普通图片文件：

- 成功返回 `204 No Content`，并尝试清理空的日期子目录（不删除 `uploads/` 根目录）。
- `404 Not Found`：文件不存在、非图片扩展名、是目录或符号链接，或路径包含 `..` / 非法路径组件。
- `401 Unauthorized`：鉴权失败。
- `500 Internal Server Error`：删除文件失败。
