use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::auth::{constant_time_eq, random_hex};
use crate::media::is_valid_media_id;

pub(crate) const API_KEYS_FILE_ENV: &str = "RUST_IMG_SERVER_API_KEYS_FILE";
pub(crate) const API_KEYS_FILE_DEFAULT: &str = "data/api_keys.json";
pub(crate) const API_KEY_PREFIX: &str = "ris_";
pub(crate) const API_KEY_RANDOM_BYTES: usize = 32;
pub(crate) const API_KEY_LAST_USED_THROTTLE_SECS: u64 = 60;
pub(crate) const API_KEY_MAX_DAYS: u32 = 3650;
pub(crate) const API_KEY_MAX_NAME_CHARS: usize = 64;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiKeyRecord {
    id: String,
    name: String,
    prefix: String,
    key_hash: String,
    created_at: u64,
    expires_at: Option<u64>,
    last_used_at: Option<u64>,
    revoked_at: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiKeysFile {
    keys: Vec<ApiKeyRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ApiKeyItem {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) prefix: String,
    pub(crate) created_at: u64,
    pub(crate) expires_at: Option<u64>,
    pub(crate) last_used_at: Option<u64>,
    pub(crate) revoked_at: Option<u64>,
    pub(crate) status: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CreatedApiKey {
    pub(crate) key: String,
    pub(crate) item: ApiKeyItem,
}

#[derive(Clone)]
pub(crate) struct ApiKeyStore {
    path: Arc<PathBuf>,
    keys: Arc<Mutex<Vec<ApiKeyRecord>>>,
}

#[cfg(test)]
impl ApiKeyStore {
    pub(crate) fn empty_for_test() -> Self {
        Self {
            path: Arc::new(
                std::env::temp_dir().join(format!("img-api-keys-empty-{}.json", Uuid::new_v4())),
            ),
            keys: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(crate) fn with_test_key(key: &str) -> Self {
        let record = ApiKeyRecord {
            id: Uuid::new_v4().to_simple().to_string(),
            name: "test-key".to_string(),
            prefix: key.chars().take(12).collect(),
            key_hash: hash_api_key(key),
            created_at: 0,
            expires_at: None,
            last_used_at: None,
            revoked_at: None,
        };
        Self {
            path: Arc::new(
                std::env::temp_dir().join(format!("img-api-keys-test-{}.json", Uuid::new_v4())),
            ),
            keys: Arc::new(Mutex::new(vec![record])),
        }
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

impl ApiKeyStore {
    pub(crate) async fn load(path: PathBuf) -> Result<Self, String> {
        let keys = match fs::read(&path).await {
            Ok(bytes) => {
                let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
                    format!("invalid api keys state {}: {}", path.display(), error)
                })?;
                validate_raw_api_keys_json(&raw, &path)?;
                let file: ApiKeysFile = serde_json::from_value(raw).map_err(|error| {
                    format!("invalid api keys state {}: {}", path.display(), error)
                })?;
                validate_records(&file.keys, &path)?;
                file.keys
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(format!(
                    "failed to read api keys state {}: {}",
                    path.display(),
                    error
                ))
            }
        };
        Ok(Self {
            path: Arc::new(path),
            keys: Arc::new(Mutex::new(keys)),
        })
    }

    pub(crate) async fn create(
        &self,
        name: &str,
        expires_in_days: Option<u32>,
        now: u64,
    ) -> Result<CreatedApiKey, StatusCode> {
        let name = validate_key_name(name)?;
        if let Some(days) = expires_in_days {
            if days == 0 || days > API_KEY_MAX_DAYS {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        let random = random_hex(API_KEY_RANDOM_BYTES).map_err(|error| {
            eprintln!("failed to generate api key: {}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        let key = format!("{}{}", API_KEY_PREFIX, random);
        let prefix = key[..API_KEY_PREFIX.len() + 8].to_string();
        let record = ApiKeyRecord {
            id: Uuid::new_v4().to_simple().to_string(),
            name,
            prefix,
            key_hash: hash_api_key(&key),
            created_at: now,
            expires_at: expires_in_days.map(|days| now.saturating_add(u64::from(days) * 86_400)),
            last_used_at: None,
            revoked_at: None,
        };
        let item = item_from_record(&record, now);

        let mut guard = self.keys.lock().await;
        let mut next = guard.clone();
        next.push(record);
        save_api_keys(&self.path, &next).await.map_err(|error| {
            eprintln!("{}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        *guard = next;
        Ok(CreatedApiKey { key, item })
    }

    pub(crate) async fn list(&self, now: u64) -> Vec<ApiKeyItem> {
        let guard = self.keys.lock().await;
        let mut items: Vec<ApiKeyItem> = guard
            .iter()
            .map(|record| item_from_record(record, now))
            .collect();
        items.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        items
    }

    pub(crate) async fn revoke(
        &self,
        id: &str,
        now: u64,
    ) -> Result<Option<ApiKeyItem>, StatusCode> {
        let mut guard = self.keys.lock().await;
        let Some(index) = guard.iter().position(|record| record.id == id) else {
            return Ok(None);
        };
        if guard[index].revoked_at.is_none() {
            let mut next = guard.clone();
            next[index].revoked_at = Some(now);
            save_api_keys(&self.path, &next).await.map_err(|error| {
                eprintln!("{}", error);
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
            *guard = next;
        }
        Ok(Some(item_from_record(&guard[index], now)))
    }

    pub(crate) async fn delete(&self, id: &str) -> Result<bool, StatusCode> {
        let mut guard = self.keys.lock().await;
        let Some(index) = guard.iter().position(|record| record.id == id) else {
            return Ok(false);
        };
        let mut next = guard.clone();
        next.remove(index);
        save_api_keys(&self.path, &next).await.map_err(|error| {
            eprintln!("{}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        *guard = next;
        Ok(true)
    }

    pub(crate) async fn authenticate(&self, token: &str, now: u64) -> Option<ApiKeyItem> {
        if token.is_empty() {
            return None;
        }
        let hash = hash_api_key(token);
        let mut guard = self.keys.lock().await;
        let index = guard
            .iter()
            .position(|record| constant_time_eq(record.key_hash.as_bytes(), hash.as_bytes()))?;
        {
            let record = &guard[index];
            if record.revoked_at.is_some() {
                return None;
            }
            if record
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
            {
                return None;
            }
            let should_update = record
                .last_used_at
                .is_none_or(|last| now >= last.saturating_add(API_KEY_LAST_USED_THROTTLE_SECS));
            if !should_update {
                return Some(item_from_record(record, now));
            }
        }
        let mut next = guard.clone();
        next[index].last_used_at = Some(now);
        if let Err(error) = save_api_keys(&self.path, &next).await {
            eprintln!("failed to update api key last used time: {}", error);
        }
        *guard = next;
        Some(item_from_record(&guard[index], now))
    }
}

fn validate_raw_api_keys_json(value: &serde_json::Value, path: &Path) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Err(format!(
            "invalid api keys state {}: expected object",
            path.display()
        ));
    };
    let Some(keys) = object.get("keys").and_then(|keys| keys.as_array()) else {
        return Err(format!(
            "invalid api keys state {}: missing keys array",
            path.display()
        ));
    };
    for key in keys {
        let Some(record) = key.as_object() else {
            return Err(format!(
                "invalid api keys state {}: key entry must be object",
                path.display()
            ));
        };
        for field in [
            "id",
            "name",
            "prefix",
            "key_hash",
            "created_at",
            "expires_at",
            "last_used_at",
            "revoked_at",
        ] {
            if !record.contains_key(field) {
                return Err(format!(
                    "invalid api keys state {}: missing field {}",
                    path.display(),
                    field
                ));
            }
        }
    }
    Ok(())
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_records(records: &[ApiKeyRecord], path: &Path) -> Result<(), String> {
    let mut ids = HashSet::new();
    let mut hashes = HashSet::new();
    for record in records {
        if !is_valid_media_id(&record.id) {
            return Err(format!(
                "invalid api keys state {}: invalid key id",
                path.display()
            ));
        }
        if record.name.trim().is_empty()
            || record.name.chars().count() > API_KEY_MAX_NAME_CHARS
            || record.name.chars().any(char::is_control)
        {
            return Err(format!(
                "invalid api keys state {}: invalid key name",
                path.display()
            ));
        }
        let prefix_hex = record
            .prefix
            .strip_prefix(API_KEY_PREFIX)
            .unwrap_or_default();
        if prefix_hex.len() != 8 || !is_lower_hex(prefix_hex) {
            return Err(format!(
                "invalid api keys state {}: invalid key prefix",
                path.display()
            ));
        }
        if record.key_hash.len() != 64 || !is_lower_hex(&record.key_hash) {
            return Err(format!(
                "invalid api keys state {}: invalid key hash",
                path.display()
            ));
        }
        if !ids.insert(record.id.clone()) || !hashes.insert(record.key_hash.clone()) {
            return Err(format!(
                "invalid api keys state {}: duplicate key entry",
                path.display()
            ));
        }
    }
    Ok(())
}

fn validate_key_name(name: &str) -> Result<String, StatusCode> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > API_KEY_MAX_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(trimmed.to_string())
}

fn item_from_record(record: &ApiKeyRecord, now: u64) -> ApiKeyItem {
    let status = if record.revoked_at.is_some() {
        "revoked"
    } else if record
        .expires_at
        .is_some_and(|expires_at| expires_at <= now)
    {
        "expired"
    } else {
        "active"
    };
    ApiKeyItem {
        id: record.id.clone(),
        name: record.name.clone(),
        prefix: record.prefix.clone(),
        created_at: record.created_at,
        expires_at: record.expires_at,
        last_used_at: record.last_used_at,
        revoked_at: record.revoked_at,
        status: status.to_string(),
    }
}

fn hash_api_key(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut output, "{:02x}", byte);
    }
    output
}

async fn save_api_keys(path: &Path, records: &[ApiKeyRecord]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).await.map_err(|error| {
                format!(
                    "failed to create api keys directory {}: {}",
                    parent.display(),
                    error
                )
            })?;
        }
    }
    let content = serde_json::to_vec_pretty(&ApiKeysFile {
        keys: records.to_vec(),
    })
    .map_err(|error| format!("failed to serialize api keys: {}", error))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("api_keys.json");
    let temp_path = path.with_file_name(format!(".{}.{}.tmp", file_name, Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(&temp_path).await.map_err(|error| {
        format!(
            "failed to create api keys temp file {}: {}",
            temp_path.display(),
            error
        )
    })?;
    let result = async {
        file.write_all(&content).await.map_err(|error| {
            format!(
                "failed to write api keys temp file {}: {}",
                temp_path.display(),
                error
            )
        })?;
        file.flush().await.map_err(|error| {
            format!(
                "failed to flush api keys temp file {}: {}",
                temp_path.display(),
                error
            )
        })?;
        Ok::<(), String>(())
    }
    .await;
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&temp_path).await;
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, path).await {
        let _ = fs::remove_file(&temp_path).await;
        return Err(format!(
            "failed to replace api keys state {}: {}",
            path.display(),
            error
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    use super::*;
    use axum::http::StatusCode;

    async fn temp_store() -> (ApiKeyStore, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!("img-api-keys-{}", Uuid::new_v4()));
        let path = base.join("api_keys.json");
        let store = ApiKeyStore::load(path.clone()).await.unwrap();
        (store, base)
    }

    #[tokio::test]
    async fn create_key_formats_prefix_and_expiry_options() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;

        let created = store.create(" 上传脚本 ", Some(90), now).await.unwrap();
        assert_eq!(created.item.name, "上传脚本");
        assert_eq!(created.item.status, "active");
        assert_eq!(created.item.created_at, now);
        assert_eq!(created.item.expires_at, Some(now + 90 * 86_400));
        assert_eq!(created.item.last_used_at, None);
        assert_eq!(created.item.revoked_at, None);
        assert!(created.key.starts_with("ris_"));
        assert_eq!(created.key.len(), 68);
        assert_eq!(created.item.prefix, &created.key[.."ris_".len() + 8]);

        let raw = tokio::fs::read_to_string(base.join("api_keys.json"))
            .await
            .unwrap();
        assert!(
            !raw.contains(&created.key),
            "plaintext key must not be stored"
        );
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let stored = &json["keys"][0];
        assert_eq!(stored["key_hash"].as_str().unwrap().len(), 64);
        assert_ne!(stored["key_hash"].as_str().unwrap(), created.key);
        assert_eq!(stored["prefix"].as_str().unwrap(), created.item.prefix);

        for (days, expected) in [
            (Some(180), Some(now + 180 * 86_400)),
            (Some(360), Some(now + 360 * 86_400)),
            (None, None),
            (Some(7), Some(now + 7 * 86_400)),
        ] {
            let item = store
                .create(&format!("key-{:?}", days), days, now)
                .await
                .unwrap();
            assert_eq!(item.item.expires_at, expected);
        }
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn create_key_rejects_invalid_name_and_expiry() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        for name in ["", "   ", "bad\nname", &"x".repeat(65)] {
            assert_eq!(
                store.create(name, Some(90), now).await.unwrap_err(),
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            store.create("ok", Some(0), now).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            store.create("ok", Some(3651), now).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        assert!(store.create("ok", Some(3650), now).await.is_ok());
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn authenticate_updates_last_used_with_throttle_and_persists() {
        let (store, base) = temp_store().await;
        let now = 1_000_000;
        let created = store.create("uploader", Some(90), now).await.unwrap();
        let token = created.key.clone();

        let first = store.authenticate(&token, now + 10).await.unwrap();
        assert_eq!(first.last_used_at, Some(now + 10));
        assert_eq!(first.status, "active");

        let second = store.authenticate(&token, now + 40).await.unwrap();
        assert_eq!(second.last_used_at, Some(now + 10));

        let third = store.authenticate(&token, now + 70).await.unwrap();
        assert_eq!(third.last_used_at, Some(now + 70));

        let reloaded = ApiKeyStore::load(base.join("api_keys.json")).await.unwrap();
        let item = reloaded.list(now + 70).await.remove(0);
        assert_eq!(item.last_used_at, Some(now + 70));
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn expired_and_revoked_keys_are_rejected_and_expired_status_is_reported() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        let expiring = store.create("expiring", Some(1), now).await.unwrap();
        assert_eq!(expiring.item.expires_at, Some(now + 86_400));
        assert!(store
            .authenticate(&expiring.key, now + 86_399)
            .await
            .is_some());
        assert!(store
            .authenticate(&expiring.key, now + 86_400)
            .await
            .is_none());
        let listed = store.list(now + 86_400).await;
        let item = listed
            .iter()
            .find(|item| item.id == expiring.item.id)
            .unwrap();
        assert_eq!(item.status, "expired");

        let live = store.create("live", None, now).await.unwrap();
        let revoked = store
            .revoke(&live.item.id, now + 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(revoked.status, "revoked");
        assert_eq!(revoked.revoked_at, Some(now + 10));
        assert!(store.authenticate(&live.key, now + 11).await.is_none());
        let again = store
            .revoke(&live.item.id, now + 20)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.revoked_at, Some(now + 10));
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn delete_removes_key_and_unknown_ids_are_safe() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        let created = store.create("temp", Some(90), now).await.unwrap();
        assert!(store.delete(&created.item.id).await.unwrap());
        assert!(!store.delete(&created.item.id).await.unwrap());
        assert!(store.authenticate(&created.key, now).await.is_none());
        assert!(store.list(now).await.is_empty());
        assert_eq!(store.revoke("missing", now).await.unwrap(), None);
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn api_key_file_permissions_and_corrupt_file_fail() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        store.create("perm", Some(90), now).await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(base.join("api_keys.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        tokio::fs::write(base.join("bad.json"), b"{not-json")
            .await
            .unwrap();
        assert!(ApiKeyStore::load(base.join("bad.json")).await.is_err());
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn corrupt_record_fields_fail_load() {
        let (_, base) = temp_store().await;
        tokio::fs::create_dir_all(&base).await.unwrap();
        let valid: serde_json::Value = serde_json::json!({
            "id": "0123456789abcdef0123456789abcdef",
            "name": "key",
            "prefix": "ris_1a2b3c4d",
            "key_hash": "a".repeat(64),
            "created_at": 1_700_000_000,
            "expires_at": null,
            "last_used_at": null,
            "revoked_at": null
        });
        let mut missing_revoked = valid.clone();
        missing_revoked
            .as_object_mut()
            .unwrap()
            .remove("revoked_at");
        let mut missing_expires = valid.clone();
        missing_expires
            .as_object_mut()
            .unwrap()
            .remove("expires_at");
        let mut bad_prefix = valid.clone();
        bad_prefix["prefix"] = serde_json::json!("ris_1A2b3c4d");
        let mut bad_hash = valid.clone();
        bad_hash["key_hash"] = serde_json::json!("A".repeat(64));
        for (index, record) in [missing_revoked, missing_expires, bad_prefix, bad_hash]
            .into_iter()
            .enumerate()
        {
            let path = base.join(format!("bad-{}.json", index));
            let contents = serde_json::json!({"keys": [record]}).to_string();
            tokio::fs::write(&path, contents).await.unwrap();
            assert!(
                ApiKeyStore::load(path).await.is_err(),
                "malformed record {} must fail load",
                index
            );
        }
        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn save_failure_keeps_memory_state_unchanged() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        // api_keys.json's parent directory will be a regular file -> create fails
        tokio::fs::write(&base, b"blocker").await.unwrap();
        assert_eq!(
            store.create("blocked", Some(90), now).await.unwrap_err(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(store.list(now).await.is_empty());

        // restore directory, create a key, then block writes again
        tokio::fs::remove_file(&base).await.unwrap();
        tokio::fs::create_dir_all(&base).await.unwrap();
        let created = store.create("live", Some(90), now).await.unwrap();
        tokio::fs::rename(&base, base.with_extension("moved"))
            .await
            .unwrap();
        tokio::fs::write(&base, b"blocker").await.unwrap();
        assert_eq!(
            store.revoke(&created.item.id, now + 1).await.unwrap_err(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            store.delete(&created.item.id).await.unwrap_err(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let listed = store.list(now + 2).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, "active");
        assert_eq!(listed[0].revoked_at, None);
        let _ = tokio::fs::remove_file(&base).await;
        let _ = tokio::fs::remove_dir_all(base.with_extension("moved")).await;
    }

    #[tokio::test]
    async fn invalid_key_tokens_are_rejected() {
        let (store, base) = temp_store().await;
        let now = 1_700_000_000;
        store.create("uploader", Some(90), now).await.unwrap();
        assert!(store
            .authenticate("ris_not-a-real-key", now)
            .await
            .is_none());
        assert!(store.authenticate("", now).await.is_none());
        let _ = tokio::fs::remove_dir_all(&base).await;
    }
}
