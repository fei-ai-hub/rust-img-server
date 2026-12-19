mod api;
mod auth;
mod http;
mod media;
mod public_images;
#[cfg(test)]
mod test_support;
mod uploads;

use axum::{
    routing::{get, post},
    AddExtensionLayer, Router,
};
use std::net::SocketAddr;
use std::path::PathBuf;

use crate::api::{api_router, legacy_thumbnail_redirect};
use crate::auth::{
    load_token, AuthState, TokenConfig, AUTH_FILE_DEFAULT, AUTH_FILE_ENV, COOKIE_SECURE_ENV,
};
use crate::http::{app_css, app_js, healthz, index_html, readyz};
use crate::media::MediaStore;
use crate::public_images::{serve_image, serve_public_image};
use crate::uploads::{upload, UploadLimiter, MAX_CONCURRENT_UPLOADS};

pub(crate) fn build_app(
    token: TokenConfig,
    auth_state: AuthState,
    media_store: MediaStore,
    limiter: UploadLimiter,
) -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/assets/app.css", get(app_css))
        .route("/assets/app.js", get(app_js))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/upload", post(upload))
        .route("/thumbnail", get(legacy_thumbnail_redirect))
        .route("/uploads/*path", get(serve_image))
        .route("/i/*id", get(serve_public_image))
        .nest("/api", api_router())
        .layer(AddExtensionLayer::new(token))
        .layer(AddExtensionLayer::new(auth_state))
        .layer(AddExtensionLayer::new(media_store))
        .layer(AddExtensionLayer::new(limiter))
}

#[tokio::main]
async fn main() {
    env_logger::init();

    let token = match load_token() {
        Ok(token) => token,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };
    let auth_path = std::env::var(AUTH_FILE_ENV)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(AUTH_FILE_DEFAULT));
    let cookie_secure = std::env::var(COOKIE_SECURE_ENV)
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let auth_state = match AuthState::load(auth_path, cookie_secure).await {
        Ok(state) => state,
        Err(error) => {
            eprintln!("{}", error);
            std::process::exit(1);
        }
    };
    let db_path = std::env::var("RUST_IMG_SERVER_DB_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/images.db"));
    let thumb_dir = std::env::var("RUST_IMG_SERVER_THUMB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/thumbnails"));
    let webp_dir = std::env::var("RUST_IMG_SERVER_WEBP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/webp"));
    let media_store = match MediaStore::open(PathBuf::from("uploads"), db_path, thumb_dir, webp_dir)
    {
        Ok(store) => store,
        Err(error) => {
            eprintln!("{}", error);
            std::process::exit(1);
        }
    };

    let app = build_app(
        token,
        auth_state,
        media_store,
        UploadLimiter::new(MAX_CONCURRENT_UPLOADS),
    );

    let addr = SocketAddr::from(([0, 0, 0, 0], 3000));
    println!("Listening on http://{}", addr);
    axum::Server::bind(&addr)
        .serve(app.into_make_service())
        .await
        .unwrap();
}
