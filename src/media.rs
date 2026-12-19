use crate::public_images::*;
use hyper::StatusCode;
use image::codecs::jpeg::JpegEncoder;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::time::Duration;
use uuid::Uuid;

pub(crate) fn is_supported_image_path(path: &std::path::Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "png" | "webp" | "jpg" | "jpeg" | "gif"
    )
}

pub(crate) const DEFAULT_PAGE_SIZE: u32 = 24;
pub(crate) const MAX_PAGE_SIZE: u32 = 100;
pub(crate) const THUMBNAIL_MAX_SIDE: u32 = 480;
pub(crate) const THUMBNAIL_JPEG_QUALITY: u8 = 75;
pub(crate) const WEBP_QUALITY: f32 = 80.0;
pub(crate) const TRANSFORM_CONCURRENCY: usize = 2;

pub(crate) fn mime_for_format(format: &str) -> &'static str {
    match format.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

pub(crate) fn legacy_id_for_path(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    match Uuid::parse_str(stem) {
        Ok(uuid) => uuid.to_simple().to_string(),
        Err(_) => Uuid::new_v4().to_simple().to_string(),
    }
}

pub(crate) fn is_valid_media_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn modified_seconds(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn file_dimensions(path: &std::path::Path) -> (u32, u32) {
    image::image_dimensions(path).unwrap_or((0, 0))
}

#[derive(Debug, Serialize)]
pub(crate) struct ImageItem {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) uri: String,
    pub(crate) url: String,
    pub(crate) thumbnail_uri: String,
    pub(crate) size: u64,
    pub(crate) modified: u64,
}

impl ImageItem {
    pub(crate) fn new(id: String, path: String, size: u64, modified: u64) -> Self {
        let url = format!("/i/{}", id);
        Self {
            uri: format!("/uploads/{}", path),
            thumbnail_uri: format!("/api/thumbnail?path={}", encode_query_value(&path)),
            path,
            url,
            id,
            size,
            modified,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MediaRecord {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) format: String,
    pub(crate) mime: String,
    pub(crate) size: u64,
    pub(crate) modified: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Serialize)]
pub(crate) struct ImageV2Item {
    pub(crate) id: String,
    pub(crate) url: String,
    pub(crate) thumbnail_url: String,
    pub(crate) path: String,
    pub(crate) legacy_uri: String,
    pub(crate) content_type: String,
    pub(crate) size: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) created_at: u64,
}

