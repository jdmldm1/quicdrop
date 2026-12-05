//! `qd share <file>`: a one-off download link, for a device that is not paired. The link carries a
//! random secret, works for a limited number of downloads and minutes, and then the page is gone.
//! It is plain HTTP on your local network: share it only with people on that network.

use anyhow::{bail, Context, Result};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use quicdrop_core::net;
use std::{
    path::PathBuf,
    sync::{atomic::{AtomicI64, Ordering}, Arc},
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::Notify};

pub struct Share {
    path: PathBuf,
    name: String,
    token: String,
    left: AtomicI64,
    done: Notify,
}

/// Percent-encode everything but unreserved characters (for URLs and `filename*`).
fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Share {
    pub fn new(path: PathBuf, times: i64) -> Result<Arc<Self>> {
        let meta = std::fs::metadata(&path).with_context(|| format!("cannot read {}", path.display()))?;
        if meta.is_dir() {
            bail!("{} is a folder: share one file, or zip the folder first", path.display());
        }
        let name = path.file_name().context("no file name")?.to_string_lossy().into_owned();
        Ok(Arc::new(Self { path, name, token: net::random_hex(16)?, left: AtomicI64::new(times.max(1)), done: Notify::new() }))
    }

    pub fn url(&self, host: &str, port: u16) -> String {
        let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
        format!("http://{host}:{port}/d/{}/{}", self.token, encode(&self.name))
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new().route("/d/{token}/{name}", get(download)).with_state(self.clone())
    }
}

async fn download(State(share): State<Arc<Share>>, Path((token, _name)): Path<(String, String)>) -> Result<Response, (StatusCode, &'static str)> {
    // The same answer for a wrong secret and a wrong path, so nothing can be probed.
    if !net::secret_eq(&token, &share.token) {
        return Err((StatusCode::NOT_FOUND, "not found"));
    }
    if share.left.fetch_sub(1, Ordering::SeqCst) <= 0 {
        share.left.store(0, Ordering::SeqCst);
        share.done.notify_one();
        return Err((StatusCode::GONE, "this link has already been used"));
    }
    let file = tokio::fs::File::open(&share.path).await.map_err(|_| (StatusCode::NOT_FOUND, "the file is gone"))?;
    let len = file.metadata().await.map_err(|_| (StatusCode::NOT_FOUND, "the file is gone"))?.len();
    let last = share.left.load(Ordering::SeqCst) <= 0;
    let shutdown = share.clone();
    let stream = futures_util::stream::unfold(Some((file, last, shutdown)), |state| async move {
        let (mut file, last, share) = state?;
        let mut buf = vec![0u8; 64 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => {
                if last {
                    // The last allowed download has been sent: let the page shut down.
                    share.done.notify_one();
                }
                None
            }
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), Some((file, last, share))))
            }
            Err(e) => Some((Err(e), None)),
        }
    });
    let ascii: String = share.name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') { c } else { '_' }).collect();
    let disposition = format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{}", encode(&share.name));
    let mut response = Response::new(Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&disposition).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "bad file name"))?);
    Ok(response.into_response())
}

/// Serve until the allowed downloads are used or `minutes` pass.
pub async fn run(share: Arc<Share>, bind: std::net::SocketAddr, minutes: u64, on_ready: impl FnOnce(u16)) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await.with_context(|| format!("cannot listen on {bind}"))?;
    on_ready(listener.local_addr()?.port());
    let stop = share.clone();
    let expire = tokio::time::sleep(Duration::from_secs(minutes * 60));
    let finished = async move {
        tokio::select! {
            _ = stop.done.notified() => tokio::time::sleep(Duration::from_secs(1)).await,
            _ = expire => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    };
    axum::serve(listener, share.router()).with_graceful_shutdown(finished).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn get_url(app: &Router, path: &str) -> (StatusCode, Vec<u8>) {
        let res = app.clone().oneshot(Request::builder().uri(path).body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        (status, axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec())
    }

    #[tokio::test]
    async fn the_link_works_for_the_allowed_downloads_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("my file ✓.txt");
        std::fs::write(&file, b"contents").unwrap();
        let share = Share::new(file, 2).unwrap();
        let app = share.router();
        let url = share.url("192.168.1.5", 4458);
        let path = url.split_once("4458").unwrap().1.to_string();
        assert!(path.starts_with("/d/") && !path.contains(' ') && !path.contains('✓'), "{path}");

        assert_eq!(get_url(&app, "/d/wrong/x").await.0, StatusCode::NOT_FOUND);
        assert_eq!(get_url(&app, &path).await, (StatusCode::OK, b"contents".to_vec()));
        assert_eq!(get_url(&app, &path).await.0, StatusCode::OK);
        assert_eq!(get_url(&app, &path).await.0, StatusCode::GONE, "only two downloads were allowed");
    }

    #[test]
    fn a_folder_cannot_be_shared() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Share::new(dir.path().to_path_buf(), 1).is_err());
    }
}
