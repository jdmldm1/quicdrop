//! A small upload page: open it in any browser on the tailnet, drop files, they land in the
//! receive folder. Only `PUT` uploads are accepted, so a web page on another site cannot
//! submit to it (browsers refuse cross-origin `PUT` without a CORS preflight, which we never answer).
//!
//! Uploads need `Authorization: Bearer <token>` (the token from `qd link`) unless the page was
//! started without one, and are refused when too big or when the disk is nearly full.

use anyhow::Result;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, put},
    Router,
};
use futures_util::StreamExt;
use quicdrop_core::{net, transfer::{sanitize, unique_path}};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{atomic::{AtomicU64, Ordering}, Arc},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

/// How the page is protected.
pub struct Options {
    /// Required as a bearer token on uploads; `None` leaves the page open to the whole tailnet.
    pub token: Option<String>,
    /// Largest single upload, in bytes.
    pub max_upload: u64,
}

struct Ctx {
    out: PathBuf,
    opts: Options,
    uploads: AtomicU64,
    log: Box<dyn Fn(String) + Send + Sync>,
    /// The page with this device's name filled in.
    page: String,
}

/// This device's name for the page heading; only plain characters, so it is safe in HTML.
fn hostname() -> String {
    net::device_name()
}

fn router(out: PathBuf, opts: Options, log: Box<dyn Fn(String) + Send + Sync>) -> Router {
    let page = include_str!("page.html").replace("{{HOST}}", &hostname());
    let ctx = Arc::new(Ctx { out, opts, uploads: AtomicU64::new(0), log, page });
    Router::new().route("/", get(page_html)).route("/upload/{name}", put(upload)).with_state(ctx)
}

/// Serve the upload page on `addr` until an error. If the address is not available yet
/// (for example the Tailscale interface is still coming up at boot) keep retrying.
pub async fn serve(addr: SocketAddr, out: PathBuf, opts: Options, log: impl Fn(String) + Send + Sync + 'static) -> Result<()> {
    let listener = loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                log(format!("upload page: cannot bind {addr} ({e}); retrying"));
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    log(format!("upload page on http://{addr}{}", if opts.token.is_some() { " (needs the link from `qd link`)" } else { " (NO token: anyone on the network can upload)" }));
    axum::serve(listener, router(out, opts, Box::new(log))).await?;
    Ok(())
}

async fn page_html(State(ctx): State<Arc<Ctx>>) -> impl IntoResponse {
    let csp = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'";
    (
        [(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp)), (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Html(ctx.page.clone()),
    )
}

/// Deletes the half-written file unless the upload finished (client gone, disk full, ...).
struct Partial(Option<PathBuf>);

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn authorized(ctx: &Ctx, headers: &HeaderMap) -> bool {
    let Some(token) = &ctx.opts.token else { return true };
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).is_some_and(|got| net::secret_eq(got.trim(), token))
}

type Failure = (StatusCode, String);

fn too_big(max: u64) -> Failure {
    (StatusCode::PAYLOAD_TOO_LARGE, format!("too large (limit {} MiB)", max >> 20))
}

fn disk_full(e: anyhow::Error) -> Failure {
    (StatusCode::INSUFFICIENT_STORAGE, e.to_string())
}

/// Re-check free space this often while a body of unknown length streams in.
const RECHECK: u64 = 256 << 20;

