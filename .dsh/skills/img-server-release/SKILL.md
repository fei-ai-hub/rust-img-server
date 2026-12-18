---
name: img-server-release
description: Release rust-img-server — tag-driven GHCR releases via org reusable workflow, main dev image, version consistency checks, GHCR cleanup, and local image build/run checks.
---

# rust-img-server 发布

## 发布机制

- 组织规约：默认分支 push/PR 只跑 CI；稳定版采用 tag 驱动发布；**未收到用户/维护者明确发布指令前，不得创建/推送 tag、不得创建 GitHub Release、不得自动执行版本号升级提交**。
- 工作流：
  - `.github/workflows/ci.yml`：push `main` / PR 运行 `test`（fmt、clippy、单元测试、release 构建、冒烟）与 `docker-build`（构建并冒烟镜像）；
  - `.github/workflows/main-image.yml`：push `main` 且涉及 `src/`、`Cargo.toml`、`Cargo.lock`、`Dockerfile`、`.dockerignore`、`rust-toolchain.toml` 或 workflow 本身 → 调用组织 reusable workflow 发布 GHCR `main` 开发镜像（不推送到其他镜像库，不创建 `sha-*`）；
  - `.github/workflows/release.yml`：push 稳定版 annotated tag `vX.Y.Z`（或 `workflow_dispatch --ref vX.Y.Z` 重跑）→ `verify` 校验 tag/版本声明/默认分支 CI → `release` 幂等创建 GitHub Release → `publish` 调用组织 reusable workflow 发布 `vX.Y.Z` + `latest`；
  - `.github/workflows/ghcr-cleanup.yml`：每周清理 30 天前 untagged GHCR 版本（`account: fei-ai-hub`，手动触发默认 dry-run）。
- 镜像库：`ghcr.io/fei-ai-hub/rust-img-server`（GHCR Public，多架构 `linux/amd64` + `linux/arm64`），生产只使用固定版本 tag 或 digest。
- 统一发布入口：`fei-ai-hub/.github/.github/workflows/ghcr-publish.yml@main`，不要在项目内重复实现 GHCR 登录、多架构构建和 package 可见性校验。
- 版本声明需要同步：`Cargo.toml`、`Cargo.lock`、`README.md`、`AGENTS.md`、`Dockerfile`、`Makefile`、`compose.yaml`、`compose.dev.yaml`、`docs/operations.md`；由 `scripts/check_release_version.py` 校验，`release` workflow 也会复核。
- `scripts/verify_release_ci.py` 校验 tag 指向提交在默认分支上的 `ci.yml` push run 中 `test`、`docker-build` 均成功（有界等待 30 分钟）。

## 日常开发

```bash
git push origin main
```

- 只自动发布 GHCR 的 `main` 开发镜像；不创建 `sha-*`，不推送到其他镜像库。
- 生产部署固定 `vX.Y.Z` 或 GHCR digest，不要用会移动的 `main` 或 `latest`。
- 只有改源码/构建文件才会触发 main 镜像发布；改 README/docs 不会。

## 稳定版发布（收到明确发布指令后）

1. 检查当前版本并确定语义化版本：bug/安全修复 → PATCH；新功能 → MINOR；不兼容变更 → 1.0+ MAJOR / 0.x MINOR；纯文档/测试/CI/无行为变化重构不发版。
2. 更新所有版本声明并同步 `Cargo.lock`，运行检查：

   ```bash
   cargo test --bin img-server
   python3 scripts/check_release_version.py --version vX.Y.Z
   ```

3. 提交版本号变更并推送 `main`：

   ```bash
   git add Cargo.toml Cargo.lock README.md AGENTS.md Dockerfile Makefile compose.yaml compose.dev.yaml docs/operations.md
   git commit -m "chore: 发布 vX.Y.Z"
   git push origin main
   ```

4. 等待 `main` 上该提交的 CI（`test`、`docker-build`）成功。
5. 创建并推送 annotated tag：

   ```bash
   git tag -a vX.Y.Z -m "rust-img-server vX.Y.Z"
   git push origin vX.Y.Z
   ```

6. 确认 `release` workflow 的 `verify`、`release`、`publish` 三个 job 成功；Release 标题/正文由脚本按组织模板生成。
7. 验证镜像（只使用 GHCR，匿名拉取）：

   ```bash
   docker buildx imagetools inspect ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z
   DOCKER_CONFIG=$(mktemp -d) docker pull ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z
   ```

完整人读版步骤见仓库根目录 `RELEASING.md`。

## 本地构建镜像

`Dockerfile` 为多阶段构建（`rust:1.99.0-bookworm` 编译，`debian:bookworm-slim` 运行），可以从源码构建用于本地验证，生产部署禁止在节点构建：

```bash
docker compose -f compose.yaml -f compose.dev.yaml up -d --build
# 或
docker build -f Dockerfile -t rust-img-server:dev .
docker run -d --name img-server \
  -e UPLOAD_TOKEN=secret \
  -v "$PWD/uploads:/opt/work/uploads" \
  -p 3000:3000 \
  rust-img-server:dev
```

## 已知坑

- 部署以 `Dockerfile` / `compose.yaml` 为准：容器内 `user 1000:1000`，挂载目录需 `chown -R 1000:1000 uploads`；生产 compose 不含 `build:`。
- 版本号提交必须在 CI 通过后才打 annotated tag；不要用 cargo-release 自动 commit/tag/push（`Cargo.toml` 已无 `[package.metadata.release]`）。
- tag 已经推送但 workflow 失败时，不要移动/强推已有 tag；修复或重跑 CI 后对同一 tag 手动 `gh workflow run release.yml --ref vX.Y.Z`。
- 只有稳定版 `vX.Y.Z` annotated tag 才会被 release workflow 接受；预发布 `vX.Y.Z-rc.N` 需额外处理，生产不部署预发布。
- GHCR package 应为 Public；如果匿名 `docker pull` 要求认证，优先检查 package 可见性，而不是在部署机保存 token。
- 如果 GHCR 推送返回 403 或可见性校验失败，检查 workflow 的 `permissions: packages: write`、组织 Actions/Package 策略以及 package 是否 Public。
- `.github/workflows/ghcr-cleanup.yml` 每周清理 30 天前的 untagged GHCR 版本；手动触发默认 dry-run，确认后再取消勾选。`GITHUB_TOKEN` 权限不足时配置 `GHCR_CLEANUP_TOKEN`。
- 旧方案留下的旧个人命名空间镜像和 `sha-*` tag 不会自动删除，需要时手动清理。
- 旧 tag 命名（`centos7_v0.1.0`、`ubuntu_v1.0.0`）来自已删除的旧 workflow，不要再用。
- `rust-toolchain.toml` 改动会直接影响 CI 和 Dockerfile 构建环境，非必要不动；Dockerfile 的 `rust:1.99.0-bookworm` 需与工具链版本保持一致。
