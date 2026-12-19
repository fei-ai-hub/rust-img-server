# main.rs 模块拆分重构实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 `src/main.rs`（约 5968 行）按职责拆分为模块，保持所有现有行为、接口和测试不变。

**Architecture:** 采用纯重构方式把现有代码逐块移动到 `src/http.rs`、`src/auth.rs`、`src/media.rs`、`src/uploads.rs`、`src/public_images.rs`、`src/api.rs` 与 `#[cfg(test)] src/test_support.rs`，`src/main.rs` 只保留启动与路由组装；跨模块项改为 `pub(crate)`，测试随模块迁移。

**Tech Stack:** Rust 2021、axum 0.3、tokio 1、rusqlite、image/webp；不新增依赖。

**Spec:** `docs/superpowers/specs/2026-12-19-main-rs-module-refactor-design.md`

## Global Constraints

- 不改变任何 HTTP 路由、状态码、响应头、缓存策略、鉴权行为、SQLite schema/迁移、上传限制和静态资源内容。
- 不改 `Cargo.toml` 的 bin 配置，不新增依赖，不改版本号。
- 请求路径继续禁止 `unwrap/expect`；保留常量时间 token 比较。
- 所有模块位于 `src/`，使用 `pub(crate)` 控制跨模块可见性。
- 本次不自动提交/发布/部署；未收到发布指令前不创建 tag 或 Release。
- 临时测试文件只使用 `/tmp/opencode` 或系统临时目录，不写入仓库 `uploads/`、`data/`。

## Review Focus

- 模块拆分后所有原路由（`/`、`/assets/*`、`/healthz`、`/readyz`、`/upload`、`/thumbnail`、`/uploads/*path`、`/i/*`、`/api/*`）是否仍注册且行为一致。
- 鉴权边界：Bearer/Cookie、`UploadAuth`/`ApiAuth`、CSRF、`must_change_password`、登录限流是否不变。
- SQLite 对账/迁移、缩略图/WebP 缓存、删除清理和上传限制是否保持原逻辑。
- 测试是否全部保留并通过（89 单测 + 596 E2E），没有通过删除测试来“通过重构”。

---

## Tasks

### Task 1: 拆分 `http`、`auth` 与 `test_support`

**Files:**
- Create: `src/http.rs`、`src/auth.rs`、`src/test_support.rs`
- Modify: `src/main.rs`
- Test: 模块内 `#[cfg(test)] mod tests`（迁移现有测试）

**Interfaces:**
- `http.rs` 导出响应辅助、静态资源 handler、`force_api_no_store`。
- `auth.rs` 导出 `AuthState`、`AuthRecord`、`SessionAuth`、`ApiAuth`、`SessionJson`、`TokenConfig`、`UploadAuth`、`parse_bearer_token`、`constant_time_eq`、`load_token`/`load_token_from`/`validate_token` 等跨模块项。
- `main.rs` 先以 `mod http; mod auth;` 接入并继续编译。

- [ ] **Step 1: 记录基线测试结果**
  - 运行 `cargo test --bin img-server`，确认 89 passed。
- [ ] **Step 2: 迁移 `http.rs` 与 `auth.rs`**
  - 把响应辅助、静态资源、`force_api_no_store` 移到 `src/http.rs`；把账号/会话/密码/CSRF/静态 token/Bearer 提取器/会话 handler 移到 `src/auth.rs`。
  - 将跨模块使用的项标为 `pub(crate)`；将 auth 相关单测一并迁入 `src/auth.rs` 的 `#[cfg(test)] mod tests`；共享测试夹具放入 `src/test_support.rs`。
- [ ] **Step 3: 编译并运行单测**
  - Run: `cargo test --bin img-server`
  - Expected: `89 passed`、0 failed。
- [ ] **Step 4: 运行静态检查并提交**
  - Run: `cargo fmt --check && cargo clippy --bin img-server -- -D warnings`
  - Commit: `refactor: 拆分 http 与 auth 模块`

