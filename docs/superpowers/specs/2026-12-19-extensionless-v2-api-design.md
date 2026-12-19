# 无扩展名访问地址与 v2 图片接口设计

日期：2026-12-19
状态：已确认（最终实现已按文末“最终实现与变更记录”调整为单 URL 自动最佳格式）

## 目标

- 新公开图片地址不携带扩展名：`GET /i/{id}`，按 `Accept` 返回原图或 WebP（仅 png/jpg/jpeg 源图），响应带 `Vary: Accept`、公开长缓存。
- 新上传与管理接口统一使用 `/api/v2/images`，新上传接收原始二进制图片 body（上限 7 MiB，沿用鉴权、并发和超时限制）。
- 旧接口保留（`POST /upload`、`POST /api/upload`、`GET /uploads/*path`、`GET/DELETE /api/images*`、`GET /api/thumbnail`）；旧 `/uploads/*path` 降级为只返回原图字节（不做 WebP 协商、不再发 `Vary: Accept`），便于 CDN 迁移。
- 迁移期间提供老图片到新 ID 的映射：数据库自动补齐 `id`/MIME/宽高；标准 UUID 老文件可确定性地由文件名去连字符得到 `id`；旧列表返回 `id`/`url`，新列表返回 `path`/`legacy_uri`。
- 全部 `/api/*`（含 `/api/v2/*`）保持 `Cache-Control: private, no-store` 且 CDN 必须不缓存；`/i/*` 可被 CDN 缓存但缓存键必须区分 `Accept`（或关闭其缓存）。

## 数据与存储

- 继续使用现有 SQLite `images` 表和 `uploads/` 原文件存储；增量迁移列：
  `id TEXT UNIQUE`、`mime TEXT`、`width INTEGER DEFAULT 0`、`height INTEGER DEFAULT 0`。
- 启动对账扫描 `uploads/` 时为缺失字段补全：
  - 标准 UUID 文件名（如 `uuid.ext`）→ `id = uuid.simple()`；
  - 其他文件名 → 随机 UUID simple，持久化后由列表接口提供映射；
  - `mime` 由扩展名映射；宽高通过图片头读取，无法解码记 0。
- 新上传使用随机 32 位 hex UUID simple 作为 `id`，内部路径仍为 `uploads/YYYY/MM/DD/<id>.<ext>`；数据库记录校验后的 MIME、宽高。
- 旧上传/write 路径保持返回 `/uploads/...` 的 `uri`，数据库同步写入 `id`、MIME 等。

## 新接口

### 公开访问 `GET /i/{id}`

- 无鉴权；数据库按 `id` 查找，不存在/非法返回 404。
- 输出：
  - `image/png`/`image/jpeg` 源图且 `Accept` 显式含 `image/webp` q>0 → 懒生成缓存 WebP（`data/webp/`），`Content-Type: image/webp`；失败回退原图。
  - GIF、已有 WebP、其他源图按原字节返回；无显式 WebP 时返回原字节。
- 响应头：`Content-Type` 为实际输出类型、`Vary: Accept`、`Cache-Control: public, max-age=31536000, immutable`、`X-Content-Type-Options: nosniff`、`Content-Length`。

### 上传 `POST /api/v2/images`

- `ApiAuth`（Bearer / Cookie+CSRF）、`UploadPermit` 并发限制、`UploadBody` 读取与 30 秒超时限制。
- `Content-Type` 仅允许 `image/png`、`image/jpeg`（含 `image/jpg` 别名）、`image/webp`、`image/gif`；缺失/不支持返回 415。
- 原始图片 body ≤ 7 MiB；超限 413。校验实际格式与声明的 Content-Type 一致且可解码，否则 400。
- 成功返回 `201 Created` JSON（`ImageV2Item`）：
  `id`、`url`（`/i/{id}`）、`thumbnail_url`（`/api/v2/images/{id}/thumbnail`）、`path`、`legacy_uri`（`/uploads/{path}`）、`content_type`、`size`、`width`、`height`、`created_at`（文件修改时间 Unix 秒）。

### 列表 `GET /api/v2/images`

- `ApiAuth`；参数 `page`（默认 1）、`page_size`（默认 24，最大 100）、`q`（匹配路径或 ID）。
- 返回 `{items: ImageV2Item[], total, page, page_size, total_pages}`；固定分页语义，不保留旧无参全量兼容（v2 只供新 UI/客户端）。

### 缩略图 `GET /api/v2/images/{id}/thumbnail`

