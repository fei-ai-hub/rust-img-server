#!/usr/bin/env python3
"""End-to-end tests for rust-img-server using a real process and HTTP requests.

Covers health checks, embedded web UI/static assets, account login/forced password
change/session/CSRF/logout flows, Bearer UPLOAD_TOKEN compatibility, upload/list/
delete image behavior, SQLite pagination/search, server-side thumbnails, WebP
content negotiation on original images, persistence across restart, login rate
limiting and fail-fast startup on a corrupted auth state file.
"""

import argparse
import base64
import json
import os
import shutil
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
UPLOAD_TOKEN = "e2e-secret"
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
        env["UPLOAD_TOKEN"] = UPLOAD_TOKEN
        env["RUST_IMG_SERVER_AUTH_FILE"] = str(self.auth_file)
        env.pop("UPLOAD_TOKEN_FILE", None)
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


def create_upload(client, token=None, cookie_csrf=None):
    body = {"base64_img": "data:image/png;base64,iVBORw0KGgo="}
    auth = f"Bearer {token}" if token else None
    return client.request(
        "POST", "/upload", body, auth=auth, csrf=cookie_csrf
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


def upload_png(client, width, height):
    raw = make_png(width, height)
    data_url = "data:image/png;base64," + base64.b64encode(raw).decode("ascii")
    response = client.request(
        "POST",
        "/api/upload",
        {"base64_img": data_url},
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, f"upload {width}x{height} png")
    uri = response.json()["uri"]
    return uri[len("/uploads/"):], raw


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
    expect("UPLOAD_TOKEN" not in html, "index must not ask for static token")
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
    expect("UPLOAD_TOKEN" not in js, "app.js must not reference static token")
    expect("/api/thumbnail?path=" in js, "app.js uses canonical thumbnail API URL")
    expect("item.thumbnail_uri" in js, "app.js prefers thumbnail_uri")
    expect("function loadSession(" in js, "app.js defines session bootstrap")
    expect("loadSession();" in js, "app.js invokes session bootstrap on load")
    expect("page_size" in js, "app.js sends pagination parameters")
    expect('id="pagination"' in html, "index contains pagination controls")

    response = client.request("GET", "/assets/app.css")
    expect_status(response, 200, "app.css")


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


def check_bearer_compatibility_and_images(client, csrf):
    bearer_client = Client()
    response = create_upload(bearer_client, token=UPLOAD_TOKEN)
    expect_status(response, 200, "Bearer upload while account must-change/changed")
    uri1 = response.json()["uri"]
    rel1 = uri1[len("/uploads/"):]

    response = bearer_client.request("GET", uri1)
    expect_status(response, 200, "read uploaded image")
    expect(response.header("Content-Type") == "image/png", "image content type")
    expect(response.header("X-Content-Type-Options") == "nosniff", "image nosniff")

    response = bearer_client.request(
        "GET", "/api/images", auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 200, "Bearer image list")
    paths = [item["path"] for item in response.json()["items"]]
    expect(rel1 in paths, "uploaded image listed via Bearer")

    response = bearer_client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/bmp;base64,AAAA"},
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 400, "unsupported image type rejected")

    response = bearer_client.request("GET", "/uploads/%2e%2e/Cargo.toml")
    expect_status(response, 404, "encoded traversal rejected")

    response = client.request("GET", "/api/images")
    expect_status(response, 200, "Cookie session image list")
    paths = [item["path"] for item in response.json()["items"]]
    expect(rel1 in paths, "uploaded image listed via session")

    response = client.request(
        "POST",
        "/api/images",
    )
    expect_status(response, 405, "wrong method on images route")

    # Cookie upload requires CSRF
    response = client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
    )
    expect_status(response, 403, "cookie upload without CSRF rejected")

    response = client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
        csrf=csrf,
    )
    expect_status(response, 200, "cookie upload with CSRF succeeds")
    uri2 = response.json()["uri"]
    rel2 = uri2[len("/uploads/"):]

    # Cookie delete requires CSRF
    response = client.request("DELETE", f"/api/images/{rel1}")
    expect_status(response, 403, "cookie delete without CSRF rejected")
    expect(bearer_client.request("GET", uri1).status == 200, "file kept after CSRF failure")

    response = client.request(
        "DELETE", f"/api/images/{rel1}", csrf=csrf
    )
    expect_status(response, 204, "cookie delete with CSRF succeeds")
    expect_status(bearer_client.request("GET", uri1), 404, "deleted image gone")

    # Bearer token still works after password is set (upload + delete a temp file)
    response = bearer_client.request(
        "POST",
        "/upload",
        {"base64_img": "data:image/png;base64,iVBORw0KGgo="},
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "Bearer upload after password set")
    rel3 = response.json()["uri"][len("/uploads/"):]
    response = bearer_client.request(
        "DELETE", f"/api/images/{rel3}", auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 204, "Bearer delete after password set")

    # Keep uri2 for persistence check after restart
    response = bearer_client.request(
        "GET", "/api/images", auth="Bearer wrong-token", cookie_override=None
    )
    expect_status(response, 401, "wrong Bearer token rejected")

    response = client.request(
        "GET", "/api/images", auth="Bearer wrong-token"
    )
    expect_status(response, 401, "Authorization header does not fall back to session")

    response = client.request(
        "GET", "/api/images", auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 200, "Bearer list still works with session cookie")

    return rel2


