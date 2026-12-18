# rust-img-server 设计

## 概览

`rust-img-server` 是一个单进程、单文件的 Rust/axum 0.3 图片服务：

- `POST /upload`：校验 `UPLOAD_TOKEN` 后接收 base64 data URL，解码并写入 `uploads/YYYY/MM/DD/<uuid>.<ext>`，返回 `{"uri":"/uploads/..."}`。
- `GET /uploads/*path`：公开读取并流式返回图片。
- `GET /healthz`、`GET /readyz`：供 Compose healthcheck 和负载均衡探活。
- `GET /`、`GET /assets/app.css`、`GET /assets/app.js`：内嵌的图片管理 Web 界面静态资源。
- `GET /api/images`、`DELETE /api/images/*path`：受 `UploadAuth` 保护的图片列表与删除管理接口。

全部业务代码和单元测试位于 `src/main.rs`。

## 架构

```text
HTTP 请求
  │
  ├── /, /assets/*             → 无鉴权，返回内嵌 HTML/CSS/JS 管理界面
  ├── /healthz, /readyz        → 无鉴权，返回 JSON 状态
  ├── /api/images              → UploadAuth → 扫描 uploads/ 返回图片列表
  ├── /api/images/*path        → UploadAuth → 普通图片文件校验 → 删除并清理空目录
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

## Web 管理界面与管理 API

- 静态页面位于 `web/index.html`、`web/app.css`、`web/app.js`，通过 `include_str!` 编进二进制。静态响应统一带 `nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-cache` 和严格 CSP（只允许同源脚本/样式，图片允许同源及 data/blob）。
- 页面首次打开输入 `UPLOAD_TOKEN`；令牌保存在 `sessionStorage`，所有管理/上传请求通过 `Authorization: Bearer` 头发送，收到 `401` 时清除令牌并回到登录界面。前端只用 `textContent`/DOM API 渲染路径，不把服务端字符串拼进 `innerHTML`，也不使用外部 CDN、字体或内联脚本/样式。
- `list_images_in(root)` 使用异步栈迭代扫描目录，跳过符号链接、非图片扩展名和非法相对组件；返回 `path`、`uri`、`size`、`modified`（Unix 秒），按修改时间倒序、路径升序排序；根目录不存在返回空列表。列表接口一次返回全部图片，适合个人/小规模图库。
- `sanitize_upload_path` 用于校验相对路径：拒绝包含 `..`、NUL、空路径、绝对路径以及 `CurDir`/`ParentDir`/`RootDir`/`Prefix` 组件；路由层只剥离 axum 通配符自带的一个前导 `/` 后再校验。`list_images_in` 也只列出能通过该校验的路径。
- 删除操作逐级用 `symlink_metadata` 校验 `uploads/` 下所有祖先目录必须是真实目录（拒绝符号链接/目录/非图片），最终目标必须是普通图片文件；删除后循环清理空父目录但绝不删除 `uploads/` 根目录。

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
- 管理界面未实现分页、批量删除或图片编辑；列表一次返回全部图片，极大目录后续可加分页。
- 并发上传许可在完整处理（含解码与落盘）期间持有，防止大请求同时进入内存；峰值内存受 body 上限 × 并发数约束。
