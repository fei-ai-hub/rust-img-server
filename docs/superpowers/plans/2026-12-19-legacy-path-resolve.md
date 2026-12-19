# Legacy Path Resolve Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a temporary authenticated `GET /api/v2/images/resolve` endpoint backed only by SQLite to resolve old `/uploads/*` paths to new `/i/{id}` links.

**Architecture:** Add a temporary `legacy_image_aliases` table and `MediaStore::resolve_legacy_path` lookup/cleanup methods in `src/media.rs`; add normalization, URL map generation, handler and route in `src/api.rs`; cover with unit/E2E tests and docs. No new dependencies or environment variables.

**Tech Stack:** Rust 2021, axum 0.3, hyper 0.14, rusqlite, serde.

**Spec:** `docs/superpowers/specs/2026-12-19-legacy-path-resolve-design.md`

## Global Constraints

- Only SQLite lookups; no disk scanning/fallback in resolver.
- All `/api/*` responses including errors keep `Cache-Control: private, no-store`.
- Reuse `ApiAuth`; Bearer errors return `401` + `WWW-Authenticate: Bearer`; missing/empty/invalid `path` returns `400`; unindexed/unknown returns `404`.
- Do not change existing `/uploads/*`, `/i/*`, upload, delete or thumbnail behavior.
- No production migration, old-interface deletion, version bump, tag or deployment.
- Tests must use temporary directories, never repository `uploads/` or `data/`.

## Review Focus

- Full/relative/prefixed old URL forms normalize identically and reject traversal or non-`/uploads/` absolute paths.
- Percent-encoded query values decode to the same normalized path.
- Resolver works for canonical `images.path` rows and alias rows, but alias lookup fails once the image is deleted or the alias row is orphaned.
- Auth failures and invalid/missing paths do not leak image data and all carry `private, no-store`.
- Suffix URL maps match actual `/i/{id}.{ext}` acceptance for png/jpeg/webp/gif.

---

### Task 1: SQLite legacy aliases and resolution

**Files:**
- Modify: `src/media.rs`
- Test: `src/media.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: existing `MediaStore`, `MediaRecord`, `configure_media_connection`, `reconcile`, `remove_relative`.
- Produces:
  - `MediaStore::resolve_legacy_path(&self, legacy_path: &str) -> Result<Option<MediaRecord>, String>`
  - `#[cfg(test)] MediaStore::insert_legacy_alias(&self, legacy_path: &str, image_id: &str) -> Result<(), String>`
  - temp table `legacy_image_aliases(legacy_path TEXT PRIMARY KEY, image_id TEXT NOT NULL)` + index.

- [ ] **Step 1: Write failing unit test**

Add `legacy_alias_resolution_and_cleanup` in `src/media.rs` tests:
- create `temp_media_store()`, write and `index_relative("2026/12/19/canonical.png")`, read ID via `query_images_v2`;
- assert `resolve_legacy_path("2026/12/19/canonical.png")` returns record with matching id/path/mime;
- `insert_legacy_alias("img/2021/06/16/old.image", &id)`, assert alias resolves to canonical record;
- unknown path returns `None`;
- insert orphan alias to `"0123456789abcdef0123456789abcdef"`, call `reconcile()`, assert alias row count is `0` via locked `store.db`;
- restore valid alias then `remove_relative("2026/12/19/canonical.png")`, assert alias resolves to `None` and alias row count is `0`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test --bin img-server legacy_alias_resolution_and_cleanup -- --nocapture`
Expected: FAIL (method/table not implemented).

- [ ] **Step 3: Implement storage and lookup**

In `src/media.rs`:
- `configure_media_connection`: create `legacy_image_aliases` table and `idx_legacy_image_aliases_image_id` index with `CREATE ... IF NOT EXISTS`.
- Add `media_record_from_row` helper (columns `id, path, format, COALESCE(mime,''), size, modified, COALESCE(width,0), COALESCE(height,0)`; fill MIME from `mime_for_format(format)` when empty).
- Use helper in `lookup_by_id` and new private `lookup_by_path`; `resolve_legacy_path` queries `images WHERE path = ?1` first, then joins aliases on `image_id = images.id`.
- In `reconcile` transaction before commit: `DELETE FROM legacy_image_aliases WHERE NOT EXISTS (SELECT 1 FROM images WHERE images.id = legacy_image_aliases.image_id)`.
- In `remove_relative`: before deleting images row, delete aliases where `image_id IN (SELECT id FROM images WHERE path = ?1)`.
- Add `#[cfg(test)] insert_legacy_alias` using `INSERT OR REPLACE INTO legacy_image_aliases(legacy_path, image_id) VALUES (?1, ?2)`.

- [ ] **Step 4: Run media tests**

Run: `cargo test --bin img-server media::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/media.rs
git commit -m "feat: add SQLite legacy path alias resolution"
```