impl ImageV2Item {
    pub(crate) fn from_record(record: MediaRecord) -> Self {
        let content_type = if record.mime.is_empty() {
            mime_for_format(&record.format).to_string()
        } else {
            record.mime
        };
        Self {
            url: format!("/i/{}", record.id),
            thumbnail_url: format!("/api/v2/images/{}/thumbnail", record.id),
            legacy_uri: format!("/uploads/{}", record.path),
            content_type,
            size: record.size,
            width: record.width,
            height: record.height,
            created_at: record.modified,
            path: record.path,
            id: record.id,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ImageListV2Resp {
    pub(crate) items: Vec<ImageV2Item>,
    pub(crate) total: u64,
    pub(crate) page: u32,
    pub(crate) page_size: u32,
    pub(crate) total_pages: u32,
}

pub(crate) fn encode_query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

#[derive(Debug, Serialize)]
pub(crate) struct ImageListResp {
    pub(crate) items: Vec<ImageItem>,
    pub(crate) total: u64,
    pub(crate) page: u32,
    pub(crate) page_size: u32,
    pub(crate) total_pages: u32,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ImageListQuery {
    pub(crate) page: Option<u32>,
    pub(crate) page_size: Option<u32>,
    pub(crate) q: Option<String>,
}

pub(crate) type StoredMediaRow = (i64, i64, String, Option<String>, Option<String>, i64, i64);

pub(crate) fn media_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MediaRecord> {
    let path: String = row.get(1)?;
    let format: String = row.get(2)?;
    let mut mime: String = row.get(3)?;
    if mime.is_empty() {
        mime = mime_for_format(&format).to_string();
    }
    Ok(MediaRecord {
        id: row.get(0)?,
        path,
        format,
        mime,
        size: row.get::<_, i64>(4)?.max(0) as u64,
        modified: row.get::<_, i64>(5)?.max(0) as u64,
        width: row.get::<_, i64>(6)?.max(0) as u32,
        height: row.get::<_, i64>(7)?.max(0) as u32,
    })
}

#[derive(Clone)]
pub(crate) struct MediaStore {
    pub(crate) uploads_root: Arc<PathBuf>,
    pub(crate) db: Arc<std::sync::Mutex<Connection>>,
    pub(crate) thumb_dir: Arc<PathBuf>,
    pub(crate) webp_dir: Arc<PathBuf>,
    pub(crate) transform_semaphore: Arc<Semaphore>,
}

pub(crate) fn configure_media_connection(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|error| format!("failed to set sqlite busy timeout: {}", error))?;
    let _: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(|error| format!("failed to enable sqlite WAL: {}", error))?;
    conn.execute_batch(
        "PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS images (
             path TEXT PRIMARY KEY,
             size INTEGER NOT NULL,
             modified INTEGER NOT NULL,
             format TEXT NOT NULL,
             id TEXT,
             mime TEXT,
             width INTEGER NOT NULL DEFAULT 0,
             height INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_images_order
             ON images(modified DESC, path ASC);
         CREATE TABLE IF NOT EXISTS legacy_image_aliases (
             legacy_path TEXT PRIMARY KEY,
             image_id TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_legacy_image_aliases_image_id
             ON legacy_image_aliases(image_id);",
    )
    .map_err(|error| format!("failed to initialize sqlite schema: {}", error))?;
    migrate_media_columns(conn)?;
    Ok(())
}

pub(crate) fn migrate_media_columns(conn: &Connection) -> Result<(), String> {
    let mut columns = HashSet::new();
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(images)")
            .map_err(|error| format!("failed to inspect images schema: {}", error))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|error| format!("failed to read images schema: {}", error))?;
        for row in rows {
            columns.insert(row.map_err(|error| format!("failed to read schema row: {}", error))?);
        }
    }
    let migrations = [
        ("id", "ALTER TABLE images ADD COLUMN id TEXT"),
        ("mime", "ALTER TABLE images ADD COLUMN mime TEXT"),
        (
            "width",
            "ALTER TABLE images ADD COLUMN width INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "height",
            "ALTER TABLE images ADD COLUMN height INTEGER NOT NULL DEFAULT 0",
        ),
    ];
    for (column, sql) in migrations {
        if !columns.contains(column) {
            conn.execute(sql, [])
                .map_err(|error| format!("failed to add images.{} column: {}", column, error))?;
        }
    }
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_images_id ON images(id)",
        [],
    )
    .map_err(|error| format!("failed to create images id index: {}", error))?;
    Ok(())
}

pub(crate) fn scan_upload_files(
    root: &std::path::Path,
) -> Result<Vec<(String, i64, i64, String)>, String> {
    let mut result = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("failed to read {}: {}", dir.display(), error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("failed to read dir entry: {}", error))?;
            let file_type = entry
                .file_type()
                .map_err(|error| format!("failed to read file type: {}", error))?;
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() || !is_supported_image_path(&path) {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|error| format!("failed to strip upload root: {}", error))?;
            let mut parts = Vec::new();
            let mut valid = true;
            for component in relative.components() {
                match component {
                    std::path::Component::Normal(part) => match part.to_str() {
                        Some(part) => parts.push(part.to_string()),
                        None => {
                            valid = false;
                            break;
                        }
                    },
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || parts.is_empty() {
                continue;
            }
            let relative_path = parts.join("/");
            if sanitize_upload_path(&relative_path).is_none() {
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| format!("failed to read metadata: {}", error))?;
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0);
            let format = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            result.push((relative_path, metadata.len() as i64, modified, format));
        }
    }
    Ok(result)
}

