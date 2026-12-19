---
name: img-server-dev
description: Build, run, test, and smoke-test rust-img-server — a modular Rust/axum 0.3 image server. Use when changing src/ modules, running cargo commands, or verifying /api/* and /uploads behaviour.
---

# rust-img-server 开发

## 工程形态

- 仓库：`fei-ai-hub/rust-img-server`，默认分支 `main`。
- 单 binary：入口 `src/main.rs` 只保留启动与路由组装；业务拆分在 `http.rs`、`auth.rs`、`api_keys.rs`、`media.rs`、`uploads.rs`、`public_images.rs`、`api.rs`，测试在各模块 `#[cfg(test)] mod tests`，共享夹具在 `test_support.rs`。Rust 2021。
- 依赖刻意偏旧：`axum 0.3`、`hyper 0.14`、`base64 0.13`、`uuid 0.8`、`tokio 1`。
- 工具链由 `rust-toolchain.toml` 固定（当前 1.99.0），CI 用 rustup 按它安装。
- 启动不要求任何静态 token/密钥环境变量；API Key 通过 Web 管理界面「API Keys」创建并持久化在 `data/api_keys.json`（只存哈希，`0600`）。
- 版本号来源为 `Cargo.toml`，当前版本 `v2.0.1`；改动版本声明时同步更新 `README.md`、`AGENTS.md`、`Dockerfile`、`Makefile`、`compose.yaml`、`compose.dev.yaml`、`docs/operations.md`，并运行 `python3 scripts/check_release_version.py --version vX.Y.Z`。

## 常用命令

```bash
cargo build
cargo test --bin img-server                    # 项目约定的测试入口
cargo clippy --bin img-server -- -D warnings   # 硬性门禁
cargo fmt --check
cargo build --release --locked
make check                                     # fmt + clippy + test
```

> 提交前这三项都应通过；不要退回「基线本来就不干净」的旧状态。

本地运行（必须在仓库根目录，`uploads/` 相对当前目录生成）：

```bash
cargo run --bin img-server
# 监听 0.0.0.0:3000；首次使用先在 Web 界面登录改密并创建 API Key
```

## 接口契约

- 管理/鉴权/动态接口统一在 `/api/*`，全部强制 `Cache-Control: private, no-store`；CDN 必须对 `/api/*` 不缓存，详见 `docs/cdn.md`。
- 新接口：`POST /api/v2/images` 接收原始二进制图片（`Content-Type: image/png|jpeg|webp|gif`，≤ 7 MiB，校验格式/宽高），返回 201 `{id,url:"/i/{id}",thumbnail_url,path,legacy_uri,content_type,size,width,height,created_at}`；`GET /api/v2/images` 分页/搜索；`DELETE /api/v2/images/{id}`；`GET /api/v2/images/{id}/thumbnail` 受鉴权缩略图。
- API Key：`GET/POST /api/v2/api-keys`、`POST /api/v2/api-keys/{id}/revoke`、`DELETE /api/v2/api-keys/{id}` 仅管理员会话 Cookie + CSRF（拒绝 `Authorization`）；创建返回一次性明文 `ris_`+64hex，支持 90/180/360 天、永不过期、自定义 1–3650 天；列表显示过期/状态/最近使用时间（60s 持久化节流）；状态存 `data/api_keys.json`（`RUST_IMG_SERVER_API_KEYS_FILE` 覆盖，`0600`，只存 SHA-256 哈希）。有效 API Key Bearer 只用于新 v2 业务接口（上传、列表、删除、缩略图、临时解析），过期/撤销/无效返回 401 + `WWW-Authenticate: Bearer`；API Key 不能访问旧接口。
- 新公开访问：`GET /i/{id}`（无扩展名，统一入口）按源图格式与 `Accept` 返回 `302`（`Cache-Control: no-store`、无 `Vary`）：png/jpeg 支持 WebP 跳 `.webp`，否则跳 `.png`/`.jpg`；已有 WebP 跳 `.webp`；GIF 跳 `.gif`。`GET /i/{id}.{ext}` 仅支持 `webp`/`png`/`jpg`/`jpeg`/`gif`：`.webp` 懒生成缓存 WebP（失败回退原图与原 MIME；GIF 返回 406），其他后缀严格匹配源格式否则 404；`200` 响应公开缓存 1 天（`public, max-age=86400, immutable`）且无 `Vary`。旧 `GET /uploads/*path` 同 1 天缓存头。
- 旧接口迁移期保留且只接受管理员会话 Cookie（CSRF；带 `Authorization`/API Key 返回 401）：`POST /api/upload` 与 `/upload` base64 JSON 上传返回 `{"uri":"/uploads/..."}`；`GET /api/images` 额外返回 `id`/`url` 映射；`GET /uploads/*path` 公开且降级为只返回原图字节、无 `Vary`；旧 `/api/thumbnail` 只接受会话 Cookie、`/thumbnail` 307 兼容；旧 `/thumbnails/*path` 已移除。
- `GET /healthz`、`GET /readyz` 公开，返回 `{"status":"ok"}` / `{"status":"ready"}` 并带 `Cache-Control: no-store`，Compose healthcheck 使用 `/readyz`。
- 失败语义：未带/错/过期/撤销 API Key → `401`（带 `WWW-Authenticate: Bearer`）；旧接口带 `Authorization`/API Key → `401`；JSON 非法或类型不支持 → `400`；请求体超 10 MiB 或图片超 7 MiB → `413`；上传 body 读取超 30 秒 → `408`；上传并发已满且排队 2 秒 → `429`（带 `Retry-After: 1`）。

冒烟测试：

```bash
curl -fsS http://127.0.0.1:3000/readyz                            # 期望 {"status":"ready"}

# 先登录 Web 界面完成改密并创建 API Key（脚本可用 curl Cookie Jar）
curl -s -o /dev/null -w '%{http_code}\n' -X GET \
  -H 'Authorization: Bearer ris_xxx' http://127.0.0.1:3000/api/v2/images?page=1\&page_size=24  # 有效 Key 期望 200

curl -s -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:3000/api/v2/images \
  -H 'Authorization: Bearer ris_xxx' -H 'Content-Type: image/png' --data-binary @image.png # 期望 201

curl -s -o /dev/null -w '%{http_code}\n' -H 'Authorization: Bearer ris_xxx' \
  http://127.0.0.1:3000/api/images                                # API Key 访问旧接口期望 401
```

## 改动时注意

- 这是 axum **0.3** API（`FromRequest` + `RequestParts`、`AddExtensionLayer`、`hyper::Body`）。不要照搬 0.6+ 的 `State`/`axum::extract::Request` 写法。
- 小功能优先不加新依赖；鉴权就是手写 `FromRequest` 提取器的先例。
- 请求路径上不允许 `unwrap/expect`：畸形 data URL、base64 解码失败返回 `400`，建目录/写文件失败返回 `500`，并已有对应测试。
- 上传大小常量：`MAX_UPLOAD_BODY_BYTES`（10 MiB）、`MAX_IMAGE_BYTES`（7 MiB）。新增读取 body 的入口时复用 `UploadBody` 提取器，不要直接用 `String`/`Bytes` 把请求体无上限读进内存。
- 上传 body 读取由 `read_limited` 包了 30 秒超时（`MAX_UPLOAD_READ_TIME`），超时返回 `408`；不要在超时路径上手动释放许可，permit 随 future drop 自动释放。
- 上传并发：`MAX_CONCURRENT_UPLOADS = 8`，许可由 `UploadPermit` 提取器在 body 读取前获取，`main` 里通过 `UploadLimiter` extension 注入；没有许可时 2 秒后返回 429。
- 日期目录用服务器本地时区（`Local::now()`），统一把 `-` 换成 `/`；`Path` 在 Linux/Windows/macOS 都接受 `/`，URI 也直接复用同一字符串，不再需要 `is_linux()`。
- `uploads/`、`target/`、`.env` 已在 `.gitignore`，不要提交测试产物或密钥。

## 收尾验证

1. `cargo test --bin img-server` 全绿；
2. `cargo clippy --bin img-server -- -D warnings` 无输出；
3. `cargo fmt --check` 通过；
4. `cargo build`（或 `--release --locked`，看是否动到部署）；
5. 改了路由/鉴权就跑上面的 curl 冒烟；
6. 需要出镜像时转 `img-server-release` skill。

CI（`.github/workflows/ci.yml`）在 push 到 `main` / PR 时并行运行 `test`（fmt、clippy、单元测试、release 构建、二进制冒烟，带 Cargo 缓存）与 `docker-build-amd64` / `docker-build-arm64`（校验 compose、分别构建并冒烟镜像的 `/healthz`、`/readyz`、容器内上传/读取与挂载目录属主，带 buildx GHA 缓存）。

push 到 `main` / PR 只运行 `ci.yml`，不发布镜像；稳定版由 tag 驱动的 `release.yml` 创建 GitHub Release 并发布 GHCR 的 `vX.Y.Z` + `latest`。发布步骤见仓库根目录 `RELEASING.md`，或转 `img-server-release` skill。
