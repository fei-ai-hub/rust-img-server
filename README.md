# rust-img-server

[![CI](https://github.com/fei-ai-hub/rust-img-server/actions/workflows/ci.yml/badge.svg)](https://github.com/fei-ai-hub/rust-img-server/actions/workflows/ci.yml)

当前版本：`v1.2.0`。

一个单文件 Rust/axum 图片上传与读取服务：`POST /upload` 校验 token 后接收 base64 图片并落盘，`GET /uploads/*path` 公开流式返回图片。

- 接口参考：[docs/api.md](docs/api.md)
- 设计说明：[docs/design.md](docs/design.md)
- 部署运维：[docs/operations.md](docs/operations.md)
- 发布流程：[RELEASING.md](RELEASING.md)

## 配置

| 变量 | 说明 | 默认值 |
| --- | --- | --- |
| `UPLOAD_TOKEN` | 上传接口鉴权 token，必填；仅允许可打印 ASCII，缺失/空白时启动失败 | 无 |
| `UPLOAD_TOKEN_FILE` | 从文件读取上传 token；设置后优先于 `UPLOAD_TOKEN` | 无 |
| `RUST_IMG_SERVER_BIND_ADDR` | Compose 宿主机监听地址 | `127.0.0.1` |
| `RUST_IMG_SERVER_PORT` | Compose 宿主机端口 | `3000` |
| `RUST_IMG_SERVER_DATA_DIR` | 宿主机上传数据目录（bind mount 到容器 `/opt/work/uploads`） | `./uploads` |
| `RUST_IMG_SERVER_MEM_LIMIT` | Compose 内存限制 | `1g` |
| `RUST_IMG_SERVER_CPUS` | Compose CPU 限制 | `2.0` |

`POST /upload` 使用 `Authorization: Bearer <token>`；`GET /uploads/*path`、`/healthz`、`/readyz` 无需鉴权。token 比较使用常量时间算法，日志和响应中不会输出 token。

> 上传接口只限制请求大小和并发；per-IP 速率限制、磁盘配额和请求总超时建议放在 TLS 反向代理层配置。公网部署不要把 3000 端口直接暴露到公网。

## 上传限制

- 请求 JSON body ≤ **10 MiB**（含 base64 编码开销）
- 解码后的图片 ≤ **7 MiB**
- 同时处理的上传请求 ≤ **8** 个；超过时最多排队 2 秒，仍无空闲返回 `429 Too Many Requests`（带 `Retry-After: 1`）
- 上传 body 读取超过 **30 秒**返回 `408 Request Timeout`
- 超限返回 `413 Payload Too Large`，不会落盘
- 支持类型：png / webp / jpg / jpeg / gif

## 快速开始（Docker Compose + GHCR）

生产部署只拉取已发布镜像，不在部署节点构建源码。默认仅监听 `127.0.0.1:3000`；公网访问必须前置 Caddy、Nginx 等 TLS 反向代理。

镜像在 `compose.yaml` 中固定为 `ghcr.io/fei-ai-hub/rust-img-server:v1.2.0`，不要使用 `latest` 或省略 tag。

```bash
cp .env.example .env
chmod 600 .env
# 编辑 .env：
#   UPLOAD_TOKEN=<openssl rand -hex 32 生成的 token>
#   RUST_IMG_SERVER_DATA_DIR=/srv/rust-img-server/uploads

# 数据目录属主匹配容器内 UID/GID 1000:1000
sudo mkdir -p /srv/rust-img-server/uploads
sudo chown 1000:1000 /srv/rust-img-server/uploads
sudo chmod 755 /srv/rust-img-server/uploads

docker compose pull
docker compose up -d
docker compose ps
curl http://127.0.0.1:3000/readyz
```

升级时只修改 `compose.yaml` 中的固定 tag，然后执行 `docker compose pull && docker compose up -d`；详细升级、回滚、备份步骤见 [docs/operations.md](docs/operations.md)。

## 本地开发与测试

工具链版本固定在 `rust-toolchain.toml`（`1.99.0`），`Cargo.lock` 已提交。

```bash
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
cargo build --release

# 或使用 Makefile
make check
```

本地运行（需在仓库根目录，`uploads/` 相对当前目录生成）：

```bash
UPLOAD_TOKEN=secret cargo run --bin img-server
```

本地构建镜像使用 `compose.dev.yaml` 覆盖文件（生产 `compose.yaml` 不含 `build:`）：

```bash
make docker-build
# 或
docker compose -f compose.yaml -f compose.dev.yaml up -d --build
```

## 镜像与发布

- 镜像库：`ghcr.io/fei-ai-hub/rust-img-server`（GHCR，Public，多架构 `linux/amd64` + `linux/arm64`）
- 日常开发：push `main` 且涉及源码/构建文件时，通过组织 reusable workflow 发布 `ghcr.io/fei-ai-hub/rust-img-server:main` 开发镜像；生产部署不要使用 `main`。
- 稳定版发布：采用 tag 驱动流程。维护者在收到明确发布指令后提交版本号变更并推送 `main`，等待 CI 通过后创建 annotated tag `vX.Y.Z` 并推送；`.github/workflows/release.yml` 校验 tag、版本声明和默认分支 CI 后创建 GitHub Release，并通过组织 reusable workflow 发布 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z` + `latest`。
- 发布后可在未登录 GHCR 的环境验证匿名拉取：

```bash
DOCKER_CONFIG=$(mktemp -d) docker pull ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z
```

详细步骤和检查项见 [RELEASING.md](RELEASING.md)。
