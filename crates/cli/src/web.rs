//! A small upload page: open it in any browser on the tailnet, drop files, they land in the
//! receive folder. Only `PUT` uploads are accepted, so a web page on another site cannot
//! submit to it (browsers refuse cross-origin `PUT` without a CORS preflight, which we never answer).

use anyhow::Result;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, put},
    Router,
};
use futures_util::StreamExt;
use quicdrop_core::transfer::{sanitize, unique_path};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{atomic::{AtomicU64, Ordering}, Arc},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

struct Ctx {
    out: PathBuf,
    uploads: AtomicU64,
    log: Box<dyn Fn(String) + Send + Sync>,
    /// The page with this device's name filled in.
    page: String,
}

/// This device's name for the page heading; only plain characters, so it is safe in HTML.
fn hostname() -> String {
    let name = std::env::var("COMPUTERNAME").ok().or_else(|| std::fs::read_to_string("/etc/hostname").ok()).unwrap_or_default();
    let name: String = name.trim().chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ')).collect();
    if name.is_empty() { "this device".into() } else { name }
}

/// Serve the upload page on `addr` until an error. If the address is not available yet
/// (for example the Tailscale interface is still coming up at boot) keep retrying.
pub async fn serve(addr: SocketAddr, out: PathBuf, log: impl Fn(String) + Send + Sync + 'static) -> Result<()> {
    let listener = loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                log(format!("upload page: cannot bind {addr} ({e}); retrying"));
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    log(format!("upload page on http://{addr}"));
    let app = Router::new()
        .route("/", get(page))
        .route("/upload/{name}", put(upload))
        .with_state(Arc::new(Ctx { out, uploads: AtomicU64::new(0), log: Box::new(log), page: include_str!("page.html").replace("{{HOST}}", &hostname()) }));
    axum::serve(listener, app).await?;
    Ok(())
}

async fn page(State(ctx): State<Arc<Ctx>>) -> impl IntoResponse {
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

async fn upload(State(ctx): State<Arc<Ctx>>, Path(name): Path<String>, body: Body) -> Result<String, (StatusCode, String)> {
    let name = sanitize(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?.to_string();
    let fail = |e: &dyn std::fmt::Display| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());

    let part = ctx.out.join(format!(".web-{}-{}.part", std::process::id(), ctx.uploads.fetch_add(1, Ordering::Relaxed)));
    let mut cleanup = Partial(Some(part.clone()));
    let mut file = tokio::fs::File::create(&part).await.map_err(|e| fail(&e))?;
    let mut bytes = body.into_data_stream();
    while let Some(chunk) = bytes.next().await {
        file.write_all(&chunk.map_err(|e| fail(&e))?).await.map_err(|e| fail(&e))?;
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
