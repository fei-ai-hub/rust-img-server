# main.rs 模块拆分重构设计

日期：2026-12-19
状态：待确认

## 背景与目标

`src/main.rs` 当前约 5968 行，早期为保持“单文件 Rust 服务”约定而把路由、鉴权、上传、SQLite 索引、缩略图/WebP、公开图片和全部测试放在同一个文件。继续增加 API Key 管理会让该文件更难维护。

本次做**行为不变的重构**：拆分为多个 Rust 模块，便于后续 API Key 功能落在清晰的边界内。

- 目标：拆分 `src/main.rs` 为职责清晰、测试就近放置的模块；二进制名、启动方式、环境变量、HTTP 接口、状态码、响应头、缓存行为、SQLite schema、静态资源、认证流程和现有测试语义全部不变。
- 非目标：本次不新增/修改 API、不改数据库结构、不改前端行为、不改版本号、不发布。
- 约束：保持 Rust 2021 与 axum 0.3 写法；请求路径禁止 `unwrap/expect`；不引入新依赖；`Cargo.toml` 的 `[[bin]] path = "src/main.rs"` 保持不变。

## 方案比较

1. **按职责拆成模块（采用）**：`src/main.rs` 保留为入口和路由组装，业务拆到 `http`、`auth`、`media`、`uploads`、`public_images`、`api` 模块；测试随对应模块迁移。风险可控、可逐步验证，适合后续 API Key 开发。
2. **只新增 `api_keys.rs`，其余仍留在 `main.rs`**：改动小，但 `main.rs` 仍接近 6000 行，问题没有解决。
3. **拆成独立 crate / lib+bin**：工程化程度高，但对单二进制小服务属于过度设计，且可能改变构建、测试和 Dockerfile 行为。

## 模块边界

| 模块 | 职责 |
| --- | --- |
| `src/main.rs` | 模块声明；读取环境配置；构建 `MediaStore`/`AuthState`/`UploadLimiter`/`TokenConfig`；组装 `Router`；启动 HTTP 服务 |
| `src/http.rs` | 响应辅助（`json_response`、`empty_response`、错误/401/403/429 响应）；内嵌静态资源响应与安全头；`force_api_no_store` 中间层 |
| `src/auth.rs` | 账号状态 `AuthRecord` 与原子读写；密码校验/Argon2id；会话 `AuthState`、登录限流、CSRF、Cookie；`SessionAuth`/`ApiAuth`/`SessionJson` 提取器；会话接口；静态 `UPLOAD_TOKEN` 与 Bearer 解析/提取器（为下一阶段接入 API Key 预留位置） |
| `src/media.rs` | `MediaStore`、SQLite 迁移/对账/索引/查询；`ImageItem`/`MediaRecord`/`ImageV2Item` 等数据结构；缩略图与 WebP 缓存生成；文件清理辅助；路径/格式/MIME 公共辅助 |
| `src/uploads.rs` | 上传限制常量、`UploadLimiter`、`UploadPermit`、`UploadBody`、`read_limited*`；v2 二进制上传与旧 base64 上传处理；图片字节校验 |
| `src/public_images.rs` | `/i/{id}` 无后缀 `302` 重定向；`/i/{id}.{ext}` 带后缀图片输出；旧 `/uploads/*path` 原图读取；`stream_original_file`、`accepts_webp` 等 |
| `src/api.rs` | `/api/v2/images` 列表/删除/缩略图与旧 `/api/images*`、`/api/thumbnail` 处理器；`api_router()` 路由定义；健康检查接口可保留在此或 `http.rs` |

测试组织：

- 各模块测试放在本模块 `#[cfg(test)] mod tests`，保持原测试名称与断言语义。
- 跨模块共享的测试夹具（`app_with_token*`、`temp_media_store`、`sample_png`、`get_with_accept`、`test_auth_state` 等）放到 `#[cfg(test)] mod test_support`（`src/test_support.rs`），只参与测试编译。
- 现有单测数量保持 89 个、E2E 断言保持 596 条通过。

## 可见性与兼容性

- 跨模块使用的类型/函数改为 `pub(crate)`；模块内部实现保持私有。
- 保持所有路由路径、提取器行为、错误响应与头信息完全一致。
- 更新 `AGENTS.md`、`README.md`、`docs/design.md`、`.dsh/skills/img-server-dev/SKILL.md`、`.dsh/skills/img-server-review/SKILL.md` 中“单文件服务/测试都在 `src/main.rs`”的过时描述，改为模块布局说明。
- 不修改版本声明；本次作为 `v1.8.0` 后的开发提交，等待后续版本发布指令。

## 验证

- 重构前基线：`cargo test --bin img-server`（89 passed）、`python3 scripts/e2e_test.py --build`（596 assertions）。
- 每个模块迁移后运行对应测试，最终运行 `cargo fmt --check`、`cargo clippy --bin img-server -- -D warnings`、`cargo test --bin img-server`、`python3 scripts/e2e_test.py --build`、`node --check web/app.js`、compose 校验、版本校验、aarch64 check。
- 额外确认 `git diff --stat` 只涉及文件拆分/模块声明/测试迁移/文档更新，无行为代码改动（除必要的 `pub(crate)` 和 `use` 调整）。
