//! `qd ui`: a small window (your browser, in app mode where possible) for sending files by dropping
//! them and for sending text, without a terminal. It listens on this computer only, and every request
//! must carry the secret that was put in the address it opened with (and the right Host header), so
//! neither another computer nor another website can drive it.

use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post, put},
    Router,
};
use futures_util::StreamExt;
use quicdrop_core::{clip, net, transfer::sanitize, Identity, Peers};
use std::{path::PathBuf, sync::{atomic::{AtomicU64, Ordering}, Arc}};
use tokio::io::AsyncWriteExt;

struct Ctx {
    dir: PathBuf,
    /// Where received files land (what `qd recv` writes into): listed and opened from the window.
    out: PathBuf,
    id: Identity,
    token: String,
    port: u16,
    counter: AtomicU64,
}

type Failure = (StatusCode, String);

fn authorize(ctx: &Ctx, headers: &HeaderMap) -> Result<(), Failure> {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host_ok = host == format!("127.0.0.1:{}", ctx.port) || host == format!("localhost:{}", ctx.port);
    let sent = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    if host_ok && sent.is_some_and(|got| net::secret_eq(got.trim(), &ctx.token)) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "reopen this page with `qd ui`".into()))
    }
}

fn router(ctx: Arc<Ctx>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/api/devices", get(devices))
        .route("/api/clipboard", get(clipboard))
        .route("/api/send/{device}/{name}", put(send))
        .route("/api/clip/{device}", post(push))
        .route("/api/received", get(received))
        .route("/api/open", post(open_received))
        .with_state(ctx)
}

async fn page() -> impl IntoResponse {
    let csp = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src data:";
    ([(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp)), (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))], Html(include_str!("ui.html")))
}

async fn devices(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<impl IntoResponse, Failure> {
    authorize(&ctx, &headers)?;
    let peers = Peers::load(&ctx.dir, &ctx.id.fingerprint).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let names: Vec<String> = peers.all().iter().map(|(n, _)| n.to_string()).collect();
    Ok(([(header::CONTENT_TYPE, "application/json")], serde_json::to_string(&names).unwrap_or_else(|_| "[]".into())))
}

async fn clipboard(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<String, Failure> {
    authorize(&ctx, &headers)?;
    crate::clipboard::get().map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))
}

async fn push(State(ctx): State<Arc<Ctx>>, Path(device): Path<String>, headers: HeaderMap, body: String) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let peers = Peers::load(&ctx.dir, &ctx.id.fingerprint).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let peer = peers.get(&device).ok_or((StatusCode::NOT_FOUND, format!("unknown device {device}")))?;
    clip::push(&ctx.id, peer, &body).await.map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok("sent")
}

/// The newest files (and folders) in the received folder, for the window's "Received" card.
async fn received(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<impl IntoResponse, Failure> {
    authorize(&ctx, &headers)?;
    let mut items: Vec<(u64, serde_json::Value)> = std::fs::read_dir(&ctx.out)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // In-progress and hidden files (.part, .sent, ...) are not received yet.
            if name.starts_with('.') || name.ends_with(".part") {
                return None;
            }
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            Some((modified, serde_json::json!({ "name": name, "size": meta.len(), "dir": meta.is_dir(), "modified": modified })))
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.0));
    let list: Vec<_> = items.into_iter().take(12).map(|(_, v)| v).collect();
    Ok(([(header::CONTENT_TYPE, "application/json")], serde_json::json!({ "folder": ctx.out.display().to_string(), "files": list }).to_string()))
}

/// Open the received folder, or one file in it (named in the body; it must be directly inside the folder).
async fn open_received(State(ctx): State<Arc<Ctx>>, headers: HeaderMap, body: String) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let name = body.trim();
    let target = if name.is_empty() {
        std::fs::create_dir_all(&ctx.out).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        ctx.out.clone()
    } else {
        if name.contains(['/', '\\']) || name.starts_with('.') || name == ".." {
            return Err((StatusCode::BAD_REQUEST, "not a file in the received folder".into()));
        }
        let path = ctx.out.join(name);
        if !path.exists() {
            return Err((StatusCode::NOT_FOUND, format!("{name} is not in the received folder any more")));
        }
        path
    };
    open_path(&target).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("cannot open it: {e}")))?;
    Ok("opened")
}

/// Hand a file or folder to the desktop (Explorer, Finder, xdg-open).
fn open_path(path: &std::path::Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(windows)]
    let mut cmd = Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(path).spawn().map(|_| ())
}

