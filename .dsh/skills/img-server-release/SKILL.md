---
name: img-server-release
description: Release rust-img-server — main auto-publish to GHCR, stable releases to Docker Hub/GHCR via cargo-release, GHCR cleanup, and local image build/run checks.
---

# rust-img-server 发布

## 发布机制

- 触发（`.github/workflows/build-and-push-image-ubuntu.yml`）：
  - push 到 `main`，且改动涉及 `src/`、`Cargo.toml`、`Cargo.lock`、`DockerFile`、`.dockerignore`、`rust-toolchain.toml` 或 workflow 本身 → **只发布 GHCR 的 `main`**，不推 Docker Hub，不创建 `sha-*`；
  - push `v*` tag → 同时发布 Docker Hub + GHCR 的 **`vX.Y.Z`**；
  - `workflow_dispatch`（无输入）→ 按当前 ref 重跑，不产生版本号。
- 每次发布前先跑 `test` job：fmt、clippy、单元测试；通过后才构建。
- 两个原生构建 + 一个合并：
  1. `build-push-amd64`：ubuntu-22.04 上 `cargo build --release`，推送 `<tag>-amd64`；
  2. `build-push-arm64`：ubuntu-22.04-arm 上原生构建，推送 `<tag>-arm64`；
  3. `manifest`：用 `docker buildx imagetools create` 合成多架构 `<tag>`。
- 镜像库：
  - GHCR：`ghcr.io/feilewu/rust-img-server`，main + 稳定版都推
  - Docker Hub：`pfxuresources/img-server`，只推稳定版 `v*`
- 依赖 secrets：Docker Hub 的 `DOCKERHUB_USERNAME`、`DOCKERHUB_TOKEN`（只有 tag 发布用）；GHCR 使用自动注入的 `GITHUB_TOKEN`，workflow 已声明 `permissions: packages: write`。
- 镜像 tag 取自 git ref，**不读** `Cargo.toml` 的 version。
- 日常 main 发布不需要 bump 版本号；稳定版由 `cargo-release` 负责版本、Cargo.lock、README、commit、tag 的同步。

## 日常开发

```bash
git push origin main
```

- 只自动发布 GHCR 的 `main`；不创建 `sha-*`，也不推 Docker Hub。
- 生产部署固定 `vX.Y.Z` 或 GHCR digest（Actions summary 里有 `repo@sha256:...`），不要用会移动的 `main`。
- 只有改源码/构建文件才会触发；改 README/docs 不会。

## 稳定版发布

配置在 `Cargo.toml` 的 `[package.metadata.release]`，包括：

- 只允许从 `main` 发布
- `publish = false`（不发 crates.io）
- 自动 commit、打 `vX.Y.Z` tag、push
- 自动更新 README 的 Docker Hub 镜像 tag

步骤：

1. 安装工具（一次性）：

   ```bash
   cargo install cargo-release
   # 或 cargo binstall cargo-release
   ```

2. 同步 `main` 并预检查：

   ```bash
   git switch main
   git pull --ff-only
   cargo fmt --check
   cargo clippy --bin img-server -- -D warnings
   cargo test --bin img-server
   ```

3. 先 dry-run（不写文件、不提交）：

   ```bash
   cargo release patch
   ```

   - 修 bug：`patch`
   - 新功能：`minor`
   - 破坏性变更：`major`
   - 指定版本：`cargo release 1.2.3`

4. 正式执行：

   ```bash
   cargo release patch --execute
   ```

   它会自动 bump `Cargo.toml` / `Cargo.lock`、更新 README 镜像 tag、提交 `chore: 发布 vX.Y.Z`、打 `vX.Y.Z` tag，并 push `main` + tag。

5. 在 Actions 里确认 `Build and publish image` 的四个 job 成功：
   `Test before publish`、`build-push-amd64`、`build-push-arm64`、`manifest`。

6. 验证镜像（功能测试只拉 GHCR；Docker Hub 只检查 manifest/digest）：

   ```bash
   docker buildx imagetools inspect pfxuresources/img-server:vX.Y.Z
   docker buildx imagetools inspect ghcr.io/feilewu/rust-img-server:vX.Y.Z

   docker pull ghcr.io/feilewu/rust-img-server:vX.Y.Z
   ```

   > 测试约定：后续功能测试只使用 GHCR 镜像；Docker Hub 只做 manifest/digest 校验，不执行 `docker pull` 或运行测试。Docker Hub 的 mirror 可能很慢/不稳定。

完整的人读版步骤见仓库根目录 `RELEASING.md`。

## 本地构建镜像

Dockerfile **不编译**，只 `COPY target/release/img-server`，所以必须先出二进制：

```bash
cargo build --release
docker build -f DockerFile -t pfxuresources/img-server:dev .
docker run -d --name img-server \
  -e UPLOAD_TOKEN=secret \
  -v "$PWD/uploads:/opt/work/uploads" \
  -p 3000:3000 \
  pfxuresources/img-server:dev
```

## 已知坑

- 部署以 `DockerFile` 为准：容器内 `user 1000`，README 示例不用 `-u` 覆盖；挂载前需 `chown -R 1000:1000 uploads`。
- `cargo-release` 会 push `main` 和 tag；release commit 也会触发一次 GHCR `main` 构建，这是预期的。
- 只有 `v*` tag 会触发 Docker Hub 发布；不要用任意 tag。
- tag 已经推送但 workflow 失败时，不要移动/强推已有 tag；修复后发下一个 patch 版本。
- GHCR package 首次推送默认是 private；需要匿名拉取时，在 GitHub Packages 设置里把 package 改为 public。
- 如果 GHCR 推送返回 403，先检查 workflow 的 `permissions: packages: write` 是否被仓库/组织的 Actions 权限策略覆盖。
- `.github/workflows/ghcr-cleanup.yml` 每周清理 30 天前的 untagged GHCR 版本；手动触发默认 dry-run，确认后再取消勾选。`GITHUB_TOKEN` 权限不足时配置 `GHCR_CLEANUP_TOKEN`。
- 旧方案留下的 GHCR/Docker Hub `sha-*` tag 和 Docker Hub `main` tag 不会自动删除，需要一次性手动清理或单独用 API 清理。
- `v1.1.0` 及更早镜像是单架构 amd64；ARM 上拉旧 tag 需 `--platform linux/amd64` 或按 README 本地构建。
- arm64 job 依赖公共仓库的 `ubuntu-22.04-arm` runner（免费）；私有仓库/组织需要 larger runner。
- 旧 tag 命名（`centos7_v0.1.0`、`ubuntu_v1.0.0`）来自已 `.disabled` 的 workflow，不要再用。
- `rust-toolchain.toml` 改动会直接影响 CI 构建环境，非必要不动。