def check_pagination_thumbnails_and_webp():
    client = Client()
    response = login(client, "admin", "newpass123")
    expect_status(response, 200, "login for pagination checks")
    bearer = Client()

    paths = []
    for _ in range(25):
        rel, _raw = upload_png(bearer, 2, 2)
        paths.append(rel)
    large_rel, large_raw = upload_png(bearer, 600, 400)

    response = bearer.request(
        "GET",
        "/api/images?page=1&page_size=24",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "paged image list")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "paged image list is private no-store",
    )
    first = response.json()
    expect(first["page"] == 1, "paged image list page number")
    expect(first["page_size"] == 24, "paged image list page size")
    expect(len(first["items"]) == 24, "paged image list returns one page")
    expect(first["total"] >= 26, "paged image list total")
    expect(
        first["total_pages"] == (first["total"] + 23) // 24,
        "paged image list total pages",
    )
    for item in first["items"]:
        expect(
            item.get("thumbnail_uri")
            == "/api/thumbnail?path=" + quote(item["path"], safe=""),
            "image item includes canonical thumbnail_uri",
        )
    page1_paths = {item["path"] for item in first["items"]}

    response = bearer.request(
        "GET",
        "/api/images?page=2&page_size=24",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "second image page")
    second = response.json()
    expect(
        len(second["items"]) == first["total"] - 24,
        "second page contains remaining items",
    )
    expect(
        not page1_paths.intersection(item["path"] for item in second["items"]),
        "pages do not repeat items",
    )

    response = bearer.request(
        "GET",
        "/api/images?page=1&page_size=1000",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "page size clamped")
    expect(response.json()["page_size"] == 100, "page size upper bound is 100")

    response = bearer.request(
        "GET", "/api/images", auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 200, "legacy image list without params")
    legacy = response.json()
    expect(
        len(legacy["items"]) == legacy["total"],
        "legacy image list still returns all items",
    )

    response = bearer.request(
        "GET",
        f"/api/images?page=1&page_size=24&q={quote(large_rel, safe='')}",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "searched image list")
    searched = response.json()
    expect(searched["total"] == 1, "path search returns one match")
    expect(searched["items"][0]["path"] == large_rel, "path search match")

    response = bearer.request(
        "GET",
        "/api/images?page=1&page_size=24&q=no-such-image-xyz",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "empty search result")
    expect(response.json()["total"] == 0, "search without match returns zero")
    expect(response.json()["items"] == [], "search without match has no items")

    # Thumbnails require auth and return JPEG; traversal and symlinks are rejected
    large_thumb = f"/api/thumbnail?path={quote(large_rel, safe='')}"
    response = bearer.request("GET", large_thumb)
    expect_status(response, 401, "thumbnail requires auth")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "thumbnail auth error is private no-store",
    )
    response = bearer.request(
        "GET",
        f"/api/thumbnail?path={quote('../Cargo.toml', safe='')}",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 404, "thumbnail traversal rejected")
    response = bearer.request(
        "GET",
        f"/thumbnail?path={quote(large_rel, safe='')}",
    )
    expect_status(response, 307, "legacy thumbnail redirects")
    expect(
        response.header("Location")
        == f"/api/thumbnail?path={quote(large_rel, safe='')}",
        "legacy thumbnail redirect target",
    )
    expect(
        response.header("Cache-Control") == "no-store",
        "legacy thumbnail redirect not cacheable",
    )
    response = bearer.request(
        "GET",
        f"/thumbnails/{large_rel}",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 404, "legacy thumbnail path removed")

    response = bearer.request(
        "GET",
        large_thumb,
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 200, "thumbnail generated via bearer")
    expect(
        response.header("Content-Type") == "image/jpeg",
        "thumbnail content type is image/jpeg",
    )
    expect(response.body[:2] == b"\xff\xd8", "thumbnail is JPEG bytes")
    expect(
        response.header("Cache-Control") == "private, no-store",
        "thumbnail not shared-cacheable",
    )
    response = client.request("GET", large_thumb)
    expect_status(response, 200, "thumbnail served via session cookie")

    # Original image content negotiation
    response = client.request("GET", f"/uploads/{large_rel}")
    expect_status(response, 200, "original png without Accept")
    expect(
        response.header("Content-Type") == "image/png",
        "default original stays image/png",
    )
    expect(response.body == large_raw, "default original returns raw bytes")
    expect(response.header("Vary") == "Accept", "original varies on Accept")

    response = client.request(
        "GET", f"/uploads/{large_rel}", headers={"Accept": "image/webp"}
    )
    expect_status(response, 200, "original with Accept image/webp")
    expect(
        response.header("Content-Type") == "image/webp",
        "Accept image/webp returns webp",
    )
    expect(
        response.body[:4] == b"RIFF" and response.body[8:12] == b"WEBP",
        "webp response is RIFF WEBP",
    )
    expect(response.header("Vary") == "Accept", "webp response varies on Accept")

    response = client.request(
        "GET",
        f"/uploads/{large_rel}",
        headers={"Accept": "image/avif,image/webp,*/*;q=0.8"},
    )
    expect_status(response, 200, "browser style Accept with webp")
    expect(
        response.header("Content-Type") == "image/webp",
        "browser Accept chooses webp",
    )

    for accept in ["*/*", "image/webp;q=0", "image/png,image/*;q=0.8"]:
        response = client.request(
            "GET", f"/uploads/{large_rel}", headers={"Accept": accept}
        )
        expect_status(response, 200, f"original with Accept {accept}")
        expect(
            response.header("Content-Type") == "image/png",
            f"Accept {accept} keeps original png",
        )
        expect(
            response.body == large_raw,
            f"Accept {accept} returns original bytes",
        )

    # Deleting an image removes it from SQLite and invalidates its thumbnail
    removed_rel = paths[0]
    removed_thumb = f"/api/thumbnail?path={quote(removed_rel, safe='')}"
    response = bearer.request(
        "GET", removed_thumb, auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 200, "thumbnail before delete")
    response = bearer.request(
        "DELETE",
        f"/api/images/{removed_rel}",
        auth=f"Bearer {UPLOAD_TOKEN}",
    )
    expect_status(response, 204, "delete indexed image")
    response = bearer.request(
        "GET", removed_thumb, auth=f"Bearer {UPLOAD_TOKEN}"
    )
    expect_status(response, 404, "deleted image thumbnail gone")
    response = bearer.request("GET", f"/uploads/{removed_rel}")
    expect_status(response, 404, "deleted image original gone")

    return client, large_rel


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