/// Removes the staged copy when the send is over, however it ends.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn send(State(ctx): State<Arc<Ctx>>, Path((device, name)): Path<(String, String)>, headers: HeaderMap, body: Body) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let name = sanitize(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let fail = |e: &dyn std::fmt::Display| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    // Stage under the file's own name (that is the name the other device will see).
    let folder = ctx.dir.join("ui-staging").join(format!("{}-{}", std::process::id(), ctx.counter.fetch_add(1, Ordering::Relaxed)));
    tokio::fs::create_dir_all(&folder).await.map_err(|e| fail(&e))?;
    let _cleanup = Staged(folder.clone());
    let path = folder.join(&name);
    let mut file = tokio::fs::File::create(&path).await.map_err(|e| fail(&e))?;
    let mut bytes = body.into_data_stream();
    while let Some(chunk) = bytes.next().await {
        file.write_all(&chunk.map_err(|e| fail(&e))?).await.map_err(|e| fail(&e))?;
    }
    file.flush().await.map_err(|e| fail(&e))?;
    drop(file);
    let node = quicdrop_api::Node::open(&ctx.dir).map_err(|e| fail(&format!("{e:#}")))?;
    node.send(&device, &[path], None, 1, |_| {}).await.map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok("sent")
}

/// Serve on 127.0.0.1 and open the window.
pub async fn run(dir: PathBuf, id: Identity, out: PathBuf, port: u16, open: bool) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.with_context(|| format!("cannot listen on 127.0.0.1:{port} (is `qd ui` already open?)"))?;
    let port = listener.local_addr()?.port();
    let token = net::random_hex(16)?;
    let url = format!("http://127.0.0.1:{port}/#t={token}");
    let _ = std::fs::remove_dir_all(dir.join("ui-staging"));
    println!("QuicDrop window: {url}\nClose it with Ctrl+C here.");
    if open {
        launch(&url);
    }
    let ctx = Arc::new(Ctx { dir, id, out, token, port, counter: AtomicU64::new(0) });
    tokio::select! {
        served = axum::serve(listener, router(ctx)) => served?,
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

/// An app-style window where Edge or Chrome exist, else the default browser.
fn launch(url: &str) {
    use std::process::Command;
    #[cfg(windows)]
    {
        for browser in ["msedge", "chrome"] {
            if Command::new("cmd").args(["/c", "start", "", browser, &format!("--app={url}")]).status().is_ok_and(|s| s.success()) {
                return;
            }
        }
        let _ = Command::new("cmd").args(["/c", "start", "", url]).status();
    }
    #[cfg(not(windows))]
    {
        for browser in ["google-chrome", "chromium", "microsoft-edge"] {
            if Command::new(browser).arg(format!("--app={url}")).spawn().is_ok() {
                return;
            }
        }
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    fn app() -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let ctx = Arc::new(Ctx { dir: dir.path().to_path_buf(), out: dir.path().join("received"), id, token: "t".repeat(32), port: 4459, counter: AtomicU64::new(0) });
        (dir, router(ctx))
    }

    async fn call(app: &Router, host: &str, auth: Option<String>) -> StatusCode {
        let mut req = Request::builder().method(Method::GET).uri("/api/devices").header(header::HOST, host);
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn received_files_are_listed_and_only_names_inside_the_folder_open() {
        let (dir, app) = app();
        let out = dir.path().join("received");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("a.txt"), b"hi").unwrap();
        std::fs::write(out.join("b.part"), b"half").unwrap();
        std::fs::write(out.join(".hidden"), b"x").unwrap();
        let auth = format!("Bearer {}", "t".repeat(32));
        let get = |uri: &str| Request::builder().uri(uri.to_string()).header(header::HOST, "127.0.0.1:4459").header(header::AUTHORIZATION, auth.clone());
        let res = app.clone().oneshot(get("/api/received").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
        let names: Vec<_> = json["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["a.txt"], "partial and hidden files are not listed");

        for bad in ["../secret.txt", "a/b", "..\\x", ".hidden"] {
            let res = app.clone().oneshot(get("/api/open").method(Method::POST).body(Body::from(bad)).unwrap()).await.unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
        let res = app.clone().oneshot(get("/api/open").method(Method::POST).body(Body::from("missing.txt")).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let res = app.clone().oneshot(Request::builder().method(Method::POST).uri("/api/open").header(header::HOST, "127.0.0.1:4459").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn only_this_computer_with_the_secret_may_use_the_window() {
        let (_dir, app) = app();
        let ok = Some(format!("Bearer {}", "t".repeat(32)));
        assert_eq!(call(&app, "127.0.0.1:4459", ok.clone()).await, StatusCode::OK);
        assert_eq!(call(&app, "localhost:4459", ok.clone()).await, StatusCode::OK);
        assert_eq!(call(&app, "127.0.0.1:4459", None).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&app, "127.0.0.1:4459", Some("Bearer nope".into())).await, StatusCode::UNAUTHORIZED);
        // DNS rebinding: a page on another site that resolves to 127.0.0.1 still sends its own Host.
        assert_eq!(call(&app, "evil.example:4459", ok).await, StatusCode::UNAUTHORIZED);
    }
}
