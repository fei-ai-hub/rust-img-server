# API Key 管理实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 实现可创建、过期、撤销、显示最近使用时间的多 API Key 管理，保留静态 `UPLOAD_TOKEN` 兼容。

**Architecture:** 在 `src/api_keys.rs` 实现基于 `data/api_keys.json` 的持久化 Key 存储（SHA-256 哈希、原子 0600 写入、60 秒节流更新 `last_used_at`），接入 `auth.rs` 的 Bearer 提取器；在 `api.rs` 提供只允许管理员会话管理的 `/api/v2/api-keys` 路由；在 `web/` 增加 API Keys 面板与一次性明文展示。

**Tech Stack:** Rust 2021、axum 0.3、serde_json、sha2 0.10、tokio；静态 HTML/CSS/JS。

**Spec:** `docs/superpowers/specs/2026-12-19-api-key-management-design.md`

## Global Constraints

- 本计划在模块拆分重构完成后执行；`src/main.rs` 只保留启动/路由组装，新增代码放对应模块。
- 管理接口只接受有效管理员会话 Cookie（`must_change_password=false`），非安全方法必须带 `X-CSRF-Token`；不接受 Bearer token 管理 Key。
- API Key 明文只出现在创建响应与一次性展示中；服务端只保存 SHA-256 hash 与 `ris_` + 前 8 位 hex 前缀；日志/错误/列表不得泄露完整 Key。
- 静态 `UPLOAD_TOKEN`/`UPLOAD_TOKEN_FILE` 继续永久兼容，并保持常量时间比较。
- Key 文件默认 `data/api_keys.json`（`RUST_IMG_SERVER_API_KEYS_FILE` 可覆盖），原子写入且 Unix 权限 `0600`；文件缺失为空，损坏启动失败。
- 过期/撤销 Key 返回 `401` 并带 `WWW-Authenticate: Bearer`；不更新其 `last_used_at`。
- 所有 `/api/*` 响应（含错误）保持 `Cache-Control: private, no-store`；前端不得使用 `innerHTML` 拼接服务端字符串、内联脚本/样式或外部 CDN。
- 不自动发布/打 tag/部署；等待用户明确发布指令。

## Review Focus

- 鉴权泄漏/越权：API Key 是否只获得与静态 token 相同的业务接口权限？管理接口是否拒绝 Bearer/静态 token 和未改密会话？过期/撤销 Key 是否一律 401？
- 时间与持久化：90/180/360 天、永不过期、自定义 1–3650 天计算是否正确？`created_at`/`expires_at`/`last_used_at` 时间单位与边界（恰好到期、空文件、损坏 JSON、0600 权限）是否正确？
- 最近使用时间：成功使用后更新、失败不更新、60 秒节流、写文件失败不阻断业务请求、重启后保留。
- 一次性明文：列表/日志/错误响应中绝不出现完整 Key；创建响应才包含 `key`。
- 前端安全与交互：CSP 无内联；所有文本用 `textContent`；CSRF、422/400、401、403 处理；强制改密期间不可操作。

---

## Tasks

### Task 1: API Key 存储、哈希、过期与最近使用时间

**Files:**
- Create: `src/api_keys.rs`
- Modify: `Cargo.toml`、`Cargo.lock`
- Test: `src/api_keys.rs` 内 `#[cfg(test)] mod tests`（及 `src/test_support.rs` 需要的夹具）

**Interfaces:**
- 新增 `ApiKeyStore`（名称可调整但需在任务内固定）：
  - 加载/保存 `data/api_keys.json`，默认路径读取 `RUST_IMG_SERVER_API_KEYS_FILE`，权限 `0600`。
  - `create_key(name: &str, expires_in_days: Option<u32>, now: u64) -> Result<(CreatedKey, ApiKeyItem), StatusCode>`（或等价返回结构）。
  - `list_keys(now: u64) -> Vec<ApiKeyItem>`。
  - `revoke_key(id: &str, now: u64) -> Result<Option<ApiKeyItem>, StatusCode>`。
  - `delete_key(id: &str) -> Result<bool, StatusCode>`。
  - `authenticate(token: &str, now: u64) -> Option<ApiKeyItem>`（校验 hash、expiry、revoked；成功时按 60s 节流更新 `last_used_at`）。
- 新增 `sha2 = "0.10"` 到 `Cargo.toml`，更新 `Cargo.lock`。
- Key 格式：`ris_` + 64 位 hex；状态计算和 JSON 结构如 spec。

- [ ] **Step 1: 写失败单测**
  - 先写 `api_keys` 测试覆盖：创建格式/前缀/哈希、90/180/360/null/自定义过期、非法名称与天数、过期/撤销判定、最近使用时间更新与 60s 节流、原子写文件权限 `0600`、损坏文件加载失败、重启加载后 Key 仍有效。
  - 运行 `cargo test --bin img-server api_key` 观察 RED（编译失败/断言失败）。
- [ ] **Step 2: 实现存储与哈希**
  - 增加 `sha2` 依赖；实现 JSON 读写（临时文件+rename+0600）、校验、创建/列表/撤销/删除/鉴权与节流时间更新；写失败仅记录 stderr 不阻断鉴权。
- [ ] **Step 3: 运行测试确认 GREEN**
  - `cargo test --bin img-server`（89+ 新单测全部通过）。
- [ ] **Step 4: 静态检查并提交**
  - `cargo fmt --check && cargo clippy --bin img-server -- -D warnings`
  - Commit: `feat: 增加 API Key 存储与过期校验`

### Task 2: 鉴权接入与 API Key 管理接口

**Files:**
- Modify: `src/auth.rs`、`src/api.rs`、`src/main.rs`（启动加载 ApiKeyStore 并注入）
- Test: `src/auth.rs`、`src/api.rs` 内 `#[cfg(test)] mod tests`

