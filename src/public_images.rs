use crate::http::*;
use crate::media::*;
use axum::{
    body::Bytes,
    extract::{Extension, Path},
    http::{header, HeaderMap, HeaderValue},
};
use hyper::{Body, Response, StatusCode};
use std::path::PathBuf;
use tokio::fs;
use tokio::io::AsyncReadExt;

pub(crate) const PUBLIC_IMAGE_CACHE_CONTROL: &str = "public, max-age=86400, immutable";

pub(crate) fn content_type_for(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

pub(crate) fn not_found() -> Response<Body> {
    let mut response = Response::new(Body::from("Not Found"));
    *response.status_mut() = StatusCode::NOT_FOUND;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) fn strip_wildcard_prefix(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path)
}

pub(crate) fn sanitize_upload_path(path: &str) -> Option<std::path::PathBuf> {
    // 保持原有语义：任何包含 ".."、NUL 或绝对路径的输入都拒绝。
    if path.contains("..") || path.contains('\0') || path.is_empty() || path.starts_with('/') {
        return None;
    }

    // 按路径组件再检查一次，避免 Windows 根路径/盘符覆盖 uploads 前缀。
    let relative_path = std::path::Path::new(path);
    if relative_path.components().any(|component| {
        matches!(
            component,
            std::path::Component::CurDir
                | std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return None;
    }
    Some(relative_path.to_path_buf())
}

pub(crate) async fn resolve_existing_upload_file(
    root: &std::path::Path,
    relative: &std::path::Path,
) -> Result<PathBuf, StatusCode> {
    let components: Vec<_> = relative.components().collect();
    if components.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(part) = component else {
            return Err(StatusCode::NOT_FOUND);
        };
        current.push(part);
        let metadata = match fs::symlink_metadata(&current).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StatusCode::NOT_FOUND);
            }
            Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let file_type = metadata.file_type();
        if index + 1 < components.len() {
            if !file_type.is_dir() || file_type.is_symlink() {
                return Err(StatusCode::NOT_FOUND);
            }
        } else if !file_type.is_file() || file_type.is_symlink() {
            return Err(StatusCode::NOT_FOUND);
        }
    }
    Ok(current)
}

pub(crate) fn accepts_webp(headers: &HeaderMap) -> bool {
    for value in headers.get_all(header::ACCEPT).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for item in text.split(',') {
            let mut parts = item.split(';');
            let media = parts.next().unwrap_or_default().trim();
            if !media.eq_ignore_ascii_case("image/webp") {
                continue;
            }
            let mut quality = 1.0_f32;
            for parameter in parts {
                let Some((key, value)) = parameter.trim().split_once('=') else {
                    continue;
                };
                if key.trim().eq_ignore_ascii_case("q") {
                    if let Ok(parsed) = value.trim().parse::<f32>() {
                        quality = parsed;
                    }
                }
            }
            if quality > 0.0 {
                return true;
            }
        }
    }
    false
}

pub(crate) async fn stream_original_file(
    full_path: &std::path::Path,
    content_type: &str,
) -> Response<Body> {
    let metadata = match fs::metadata(full_path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return not_found(),
    };
    let mut file = match fs::File::open(full_path).await {
        Ok(file) => file,
        Err(_) => return not_found(),
    };
    let (mut sender, body) = Body::channel();
    tokio::spawn(async move {
        let mut buffer = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        loop {
            match file.read(&mut buffer).await {
                Ok(0) => break,
                Ok(read) => {
                    if sender
                        .send_data(Bytes::copy_from_slice(&buffer[..read]))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => {
                    sender.abort();
                    break;
                }
            }
        }
    });

    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(metadata.len()));
    let content_type_value = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type_value);
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PUBLIC_IMAGE_CACHE_CONTROL),
    );
    response
}

