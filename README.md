# rust-img-server

[![CI](https://github.com/feilewu/rust-img-server/actions/workflows/ci.yml/badge.svg)](https://github.com/feilewu/rust-img-server/actions/workflows/ci.yml)

push 到任意分支会自动跑格式检查、clippy、单元测试和二进制冒烟（amd64 + arm64）。
`main` 上的相关改动会自动发布 `main` 镜像到 GHCR；稳定版 tag 会同时发布到 Docker Hub 和 GHCR。
发布步骤见 [RELEASING.md](RELEASING.md)。


## 环境变量

- `UPLOAD_TOKEN`：上传接口鉴权 token。服务启动时必须提供，否则启动失败。
  客户端调用 `POST /upload` 时需携带请求头 `Authorization: Bearer <token>`；
  token 缺失或不正确时返回 `401 Unauthorized`。token 必须是可打印 ASCII，否则启动失败。
- 读取接口 `GET /uploads/*path` 无需鉴权，可直接访问；响应按扩展名返回
  `Content-Type`（png/webp/jpg/jpeg/gif），并带 `X-Content-Type-Options: nosniff`。


## 上传限制

- 请求 JSON body ≤ **10 MiB**（含 base64 编码开销）
- 解码后的图片 ≤ **7 MiB**
- 同时处理的上传请求 ≤ **8** 个；超过时最多排队 2 秒，仍无空闲返回 `429 Too Many Requests`（带 `Retry-After: 1`）
- 上传 body 读取超过 **30 秒**返回 `408 Request Timeout`
- 超限返回 `413 Payload Too Large`，不会落盘

## 生产部署

- `UPLOAD_TOKEN` 通过 `Authorization` 头传输，公网部署应放在 TLS 反向代理后，不要把 3000 端口直接暴露到公网。
- 服务只限制上传大小/并发；per-IP 速率限制、磁盘配额和请求总超时建议在反向代理层配置。


## docker 部署

镜像为多架构 manifest（`linux/amd64` + `linux/arm64`），`docker pull` 会按宿主机架构自动选择；
`v1.1.0` 及更早的镜像只有 amd64。

镜像内以 uid `1000` 运行（见 `DockerFile` 的 `user 1000`）。挂载的 `uploads` 目录需要 uid 1000 可写：

```bash
mkdir -p uploads
sudo chown -R 1000:1000 uploads

docker run -d --name img-server \
    -e UPLOAD_TOKEN=your-secret-token \
    -v ${PWD}/uploads:/opt/work/uploads \
    -p 3000:3000 \
    pfxuresources/img-server:v1.1.2
```

- 不要用 `-u` 覆盖容器用户，否则与 `DockerFile` 的 uid `1000` 不一致，挂载目录会写不进去。
- 镜像由 CI（`.github/workflows/build-and-push-image-ubuntu.yml`）构建，并同时推送到：
  - Docker Hub：`pfxuresources/img-server`
  - GHCR：`ghcr.io/feilewu/rust-img-server`
- 发布通道：
  - push `main`（源码/构建文件变化）→ 只推 GHCR 的 `main`
  - push `v*` tag → 同时推 Docker Hub 和 GHCR 的 `vX.Y.Z`
  - 两个通道都只产出多架构 manifest；Docker Hub 只保留稳定版 tag，不会积累 main 构建。
- 生产部署请固定 `vX.Y.Z` 或镜像 digest（`repo@sha256:...`），不要用会移动的 `main`；每次发布会在 Actions summary 里输出 GHCR/Docker Hub 的 digest。
- GHCR 首次推送的 package 默认是 private；如需匿名拉取，在 GitHub Packages 设置里把该 package 改为 public。
- GHCR 旧版本由 `.github/workflows/ghcr-cleanup.yml` 每周清理一次（默认删除 30 天前的 untagged 版本，保留 `main` 和 `v*`）；也可在 Actions 页面手动触发并选择 dry-run。
- Actions 页面仍可手动触发发布 workflow（无输入，仅 main / v* tag），仅用于按当前 ref 重新发布，不产生版本号。
- 稳定版发布用 `cargo-release` 一条命令完成，详见 [RELEASING.md](RELEASING.md)。

### 本地构建镜像

`DockerFile` 只 `COPY` 预编译二进制，所以先在当前机器编译（在 ARM 机器上执行会直接得到 arm64 二进制）：

```bash
cargo build --release
docker build -f DockerFile -t pfxuresources/img-server:dev .
docker run -d --name img-server-dev \
    -e UPLOAD_TOKEN=your-secret-token \
    -v ${PWD}/uploads:/opt/work/uploads \
    -p 3000:3000 \
    pfxuresources/img-server:dev
```
