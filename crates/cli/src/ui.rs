//! `qd ui`: a small window (your browser, in app mode where possible) for sending files by dropping
//! them and for sending text, without a terminal. It listens on this computer only, and every request
//! must carry the secret that was put in the address it opened with (and the right Host header), so
//! neither another computer nor another website can drive it.

use crate::http::{bearer, header_str, internal, json, page, Failure};
use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post, put},
    Router,
};
use futures_util::StreamExt;
use quicdrop_core::{clip, names::sanitize, net, Identity, Peers};
use serde_json::json;
use std::{
    cmp::Reverse,
    path::{self, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::UNIX_EPOCH,
};
use tokio::io::AsyncWriteExt;

/// Files on their way out are kept here, in the config folder, until they are sent.
const STAGING: &str = "ui-staging";

struct Ctx {
    dir: PathBuf,
    /// Where received files land (what `qd recv` writes into): listed and opened from the window.
    out: PathBuf,
    id: Identity,
    token: String,
    port: u16,
    counter: AtomicU64,
}

impl Ctx {
    fn peers(&self) -> Result<Peers, Failure> {
        Peers::load(&self.dir, &self.id.fingerprint).map_err(internal)
    }
}

fn authorize(ctx: &Ctx, headers: &HeaderMap) -> Result<(), Failure> {
    let host = header_str(headers, "host").unwrap_or("");
    let host_ok = ["127.0.0.1", "localhost"].iter().any(|own| host == format!("{own}:{}", ctx.port));
    if host_ok && bearer(headers).is_some_and(|sent| net::secret_eq(sent, &ctx.token)) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "reopen this page with `qd ui`".into()))
    }
}

fn router(ctx: Arc<Ctx>) -> Router {
    Router::new()
        .route("/", get(|| async { page(include_str!("ui.html")) }))
        .route("/api/devices", get(devices))
        .route("/api/clipboard", get(clipboard))
        .route("/api/send/{device}/{name}", put(send))
        .route("/api/clip/{device}", post(push))
        .route("/api/received", get(received))
        .route("/api/open", post(open_received))
        .with_state(ctx)
}

