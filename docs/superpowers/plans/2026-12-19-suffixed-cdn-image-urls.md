# 带后缀缓存 URL 与无后缀重定向 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `/i/{id}` 改为按源图格式与 `Accept` 返回 `302` 重定向，新增带后缀且可长期 CDN 缓存的 `/i/{id}.{ext}` 图片 URL，并让 EdgeOne 默认缓存策略在零规则配置下工作。

**Architecture:** 复用现有 `MediaStore` 与图片转换缓存，在 `src/main.rs` 的 `/i/*id` handler 中解析无后缀/带后缀路径：无后缀执行记录查询与目标后缀选择并返回 `302 + no-store`；带后缀按格式严格输出原图/WebP（WebP 转换失败回退原图）并统一返回 `public, max-age=31536000, immutable`、无 `Vary`。E2E 与文档同步改为新语义。

**Tech Stack:** Rust 2021、axum 0.3、hyper 0.14、tokio 1、rusqlite、image 0.25、webp 0.3；Python 3 E2E 脚本。

**Spec:** `docs/superpowers/specs/2026-12-19-suffixed-cdn-image-urls-design.md`

## Global Constraints

- 服务保持单文件 `src/main.rs`，测试写在文件内 `#[cfg(test)] mod tests`。
- 工具链固定 `1.99.0`，`Cargo.lock` 必须提交。
- 所有 `/api/*` 响应保持 `Cache-Control: private, no-store`；新增逻辑只改 `/i/*`，不动 `/api/*` 鉴权与缓存分类。
- `/i/{id}` 只返回 `302` + `Cache-Control: no-store` + `Location: /i/{id}.{ext}` + `nosniff`，无 body、无 `Vary`；禁止 `301/308`。
- `/i/{id}.{ext}` 的 `200` 响应必须带 `Content-Type`、`Content-Length`、`X-Content-Type-Options: nosniff`、`Cache-Control: public, max-age=31536000, immutable`，无 `Vary`。
- 支持后缀仅 `webp`、`png`、`jpg`、`jpeg`、`gif`；非法/不匹配返回 `404`，`.webp` 遇 GIF/不可转换格式返回 `406`。
- WebP 转换/缓存失败时必须回退原图字节与原 MIME，仍返回 `200` 且带长缓存头。
- 旧 `/uploads/*path` 仅原图字节、无 `Vary`；旧 `/api/*` 字段/行为不变。
- 当前分支为 `feat/suffixed-cdn-image-urls`，不直接提交 `main`，不创建 tag/Release，不部署生产。
- 不写入机器特有路径、token 或测试产物；临时数据使用 `/tmp/opencode`。

## Review Focus

- `Accept` 解析：无 Accept、`*/*`、`image/webp;q=0` 必须跳原后缀；`image/avif,image/webp,*/*;q=0.8` 必须跳 `.webp`；源 GIF 即使带 WebP Accept 也跳 `.gif`。
- 后缀严格性：`.png` 访问 JPEG/WebP/GIF、`.jpg` 访问 PNG、`.gif` 访问 PNG、未知后缀、多点/非法 ID 必须返回 `404`，不能误返回内容。
- WebP 失败回退：`.webp` 在缓存目录不可写/源不可解码时返回原图字节且 `Content-Type` 为原 MIME（不是 `image/webp`），并保持 `immutable`、无 `Vary`。
- 响应头：302 必须带 `Cache-Control: no-store` 且无 `Vary`；200 带 `Content-Length`、`immutable`、无 `Vary`；404/406 不返回图片缓存头。
- 旧路径兼容：`/uploads/*path` 仍返回原图、无 `Vary`、忽略 `Accept: image/webp`；旧上传映射与 v2 字段不变。

---

## Tasks

### Task 1: `/i/{id}` 重定向与 `/i/{id}.{ext}` 格式输出（含单元测试）

