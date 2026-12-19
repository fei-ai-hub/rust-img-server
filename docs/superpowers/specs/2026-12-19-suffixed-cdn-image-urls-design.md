# 带后缀缓存 URL 与无后缀重定向设计

日期：2026-12-19
状态：已确认并实现

## 目标

- 保留无扩展名统一入口 `GET /i/{id}`，用户复制的链接不变化；该入口不缓存，按图片实际格式与客户端 `Accept` 返回 `302` 重定向。
- CDN 只缓存带明确后缀的图片 URL，如 `/i/{id}.webp`、`/i/{id}.png`、`/i/{id}.jpg`、`/i/{id}.gif`，通过 URL 天然区分格式，不依赖 `Accept` 请求头 Cache Key。
- **不需要在 EdgeOne 配置规则**：利用 EdgeOne 默认缓存策略（200/206 遵循源站 `Cache-Control`；302/307 等其他状态码不缓存；`no-store` 不缓存）。
- 旧接口 `GET /uploads/*path` 迁移期继续固定返回原图字节，不做 WebP 转换、不发送 `Vary`。

## 访问行为

### `GET /i/{id}`（无后缀，统一入口）

- 公开、无鉴权；`id` 为 32 位 hex。
- 查询 SQLite 记录并确认原文件存在；ID 非法/不存在/文件不存在返回 `404`，DB 或文件系统错误返回 `500`。
- 按源图 MIME 与 `Accept` 决定重定向目标后缀：
  - `image/png`：客户端显式接受 `image/webp`（`q > 0`）→ `.webp`，否则 `.png`
  - `image/jpeg`：客户端显式接受 `image/webp` → `.webp`，否则 `.jpg`
  - `image/webp`：`.webp`
  - `image/gif`：`.gif`
- 响应：`302 Found`，`Location: /i/{id}.{ext}`（相对路径），`Cache-Control: no-store`，`X-Content-Type-Options: nosniff`，空 body，无 `Vary`。
- 不使用 `301/308`，避免浏览器或中间缓存长期缓存动态重定向。

### `GET /i/{id}.{ext}`（带后缀，CDN 缓存目标）

- 公开、无鉴权；`{ext}` 仅支持 `webp`、`png`、`jpg`、`jpeg`、`gif`（小写），ID 与后缀之间只允许一个点；非法路径/不支持后缀返回 `404`。
- 所有成功 `200` 响应统一带：
  - 实际输出的 `Content-Type`
  - `Content-Length`
  - `X-Content-Type-Options: nosniff`
  - `Cache-Control: public, max-age=31536000, immutable`
  - 不带 `Vary`
- 格式规则：
  - `.webp`：
    - `image/png` / `image/jpeg` 源图懒生成并缓存 WebP（质量 80，保留透明，缓存 `data/webp/`），成功返回 `image/webp`
    - 转换/缓存失败回退原图字节与原 MIME（仍返回 `200`、同 URL 长缓存）
    - `image/webp` 源图原样返回 `image/webp`
    - GIF 或其他不可转换格式返回 `406 Not Acceptable`
  - `.png`：仅 `image/png` 源图返回原图字节；不匹配返回 `404`
  - `.jpg` / `.jpeg`：仅 `image/jpeg` 源图返回原图字节；不匹配返回 `404`
  - `.gif`：仅 `image/gif` 源图返回原图字节；不匹配返回 `404`
- 缩略图与 WebP 转换仍共享 `spawn_blocking` 与总并发上限 2。

## API 与前端

- v2 API 的 `url` 继续为 `/i/{id}`；不新增 `webp_url`/`original_url` 字段。
- 旧 `GET /api/images` 的 `id`/`url` 映射保持不变。
- Web 管理界面继续使用 `item.url` 生成链接/复制链接和缩略图失败回退，无需前端改动。
- 旧 `POST /api/upload`、`POST /upload`、`GET /uploads/*path`、`GET /api/thumbnail`、`DELETE /api/images/*path` 行为不变。

## CDN（EdgeOne 默认策略，无需规则）

- EdgeOne 默认缓存策略只在源站 `200/206` 时应用缓存规则；`404` 默认缓存 10 秒；其他状态码（含 `302/307`）不缓存。
- `/i/{id}` 返回 `302` + `Cache-Control: no-store`，因此默认策略下不会缓存；浏览器也不会缓存重定向，每次访问会先回源取重定向再请求带后缀 URL。
- `/i/{id}.{ext}` 返回 `200` + `Cache-Control: public, max-age=31536000, immutable`，默认策略按 `max-age` 缓存一年；带后缀 URL 本身就是不同 Cache Key，不需要 `Accept` 请求头 Cache Key。
- 前提：
  - 站点不存在覆盖默认策略的 `/i/*` “不缓存”或“强制缓存”规则/全局配置；
  - 源站 Nginx/OpenResty 关闭 `proxy_cache` 且不改写 `Cache-Control`；
  - 发布后清理一次 `/i/*` 旧缓存（旧版 `/i/{id}` 可能缓存了 200 响应），之后不需要持续配置 EdgeOne 规则。
- 文档需说明 EdgeOne 免费版可用（默认 URL 缓存即可）以及升级后清缓存步骤。

## 验证

- 单元测试覆盖：无后缀 302 目标选择（Accept 含/不含 WebP、`q=0`、`*/*`、GIF/WebP/JPEG/PNG）、带后缀各格式与不匹配 404/406、WebP 转换失败回退原 MIME、缓存头无 `Vary`、Content-Length、删除后缓存清理、v2 上传/列表/缩略图、旧上传映射。
- E2E 覆盖：无后缀重定向及 `Cache-Control: no-store`、带后缀 WebP/PNG 内容类型与字节、迁移旧上传、分页搜索、缩略图认证/缓存、重启后 WebP 缓存复用、删除清理。
- 运行 `cargo fmt --check`、`cargo clippy --bin img-server -- -D warnings`、`cargo test --bin img-server`、`python3 scripts/e2e_test.py --build`、`node --check web/app.js`、compose config、release version check、aarch64 check。
- 不自动发布/打 tag/部署生产。
