# 发布说明

本项目遵循 `fei-ai-hub` 组织版本发布规约：默认分支 push/PR 运行 CI；稳定版通过 **tag 驱动**的 `release` workflow 发布。

> **禁止自动发布 Release**：未收到用户/维护者明确发布指令前，不得创建或推送 `vX.Y.Z` tag，不得创建或发布 GitHub Release，也不得自动执行发布版本号升级提交。

## 镜像与触发

| 触发 | 行为 | 镜像产物 |
| --- | --- | --- |
| push 到 `main` / PR | 仅运行 `ci.yml` 测试与镜像构建检查，不发布镜像 | 无 |
| push 稳定版 annotated tag `vX.Y.Z` | `release.yml` 校验 tag/版本声明/默认分支 CI 后创建 GitHub Release 并发布镜像 | `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z` + `latest` |
| `workflow_dispatch --ref vX.Y.Z` | 对已有 tag 重跑 `release.yml`（Release 已存在时保持幂等） | 同上 |
| PR / 其他分支 push | 仅运行 CI 测试 | 无 |

- 镜像库：`ghcr.io/fei-ai-hub/rust-img-server`（GHCR，Public），每次发布都是 `linux/amd64` + `linux/arm64` 多架构 manifest。
- 发布统一使用组织 reusable workflow `fei-ai-hub/.github/.github/workflows/ghcr-publish.yml@main`，项目内不重复实现 GHCR 登录、多架构构建和 package 可见性校验。
- 发布后必须校验 package 可见性为 Public，并在未登录 GHCR 的环境执行匿名拉取。
- 生产部署固定 `vX.Y.Z` 或 digest（`ghcr.io/fei-ai-hub/rust-img-server@sha256:...`），不要使用会移动的 `main` 或 `latest`。

## 日常开发

直接向 `main` 提交并通过 PR/CI；`ci.yml` 运行：

1. `cargo fmt --check`
2. `cargo clippy --bin img-server -- -D warnings`
3. `cargo test --bin img-server`
4. `cargo build --release --locked`
5. 二进制冒烟测试
6. `e2e`：真实启动二进制并跑 `scripts/e2e_test.py --build`（健康检查、静态界面、账号登录/强制改密/会话/CSRF/登出、API Key 鉴权与旧接口 Cookie-only 限制、上传/读取/删除、重启持久化、登录失败限流、损坏状态启动失败）
7. `docker-build-amd64` / `docker-build-arm64` 并行：校验 compose 配置，分别构建 amd64 / arm64 镜像并在容器内冒烟 `/healthz`、`/readyz`、上传/读取与挂载目录属主；使用 buildx GHA 缓存复用工具链、依赖和运行时层，测试 job 使用 Cargo 缓存

不需要为日常改动修改版本号。日常提交只运行 CI，不发布镜像；生产部署使用稳定版 tag 对应的固定版本镜像。

## 稳定版发布

版本号来源保持同步：

- `Cargo.toml`（`version`，不带 `v`）与 `Cargo.lock`
- `README.md`（`当前版本：` 与镜像 tag）
- `AGENTS.md`（版本）
- `Dockerfile`（`ARG VERSION`）
- `Makefile`（`VERSION`）
- `compose.yaml`（固定镜像 tag）
- `compose.dev.yaml`（本地构建 `VERSION`）
- `docs/operations.md`（示例镜像 tag）

### 步骤（收到明确发布指令后执行）

1. 切到 `main` 并同步：

   ```bash
   git switch main
   git pull --ff-only
   ```

2. 按语义化版本确定新版本号（bug/安全修复 → PATCH；新功能 → MINOR；不兼容变更 → 1.0+ 用 MAJOR、0.x 用 MINOR；纯文档/测试/CI/无行为变化重构不发版）。

