# 无扩展名访问与 v2 图片接口实现计划

**Design:** `docs/superpowers/specs/2026-12-19-extensionless-v2-api-design.md`

## Task 1: SQLite 增量迁移与 v2 数据查询

- 扩展 `images` 表：`id`、`mime`、`width`、`height`；已有库通过 `PRAGMA table_info` 增量加列和唯一索引。
- `reconcile` 为历史文件回填 ID/MIME/宽高并保持已有 ID 稳定；`index_relative` 为旧上传写入 ID/MIME/宽高；新增按 ID 查询、v2 记录插入、v2 分页/搜索。
- 旧 `ImageItem` 增加 `id`、`url`；新增 `ImageV2Item`、`ImageListV2Resp`。

## Task 2: 新接口与访问协商

- `GET /i/{id}`：按数据库记录返回原图/WebP，`Vary: Accept`、公开长缓存；失败回退原图。
- 新上传 `POST /api/v2/images`：二进制 body、Content-Type/格式校验、大小/并发/超时限制、201 返回。
- 新列表/缩略图/删除 `/api/v2/images*`，统一受 `/api/*` 中间层 `private, no-store`。
- 旧 `GET /uploads/*path` 移除 WebP 协商/Vary；旧 `/api/images` 暴露 `id`/`url`。

## Task 3: 前端、测试与文档

- `web/app.js` 切换到 v2 接口、二进制上传、`/i/{id}` 链接、`thumbnail_url`。
- 更新/新增 Rust 单测、E2E、Playwright 校验；覆盖迁移回填、协商、兼容、删除/重启。
- 更新 `docs/cdn.md`、`docs/api.md`、`docs/design.md`、`docs/operations.md`、`README.md`、`AGENTS.md`。
- 运行 fmt/clippy/test/e2e/node/compose/aarch64 检查；提交 `main`（不自动发布 Release，等待用户发布指令）。
