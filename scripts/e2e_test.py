#!/usr/bin/env python3
"""End-to-end tests for rust-img-server using a real process and HTTP requests.

Covers health checks, embedded web UI/static assets, account login/forced password
change/session/CSRF/logout flows, API Key authentication, legacy cookie-session
compatibility, legacy and v2 upload/list/delete behavior, SQLite pagination/search,
server-side thumbnails, extensionless /i/{id} redirects to cached suffixed URLs,
persistence across restart, login rate limiting, temporary legacy path resolution
and fail-fast startup on a corrupted auth state file.
"""

import argparse
import base64
import json
import os
import shutil
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from http.client import HTTPConnection
from pathlib import Path
from urllib.parse import quote

HOST = "127.0.0.1"
PORT = 3000
LEGACY_ALIAS_PATH = "img/2021/06/16/20210616171819.image"
CHECK_COUNT = 0


class Response:
    def __init__(self, status, headers, body):
        self.status = status
        self.headers = headers
        self.body = body

    def header(self, name, default=""):
        lower = name.lower()
        for key, value in self.headers:
            if key.lower() == lower:
                return value
        return default

    def json(self):
        return json.loads(self.body.decode("utf-8"))


class Client:
    def __init__(self):
        self.cookie = None

    def request(
        self,
        method,
        path,
        body=None,
        *,
        headers=None,
        csrf=None,
        auth=None,
        cookie_override=None,
        update_cookie=True,
    ):
        request_headers = dict(headers or {})
        cookie = cookie_override if cookie_override is not None else self.cookie
        if cookie:
            request_headers["Cookie"] = cookie
        if csrf:
            request_headers["X-CSRF-Token"] = csrf
        if auth:
            request_headers["Authorization"] = auth
        data = None
        if body is not None:
            if isinstance(body, (dict, list)):
                data = json.dumps(body).encode("utf-8")
                request_headers.setdefault("Content-Type", "application/json")
            else:
                data = body
        conn = HTTPConnection(HOST, PORT, timeout=20)
        try:
            conn.request(method, path, body=data, headers=request_headers)
            response = conn.getresponse()
            raw = response.read()
            status = response.status
            response_headers = response.getheaders()
        finally:
            conn.close()
        result = Response(status, response_headers, raw)
        if update_cookie:
            set_cookie = result.header("Set-Cookie")
            if set_cookie:
                first = set_cookie.split(";", 1)[0].strip()
                if "Max-Age=0" in set_cookie or first.endswith("="):
                    self.cookie = None
                else:
                    self.cookie = first
        return result


def expect(condition, message):
    global CHECK_COUNT
    CHECK_COUNT += 1
    if not condition:
        raise AssertionError(message)


def expect_status(response, expected, label, body_preview=True):
    preview = ""
    if body_preview and response.status != expected:
        preview = f" body={response.body[:300]!r}"
    expect(
        response.status == expected,
        f"{label}: expected HTTP {expected}, got {response.status}{preview}",
    )


class Server:
    def __init__(self, binary, workdir, auth_file):
        self.binary = binary
        self.workdir = Path(workdir)
        self.auth_file = Path(auth_file)
        self.log_path = self.workdir / "server.log"
        self.log_file = open(self.log_path, "wb")
        env = os.environ.copy()
        env["RUST_IMG_SERVER_AUTH_FILE"] = str(self.auth_file)
        env.pop("RUST_IMG_SERVER_COOKIE_SECURE", None)
        self.proc = subprocess.Popen(
            [str(self.binary)],
            cwd=str(self.workdir),
            env=env,
            stdout=self.log_file,
            stderr=subprocess.STDOUT,
        )

    def logs(self):
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def wait_ready(self, timeout=20):
        deadline = time.monotonic() + timeout
        client = Client()
        last_error = "not started"
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise AssertionError(
                    f"server exited early with code {self.proc.returncode}:\n{self.logs()}"
                )
            try:
                response = client.request("GET", "/readyz")
                if response.status == 200:
                    return
                last_error = f"HTTP {response.status}"
            except OSError as error:
                last_error = str(error)
            time.sleep(0.1)
        raise AssertionError(f"server did not become ready ({last_error}):\n{self.logs()}")

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.log_file.close()


def create_upload(client, cookie_csrf=None):
    body = {"base64_img": "data:image/png;base64,iVBORw0KGgo="}
    return client.request(
        "POST", "/upload", body, csrf=cookie_csrf
    )


def make_png(width, height):
    def chunk(tag, data):
        checksum = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", checksum)

    row = b"\x00" + bytes([20, 120, 220]) * width
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(row * height))
        + chunk(b"IEND", b"")
    )


def upload_png(client, width, height, api_key):
    raw = make_png(width, height)
    response = client.request(
        "POST",
        "/api/v2/images",
        raw,
        headers={"Content-Type": "image/png"},
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 201, f"v2 upload {width}x{height} png")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "v2 upload response is private no-store",
    )
    data = response.json()
    expect(data.get("url") == "/i/" + data["id"], "v2 upload returns /i/{id} url")
    expect(
        data.get("thumbnail_url") == "/api/v2/images/" + data["id"] + "/thumbnail",
        "v2 upload returns thumbnail_url",
    )
    expect(data.get("content_type") == "image/png", "v2 upload content_type")
    expect(data.get("size") == len(raw), "v2 upload size")
    expect(
        (data.get("width"), data.get("height")) == (width, height),
        "v2 upload dimensions",
    )
    expect(data.get("legacy_uri") == "/uploads/" + data["path"], "v2 legacy_uri")
    expect(data.get("created_at", 0) > 0, "v2 upload created_at")
    return data["id"], data["url"], data["path"], raw


def login(client, username="admin", password=""):
    return client.request(
        "POST", "/api/session", {"username": username, "password": password}
    )


