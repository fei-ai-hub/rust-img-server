# SQLite 索引、分页缩放与 WebP 原图协商设计

日期：2026-12-18
状态：已批准（用户确认 SQLite、分页、缩略图及原图 WebP 协商）

## 目标

- 引入 SQLite 元数据索引（默认 `data/images.db`，随现有 `/opt/work/data` 挂载持久化），图片原文件仍保存在 `uploads/`。
- `GET /api/images` 支持分页和路径搜索，管理首页默认每页 24 张，不再一次返回/渲染全部图片；无分页参数/搜索的旧调用保持全量返回兼容。
- 管理首页卡片使用按需生成并缓存的缩略图（最长边 480px JPEG，缓存 `data/thumbnails/`），避免下载原图。
- `GET /uploads/*path` 原图接口按 `Accept` 内容协商：显式接受 `image/webp` 时，对 png/jpg/jpeg 懒生成并返回 WebP（缓存 `data/webp/`，有损质量 80，保留透明）；其他客户端（curl、脚本、`*/*`）原样返回上传文件，现有业务接口和字节不变；GIF 等动图保持原图；响应带 `Vary: Accept`。
- 缩略图与 WebP 转换共享有限并发（Semaphore，最多 2 个并行转换），转换失败回退原图/返回错误，不影响原图读取。

## 存储与接口

- 新增环境变量可选覆盖：`RUST_IMG_SERVER_DB_FILE`（默认 `data/images.db`）、`RUST_IMG_SERVER_THUMB_DIR`（默认 `data/thumbnails`）、`RUST_IMG_SERVER_WEBP_DIR`（默认 `data/webp`）；生产 compose 已挂载 `/opt/work/data`，无需新增挂载。
- SQLite 表 `images(path TEXT PRIMARY KEY, size INTEGER, modified INTEGER, format TEXT)` 与排序索引 `(modified DESC, path ASC)`；启动时扫描 `uploads/` 增量对账（忽略符号链接、非图片、非法路径），上传/删除同步更新索引；数据库 WAL 模式、文件权限 0600。
- `GET /api/images` 查询参数 `page`、`page_size`（默认 24，最大 100）、`q`（路径子串，LIKE 转义）；响应 `{items,total,page,page_size,total_pages}`，每项新增 `thumbnail_uri`。无分页/搜索参数时保持旧全量行为并补充统计字段。
- `GET /thumbnails/*path`：受 `ApiAuth` 保护（Cookie 会话或 Bearer token）；懒生成/校验源文件修改时间并缓存 JPEG 缩略图，404/500 处理同图片规则；删除原图清理缩略图和 WebP 缓存。
- `GET /uploads/*path`：原图公开读取不变；`Accept` 明确含 `image/webp`（q>0）且源为 png/jpg/jpeg 时读取/生成 WebP 缓存并返回 `image/webp` + `Vary: Accept`，失败回退原图；源为 webp 返回原文件 `image/webp`；gif 等不转换。

## 测试与文档

- 单测/路由：SQLite 对账、分页/搜索/兼容全量、缩略图认证/缓存/与删除清理、`Accept` WebP 协商（含 q=0/通配符回退原图/WebP 源/转换失败回退）、原有 78 个测试保持通过。
- E2E 脚本扩展分页、缩略图、WebP 协商检查；更新 README、docs/api.md、docs/design.md、docs/operations.md、AGENTS.md 与 `Cargo.toml`/`Cargo.lock`、`Dockerfile`（交叉编译 C 依赖）。