impl MediaStore {
    pub(crate) fn open(
        uploads_root: PathBuf,
        db_path: PathBuf,
        thumb_dir: PathBuf,
        webp_dir: PathBuf,
    ) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "failed to create media db directory {}: {}",
                        parent.display(),
                        error
                    )
                })?;
            }
        }
        std::fs::create_dir_all(&thumb_dir).map_err(|error| {
            format!(
                "failed to create thumbnail directory {}: {}",
                thumb_dir.display(),
                error
            )
        })?;
        std::fs::create_dir_all(&webp_dir).map_err(|error| {
            format!(
                "failed to create webp directory {}: {}",
                webp_dir.display(),
                error
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&db_path)
                .map_err(|error| {
                    format!(
                        "failed to create media db file {}: {}",
                        db_path.display(),
                        error
                    )
                })?;
        }
        let conn = Connection::open(&db_path)
            .map_err(|error| format!("failed to open media db {}: {}", db_path.display(), error))?;
        configure_media_connection(&conn)?;
        let store = Self {
            uploads_root: Arc::new(uploads_root),
            db: Arc::new(std::sync::Mutex::new(conn)),
            thumb_dir: Arc::new(thumb_dir),
            webp_dir: Arc::new(webp_dir),
            transform_semaphore: Arc::new(Semaphore::new(TRANSFORM_CONCURRENCY)),
        };
        if store.uploads_root.exists() {
            store.reconcile()?;
        }
        Ok(store)
    }

    #[cfg(test)]
    pub(crate) fn in_memory(
        uploads_root: PathBuf,
        thumb_dir: PathBuf,
        webp_dir: PathBuf,
    ) -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|error| format!("failed to open in-memory media db: {}", error))?;
        configure_media_connection(&conn)?;
        Ok(Self {
            uploads_root: Arc::new(uploads_root),
            db: Arc::new(std::sync::Mutex::new(conn)),
            thumb_dir: Arc::new(thumb_dir),
            webp_dir: Arc::new(webp_dir),
            transform_semaphore: Arc::new(Semaphore::new(TRANSFORM_CONCURRENCY)),
        })
    }

    pub(crate) fn reconcile(&self) -> Result<(), String> {
        let live = scan_upload_files(&self.uploads_root)?;
        let live_by_path: HashMap<String, (i64, i64, String)> = live
            .into_iter()
            .map(|(path, size, modified, format)| (path, (size, modified, format)))
            .collect();
        let mut conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|error| format!("failed to start sqlite transaction: {}", error))?;
        let mut existing: HashMap<String, StoredMediaRow> = HashMap::new();
        {
            let mut stmt = tx
                .prepare("SELECT path, size, modified, format, id, mime, width, height FROM images")
                .map_err(|error| format!("failed to query images: {}", error))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, i64>(7)?,
                        ),
                    ))
                })
                .map_err(|error| format!("failed to read images: {}", error))?;
            for row in rows {
                let (path, value) =
                    row.map_err(|error| format!("failed to read row: {}", error))?;
                existing.insert(path, value);
            }
        }
        for path in existing.keys() {
            if !live_by_path.contains_key(path) {
                tx.execute("DELETE FROM images WHERE path = ?1", params![path])
                    .map_err(|error| format!("failed to delete stale image {}: {}", path, error))?;
            }
        }
        let mut used_ids: HashSet<String> = existing
            .iter()
            .filter(|(path, _)| live_by_path.contains_key(*path))
            .filter_map(|(_, value)| value.3.clone())
            .filter(|id| !id.is_empty())
            .collect();
        for (path, (size, modified, format)) in &live_by_path {
            let old = existing.get(path);
            let old_id = old
                .and_then(|value| value.3.clone())
                .filter(|id| !id.is_empty());
            let id = match old_id {
                Some(id) => id,
                None => {
                    let mut candidate = legacy_id_for_path(path);
                    if used_ids.contains(&candidate) {
                        candidate = Uuid::new_v4().to_simple().to_string();
                    }
                    candidate
                }
            };
            let mime = match old {
                Some(value)
                    if value.2 == *format
                        && value.4.as_deref().map(|m| !m.is_empty()).unwrap_or(false) =>
                {
                    value.4.clone().unwrap_or_default()
                }
                _ => mime_for_format(format).to_string(),
            };
            let dimensions_changed = old
                .map(|value| {
                    value.0 != *size
                        || value.1 != *modified
                        || value.2 != *format
                        || value.5 <= 0
                        || value.6 <= 0
                })
                .unwrap_or(true);
            let (width, height) = if dimensions_changed {
                file_dimensions(&self.uploads_root.join(path))
            } else if let Some(value) = old {
                (value.5.max(0) as u32, value.6.max(0) as u32)
            } else {
                (0, 0)
            };
            let changed = old
                .map(|value| {
                    value.0 != *size
                        || value.1 != *modified
                        || value.2 != *format
                        || value.3.as_deref() != Some(id.as_str())
                        || value.4.as_deref() != Some(mime.as_str())
                        || value.5 != width as i64
                        || value.6 != height as i64
                })
                .unwrap_or(true);
            if changed {
                tx.execute(
                    "INSERT INTO images(path, size, modified, format, id, mime, width, height)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(path) DO UPDATE SET
                         size = excluded.size,
                         modified = excluded.modified,
                         format = excluded.format,
                         id = excluded.id,
                         mime = excluded.mime,
                         width = excluded.width,
                         height = excluded.height",
                    params![path, size, modified, format, id, mime, width, height],
                )
                .map_err(|error| format!("failed to upsert image {}: {}", path, error))?;
            }
            used_ids.insert(id);
        }
        tx.execute(
            "DELETE FROM legacy_image_aliases
             WHERE NOT EXISTS (
                 SELECT 1 FROM images WHERE images.id = legacy_image_aliases.image_id
             )",
            [],
        )
        .map_err(|error| format!("failed to clean orphan legacy image aliases: {}", error))?;
        tx.commit()
            .map_err(|error| format!("failed to commit reconcile: {}", error))?;
        Ok(())
    }

    pub(crate) fn index_relative(&self, relative: &str) -> Result<(), String> {
        let relative_path = sanitize_upload_path(relative)
            .ok_or_else(|| format!("invalid upload path: {}", relative))?;
        let full_path = self.uploads_root.join(&relative_path);
        let metadata = std::fs::metadata(&full_path).map_err(|error| {
            format!(
                "failed to stat uploaded file {}: {}",
                full_path.display(),
                error
            )
        })?;
        if !metadata.is_file() {
            return Err(format!("uploaded path is not a file: {}", relative));
        }
        let modified = modified_seconds(&metadata) as i64;
        let format = relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mime = mime_for_format(&format);
        let (width, height) = file_dimensions(&full_path);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT COALESCE(id, '') FROM images WHERE path = ?1",
                params![relative],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("failed to read existing image id: {}", error))?;
        let id = existing_id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| legacy_id_for_path(relative));
        conn.execute(
            "INSERT INTO images(path, size, modified, format, id, mime, width, height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
                 size = excluded.size,
                 modified = excluded.modified,
                 format = excluded.format,
                 id = excluded.id,
                 mime = excluded.mime,
                 width = excluded.width,
                 height = excluded.height",
            params![
                relative,
                metadata.len() as i64,
                modified,
                format,
                id,
                mime,
                width,
                height
            ],
        )
        .map_err(|error| format!("failed to index uploaded image {}: {}", relative, error))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_media_record(
        &self,
        id: &str,
        relative: &str,
        mime: &str,
        format: &str,
        size: u64,
        modified: u64,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        conn.execute(
            "INSERT INTO images(path, size, modified, format, id, mime, width, height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                relative,
                size as i64,
                modified as i64,
                format,
                id,
                mime,
                width,
                height
            ],
        )
        .map_err(|error| format!("failed to insert media record {}: {}", id, error))?;
        Ok(())
    }

    pub(crate) fn lookup_by_id(&self, id: &str) -> Result<Option<MediaRecord>, String> {
        if !is_valid_media_id(id) {
            return Ok(None);
        }
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let record = conn
            .query_row(
                "SELECT COALESCE(id, ''), path, format, COALESCE(mime, ''), size, modified,
                        COALESCE(width, 0), COALESCE(height, 0)
                 FROM images WHERE id = ?1",
                params![id],
                media_record_from_row,
            )
            .optional()
            .map_err(|error| format!("failed to lookup media id {}: {}", id, error))?;
        Ok(record)
    }

    pub(crate) fn resolve_legacy_path(
        &self,
        legacy_path: &str,
    ) -> Result<Option<MediaRecord>, String> {
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let canonical = conn
            .query_row(
                "SELECT COALESCE(id, ''), path, format, COALESCE(mime, ''), size, modified,
                        COALESCE(width, 0), COALESCE(height, 0)
                 FROM images WHERE path = ?1",
                params![legacy_path],
                media_record_from_row,
            )
            .optional()
            .map_err(|error| {
                format!(
                    "failed to resolve legacy media path {}: {}",
                    legacy_path, error
                )
            })?;
        if canonical.is_some() {
            return Ok(canonical);
        }
        let aliased = conn
            .query_row(
                "SELECT COALESCE(i.id, ''), i.path, i.format, COALESCE(i.mime, ''), i.size,
                        i.modified, COALESCE(i.width, 0), COALESCE(i.height, 0)
                 FROM legacy_image_aliases a
                 JOIN images i ON i.id = a.image_id
                 WHERE a.legacy_path = ?1",
                params![legacy_path],
                media_record_from_row,
            )
            .optional()
            .map_err(|error| {
                format!(
                    "failed to resolve legacy media alias {}: {}",
                    legacy_path, error
                )
            })?;
        Ok(aliased)
    }

    #[cfg(test)]
    pub(crate) fn insert_legacy_alias(
        &self,
        legacy_path: &str,
        image_id: &str,
    ) -> Result<(), String> {
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        conn.execute(
            "INSERT OR REPLACE INTO legacy_image_aliases(legacy_path, image_id)
             VALUES (?1, ?2)",
            params![legacy_path, image_id],
        )
        .map_err(|error| {
            format!(
                "failed to insert legacy image alias {}: {}",
                legacy_path, error
            )
        })?;
        Ok(())
    }

    pub(crate) fn remove_relative(&self, relative: &str) {
        if let Some(relative_path) = sanitize_upload_path(relative) {
            if let Ok(mut conn) = self.db.lock() {
                let result = conn.transaction().and_then(|tx| {
                    tx.execute(
                        "DELETE FROM legacy_image_aliases
                         WHERE image_id IN (SELECT id FROM images WHERE path = ?1)",
                        params![relative],
                    )?;
                    tx.execute("DELETE FROM images WHERE path = ?1", params![relative])?;
                    tx.commit()
                });
                if let Err(error) = result {
                    eprintln!("failed to remove media index {}: {}", relative, error);
                }
            }
            let _ = std::fs::remove_file(cache_file_path(&self.thumb_dir, &relative_path, "jpg"));
            let _ = std::fs::remove_file(cache_file_path(&self.webp_dir, &relative_path, "webp"));
        }
    }

    pub(crate) fn query_images(&self, query: &ImageListQuery) -> Result<ImageListResp, String> {
        let trimmed_q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let legacy = query.page.is_none() && query.page_size.is_none() && trimmed_q.is_none();
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query
            .page_size
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;

        let map_item = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ImageItem> {
            let id = row.get::<_, Option<String>>(3)?.unwrap_or_default();
            let id = if id.is_empty() {
                // 旧库兼容兜底；正常启动迁移后不应出现空 ID。
                Uuid::new_v4().to_simple().to_string()
            } else {
                id
            };
            Ok(ImageItem::new(
                id,
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
                row.get::<_, i64>(2)?.max(0) as u64,
            ))
        };

        if legacy {
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images ORDER BY modified DESC, path ASC",
                )
                .map_err(|error| format!("failed to prepare image query: {}", error))?;
            let rows = stmt
                .query_map([], map_item)
                .map_err(|error| format!("failed to query images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            let total = items.len() as u64;
            return Ok(ImageListResp {
                total,
                items,
                page: 1,
                page_size: total.min(u32::MAX as u64) as u32,
                total_pages: if total == 0 { 0 } else { 1 },
            });
        }

        let (total, items) = if let Some(q) = trimmed_q {
            let pattern = format!("%{}%", escape_like(q));
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM images WHERE path LIKE ?1 ESCAPE '\\'",
                    params![pattern],
                    |row| row.get(0),
                )
                .map_err(|error| format!("failed to count images: {}", error))?;
            let offset = (page as i64 - 1) * page_size as i64;
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images
                     WHERE path LIKE ?1 ESCAPE '\\'
                     ORDER BY modified DESC, path ASC LIMIT ?2 OFFSET ?3",
                )
                .map_err(|error| format!("failed to prepare searched query: {}", error))?;
            let rows = stmt
                .query_map(params![pattern, page_size as i64, offset], map_item)
                .map_err(|error| format!("failed to query searched images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        } else {
            let total: i64 = conn
                .query_row("SELECT COUNT(*) FROM images", [], |row| row.get(0))
                .map_err(|error| format!("failed to count images: {}", error))?;
            let offset = (page as i64 - 1) * page_size as i64;
            let mut stmt = conn
                .prepare(
                    "SELECT path, size, modified, id FROM images
                     ORDER BY modified DESC, path ASC LIMIT ?1 OFFSET ?2",
                )
                .map_err(|error| format!("failed to prepare paged query: {}", error))?;
            let rows = stmt
                .query_map(params![page_size as i64, offset], map_item)
                .map_err(|error| format!("failed to query paged images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        };
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(page_size as u64) as u32
        };
        Ok(ImageListResp {
            items,
            total,
            page,
            page_size,
            total_pages,
        })
    }

    pub(crate) fn query_images_v2(
        &self,
        query: &ImageListQuery,
    ) -> Result<ImageListV2Resp, String> {
        let trimmed_q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let page = query.page.unwrap_or(1).max(1);
        let page_size = query
            .page_size
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let conn = self
            .db
            .lock()
            .map_err(|_| "media db lock poisoned".to_string())?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<MediaRecord> {
            let id = row.get::<_, Option<String>>(0)?.unwrap_or_default();
            let path = row.get::<_, String>(1)?;
            let id = if id.is_empty() {
                legacy_id_for_path(&path)
            } else {
                id
            };
            Ok(MediaRecord {
                id,
                path,
                format: row.get(2)?,
                mime: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                size: row.get::<_, i64>(4)?.max(0) as u64,
                modified: row.get::<_, i64>(5)?.max(0) as u64,
                width: row.get::<_, i64>(6)?.max(0) as u32,
                height: row.get::<_, i64>(7)?.max(0) as u32,
            })
        };
        let offset = (page as i64 - 1) * page_size as i64;
        let (total, rows) = if let Some(q) = trimmed_q {
            let pattern = format!("%{}%", escape_like(q));
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM images
                     WHERE path LIKE ?1 ESCAPE '\\' OR COALESCE(id, '') LIKE ?1 ESCAPE '\\'",
                    params![pattern],
                    |row| row.get(0),
                )
                .map_err(|error| format!("failed to count images: {}", error))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, path, format, mime, size, modified, width, height FROM images
                     WHERE path LIKE ?1 ESCAPE '\\' OR COALESCE(id, '') LIKE ?1 ESCAPE '\\'
                     ORDER BY modified DESC, path ASC LIMIT ?2 OFFSET ?3",
                )
                .map_err(|error| format!("failed to prepare searched query: {}", error))?;
            let rows = stmt
                .query_map(params![pattern, page_size as i64, offset], map_row)
                .map_err(|error| format!("failed to query searched images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        } else {
            let total: i64 = conn
                .query_row("SELECT COUNT(*) FROM images", [], |row| row.get(0))
                .map_err(|error| format!("failed to count images: {}", error))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, path, format, mime, size, modified, width, height FROM images
                     ORDER BY modified DESC, path ASC LIMIT ?1 OFFSET ?2",
                )
                .map_err(|error| format!("failed to prepare paged query: {}", error))?;
            let rows = stmt
                .query_map(params![page_size as i64, offset], map_row)
                .map_err(|error| format!("failed to query paged images: {}", error))?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_err(|error| format!("failed to read image: {}", error))?);
            }
            (total.max(0) as u64, items)
        };
        let items = rows.into_iter().map(ImageV2Item::from_record).collect();
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(page_size as u64) as u32
        };
        Ok(ImageListV2Resp {
            items,
            total,
            page,
            page_size,
            total_pages,
        })
    }

    pub(crate) async fn cached_derived(
        &self,
        cache_dir: Arc<PathBuf>,
        relative: PathBuf,
        suffix: &'static str,
        generator: fn(&std::path::Path, &std::path::Path) -> Result<(), String>,
    ) -> Result<PathBuf, StatusCode> {
        let cache_path = cache_file_path(&cache_dir, &relative, suffix);
        let source_path = self.uploads_root.join(&relative);
        let cache_check = cache_path.clone();
        let source_check = source_path.clone();
        let fresh =
            tokio::task::spawn_blocking(move || cache_is_fresh(&cache_check, &source_check))
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if fresh {
            return Ok(cache_path);
        }
        let _permit = self
            .transform_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let cache_path_clone = cache_path.clone();
        let source_clone = source_path.clone();
        let result = tokio::task::spawn_blocking(move || {
            if cache_is_fresh(&cache_path_clone, &source_clone) {
                return Ok(());
            }
            generator(&source_clone, &cache_path_clone)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        result.map_err(|error| {
            eprintln!("image transform failed: {}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        Ok(cache_path)
    }

    pub(crate) async fn cached_thumbnail(&self, relative: PathBuf) -> Result<PathBuf, StatusCode> {
        self.cached_derived(
            self.thumb_dir.clone(),
            relative,
            "jpg",
            generate_thumbnail_file,
        )
        .await
    }

    pub(crate) async fn cached_webp(&self, relative: PathBuf) -> Result<PathBuf, StatusCode> {
        self.cached_derived(self.webp_dir.clone(), relative, "webp", generate_webp_file)
            .await
    }
}

pub(crate) fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(character);
            }
            _ => escaped.push(character),
        }
    }
    escaped
}