**Files:**
- Modify: `src/main.rs`
- Test: `src/main.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- `fn accepts_webp(headers: &HeaderMap) -> bool` 保留，用于无后缀重定向目标选择。
- `async fn stream_original_file(full_path: &std::path::Path, content_type: &str) -> Response<Body>` 移除 `vary_accept` 参数，所有原图响应都不再带 `Vary`。
- 新增 `fn record_mime(record: &MediaRecord) -> String`；`fn split_public_image_path(raw: &str) -> Option<(&str, Option<&str>)>` 解析 `/i/*id` 的通配符内容（只允许一个点）。
- `async fn serve_public_image(Extension<MediaStore>, Path<String>, HeaderMap) -> Response<Body>`：
  - 无后缀：查记录并确认文件存在，PNG/JPEG 按 `accepts_webp` 选 `.webp` 或原后缀，已有 WebP 选 `.webp`，GIF 选 `.gif`，返回 `StatusCode::FOUND`、`Location`、`Cache-Control: no-store`、`nosniff`。
  - 带后缀：`.webp` 复用 `store.cached_webp` 生成/缓存，成功返回 `image/webp`；转换/缓存失败及源 `image/webp` 走 `stream_original_file`；GIF/其他返回 `406`；`.png`/`.jpg`/`.jpeg`/`.gif` 仅在 MIME 匹配时 `stream_original_file`，否则 `404`。
- `ImageV2Item` 不新增字段，`url` 仍为 `/i/{id}`；旧 `/uploads` 与 `/api/thumbnail` 行为不变。

- [ ] **Step 1: 更新现有单元测试到新契约（先写失败测试）**
  - 在 `thumbnail_requires_auth_caches_jpeg_and_cleans_on_delete`：
    - `GET /i/{media_id}` 无 Accept 断言 `302`、`Location: /i/{media_id}.png`、`Cache-Control: no-store`、无 `Vary`。
    - `GET /i/{media_id}` + `Accept: image/webp` 断言 `302`、`Location: /i/{media_id}.webp`、`Cache-Control: no-store`。
    - `GET /i/{media_id}.webp` 断言 `200`、`Content-Type: image/webp`、`Content-Length` 等于 body 长度、RIFF/WEBP、`Cache-Control: public, max-age=31536000, immutable`、无 `Vary`、`webp_path` 存在。
    - `GET /i/{media_id}.png` 断言 `200`、`image/png`、原图字节、无 `Vary`。
  - 在 `webp_conversion_skips_gif_existing_webp_and_falls_back_on_cache_error`（可重命名为 `suffixed_image_routes_cover_formats_and_fallback`）：
    - GIF 无后缀（带 WebP Accept）`302` 到 `.gif`；`.gif` 返回原 GIF；`.webp` 返回 `406`；`.png` 返回 `404`。
    - 已有 WebP 无后缀 `302` 到 `.webp`；`.webp` 返回原始 WebP 字节；`.png` 返回 `404`。
    - 增加 JPEG 样例：无 Accept `302` 到 `.jpg`，带 Accept `image/webp` `302` 到 `.webp`；`.jpg`/`.jpeg` 返回原始 JPEG 字节；`.webp` 返回 `200` `image/webp` RIFF/WEBP；`.png` 返回 `404`。
    - 缓存目录不可写时 PNG `.webp` 返回 `200`、`Content-Type: image/png`、原 PNG 字节、`immutable`、无 `Vary`。
    - 不支持后缀 `.bmp` 与多点路径返回 `404`。
  - 在 `v2_upload_list_access_thumbnail_and_delete`：
    - `/i/{id}` 无 Accept 断言 `302` + `Location: /i/{id}.png` + `no-store`；`/i/{id}.png` 断言 `200` + `image/png` + `png` 字节 + 无 `Vary`；带 `Accept: image/webp` 的无后缀断言 `302` 到 `.webp`；`/i/{id}.webp` 断言 `200` + `image/webp` + RIFF/WEBP + 无 `Vary`。
  - 在 `legacy_upload_exposes_id_mapping_and_old_access_is_original_only`：
    - `/i/{id}` 带 `Accept: image/webp` 断言 `302` 到 `/i/{id}.webp`；请求 `/i/{id}.webp` 断言 `200` + `image/webp` + RIFF。
  - 保留旧 `/uploads` 的 `Accept: image/webp` 仍返回 `image/png` 且无 `Vary` 断言。

- [ ] **Step 2: 运行测试确认 RED**

Run: `cargo test --bin img-server`
Expected: 失败，断言现有 `/i/{id}` 返回 `200` 与期望 `302`/Location 不符。

- [ ] **Step 3: 实现 handler 与 helper**
  - 删除 `stream_original_file` 的 `vary_accept` 参数及 `Vary` 插入逻辑，更新所有调用处。
  - 新增 `record_mime`、`split_public_image_path`，把现有 `serve_media_record` 拆成无后缀重定向与带后缀格式输出逻辑；`serve_public_image` 按解析结果分派。
  - WebP 响应设置 `Content-Length`；转换失败/已有 WebP/原图回退都通过 `stream_original_file` 保持统一长缓存头与无 `Vary`；成功 WebP 响应同样无 `Vary`。
  - 确保 `empty_response(StatusCode::FOUND)` 已带 `no-store` 与 `nosniff`，设置 `Location` 失败时返回 `500`。

- [ ] **Step 4: 运行测试确认 GREEN**

Run: `cargo test --bin img-server`
Expected: `89 passed`（或新增测试后的总数为全绿，0 failed）。

- [ ] **Step 5: 运行静态检查并提交**

Run: `cargo fmt --check && cargo clippy --bin img-server -- -D warnings`
Expected: 均退出 0。

```bash
git add src/main.rs
git commit -m "feat: 无后缀图片重定向到带后缀缓存 URL"
```

### Task 2: E2E 覆盖重定向与带后缀格式

**Files:**
- Modify: `scripts/e2e_test.py`

**Interfaces:**
- 复用 `Client.request`、`expect`、`expect_status`、`upload_png`。
- 断言无后缀 `302` + `Location` + `Cache-Control: no-store`；带后缀 `200` + `Content-Type` + 字节 + `Cache-Control: public, max-age=31536000, immutable` + 无 `Vary`。

- [ ] **Step 1: 更新 E2E 断言**
  - 文档字符串更新为无后缀重定向 + 带后缀缓存 URL。
  - `check_unauthenticated_api`：未知无后缀 ID `404`，未知带后缀 ID `404`。
  - `check_bearer_compatibility_and_images`：旧上传映射 ID 的 `/i/{id}` 无 Accept 返回 `302` 到 `.png`，`.png` 返回原图 `200 image/png`；带 `Accept: image/webp` 返回 `302` 到 `.webp`，`.webp` 对不可解码旧 PNG 回退 `200 image/png` 且无 `Vary`。
  - `check_pagination_thumbnails_and_webp`：
    - 无 Accept/`*/*`/`image/webp;q=0`/`image/png,image/*;q=0.8` → `302` 到 `/i/{id}.png` 且 `Cache-Control: no-store`。
    - `Accept: image/webp` 与浏览器 `Accept: image/avif,image/webp,*/*;q=0.8` → `302` 到 `/i/{id}.webp` 且 `no-store`。
    - `/i/{id}.webp` → `200 image/webp`、RIFF/WEBP、`immutable`、无 `Vary`；`/i/{id}.png` → `200 image/png`、原始字节、`immutable`、无 `Vary`。
    - `/i/{id}.gif` 与 `/i/{id}.bmp` 在 PNG 记录上返回 `404`。
    - 保留旧 `/uploads` 忽略 `Accept: image/webp` 的断言。
  - `check_restart_persistence`：重启后无后缀带 Accept 仍 `302` 到 `.webp`，`.webp` 命中缓存 `200 image/webp`；无后缀无 Accept `302` 到 `.png`，`.png` 返回原图。
  - 保留删除后清理缩略图/WebP 缓存断言。

- [ ] **Step 2: 运行 E2E 确认通过**

Run: `python3 scripts/e2e_test.py --build`
Expected: `e2e tests passed (<N> assertions)` 且退出 0。

- [ ] **Step 3: 提交**

```bash
git add scripts/e2e_test.py
git commit -m "test: 覆盖无后缀重定向与带后缀图片访问"
```

### Task 3: 文档与 CDN 说明同步

**Files:**
- Modify: `README.md`
- Modify: `AGENTS.md`
- Modify: `docs/api.md`
- Modify: `docs/cdn.md`
- Modify: `docs/design.md`
- Modify: `docs/operations.md`
- Modify: `.dsh/skills/img-server-dev/SKILL.md`
- Modify: `.dsh/skills/img-server-review/SKILL.md`

**Interfaces:**
- 文档契约：`/i/{id}` = `302 + no-store` 重定向；`/i/{id}.{ext}` = `200 + immutable` 缓存目标；v2 `url` 仍为 `/i/{id}`。
- `docs/cdn.md` 明确说明 EdgeOne 无需配置规则、默认策略即可缓存带后缀 URL，并写明前提与部署后清 `/i/*` 旧缓存要求。

- [ ] **Step 1: 更新文档**
  - API 安全/缓存表：公开路由改列 `/i/{id}` 与 `/i/{id}.{ext}`；补无后缀目标选择表与带后缀严格格式/404/406/失败回退说明；说明无 `Vary`。
  - CDN 文档：删除“需要按 Accept 缓存键/明确 WebP 变体”旧表述，写明默认缓存策略行为（仅 200/206 应用规则、302/307 不缓存、404 缓存 10s、`no-store` 阻止缓存、`max-age` 生效）、无需 EdgeOne 规则、前提（无 `/i/*` 覆盖规则、Nginx 无缓存/不改头、升级清 `/i/*` 旧缓存）和自检命令。
  - 设计/运维/README/AGENTS/项目 skill 文档同步新 URL 语义、测试描述与前端 `url` 不变。

- [ ] **Step 2: 运行全量验证**

Run:
```bash
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
python3 scripts/e2e_test.py --build
/tmp/opencode/node-v22.24.0-linux-x64/bin/node --check web/app.js
docker compose -f compose.yaml config >/dev/null
docker compose -f compose.yaml -f compose.dev.yaml config >/dev/null
python3 scripts/check_release_version.py --version v1.7.0
```
Expected: 所有命令退出 0；单测 0 failed；E2E 断言全通过。

- [ ] **Step 3: 提交**

```bash
git add README.md AGENTS.md docs/api.md docs/cdn.md docs/design.md docs/operations.md .dsh/skills/img-server-dev/SKILL.md .dsh/skills/img-server-review/SKILL.md
git commit -m "docs: 更新带后缀图片缓存 URL 与 EdgeOne 默认策略说明"
```

## Closing Checks

- [ ] 在分支上运行全量门禁（含 aarch64 check）并记录结果。
- [ ] 检查 `git diff --check` 与工作区干净。
- [ ] 不在 `main` 上提交，不创建 tag/Release，不部署生产；将分支交给人决定合并方式。