def check_static_and_health():
    client = Client()
    response = client.request("GET", "/healthz")
    expect_status(response, 200, "healthz")
    expect(response.json() == {"status": "ok"}, "healthz payload")
    expect(response.header("Cache-Control") == "no-store", "healthz not cacheable")

    response = client.request("GET", "/readyz")
    expect_status(response, 200, "readyz")
    expect(response.json() == {"status": "ready"}, "readyz payload")
    expect(response.header("Cache-Control") == "no-store", "readyz not cacheable")

    response = client.request("GET", "/")
    expect_status(response, 200, "index")
    expect(
        response.header("Content-Type").startswith("text/html"),
        "index content type",
    )
    html = response.body.decode("utf-8")
    expect("id=\"login-form\"" in html, "index contains login form")
    expect("id=\"password-form\"" in html, "index contains password form")
    expect("首次登录密码为空" not in html, "login page hides initial empty-password hint")
    expect("首次登录可留空" not in html, "password input has no first-login blank placeholder")
    expect("/assets/app.js?v=" in html, "index cache-busts app.js")
    expect("/assets/app.css?v=" in html, "index cache-busts app.css")
    expect(
        "default-src 'self'" in response.header("Content-Security-Policy"),
        "index CSP header",
    )
    expect(
        response.header("Referrer-Policy") == "no-referrer",
        "index referrer policy",
    )
    expect(response.header("Cache-Control") == "no-cache", "index cache control")

    response = client.request("GET", "/assets/app.js")
    expect_status(response, 200, "app.js")
    js = response.body.decode("utf-8")
    expect("/api/session" in js, "app.js references session API")
    expect("X-CSRF-Token" in js, "app.js sends CSRF header")
    expect("sessionStorage" not in js, "app.js must not store token in sessionStorage")
    expect("/api/v2/images" in js, "app.js uses v2 image API")
    expect("thumbnail_url" in js, "app.js uses thumbnail_url")
    expect("/i/" in js, "app.js builds extensionless /i urls")
    expect("base64_img" not in js, "app.js uploads raw binary")
    expect("function loadSession(" in js, "app.js defines session bootstrap")
    expect("loadSession();" in js, "app.js invokes session bootstrap on load")
    expect("page_size" in js, "app.js sends pagination parameters")
    expect('id="pagination"' in html, "index contains pagination controls")
    expect('id="api-keys-panel"' in html, "index contains API keys panel")
    expect('id="confirm-dialog"' in html, "index contains confirmation dialog")
    expect('id="api-key-create-form"' in html, "index contains API key create form")
    expect('value="90"' in html and 'value="180"' in html and 'value="360"' in html, "index contains API key preset expiry options")
    expect('value="never"' in html and 'value="custom"' in html, "index contains never/custom expiry options")
    expect("最近使用" in html, "index shows API key last used column")
    expect("/api/v2/api-keys" in js, "app.js uses API key management API")
    expect("expires_in_days" in js, "app.js sends API key expiry option")
    expect("last_used_at" in js, "app.js renders API key last used time")
    expect("![图片](" in js, "app.js builds markdown image links")
    expect("复制 Markdown" in js, "app.js offers copy markdown action")
    expect("showModal()" in js, "app.js opens custom confirmation dialog")
    expect("window.confirm" not in js, "app.js avoids native browser confirm")
    expect("innerHTML" not in js, "app.js avoids innerHTML")

    response = client.request("GET", "/assets/app.css")
    expect_status(response, 200, "app.css")
    expect(".confirm-dialog" in response.body.decode("utf-8"), "app.css styles confirmation dialog")


def check_unauthenticated_api():
    client = Client()
    response = client.request("GET", "/api/images")
    expect_status(response, 401, "unauthenticated image list")
    expect(
        response.header("WWW-Authenticate") == "Bearer",
        "unauthenticated list advertises Bearer",
    )
    expect(
        response.header("Cache-Control") == "private, no-store",
        "API error responses are private no-store",
    )
    expect(b"\"items\"" not in response.body, "unauthenticated list leaks data")

    response = create_upload(client)
    expect_status(response, 401, "unauthenticated upload")

    response = client.request(
        "POST",
        "/api/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
    )
    expect_status(response, 401, "unauthenticated canonical upload")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "canonical upload error is private no-store",
    )

    response = client.request(
        "GET", "/api/thumbnail?path=2026%2F12%2F18%2Fmissing.png"
    )
    expect_status(response, 401, "unauthenticated thumbnail")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "thumbnail error is private no-store",
    )

    response = client.request("DELETE", "/api/images/nope.png")
    expect_status(response, 401, "unauthenticated delete")

    response = client.request("GET", "/api/v2/images")
    expect_status(response, 401, "unauthenticated v2 list")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "v2 API error is private no-store",
    )
    for uri in [
        "/api/images",
        "/api/v2/images?page=1&page_size=24",
        "/api/v2/images/resolve?path=img%2Fmissing.png",
    ]:
        response = client.request(
            "GET", uri, auth="Bearer legacy-static-token"
        )
        expect_status(response, 401, f"static token rejected on {uri}")
        expect(
            response.header("WWW-Authenticate") == "Bearer",
            f"static token rejection advertises Bearer on {uri}",
        )
    response = client.request("GET", "/api/v2/images/0123456789abcdef0123456789abcdef/thumbnail")
    expect_status(response, 401, "unauthenticated v2 thumbnail")
    response = client.request(
        "POST", "/api/v2/images", b"not-an-image", headers={"Content-Type": "image/png"}
    )
    expect_status(response, 401, "unauthenticated v2 upload")
    response = client.request("GET", "/i/0123456789abcdef0123456789abcdef")
    expect_status(response, 404, "unknown public /i id returns 404")
    response = client.request(
        "GET", "/i/0123456789abcdef0123456789abcdef.webp"
    )
    expect_status(response, 404, "unknown public suffixed /i id returns 404")