pub(crate) fn cache_file_path(
    base_dir: &std::path::Path,
    relative: &std::path::Path,
    suffix: &str,
) -> PathBuf {
    let mut name = relative.to_string_lossy().replace('\\', "/");
    name.push('.');
    name.push_str(suffix);
    base_dir.join(name)
}

pub(crate) fn cache_is_fresh(cache: &std::path::Path, source: &std::path::Path) -> bool {
    let Ok(cache_meta) = std::fs::metadata(cache) else {
        return false;
    };
    if cache_meta.len() == 0 {
        return false;
    }
    let Ok(source_meta) = std::fs::metadata(source) else {
        return false;
    };
    match (source_meta.modified(), cache_meta.modified()) {
        (Ok(source_time), Ok(cache_time)) => cache_time >= source_time,
        _ => false,
    }
}

pub(crate) fn write_cache_file(dest: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed to create cache directory {}: {}",
                parent.display(),
                error
            )
        })?;
    }
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache");
    let temp_path = dest.with_file_name(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));
    if let Err(error) = std::fs::write(&temp_path, bytes) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "failed to write cache temp file {}: {}",
            temp_path.display(),
            error
        ));
    }
    if let Err(error) = std::fs::rename(&temp_path, dest) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "failed to replace cache file {}: {}",
            dest.display(),
            error
        ));
    }
    Ok(())
}

