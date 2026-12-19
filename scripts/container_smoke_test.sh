#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: $0 <image> [platform]" >&2
  exit 2
fi

image="$1"
platform="${2:-}"
container="rust-img-server-smoke-$$"
uploads_dir=$(mktemp -d)
tmp_dir=$(mktemp -d)
cookies="$tmp_dir/cookies.txt"
png_file="$tmp_dir/test.png"
response_file="$tmp_dir/response.json"
headers_file="$tmp_dir/headers.txt"
base="http://127.0.0.1:3000"

if [ "$(id -u)" -eq 0 ]; then
  root_cmd=()
else
  root_cmd=(sudo)
fi

cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  "${root_cmd[@]}" rm -rf "$uploads_dir"
  rm -rf "$tmp_dir"
}
trap cleanup EXIT

fail() {
  echo "$*" >&2
  docker logs "$container" >&2 || true
  exit 1
}

[ "$(docker image inspect --format '{{.Config.User}}' "$image")" = "1000:1000" ] \
  || fail "image user must be 1000:1000"

"${root_cmd[@]}" chown 1000:1000 "$uploads_dir"
"${root_cmd[@]}" chmod 755 "$uploads_dir"

python3 - "$png_file" <<'PY'
import struct
import sys
import zlib

width = height = 2
raw = b"".join(b"\x00" + bytes([10, 20, 30, 255]) * width for _ in range(height))
def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(raw))
    + chunk(b"IEND", b"")
)
with open(sys.argv[1], "wb") as file:
    file.write(png)
PY

run_args=()
if [ -n "$platform" ]; then
  run_args+=(--platform "$platform")
fi
docker run -d --name "$container" "${run_args[@]}" \
  -v "$uploads_dir:/opt/work/uploads" \
  -p 3000:3000 \
  "$image" >/dev/null

for _ in $(seq 1 60); do
  if curl -fsS "$base/readyz" >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
curl -fsS "$base/readyz" | grep -q '"status":"ready"' || fail "readyz not ready"
curl -fsS "$base/healthz" | grep -q '"status":"ok"' || fail "healthz not ok"

# 管理界面与未鉴权访问
curl -fsS "$base/" | grep -q 'id="login-form"' || fail "web UI not served"
curl -fsS "$base/assets/app.js" | grep -q '/api/session' || fail "app.js not served"
for path in "/api/images" "/api/v2/images?page=1&page_size=24" "/api/v2/api-keys"; do
  code=$(curl -s -o /dev/null -w '%{http_code}' "$base$path")
  [ "$code" = "401" ] || fail "expected 401 for unauthenticated $path, got $code"
done

# 登录 -> 强制改密 -> 创建 API Key
login_json=$(curl -fsS -c "$cookies" -b "$cookies" -H 'content-type: application/json' \
  -d '{"username":"admin","password":""}' "$base/api/session")