def check_login_and_forced_change():
    client = Client()
    response = login(client, "admin", "")
    expect_status(response, 200, "initial empty-password login")
    set_cookie = response.header("Set-Cookie")
    expect("img_server_session=" in set_cookie, "login sets session cookie")
    expect("HttpOnly" in set_cookie, "session cookie HttpOnly")
    expect("SameSite=Strict" in set_cookie, "session cookie SameSite=Strict")
    expect("Max-Age=86400" in set_cookie, "session cookie max age")
    expect("; Secure" not in set_cookie, "session cookie not Secure by default")
    info = response.json()
    expect(info["username"] == "admin", "login username")
    expect(info["must_change_password"] is True, "initial must change password")
    csrf = info["csrf_token"]
    expect(bool(csrf), "login returns csrf token")
    old_cookie = client.cookie

    response = client.request("GET", "/api/session")
    expect_status(response, 200, "session info after login")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "session info is private no-store",
    )
    expect(
        response.json()["must_change_password"] is True,
        "session reports must change password",
    )

    response = client.request("GET", "/api/images")
    expect_status(response, 403, "must-change session blocked from list")
    expect(
        response.json().get("error") == "password_change_required",
        "must-change list error body",
    )

    response = create_upload(client, cookie_csrf=csrf)
    expect_status(response, 403, "must-change session blocked from upload")
    expect(
        response.json().get("error") == "password_change_required",
        "must-change upload error body",
    )

    response = client.request(
        "POST",
        "/api/session/password",
        {"current_password": "", "new_password": "newpass123"},
    )
    expect_status(response, 403, "password change without CSRF")

    response = client.request(
        "POST",
        "/api/session/password",
        {"current_password": "", "new_password": "newpass123"},
        csrf="wrong-csrf",
    )
    expect_status(response, 403, "password change with wrong CSRF")

    response = client.request(
        "POST",
        "/api/session/password",
        {"current_password": "", "new_password": "short"},
        csrf=csrf,
    )
    expect_status(response, 400, "password change rejects short password")

    response = client.request(
        "POST",
        "/api/session/password",
        {"current_password": "wrong", "new_password": "newpass123"},
        csrf=csrf,
    )
    expect_status(response, 400, "password change rejects wrong current password")
    expect(
        response.json().get("error") == "current_password_incorrect",
        "wrong current password error body",
    )

    response = client.request(
        "POST",
        "/api/session/password",
        {"current_password": "", "new_password": "newpass123"},
        csrf=csrf,
    )
    expect_status(response, 200, "password change succeeds")
    info = response.json()
    expect(info["must_change_password"] is False, "changed password clears flag")
    expect(info["csrf_token"] != csrf, "password change rotates CSRF token")
    expect(client.cookie != old_cookie, "password change rotates session cookie")
    new_csrf = info["csrf_token"]

    response = client.request(
        "GET", "/api/session", cookie_override=old_cookie, update_cookie=False
    )
    expect_status(response, 401, "old session invalid after password change")

    response = client.request("GET", "/api/session")
    expect_status(response, 200, "new session works after password change")
    expect(
        response.json()["must_change_password"] is False,
        "new session cleared must-change flag",
    )
    return client, new_csrf


def check_legacy_cookie_compatibility_and_images(client, csrf):
    # 旧上传接口不再接受静态 token 或 API Key Bearer，只允许管理员会话 Cookie
    anonymous = Client()
    response = create_upload(anonymous)
    expect_status(response, 401, "legacy upload requires authentication")

    response = anonymous.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
        auth="Bearer legacy-static-token",
    )
    expect_status(response, 401, "legacy upload rejects non-API-key Bearer")

    response = create_upload(client, cookie_csrf=csrf)
    expect_status(response, 200, "cookie upload with CSRF succeeds")
    uri1 = response.json()["uri"]
    rel1 = uri1[len("/uploads/"):]

    response = client.request("GET", uri1)
    expect_status(response, 200, "read legacy uploaded image")
    expect(response.header("Content-Type") == "image/png", "image content type")
    expect(response.header("X-Content-Type-Options") == "nosniff", "image nosniff")
    expect(
        response.header("Cache-Control") == "public, max-age=86400, immutable",
        "legacy /uploads cache headers",
    )

    response = client.request("GET", "/api/images")
    expect_status(response, 200, "Cookie session image list")
    items = response.json()["items"]
    paths = [item["path"] for item in items]
    expect(rel1 in paths, "uploaded image listed via session")
    legacy_item = next(item for item in items if item["path"] == rel1)
    legacy_id = legacy_item.get("id", "")
    expect(bool(legacy_id), "legacy list exposes id mapping")
    expect(legacy_item.get("url") == f"/i/{legacy_id}", "legacy list exposes /i url")
    response = client.request("GET", f"/i/{legacy_id}")
    expect_status(response, 302, "legacy default /i redirects to .png")
    expect(
        response.header("Location") == f"/i/{legacy_id}.png",
        "/i legacy default redirect target",
    )
    expect(response.header("Cache-Control") == "no-store", "/i redirect no-store")
    expect(response.header("Vary") == "", "/i redirect has no Vary")
    response = client.request("GET", f"/i/{legacy_id}.png")
    expect_status(response, 200, "legacy upload accessible via /i/{id}.png")
    expect(response.header("Content-Type") == "image/png", "/i legacy content type")
    expect(
        response.header("Cache-Control") == "public, max-age=86400, immutable",
        "/i png cache headers",
    )
    expect(response.header("Vary") == "", "/i png has no Vary")
    response = client.request(
        "GET", f"/i/{legacy_id}", headers={"Accept": "image/webp"}
    )
    expect_status(response, 302, "legacy /i with Accept webp redirects")
    expect(
        response.header("Location") == f"/i/{legacy_id}.webp",
        "/i legacy webp redirect target",
    )
    response = client.request("GET", f"/i/{legacy_id}.webp")
    expect_status(response, 200, "legacy undecodable png webp falls back")
    expect(
        response.header("Content-Type") == "image/png",
        "legacy webp fallback keeps original MIME",
    )
    expect(response.header("Vary") == "", "/i webp fallback has no Vary")
    response = client.request(
        "GET", uri1, headers={"Accept": "image/webp"}
    )
    expect_status(response, 200, "legacy /uploads ignores Accept webp")
    expect(
        response.header("Content-Type") == "image/png",
        "legacy /uploads stays original type",
    )
    expect(response.header("Vary") == "", "legacy /uploads has no Vary Accept")

    response = client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/bmp;base64,AAAA"},
        csrf=csrf,
    )
    expect_status(response, 400, "unsupported image type rejected")

    response = client.request("GET", "/uploads/%2e%2e/Cargo.toml")
    expect_status(response, 404, "encoded traversal rejected")

    response = client.request("POST", "/api/images")
    expect_status(response, 405, "wrong method on images route")

    # Cookie upload/delete require CSRF
    response = client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
    )
    expect_status(response, 403, "cookie upload without CSRF rejected")

    response = create_upload(client, cookie_csrf=csrf)
    expect_status(response, 200, "cookie upload with CSRF succeeds")
    uri2 = response.json()["uri"]
    rel2 = uri2[len("/uploads/"):]

    response = client.request("DELETE", f"/api/images/{rel1}")
    expect_status(response, 403, "cookie delete without CSRF rejected")
    expect(client.request("GET", uri1).status == 200, "file kept after CSRF failure")

    response = client.request("DELETE", f"/api/images/{rel1}", csrf=csrf)
    expect_status(response, 204, "cookie delete with CSRF succeeds")
    expect_status(client.request("GET", uri1), 404, "deleted image gone")

    response = client.request(
        "GET", "/api/images", auth="Bearer wrong-token"
    )
    expect_status(response, 401, "Authorization header does not fall back to session")

    # 保留 uri2 供重启持久化检查
    return rel2


