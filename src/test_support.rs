pub(crate) use crate::api::*;
pub(crate) use crate::api_keys::*;
pub(crate) use crate::auth::*;
pub(crate) use crate::media::*;
pub(crate) use crate::public_images::*;
pub(crate) use crate::uploads::*;
pub(crate) use axum::{
    http::{header, Request},
    Router,
};
pub(crate) use hyper::{Body, Response, StatusCode};
pub(crate) use image::codecs::jpeg::JpegEncoder;
pub(crate) use rusqlite::{params, Connection};
pub(crate) use std::path::PathBuf;
pub(crate) use tokio::fs;
pub(crate) use tower::ServiceExt;
pub(crate) use uuid::Uuid;

pub(crate) fn app_with_token(api_key: &str) -> Router {
    app_with_token_and_limiter(api_key, UploadLimiter::new(MAX_CONCURRENT_UPLOADS))
}

pub(crate) fn app_with_token_and_limiter(api_key: &str, limiter: UploadLimiter) -> Router {
    app_with_token_and_limiter_and_auth(
        api_key,
        limiter,
        AuthState::new(
            std::env::temp_dir().join(format!("img-server-auth-{}.json", Uuid::new_v4())),
            AuthRecord::default(),
            false,
        ),
    )
}

pub(crate) fn test_media_store() -> MediaStore {
    let base = std::env::temp_dir().join(format!("img-server-media-{}", Uuid::new_v4()));
    MediaStore::in_memory(
        PathBuf::from("uploads"),
        base.join("thumbnails"),
        base.join("webp"),
    )
    .expect("in-memory media store")
}

pub(crate) fn app_with_token_and_limiter_and_auth(
    api_key: &str,
    limiter: UploadLimiter,
    auth_state: AuthState,
) -> Router {
    app_with_token_limiter_auth_media(api_key, limiter, auth_state, test_media_store())
}

pub(crate) fn app_with_token_limiter_auth_media(
    api_key: &str,
    limiter: UploadLimiter,
    auth_state: AuthState,
    media_store: MediaStore,
) -> Router {
    crate::build_app(
        auth_state,
        media_store,
        limiter,
        ApiKeyStore::with_test_key(api_key),
    )
}

pub(crate) fn app_with_token_limiter_auth_media_and_api_keys(
    _token: &str,
    limiter: UploadLimiter,
    auth_state: AuthState,
    media_store: MediaStore,
    api_keys: ApiKeyStore,
) -> Router {
    crate::build_app(auth_state, media_store, limiter, api_keys)
}

pub(crate) fn app_with_api_keys(
    token: &str,
    auth_state: AuthState,
    media_store: MediaStore,
    api_keys: ApiKeyStore,
) -> Router {
    app_with_token_limiter_auth_media_and_api_keys(
        token,
        UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
        auth_state,
        media_store,
        api_keys,
    )
}

pub(crate) async fn admin_session_cookie(auth_state: &AuthState) -> (String, String) {
    let (id, session) = auth_state.create_session("admin", false).await.unwrap();
    (
        format!("{}={}", SESSION_COOKIE_NAME, id),
        session.csrf_token,
    )
}

pub(crate) async fn admin_app_with_limiter(
    api_key: &str,
    limiter: UploadLimiter,
) -> (Router, String, String) {
    let state = test_auth_state();
    let (cookie, csrf) = admin_session_cookie(&state).await;
    let app = app_with_token_limiter_auth_media(api_key, limiter, state, test_media_store());
    (app, cookie, csrf)
}

pub(crate) async fn temp_api_key_store() -> (ApiKeyStore, PathBuf) {
    let base = std::env::temp_dir().join(format!("img-api-keys-test-{}", Uuid::new_v4()));
    let store = ApiKeyStore::load(base.join("api_keys.json")).await.unwrap();
    (store, base)
}

pub(crate) fn upload_request(body: &'static str, cookie: &str, csrf: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/upload")
        .header("content-type", "application/json")
        .header(header::COOKIE, cookie)
        .header(CSRF_HEADER, csrf)
        .body(Body::from(body))
        .unwrap()
}

pub(crate) fn test_auth_state() -> AuthState {
    AuthState::new(
        std::env::temp_dir().join(format!("img-server-auth-{}.json", Uuid::new_v4())),
        AuthRecord::default(),
        false,
    )
}

pub(crate) fn app_with_auth_state(token: &str, auth: AuthState) -> Router {
    app_with_token_and_limiter_and_auth(token, UploadLimiter::new(MAX_CONCURRENT_UPLOADS), auth)
}

pub(crate) async fn login_request(
    app: &Router,
    username: &str,
    password: &str,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let body = serde_json::json!({ "username": username, "password": password }).to_string();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/session")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let cookie = response
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, cookie, json)
}

pub(crate) fn sample_png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

pub(crate) async fn get_with_accept(
    app: &Router,
    uri: &str,
    accept: Option<&str>,
) -> Response<axum::body::BoxBody> {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(accept) = accept {
        builder = builder.header(header::ACCEPT, accept);
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

pub(crate) fn temp_media_store() -> (MediaStore, PathBuf) {
    let base = std::env::temp_dir().join(format!("img-media-test-{}", Uuid::new_v4()));
    let uploads = base.join("uploads");
    std::fs::create_dir_all(&uploads).unwrap();
    let store = MediaStore::open(
        uploads.clone(),
        base.join("images.db"),
        base.join("thumbnails"),
        base.join("webp"),
    )
    .unwrap();
    (store, base)
}

pub(crate) fn v2_upload_request(content_type: Option<&str>, body: Vec<u8>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/v2/images")
        .header(header::AUTHORIZATION, "Bearer secret");
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    builder.body(Body::from(body)).unwrap()
}