pub(crate) async fn serve_image(
    Extension(store): Extension<MediaStore>,
    Path(path): Path<String>,
) -> Response<Body> {
    let relative_path = match sanitize_upload_path(strip_wildcard_prefix(&path)) {
        Some(path) => path,
        None => return not_found(),
    };
    let full_path = store.uploads_root.join(&relative_path);
    let content_type = content_type_for(relative_path.to_str().unwrap_or_default());
    stream_original_file(&full_path, content_type).await
}

pub(crate) fn record_mime(record: &MediaRecord) -> String {
    if record.mime.is_empty() {
        mime_for_format(&record.format).to_string()
    } else {
        record.mime.clone()
    }
}

pub(crate) fn split_public_image_path(raw: &str) -> Option<(&str, Option<&str>)> {
    let raw = strip_wildcard_prefix(raw);
    match raw.split_once('.') {
        None => Some((raw, None)),
        Some((id, ext)) => {
            if id.is_empty() || ext.is_empty() || ext.contains('.') {
                None
            } else {
                Some((id, Some(ext)))
            }
        }
    }
}

pub(crate) async fn resolve_record_relative_path(
    store: &MediaStore,
    record: &MediaRecord,
) -> Result<PathBuf, StatusCode> {
    let relative_path = sanitize_upload_path(&record.path).ok_or(StatusCode::NOT_FOUND)?;
    resolve_existing_upload_file(&store.uploads_root, &relative_path).await?;
    Ok(relative_path)
}

pub(crate) fn redirect_location_for_record(
    record: &MediaRecord,
    mime: &str,
    headers: &HeaderMap,
) -> Option<String> {
    let extension = match mime {
        "image/png" => {
            if accepts_webp(headers) {
                "webp"
            } else {
                "png"
            }
        }
        "image/jpeg" => {
            if accepts_webp(headers) {
                "webp"
            } else {
                "jpg"
            }
        }
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    Some(format!("/i/{}.{}", record.id, extension))
}

pub(crate) fn webp_bytes_response(bytes: Vec<u8>) -> Response<Body> {
    let len = bytes.len();
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PUBLIC_IMAGE_CACHE_CONTROL),
    );
    response
}

pub(crate) async fn serve_suffixed_image(
    store: &MediaStore,
    relative_path: &std::path::Path,
    mime: &str,
    extension: &str,
) -> Response<Body> {
    let full_path = store.uploads_root.join(relative_path);
    match extension {
        "webp" => {
            if matches!(mime, "image/png" | "image/jpeg") {
                if let Ok(webp_path) = store.cached_webp(relative_path.to_path_buf()).await {
                    if let Ok(bytes) = fs::read(&webp_path).await {
                        return webp_bytes_response(bytes);
                    }
                }
            } else if mime != "image/webp" {
                return empty_response(StatusCode::NOT_ACCEPTABLE);
            }
            stream_original_file(&full_path, mime).await
        }
        "png" if mime == "image/png" => stream_original_file(&full_path, "image/png").await,
        "jpg" | "jpeg" if mime == "image/jpeg" => {
            stream_original_file(&full_path, "image/jpeg").await
        }
        "gif" if mime == "image/gif" => stream_original_file(&full_path, "image/gif").await,
        _ => not_found(),
    }
}