**Interfaces:**
- `main.rs` 启动时加载 `ApiKeyStore`（失败退出 1），通过 `AddExtensionLayer` 注入；路由调用 `api_router()`。
- `UploadAuth` 与 `ApiAuth` 的 Bearer 分支先校验静态 token，再查 `ApiKeyStore::authenticate`；两者行为与错误响应保持兼容。
- `api_router()` 注册：
  - `GET /api/v2/api-keys`
  - `POST /api/v2/api-keys`
  - `POST /api/v2/api-keys/{id}/revoke`
  - `DELETE /api/v2/api-keys/{id}`
- 新增 `AdminSession`/`SessionOnly` 提取器（具体名在实现时固定）：只接受有效 Cookie 会话、拒绝 `Authorization` 头，必须 `must_change_password=false`；非安全方法检查 `X-CSRF-Token`。

- [ ] **Step 1: 写失败测试**
  - 测试静态 token 仍可用；有效 API Key 可访问 v2 上传/列表/删除/旧接口；过期/撤销/错误 Key 返回 `401` 并带 `WWW-Authenticate: Bearer`；带 `Authorization` 不会回退 Cookie。
  - 测试管理接口：未登录 `401`、Bearer/静态 token `401`（或按现有未认证语义），`must_change_password=true` `403`，POST/DELETE 缺 CSRF `403`；GET 列表不返回 `key_hash`/完整 `key`；创建 `201` 返回一次性 `key`；撤销 `200` 幂等、`404`；删除 `204`、`404`；所有响应 `private, no-store`；非法名称/过期返回 `400`。
  - 运行测试观察 RED。
- [ ] **Step 2: 实现鉴权接入与路由 handler**
  - 实现 `AdminSession` 提取器、Bearer 双路径校验、4 个管理接口及路由；确保启动加载文件并注入。
- [ ] **Step 3: 运行测试确认 GREEN**
  - `cargo test --bin img-server`。
- [ ] **Step 4: 静态检查并提交**
  - `cargo fmt --check && cargo clippy --bin img-server -- -D warnings`
  - Commit: `feat: 接入 API Key 鉴权与管理接口`

### Task 3: Web 管理界面 API Keys 面板

**Files:**
- Modify: `web/index.html`、`web/app.css`、`web/app.js`
- Test: 现有静态资源单测；E2E/浏览器冒烟覆盖真实交互

**Interfaces:**
- 页面顶栏/管理面板增加「API Keys」入口；API Keys 面板包含列表、刷新、创建表单、一次性 Key 展示区和返回图片管理按钮。
- 列表列：名称、Key 前缀、创建时间、过期时间、最近使用、状态、操作（撤销/删除）；所有字段用 `textContent`。
- 创建表单：名称、有效期选择（90/180/360/永不过期/自定义），自定义显示天数输入；创建成功后展示完整 `key` + 复制按钮 + 一次性提示。
- 复用 `apiFetch` 自动附带 Cookie/CSRF 与 401/403 处理。

- [ ] **Step 1: 写失败静态/E2E 断言**
  - 在 `src/http.rs` 或 `src/api.rs` 单测补充静态 HTML/JS 含 API Keys 面板、创建选项（90/180/360/永不过期/自定义）、无内联脚本/外部 CDN；在 `scripts/e2e_test.py` 增加登录创建 Key、列表/最近使用/撤销/404/CSRF 检查（先写失败断言/脚本）。
- [ ] **Step 2: 实现前端面板与交互**
  - 更新 `index.html`/`app.css`/`app.js`，实现加载、创建、复制一次性 Key、撤销、删除、错误处理，不把服务端字符串拼进 `innerHTML`。
- [ ] **Step 3: 运行单测、E2E 与浏览器冒烟**
  - `cargo test --bin img-server`、`python3 scripts/e2e_test.py --build`、`node --check web/app.js`；使用 Playwright 验证创建/列表/撤销流程且无 JS 报错。
- [ ] **Step 4: 提交**
  - Commit: `feat: 管理界面支持 API Key 管理与最近使用时间`

### Task 4: 文档、配置说明与收尾验证

**Files:**
- Modify: `README.md`、`AGENTS.md`、`docs/api.md`、`docs/design.md`、`docs/operations.md`、`.dsh/skills/img-server-dev/SKILL.md`、`.dsh/skills/img-server-review/SKILL.md`
- Test: 全量验证

**Interfaces:**
- 更新环境变量表：`RUST_IMG_SERVER_API_KEYS_FILE` 默认 `data/api_keys.json`；说明 `/opt/work/data` 挂载内、权限 `0600`、备份包含它。
- API 文档补充 4 个管理接口、请求/响应 JSON、状态码、过期/撤销/最近使用时间语义、静态 token 兼容。
- 安全约定补充 API Key 哈希存储、一次性明文、管理接口仅会话+CSRF、过期/撤销 401。

- [ ] **Step 1: 更新文档**
- [ ] **Step 2: 全量验证**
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
  - aarch64 check 同 refactor 计划；Expected 全部退出 0。
- [ ] **Step 3: 提交**
  - Commit: `docs: 补充 API Key 管理与配置说明`
- [ ] **Step 4: 汇报并等待合并/发布指令**
  - 不自动打 tag/Release/部署。

## Closing Checks

- [ ] 所有新接口响应（含 400/401/403/404）带 `Cache-Control: private, no-store`。
- [ ] 列表/日志/错误和测试输出中不出现完整 API Key 或 `key_hash`（测试可通过创建响应获取临时明文）。
- [ ] 工作区干净，`git diff --check` 通过。
- [ ] 不修改版本声明（除非用户另行要求发版）。
