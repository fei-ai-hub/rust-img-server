use crate::auth::*;
use crate::http::*;
use crate::media::*;
use async_trait::async_trait;
use axum::{
    body::{Bytes, Empty},
    extract::{Extension, FromRequest, RequestParts},
    http::{header, HeaderMap, HeaderValue},
    response::IntoResponse,
};
use chrono::Local;
use hyper::{body::HttpBody, Body, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::fs;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{timeout, Duration};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct UploadResp {
    pub(crate) uri: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct UploadReq {
    pub(crate) base64_img: String,
}

/// 单次请求的 JSON body 上限（含 base64 编码开销）。
pub(crate) const MAX_UPLOAD_BODY_BYTES: usize = 10 * 1024 * 1024;
/// 解码后的图片大小上限。
pub(crate) const MAX_IMAGE_BYTES: usize = 7 * 1024 * 1024;
/// 同时处理的上传请求数上限，约等于内存峰值的除数。
pub(crate) const MAX_CONCURRENT_UPLOADS: usize = 8;
/// 拿不到上传许可时的最长排队时间，超时返回 429。
pub(crate) const UPLOAD_QUEUE_TIMEOUT: Duration = Duration::from_secs(2);
/// 读取上传 body 的最长时间，避免慢速连接长期占用上传许可。
pub(crate) const MAX_UPLOAD_READ_TIME: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct UploadLimiter {
    pub(crate) semaphore: Arc<Semaphore>,
    pub(crate) queue_timeout: Duration,
}

impl UploadLimiter {
    pub(crate) fn new(permits: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            queue_timeout: UPLOAD_QUEUE_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeout(permits: usize, queue_timeout: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            queue_timeout,
        }
    }
}

pub(crate) enum UploadRejection {
    Busy,
    Misconfigured,
}

impl IntoResponse for UploadRejection {
    type Body = Empty<Bytes>;
    type BodyError = Infallible;

    fn into_response(self) -> Response<Self::Body> {
        match self {
            Self::Busy => {
                let mut headers = HeaderMap::new();
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                (StatusCode::TOO_MANY_REQUESTS, headers, ()).into_response()
            }
            Self::Misconfigured => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
}

/// 上传并发许可：在读取 body 之前获取，避免大请求无限制地同时进内存。
pub(crate) struct UploadPermit(#[allow(dead_code)] OwnedSemaphorePermit);

#[async_trait]
impl FromRequest<Body> for UploadPermit {
    type Rejection = UploadRejection;

    async fn from_request(req: &mut RequestParts<Body>) -> Result<Self, Self::Rejection> {
        let limiter = req
            .extensions()
            .and_then(|ext| ext.get::<UploadLimiter>())
            .cloned()
            .ok_or(UploadRejection::Misconfigured)?;

        match timeout(
            limiter.queue_timeout,
            limiter.semaphore.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(Self(permit)),
            Ok(Err(_)) => Err(UploadRejection::Misconfigured),
            Err(_) => Err(UploadRejection::Busy),
        }
    }
}

/// 带上限的请求体：先看 `Content-Length`，再按实际读取量兜底，超限返回 413。
pub(crate) struct UploadBody(Vec<u8>);

#[async_trait]
impl FromRequest<Body> for UploadBody {
    type Rejection = StatusCode;

    async fn from_request(req: &mut RequestParts<Body>) -> Result<Self, Self::Rejection> {
        if let Some(length) = req
            .headers()
            .and_then(|headers| headers.get(header::CONTENT_LENGTH))
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            if length > MAX_UPLOAD_BODY_BYTES as u64 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
        }

        let body = req.take_body().ok_or(StatusCode::BAD_REQUEST)?;
        Ok(Self(read_limited(body, MAX_UPLOAD_BODY_BYTES).await?))
    }
}

pub(crate) async fn read_limited(body: Body, max: usize) -> Result<Vec<u8>, StatusCode> {
    read_limited_with_timeout(body, max, MAX_UPLOAD_READ_TIME).await
}

pub(crate) async fn read_limited_with_timeout(
    body: Body,
    max: usize,
    limit: Duration,
) -> Result<Vec<u8>, StatusCode> {
    match timeout(limit, read_limited_inner(body, max)).await {
        Ok(result) => result,
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

pub(crate) async fn read_limited_inner(mut body: Body, max: usize) -> Result<Vec<u8>, StatusCode> {
    let mut data = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if data.len() + chunk.len() > max {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

pub(crate) fn decode_image(payload: &str, max: usize) -> Result<Vec<u8>, StatusCode> {
    let data = base64::decode(payload).map_err(|_| StatusCode::BAD_REQUEST)?;
    if data.len() > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(data)
}

pub(crate) fn mime_from_content_type(headers: &HeaderMap) -> Option<&'static str> {
    let raw = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let mime = raw.split(';').next()?.trim().to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

pub(crate) fn inspect_image_bytes(
    body: &[u8],
    declared_mime: &str,
) -> Result<(&'static str, &'static str, u32, u32), StatusCode> {
    if body.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let format = image::guess_format(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (extension, actual_mime) = match format {
        image::ImageFormat::Png => ("png", "image/png"),
        image::ImageFormat::Jpeg => ("jpg", "image/jpeg"),
        image::ImageFormat::Gif => ("gif", "image/gif"),
        image::ImageFormat::WebP => ("webp", "image/webp"),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if actual_mime != declared_mime {
        return Err(StatusCode::BAD_REQUEST);
    }
    let image = image::load_from_memory(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if image.width() == 0 || image.height() == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((extension, actual_mime, image.width(), image.height()))
}

pub(crate) async fn upload_v2(
    Extension(store): Extension<MediaStore>,
    _auth: ApiAuth,
    _permit: UploadPermit,
    headers: HeaderMap,
    UploadBody(body): UploadBody,
) -> Response<Body> {
    let declared_mime = match mime_from_content_type(&headers) {
        Some(mime) => mime,
        None => return empty_response(StatusCode::UNSUPPORTED_MEDIA_TYPE),
    };
    if body.len() > MAX_IMAGE_BYTES {
        return empty_response(StatusCode::PAYLOAD_TOO_LARGE);
    }
    match upload_v2_inner(store, &body, declared_mime).await {
        Ok(item) => json_response(StatusCode::CREATED, &item, None),
        Err(status) => empty_response(status),
    }
}

pub(crate) async fn upload_v2_inner(
    store: MediaStore,
    body: &[u8],
    declared_mime: &'static str,
) -> Result<ImageV2Item, StatusCode> {
    let (extension, mime, width, height) = inspect_image_bytes(body, declared_mime)?;
    let now = Local::now()
        .format("%Y-%m-%d")
        .to_string()
        .replace('-', "/");
    let id = Uuid::new_v4().to_simple().to_string();
    let file_name = format!("{}.{}", id, extension);
    let relative = format!("{}/{}", now, file_name);
    let base_path = store.uploads_root.join(&now);
    fs::create_dir_all(&base_path).await.map_err(|error| {
        eprintln!(
            "failed to create upload directory {}: {}",
            base_path.display(),
            error
        );
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let file_path = base_path.join(&file_name);
    fs::write(&file_path, body).await.map_err(|error| {
        eprintln!("failed to write {}: {}", file_path.display(), error);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let metadata = match fs::metadata(&file_path).await {
        Ok(metadata) => metadata,
        Err(error) => {
            eprintln!("failed to stat {}: {}", file_path.display(), error);
            let _ = fs::remove_file(&file_path).await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let size = metadata.len();
    let modified = modified_seconds(&metadata);
    let store_for_insert = store.clone();
    let id_for_insert = id.clone();
    let relative_for_insert = relative.clone();
    let result = tokio::task::spawn_blocking(move || {
        store_for_insert.insert_media_record(
            &id_for_insert,
            &relative_for_insert,
            mime,
            extension,
            size,
            modified,
            width,
            height,
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Err(error) = result {
        eprintln!("failed to index uploaded image: {}", error);
        let _ = fs::remove_file(&file_path).await;
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(ImageV2Item::from_record(MediaRecord {
        id,
        path: relative,
        format: extension.to_string(),
        mime: mime.to_string(),
        size,
        modified,
        width,
        height,
    }))
}

pub(crate) async fn upload(
    Extension(store): Extension<MediaStore>,
    _session: AdminSession,
    _permit: UploadPermit,
    UploadBody(body): UploadBody,
) -> Response<Body> {
    match upload_inner(store, body).await {
        Ok(uri) => json_response(StatusCode::OK, &UploadResp { uri }, None),
        Err(status) => empty_response(status),
    }
}

pub(crate) async fn upload_inner(store: MediaStore, body: Vec<u8>) -> Result<String, StatusCode> {
    let payload: UploadReq = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    // 解析出 JSON 后不再需要原始 body，尽早释放以降低并发上传的内存峰值。
    drop(body);

    let base64_img = payload.base64_img;
    let suffix = get_img_type(&base64_img).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (_, encoded) = base64_img.split_once(',').ok_or(StatusCode::BAD_REQUEST)?;
    let image = decode_image(encoded, MAX_IMAGE_BYTES)?;

    // 统一使用 "/"，Linux/Windows/macOS 的路径解析都接受；URI 也直接复用。
    let now = Local::now()
        .format("%Y-%m-%d")
        .to_string()
        .replace('-', "/");
    let base_path = store.uploads_root.join(&now);
    fs::create_dir_all(&base_path).await.map_err(|error| {
        eprintln!(
            "failed to create upload directory {}: {}",
            base_path.display(),
            error
        );
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let file_name = format!("{}.{}", Uuid::new_v4(), suffix);
    let file_path = base_path.join(&file_name);
    fs::write(&file_path, image).await.map_err(|error| {
        eprintln!("failed to write {}: {}", file_path.display(), error);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let relative = format!("{}/{}", now, file_name);
    let store_for_index = store.clone();
    let relative_for_index = relative.clone();
    tokio::task::spawn_blocking(move || store_for_index.index_relative(&relative_for_index))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|error| {
            eprintln!("failed to index uploaded image: {}", error);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(format!("/uploads/{}", relative))
}

pub(crate) fn get_img_type(base64_img: &str) -> Result<String, String> {
    let img_type = base64_img
        .split(';')
        .next()
        .and_then(|value| value.split(':').nth(1))
        .ok_or_else(|| "invalid data URL".to_string())?;
    let suffix = img_type
        .split('/')
        .nth(1)
        .ok_or_else(|| "invalid data URL".to_string())?;
    if ["png", "webp", "jpg", "jpeg", "gif"].contains(&suffix) {
        Ok(suffix.to_string())
    } else {
        Err(format!("Unsupported image type: {}", suffix))
    }
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    #[tokio::test]
    async fn legacy_upload_route_rejects_missing_auth() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn legacy_upload_route_rejects_invalid_bearer() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer wrong")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn upload_route_rejects_api_key_bearer() {
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
    }

    #[tokio::test]
    async fn upload_route_accepts_admin_session_and_reaches_handler() {
        let (app, cookie, csrf) =
            admin_app_with_limiter("secret", UploadLimiter::new(MAX_CONCURRENT_UPLOADS)).await;
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::COOKIE, &cookie)
            .header(CSRF_HEADER, &csrf)
            .body(Body::from("not-json"))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn get_img_type_accepts_supported_types() {
        for mime in ["png", "webp", "jpg", "jpeg", "gif"] {
            let input = format!("data:image/{};base64,AAAA", mime);
            assert_eq!(get_img_type(&input).unwrap(), mime);
        }
    }

    #[test]
    fn get_img_type_rejects_unsupported_type() {
        assert!(get_img_type("data:image/bmp;base64,AAAA").is_err());
    }

    #[test]
    fn get_img_type_rejects_malformed_data_url() {
        assert!(get_img_type("not-a-data-url").is_err());
        assert!(get_img_type("data:image;base64,AAAA").is_err());
    }

    #[tokio::test]
    async fn upload_route_rejects_missing_comma() {
        let (app, cookie, csrf) =
            admin_app_with_limiter("secret", UploadLimiter::new(MAX_CONCURRENT_UPLOADS)).await;
        let request = upload_request(r#"{"base64_img":"data:image/png;base64"}"#, &cookie, &csrf);
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_unsupported_type() {
        let (app, cookie, csrf) =
            admin_app_with_limiter("secret", UploadLimiter::new(MAX_CONCURRENT_UPLOADS)).await;
        let request = upload_request(
            r#"{"base64_img":"data:image/bmp;base64,AAAA"}"#,
            &cookie,
            &csrf,
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_invalid_base64() {
        let (app, cookie, csrf) =
            admin_app_with_limiter("secret", UploadLimiter::new(MAX_CONCURRENT_UPLOADS)).await;
        let request = upload_request(
            r#"{"base64_img":"data:image/png;base64,@@@@"}"#,
            &cookie,
            &csrf,
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upload_route_rejects_oversized_content_length() {
        let (app, cookie, csrf) =
            admin_app_with_limiter("secret", UploadLimiter::new(MAX_CONCURRENT_UPLOADS)).await;
        let request = Request::builder()
            .method("POST")
            .uri("/upload")
            .header("content-type", "application/json")
            .header(header::COOKIE, &cookie)
            .header(CSRF_HEADER, &csrf)
            .header(
                header::CONTENT_LENGTH,
                (MAX_UPLOAD_BODY_BYTES + 1).to_string(),
            )
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn read_limited_rejects_body_over_limit() {
        let body = Body::from(vec![0u8; 32]);
        assert_eq!(
            read_limited(body, 16).await.unwrap_err(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn read_limited_accepts_body_within_limit() {
        let body = Body::from(vec![0u8; 8]);
        assert_eq!(read_limited(body, 16).await.unwrap().len(), 8);
    }

    #[tokio::test]
    async fn read_limited_times_out_when_body_stalls() {
        let (_sender, body) = Body::channel();
        assert_eq!(
            read_limited_with_timeout(body, 16, std::time::Duration::from_millis(50))
                .await
                .unwrap_err(),
            StatusCode::REQUEST_TIMEOUT
        );
    }

    #[test]
    fn decode_image_rejects_image_over_limit() {
        let payload = base64::encode(vec![0u8; 32]);
        assert_eq!(
            decode_image(&payload, 16).unwrap_err(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[test]
    fn decode_image_accepts_image_within_limit() {
        let payload = base64::encode(vec![0u8; 32]);
        assert_eq!(decode_image(&payload, 32).unwrap().len(), 32);
    }

    #[tokio::test]
    async fn upload_route_returns_429_when_all_permits_are_held() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_millis(50));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let (app, cookie, csrf) = admin_app_with_limiter("secret", limiter).await;

        let request = upload_request(
            r#"{"base64_img":"data:image/png;base64,AAAA"}"#,
            &cookie,
            &csrf,
        );
        let response = app.oneshot(request).await.unwrap();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers().get(header::RETRY_AFTER).unwrap(), "1");
        drop(held);
    }

    #[tokio::test]
    async fn upload_waits_for_permit_and_then_proceeds() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_secs(1));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let (app, cookie, csrf) = admin_app_with_limiter("secret", limiter).await;

        let handle = tokio::spawn(async move {
            let request = upload_request(
                r#"{"base64_img":"data:image/png;base64,@@@@"}"#,
                &cookie,
                &csrf,
            );
            app.oneshot(request).await.unwrap().status()
        });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(held);

        assert_eq!(handle.await.unwrap(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unauthorized_upload_does_not_take_a_permit() {
        let limiter = UploadLimiter::with_timeout(1, std::time::Duration::from_millis(50));
        let held = limiter.semaphore.clone().acquire_owned().await.unwrap();
        let app = app_with_token_and_limiter("secret", limiter);

        for auth in [None, Some("Bearer secret")] {
            let mut builder = Request::builder()
                .method("POST")
                .uri("/upload")
                .header("content-type", "application/json");
            if let Some(value) = auth {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let request = builder
                .body(Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        drop(held);
    }

    #[tokio::test]
    async fn v2_upload_rejects_bad_content_type_body_and_size() {
        let (store, base) = temp_media_store();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store,
        );
        for (content_type, body, expected, label) in [
            (
                None,
                sample_png(2, 2),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "missing content type",
            ),
            (
                Some("application/json"),
                sample_png(2, 2),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json content type",
            ),
            (
                Some("image/png"),
                b"not-an-image".to_vec(),
                StatusCode::BAD_REQUEST,
                "invalid png bytes",
            ),
            (
                Some("image/jpeg"),
                sample_png(2, 2),
                StatusCode::BAD_REQUEST,
                "mismatched mime",
            ),
            (
                Some("image/png"),
                Vec::new(),
                StatusCode::BAD_REQUEST,
                "empty body",
            ),
            (
                Some("image/png"),
                vec![0u8; MAX_IMAGE_BYTES + 1],
                StatusCode::PAYLOAD_TOO_LARGE,
                "oversized body",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(v2_upload_request(content_type, body))
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{label}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{label}"
            );
        }
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn legacy_upload_exposes_id_mapping_and_old_access_is_original_only() {
        let (store, base) = temp_media_store();
        let state = test_auth_state();
        let (cookie, csrf) = admin_session_cookie(&state).await;
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            store.clone(),
        );
        let png = sample_png(4, 3);
        let body = serde_json::json!({
            "base64_img": format!("data:image/png;base64,{}", base64::encode(&png))
        })
        .to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/upload")
                    .header("content-type", "application/json")
                    .header(header::COOKIE, &cookie)
                    .header(CSRF_HEADER, &csrf)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let uri = json["uri"].as_str().unwrap().to_string();
        let relative = uri.trim_start_matches("/uploads/").to_string();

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
        let id = json["items"][0]["id"].as_str().unwrap().to_string();
        assert!(is_valid_media_id(&id));
        assert_eq!(json["items"][0]["url"], format!("/i/{}", id));
        assert_eq!(json["items"][0]["uri"], uri);
        let stem = std::path::Path::new(&relative)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap();
        assert_eq!(Uuid::parse_str(stem).unwrap().to_simple().to_string(), id);

        // 旧上传/列表接口不能使用 API Key Bearer
        for (method, path, body) in [
            ("GET", "/api/images", Body::empty()),
            (
                "POST",
                "/api/upload",
                Body::from(r#"{"base64_img":"data:image/png;base64,AAAA"}"#),
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::AUTHORIZATION, "Bearer secret")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        }

        // 旧路径只返回原图，不协商 WebP
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&uri)
                    .header(header::ACCEPT, "image/webp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png.as_slice());

        // 同一旧上传文件可通过无后缀 /i/{id} 跳转到带后缀缓存 URL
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
        assert_eq!(&body[0..4], b"RIFF");
        let _ = fs::remove_dir_all(&base).await;
    }
}
