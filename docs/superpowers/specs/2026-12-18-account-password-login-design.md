# 账户密码登录与强制改密设计

日期：2026-12-18
状态：已批准（用户确认密码最短 8 位，其余按本设计）

## 背景与目标

当前 Web 管理界面使用 `UPLOAD_TOKEN` 作为令牌，前端将令牌保存在 `sessionStorage`，所有管理/上传请求使用 `Authorization: Bearer <token>`。现需要：

- Web 管理界面改为**账号密码登录**：默认账号 `admin`，首次登录密码为空，登录后强制修改密码；密码修改后持久化，后续用新密码登录。
- **保留 `UPLOAD_TOKEN` 的接口访问方式**，现有业务使用 `POST /upload`、`GET /api/images`、`DELETE /api/images/*path` 的 Bearer token 调用方式不变。
- 不引入数据库和额外常驻服务；保持单二进制部署。

非目标：

- 多用户、角色权限、第三方登录、找回密码邮件流程。
- 修改现有公开读取接口 `GET /uploads/*path`、健康检查接口以及上传文件格式/限制。
- 替换现有 `UPLOAD_TOKEN` 启动配置或缓存管理（`UPLOAD_TOKEN` 仍是服务启动必需项）。

## 方案选择

1. **服务端会话 Cookie + 持久化账号状态文件（采用）**：浏览器用账号密码换 `HttpOnly` 会话 Cookie，服务端保存会话和 CSRF token；账号状态（Argon2id 密码哈希、是否必须改密）原子写入独立状态文件。现有 Bearer token API 原样保留，接口同时接受 Bearer token 或会话 Cookie。
2. 浏览器 HTTP Basic Auth：无法自定义登出/改密界面，也无法满足“初次空密码、强制改密”的流程，放弃。
3. 把 `UPLOAD_TOKEN` 当密码继续使用：没有账号/密码语义，不能单独强制改密，放弃。

密码哈希使用 Argon2id（`argon2` crate），每个密码使用随机盐，产物存 PHC 格式字符串；不手写密码学算法。

## 持久化状态

- 默认状态文件：`data/auth.json`（相对工作目录，即容器内 `/opt/work/data/auth.json`）；可通过环境变量 `RUST_IMG_SERVER_AUTH_FILE` 覆盖。
- 该目录不能位于公开的 `uploads/` 下。仓库 `compose.yaml` 新增 bind mount：
  `${RUST_IMG_SERVER_STATE_DIR:-./data}:/opt/work/data`，容器仍以 UID/GID `1000:1000` 运行，状态目录属主需为 `1000:1000`。
- 文件结构：

  ```json
  {
    "username": "admin",
    "password_hash": null,
    "must_change_password": true
  }
  ```

- 状态文件不存在视为初始状态：用户 `admin`、密码为空、必须改密；文件存在但无法解析时启动失败并输出错误，不能静默重置为默认空密码。
- 写入使用同目录临时文件 + 原子重命名，并尽量设为 `0600`；仅在首次设置密码/改密时写入文件。

## 会话、Cookie 与 CSRF

- 会话保存在进程内存（重启后需要重新登录），默认有效期 24 小时；过期/登出/改密后失效。
- 登录成功后生成随机会话 ID 和 CSRF token，设置 Cookie：
  `img_server_session=<id>; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400`。
  默认不设置 `Secure` 以兼容 tx-gz 直接 HTTP 访问；设置环境变量
  `RUST_IMG_SERVER_COOKIE_SECURE=true` 时为 Cookie 增加 `Secure`（HTTPS 反代场景）。
- 使用 Cookie 会话的非安全方法（`POST`/`DELETE` 等）必须携带请求头 `X-CSRF-Token`，服务端用常量时间比较；Bearer token 请求不需要 CSRF。
- 登录失败返回统一 `401`，不区分用户名错误/密码错误；对连续登录失败做内存限流（例如单账号窗口内失败次数超限返回 `429` + `Retry-After`）。
- 改密成功后更新状态并轮换会话 ID/CSRF token、使其他会话失效；退出登录删除服务端会话并清除 Cookie。

## 接口设计

### 会话接口（无需 Bearer token）

