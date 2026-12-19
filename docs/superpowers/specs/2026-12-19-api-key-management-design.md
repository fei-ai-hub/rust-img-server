# API Key 过期与最近使用时间管理设计

日期：2026-12-19
状态：已确认推荐方案，待设计/计划评审

## 目标

将单一的静态 `UPLOAD_TOKEN` 扩展为可创建、可过期、可撤销的多把 API Key，供现有 Bearer 接口访问使用，并在 Web 管理界面显示每把 Key 的过期时间与最近使用时间。

- 保留 `UPLOAD_TOKEN` / `UPLOAD_TOKEN_FILE` 静态 token 永久兼容。
- 创建 API Key 时选择名称与有效期：`90 天`、`180 天`、`360 天`、`永不过期`、`自定义天数`。
- 列表显示名称、Key 前缀、创建时间、过期时间、状态（有效/已过期/已撤销）、**最近使用时间**（从未使用显示“从未使用”）。
- 创建成功时明文 Key 只显示一次并可复制；服务端只保存哈希。
- 过期、已撤销或无效 Key 返回 `401`，不泄露具体失败原因。
- 所有 API Key 与当前静态 token 拥有相同的接口权限（上传、列表、删除、缩略图等）。

## 版本/存储与安全方案

### 存储位置

- 默认 `data/api_keys.json`（可用环境变量 `RUST_IMG_SERVER_API_KEYS_FILE` 覆盖），必须位于 `/opt/work/data` bind mount 内，不能放在公开 `uploads/`。
- 不放进 `images.db`：该数据库是可重新对账重建的图片索引，API Key 不应随清空索引而丢失。
- JSON 结构与 `auth.json` 一致采用同目录临时文件 + rename 原子替换，Unix 权限 `0600`。
- 文件不存在视为空；JSON/字段损坏时启动失败并以退出码 1 终止，不静默重置。
- 结构：
  ```json
  {
    "keys": [
      {
        "id": "32位hex",
        "name": "上传脚本",
        "prefix": "ris_1a2b3c4d",
        "key_hash": "sha256 hex",
        "created_at": 1766000000,
        "expires_at": 1773776000,
        "last_used_at": null,
        "revoked_at": null
      }
    ]
  }
  ```

### Key 格式与哈希

- 明文 Key 格式：`ris_` + 32 字节随机数的 64 位小写 hex（共 68 字符），使用现有 `random_hex` 随机源生成。
- 存储与展示：
  - `prefix` 保存 `ris_` + 前 8 位 hex（用于列表识别，不保存完整 Key）。
  - `key_hash` 保存完整明文 Key 的 SHA-256 hex（新增 `sha2 = "0.10"` 依赖）。
  - 校验 Bearer 时先常量时间比较静态 `UPLOAD_TOKEN`，不匹配再计算哈希查找 API Key；仅接受存在、未撤销且未过期的 Key。
- 明文只在创建响应中返回一次，任何列表/日志/错误响应均不出现完整 Key 或哈希。

### 过期时间

- 创建请求接受 `expires_in_days`：`null` 表示永不过期；整数允许 `1..=3650`。
  - Web UI 提供 90/180/360 天、永不过期、自定义天数（1–3650 天）选项；
  - `expires_at = created_at + days * 86400`（Unix 秒）；永不过期为 `null`。
- 状态按当前时间动态计算：
  - `revoked`（`revoked_at` 非空）优先；
  - 否者 `expires_at` 非空且 `expires_at <= now` → `expired`；
  - 否则 `active`。
- 过期/撤销的 Key 仍保留在列表便于识别，可手动删除。

### 最近使用时间

- 任意受保护接口使用 API Key 成功鉴权后更新 `last_used_at = now`。
- 为避免每个请求都写盘，采用每个 Key 每 60 秒最多持久化一次：`last_used_at` 为空或 `now - last_used_at >= 60` 时更新内存并尝试原子写文件；写失败只记录 stderr，不阻断当前请求，下一窗口再重试。
- 静态 `UPLOAD_TOKEN` 没有实体记录，不涉及最近使用时间。
- 鉴权失败（过期/撤销/无效）不更新最近使用时间。

## 管理接口

所有管理接口位于 `/api/*`，强制 `Cache-Control: private, no-store`。**只接受管理员会话 Cookie**（要求 `must_change_password=false`，非安全方法必须带 `X-CSRF-Token`）；带 `Authorization` 头或无有效会话返回 `401/403`，API Key/静态 token 不能管理其他 Key。

### `GET /api/v2/api-keys`