def check_pagination_thumbnails_and_webp(api_key):
    client = Client()
    response = login(client, "admin", "newpass123")
    expect_status(response, 200, "login for pagination checks")
    csrf = response.json()["csrf_token"]
    bearer = Client()

    uploaded = [upload_png(bearer, 2, 2, api_key) for _ in range(25)]
    large_id, large_url, large_path, large_raw = upload_png(bearer, 600, 400, api_key)

    response = bearer.request(
        "GET",
        "/api/v2/images?page=1&page_size=24",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "paged v2 image list")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "paged v2 image list is private no-store",
    )
    first = response.json()
    expect(first["page"] == 1, "paged v2 list page number")
    expect(first["page_size"] == 24, "paged v2 list page size")
    expect(len(first["items"]) == 24, "paged v2 list returns one page")
    expect(first["total"] >= 26, "paged v2 list total")
    expect(
        first["total_pages"] == (first["total"] + 23) // 24,
        "paged v2 list total pages",
    )
    new_dims = {entry[0]: (2, 2) for entry in uploaded}
    new_dims[large_id] = (600, 400)
    for item in first["items"]:
        expect(
            item.get("url") == "/i/" + item["id"],
            "v2 image item includes extensionless url",
        )
        expect(
            item.get("thumbnail_url")
            == "/api/v2/images/" + item["id"] + "/thumbnail",
            "v2 image item includes thumbnail_url",
        )
        expect(item.get("created_at", 0) > 0, "v2 item created_at")
        if item["id"] in new_dims:
            expect(item.get("content_type") == "image/png", "v2 item content_type")
            expect(
                (item.get("width"), item.get("height")) == new_dims[item["id"]],
                "v2 item dimensions",
            )
    page1_ids = {item["id"] for item in first["items"]}

    response = bearer.request(
        "GET",
        "/api/v2/images?page=2&page_size=24",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "second v2 image page")
    second = response.json()
    expect(
        len(second["items"]) == first["total"] - 24,
        "second v2 page contains remaining items",
    )
    expect(
        not page1_ids.intersection(item["id"] for item in second["items"]),
        "v2 pages do not repeat items",
    )

    response = bearer.request(
        "GET",
        "/api/v2/images?page=1&page_size=1000",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "v2 page size clamped")
    expect(response.json()["page_size"] == 100, "v2 page size upper bound is 100")

    response = bearer.request(
        "GET",
        f"/api/v2/images?page=1&page_size=24&q={quote(large_id, safe='')}",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "v2 search by id")
    searched = response.json()
    expect(searched["total"] == 1, "v2 id search returns one match")
    expect(searched["items"][0]["id"] == large_id, "v2 id search match")

    response = bearer.request(
        "GET",
        f"/api/v2/images?page=1&page_size=24&q={quote(large_path, safe='')}",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "v2 search by path")
    searched_path = response.json()
    expect(searched_path["total"] == 1, "v2 path search returns one match")
    expect(searched_path["items"][0]["id"] == large_id, "v2 path search match")
    expect(searched_path["items"][0]["path"] == large_path, "v2 item path field")

    response = bearer.request(
        "GET",
        "/api/v2/images?page=1&page_size=24&q=no-such-image-xyz",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 200, "empty v2 search result")
    expect(response.json()["total"] == 0, "v2 search without match returns zero")
    expect(response.json()["items"] == [], "v2 search without match has no items")

    # v2 thumbnails require auth and return JPEG; legacy thumbnail routes remain
    large_thumb = f"/api/v2/images/{large_id}/thumbnail"
    response = bearer.request("GET", large_thumb)
    expect_status(response, 401, "v2 thumbnail requires auth")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "v2 thumbnail auth error is private no-store",
    )
    response = bearer.request(
        "GET", large_thumb, auth=f"Bearer {api_key}"
    )
    expect_status(response, 200, "v2 thumbnail generated via bearer")
    expect(
        response.header("Content-Type") == "image/jpeg",
        "v2 thumbnail content type is image/jpeg",
    )
    expect(response.body[:2] == b"\xff\xd8", "v2 thumbnail is JPEG bytes")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "v2 thumbnail is private no-store",
    )
    response = client.request("GET", large_thumb)
    expect_status(response, 200, "v2 thumbnail served via session cookie")

    large_thumb_legacy = f"/api/thumbnail?path={quote(large_path, safe='')}"
    response = client.request("GET", large_thumb_legacy)
    expect_status(response, 200, "legacy path thumbnail still works with cookie")
    response = bearer.request(
        "GET", large_thumb_legacy, auth=f"Bearer {api_key}"
    )
    expect_status(response, 401, "legacy thumbnail rejects API key Bearer")
    response = bearer.request(
        "GET", f"/thumbnail?path={quote(large_path, safe='')}"
    )
    expect_status(response, 307, "legacy thumbnail redirects")
    expect(
        response.header("Location") == large_thumb_legacy,
        "legacy thumbnail redirect target",
    )
    response = bearer.request(
        "GET", f"/thumbnails/{large_path}", auth=f"Bearer {api_key}"
    )
    expect_status(response, 404, "removed plural thumbnail route is 404")

    # /i/{id} without suffix returns 302 to a cacheable suffixed URL
    for accept in [None, "*/*", "image/webp;q=0", "image/png,image/*;q=0.8"]:
        headers = {"Accept": accept} if accept else None
        response = client.request("GET", large_url, headers=headers)
        expect_status(response, 302, f"/i redirect without webp Accept {accept}")
        expect(
            response.header("Location") == large_url + ".png",
            f"/i Accept {accept} redirects to png",
        )
        expect(
            response.header("Cache-Control") == "no-store",
            f"/i Accept {accept} redirect no-store",
        )
        expect(
            response.header("Vary") == "",
            f"/i Accept {accept} redirect has no Vary",
        )

    for accept in ["image/webp", "image/avif,image/webp,*/*;q=0.8"]:
        response = client.request("GET", large_url, headers={"Accept": accept})
        expect_status(response, 302, f"/i with Accept {accept} redirects to webp")
        expect(
            response.header("Location") == large_url + ".webp",
            f"/i Accept {accept} webp redirect target",
        )
        expect(
            response.header("Cache-Control") == "no-store",
            f"/i Accept {accept} webp redirect no-store",
        )
        expect(
            response.header("Vary") == "",
            f"/i Accept {accept} webp redirect has no Vary",
        )

    response = client.request("GET", large_url + ".webp")
    expect_status(response, 200, "public /i/{id}.webp")
    expect(response.header("Content-Type") == "image/webp", "/i/webp content type")
    expect(
        response.body[:4] == b"RIFF" and response.body[8:12] == b"WEBP",
        "/i/webp bytes",
    )
    expect(
        response.header("Cache-Control") == "public, max-age=86400, immutable",
        "/i/webp cache headers",
    )
    expect(response.header("Vary") == "", "/i/webp has no Vary")
    expect(
        response.header("Content-Length") == str(len(response.body)),
        "/i/webp content length",
    )

    response = client.request(
        "GET", large_url + ".png", headers={"Accept": "image/webp"}
    )
    expect_status(response, 200, "public /i/{id}.png")
    expect(response.header("Content-Type") == "image/png", "/i/png content type")
    expect(response.body == large_raw, "/i/png original bytes")
    expect(
        response.header("Cache-Control") == "public, max-age=86400, immutable",
        "/i/png cache headers",
    )
    expect(response.header("Vary") == "", "/i/png has no Vary")

    for suffix in ["gif", "bmp"]:
        response = client.request("GET", large_url + "." + suffix)
        expect_status(response, 404, f"/i mismatched suffix {suffix} is 404")

    # Legacy /uploads is original-only, even with Accept: image/webp
    response = client.request(
        "GET", f"/uploads/{large_path}", headers={"Accept": "image/webp"}
    )
    expect_status(response, 200, "legacy /uploads with Accept webp")
    expect(
        response.header("Content-Type") == "image/png",
        "legacy /uploads stays original type",
    )
    expect(response.header("Vary") == "", "legacy /uploads has no Vary")
    expect(
        response.header("Cache-Control") == "public, max-age=86400, immutable",
        "legacy /uploads cache headers",
    )
    expect(response.body == large_raw, "legacy /uploads original bytes")

    # Cookie-authenticated v2 upload/delete require CSRF
    response = client.request(
        "POST", "/api/v2/images", make_png(2, 2), headers={"Content-Type": "image/png"}
    )
    expect_status(response, 403, "v2 cookie upload without CSRF rejected")
    response = client.request(
        "POST",
        "/api/v2/images",
        make_png(2, 2),
        headers={"Content-Type": "image/png"},
        csrf=csrf,
    )
    expect_status(response, 201, "v2 cookie upload with CSRF succeeds")
    cookie_id = response.json()["id"]
    response = client.request("DELETE", f"/api/v2/images/{cookie_id}", csrf=csrf)
    expect_status(response, 204, "v2 cookie delete with CSRF succeeds")

    # Deleting a v2 image removes DB row, file, thumbnail and cache
    removed_id, removed_url, removed_path, _ = uploaded[0]
    removed_thumb = f"/api/v2/images/{removed_id}/thumbnail"
    response = bearer.request(
        "GET", removed_thumb, auth=f"Bearer {api_key}"
    )
    expect_status(response, 200, "v2 thumbnail before delete")
    response = bearer.request(
        "DELETE",
        f"/api/v2/images/{removed_id}",
        auth=f"Bearer {api_key}",
    )
    expect_status(response, 204, "delete v2 image")
    response = bearer.request(
        "GET", removed_thumb, auth=f"Bearer {api_key}"
    )
    expect_status(response, 404, "deleted v2 image thumbnail gone")
    response = client.request("GET", removed_url)
    expect_status(response, 404, "deleted v2 image /i gone")
    response = client.request("GET", f"/uploads/{removed_path}")
    expect_status(response, 404, "deleted image legacy path gone")

    return client, large_id, large_path