pub(crate) fn flatten_to_rgb(image: &image::DynamicImage) -> image::RgbImage {
    if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
        for (x, y, pixel) in rgba.enumerate_pixels() {
            let alpha = pixel[3] as u32;
            let inverse = 255 - alpha;
            let blend =
                |channel: u8| -> u8 { ((channel as u32 * alpha + 255 * inverse) / 255) as u8 };
            rgb.put_pixel(
                x,
                y,
                image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
            );
        }
        rgb
    } else {
        image.to_rgb8()
    }
}

pub(crate) fn generate_thumbnail_file(
    source: &std::path::Path,
    dest: &std::path::Path,
) -> Result<(), String> {
    let bytes = std::fs::read(source)
        .map_err(|error| format!("failed to read source {}: {}", source.display(), error))?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| format!("failed to decode source {}: {}", source.display(), error))?;
    let thumbnail = if image.width() > THUMBNAIL_MAX_SIDE || image.height() > THUMBNAIL_MAX_SIDE {
        image.thumbnail(THUMBNAIL_MAX_SIDE, THUMBNAIL_MAX_SIDE)
    } else {
        image
    };
    let rgb = flatten_to_rgb(&thumbnail);
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut output, THUMBNAIL_JPEG_QUALITY);
    encoder
        .encode_image(&rgb)
        .map_err(|error| format!("failed to encode thumbnail: {}", error))?;
    write_cache_file(dest, &output)
}