async fn upload(State(ctx): State<Arc<Ctx>>, Path(name): Path<String>, headers: HeaderMap, body: Body) -> Result<String, Failure> {
    if !authorized(&ctx, &headers) {
        return Err((StatusCode::UNAUTHORIZED, "missing or wrong upload token".into()));
    }
    let name = sanitize(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let fail = |e: &dyn std::fmt::Display| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());

    let declared = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > ctx.opts.max_upload) {
        return Err(too_big(ctx.opts.max_upload));
    }
    net::ensure_space(&ctx.out, declared.unwrap_or(0)).map_err(disk_full)?;

    let part = ctx.out.join(format!(".web-{}-{}.part", std::process::id(), ctx.uploads.fetch_add(1, Ordering::Relaxed)));
    let mut cleanup = Partial(Some(part.clone()));
    let mut file = tokio::fs::File::create(&part).await.map_err(|e| fail(&e))?;
    let (mut total, mut since_check) = (0u64, 0u64);
    let mut bytes = body.into_data_stream();
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|e| fail(&e))?;
        total += chunk.len() as u64;
        since_check += chunk.len() as u64;
        if total > ctx.opts.max_upload {
            return Err(too_big(ctx.opts.max_upload));
        }
        if since_check >= RECHECK {
            since_check = 0;
            net::ensure_space(&ctx.out, 0).map_err(disk_full)?;
        }
        file.write_all(&chunk).await.map_err(|e| fail(&e))?;
    }
    file.flush().await.map_err(|e| fail(&e))?;
    drop(file);

    let dest = unique_path(&ctx.out, &name);
    tokio::fs::rename(&part, &dest).await.map_err(|e| fail(&e))?;
    cleanup.0 = None;
    let saved = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
    (ctx.log)(format!("received {} via web", dest.display()));
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn app(token: Option<&str>, max: u64) -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let opts = Options { token: token.map(String::from), max_upload: max };
        let router = router(dir.path().to_path_buf(), opts, Box::new(|_| {}));
        (dir, router)
    }

    async fn put_file(app: &Router, uri: &str, auth: Option<&str>, body: &'static [u8]) -> (StatusCode, String) {
        let mut req = Request::builder().method(Method::PUT).uri(uri);
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        let res = app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        let status = res.status();
        (status, String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap())
    }

    #[tokio::test]
    async fn uploads_need_the_token() {
        let (dir, app) = app(Some(TOKEN), 1 << 20);
        let ok = format!("Bearer {TOKEN}");
        assert_eq!(put_file(&app, "/upload/a.txt", None, b"x").await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(put_file(&app, "/upload/a.txt", Some("Bearer nope"), b"x").await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(put_file(&app, "/upload/a.txt", Some(TOKEN), b"x").await.0, StatusCode::UNAUTHORIZED, "must be a Bearer header");
        assert!(!dir.path().join("a.txt").exists());
        assert_eq!(put_file(&app, "/upload/a.txt", Some(&ok), b"hello").await, (StatusCode::OK, "a.txt".into()));
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"hello");
        assert_eq!(put_file(&app, "/upload/a.txt", Some(&ok), b"again").await.1, "a (1).txt", "never overwrites");
    }

    #[tokio::test]
    async fn the_page_itself_is_public_but_has_no_token_in_it() {
        let (_dir, app) = app(Some(TOKEN), 1 << 20);
        let res = app.oneshot(Request::get("/").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("QuicDrop") && !html.contains(TOKEN) && !html.contains("{{HOST}}"));
    }

    #[tokio::test]
    async fn without_a_token_configured_uploads_are_open() {
        let (_dir, app) = app(None, 1 << 20);
        assert_eq!(put_file(&app, "/upload/open.txt", None, b"x").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn oversize_uploads_are_refused_and_leave_nothing_behind() {
        let (dir, app) = app(None, 4);
        let (status, msg) = put_file(&app, "/upload/big.txt", None, b"0123456789").await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{msg}");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn hostile_names_stay_inside_the_folder() {
        let (dir, app) = app(None, 1 << 20);
        for (uri, saved) in [("/upload/..%2F..%2Fescape.txt", "escape.txt"), ("/upload/C%3Aevil.txt", "C_evil.txt"), ("/upload/con.txt", "_con.txt")] {
            assert_eq!(put_file(&app, uri, None, b"x").await, (StatusCode::OK, saved.into()), "{uri}");
            assert!(dir.path().join(saved).exists());
        }
        assert_eq!(put_file(&app, "/upload/..", None, b"x").await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn other_methods_are_not_accepted() {
        let (_dir, app) = app(None, 1 << 20);
        for method in [Method::POST, Method::DELETE] {
            let res = app.clone().oneshot(Request::builder().method(method).uri("/upload/x.txt").body(Body::from("x")).unwrap()).await.unwrap();
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
        }
    }
}
