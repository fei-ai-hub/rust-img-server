use crate::api_keys::*;
use crate::auth::*;
use crate::http::*;
use crate::media::*;
use crate::public_images::*;
use crate::uploads::*;
use axum::{
    extract::{Extension, Path, Query, RawQuery},
    http::{header, HeaderValue},
    routing::{delete, get, post},
    Router,
};
use hyper::{Body, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tokio::fs;
use tower::util::MapResponseLayer;

#[derive(Debug, Deserialize)]
pub(crate) struct ThumbnailQuery {
    pub(crate) path: String,
}

pub(crate) async fn thumbnail_image_impl(store: &MediaStore, raw_path: &str) -> Response<Body> {
    let relative_path = match sanitize_upload_path(raw_path) {
        Some(path) => path,
        None => return not_found(),
    };
    if !is_supported_image_path(&relative_path) {
        return not_found();
    }
    if let Err(status) = resolve_existing_upload_file(&store.uploads_root, &relative_path).await {
        return empty_response(status);
    }
    match store.cached_thumbnail(relative_path).await {
        Ok(cache_path) => match fs::read(&cache_path).await {
            Ok(bytes) => {
                let mut response = Response::new(Body::from(bytes));
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
                response.headers_mut().insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                );
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                response
            }
            Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
        },
        Err(status) => empty_response(status),
    }
}

pub(crate) async fn thumbnail_image(
    Extension(store): Extension<MediaStore>,
    _session: AdminSession,
    Query(query): Query<ThumbnailQuery>,
) -> Response<Body> {
    thumbnail_image_impl(&store, &query.path).await
}

