# rust-img-server 设计

## 概览

`rust-img-server` 是一个单进程、单文件的 Rust/axum 0.3 图片服务：

- `POST /upload`：校验 `UPLOAD_TOKEN` 后接收 base64 data URL，解码并写入 `uploads/YYYY/MM/DD/<uuid>.<ext>`，返回 `{"uri":"/uploads/..."}`。
- `GET /uploads/*path`：公开读取并流式返回图片。
- `GET /healthz`、`GET /readyz`：供 Compose healthcheck 和负载均衡探活。

全部业务代码和单元测试位于 `src/main.rs`。

## 架构

```text
HTTP 请求
  │
  ├── /healthz, /readyz        → 无鉴权，返回 JSON 状态
  ├── /upload                  → UploadAuth + UploadPermit + UploadBody → 解码落盘
  └── /uploads/*path           → 路径校验 → tokio::fs 读取 → 流式响应
```

依赖刻意保持旧版本兼容：`axum 0.3`、`hyper 0.14`、`base64 0.13`、`uuid 0.8`、`tokio 1`。新增代码需遵循 axum 0.3 的 `FromRequest`/`RequestParts`/`AddExtensionLayer` API，不要照搬后续版本的 `State` 写法。

## 鉴权

- 启动时从 `UPLOAD_TOKEN_FILE`（非空优先）或 `UPLOAD_TOKEN` 读取 token；trim 后缺失、空白或包含非可打印 ASCII 字符时 stderr 报错并以退出码 1 终止。
- token 包装为 `TokenConfig`，通过 `AddExtensionLayer` 注入请求扩展。
- `UploadAuth` 实现 `FromRequest`，仅接受 `Authorization: Bearer <token>`，使用手写常量时间比较；失败统一返回 `401` 并带 `WWW-Authenticate: Bearer`。
- `GET /uploads/*path`、`/healthz`、`/readyz` 不挂鉴权。

## 上传流程与资源限制

1. `UploadPermit` 在读取 body 前获取并发许可（`MAX_CONCURRENT_UPLOADS = 8`）；最多排队 `UPLOAD_QUEUE_TIMEOUT = 2s`，超时返回 `429` + `Retry-After: 1`，许可随 future drop 自动释放。
2. `UploadBody` 先检查 `Content-Length`，再以流式计数兜底，限制请求体 `MAX_UPLOAD_BODY_BYTES = 10 MiB`，超限返回 `413`；`read_limited` 附带 `MAX_UPLOAD_READ_TIME = 30s` 超时，超时返回 `408`。
3. handler 解析 JSON `{"base64_img":"data:image/<type>;base64,..."}`，仅支持 png/webp/jpg/jpeg/gif；格式非法、类型不支持或 base64 非法返回 `400`。
4. 解码后检查 `MAX_IMAGE_BYTES = 7 MiB`，超限返回 `413`。
5. 按服务器本地时区生成 `YYYY/MM/DD` 日期目录（统一使用 `/`），创建目录并写入随机 UUID 文件名；创建目录/写文件失败返回 `500` 并写 stderr。
6. 返回 `{"uri":"/uploads/YYYY/MM/DD/<uuid>.<ext>"}`。

请求路径上禁止 `unwrap`/`expect`，避免恶意输入导致进程 panic。

## 图片读取

- 为避免路径穿越，拒绝任何包含 `..` 的路径，并按 `Path::components()` 额外拒绝 `ParentDir`/`RootDir`/`Prefix`。
- 仅返回 `uploads/` 下的普通文件；不存在或非文件返回 `404` plain text。
- 使用 `Body::channel` 按 `64 KiB` 分块流式读取，响应带 `Content-Length`、按扩展名映射的 `Content-Type`、`X-Content-Type-Options: nosniff` 和长缓存头 `Cache-Control: public, max-age=31536000, immutable`。
- 当前不处理 symlink；如需更强隔离可在后续引入 canonicalize 前缀校验。

## 健康检查与可观测性

- `/healthz` 返回 `{"status":"ok"}`，`/readyz` 返回 `{"status":"ready"}`，Compose healthcheck 使用 `/readyz`。
- 日志使用 `env_logger`/stderr；上传失败错误只记录路径与错误原因，不记录 token。
- 尚未实现 Prometheus `/metrics`、结构化 JSON 日志、请求 ID；这些作为后续可观测性改进项。

## 容器与部署设计

- `Dockerfile` 为多阶段构建：`rust:1.99.0-bookworm` 编译，`debian:bookworm-slim` 运行；运行镜像仅包含二进制、证书、时区、wget 和 `/opt/work/uploads`。
- 容器以 uid/gid `1000:1000` 运行，默认工作目录 `/opt/work`。
- 生产 `compose.yaml` 固定镜像 `ghcr.io/fei-ai-hub/rust-img-server:vX.Y.Z`，只从 GHCR 拉取，不含 `build:` 段；上传目录 bind mount 到宿主机目录（禁止命名卷）。
- 容器加固：只读根文件系统、`/tmp` tmpfs、`cap_drop: ALL`、`no-new-privileges`、PID/内存/CPU 限制、JSON 日志轮转。
- `compose.dev.yaml` 仅用于本地源码构建，不用于生产。

## 已知取舍

- 单实例本地文件存储，无分布式共享存储；上传目录备份直接针对宿主机 bind mount 目录操作。
- 未实现 per-IP 速率限制、磁盘配额、token 轮换；生产通过 TLS 反向代理补充限流和配额。
- 并发上传许可在完整处理（含解码与落盘）期间持有，防止大请求同时进入内存；峰值内存受 body 上限 × 并发数约束。
