---
name: img-server-review
description: Review checklist for rust-img-server changes — auth boundary, path traversal, panic/error mapping, upload limits, tests, and deployment consistency.
---

# rust-img-server 评审清单

按下面顺序过一遍，只报实际命中的问题，并给出文件:行号。

## 1. 鉴权边界

- `POST /api/v2/images`、`GET /api/v2/images*`、`DELETE /api/v2/images/{id}`、临时解析接口与 v2 缩略图是否仍由 `ApiAuth`（有效 API Key Bearer 或管理员会话 Cookie）保护？新增写接口是否也挂在 `/api/*` 并鉴权？
- 旧接口 `POST /api/upload`（及 `/upload` 别名）、`GET /api/images`、`DELETE /api/images/*path`、`GET /api/thumbnail` 是否只接受管理员会话 Cookie，并拒绝 `Authorization`/API Key Bearer（返回 401）？
- 日志、错误响应、返回体里不得出现完整 API Key、Key 哈希、会话 ID 或 CSRF token。
- `GET /i/{id}`、`GET /i/{id}.{ext}`、`GET /uploads/*path`、`/healthz`、`/readyz` 设计上公开，不要误加鉴权；但也别把敏感文件放进 `uploads/`。所有 `/api/*` 响应必须带 `Cache-Control: private, no-store`，`/healthz`/`/readyz` 带 `no-store`；CDN 必须绕过 `/api/*`（见 `docs/cdn.md`）。`/i/{id}` 返回 `302 + no-store`（无 `Vary`），`/i/{id}.{ext}` 返回 `200 + public, max-age=86400, immutable`（1 天、无 `Vary`），旧 `/uploads/*path` 迁移期固定原图（同缓存头、无 `Vary`）。
- 启动是否已完全移除静态 token 环境变量/文件依赖？API Key 是否只用于 v2 接口且不能管理 API Key/访问旧接口？
- API Key：只存 SHA-256 哈希与前缀，创建响应和前端一次性显示外不得出现完整 Key/哈希；过期/撤销/无效 Key 返回 401 + `WWW-Authenticate: Bearer`；`/api/v2/api-keys*` 是否只接受管理员会话 Cookie + CSRF、拒绝 Bearer/未改密会话？最近使用时间是否只在成功鉴权后更新并按 60 秒节流？`data/api_keys.json` 是否 `0600`、损坏启动失败？

## 2. 路径与文件

- `serve_image` 用 `path.contains("..")` 拦截穿越，并额外按 `Path::components()` 拒绝根路径/盘符；axum 0.3 会解码 `%2e%2e`，已有测试覆盖。仍不处理 symlink；如需更严可 canonicalize 后校验前缀。
- 读取响应已按扩展名设置 `Content-Type` 与 `X-Content-Type-Options: nosniff`，流式返回并带 1 天公开缓存头（`public, max-age=86400, immutable`）；新增图片类型时同步 `content_type_for`。

## 3. panic 与错误映射

- 现状已修：`upload` 对缺失逗号、非法 base64、类型不支持返回 `400`，`create_dir_all` / `fs::write` 失败返回 `500`（并写 stderr），请求路径上无 `unwrap`；body 读取超 30 秒返回 `408`，permit 随 future drop 释放。
- 新增代码继续保持：请求路径上禁止 `unwrap/expect`，用 `map_err` 映射状态码，并补对应的 4xx 路由测试。

## 4. 资源与滥用

- 已实现：请求体 ≤ 10 MiB（`Content-Length` + 流式计数双保险）、解码后图片 ≤ 7 MiB、上传并发 ≤ 8，超限分别返回 `413` / `429`；body 读取超时返回 `408`。
- 仍缺：per-IP 速率限制和磁盘配额；公开部署建议在反向代理层补速率限制。
- base64 解码仍整块进内存，但已被 body 上限和并发上限共同约束。

## 5. 测试

- 鉴权相关测试不得触碰文件系统；路由级用 `tower::ServiceExt::oneshot`。
- 测试放在对应模块的 `#[cfg(test)] mod tests`（共享夹具在 `src/test_support.rs`），入口 `cargo test --bin img-server`。
- 修 bug 时先补失败用例；改了 401 行为要覆盖 `WWW-Authenticate`；健康检查、API Key 生命周期、旧接口仅 Cookie 与拒绝 API Key 等行为保持测试覆盖。

## 6. 部署一致性

- 版本号：`Cargo.toml` 应与最近稳定 tag 对齐，并与 `README.md`、`AGENTS.md`、`Dockerfile`、`Makefile`、`compose.yaml`、`compose.dev.yaml`、`docs/operations.md` 保持一致；用 `python3 scripts/check_release_version.py --version vX.Y.Z` 复核。
- 发布目标：main push / PR 只运行 `.github/workflows/ci.yml`，不发布镜像；`v*` tag 由 `.github/workflows/release.yml` 校验版本声明/CI 后创建 GitHub Release 并调用组织 reusable workflow 推 GHCR `vX.Y.Z` + `latest`。GHCR 旧 untagged 版本由 `ghcr-cleanup.yml` 定期清理。
- `compose.yaml` 必须固定 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z`，不含 `build:` 段和顶层 `volumes:`，数据 bind mount 到宿主机目录；默认只绑定 `127.0.0.1`。
- 部署以 `Dockerfile` 为准：多阶段构建、基础镜像固定 tag、容器内 uid/gid `1000:1000` 非 root；`uploads` 目录需 `chown -R 1000:1000 uploads`。
- 新依赖是否会破坏旧工具链（`rust-toolchain.toml` 固定版本）或 CI（ubuntu-22.04）。

## 7. 约定

- 保持现有模块边界（`http`/`auth`/`media`/`uploads`/`public_images`/`api`），新增功能放在对应模块，避免重新堆回 `main.rs`。
- 提交信息沿用 Conventional Commits（`feat:` / `fix:` / `docs:` / `ci:` / `chore:`，中文描述）。
- 非平凡改动先写 `docs/superpowers/specs/` 设计，再写 `docs/superpowers/plans/` 计划，按 TDD 步骤执行。
- 未经用户/维护者明确发布指令，不得创建/推送 `vX.Y.Z` tag 或 GitHub Release。