pub(crate) async fn serve_public_image(
    Extension(store): Extension<MediaStore>,
    Path(raw_path): Path<String>,
    headers: HeaderMap,
) -> Response<Body> {
    let Some((id, suffix)) = split_public_image_path(&raw_path) else {
        return not_found();
    };
    let record = match store.lookup_by_id(id) {
        Ok(Some(record)) => record,
        Ok(None) => return not_found(),
        Err(error) => {
            eprintln!("failed to lookup image {}: {}", id, error);
            return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let relative_path = match resolve_record_relative_path(&store, &record).await {
        Ok(path) => path,
        Err(status) => return empty_response(status),
    };
    let mime = record_mime(&record);
    match suffix {
        None => {
            let Some(location) = redirect_location_for_record(&record, &mime, &headers) else {
                return not_found();
            };
            let Ok(location_value) = HeaderValue::from_str(&location) else {
                return empty_response(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let mut response = empty_response(StatusCode::FOUND);
            response
                .headers_mut()
                .insert(header::LOCATION, location_value);
            response
        }
        Some(extension) => serve_suffixed_image(&store, &relative_path, &mime, extension).await,
    }
}

/// 流式返回文件时每次读取的块大小。
pub(crate) const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    #[tokio::test]
    async fn uploads_route_stays_public_without_token() {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/uploads/missing-{}.png", Uuid::new_v4()))
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn uploads_route_rejects_encoded_traversal() {
        let request = Request::builder()
            .method("GET")
            .uri("/uploads/%2e%2e/Cargo.toml")
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn serve_image_streams_file_with_content_type() {
        fs::create_dir_all("uploads").await.unwrap();
        let file_name = format!("test-{}.png", Uuid::new_v4());
        let file_path = std::path::Path::new("uploads").join(&file_name);
        fs::write(&file_path, b"png-bytes").await.unwrap();

        let request = Request::builder()
            .method("GET")
            .uri(format!("/uploads/{}", file_name))
            .body(Body::empty())
            .unwrap();

        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(response.headers().get(header::CONTENT_LENGTH).unwrap(), "9");
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], b"png-bytes");

        let _ = fs::remove_file(&file_path).await;
    }

    #[test]
    fn content_type_for_maps_supported_extensions() {
        assert_eq!(content_type_for("a.png"), "image/png");
        assert_eq!(content_type_for("a.webp"), "image/webp");
        assert_eq!(content_type_for("a.jpg"), "image/jpeg");
        assert_eq!(content_type_for("a.jpeg"), "image/jpeg");
        assert_eq!(content_type_for("a.gif"), "image/gif");
        assert_eq!(content_type_for("a.PNG"), "image/png");
        assert_eq!(content_type_for("a.bin"), "application/octet-stream");
    }

    #[tokio::test]
    async fn thumbnail_requires_auth_caches_jpeg_and_cleans_on_delete() {
        let (store, base) = temp_media_store();
        let relative = "2026/12/18/big.png";
        let source = store.uploads_root.join(relative);
        fs::create_dir_all(source.parent().unwrap()).await.unwrap();
        fs::write(&source, sample_png(900, 600)).await.unwrap();
        store.index_relative(relative).unwrap();
        let v2_list = store.query_images_v2(&ImageListQuery::default()).unwrap();
        let media_id = v2_list.items[0].id.clone();
        let media_uri = format!("/i/{}", media_id);
        let v2_thumb_uri = format!("/api/v2/images/{}/thumbnail", media_id);
        let thumb_path = cache_file_path(&store.thumb_dir, std::path::Path::new(relative), "jpg");
        let webp_path = cache_file_path(&store.webp_dir, std::path::Path::new(relative), "webp");
        let state = test_auth_state();
        let (cookie, _) = admin_session_cookie(&state).await;
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            state,
            store.clone(),
        );
        let thumbnail_uri = format!("/api/thumbnail?path={}", encode_query_value(relative));

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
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
                    .uri(&thumbnail_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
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
                    .uri("/thumbnails/2026/12/18/big.png")
                    .header(header::AUTHORIZATION, "Bearer secret")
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
                    .uri(format!("/thumbnail?path={}", encode_query_value(relative)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/api/thumbnail?path={}", encode_query_value(relative))
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
                    .header(header::COOKIE, &cookie)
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
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.starts_with(&[0xFF, 0xD8]));
        let thumb = image::load_from_memory(&body).unwrap();
        assert!(thumb.width() <= THUMBNAIL_MAX_SIDE && thumb.height() <= THUMBNAIL_MAX_SIDE);
        assert_eq!(thumb.width(), THUMBNAIL_MAX_SIDE);
        assert!(thumb_path.exists());

        // v2 缩略图鉴权与返回
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&v2_thumb_uri)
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
                    .uri(&v2_thumb_uri)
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

        // source updated -> regenerate
        fs::write(&source, sample_png(100, 50)).await.unwrap();
        use std::time::{Duration as StdDuration, SystemTime};
        std::fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + StdDuration::from_secs(2_000_000_000))
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&thumbnail_uri)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let thumb = image::load_from_memory(&body).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (100, 50));

        // 旧 /uploads 路径降级为只返回原图，不再协商 WebP 或发送 Vary
        let original = fs::read(&source).await.unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/uploads/{}", relative))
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
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/uploads/{}", relative))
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
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());
        assert!(!webp_path.exists());

        // 新 /i/{id}：无后缀返回 302，按 Accept 与源格式指向带后缀 URL
        let response = get_with_accept(&app, &media_uri, None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.png", media_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert!(response.headers().get("vary").is_none());

        for accept in ["*/*", "image/webp;q=0", "image/png,image/*;q=0.8"] {
            let response = get_with_accept(&app, &media_uri, Some(accept)).await;
            assert_eq!(response.status(), StatusCode::FOUND);
            assert_eq!(
                response.headers().get(header::LOCATION).unwrap(),
                format!("/i/{}.png", media_id).as_str()
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }

        let response = get_with_accept(&app, &media_uri, Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", media_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(response.headers().get("vary").is_none());

        // 带后缀：PNG 原图与 WebP 输出均缓存 1 天且无 Vary
        let webp_uri = format!("/i/{}.webp", media_id);
        let response = get_with_accept(&app, &webp_uri, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let content_length = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let webp_body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(content_length, webp_body.len());
        assert!(webp_body.len() >= 12);
        assert_eq!(&webp_body[0..4], b"RIFF");
        assert_eq!(&webp_body[8..12], b"WEBP");
        assert!(webp_path.exists());

        let png_uri = format!("/i/{}.png", media_id);
        let response = get_with_accept(&app, &png_uri, Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], original.as_slice());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v2/images/{}", media_id))
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!thumb_path.exists());
        assert!(!webp_path.exists());
        assert_eq!(
            store
                .query_images(&ImageListQuery::default())
                .unwrap()
                .total,
            0
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&media_uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(&v2_thumb_uri)
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let _ = fs::remove_dir_all(&base).await;
    }

    #[tokio::test]
    async fn suffixed_image_routes_cover_formats_and_fallback() {
        let (store, base) = temp_media_store();
        let gif_relative = "2026/12/18/anim.gif";
        let gif_path = store.uploads_root.join(gif_relative);
        fs::create_dir_all(gif_path.parent().unwrap())
            .await
            .unwrap();
        let gif_bytes = base64::decode("R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==").unwrap();
        fs::write(&gif_path, &gif_bytes).await.unwrap();
        store.index_relative(gif_relative).unwrap();

        let webp_relative = "2026/12/18/already.webp";
        let already = webp::Encoder::from_rgb(&[255, 0, 0], 1, 1)
            .encode_simple(false, 80.0)
            .unwrap();
        let already_bytes: &[u8] = &already;
        let webp_path = store.uploads_root.join(webp_relative);
        fs::write(&webp_path, already_bytes).await.unwrap();
        store.index_relative(webp_relative).unwrap();

        let jpeg_relative = "2026/12/18/photo.jpg";
        let jpeg_image = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 100, 50]));
        let mut jpeg_bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg_bytes, 85)
            .encode_image(&jpeg_image)
            .unwrap();
        let jpeg_path = store.uploads_root.join(jpeg_relative);
        fs::write(&jpeg_path, &jpeg_bytes).await.unwrap();
        store.index_relative(jpeg_relative).unwrap();

        let items = store
            .query_images_v2(&ImageListQuery::default())
            .unwrap()
            .items;
        let gif_id = items
            .iter()
            .find(|item| item.path == gif_relative)
            .unwrap()
            .id
            .clone();
        let webp_id = items
            .iter()
            .find(|item| item.path == webp_relative)
            .unwrap()
            .id
            .clone();
        let jpeg_id = items
            .iter()
            .find(|item| item.path == jpeg_relative)
            .unwrap()
            .id
            .clone();
        let app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            store.clone(),
        );

        // GIF：无后缀总是跳 .gif，即使 Accept 支持 WebP；.webp 返回 406
        let response = get_with_accept(&app, &format!("/i/{}", gif_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.gif", gif_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&app, &format!("/i/{}.gif", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/gif"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], gif_bytes.as_slice());
        let response = get_with_accept(&app, &format!("/i/{}.webp", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
        let response = get_with_accept(&app, &format!("/i/{}.png", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // 已有 WebP：无后缀跳 .webp，.webp 原样返回，.png 不匹配
        let response = get_with_accept(&app, &format!("/i/{}", webp_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", webp_id).as_str()
        );
        let response = get_with_accept(&app, &format!("/i/{}.webp", webp_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], already_bytes);
        let response = get_with_accept(&app, &format!("/i/{}.png", webp_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // JPEG：无 Accept 跳 .jpg，支持 WebP 时跳 .webp；.jpg/.jpeg 返回原图
        let response = get_with_accept(&app, &format!("/i/{}", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.jpg", jpeg_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&app, &format!("/i/{}", jpeg_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", jpeg_id).as_str()
        );
        for ext in ["jpg", "jpeg"] {
            let response = get_with_accept(&app, &format!("/i/{}.{}", jpeg_id, ext), None).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                "image/jpeg"
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "public, max-age=86400, immutable"
            );
            assert!(response.headers().get("vary").is_none());
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            assert_eq!(&body[..], jpeg_bytes.as_slice());
        }
        let response = get_with_accept(&app, &format!("/i/{}.webp", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/webp"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert!(body.len() >= 12);
        assert_eq!(&body[0..4], b"RIFF");
        assert_eq!(&body[8..12], b"WEBP");
        let response = get_with_accept(&app, &format!("/i/{}.png", jpeg_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // 不支持后缀与多点路径返回 404
        let response = get_with_accept(&app, &format!("/i/{}.bmp", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = get_with_accept(&app, &format!("/i/{}.webp.png", gif_id), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // cache directory blocked by a file -> fall back to original png
        let blocker = base.join("blocked-webp");
        fs::write(&blocker, b"not a dir").await.unwrap();
        let bad_store = MediaStore::in_memory(
            store.uploads_root.as_ref().clone(),
            base.join("thumbnails"),
            blocker,
        )
        .unwrap();
        let png_relative = "2026/12/18/fail.png";
        let png_path = store.uploads_root.join(png_relative);
        let png_bytes = sample_png(4, 4);
        fs::write(&png_path, &png_bytes).await.unwrap();
        bad_store.index_relative(png_relative).unwrap();
        let png_id = bad_store
            .query_images_v2(&ImageListQuery::default())
            .unwrap()
            .items[0]
            .id
            .clone();
        let bad_app = app_with_token_limiter_auth_media(
            "secret",
            UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
            test_auth_state(),
            bad_store,
        );
        let response =
            get_with_accept(&bad_app, &format!("/i/{}", png_id), Some("image/webp")).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            format!("/i/{}.webp", png_id).as_str()
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let response = get_with_accept(&bad_app, &format!("/i/{}.webp", png_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=86400, immutable"
        );
        assert!(response.headers().get("vary").is_none());
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png_bytes.as_slice());
        let response = get_with_accept(&bad_app, &format!("/i/{}.png", png_id), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], png_bytes.as_slice());
        let _ = fs::remove_dir_all(&base).await;
    }
}