pub(crate) fn generate_webp_file(
    source: &std::path::Path,
    dest: &std::path::Path,
) -> Result<(), String> {
    let bytes = std::fs::read(source)
        .map_err(|error| format!("failed to read source {}: {}", source.display(), error))?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| format!("failed to decode source {}: {}", source.display(), error))?;
    let output = if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
        encoder
            .encode_simple(false, WEBP_QUALITY)
            .map_err(|error| format!("failed to encode webp: {:?}", error))?
    } else {
        let rgb = image.to_rgb8();
        let encoder = webp::Encoder::from_rgb(rgb.as_raw(), rgb.width(), rgb.height());
        encoder
            .encode_simple(false, WEBP_QUALITY)
            .map_err(|error| format!("failed to encode webp: {:?}", error))?
    };
    let data: &[u8] = &output;
    if data.is_empty() {
        return Err("webp encoder produced empty output".to_string());
    }
    write_cache_file(dest, data)
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    #[test]
    fn encode_query_value_escapes_reserved_bytes() {
        assert_eq!(
            encode_query_value("a b+c/图.png"),
            "a%20b%2Bc%2F%E5%9B%BE.png"
        );
    }

    #[tokio::test]
    async fn sqlite_reconcile_paginates_searches_and_keeps_legacy_full_list() {
        let base = std::env::temp_dir().join(format!("img-media-page-{}", Uuid::new_v4()));
        let uploads = base.join("uploads");
        let dir = uploads.join("2026/12/18");
        fs::create_dir_all(&dir).await.unwrap();
        use std::time::{Duration as StdDuration, SystemTime};
        for index in 0..5u64 {
            let name = if index == 2 {
                "special_needle.png".to_string()
            } else {
                format!("image-{}.png", index)
            };
            let path = dir.join(&name);
            fs::write(&path, sample_png(2, 2)).await.unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + StdDuration::from_secs(1000 + index))
                .unwrap();
        }
        fs::write(dir.join("note.txt"), b"not image").await.unwrap();
        let store = MediaStore::open(
            uploads,
            base.join("images.db"),
            base.join("thumbnails"),
            base.join("webp"),
        )
        .unwrap();

        let legacy = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(legacy.total, 5);
        assert_eq!(legacy.items.len(), 5);
        assert_eq!(legacy.items[0].path, "2026/12/18/image-4.png");
        assert!(legacy.items[0]
            .thumbnail_uri
            .starts_with("/api/thumbnail?path="));
        assert!(!legacy.items[0].thumbnail_uri.contains("/thumbnails/"));
        assert!(legacy.items[0].uri.starts_with("/uploads/"));

        let page1 = store
            .query_images(&ImageListQuery {
                page: Some(1),
                page_size: Some(2),
                q: None,
            })
            .unwrap();
        assert_eq!(page1.total, 5);
        assert_eq!(page1.total_pages, 3);
        assert_eq!(page1.page_size, 2);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].path, "2026/12/18/image-4.png");
        assert_eq!(page1.items[1].path, "2026/12/18/image-3.png");

        let page3 = store
            .query_images(&ImageListQuery {
                page: Some(3),
                page_size: Some(2),
                q: None,
            })
            .unwrap();
        assert_eq!(page3.items.len(), 1);
        assert_eq!(page3.items[0].path, "2026/12/18/image-0.png");

        let search = store
            .query_images(&ImageListQuery {
                page: Some(1),
                page_size: Some(24),
                q: Some("needle".to_string()),
            })
            .unwrap();
        assert_eq!(search.total, 1);
        assert_eq!(search.items[0].path, "2026/12/18/special_needle.png");

        let clamped = store
            .query_images(&ImageListQuery {
                page: Some(0),
                page_size: Some(0),
                q: None,
            })
            .unwrap();
        assert_eq!(clamped.page, 1);
        assert_eq!(clamped.page_size, 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(base.join("images.db"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn media_store_index_remove_and_cache_cleanup() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/18/a.png";
        let source = store.uploads_root.join(relative);
        fs::create_dir_all(source.parent().unwrap()).await.unwrap();
        fs::write(&source, sample_png(2, 2)).await.unwrap();
        store.index_relative(relative).unwrap();
        let listed = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.items[0].path, relative);

        let thumb = cache_file_path(&store.thumb_dir, std::path::Path::new(relative), "jpg");
        let webp = cache_file_path(&store.webp_dir, std::path::Path::new(relative), "webp");
        fs::create_dir_all(thumb.parent().unwrap()).await.unwrap();
        fs::create_dir_all(webp.parent().unwrap()).await.unwrap();
        fs::write(&thumb, b"thumb").await.unwrap();
        fs::write(&webp, b"webp").await.unwrap();
        store.remove_relative(relative);
        assert!(!thumb.exists());
        assert!(!webp.exists());
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn sqlite_migration_backfills_legacy_media_ids_and_mime() {
        let base = std::env::temp_dir().join(format!("img-migrate-test-{}", Uuid::new_v4()));
        let uploads = base.join("uploads");
        let date_dir = uploads.join("2026/10/18");
        fs::create_dir_all(&date_dir).await.unwrap();
        let uuid_name = "294c2ed1-b93e-45af-a5a1-970777114f5a.png";
        let png = sample_png(12, 7);
        fs::write(date_dir.join(uuid_name), &png).await.unwrap();
        let legacy_png = date_dir.join("legacy.png");
        fs::write(&legacy_png, &png).await.unwrap();
        let db_path = base.join("images.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE images (
                    path TEXT PRIMARY KEY,
                    size INTEGER NOT NULL,
                    modified INTEGER NOT NULL,
                    format TEXT NOT NULL
                );",
            )
            .unwrap();
            for (path, modified) in [
                (format!("2026/10/18/{}", uuid_name), 100_i64),
                ("2026/10/18/legacy.png".to_string(), 200_i64),
            ] {
                conn.execute(
                    "INSERT INTO images(path, size, modified, format) VALUES (?1, ?2, ?3, 'png')",
                    params![path, png.len() as i64, modified],
                )
                .unwrap();
            }
        }
        let store =
            MediaStore::open(uploads, db_path, base.join("thumbnails"), base.join("webp")).unwrap();
        let record = store
            .lookup_by_id("294c2ed1b93e45afa5a1970777114f5a")
            .unwrap()
            .expect("backfilled legacy uuid id");
        assert_eq!(record.path, format!("2026/10/18/{}", uuid_name));
        assert_eq!(record.mime, "image/png");
        assert_eq!((record.width, record.height), (12, 7));
        assert_eq!(record.size, png.len() as u64);

        let v2 = store.query_images_v2(&ImageListQuery::default()).unwrap();
        assert_eq!(v2.total, 2);
        assert_eq!(v2.items.len(), 2);
        for item in &v2.items {
            assert!(is_valid_media_id(&item.id));
            assert_eq!(item.url, format!("/i/{}", item.id));
            assert_eq!(item.content_type, "image/png");
            assert_eq!(item.width, 12);
            assert_eq!(item.height, 7);
        }
        let legacy_id = v2
            .items
            .iter()
            .find(|item| item.path == "2026/10/18/legacy.png")
            .unwrap()
            .id
            .clone();
        assert!(store.lookup_by_id(&legacy_id).unwrap().is_some());
        let old = store.query_images(&ImageListQuery::default()).unwrap();
        assert_eq!(old.total, 2);
        assert!(old
            .items
            .iter()
            .any(|item| item.id == "294c2ed1b93e45afa5a1970777114f5a"
                && item.url == "/i/294c2ed1b93e45afa5a1970777114f5a"));
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn legacy_alias_resolution_and_cleanup() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/19/canonical.png";
        let source = store.uploads_root.join(relative);
        fs::create_dir_all(source.parent().unwrap()).await.unwrap();
        fs::write(&source, sample_png(2, 2)).await.unwrap();
        store.index_relative(relative).unwrap();
        let listed = store.query_images_v2(&ImageListQuery::default()).unwrap();
        let id = listed.items[0].id.clone();

        let canonical = store
            .resolve_legacy_path(relative)
            .unwrap()
            .expect("canonical path resolves");
        assert_eq!(canonical.id, id);
        assert_eq!(canonical.path, relative);
        assert_eq!(canonical.mime, "image/png");

        let old_path = "img/2021/06/16/20210616171819.image";
        store.insert_legacy_alias(old_path, &id).unwrap();
        let aliased = store
            .resolve_legacy_path(old_path)
            .unwrap()
            .expect("legacy alias resolves");
        assert_eq!(aliased.id, id);
        assert_eq!(aliased.path, relative);
        assert!(store
            .resolve_legacy_path("img/missing.image")
            .unwrap()
            .is_none());

        store.remove_relative(relative);
        assert!(store.resolve_legacy_path(old_path).unwrap().is_none());
        assert!(store.resolve_legacy_path(relative).unwrap().is_none());
        {
            let conn = store.db.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM legacy_image_aliases", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }

        store
            .insert_legacy_alias("img/orphan.image", "0123456789abcdef0123456789abcdef")
            .unwrap();
        store.reconcile().unwrap();
        {
            let conn = store.db.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM legacy_image_aliases", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
        let _ = fs::remove_dir_all(&base).await;
    }
}
