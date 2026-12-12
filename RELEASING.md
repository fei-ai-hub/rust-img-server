# 发布说明

本项目有两条镜像发布通道，日常开发和稳定版发布分开。

## 镜像 tag

| 触发 | 推送的 tag | 用途 |
|---|---|---|
| push 到 `main`（源码/构建文件变化） | `main`、`sha-<短SHA>` | 日常测试、预览、按 SHA 固定部署 |
| push `v*` tag | `vX.Y.Z` | 稳定版 |
| Actions 手动触发（无输入，仅 main / v* tag） | 按当前 ref 重新发布 | 失败重跑 |

两个镜像库都会推送：

- Docker Hub：`pfxuresources/img-server`
- GHCR：`ghcr.io/feilewu/rust-img-server`

每次都是 `linux/amd64` + `linux/arm64` 双架构 manifest。

> 生产部署请固定 `sha-<短SHA>` 或 `vX.Y.Z`，不要用会移动的 `main`。

## 日常开发

直接 push 到 `main` 即可：

```bash
git push origin main
```

只要改动涉及 `src/`、`Cargo.toml`、`Cargo.lock`、`DockerFile`、`.dockerignore`、`rust-toolchain.toml` 或发布 workflow，发布 workflow 就会：

1. 跑 `cargo fmt --check`、clippy、单元测试
2. 构建 amd64 / arm64 镜像
3. 推送 `main` 和 `sha-<短SHA>` 到 Docker Hub + GHCR

不需要改 `Cargo.toml` 版本号，也不需要打 tag。

## 稳定版发布

稳定版用 `cargo-release` 完成版本号、Cargo.lock、README 镜像 tag、commit 和 tag 的同步，避免手工改多处。

### 一次性准备

安装 `cargo-release`：

```bash
cargo install cargo-release
# 或者
cargo binstall cargo-release
```

配置已经写在 `Cargo.toml` 的 `[package.metadata.release]` 中，包括：

- 只允许从 `main` 发布
- 不发布到 crates.io
- 自动提交、打 `vX.Y.Z` tag、push
- 自动更新 `README.md` 里的 Docker Hub 镜像 tag

### 发布步骤

1. 切到 `main` 并同步：

   ```bash
   git switch main
   git pull --ff-only
   ```

2. 本地预检查：

   ```bash
   cargo fmt --check
   cargo clippy --bin img-server -- -D warnings
   cargo test --bin img-server
   ```

3. 先 dry-run，确认要发布的版本和文件变更：

   ```bash
   cargo release patch
   ```

   - 修 bug：`cargo release patch`
   - 新功能：`cargo release minor`
   - 破坏性变更：`cargo release major`
   - 指定版本：`cargo release 1.2.3`

   不加 `--execute` 时只预览，不会改文件、提交或推送。

4. 正式执行：

   ```bash
   cargo release patch --execute
   ```

   它会自动完成：

   - `Cargo.toml` / `Cargo.lock` 版本号 bump
   - 更新 `README.md` 中的镜像 tag
   - 提交：`chore: 发布 vX.Y.Z`
   - 打 tag：`vX.Y.Z`
   - push `main` 和 tag 到 `origin`

5. 等待 GitHub Actions：

   - workflow：`Build and publish image`
   - 预期 job：`Test before publish`、`build-push-amd64`、`build-push-arm64`、`manifest`
   - 成功后，tag 会发布到 Docker Hub 和 GHCR

6. 验证镜像：

   ```bash
   docker buildx imagetools inspect pfxuresources/img-server:vX.Y.Z
   docker buildx imagetools inspect ghcr.io/feilewu/rust-img-server:vX.Y.Z

   docker pull pfxuresources/img-server:vX.Y.Z
   docker pull ghcr.io/feilewu/rust-img-server:vX.Y.Z
   ```

7. 部署时固定版本或 SHA：

   ```text
   pfxuresources/img-server:vX.Y.Z
   ghcr.io/feilewu/rust-img-server:vX.Y.Z
   pfxuresources/img-server:sha-abc1234
   ```

## 版本号约定

- `Cargo.toml` 的 version 表示**最近一次稳定版**。
- `main` 日常构建不 bump 版本号；`main` / `sha-*` 镜像里的二进制版本可能仍是上一个稳定版，这是正常的。
- 稳定版由 `cargo-release` bump，保证 `Cargo.toml`、`Cargo.lock`、tag、README 示例一致。
- `Cargo.lock` 不要手改；`cargo-release` 和 `cargo test` 会更新。
- `cargo-release` 会 push `main` 和 tag；release commit 也会触发一次 `main` 构建（`main` + `sha-*`），这是预期行为。

## 失败处理

- **tag 已经推送但 workflow 失败**：不要移动或强推已有 tag。修复问题后发布下一个 patch 版本（例如 `v1.1.2`）。
- **只想先看变更不推送**：可以用 `cargo release patch --execute --no-push`，然后手动检查并 push；正常流程不需要。
- **GHCR 推送 403**：检查仓库/组织的 Actions 权限是否允许 `packages: write`。
- **GHCR 拉取需要登录**：package 默认 private 时，在 GitHub Packages 设置里改成 public，或使用 `docker login ghcr.io`。

## 相关 workflow

- `.github/workflows/ci.yml`：分支 push/PR 的格式、clippy、测试、二进制冒烟
- `.github/workflows/build-and-push-image-ubuntu.yml`：main/tag 镜像发布