def check_login_after_password_change_and_logout():
    anonymous = Client()
    response = login(anonymous, "admin", "")
    expect_status(response, 401, "empty password rejected after change")

    response = login(anonymous, "admin", "wrongpass")
    expect_status(response, 401, "wrong password rejected")

    session = Client()
    response = login(session, "admin", "newpass123")
    expect_status(response, 200, "login with new password")
    info = response.json()
    expect(info["must_change_password"] is False, "new password login not forced")
    csrf = info["csrf_token"]
    old_cookie = session.cookie

    response = session.request("DELETE", "/api/session")
    expect_status(response, 403, "logout without CSRF rejected")

    response = session.request("DELETE", "/api/session", csrf=csrf)
    expect_status(response, 204, "logout succeeds")
    expect("Max-Age=0" in response.header("Set-Cookie"), "logout clears cookie")

    response = session.request(
        "GET", "/api/session", cookie_override=old_cookie, update_cookie=False
    )
    expect_status(response, 401, "logged-out session rejected")


def check_api_key_management():
    client = Client()
    response = login(client, "admin", "newpass123")
    expect_status(response, 200, "login for API key management")
    csrf = response.json()["csrf_token"]

    bearer = Client()
    response = bearer.request(
        "GET", "/api/v2/api-keys", auth="Bearer legacy-static-token"
    )
    expect_status(response, 401, "non-API-key Bearer cannot manage API keys")

    response = client.request("GET", "/api/v2/api-keys")
    expect_status(response, 200, "list API keys")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "API key management is private no-store",
    )
    before_ids = {item["id"] for item in response.json()["items"]}

    response = client.request(
        "POST",
        "/api/v2/api-keys",
        {"name": "e2e-key", "expires_in_days": 90},
    )
    expect_status(response, 403, "API key create requires CSRF")

    response = client.request(
        "POST",
        "/api/v2/api-keys",
        {"name": " e2e-key ", "expires_in_days": 90},
        csrf=csrf,
    )
    expect_status(response, 201, "create API key")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "API key create response is private no-store",
    )
    created = response.json()
    key = created["key"]
    item = created["item"]
    key_id = item["id"]
    expect(key.startswith("ris_") and len(key) == 68, "API key format")
    expect(item["name"] == "e2e-key", "API key name trimmed")
    expect(item["status"] == "active", "new API key active")
    expect(item["prefix"] == key[:12], "API key prefix stored")
    expect(
        item["expires_at"] == item["created_at"] + 90 * 86400,
        "API key 90 day expiry",
    )
    expect(item["last_used_at"] is None, "new API key never used")

    response = client.request("GET", "/api/v2/api-keys")
    expect_status(response, 200, "list API keys after create")
    entry = next(i for i in response.json()["items"] if i["id"] == key_id)
    expect("key" not in entry and "key_hash" not in entry, "API key list hides secrets")
    expect(entry["prefix"] == item["prefix"], "API key list prefix")

    key_client = Client()
    png = make_png(2, 2)
    response = key_client.request(
        "POST",
        "/api/v2/images",
        png,
        headers={"Content-Type": "image/png"},
        auth=f"Bearer {key}",
    )
    expect_status(response, 201, "API key can upload v2 image")
    uploaded_id = response.json()["id"]
    response = key_client.request(
        "GET", "/api/v2/images?page=1&page_size=24", auth=f"Bearer {key}"
    )
    expect_status(response, 200, "API key can list v2 images")
    response = key_client.request(
        "DELETE", f"/api/v2/images/{uploaded_id}", auth=f"Bearer {key}"
    )
    expect_status(response, 204, "API key can delete v2 image")

    response = key_client.request(
        "GET", "/api/v2/api-keys", auth=f"Bearer {key}"
    )
    expect_status(response, 401, "API key cannot manage API keys")
    for method, path, body in [
        ("GET", "/api/images", None),
        ("DELETE", "/api/images/missing.png", None),
        ("GET", "/api/thumbnail?path=missing.png", None),
        ("POST", "/api/upload", {"base64_img": "data:image/png;base64,AAAA"}),
        ("POST", "/upload", {"base64_img": "data:image/png;base64,AAAA"}),
    ]:
        response = key_client.request(method, path, body, auth=f"Bearer {key}")
        expect_status(response, 401, f"API key rejected on legacy {method} {path}")
        expect(
            response.header("WWW-Authenticate") == "Bearer",
            f"legacy API key rejection advertises Bearer for {path}",
        )

    response = client.request("GET", "/api/v2/api-keys")
    updated = next(i for i in response.json()["items"] if i["id"] == key_id)
    expect(updated["last_used_at"] is not None, "API key last_used_at updated")

    extra_ids = []
    for label, days, expected in [
        ("never", None, None),
        ("custom7", 7, 7 * 86400),
        ("d180", 180, 180 * 86400),
        ("d360", 360, 360 * 86400),
    ]:
        response = client.request(
            "POST",
            "/api/v2/api-keys",
            {"name": f"e2e-{label}", "expires_in_days": days},
            csrf=csrf,
        )
        expect_status(response, 201, f"create API key {label}")
        extra = response.json()["item"]
        extra_ids.append(extra["id"])
        if expected is None:
            expect(extra["expires_at"] is None, "never-expiring API key")
        else:
            expect(
                extra["expires_at"] == extra["created_at"] + expected,
                f"API key {label} expiry",
            )

    for bad in [
        {"name": "bad"},
        {"name": "", "expires_in_days": 90},
        {"name": "bad", "expires_in_days": 0},
        {"name": "bad", "expires_in_days": 3651},
        {"name": "bad", "expires_in_days": 7, "extra": 1},
    ]:
        response = client.request("POST", "/api/v2/api-keys", bad, csrf=csrf)
        expect_status(response, 400, f"invalid API key create rejected: {bad}")
        expect(
            response.header("Cache-Control") == "private, no-store",
            "invalid API key create is private no-store",
        )

    for extra_id in extra_ids:
        response = client.request(
            "DELETE", f"/api/v2/api-keys/{extra_id}", csrf=csrf
        )
        expect_status(response, 204, "delete extra API key")

    response = client.request(
        "POST", "/api/v2/api-keys", {"name": "e2e-revoke", "expires_in_days": None}, csrf=csrf
    )
    expect_status(response, 201, "create API key to revoke")
    revoke_created = response.json()
    revoke_key = revoke_created["key"]
    revoke_id = revoke_created["item"]["id"]
    response = client.request("POST", f"/api/v2/api-keys/{revoke_id}/revoke")
    expect_status(response, 403, "API key revoke requires CSRF")
    response = client.request(
        "POST", f"/api/v2/api-keys/{revoke_id}/revoke", csrf=csrf
    )
    expect_status(response, 200, "revoke API key")
    expect(response.json()["status"] == "revoked", "revoked API key status")
    response = key_client.request(
        "GET", "/api/v2/images?page=1&page_size=24", auth=f"Bearer {revoke_key}"
    )
    expect_status(response, 401, "revoked API key rejected")
    expect(
        response.header("WWW-Authenticate") == "Bearer",
        "revoked API key advertises Bearer",
    )
    response = client.request(
        "POST", f"/api/v2/api-keys/{revoke_id}/revoke", csrf=csrf
    )
    expect_status(response, 200, "revoke API key idempotent")
    expect(response.json()["status"] == "revoked", "revoke remains revoked")
    response = client.request(
        "DELETE", f"/api/v2/api-keys/{revoke_id}", csrf=csrf
    )
    expect_status(response, 204, "delete revoked API key")
    response = client.request(
        "DELETE", f"/api/v2/api-keys/{revoke_id}", csrf=csrf
    )
    expect_status(response, 404, "delete missing API key is 404")
    response = client.request(
        "POST", "/api/v2/api-keys/0123456789abcdef0123456789abcdef/revoke", csrf=csrf
    )
    expect_status(response, 404, "revoke missing API key is 404")
    return key_id, key