3. 更新所有版本声明，例如从 `v1.4.0` 升到 `v1.4.1`：

   ```bash
   # 修改 Cargo.toml 的 version，并用 cargo 更新 Cargo.lock 中的版本
   cargo test --bin img-server
   # 同步更新 README.md、AGENTS.md、Dockerfile、Makefile、compose.yaml、compose.dev.yaml、docs/operations.md
   python3 scripts/check_release_version.py --version v1.4.1
   ```

4. 提交版本号变更并推送到 `main`：

   ```bash
   git add Cargo.toml Cargo.lock README.md AGENTS.md Dockerfile Makefile compose.yaml compose.dev.yaml docs/operations.md
   git commit -m "chore: 发布 v1.4.1"
   git push origin main
   ```

5. 等待 `main` 上该提交的 CI（`ci.yml` 的 `test`、`e2e`、`docker-build-amd64`、`docker-build-arm64`）全部成功。

6. 在该版本提交上创建 annotated tag 并推送：

   ```bash
   git tag -a v1.4.1 -m "rust-img-server v1.4.1"
   git push origin v1.4.1
   ```

7. 等待并确认 `release` workflow 三个 job 成功：

   - `verify`：校验远端存在的稳定版 annotated tag、tag 提交属于默认分支、`scripts/check_release_version.py` 版本声明一致、该提交默认分支 CI 必需 job 成功（未完成时最多等待 30 分钟，失败/超时停止）
   - `release`：幂等确保非 draft、非 prerelease 的 GitHub Release 存在；标题 `rust-img-server vX.Y.Z`，正文由 `scripts/generate_release_notes.py` 按组织模板生成（含上一 tag 到当前 tag 全部 commit、7 位短 SHA、compare 链接和镜像地址）；已有 Release 不覆盖 notes/元数据
   - `publish`：调用组织 reusable workflow 发布 `vX.Y.Z` + `latest` 多架构镜像并校验 package 可见性为 Public

8. 验证镜像（未登录 GHCR）：

   ```bash
   docker buildx imagetools inspect ghcr.io/fei-ai-hub/rust-img-server:v1.4.1
   DOCKER_CONFIG=$(mktemp -d) docker pull ghcr.io/fei-ai-hub/rust-img-server:v1.4.1
   ```

9. 部署时固定版本或 digest：

   ```text
   ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z
   ghcr.io/fei-ai-hub/rust-img-server@sha256:...
   ```

## 失败处理

- **tag 已经推送但 workflow 失败**：不要移动或删除已有 tag；修复问题或重跑 CI 后，对同一 tag 手动重跑 `release` workflow：

  ```bash
  gh workflow run release.yml --ref vX.Y.Z
  ```

- **只想先看变更不推送**：完成本地检查即可，不要提前创建 tag。
- **GHCR 推送 403 / package 可见性失败**：检查 workflow 的 `permissions: packages: write`、组织 Actions/Package 策略以及 package 是否已设为 Public。
- **GHCR 匿名拉取需要登录**：优先检查 package 可见性是否 Public，而不是在部署机保存 token。
- **发布校验失败**：不得绕过校验手动创建 Release 或发布镜像；修复 CI 后在同一 tag 上重跑 `release` workflow。
- 旧方案遗留的 `sha-*` tag 和旧个人命名空间镜像不会被自动删除，需要时手动清理。

## 相关 workflow 与脚本

- `.github/workflows/ci.yml`：默认分支 push/PR 的格式、clippy、测试、冒烟和镜像构建检查
- `.github/workflows/release.yml`：tag 驱动的校验、GitHub Release 和 GHCR 正式发布
- `.github/workflows/ghcr-cleanup.yml`：每周清理 30 天前的 untagged GHCR 版本（`account: fei-ai-hub`；手动触发默认 dry-run）
- `scripts/check_release_version.py`：版本声明一致性校验
- `scripts/verify_release_ci.py`：默认分支 CI 门禁校验
- `scripts/generate_release_notes.py`：Release notes 基础稿生成
