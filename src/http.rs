use axum::http::{header, HeaderName, HeaderValue};
use hyper::{Body, Response, StatusCode};
use serde::Serialize;

pub(crate) const INDEX_HTML: &str = include_str!("../web/index.html");
pub(crate) const APP_CSS: &str = include_str!("../web/app.css");
pub(crate) const APP_JS: &str = include_str!("../web/app.js");
pub(crate) const STATIC_CSP: &str = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'";

pub(crate) fn json_response<T: Serialize>(
    status: StatusCode,
    value: &T,
    cookie: Option<String>,
) -> Response<Body> {
    let body = match serde_json::to_vec(value) {
        Ok(body) => body,
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, None),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(cookie) = cookie {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.insert(header::SET_COOKIE, value);
        }
    }
    response
}

pub(crate) fn empty_response(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) fn error_response(status: StatusCode, error: Option<&str>) -> Response<Body> {
    match error {
        Some(error) => json_response(status, &serde_json::json!({ "error": error }), None),
        None => empty_response(status),
    }
}

pub(crate) fn unauthorized_response() -> Response<Body> {
    let mut response = empty_response(StatusCode::UNAUTHORIZED);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

pub(crate) fn forbidden_response() -> Response<Body> {
    empty_response(StatusCode::FORBIDDEN)
}

pub(crate) fn too_many_requests_response(retry_after: u64) -> Response<Body> {
    let mut response = empty_response(StatusCode::TOO_MANY_REQUESTS);
    if let Ok(value) = HeaderValue::from_str(&retry_after.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

pub(crate) fn static_response(content_type: &'static str, body: &'static str) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(STATIC_CSP),
    );
    response
}

pub(crate) async fn index_html() -> Response<Body> {
    static_response("text/html; charset=utf-8", INDEX_HTML)
}

pub(crate) async fn app_css() -> Response<Body> {
    static_response("text/css; charset=utf-8", APP_CSS)
}

pub(crate) async fn app_js() -> Response<Body> {
    static_response("application/javascript; charset=utf-8", APP_JS)
}

pub(crate) fn force_api_no_store(
    mut response: Response<axum::body::BoxBody>,
) -> Response<axum::body::BoxBody> {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(crate) fn health_response(value: serde_json::Value) -> Response<Body> {
    let mut response = json_response(StatusCode::OK, &value, None);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) async fn healthz() -> Response<Body> {
    health_response(serde_json::json!({ "status": "ok" }))
}

pub(crate) async fn readyz() -> Response<Body> {
    health_response(serde_json::json!({ "status": "ready" }))
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use crate::test_support::*;

    #[tokio::test]
    async fn healthz_returns_ok_without_auth() {
        let request = Request::builder()
            .method("GET")
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"status":"ok"}"#);
    }

    #[tokio::test]
    async fn readyz_returns_ready_without_auth() {
        let request = Request::builder()
            .method("GET")
            .uri("/readyz")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        assert_eq!(&body[..], br#"{"status":"ready"}"#);
    }

    #[tokio::test]
    async fn api_routes_are_private_no_store_and_aliases_work() {
        let app = app_with_token("secret");

        for (method, uri, body) in [
            ("GET", "/api/images", Body::empty()),
            ("GET", "/api/session", Body::empty()),
            ("GET", "/api/thumbnail?path=nope.png", Body::empty()),
            ("POST", "/api/upload", Body::from("{}")),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-store",
                "{uri}"
            );
        }

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/upload")
                    .header("content-type", "application/json")
                    .header(header::AUTHORIZATION, "Bearer secret")
                    .body(Body::from("not-json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, no-store"
        );

        for (uri, expected_location) in [
            (
                "/thumbnail?path=2026%2F12%2F18%2Fa.png",
                "/api/thumbnail?path=2026%2F12%2F18%2Fa.png",
            ),
            ("/thumbnail", "/api/thumbnail"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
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
                expected_location
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-store"
            );
        }
    }

    #[tokio::test]
    async fn index_serves_embedded_html_with_security_headers() {
        let request = Request::builder()
            .method("GET")
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        let csp = response
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("script-src 'self'"));
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
        let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains("/assets/app.js?v="));
        assert!(html.contains("/assets/app.css?v="));
        assert!(html.contains("id=\"image-grid\""));
        assert!(html.contains("id=\"login-form\""));
        assert!(html.contains("id=\"password-form\""));
        assert!(html.contains("id=\"upload-input\""));
        assert!(html.contains("id=\"pagination\""));
        assert!(html.contains("id=\"confirm-dialog\""));
        assert!(html.contains("method=\"post\""));
        assert!(!html.contains("首次登录密码为空"));
        assert!(!html.contains("首次登录可留空"));
    }

    #[tokio::test]
    async fn static_assets_have_no_inline_script_or_external_cdn() {
        let html_response = app_with_token("secret")
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let html = hyper::body::to_bytes(html_response.into_body())
            .await
            .unwrap();
        let html = std::str::from_utf8(&html).unwrap();
        assert!(!html.contains("onclick="));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<style"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));

        for uri in ["/assets/app.css", "/assets/app.js"] {
            let response = app_with_token("secret")
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = hyper::body::to_bytes(response.into_body()).await.unwrap();
            let text = std::str::from_utf8(&body).unwrap();
            assert!(!text.contains("http://"), "external url in {uri}");
            assert!(!text.contains("https://"), "external url in {uri}");
            if uri.ends_with(".css") {
                assert!(text.contains(".confirm-dialog"));
            }
            if uri.ends_with(".js") {
                assert!(!text.contains("sessionStorage"));
                assert!(text.contains("/api/session"));
                assert!(text.contains("X-CSRF-Token"));
                assert!(text.contains("function loadSession("));
                assert!(text.contains("loadSession();"));
                assert!(text.contains("item.thumbnail_url"));
                assert!(text.contains("/api/v2/images"));
                assert!(text.contains("/i/"));
                assert!(text.contains("![图片]("));
                assert!(text.contains("复制 Markdown"));
                assert!(text.contains("showModal()"));
                assert!(!text.contains("window.confirm"));
                assert!(!text.contains("base64_img"));
            }
        }
    }

    #[tokio::test]
    async fn static_assets_serve_css_and_js() {
        let css = Request::builder()
            .method("GET")
            .uri("/assets/app.css")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(css).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/css; charset=utf-8"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );

        let js = Request::builder()
            .method("GET")
            .uri("/assets/app.js")
            .body(Body::empty())
            .unwrap();
        let response = app_with_token("secret").oneshot(js).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
    }
}