### Task 2: HTTP resolver endpoint and API tests

**Files:**
- Modify: `src/api.rs`
- Test: `src/api.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `MediaStore::resolve_legacy_path`, `ApiAuth`, `json_response`, `empty_response`, `sanitize_upload_path`, `record_mime`, `is_valid_media_id`.
- Produces:
  - `GET /api/v2/images/resolve?path=...`
  - `normalize_legacy_path(&str) -> Option<String>`
  - `suffixed_resolve_urls(&str, &str) -> Option<BTreeMap<&'static str, String>>`

- [ ] **Step 1: Write failing API tests**

Add tests in `src/api.rs`:
- `normalize_legacy_path` accepts relative, `/uploads/`, `uploads/`, and `https://pic.feilewu.cn/uploads/...` identically; rejects empty, `/other/...`, `..`, absolute non-uploads, malformed URL.
- `suffixed_resolve_urls` exact key/URL sets for png/jpeg/webp/gif and `None` for unsupported MIME.
- `resolve_legacy_image_returns_mapped_urls_and_enforces_auth`:
  - use `temp_media_store()`, create/index `2026/12/19/legacy-resolve.png`, get id, seed alias `img/2021/06/16/old.image`;
  - unauthenticated request returns `401`, `WWW-Authenticate: Bearer`, `Cache-Control: private, no-store`, no data;
  - Bearer token request for canonical path and `/uploads/...`/full URL returns `200` JSON matching id/url/path/legacy fields/content_type and png+webp `urls`, `Cache-Control: private, no-store`;
  - alias path returns canonical `path` + legacy `legacy_path`/`legacy_uri` and same id;
  - missing `path`/invalid traversal returns `400`, unknown path returns `404`, all `private, no-store`;
  - `DELETE /api/v2/images/{id}` then resolver alias/canonical returns `404`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test --bin img-server resolve_legacy -- --nocapture`
Expected: FAIL (route/handler missing).

- [ ] **Step 3: Implement handler and route**

In `src/api.rs`:
- Add `ResolveLegacyQuery { path: Option<String> }` and `LegacyResolveResp` (`legacy_path`, `legacy_uri`, `path`, `id`, `url`, `content_type`, `urls`).
- Implement `normalize_legacy_path`, `suffixed_resolve_urls` (png: png/webp; jpeg: jpg/jpeg/webp; webp: webp; gif: gif).
- Implement `resolve_legacy_image`: `Extension(store)`, `_auth: ApiAuth`, `Query`; missing/empty/invalid path -> `400`; SQLite error -> log stderr + `500`; none/invalid record id -> `404`/`500` as appropriate; `json_response(OK, ...)`.
- Register `.route("/v2/images/resolve", get(resolve_legacy_image))` in `api_router()` alongside `/v2/images`.

- [ ] **Step 4: Run API tests and clippy**

Run: `cargo test --bin img-server resolve` and `cargo clippy --bin img-server -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/api.rs
git commit -m "feat: add temporary legacy image path resolve API"
```

### Task 3: E2E coverage, documentation and verification

**Files:**
- Modify: `scripts/e2e_test.py`
- Modify: `docs/api.md`, `docs/design.md`, `docs/operations.md`, `README.md`, `AGENTS.md`
- Test: `scripts/e2e_test.py`

**Interfaces:**
- Consumes: endpoint contract and alias table from Tasks 1–2.
- Produces: end-to-end verification and docs labeling endpoint/table temporary.

- [ ] **Step 1: Add E2E checks**

In `scripts/e2e_test.py` import `sqlite3`, add a resolver check using a real upload:
- login/Bearer auth vs unauthenticated 401;
- canonical upload path resolves to same id/url/urls and private no-store;
- insert alias row into `workdir / "data" / "images.db"` for old path, resolve alias returns canonical path + old legacy fields;
- invalid/missing path 400, unknown alias 404;
- verify resolver works after restart for retained persisted image/alias, and with API key/session in existing checks if convenient.

- [ ] **Step 2: Update docs**

Document endpoint, auth/inputs/response/errors, `urls` map, SQLite-only rule, temporary migration nature, alias table schema/cleanup, and future removal with old interfaces in `docs/api.md`, `docs/design.md`, `docs/operations.md`, `README.md`, `AGENTS.md`.

- [ ] **Step 3: Run full verification**

Run:
```bash
cargo fmt --check
cargo clippy --bin img-server -- -D warnings
cargo test --bin img-server
python3 scripts/e2e_test.py --build
```
Expected: all pass.

- [ ] **Step 4: Commit**

```bash
git add scripts/e2e_test.py docs/api.md docs/design.md docs/operations.md README.md AGENTS.md
git commit -m "test: cover legacy path resolver and document temporary migration API"
```