- `GET /api/session`：读取 Cookie 会话，成功返回
  `{"username":"admin","must_change_password":false,"csrf_token":"..."}`；无会话/过期返回 `401`。
- `POST /api/session`：请求体 `{"username":"admin","password":"..."}`；初始空密码（`password` 为空字符串）在尚未设置密码且 `must_change_password=true` 时允许登录；成功设置会话 Cookie 并返回会话信息，其中 `must_change_password=true`。失败 `400`（JSON 非法）/`401`（凭据错误）/`429`（登录失败限流）。
- `POST /api/session/password`：需要有效会话 Cookie + `X-CSRF-Token`；请求体
  `{"current_password":"...","new_password":"..."}`。
  - 必须改密阶段允许 `current_password` 为空字符串（仍会校验当前哈希；初始无哈希视为空）；
  - 新密码长度 8–128 个字符，且不能与当前密码相同，否则 `400`；
  - 成功后写入 Argon2id 哈希、清除强制改密标记、轮换会话并返回新的会话信息。
- `DELETE /api/session`：需要会话 Cookie + CSRF，删除会话并清除 Cookie，返回 `204`。

### 管理/上传接口兼容

- `POST /upload`、`GET /api/images`、`DELETE /api/images/*path`：
  - 继续支持 `Authorization: Bearer <UPLOAD_TOKEN>`，行为、状态码、`WWW-Authenticate` 头保持不变；
  - 额外支持会话 Cookie 鉴权；其中非 GET 请求需要通过 CSRF 校验；
  - 会话处于 `must_change_password=true` 时，仅允许访问会话/改密/登出接口，其余受保护接口返回 `403`（`password_change_required`）。
- 公开静态页面 `/`、`/assets/*`、`GET /uploads/*path`、`/healthz`、`/readyz` 行为不变。

## Web 界面

- 登录页：账号（默认显示 `admin`）+ 密码输入框；提交调用 `POST /api/session`，Cookie 由浏览器自动管理；不再展示或保存 `UPLOAD_TOKEN`。
- 首次登录/强制改密页：仅展示新密码 + 确认密码，提交调用 `POST /api/session/password`；成功后进入图片管理界面；未改密前不渲染图片列表。
- 管理界面保留现有浏览、搜索、复制链接、上传、删除功能；上传/删除请求附带 `X-CSRF-Token`，Cookie 会话收到 `401` 回到登录页、收到 `403 password_change_required` 回到强制改密页。
- 顶栏提供“修改密码”（可选主动改密，需输入当前密码）和“退出登录”；所有交互仍用外部 `app.js`，不引入内联脚本/样式或外部资源。

## 代码结构与测试

- `src/main.rs`：
  - 新增 `AuthState`/`AuthRecord` 持久化读写（默认 `data/auth.json`，可由 `RUST_IMG_SERVER_AUTH_FILE` 覆盖），Argon2id 哈希/校验；
  - 新增会话存储、Cookie/CSRF 校验、登录限流；
  - 新增 `ApiAuth` 提取器（先 Bearer token，再 Cookie 会话）及会话相关 handler；
  - 保持现有 `POST /upload` 和图片管理 API 的 token 行为兼容。
- 测试（`src/main.rs` 内单元/路由测试，使用临时状态文件）：
  - 初始空密码登录成功且 `must_change_password=true`；未改密访问受保护接口返回 `403`；
  - 弱密码/相同密码/错误当前密码/缺 CSRF 拒绝；改密成功后新密码可登录、空密码被拒绝、哈希持久化；
  - 登出后会话失效；Cookie 属性（HttpOnly/SameSite=Strict）与 Secure 配置生效；
  - 登录失败限流；
  - 原有 Bearer token 上传/列表/删除测试全部保留并通过，且不受账号强制改密状态影响；
  - 静态页面断言登录表单、无内联脚本/外链、无 `UPLOAD_TOKEN` 输入。
- 文档：`docs/api.md`、`docs/design.md`、`README.md`、`AGENTS.md`、`docs/operations.md`、`.env.example`、`compose.yaml`、`compose.dev.yaml` 同步说明状态目录挂载和管理界面登录变化；`Cargo.toml`/`Cargo.lock` 增加 `argon2` 等必要依赖。
