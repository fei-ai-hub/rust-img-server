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

if [ "$(id -u)" -eq 0 ]; then
  root_cmd=()
else
  root_cmd=(sudo)
fi

cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  "${root_cmd[@]}" rm -rf "$uploads_dir"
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

run_args=()
if [ -n "$platform" ]; then
  run_args+=(--platform "$platform")
fi
docker run -d --name "$container" "${run_args[@]}" \
  -e UPLOAD_TOKEN=secret \
  -v "$uploads_dir:/opt/work/uploads" \
  -p 3000:3000 \
  "$image" >/dev/null

for _ in $(seq 1 60); do
  if curl -fsS http://127.0.0.1:3000/readyz >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
curl -fsS http://127.0.0.1:3000/readyz | grep -q '"status":"ready"' || fail "readyz not ready"
curl -fsS http://127.0.0.1:3000/healthz | grep -q '"status":"ok"' || fail "healthz not ok"

# 管理界面与受保护的管理 API
curl -fsS http://127.0.0.1:3000/ | grep -q 'id="login-form"' || fail "web UI not served"
curl -fsS http://127.0.0.1:3000/assets/app.js | grep -q '/api/session' || fail "app.js not served"
code=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/api/session)
[ "$code" = "401" ] || fail "expected 401 for unauthenticated session info, got $code"
code=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/api/images)
[ "$code" = "401" ] || fail "expected 401 for unauthenticated image list, got $code"

# 未带 token 的上传必须 401
code=$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/upload \
  -H 'content-type: application/json' -d '{"base64_img":"data:image/png;base64,iVBORw0KGgo="}')
[ "$code" = "401" ] || fail "expected 401 for upload without token, got $code"

# 带 token 上传必须成功，并能在挂载目录中看到属主为 1000 的文件
response=$(curl -fsS -X POST http://127.0.0.1:3000/upload \
  -H 'authorization: Bearer secret' \
  -H 'content-type: application/json' \
  -d '{"base64_img":"data:image/png;base64,iVBORw0KGgo="}')
uri=$(printf '%s' "$response" | python3 -c 'import json,sys; print(json.load(sys.stdin)["uri"])')
[ -n "$uri" ] || fail "upload returned no uri: $response"

headers=$(mktemp)
trap 'rm -f "$headers"; cleanup' EXIT
code=$(curl -s -D "$headers" -o /dev/null -w '%{http_code}' "http://127.0.0.1:3000$uri")
[ "$code" = "200" ] || fail "expected 200 reading $uri, got $code"
grep -qi '^content-type: image/png' "$headers" || fail "missing image/png content-type for $uri"
grep -qi '^x-content-type-options: nosniff' "$headers" || fail "missing nosniff header for $uri"

uploaded=$(find "$uploads_dir" -type f -name '*.png' -print -quit)
[ -n "$uploaded" ] || fail "uploaded file not found in bind mount"
owner=$(stat -c '%u' "$uploaded")
[ "$owner" = "1000" ] || fail "unexpected uploaded file owner: $owner"

rel=${uri#/uploads/}
curl -fsS -H 'Authorization: Bearer secret' http://127.0.0.1:3000/api/images \
  | grep -Fq "\"path\":\"${rel}\"" || fail "uploaded image missing from management list"
code=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE \
  -H 'Authorization: Bearer secret' "http://127.0.0.1:3000/api/images/${rel}")
[ "$code" = "204" ] || fail "expected 204 deleting uploaded image, got $code"
[ ! -e "$uploaded" ] || fail "uploaded file still exists after management delete"

echo "container smoke test passed: $image${platform:+ ($platform)}"