csrf=$(python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["must_change_password"] is True; print(d["csrf_token"])' <<<"$login_json")
change_json=$(curl -fsS -c "$cookies" -b "$cookies" -H 'content-type: application/json' \
  -H "X-CSRF-Token: $csrf" \
  -d '{"current_password":"","new_password":"smoke-pass-123"}' "$base/api/session/password")
csrf=$(python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["must_change_password"] is False; print(d["csrf_token"])' <<<"$change_json")
key_json=$(curl -fsS -c "$cookies" -b "$cookies" -H 'content-type: application/json' \
  -H "X-CSRF-Token: $csrf" \
  -d '{"name":"smoke","expires_in_days":null}' "$base/api/v2/api-keys")
api_key=$(python3 -c 'import json,sys; key=json.load(sys.stdin)["key"]; assert key.startswith("ris_") and len(key)==68; print(key)' <<<"$key_json")

# API Key 上传 v2 图片并读取
code=$(curl -s -D "$headers_file" -o "$response_file" -w '%{http_code}' -X POST "$base/api/v2/images" \
  -H "Authorization: Bearer $api_key" \
  -H 'Content-Type: image/png' \
  --data-binary "@$png_file")
[ "$code" = "201" ] || fail "expected 201 for v2 upload, got $code"
grep -qi '^cache-control: private, no-store' "$headers_file" || fail "v2 upload missing private no-store"
read -r uploaded_id uploaded_uri uploaded_path < <(python3 - "$response_file" <<'PY'
import json
import sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data["url"] == "/i/" + data["id"]
assert data["thumbnail_url"] == "/api/v2/images/" + data["id"] + "/thumbnail"
assert data["content_type"] == "image/png"
print(data["id"], data["url"], data["path"])
PY
)

uploaded=$(find "$uploads_dir" -type f -name '*.png' -print -quit)
[ -n "$uploaded" ] || fail "uploaded file not found in bind mount"
owner=$(stat -c '%u' "$uploaded")
[ "$owner" = "1000" ] || fail "unexpected uploaded file owner: $owner"

code=$(curl -s -D "$headers_file" -o /dev/null -w '%{http_code}' "$base/uploads/$uploaded_path")
[ "$code" = "200" ] || fail "expected 200 reading uploaded image, got $code"
grep -qi '^content-type: image/png' "$headers_file" || fail "missing image/png content-type"
grep -qi '^x-content-type-options: nosniff' "$headers_file" || fail "missing nosniff header"
grep -qi '^cache-control: public, max-age=86400, immutable' "$headers_file" || fail "legacy upload missing public 1-day cache header"

code=$(curl -s -D "$headers_file" -o /dev/null -w '%{http_code}' "$base/i/$uploaded_id.png")
[ "$code" = "200" ] || fail "expected 200 reading /i/{id}.png, got $code"
grep -qi '^content-type: image/png' "$headers_file" || fail "/i/{id}.png missing image/png content-type"
grep -qi '^cache-control: public, max-age=86400, immutable' "$headers_file" || fail "/i/{id}.png missing public 1-day cache header"
grep -qi '^x-content-type-options: nosniff' "$headers_file" || fail "/i/{id}.png missing nosniff header"

code=$(curl -s -o /dev/null -w '%{http_code}' \
  -H "Authorization: Bearer $api_key" \
  "$base/api/v2/images?page=1&page_size=24")
[ "$code" = "200" ] || fail "expected 200 listing v2 images with API key, got $code"

code=$(curl -s -D "$headers_file" -o "$response_file" -w '%{http_code}' \
  -H "Authorization: Bearer $api_key" \
  "$base/api/v2/images/$uploaded_id/thumbnail")
[ "$code" = "200" ] || fail "expected 200 for v2 thumbnail, got $code"
grep -qi '^content-type: image/jpeg' "$headers_file" || fail "v2 thumbnail missing image/jpeg"
grep -qi '^cache-control: private, no-store' "$headers_file" || fail "v2 thumbnail missing private no-store"

# API Key 不能访问旧接口，旧接口只能使用管理员会话 Cookie
for spec in \
  "GET /api/images" \
  "GET /api/thumbnail?path=$uploaded_path" \
  "POST /upload"; do
  method=${spec%% *}
  path=${spec#* }
  if [ "$method" = "POST" ]; then
    code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$base$path" \
      -H "Authorization: Bearer $api_key" \
      -H 'content-type: application/json' \
      -d '{"base64_img":"data:image/png;base64,AAAA"}')
  else
    code=$(curl -s -o /dev/null -w '%{http_code}' "$base$path" \
      -H "Authorization: Bearer $api_key")
  fi
  [ "$code" = "401" ] || fail "expected 401 for API key on legacy $method $path, got $code"
done

code=$(curl -s -o "$response_file" -w '%{http_code}' -b "$cookies" "$base/api/images")
[ "$code" = "200" ] || fail "expected 200 for legacy image list with session cookie, got $code"
grep -Fq "\"path\":\"${uploaded_path}\"" "$response_file" || fail "uploaded image missing from legacy list"
code=$(curl -s -D "$headers_file" -o /dev/null -w '%{http_code}' -b "$cookies" \
  "$base/api/thumbnail?path=$uploaded_path")
[ "$code" = "200" ] || fail "expected 200 for legacy thumbnail with session cookie, got $code"
grep -qi '^content-type: image/jpeg' "$headers_file" || fail "legacy thumbnail missing image/jpeg"

code=$(curl -s --path-as-is -o /dev/null -w '%{http_code}' "$base/uploads/../Cargo.toml")
[ "$code" = "404" ] || fail "expected 404 for traversal, got $code"

# 删除 v2 图片并清理挂载目录文件
code=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE \
  -H "Authorization: Bearer $api_key" \
  "$base/api/v2/images/$uploaded_id")
[ "$code" = "204" ] || fail "expected 204 deleting v2 image, got $code"
[ ! -e "$uploaded" ] || fail "uploaded file still exists after delete"

echo "container smoke test passed: $image${platform:+ ($platform)}"