返回全部 Key（按 `created_at` 倒序、`id` 升序），不返回 `key`/`key_hash`：

```json
{
  "items": [
    {
      "id": "77bf6b4110714b798b9b77259e3e1356",
      "name": "上传脚本",
      "prefix": "ris_1a2b3c4d",
      "created_at": 1766000000,
      "expires_at": 1773776000,
      "last_used_at": 1766003600,
      "revoked_at": null,
      "status": "active"
    }
  ]
}
```

`expires_at`/`last_used_at`/`revoked_at` 未设置为 `null`；`status` 为 `active`/`expired`/`revoked`。

### `POST /api/v2/api-keys`

请求体：

```json
{"name": "上传脚本", "expires_in_days": 90}
```

- `name`：trim 后 1–64 个 Unicode 字符，拒绝控制字符；必填。
- `expires_in_days`：必须显式为 `null` 或 1–3650 的整数；缺失/类型错误/越界返回 `400`。
- 成功 `201 Created`，返回创建后的 item 及仅此一次的 `key`：

```json
{
  "item": {
    "id": "77bf6b4110714b798b9b77259e3e1356",
    "name": "上传脚本",
    "prefix": "ris_1a2b3c4d",
    "created_at": 1766000000,
    "expires_at": 1773776000,
    "last_used_at": null,
    "revoked_at": null,
    "status": "active"
  },
  "key": "ris_<64位hex>"
}
```

### `POST /api/v2/api-keys/{id}/revoke`

- 设置 `revoked_at = now`；已撤销则保持原时间并返回当前 item（幂等）。
- 成功 `200 OK` 返回 item；未知 id `404`。

### `DELETE /api/v2/api-keys/{id}`

- 永久删除记录；成功 `204 No Content`；未知 id `404`。

## Web 管理界面

- 管理员登录后，在顶栏增加「API Keys」入口/面板，可返回图片管理。
- 列表表格列：名称、Key 前缀、创建时间、过期时间（永不过期显示「永不过期」）、最近使用（null 显示「从未使用」）、状态、操作。
- 操作：有效/过期 Key 可「撤销」；已撤销/任意 Key 可「删除」（删除前确认）。
- 创建表单：
  - 名称输入；
  - 有效期选择：90 天 / 180 天 / 360 天 / 永不过期 / 自定义；
  - 选择自定义时显示天数输入（1–3650）。
- 创建成功后显示一次性明文 Key 和「复制」按钮，并明确提示“关闭后无法再次查看”；列表刷新显示新 Key。
- 所有文本通过 `textContent`/DOM API 渲染，不拼 `innerHTML`，沿用现有 CSP 与 CSRF 机制。

## 兼容性与鉴权接入

- `UploadAuth` 与 `ApiAuth` 都接入新的 Bearer 校验：静态 token 或有效 API Key 均可通过；带 `Authorization` 头仍只按 Bearer 校验、不回退 Cookie；无 `Authorization` 时才走会话 Cookie。
- 原有 `UPLOAD_TOKEN` / `UPLOAD_TOKEN_FILE` 启动必须性不变，静态 token 永久有效。
- 旧上传、旧管理接口、v2 图片接口旁路 `Cache-Control: private, no-store` 不变；`/api/v2/api-keys*` 同样由 `api_router()` 强制 `private, no-store`。

## 测试与验证

- 单测：Key 创建/哈希/前缀、名称与有效期校验、过期/撤销判定、静态 token 与 API Key 鉴权、最近使用时间节流与持久化、文件原子写入 `0600`、损坏文件启动失败、管理接口会话/CSRF 鉴权与 CRUD。
- E2E：管理员登录创建 API Key（90 天与永不过期选项）、创建响应只返回一次明文、列表不含完整 Key、使用 API Key 访问 v2 上传/列表/缩略图/删除成功、撤销后 401、最近使用时间更新可见、静态 `UPLOAD_TOKEN` 兼容、重启后 Key 与最近使用时间保留。
- 全量门禁：fmt、clippy、单元测试、E2E、node 检查、compose 校验、版本校验、aarch64 check。
- 发布/部署等待用户后续明确指令。

## 方案比较记录

- **独立 JSON 文件 + SHA-256 哈希（采用）**：与现有 `auth.json` 一致，易备份/恢复，不随图片索引重建丢失，适合少量 Key。
- **SQLite 表放在 `images.db`（不采用）**：可能随重建索引误删 Key，且与元数据查询耦合。
- **环境变量/仅内存（不采用）**：无法支持多 Key、过期时间和最近使用时间。