pub(crate) async fn legacy_thumbnail_redirect(RawQuery(query): RawQuery) -> Response<Body> {
    let location = match query {
        Some(query) if !query.is_empty() => format!("/api/thumbnail?{}", query),
        _ => "/api/thumbnail".to_string(),
    };
    let mut response = empty_response(StatusCode::TEMPORARY_REDIRECT);
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateApiKeyReq {
    pub(crate) name: String,
    pub(crate) expires_in_days: serde_json::Value,
}

fn parse_expires_in_days(value: &serde_json::Value) -> Result<Option<u32>, StatusCode> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(number) => {
            let Some(days) = number.as_u64() else {
                return Err(StatusCode::BAD_REQUEST);
            };
            let Ok(days) = u32::try_from(days) else {
                return Err(StatusCode::BAD_REQUEST);
            };
            if days == 0 || days > API_KEY_MAX_DAYS {
                return Err(StatusCode::BAD_REQUEST);
            }
            Ok(Some(days))
        }
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct CreateApiKeyResp {
    pub(crate) item: ApiKeyItem,
    pub(crate) key: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct ApiKeyListResp {
    pub(crate) items: Vec<ApiKeyItem>,
}

pub(crate) async fn list_api_keys(
    Extension(api_keys): Extension<ApiKeyStore>,
    _session: AdminSession,
) -> Response<Body> {
    let items = api_keys.list(unix_now()).await;
    json_response(StatusCode::OK, &ApiKeyListResp { items }, None)
}

pub(crate) async fn create_api_key(
    Extension(api_keys): Extension<ApiKeyStore>,
    _session: AdminSession,
    SessionJson(req): SessionJson<CreateApiKeyReq>,
) -> Response<Body> {
    let expires_in_days = match parse_expires_in_days(&req.expires_in_days) {
        Ok(value) => value,
        Err(status) => return empty_response(status),
    };
    match api_keys
        .create(&req.name, expires_in_days, unix_now())
        .await
    {
        Ok(created) => json_response(
            StatusCode::CREATED,
            &CreateApiKeyResp {
                item: created.item,
                key: created.key,
            },
            None,
        ),
        Err(status) => empty_response(status),
    }
}

pub(crate) async fn revoke_api_key(
    Extension(api_keys): Extension<ApiKeyStore>,
    _session: AdminSession,
    Path(id): Path<String>,
) -> Response<Body> {
    match api_keys.revoke(&id, unix_now()).await {
        Ok(Some(item)) => json_response(StatusCode::OK, &item, None),
        Ok(None) => empty_response(StatusCode::NOT_FOUND),
        Err(status) => empty_response(status),
    }
}

pub(crate) async fn delete_api_key(
    Extension(api_keys): Extension<ApiKeyStore>,
    _session: AdminSession,
    Path(id): Path<String>,
) -> Response<Body> {
    match api_keys.delete(&id).await {
        Ok(true) => empty_response(StatusCode::NO_CONTENT),
        Ok(false) => empty_response(StatusCode::NOT_FOUND),
        Err(status) => empty_response(status),
    }
}

pub(crate) fn api_router() -> Router {
    Router::new()
        .route("/images", get(list_images))
        .route("/images/*path", delete(delete_image))
        .route("/upload", post(upload))
        .route("/thumbnail", get(thumbnail_image))
        .route("/v2/images", get(list_images_v2).post(upload_v2))
        .route("/v2/images/resolve", get(resolve_legacy_image))
        .route("/v2/images/:id", delete(delete_image_v2))
        .route("/v2/images/:id/thumbnail", get(thumbnail_image_v2))
        .route("/v2/api-keys", get(list_api_keys).post(create_api_key))
        .route("/v2/api-keys/:id/revoke", post(revoke_api_key))
        .route("/v2/api-keys/:id", delete(delete_api_key))
        .route(
            "/session",
            get(session_info).post(session_login).delete(session_logout),
        )
        .route("/session/password", post(session_change_password))
        .layer(MapResponseLayer::new(force_api_no_store))
}

#[cfg(test)]
pub(crate) async fn list_images_in(root: &std::path::Path) -> Result<Vec<ImageItem>, StatusCode> {
    let mut stack = vec![root.to_path_buf()];
    let mut items = Vec::new();

    while let Some(dir) = stack.pop() {
        let mut entries = match fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            let file_type = entry
                .file_type()
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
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

            let metadata = entry
                .metadata()
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let relative = path
                .strip_prefix(root)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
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
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            items.push(ImageItem::new(
                legacy_id_for_path(&relative_path),
                relative_path,
                metadata.len(),
                modified,
            ));
        }
    }

    items.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(items)
}

pub(crate) async fn list_images(
    Extension(store): Extension<MediaStore>,
    _session: AdminSession,
    Query(query): Query<ImageListQuery>,
) -> Response<Body> {
    match store.query_images(&query) {
        Ok(response) => json_response(StatusCode::OK, &response, None),
        Err(error) => {
            eprintln!("failed to list images: {}", error);
            empty_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub(crate) async fn delete_image_in(root: &std::path::Path, path: &str) -> Result<(), StatusCode> {
    let relative = sanitize_upload_path(path).ok_or(StatusCode::NOT_FOUND)?;
    if !is_supported_image_path(&relative) {
        return Err(StatusCode::NOT_FOUND);
    }
    let full_path = resolve_existing_upload_file(root, &relative).await?;
    match fs::remove_file(&full_path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
    let mut parent = full_path.parent();
    while let Some(dir) = parent {
        if dir == root {
            break;
        }
        if fs::remove_dir(dir).await.is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

pub(crate) async fn delete_image(
    Extension(store): Extension<MediaStore>,
    _session: AdminSession,
    Path(path): Path<String>,
) -> Response<Body> {
    let relative_input = strip_wildcard_prefix(&path).to_string();
    if let Err(status) = delete_image_in(&store.uploads_root, &relative_input).await {
        return empty_response(status);
    }
    if let Some(relative) = sanitize_upload_path(&relative_input) {
        let store_for_cleanup = store.clone();
        let relative_string = relative.to_string_lossy().into_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store_for_cleanup.remove_relative(&relative_string);
        })
        .await;
    }
    empty_response(StatusCode::NO_CONTENT)
}

pub(crate) async fn list_images_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Query(query): Query<ImageListQuery>,
) -> Response<Body> {
    match store.query_images_v2(&query) {
        Ok(response) => json_response(StatusCode::OK, &response, None),
        Err(error) => {
            eprintln!("failed to list v2 images: {}", error);
            empty_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub(crate) async fn delete_image_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Path(id): Path<String>,
) -> Response<Body> {
    let record = match store.lookup_by_id(&id) {
        Ok(Some(record)) => record,
        Ok(None) => return empty_response(StatusCode::NOT_FOUND),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    if let Err(status) = delete_image_in(&store.uploads_root, &record.path).await {
        return empty_response(status);
    }
    let store_for_cleanup = store.clone();
    let path_for_cleanup = record.path.clone();
    let _ =
        tokio::task::spawn_blocking(move || store_for_cleanup.remove_relative(&path_for_cleanup))
            .await;
    empty_response(StatusCode::NO_CONTENT)
}

pub(crate) async fn thumbnail_image_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Path(id): Path<String>,
) -> Response<Body> {
    let record = match store.lookup_by_id(&id) {
        Ok(Some(record)) => record,
        Ok(None) => return empty_response(StatusCode::NOT_FOUND),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    thumbnail_image_impl(&store, &record.path).await
}

#[derive(Debug, Deserialize)]
pub(crate) struct ResolveLegacyQuery {
    pub(crate) path: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ResolveLegacyResp {
    pub(crate) legacy_path: String,
    pub(crate) legacy_uri: String,
    pub(crate) path: String,
    pub(crate) id: String,
    pub(crate) url: String,
    pub(crate) content_type: String,
    pub(crate) urls: BTreeMap<&'static str, String>,
}

pub(crate) fn normalize_legacy_path(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_path = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let slash = rest.find('/')?;
        if slash == 0 {
            return None;
        }
        rest[slash..].to_string()
    } else if trimmed.split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) {
        return None;
    } else {
        trimmed.to_string()
    };
    let path = raw_path.split(['?', '#']).next().unwrap_or_default();
    let relative = if let Some(rest) = path.strip_prefix("/uploads/") {
        rest
    } else if let Some(rest) = path.strip_prefix("uploads/") {
        rest
    } else if path.starts_with('/') {
        return None;
    } else {
        path
    };
    if relative.is_empty() {
        return None;
    }
    sanitize_upload_path(relative)?;
    Some(relative.to_string())
}

pub(crate) fn suffixed_resolve_urls(
    mime: &str,
    id: &str,
) -> Option<BTreeMap<&'static str, String>> {
    let base = format!("/i/{}", id);
    let mut urls = BTreeMap::new();
    match mime {
        "image/png" => {
            urls.insert("png", format!("{}.png", base));
            urls.insert("webp", format!("{}.webp", base));
        }
        "image/jpeg" => {
            urls.insert("jpg", format!("{}.jpg", base));
            urls.insert("jpeg", format!("{}.jpeg", base));
            urls.insert("webp", format!("{}.webp", base));
        }
        "image/webp" => {
            urls.insert("webp", format!("{}.webp", base));
        }
        "image/gif" => {
            urls.insert("gif", format!("{}.gif", base));
        }
        _ => return None,
    }
    Some(urls)
}

pub(crate) async fn resolve_legacy_image(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    Query(query): Query<ResolveLegacyQuery>,
) -> Response<Body> {
    let raw_path = match query.path {
        Some(path) if !path.trim().is_empty() => path,
        _ => return empty_response(StatusCode::BAD_REQUEST),
    };
    let legacy_path = match normalize_legacy_path(&raw_path) {
        Some(path) => path,
        None => return empty_response(StatusCode::BAD_REQUEST),
    };
    let record = match store.resolve_legacy_path(&legacy_path) {
        Ok(Some(record)) => record,
        Ok(None) => return empty_response(StatusCode::NOT_FOUND),
        Err(error) => {
            eprintln!(
                "failed to resolve legacy image path {}: {}",
                legacy_path, error
            );
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    if !is_valid_media_id(&record.id) {
        eprintln!(
            "resolved legacy image path {} has invalid media id",
            legacy_path
        );
        return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let content_type = record_mime(&record);
    let Some(urls) = suffixed_resolve_urls(&content_type, &record.id) else {
        eprintln!(
            "resolved legacy image path {} has unsupported content type {}",
            legacy_path, content_type
        );
        return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let response = ResolveLegacyResp {
        legacy_uri: format!("/uploads/{}", legacy_path),
        legacy_path,
        url: format!("/i/{}", record.id),
        id: record.id,
        path: record.path,
        content_type,
        urls,
    };
    json_response(StatusCode::OK, &response, None)
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    #[tokio::test]
    async fn list_images_requires_auth() {
        let canary = format!("canary-{}.png", Uuid::new_v4());
        fs::create_dir_all("uploads").await.unwrap();
        let canary_path = std::path::Path::new("uploads").join(&canary);
        fs::write(&canary_path, b"x").await.unwrap();

        for auth in [None, Some("Bearer wrong"), Some("Basic secret")] {
            let mut builder = Request::builder().method("GET").uri("/api/images");
            if let Some(value) = auth {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let response = app_with_token("secret")
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
                "Bearer"
            );
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains(&canary));
        }

        assert!(canary_path.exists());
        let _ = fs::remove_file(&canary_path).await;
    }

    #[tokio::test]
    async fn list_images_returns_supported_images_sorted_and_ignores_others() {
        let dir = std::env::temp_dir().join(format!("img-server-list-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("2026/12/18")).await.unwrap();
        let old = dir.join("2026/12/18/old.png");
        let new = dir.join("2026/12/18/new.jpg");
        let ignored = dir.join("2026/12/18/note.txt");
        fs::write(&old, b"a").await.unwrap();
        fs::write(&new, b"bb").await.unwrap();
        fs::write(&ignored, b"ignored").await.unwrap();

        use std::time::{Duration, SystemTime};
        for (path, secs) in [(&old, 1000), (&new, 2000)] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }

        let items = list_images_in(&dir).await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(),
            vec!["2026/12/18/new.jpg", "2026/12/18/old.png"]
        );
        assert_eq!(items[0].uri, "/uploads/2026/12/18/new.jpg");
        assert_eq!(items[0].modified, 2000);
        assert_eq!(items[1].size, 1);
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_images_in_ignores_symlinks() {
        let dir = std::env::temp_dir().join(format!("img-server-list-link-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let outside = dir.with_extension("outside.png");
        fs::write(&outside, b"x").await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();

        assert!(list_images_in(&dir).await.unwrap().is_empty());
        let _ = fs::remove_file(&outside).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn list_images_in_missing_root_returns_empty() {
        let missing = std::env::temp_dir().join(format!("img-server-missing-{}", Uuid::new_v4()));
        assert!(list_images_in(&missing).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_image_requires_auth() {
        let canary = format!("canary-{}.png", Uuid::new_v4());
        fs::create_dir_all("uploads").await.unwrap();
        let canary_path = std::path::Path::new("uploads").join(&canary);
        fs::write(&canary_path, b"x").await.unwrap();

        for auth in [None, Some("Bearer wrong"), Some("Basic secret")] {
            let mut builder = Request::builder()
                .method("DELETE")
                .uri(format!("/api/images/{}", canary));
            if let Some(value) = auth {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let response = app_with_token("secret")
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
                "Bearer"
            );
        }

        assert!(canary_path.exists());
        let _ = fs::remove_file(&canary_path).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_image_in_rejects_symlinks_without_touching_target() {
        let dir = std::env::temp_dir().join(format!("img-server-del-link-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let outside = dir.with_extension("outside.png");
        fs::write(&outside, b"keep").await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();

        assert_eq!(
            delete_image_in(&dir, "link.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(outside.exists());
        assert!(dir.join("link.png").exists());
        let _ = fs::remove_file(&outside).await;
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_image_in_rejects_symlinked_parent_directory() {
        let dir = std::env::temp_dir().join(format!("img-server-del-parent-{}", Uuid::new_v4()));
        let outside = dir.with_extension("outside-dir");
        fs::create_dir_all(outside.join("nested")).await.unwrap();
        fs::write(outside.join("a.png"), b"keep").await.unwrap();
        fs::write(outside.join("nested/b.png"), b"keep")
            .await
            .unwrap();
        fs::create_dir_all(&dir).await.unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("evil")).unwrap();

        assert_eq!(
            delete_image_in(&dir, "evil/a.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "evil/nested/b.png")
                .await
                .unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(outside.join("a.png").exists());
        assert!(outside.join("nested/b.png").exists());
        assert!(dir.join("evil").exists());
        let _ = fs::remove_dir_all(&dir).await;
        let _ = fs::remove_dir_all(&outside).await;
    }

    #[tokio::test]
    async fn delete_image_in_rejects_absolute_path_even_if_target_exists() {
        let dir = std::env::temp_dir().join(format!("img-server-del-abs-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("etc")).await.unwrap();
        let target = dir.join("etc/passwd.png");
        fs::write(&target, b"keep").await.unwrap();

        assert_eq!(
            delete_image_in(&dir, "/etc/passwd.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(target.exists());
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn delete_image_in_removes_file_and_prunes_empty_dirs() {
        let dir = std::env::temp_dir().join(format!("img-server-del-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("2026/12/18")).await.unwrap();
        let file = dir.join("2026/12/18/a.png");
        fs::write(&file, b"x").await.unwrap();

        delete_image_in(&dir, "2026/12/18/a.png").await.unwrap();
        assert!(!file.exists());
        assert!(!dir.join("2026/12/18").exists());
        assert!(dir.exists());
        assert_eq!(
            delete_image_in(&dir, "2026/12/18/a.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn delete_image_in_rejects_traversal_and_directories() {
        let dir = std::env::temp_dir().join(format!("img-server-del-guard-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("sub")).await.unwrap();
        let outside = dir.with_extension("outside");
        fs::write(&outside, b"keep").await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "../outside.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "sub").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "/etc/passwd").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            delete_image_in(&dir, "a\0.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        fs::write(dir.join("note.txt"), b"keep").await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "note.txt").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(dir.join("note.txt").exists());
        fs::create_dir_all(dir.join("fake.png")).await.unwrap();
        assert_eq!(
            delete_image_in(&dir, "fake.png").await.unwrap_err(),
            StatusCode::NOT_FOUND
        );
        assert!(dir.join("fake.png").is_dir());
        assert!(outside.exists());
        let _ = fs::remove_dir_all(&dir).await;
        let _ = fs::remove_file(&outside).await;
    }

    #[tokio::test]
    async fn delete_route_handles_valid_request_and_encoded_traversal() {
        let dir_name = format!("test-{}", Uuid::new_v4());
        fs::create_dir_all(std::path::Path::new("uploads").join(&dir_name))
            .await
            .unwrap();
        let rel = format!("{}/a.png", dir_name);
        fs::write(std::path::Path::new("uploads").join(&rel), b"x")
            .await
            .unwrap();
        let state = test_auth_state();
        let (cookie, csrf) = admin_session_cookie(&state).await;
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            test_media_store(),
        );

        let request = Request::builder()
            .method("DELETE")
            .uri(format!("/api/images/{}", rel))
            .header(header::COOKIE, &cookie)
            .header(CSRF_HEADER, &csrf)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let request = Request::builder()
            .method("DELETE")
            .uri("/api/images/%2e%2e/Cargo.toml")
            .header(header::COOKIE, &cookie)
            .header(CSRF_HEADER, &csrf)
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(std::path::Path::new("Cargo.toml").exists());
        let _ = fs::remove_dir_all(std::path::Path::new("uploads").join(&dir_name)).await;
    }

    #[tokio::test]
    async fn api_key_management_endpoints_crud_auth_and_csrf() {
        let (api_keys, base) = temp_api_key_store().await;
        let record = AuthRecord {
            username: "admin".to_string(),
            password_hash: Some(hash_password("newpass123").unwrap()),
            must_change_password: false,
        };
        let auth_state = AuthState::new(base.join("auth.json"), record, false);
        let app = app_with_api_keys("secret", auth_state, test_media_store(), api_keys.clone());

        // unauthenticated and non-API-key Bearer cannot manage API keys
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/api-keys")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/api-keys")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let (status, cookie, info) = login_request(&app, "admin", "newpass123").await;
        assert_eq!(status, StatusCode::OK);
        let cookie = cookie.unwrap();
        let csrf = info["csrf_token"].as_str().unwrap().to_string();

        let list_request = || {
            Request::builder()
                .method("GET")
                .uri("/api/v2/api-keys")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        let response = app.clone().oneshot(list_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        // create requires CSRF
        let body = serde_json::json!({"name": "ci", "expires_in_days": 90}).to_string();
        let create_request = |with_csrf: bool| {
            let mut builder = Request::builder()
                .method("POST")
                .uri("/api/v2/api-keys")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json");
            if with_csrf {
                builder = builder.header(CSRF_HEADER, &csrf);
            }
            builder.body(Body::from(body.clone())).unwrap()
        };
        let response = app.clone().oneshot(create_request(false)).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = app.clone().oneshot(create_request(true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let created: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        let key = created["key"].as_str().unwrap().to_string();
        assert!(key.starts_with("ris_"));
        let id = created["item"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["item"]["status"], "active");

        let response = app.clone().oneshot(list_request()).await.unwrap();
        let listed: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert_eq!(listed["items"][0]["id"], id);
        assert!(listed["items"][0].get("key").is_none());
        assert!(listed["items"][0].get("key_hash").is_none());

        // use API key on v2 business API, then see last_used_at in list
        let request = Request::builder()
            .method("GET")
            .uri("/api/v2/images?page=1&page_size=24")
            .header(header::AUTHORIZATION, format!("Bearer {}", key))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = app.clone().oneshot(list_request()).await.unwrap();
        let listed: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert!(listed["items"][0]["last_used_at"].is_u64());

        // invalid create bodies
        for body in [
            r#"{"name":"bad"}"#,
            r#"{"name":"bad"}"#,
            r#"{"name":"","expires_in_days":90}"#,
            r#"{"name":"bad","expires_in_days":0}"#,
            r#"{"name":"bad","expires_in_days":3651}"#,
            r#"{"name":"bad","expires_in_days":7,"extra":1}"#,
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v2/api-keys")
                        .header(header::COOKIE, &cookie)
                        .header(CSRF_HEADER, &csrf)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "body {}", body);
        }

        // revoke requires CSRF; key then rejected; revoke is idempotent
        let revoke_uri = format!("/api/v2/api-keys/{}/revoke", id);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(&revoke_uri)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(&revoke_uri)
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let revoked: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert_eq!(revoked["status"], "revoked");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/images?page=1&page_size=24")
                    .header(header::AUTHORIZATION, format!("Bearer {}", key))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let delete_uri = format!("/api/v2/api-keys/{}", id);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(&delete_uri)
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(&delete_uri)
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/api-keys/missing/revoke")
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // must-change session cannot manage API keys
        let must_change_state = test_auth_state();
        let app2 = app_with_api_keys(
            "secret",
            must_change_state,
            test_media_store(),
            ApiKeyStore::empty_for_test(),
        );
        let (_, cookie, info) = login_request(&app2, "admin", "").await;
        let response = app2
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/api-keys")
                    .header(header::COOKIE, cookie.unwrap())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert_eq!(body["error"], "password_change_required");
        assert!(!info["csrf_token"].as_str().unwrap().is_empty());
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn http_images_pagination_and_search_use_sqlite() {
        let (store, base) = temp_media_store();
        let dir = store.uploads_root.join("2026/12/18");
        fs::create_dir_all(&dir).await.unwrap();
        for index in 0..3 {
            let relative = format!("2026/12/18/file-{}.png", index);
            let path = store.uploads_root.join(&relative);
            fs::write(&path, sample_png(2, 2)).await.unwrap();
            store.index_relative(&relative).unwrap();
        }
        let state = test_auth_state();
        let (cookie, _) = admin_session_cookie(&state).await;
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            store,
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images?page=1&page_size=2&q=file-1")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["total"], 1);
        assert_eq!(json["page_size"], 2);
        assert_eq!(json["items"][0]["path"], "2026/12/18/file-1.png");
        assert!(json["items"][0]["thumbnail_uri"]
            .as_str()
            .unwrap()
            .starts_with("/api/thumbnail?path="));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["items"].as_array().unwrap().len(), 3);
        assert_eq!(json["total"], 3);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/images")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn v2_upload_list_access_thumbnail_and_delete() {
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );
        let png = sample_png(900, 600);
        let response = app
            .clone()
            .oneshot(v2_upload_request(Some("image/png"), png.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = json["id"].as_str().unwrap().to_string();
        assert!(is_valid_media_id(&id));
        assert_eq!(json["url"], format!("/i/{}", id));
        assert_eq!(
            json["thumbnail_url"],
            format!("/api/v2/images/{}/thumbnail", id)
        );
        assert_eq!(json["content_type"], "image/png");
        assert_eq!(json["size"], png.len() as u64);
        assert_eq!(json["width"], 900);
        assert_eq!(json["height"], 600);
        let path = json["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(&format!("{}.png", id)));
        assert_eq!(json["legacy_uri"], format!("/uploads/{}", path));

        // 无后缀 302 到 .png；带后缀缓存目标
        let response = get_with_accept(&app, &format!("/i/{}", id), None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.png", id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(response.headers().get("vary").is_none());

        let response = get_with_accept(&app, &format!("/i/{}.png", id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png.as_slice());

        let response = get_with_accept(&app, &format!("/i/{}", id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let response = get_with_accept(&app, &format!("/i/{}.webp", id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.len() >= 12);
        assert_eq!(&body[0..4], b"RIFF");
        assert_eq!(&body[8..12], b"WEBP");

        // v2 列表鉴权与元数据
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/images")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v2/images?page=1&page_size=24")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["total"], 1);
        assert_eq!(json["page"], 1);
        assert_eq!(json["page_size"], 24);
        assert_eq!(json["total_pages"], 1);
        assert_eq!(json["items"][0]["id"], id);
        assert_eq!(json["items"][0]["url"], format!("/i/{}", id));
        assert_eq!(
            json["items"][0]["thumbnail_url"],
            format!("/api/v2/images/{}/thumbnail", id)
        );
        assert_eq!(json["items"][0]["content_type"], "image/png");
        assert_eq!(json["items"][0]["width"], 900);
        assert_eq!(json["items"][0]["height"], 600);
        assert_eq!(json["items"][0]["path"], path);

        for query in [
            format!("/api/v2/images?q={}", id),
            format!("/api/v2/images?q={}", encode_query_value(&path)),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(query)
                        .header(header::AUTHORIZATION, "Bearer secret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["total"], 1);
        }

        // v2 缩略图
        let thumb_uri = format!("/api/v2/images/{}/thumbnail", id);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        // v2 删除清理记录与原图
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v2/images/{}", id))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/i/{}", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let _ = fs::remove_dir_all(&base).await;
    }

    #[test]
    fn normalize_legacy_path_accepts_supported_forms_and_rejects_invalid() {
        let canonical = "img/2021/06/16/20210616171819.image";
        for input in [
            canonical,
            "/uploads/img/2021/06/16/20210616171819.image",
            "/uploads/img/2021/06/16/20210616171819.image?x=1",
            "uploads/img/2021/06/16/20210616171819.image",
            "https://pic.feilewu.cn/uploads/img/2021/06/16/20210616171819.image",
            "http://pic.feilewu.cn/uploads/img/2021/06/16/20210616171819.image?x=1",
            "  https://pic.feilewu.cn/uploads/img/2021/06/16/20210616171819.image  ",
        ] {
            assert_eq!(
                normalize_legacy_path(input).as_deref(),
                Some(canonical),
                "{input}"
            );
        }

        for invalid in [
            "",
            "   ",
            "/uploads/",
            "/other/foo.png",
            "/img/foo.png",
            "../Cargo.toml",
            "img/../Cargo.toml",
            "img\0/foo.png",
            "ftp://pic.feilewu.cn/uploads/img/foo.png",
            "https:/uploads/img/foo.png",
            "https:uploads/img/foo.png",
            "https://pic.feilewu.cn/other/img/foo.png",
        ] {
            assert_eq!(normalize_legacy_path(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn suffixed_resolve_urls_cover_supported_mime_types() {
        let id = "0123456789abcdef0123456789abcdef";
        let png = suffixed_resolve_urls("image/png", id).unwrap();
        assert_eq!(png.len(), 2);
        assert_eq!(png.get("png").unwrap(), &format!("/i/{}.png", id));
        assert_eq!(png.get("webp").unwrap(), &format!("/i/{}.webp", id));

        let jpeg = suffixed_resolve_urls("image/jpeg", id).unwrap();
        assert_eq!(jpeg.len(), 3);
        assert_eq!(jpeg.get("jpg").unwrap(), &format!("/i/{}.jpg", id));
        assert_eq!(jpeg.get("jpeg").unwrap(), &format!("/i/{}.jpeg", id));
        assert_eq!(jpeg.get("webp").unwrap(), &format!("/i/{}.webp", id));

        let webp = suffixed_resolve_urls("image/webp", id).unwrap();
        assert_eq!(webp.len(), 1);
        assert_eq!(webp.get("webp").unwrap(), &format!("/i/{}.webp", id));

        let gif = suffixed_resolve_urls("image/gif", id).unwrap();
        assert_eq!(gif.len(), 1);
        assert_eq!(gif.get("gif").unwrap(), &format!("/i/{}.gif", id));

        assert!(suffixed_resolve_urls("image/bmp", id).is_none());
    }

    async fn resolve_request(
        app: &Router,
        path: Option<&str>,
        auth: Option<&str>,
    ) -> Response<axum::body::BoxBody> {
        let uri = match path {
            Some(path) => format!("/api/v2/images/resolve?path={}", encode_query_value(path)),
            None => "/api/v2/images/resolve".to_string(),
        };
        let mut builder = Request::builder().method("GET").uri(uri);
        if let Some(auth) = auth {
            builder = builder.header(header::AUTHORIZATION, auth);
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn resolve_legacy_image_returns_mapped_urls_and_enforces_auth() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/19/legacy-resolve.png";
        let full_path = store.uploads_root.join(relative);
        fs::create_dir_all(full_path.parent().unwrap())
            .await
            .unwrap();
        fs::write(&full_path, sample_png(2, 2)).await.unwrap();
        store.index_relative(relative).unwrap();
        let id = store
            .query_images_v2(&ImageListQuery::default())
            .unwrap()
            .items[0]
            .id
            .clone();
        let old_path = "img/2021/06/16/20210616171819.image";
        store.insert_legacy_alias(old_path, &id).unwrap();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store,
        );

        let response = resolve_request(&app, Some(relative), None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(&id));

        let response = resolve_request(&app, Some(relative), Some("Bearer wrong")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        let response = resolve_request(&app, Some(relative), Some("Bearer secret")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );
        let json: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert_eq!(json["legacy_path"], relative);
        assert_eq!(json["legacy_uri"], format!("/uploads/{}", relative));
        assert_eq!(json["path"], relative);
        assert_eq!(json["id"], id);
        assert_eq!(json["url"], format!("/i/{}", id));
        assert_eq!(json["content_type"], "image/png");
        assert_eq!(json["urls"]["png"], format!("/i/{}.png", id));
        assert_eq!(json["urls"]["webp"], format!("/i/{}.webp", id));
        assert_eq!(json["urls"].as_object().unwrap().len(), 2);

        for input in [
            format!("/uploads/{}", relative),
            format!("uploads/{}", relative),
            format!("https://pic.feilewu.cn/uploads/{}", relative),
        ] {
            let response = resolve_request(&app, Some(&input), Some("Bearer secret")).await;
            assert_eq!(response.status(), StatusCode::OK, "{input}");
            let json: serde_json::Value =
                serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                    .unwrap();
            assert_eq!(json["legacy_path"], relative, "{input}");
            assert_eq!(json["path"], relative, "{input}");
            assert_eq!(json["id"], id, "{input}");
        }

        let response = resolve_request(&app, Some(old_path), Some("Bearer secret")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let json: serde_json::Value =
            serde_json::from_slice(&hyper::body::to_bytes(response.into_body()).await.unwrap())
                .unwrap();
        assert_eq!(json["legacy_path"], old_path);
        assert_eq!(json["legacy_uri"], format!("/uploads/{}", old_path));
        assert_eq!(json["path"], relative);
        assert_eq!(json["id"], id);
        assert_eq!(json["url"], format!("/i/{}", id));
        assert_eq!(json["urls"]["png"], format!("/i/{}.png", id));
        assert_eq!(json["urls"]["webp"], format!("/i/{}.webp", id));

        for path in [
            "/other/foo.png",
            "/img/foo.png",
            "../Cargo.toml",
            "https://pic.feilewu.cn/other/foo.png",
        ] {
            let response = resolve_request(&app, Some(path), Some("Bearer secret")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{path}"
            );
        }
        for (path, expected) in [
            (None, StatusCode::BAD_REQUEST),
            (Some(""), StatusCode::BAD_REQUEST),
            (Some("img/missing.image"), StatusCode::NOT_FOUND),
        ] {
            let response = resolve_request(&app, path, Some("Bearer secret")).await;
            assert_eq!(response.status(), expected, "{path:?}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{path:?}"
            );
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v2/images/{}", id))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        for path in [relative, old_path] {
            let response = resolve_request(&app, Some(path), Some("Bearer secret")).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let _ = fs::remove_dir_all(&base).await;
    }
}
