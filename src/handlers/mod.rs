use crate::models::auth::{DashboardData, LoginRequest, PasswordChangeRequest};
use crate::services::{auth::AuthService, monitor::MonitorService};
use askama::Template;
use axum::{
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::{fs, io::AsyncReadExt, sync::RwLock};
use tower_cookies::{
    cookie::{time::Duration, SameSite},
    Cookie, CookieManagerLayer, Cookies,
};
const HOST: &str = "127.0.0.1:5001";
const MAX_DOWNLOAD: u64 = 8 * 1024 * 1024;
#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate;
#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    status: Vec<String>,
    anomalies: Vec<String>,
    has_anomaly: bool,
}
#[derive(Template)]
#[template(path = "downloads.html")]
struct DownloadsTemplate {
    files: Vec<DownloadFileInfo>,
}
#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsTemplate;
struct DownloadFileInfo {
    name: String,
    size: u64,
    modified: String,
}
#[derive(Clone)]
struct AppState {
    monitor: Arc<RwLock<MonitorService>>,
    auth: Arc<AuthService>,
    tls: bool,
}
pub fn create_app(monitor: Arc<RwLock<MonitorService>>, auth: Arc<AuthService>) -> Router {
    let state = AppState {
        monitor,
        auth,
        tls: std::env::var_os("MONITOR_TLS").is_some(),
    };
    Router::new()
        .route("/logout", post(logout_handler))
        .route("/dashboard", get(dashboard_page))
        .route("/downloads", get(downloads_page))
        .route("/download/:filename", get(download_file))
        .route("/settings", get(settings_page).post(settings_handler))
        .route("/api/status", get(api_status))
        .route("/api/metrics", get(api_metrics))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ))
        .route("/", get(|| async { Redirect::to("/login") }))
        .route("/login", get(login_page).post(login_handler))
        .layer(DefaultBodyLimit::max(4096))
        .layer(CookieManagerLayer::new())
        .layer(middleware::from_fn_with_state(state.clone(), check_origin))
        .with_state(state)
}
async fn check_origin(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let origin = if state.tls {
        "https://127.0.0.1:5001"
    } else {
        "http://127.0.0.1:5001"
    };
    let headers = req.headers();
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(HOST)
        || (req.method() == Method::POST
            && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(origin))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    ));
    response
}
async fn require_session(
    State(state): State<AppState>,
    cookies: Cookies,
    req: Request,
    next: Next,
) -> Response {
    if let Some(cookie) = cookies.get("session") {
        if state.auth.verify_token(cookie.value()).await {
            return next.run(req).await;
        }
    }
    StatusCode::UNAUTHORIZED.into_response()
}
fn render(page: impl Template) -> Response {
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
async fn login_page() -> Response {
    render(LoginTemplate)
}
async fn login_handler(
    State(state): State<AppState>,
    cookies: Cookies,
    Form(req): Form<LoginRequest>,
) -> Response {
    let Ok(token) = state.auth.login(req).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let cookie = Cookie::build(("session", token))
        .http_only(true)
        .same_site(SameSite::Strict)
        .secure(state.tls)
        .path("/")
        .max_age(Duration::seconds(state.auth.lifetime.as_secs() as i64))
        .build();
    cookies.add(cookie);
    Redirect::to("/dashboard").into_response()
}
fn clear_cookie(cookies: &Cookies) {
    cookies.remove(Cookie::build(("session", "")).path("/").build());
}
async fn logout_handler(State(state): State<AppState>, cookies: Cookies) -> Redirect {
    if let Some(cookie) = cookies.get("session") {
        state.auth.logout(cookie.value()).await;
    }
    clear_cookie(&cookies);
    Redirect::to("/login")
}
async fn dashboard_page(State(state): State<AppState>) -> Response {
    let monitor = state.monitor.read().await;
    let (anomalies, has_anomaly) = monitor.detect_anomalies();
    render(DashboardTemplate {
        status: monitor.status_report(),
        anomalies,
        has_anomaly,
    })
}
async fn log_metadata() -> Option<std::fs::Metadata> {
    let dir = fs::symlink_metadata("logs").await.ok()?;
    let file = fs::symlink_metadata("logs/app.log").await.ok()?;
    (dir.is_dir() && file.is_file() && file.len() <= MAX_DOWNLOAD).then_some(file)
}
async fn downloads_page() -> Response {
    let mut files = Vec::new();
    if let Some(meta) = log_metadata().await {
        let modified = meta
            .modified()
            .ok()
            .map(chrono::DateTime::<chrono::Utc>::from)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| "UNKNOWN".into());
        files.push(DownloadFileInfo {
            name: "app.log".into(),
            size: meta.len(),
            modified,
        });
    }
    render(DownloadsTemplate { files })
}
async fn download_file(Path(filename): Path<String>) -> Response {
    if filename != "app.log" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if log_metadata().await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(file) = fs::File::open("logs/app.log").await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut content = Vec::new();
    if file
        .take(MAX_DOWNLOAD + 1)
        .read_to_end(&mut content)
        .await
        .is_err()
        || content.len() as u64 > MAX_DOWNLOAD
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, "attachment; filename=app.log"),
        ],
        content,
    )
        .into_response()
}
async fn settings_page() -> Response {
    render(SettingsTemplate)
}
async fn settings_handler(
    State(state): State<AppState>,
    cookies: Cookies,
    Form(req): Form<PasswordChangeRequest>,
) -> Response {
    let Some(cookie) = cookies.get("session") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if state
        .auth
        .change_password(cookie.value(), req)
        .await
        .is_err()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    clear_cookie(&cookies);
    Redirect::to("/login").into_response()
}
async fn api_status(State(state): State<AppState>) -> impl IntoResponse {
    let monitor = state.monitor.read().await;
    let (anomalies, has_anomaly) = monitor.detect_anomalies();
    Json(DashboardData {
        status: monitor.status_report(),
        anomalies,
        has_anomaly,
        graphs: json!({}),
    })
}
#[derive(Deserialize)]
struct MetricsQuery {
    limit: Option<usize>,
}
async fn api_metrics(
    State(state): State<AppState>,
    Query(params): Query<MetricsQuery>,
) -> impl IntoResponse {
    let monitor = state.monitor.read().await;
    let metrics: Vec<_> = monitor
        .get_metrics_history()
        .iter()
        .rev()
        .take(params.limit.unwrap_or(60))
        .collect();
    Json(json!({ "metrics": metrics, "count": metrics.len() }))
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;
    fn app(auth: Arc<AuthService>) -> Router {
        create_app(
            Arc::new(RwLock::new(MonitorService::new(Default::default()))),
            auth,
        )
    }
    #[test]
    fn dashboard_escapes_untrusted_labels() {
        let page = DashboardTemplate {
            status: vec!["<script>".into()],
            anomalies: vec!["<script>".into()],
            has_anomaly: true,
        }
        .render()
        .unwrap();
        assert!(!page.contains("<script>"));
    }
    #[tokio::test]
    async fn anonymous_requests_are_denied() {
        let router = app(Arc::new(AuthService::new(
            String::new(),
            &Default::default(),
        )));
        for path in [
            "/api/status",
            "/api/metrics",
            "/download/app.log",
            "/downloads",
            "/dashboard",
            "/settings",
        ] {
            let request = axum::http::Request::builder()
                .uri(path)
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }
    #[tokio::test]
    async fn traversal_and_cross_origin_post_are_denied() {
        let password = uuid::Uuid::new_v4().to_string();
        let auth = Arc::new(AuthService::new(
            crate::services::auth::hash_password(&password).unwrap(),
            &Default::default(),
        ));
        let token = auth
            .login(LoginRequest {
                username: "admin".into(),
                password,
            })
            .await
            .unwrap();
        let router = app(auth);
        for (method, path, expected) in [
            ("GET", "/api/metrics", StatusCode::OK),
            ("GET", "/download/..%2Fapp.log", StatusCode::FORBIDDEN),
            ("GET", "/download/..%5Capp.log", StatusCode::FORBIDDEN),
            ("POST", "/settings", StatusCode::FORBIDDEN),
        ] {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, HOST)
                .header(header::COOKIE, format!("session={token}"))
                .header(header::ORIGIN, "https://example.invalid")
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                expected
            );
        }
    }
}