async fn devices(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<impl IntoResponse, Failure> {
    authorize(&ctx, &headers)?;
    let peers = ctx.peers()?;
    let names: Vec<_> = peers.all().into_iter().map(|(name, _)| name).collect();
    Ok(json(json!(names)))
}

async fn clipboard(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<String, Failure> {
    authorize(&ctx, &headers)?;
    crate::clipboard::get().map_err(|e| (StatusCode::BAD_REQUEST, format!("{e:#}")))
}

async fn push(
    State(ctx): State<Arc<Ctx>>,
    Path(device): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let peers = ctx.peers()?;
    let peer = peers.require(&device).map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;
    clip::push(&ctx.id, peer, &body).await.map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok("sent")
}

/// The newest files (and folders) in the received folder, for the window's "Received" card.
async fn received(State(ctx): State<Arc<Ctx>>, headers: HeaderMap) -> Result<impl IntoResponse, Failure> {
    authorize(&ctx, &headers)?;
    let mut files: Vec<_> = std::fs::read_dir(&ctx.out).into_iter().flatten().flatten().filter_map(describe).collect();
    files.sort_by_key(|(modified, _)| Reverse(*modified));
    let newest: Vec<_> = files.into_iter().take(12).map(|(_, file)| file).collect();
    Ok(json(json!({ "folder": ctx.out.display().to_string(), "files": newest })))
}

/// When a received file arrived, and what the window shows for it.
fn describe(entry: std::fs::DirEntry) -> Option<(u64, serde_json::Value)> {
    let name = entry.file_name().to_string_lossy().into_owned();
    // In-progress and hidden files (.part, .sent, ...) are not received yet.
    if name.starts_with('.') || name.ends_with(".part") {
        return None;
    }
    let meta = entry.metadata().ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some((modified, json!({ "name": name, "size": meta.len(), "dir": meta.is_dir(), "modified": modified })))
}

/// Open the received folder, or one file in it (named in the body; it must be directly inside the folder).
async fn open_received(State(ctx): State<Arc<Ctx>>, headers: HeaderMap, body: String) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let name = body.trim();
    let target = if name.is_empty() {
        std::fs::create_dir_all(&ctx.out).map_err(internal)?;
        ctx.out.clone()
    } else {
        if name.contains(['/', '\\']) || name.starts_with('.') {
            return Err((StatusCode::BAD_REQUEST, "not a file in the received folder".into()));
        }
        let path = ctx.out.join(name);
        if !path.exists() {
            return Err((StatusCode::NOT_FOUND, format!("{name} is not in the received folder any more")));
        }
        path
    };
    open_path(&target).map_err(|e| internal(format!("cannot open it: {e}")))?;
    Ok("opened")
}

/// Hand a file or folder to the desktop (Explorer, Finder, xdg-open).
fn open_path(path: &path::Path) -> std::io::Result<()> {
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

async fn send(
    State(ctx): State<Arc<Ctx>>,
    Path((device, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Result<&'static str, Failure> {
    authorize(&ctx, &headers)?;
    let name = sanitize(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    // Stage under the file's own name (that is the name the other device will see).
    let unique = format!("{}-{}", std::process::id(), ctx.counter.fetch_add(1, Ordering::Relaxed));
    let folder = ctx.dir.join(STAGING).join(unique);
    tokio::fs::create_dir_all(&folder).await.map_err(internal)?;
    let _cleanup = Staged(folder.clone());
    let path = folder.join(&name);
    let mut file = tokio::fs::File::create(&path).await.map_err(internal)?;
    let mut bytes = body.into_data_stream();
    while let Some(chunk) = bytes.next().await {
        file.write_all(&chunk.map_err(internal)?).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    drop(file);
    let node = quicdrop_api::Node::open(&ctx.dir).map_err(internal)?;
    node.send(&device, &[path], None, 1, |_| {}).await.map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok("sent")
}

/// Serve on 127.0.0.1 and open the window.
pub async fn run(dir: PathBuf, id: Identity, out: PathBuf, port: u16, open: bool) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("cannot listen on 127.0.0.1:{port} (is `qd ui` already open?)"))?;
    let port = listener.local_addr()?.port();
    let token = net::random_hex(16)?;
    let url = format!("http://127.0.0.1:{port}/#t={token}");
    let _ = std::fs::remove_dir_all(dir.join(STAGING));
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
            if Command::new("cmd")
                .args(["/c", "start", "", browser, &format!("--app={url}")])
                .status()
                .is_ok_and(|s| s.success())
            {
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
    use axum::http::{header, Method, Request};
    use tower::ServiceExt;

    fn app() -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let ctx = Arc::new(Ctx {
            dir: dir.path().to_path_buf(),
            out: dir.path().join("received"),
            id,
            token: "t".repeat(32),
            port: 4459,
            counter: AtomicU64::new(0),
        });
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
        let get = |uri: &str| {
            Request::builder()
                .uri(uri.to_string())
                .header(header::HOST, "127.0.0.1:4459")
                .header(header::AUTHORIZATION, auth.clone())
        };
        let res = app.clone().oneshot(get("/api/received").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let json: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
        let names: Vec<_> = json["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["a.txt"], "partial and hidden files are not listed");

        for bad in ["../secret.txt", "a/b", "..\\x", ".hidden"] {
            let res = app
                .clone()
                .oneshot(get("/api/open").method(Method::POST).body(Body::from(bad)).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
        let res = app
            .clone()
            .oneshot(get("/api/open").method(Method::POST).body(Body::from("missing.txt")).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/open")
                    .header(header::HOST, "127.0.0.1:4459")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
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