def check_legacy_path_resolver(workdir, image_id, image_path, api_key):
    db_path = Path(workdir) / "data" / "images.db"
    with sqlite3.connect(str(db_path), timeout=5) as conn:
        conn.execute(
            "INSERT OR REPLACE INTO legacy_image_aliases(legacy_path, image_id) VALUES (?, ?)",
            (LEGACY_ALIAS_PATH, image_id),
        )
        conn.commit()

    client = Client()
    canonical_query = f"/api/v2/images/resolve?path={quote(image_path, safe='')}"
    response = client.request("GET", canonical_query)
    expect_status(response, 401, "legacy resolver requires auth")
    expect(
        response.header("WWW-Authenticate") == "Bearer",
        "legacy resolver auth error advertises Bearer",
    )
    expect(
        response.header("Cache-Control") == "private, no-store",
        "legacy resolver auth error is private no-store",
    )
    expect(
        image_id.encode() not in response.body,
        "unauthenticated legacy resolver does not leak data",
    )

    response = client.request("GET", canonical_query, auth="Bearer wrong-token")
    expect_status(response, 401, "legacy resolver rejects wrong token")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "legacy resolver wrong token is private no-store",
    )

    response = client.request("GET", canonical_query, auth=f"Bearer {api_key}")
    expect_status(response, 200, "legacy resolver resolves canonical path")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "legacy resolver success is private no-store",
    )
    expect(
        response.header("Content-Type") == "application/json",
        "legacy resolver returns JSON",
    )
    payload = response.json()
    expect(payload["legacy_path"] == image_path, "resolver legacy_path")
    expect(payload["legacy_uri"] == "/uploads/" + image_path, "resolver legacy_uri")
    expect(payload["path"] == image_path, "resolver canonical path")
    expect(payload["id"] == image_id, "resolver id")
    expect(payload["url"] == "/i/" + image_id, "resolver url")
    expect(payload["content_type"] == "image/png", "resolver content_type")
    expect(
        payload["urls"]
        == {"png": f"/i/{image_id}.png", "webp": f"/i/{image_id}.webp"},
        "resolver suffixed URLs",
    )

    for raw_path in [
        "/uploads/" + image_path,
        "uploads/" + image_path,
        "https://pic.feilewu.cn/uploads/" + image_path,
    ]:
        response = client.request(
            "GET",
            f"/api/v2/images/resolve?path={quote(raw_path, safe='')}",
            auth=f"Bearer {api_key}",
        )
        expect_status(response, 200, f"legacy resolver accepts {raw_path}")
        expect(response.json()["id"] == image_id, f"legacy resolver normalized {raw_path}")
        expect(
            response.json()["legacy_path"] == image_path,
            f"legacy resolver legacy_path normalized {raw_path}",
        )

    alias_query = f"/api/v2/images/resolve?path={quote(LEGACY_ALIAS_PATH, safe='')}"
    response = client.request("GET", alias_query, auth=f"Bearer {api_key}")
    expect_status(response, 200, "legacy resolver accepts API key")
    aliased = response.json()
    expect(aliased["legacy_path"] == LEGACY_ALIAS_PATH, "resolver alias legacy_path")
    expect(
        aliased["legacy_uri"] == "/uploads/" + LEGACY_ALIAS_PATH,
        "resolver alias legacy_uri",
    )
    expect(aliased["path"] == image_path, "resolver alias canonical path")
    expect(aliased["id"] == image_id, "resolver alias maps to image id")
    expect(aliased["url"] == "/i/" + image_id, "resolver alias maps to new url")
    expect(
        aliased["urls"]
        == {"png": f"/i/{image_id}.png", "webp": f"/i/{image_id}.webp"},
        "resolver alias suffixed URLs",
    )

    session = Client()
    response = login(session, "admin", "newpass123")
    expect_status(response, 200, "login for legacy resolver session check")
    response = session.request("GET", alias_query)
    expect_status(response, 200, "legacy resolver accepts session cookie")

    for uri, expected, label in [
        ("/api/v2/images/resolve", 400, "missing legacy resolver path"),
        (
            f"/api/v2/images/resolve?path={quote('../Cargo.toml', safe='')}",
            400,
            "traversal legacy resolver path",
        ),
        (
            f"/api/v2/images/resolve?path={quote('/other/foo.png', safe='')}",
            400,
            "non-uploads legacy resolver path",
        ),
        (
            f"/api/v2/images/resolve?path={quote('img/missing.image', safe='')}",
            404,
            "unindexed legacy resolver path",
        ),
    ]:
        response = session.request("GET", uri)
        expect_status(response, expected, label)
        expect(
            response.header("Cache-Control") == "private, no-store",
            f"{label} is private no-store",
        )

    response = session.request(
        "GET",
        f"/api/v2/images/resolve?path={quote('img/orphan.image', safe='')}",
    )
    expect_status(response, 404, "alias lookup fails without matching image")

    temp_client = Client()
    temp_id, _, _, _ = upload_png(temp_client, 2, 2, api_key)
    deleted_alias = "img/legacy-delete.image"
    with sqlite3.connect(str(db_path), timeout=5) as conn:
        conn.execute(
            "INSERT OR REPLACE INTO legacy_image_aliases(legacy_path, image_id) VALUES (?, ?)",
            (deleted_alias, temp_id),
        )
        conn.commit()
    deleted_query = f"/api/v2/images/resolve?path={quote(deleted_alias, safe='')}"
    response = temp_client.request(
        "GET", deleted_query, auth=f"Bearer {api_key}"
    )
    expect_status(response, 200, "alias resolves before image delete")
    response = temp_client.request(
        "DELETE", f"/api/v2/images/{temp_id}", auth=f"Bearer {api_key}"
    )
    expect_status(response, 204, "delete image for alias cleanup check")
    response = temp_client.request(
        "GET", deleted_query, auth=f"Bearer {api_key}"
    )
    expect_status(response, 404, "alias lookup fails after image delete")


