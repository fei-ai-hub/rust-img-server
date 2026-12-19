# 临时旧路径解析接口设计

## 目标

为旧 `/uploads/*path` 图片链接迁移提供一个**临时**查询接口，让现有已鉴权客户端通过当前连接查询旧路径对应的新 `/i/{id}` 地址、ID 和带后缀链接。

- 解析接口只读 SQLite，不扫描磁盘，不对未入 SQLite 的文件做兜底。
- 所有图片最终必须进入 SQLite `images` 表；当前 7 张非规范扩展名图片在后续迁移阶段规范命名并重新索引。
- 解析接口和旧路径别名表都是迁移期临时能力，后续与旧接口一起删除。

## 接口

### `GET /api/v2/images/resolve?path=<旧路径或旧URL>`

- 鉴权：沿用 `ApiAuth`（静态 `UPLOAD_TOKEN` Bearer、有效 API Key、或已改密会话 Cookie）。
- 仅接受 GET，响应由 `/api/*` 层强制 `Cache-Control: private, no-store`。
- 输入 `path`：
  - 相对 `uploads/` 路径：`img/2021/06/16/20210616171819.image`
  - `/uploads/...`
  - `uploads/...`
  - 旧完整 URL：`https://<host>/uploads/...`（取 URL 的 path）
  - 去除首尾空白；拒绝空值、绝对路径（非 `/uploads/`）、`..`、NUL 及非法路径组件。
- 查询顺序（均在 SQLite 中）：
  1. `images.path = 规范化旧路径`（原有 104 张不变路径的图片）；
  2. `legacy_image_aliases.legacy_path = 规范化旧路径` 关联 `images.id`（7 张改名图片和未来迁移别名）。
- 返回 `200 OK` JSON：

```json
{
  "legacy_path": "img/2021/06/16/20210616171819.image",
  "legacy_uri": "/uploads/img/2021/06/16/20210616171819.image",
  "path": "img/2021/06/16/20210616171819.png",
  "id": "0123456789abcdef0123456789abcdef",
  "url": "/i/0123456789abcdef0123456789abcdef",
  "content_type": "image/png",
  "urls": {
    "png": "/i/0123456789abcdef0123456789abcdef.png",
    "webp": "/i/0123456789abcdef0123456789abcdef.webp"
  }
}
```

- `urls` 按 MIME 列出可用带后缀链接：
  - `image/png`：`png`、`webp`
  - `image/jpeg`：`jpg`、`jpeg`、`webp`
  - `image/webp`：`webp`
  - `image/gif`：`gif`
- 错误：`400`（缺少/空 `path` 或格式/路径非法）、`401`（鉴权失败，带 `WWW-Authenticate: Bearer`）、`403`（未改密会话）、`404`（未入 SQLite 或不存在）、`500`（查询失败）。

## 存储

- 增量创建临时表：

```sql
CREATE TABLE IF NOT EXISTS legacy_image_aliases (
    legacy_path TEXT PRIMARY KEY,
    image_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_legacy_image_aliases_image_id
    ON legacy_image_aliases(image_id);
```

- 不修改 `images` 表既有列/数据；旧库启动自动建别名表。
- 删除图片或启动对账清理时同步删除没有对应 `images.id` 的别名记录。
- `legacy_image_aliases` 仅通过 SQLite 持久化，不新增环境变量和文件。

## 边界与后续

- 不改 `/uploads/*`、`/i/*`、上传/删除/缩略图现有行为。
- 不执行 7 张图片的生产重命名/迁移，不删除旧接口，不部署。
- 后续迁移阶段：规范 7 张图片文件、写入旧路径别名、验证解析接口并更新项目引用；旧接口下线时同时删除解析路由、别名表和相关代码/文档。