### Task 2: 拆分 `media`、`public_images` 与 `uploads`

**Files:**
- Create: `src/media.rs`、`src/public_images.rs`、`src/uploads.rs`
- Modify: `src/main.rs`
- Test: 各模块内 `#[cfg(test)] mod tests`

**Interfaces:**
- `media.rs` 导出 `MediaStore`、`MediaRecord`、查询/列表结构、缓存/缩略图/WebP 生成与路径辅助。
- `public_images.rs` 导出 `/i/*`、`/uploads/*` 处理器及图片流式/格式协商辅助。
- `uploads.rs` 导出上传限制/提取器、上传 handler 与图片校验辅助。

- [ ] **Step 1: 迁移 `media.rs`**
  - 移动 `MediaStore`、SQLite 配置/迁移/扫描、记录读写、缩略图/WebP 缓存与生成、静态列表/删除中的共享辅助；移动对应单测。
- [ ] **Step 2: 迁移 `public_images.rs` 与 `uploads.rs`**
  - 移动公开图片路由逻辑（`serve_public_image`、`serve_suffixed_image`、`serve_image`）与上传逻辑（`UploadLimiter`/`UploadPermit`/`UploadBody`、`upload_v2`、`upload`）；移动对应单测。
- [ ] **Step 3: 编译并运行单测与 E2E**
  - Run: `cargo test --bin img-server` -> 89 passed。
  - Run: `python3 scripts/e2e_test.py --build` -> 596 assertions passed。
- [ ] **Step 4: 静态检查并提交**
  - Run: `cargo fmt --check && cargo clippy --bin img-server -- -D warnings`
  - Commit: `refactor: 拆分 media、public_images 与 uploads 模块`

### Task 3: 拆分 `api`、精简 `main.rs` 并更新文档

**Files:**
- Create: `src/api.rs`
- Modify: `src/main.rs`、`AGENTS.md`、`README.md`、`docs/design.md`、`.dsh/skills/img-server-dev/SKILL.md`、`.dsh/skills/img-server-review/SKILL.md`

**Interfaces:**
- `api.rs` 导出 `api_router()`、`/api/v2/images` 列表/删除/缩略图 handler 与旧 `/api/images*`、`/api/thumbnail` handler。
- `main.rs` 保留 `mod ...` 声明、启动配置、路由组装与监听，不再包含业务实现和大量测试。

- [ ] **Step 1: 迁移 `api.rs` 与剩余测试**
  - 移动 `api_router`、管理 API/旧兼容 API handler、健康检查实现（如仍留在 api）及其测试；清理 `main.rs` 仅保留启动与组装。
- [ ] **Step 2: 更新文档**
  - 将 README/AGENTS/design/skill 中的“单文件 `src/main.rs`/测试都在 `main.rs`”改成模块布局说明，并列出模块职责。
- [ ] **Step 3: 全量验证**
  - Run:
    ```bash
    cargo fmt --check
    cargo clippy --bin img-server -- -D warnings
    cargo test --bin img-server
    python3 scripts/e2e_test.py --build
    node --check web/app.js
    docker compose -f compose.yaml config >/dev/null
    docker compose -f compose.yaml -f compose.dev.yaml config >/dev/null
    python3 scripts/check_release_version.py --version v1.8.0
    ```
  - Expected: 全部退出 0，单测 89 passed，E2E 596 assertions。
  - 运行 aarch64 check：`CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc cargo check --locked --target aarch64-unknown-linux-gnu --bin img-server`。
- [ ] **Step 4: 提交**
  - Commit: `refactor: 精简 main 入口并更新模块文档`
- [ ] **Step 5: 汇总改动并等待集成确认**
  - 报告模块文件、测试结果、无行为变化检查结果；不自动打 tag/发版。

## Closing Checks

- [ ] 全量门禁通过且工作区干净。
- [ ] `git diff --check` 通过。
- [ ] 不修改 `Cargo.toml` 依赖与版本，不创建 tag/Release/部署。
