# 图片管理 Web 界面设计

日期：2026-12-18
状态：已批准（实现前）

## 背景与目标

`rust-img-server` 目前只有 `POST /upload`（Bearer token 鉴权）和公开的
`GET /uploads/*path`，没有查看上传目录、删除图片的入口。管理员需要一个
嵌入现有服务的 Web 界面来浏览、复制链接、上传和删除图片。

目标：

- 在现有 Rust 服务内提供单页管理界面，访问 `/` 即可使用，不引入 Node 构建链和额外容器。
- 支持缩略图网格浏览、复制图片 URL、拖拽/选择上传、删除确认。
- 管理 API 沿用现有 `UPLOAD_TOKEN` Bearer 鉴权；已有 `/upload`、`/uploads/*path` 行为不变。
- 保持 tx-gz 节点仅需一个镜像和一个 compose 文件的部署方式；不需要 Caddy。

非目标：

- 不做多用户、角色权限、图片编辑/裁剪、相册分类、外部对象存储。
- 不引入数据库；列表直接扫描 `uploads/` 目录。
- 不改变现有公开读取接口的访问控制。

## 方案选择

考虑过两种方式：

1. **内嵌静态页面 + 新增管理 API（采用）**：`web/index.html`、`app.css`、`app.js`
   通过 `include_str!` 编进二进制，由现有 Rust 服务提供 `/`、`/assets/app.css`、
   `/assets/app.js`，并新增列表/删除接口。改动集中、部署无新增组件。
2. 独立前端项目（Vite/React 等）+ 单独容器：交互扩展性更好，但需要额外构建链、
   静态服务/CDN 和跨域配置，对当前单机小工具过重。

## 设计

### 1. 新增静态页面路由

- `GET /`：返回 `web/index.html`，`Content-Type: text/html; charset=utf-8`。
- `GET /assets/app.css`、`GET /assets/app.js`：返回内嵌静态资源。
- 静态资源公开可访问（不含密钥和数据），响应带
  `X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、
  `Cache-Control: no-cache` 和 CSP：
  `default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'`。

### 2. 管理 API

均使用现有 `UploadAuth` 提取器（`Authorization: Bearer <UPLOAD_TOKEN>`），未鉴权返回 `401`。

- `GET /api/images`：递归扫描 `uploads/`，忽略符号链接和非图片扩展名
  （png/webp/jpg/jpeg/gif），返回：

  ```json
  {
    "items": [
      {
        "path": "2026/12/18/uuid.png",
        "uri": "/uploads/2026/12/18/uuid.png",
        "size": 12345,
        "modified": 1766000000
      }
    ]
  }
  ```

  `modified` 为 Unix 秒；按修改时间倒序、路径升序排序；`uploads/` 不存在时返回空列表。
  路径校验沿用 `serve_image` 的 `..` 与非法组件拦截规则并抽出共享函数。

- `DELETE /api/images/*path`：只允许删除 `uploads/` 下的普通图片文件（拒绝符号链接、
  目录和目录穿越），成功返回 `204 No Content`，不存在或非法路径返回 `404`；
  删除后尝试清理空的日期子目录，不删除 `uploads/` 根目录。

`POST /upload` 与 `GET /uploads/*path` 保持现有协议、鉴权和限制不变，界面复用
`POST /upload` 上传。

### 3. 前端界面

- `web/index.html` + `web/app.css` + `web/app.js`，无外部依赖/CDN。
- 首次打开显示 token 输入框；token 保存在 `sessionStorage`，所有 API/上传请求携带
  `Authorization: Bearer <token>`；收到 `401` 时清除 token 并回到登录状态。
- 主界面：
  - 顶部标题、当前 token 状态/切换 token、刷新按钮、搜索框。
  - 拖拽/选择上传区域，支持多选图片逐个上传，前端校验类型和 7 MiB 上限，展示上传结果。
  - 响应式缩略图卡片网格（图片预览、相对路径、文件大小、修改时间），每张图支持
    新窗口打开、复制绝对 URL、带确认的删除操作。
  - 空状态、加载状态和错误提示。
- 视觉采用系统字体、CSS 变量和响应式网格，不依赖外部字体/图标。

### 4. 安全与兼容

- 管理 API 与现有上传接口使用同一 Bearer token，token 不进 URL、不写日志；
  页面静态资源公开但无 token 无法获取图片列表或删除。
- 删除接口使用 `symlink_metadata` 拒绝符号链接，避免越出 `uploads/` 删除宿主机文件。
- 继续使用现有 `UPLOAD_TOKEN` / `UPLOAD_TOKEN_FILE`，不新增配置项；浏览器端上传
  仍受现有 10 MiB body / 7 MiB image 限制约束。

### 5. 测试

- Rust 路由测试：静态页面/JS/CSS 返回类型和 CSP；`GET /api/images` 未鉴权/错误 token
  401、有效 token 返回排序后的图片并忽略非图片；`DELETE /api/images/*path` 未鉴权 401、
  删除成功、缺失 404、路径穿越 404、拒绝目录/符号链接。
- 保留现有全部 47 个测试；启动本地服务手动冒烟前端静态资源和管理 API。

## 需要实现的文件

- `src/main.rs`：静态资源路由、列表/删除 handler、共享路径校验和新增测试。
- `web/index.html`、`web/app.css`、`web/app.js`：内嵌管理界面。
- `docs/api.md`、`docs/design.md`、`README.md`、`AGENTS.md`：补充管理界面与管理 API 说明。