def check_login_rate_limit():
    client = Client()
    for attempt in range(10):
        response = login(client, "admin", "wrongpass")
        expect_status(response, 401, f"login failure {attempt + 1}")
    response = login(client, "admin", "wrongpass")
    expect_status(response, 429, "login rate limited after 10 failures")
    expect(bool(response.header("Retry-After")), "rate limit sets Retry-After")


def check_restart_persistence(
    binary, workdir, auth_file, retained_rel, persisted_png_rel=""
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
        expect_status(response, 200, "image list after restart")
        payload = response.json()
        paths = [item["path"] for item in payload["items"]]
        expect(retained_rel in paths, "uploaded image survives restart")
        expect("total" in payload, "image list exposes pagination metadata")
        expect(
            session.request("GET", f"/uploads/{retained_rel}").status == 200,
            "retained image readable after restart",
        )
        if persisted_png_rel:
            response = session.request(
                "GET",
                f"/api/images?page=1&page_size=24&q={quote(persisted_png_rel, safe='')}",
            )
            expect_status(response, 200, "sqlite search after restart")
            expect(
                response.json()["total"] == 1
                and response.json()["items"][0]["path"] == persisted_png_rel,
                "sqlite index survives restart",
            )
            response = session.request(
                "GET",
                f"/api/thumbnail?path={quote(persisted_png_rel, safe='')}",
            )
            expect_status(response, 200, "thumbnail available after restart")
            response = session.request(
                "GET",
                f"/uploads/{persisted_png_rel}",
                headers={"Accept": "image/webp"},
            )
            expect_status(response, 200, "webp negotiation after restart")
            expect(
                response.header("Content-Type") == "image/webp",
                "webp cache survives restart",
            )
    finally:
        server.stop()


def check_corrupt_state_fails_fast(binary):
    with tempfile.TemporaryDirectory(prefix="img-server-e2e-bad-") as tmp:
        workdir = Path(tmp)
        (workdir / "data").mkdir()
        auth_file = workdir / "data" / "auth.json"
        auth_file.write_text("{not-json", encoding="utf-8")
        env = os.environ.copy()
        env["UPLOAD_TOKEN"] = UPLOAD_TOKEN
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
            retained_rel = check_bearer_compatibility_and_images(client, csrf)
            check_login_after_password_change_and_logout()
            _session, persisted_png_rel = check_pagination_thumbnails_and_webp()
            check_login_rate_limit()
        except Exception:
            print("server log:\n" + server.logs(), file=sys.stderr)
            raise
        finally:
            server.stop()
        check_restart_persistence(
            binary, workdir, auth_file, retained_rel, persisted_png_rel
        )
        check_corrupt_state_fails_fast(binary)

    print(f"e2e tests passed ({CHECK_COUNT} assertions)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