- `ApiAuth`；按 ID 查原图路径，复用现有 480px JPEG 缩略图生成/缓存逻辑，响应 `private, no-store`。

### 删除 `DELETE /api/v2/images/{id}`

- `ApiAuth`（Cookie 需 CSRF）；按 ID 删除原文件、SQLite 行、缩略图与 WebP 缓存，清理空日期目录；成功 204。

## 旧接口兼容

- `GET /api/images` 在原有字段上增加 `id`、`url`（新 `/i/{id}`）字段；`POST /upload`/`POST /api/upload` 返回结构保持 `{uri}`。
- 旧 `GET /uploads/*path` 删除 WebP 协商分支与 `Vary: Accept`，始终返回原文件及按扩展名的 Content-Type；`GET /api/thumbnail?path=...` 保留。
- 旧 `/thumbnail?path=...` 维持 307 到 `/api/thumbnail`；旧 `/thumbnails/*path` 保持 404。

## 前端迁移

- 管理界面改用 `/api/v2/images` 列表/上传/删除/缩略图；上传直接发送 `File` raw body，不用 base64；卡片链接、复制链接使用 `/i/{id}`；缩略图失败回退 `/i/{id}`。
- 搜索/分页复用现有状态，字段使用 `created_at`、`path`、`url`、`thumbnail_url`。

## 文档与 CDN

- 更新 `docs/cdn.md`：`/i/*` 为公开可缓存内容（缓存键需含 `Accept`），`/api/v2/*` 属 `/api/*` 不缓存；旧 `/uploads/*path` 迁移期只出原图且无需按 Accept 变体；补充 Nginx 反代缓存关闭要求。
- 更新 API/架构/运维/README/AGENTS 文档与迁移说明（旧上传、PicGo 插件后续需改用二进制 v2 接口；旧 `/uploads` 移除前需业务迁移映射或保留重定向）。

## 验证

- 单元测试覆盖：旧库 schema 迁移/ID 回填、v2 上传校验/错误码、v2 分页搜索/删除/缩略图、`/i/{id}` Accept 协商/回退、旧 `/uploads` 只出原图、旧列表映射字段。
- E2E 覆盖：v2 上传、列表分页搜索、缩略图鉴权、`/i/{id}` 原图/WebP、旧接口兼容、删除/重启持久化。
- `cargo fmt --check`、`clippy -D warnings`、`cargo test --bin img-server`、`python3 scripts/e2e_test.py --build`、`node --check web/app.js`、compose config、aarch64 check。


## 最终实现与变更记录（2026-12-19）

最初设计为 `/i/{id}` 按 `Accept` 协商并带 `Vary: Accept`；后因 EdgeOne 免费版自定义 Cache Key 不支持 HTTP 请求头，曾改为 `/i/{id}` 原图 + `/i/{id}/webp` 变体。用户指出独立变体 URL 会让用户不知道图片是否存在 WebP，最终确认采用**单 URL 自动最佳格式**方案：

- `GET /i/{id}`：统一公开访问地址，无鉴权、无扩展名、无 `Vary`、不随 `Accept` 变化：
  - PNG/JPEG 源图 → 懒生成缓存 WebP（`data/webp/`，质量 80，保留透明），成功返回 `Content-Type: image/webp`；转换/缓存失败回退原图与原 MIME；
  - 已有 WebP → 原样返回 `image/webp`；
  - GIF → 保留原 GIF 动图 `image/gif`。
- `GET /i/{id}/original`：固定返回原始文件字节与存储 MIME，供脚本或需要原图的调用方使用；同样无 `Vary`、公开长缓存。
- 不提供独立的 `/i/{id}/webp` 路由（返回 `404`）。
- v2 API `ImageV2Item` 返回 `url: /i/{id}` 与 `original_url: /i/{id}/original`，不返回 `webp_url`；旧 `/api/images` 继续增加 `id`/`url` 映射。
- CDN：`/i/{id}` 可长缓存（`public, max-age=31536000, immutable`），PNG/JPEG 源图的 WebP 响应直接由 CDN 按 `/i/{id}` URL 缓存和分发，EdgeOne 免费版默认 URL 缓存即可，无需请求头缓存键；`/i/{id}/original` 也按 URL 独立缓存。
- 升级注意：由于同一 `/i/{id}` 对 PNG/JPEG 的输出从旧版原图变为 WebP，部署后必须清理 CDN `/i/*` 缓存，避免旧原图响应在 `immutable` TTL 内继续命中。