def check_login_rate_limit():
    client = Client()
    for attempt in range(10):
        response = login(client, "admin", "wrongpass")
        expect_status(response, 401, f"login failure {attempt + 1}")
    response = login(client, "admin", "wrongpass")
    expect_status(response, 429, "login rate limited after 10 failures")
    expect(bool(response.header("Retry-After")), "rate limit sets Retry-After")


def check_restart_persistence(
    binary,
    workdir,
    auth_file,
    retained_rel,
    persisted_id,
    persisted_path,
    persisted_api_key_id,
    persisted_api_key,
):
    expect(
        (workdir / "data" / "images.db").is_file(),
        "sqlite index persisted under data/",
    )
    expect(
        any((workdir / "data" / "thumbnails").rglob("*.jpg")),
        "thumbnail cache stored under data/thumbnails",
    )
    expect(
        any((workdir / "data" / "webp").rglob("*.webp")),
        "webp cache stored under data/webp",
    )
    expect(
        (workdir / "data" / "api_keys.json").is_file(),
        "api key state stored under data/api_keys.json",
    )
    server = Server(binary, workdir, auth_file)
    try:
        server.wait_ready()
        anonymous = Client()
        response = login(anonymous, "admin", "")
        expect_status(response, 401, "empty password still rejected after restart")

        session = Client()
        response = login(session, "admin", "newpass123")
        expect_status(response, 200, "new password survives restart")
        expect(
            response.json()["must_change_password"] is False,
            "restart does not re-force password change",
        )
        response = session.request("GET", "/api/images")
        expect_status(response, 200, "legacy image list after restart")
        payload = response.json()
        paths = [item["path"] for item in payload["items"]]
        expect(retained_rel in paths, "uploaded image survives restart")
        expect("total" in payload, "legacy list exposes pagination metadata")
        expect(
            session.request("GET", f"/uploads/{retained_rel}").status == 200,
            "retained legacy image readable after restart",
        )

        response = session.request(
            "GET",
            f"/api/v2/images?page=1&page_size=24&q={quote(persisted_id, safe='')}",
        )
        expect_status(response, 200, "v2 image search after restart")
        searched = response.json()
        expect(
            searched["total"] == 1
            and searched["items"][0]["id"] == persisted_id
            and searched["items"][0]["path"] == persisted_path,
            "v2 sqlite index survives restart",
        )
        response = session.request(
            "GET",
            f"/api/v2/images/resolve?path={quote(persisted_path, safe='')}",
        )
        expect_status(response, 200, "legacy resolver canonical path after restart")
        payload = response.json()
        expect(
            payload["id"] == persisted_id
            and payload["path"] == persisted_path
            and payload["url"] == f"/i/{persisted_id}",
            "legacy resolver canonical mapping survives restart",
        )
        response = session.request(
            "GET",
            f"/api/v2/images/resolve?path={quote(LEGACY_ALIAS_PATH, safe='')}",
        )
        expect_status(response, 200, "legacy resolver alias after restart")
        payload = response.json()
        expect(
            payload["id"] == persisted_id
            and payload["path"] == persisted_path
            and payload["legacy_path"] == LEGACY_ALIAS_PATH,
            "legacy resolver alias survives restart",
        )
        response = session.request(
            "GET", f"/api/v2/images/{persisted_id}/thumbnail"
        )
        expect_status(response, 200, "v2 thumbnail available after restart")
        response = session.request(
            "GET", f"/i/{persisted_id}", headers={"Accept": "image/webp"}
        )
        expect_status(response, 302, "v2 /i redirect after restart")
        expect(
            response.header("Location") == f"/i/{persisted_id}.webp",
            "v2 /i webp redirect target after restart",
        )
        expect(
            response.header("Cache-Control") == "no-store",
            "v2 /i redirect no-store after restart",
        )
        response = session.request("GET", f"/i/{persisted_id}.webp")
        expect_status(response, 200, "v2 /i webp after restart")
        expect(
            response.header("Content-Type") == "image/webp",
            "v2 webp cache survives restart",
        )
        expect(response.header("Vary") == "", "v2 /i webp has no Vary")
        response = session.request("GET", f"/i/{persisted_id}")
        expect_status(response, 302, "v2 /i original redirect after restart")
        expect(
            response.header("Location") == f"/i/{persisted_id}.png",
            "v2 /i png redirect target after restart",
        )
        response = session.request("GET", f"/i/{persisted_id}.png")
        expect_status(response, 200, "v2 /i png after restart")
        expect(
            response.header("Content-Type") == "image/png",
            "v2 original content type after restart",
        )
        response = session.request("GET", "/api/v2/api-keys")
        expect_status(response, 200, "API key list after restart")
        api_key_item = next(
            item
            for item in response.json()["items"]
            if item["id"] == persisted_api_key_id
        )
        expect(api_key_item["status"] == "active", "API key status survives restart")
        expect(
            api_key_item["last_used_at"] is not None,
            "API key last_used_at survives restart",
        )
        key_client = Client()
        response = key_client.request(
            "GET",
            "/api/v2/images?page=1&page_size=24",
            auth=f"Bearer {persisted_api_key}",
        )
        expect_status(response, 200, "API key authenticates after restart")
        response = key_client.request(
            "GET",
            f"/api/v2/images/resolve?path={quote(persisted_path, safe='')}",
            auth=f"Bearer {persisted_api_key}",
        )
        expect_status(response, 200, "API key authenticates legacy resolver after restart")
        response = key_client.request(
            "GET", "/api/images", auth=f"Bearer {persisted_api_key}"
        )
        expect_status(response, 401, "API key still rejected on legacy list after restart")
        response = key_client.request(
            "POST",
            "/upload",
            {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
            auth=f"Bearer {persisted_api_key}",
        )
        expect_status(response, 401, "API key still rejected on legacy upload after restart")
    finally:
        server.stop()

def check_corrupt_state_fails_fast(binary):
    with tempfile.TemporaryDirectory(prefix="img-server-e2e-bad-") as tmp:
        workdir = Path(tmp)
        (workdir / "data").mkdir()
        auth_file = workdir / "data" / "auth.json"
        auth_file.write_text("{not-json", encoding="utf-8")
        env = os.environ.copy()
        env["RUST_IMG_SERVER_AUTH_FILE"] = str(auth_file)
        result = subprocess.run(
            [str(binary)],
            cwd=str(workdir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=5,
        )
        expect(result.returncode != 0, "corrupt auth state causes startup failure")
        expect(
            b"auth state" in result.stdout.lower() or b"json" in result.stdout.lower(),
            "corrupt auth state logs an error",
        )


def main():
    parser = argparse.ArgumentParser(description="rust-img-server end-to-end tests")
    parser.add_argument(
        "--build",
        action="store_true",
        help="build target/debug/img-server with cargo before testing",
    )
    parser.add_argument(
        "--binary",
        default="",
        help="path to img-server binary (default: repo target/debug/img-server)",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    if args.build:
        subprocess.run(
            ["cargo", "build", "--bin", "img-server"],
            cwd=str(repo_root),
            check=True,
        )
    binary = Path(args.binary) if args.binary else repo_root / "target" / "debug" / "img-server"
    if not binary.is_file():
        print(f"binary not found: {binary} (run with --build or build first)", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory(prefix="img-server-e2e-") as tmp:
        workdir = Path(tmp)
        (workdir / "uploads").mkdir()
        (workdir / "data").mkdir()
        auth_file = workdir / "data" / "auth.json"
        server = Server(binary, workdir, auth_file)
        try:
            server.wait_ready()
            check_static_and_health()
            check_unauthenticated_api()
            client, csrf = check_login_and_forced_change()
            retained_rel = check_legacy_cookie_compatibility_and_images(client, csrf)
            check_login_after_password_change_and_logout()
            persisted_api_key_id, persisted_api_key = check_api_key_management()
            _session, persisted_id, persisted_path = check_pagination_thumbnails_and_webp(
                persisted_api_key
            )
            check_legacy_path_resolver(
                workdir, persisted_id, persisted_path, persisted_api_key
            )
            check_login_rate_limit()
        except Exception:
            print("server log:\n" + server.logs(), file=sys.stderr)
            raise
        finally:
            server.stop()
        check_restart_persistence(
            binary,
            workdir,
            auth_file,
            retained_rel,
            persisted_id,
            persisted_path,
            persisted_api_key_id,
            persisted_api_key,
        )
        check_corrupt_state_fails_fast(binary)

    print(f"e2e tests passed ({CHECK_COUNT} assertions)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
