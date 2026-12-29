//! A small upload page: open it in any browser on the tailnet, drop files, they land in the
//! receive folder. Only `PUT` uploads are accepted, so a web page on another site cannot
//! submit to it (browsers refuse cross-origin `PUT` without a CORS preflight, which we never answer).
//!
//! Uploads need `Authorization: Bearer <token>` (the token from `qd link`) unless the page was
//! started without one, and are refused when too big or when the disk is nearly full.

use crate::http::{bearer, header_str, internal, page, Failure, NO_STORE};
use anyhow::Result;
use axum::{
    body::Body,
    extract::{ConnectInfo, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, put},
    Router,
};
use futures_util::StreamExt;
use qrcode::{render::svg, QrCode};
use quicdrop_core::{
    names::{sanitize, unique_path},
    net,
};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::io::AsyncWriteExt;

/// How the page is protected.
#[derive(Clone)]
pub struct Options {
    /// Required as a bearer token on uploads; `None` leaves the page open to the whole tailnet.
    pub token: Option<String>,
    /// Uploads from a Tailscale address (100.64.0.0/10) need no token: the tailnet already authenticated the device.
    pub tailnet: bool,
    /// Largest single upload, in bytes.
    pub max_upload: u64,
    /// Accept the signed-in user an SSO gateway passes along (see [`Sso`]).
    pub sso: Option<Sso>,
    /// The Android app (`.apk`) offered for download next to the QR code, if the file exists.
    pub apk: Option<PathBuf>,
}

/// Trust a reverse proxy that has already signed the user in (for example the Keycloak gateway).
/// Its `X-Forwarded-User` / `X-Forwarded-Groups` headers are believed only when the connection
/// comes from `from`, the proxy's network. A direct client cannot forge them: its own address
/// is not in that range.
#[derive(Clone)]
pub struct Sso {
    pub from: net::Cidr,
    /// The group the user must be in, if any.
    pub group: Option<String>,
}

struct Ctx {
    out: PathBuf,
    opts: Options,
    uploads: AtomicU64,
    log: Box<dyn Fn(String) + Send + Sync>,
    /// The page with this device's name filled in.
    page: String,
}

fn router(out: PathBuf, opts: Options, log: Box<dyn Fn(String) + Send + Sync>) -> Router {
    // A device name is only plain characters, so it is safe in HTML.
    let html = include_str!("page.html").replace("{{HOST}}", &net::device_name());
    let ctx = Arc::new(Ctx { out, opts, uploads: AtomicU64::new(0), log, page: html });
    Router::new()
        .route("/", get(|State(ctx): State<Arc<Ctx>>| async move { page(ctx.page.clone()) }))
        .route("/qr", get(qr))
        .route("/app.apk", get(apk))
        .route("/check", get(check))
        .route("/upload/{name}", put(upload))
        .with_state(ctx)
}

/// Serve the upload page on `addr` until an error. If the address is not available yet
/// (for example the Tailscale interface is still coming up at boot) keep retrying.
pub async fn serve(
    addr: SocketAddr,
    out: PathBuf,
    opts: Options,
    log: impl Fn(String) + Send + Sync + 'static,
) -> Result<()> {
    let listener = loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => break listener,
            Err(e) => {
                log(format!("upload page: cannot bind {addr} ({e}); retrying"));
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    };
    if let Some(sso) = &opts.sso {
        let group = sso.group.as_ref().map(|g| format!(", group {g}")).unwrap_or_default();
        log(format!("upload page: trusting sign-in headers from {:?}{group}", sso.from));
    }
    let access = match opts.token {
        Some(_) => "needs the link from `qd link`",
        None => "NO token: anyone on the network can upload",
    };
    log(format!("upload page on http://{addr} ({access})"));
    let app = router(out, opts, Box::new(log));
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

/// A QR code (SVG) of this page's address, including the secret, for opening it on another device.
/// Only handed to a caller that already has the secret, so the public page never contains it.
async fn qr(
    State(ctx): State<Arc<Ctx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Failure> {
    let who = authorize(&ctx, &headers, peer)?;
    let forwarded = matches!(who, Who::Sso(_)).then(|| header_str(&headers, "x-forwarded-host")).flatten();
    let host = forwarded.or_else(|| header_str(&headers, "host")).filter(|h| plain_host(h));
    let host = host.ok_or((StatusCode::BAD_REQUEST, "bad Host header".to_string()))?;
    let url = match (&who, &ctx.opts.token) {
        // Behind the gateway the address alone is enough: the next device signs in there too.
        (Who::Sso(_), _) => format!("https://{host}/"),
        (_, Some(token)) => format!("http://{host}/#t={token}"),
        (_, None) => format!("http://{host}/"),
    };
    let svg = QrCode::new(url.as_bytes())
        .map_err(internal)?
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#0f172a"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(([(header::CONTENT_TYPE, "image/svg+xml"), NO_STORE], svg))
}

fn plain_host(host: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']');
    host.len() <= 255 && host.chars().all(plain)
}

/// 204 if the caller may upload, 401 if not. The page asks before sending a file, because a server that
/// refuses a large body early makes the browser report "connection lost" instead of "not allowed".
async fn check(
    State(ctx): State<Arc<Ctx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    authorize(&ctx, &headers, peer)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The Android app, built and published by the deploy workflow. Same protection as everything else
/// on the page (the secret, or the SSO gateway); 404 until an app has been built.
async fn apk(
    State(ctx): State<Arc<Ctx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Failure> {
    authorize(&ctx, &headers, peer)?;
    let missing = |why: &str| (StatusCode::NOT_FOUND, why.to_string());
    let path = ctx.opts.apk.as_ref().ok_or_else(|| missing("no Android app is published here"))?;
    let bytes = tokio::fs::read(path).await.map_err(|_| missing("no Android app has been built yet"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/vnd.android.package-archive"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"quicdrop.apk\""),
            NO_STORE,
        ],
        bytes,
    ))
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

/// How a request proved it may upload.
enum Who {
    /// The page's secret, or no secret is configured.
    Open,
    /// The SSO gateway vouched for this user.
    Sso(String),
}

fn authorize(ctx: &Ctx, headers: &HeaderMap, peer: SocketAddr) -> Result<Who, Failure> {
    identify(&ctx.opts, headers, peer.ip())
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "missing or wrong upload token".to_string()))
}

fn identify(opts: &Options, headers: &HeaderMap, peer: IpAddr) -> Option<Who> {
    if let Some(sso) = opts.sso.as_ref().filter(|sso| sso.from.contains(peer)) {
        // Anything arriving from the proxy's network must carry a valid identity: no token fallback.
        return signed_in_user(sso, headers).map(Who::Sso);
    }
    if opts.tailnet && is_tailscale(peer) {
        return Some(Who::Open);
    }
    let Some(token) = &opts.token else { return Some(Who::Open) };
    bearer(headers).is_some_and(|sent| net::secret_eq(sent, token)).then_some(Who::Open)
}

/// The user the SSO gateway vouches for, if they are in the required group.
fn signed_in_user(sso: &Sso, headers: &HeaderMap) -> Option<String> {
    let user = header_str(headers, "x-forwarded-user")?;
    let groups = header_str(headers, "x-forwarded-groups").unwrap_or("");
    // Keycloak may write a group as a path ("/admins").
    let member = |need: &str| groups.split(',').any(|g| g.trim().trim_start_matches('/') == need);
    if !sso.group.as_deref().is_none_or(member) {
        return None;
    }
    let plain = |c: &char| c.is_alphanumeric() || matches!(c, '@' | '.' | '-' | '_');
    Some(user.chars().filter(plain).take(64).collect())
}

/// Tailscale hands out addresses from 100.64.0.0/10.
fn is_tailscale(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
}

fn too_big(max: u64) -> Failure {
    (StatusCode::PAYLOAD_TOO_LARGE, format!("too large (limit {} MiB)", max >> 20))
}

fn disk_full(e: anyhow::Error) -> Failure {
    (StatusCode::INSUFFICIENT_STORAGE, e.to_string())
}

/// Re-check free space this often while a body of unknown length streams in.
const RECHECK: u64 = 256 << 20;

async fn upload(
    State(ctx): State<Arc<Ctx>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<String, Failure> {
    let who = authorize(&ctx, &headers, peer)?;
    let name = sanitize(&name).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let declared = header_str(&headers, "content-length").and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > ctx.opts.max_upload) {
        return Err(too_big(ctx.opts.max_upload));
    }
    net::ensure_space(&ctx.out, declared.unwrap_or(0)).map_err(disk_full)?;

    let part =
        ctx.out.join(format!(".web-{}-{}.part", std::process::id(), ctx.uploads.fetch_add(1, Ordering::Relaxed)));
    let mut cleanup = Partial(Some(part.clone()));
    let mut file = tokio::fs::File::create(&part).await.map_err(internal)?;
    let (mut total, mut since_check) = (0u64, 0u64);
    let mut bytes = body.into_data_stream();
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|e| {
            // The browser closed the connection (or the network dropped it) part-way: say so, with how far it got.
            let expected = declared.map_or("?".into(), |d| d.to_string());
            (ctx.log)(format!("upload of {name} from {peer} ended after {total} of {expected} bytes: {e}"));
            internal(e)
        })?;
        total += chunk.len() as u64;
        since_check += chunk.len() as u64;
        if total > ctx.opts.max_upload {
            return Err(too_big(ctx.opts.max_upload));
        }
        if since_check >= RECHECK {
            since_check = 0;
            net::ensure_space(&ctx.out, 0).map_err(disk_full)?;
        }
        file.write_all(&chunk).await.map_err(internal)?;
    }
    file.flush().await.map_err(internal)?;
    drop(file);

    let dest = unique_path(&ctx.out, &name);
    tokio::fs::rename(&part, &dest).await.map_err(internal)?;
    cleanup.0 = None;
    let saved = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
    let by = match who {
        Who::Sso(user) => format!(" by {user}"),
        Who::Open => String::new(),
    };
    (ctx.log)(format!("received {} via web{by}", dest.display()));
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Method, Request};
    use std::path::PathBuf;
    use tower::ServiceExt;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn app(token: Option<&str>, max: u64) -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let opts = Options { token: token.map(String::from), tailnet: false, max_upload: max, sso: None, apk: None };
        let router = router(dir.path().to_path_buf(), opts, Box::new(|_| {}));
        (dir, router)
    }

    async fn put_file(app: &Router, uri: &str, auth: Option<&str>, body: &'static [u8]) -> (StatusCode, String) {
        let mut req = Request::builder().method(Method::PUT).uri(uri);
        req = req.extension(ConnectInfo(SocketAddr::from(([100, 64, 0, 7], 5000))));
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        let res = app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        let status = res.status();
        (status, String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap())
    }

    #[tokio::test]
    async fn the_check_tells_the_page_whether_it_may_upload() {
        let (_dir, app) = app(Some(TOKEN), 1 << 20);
        let ask = |auth: Option<String>| {
            let app = app.clone();
            async move {
                let mut req =
                    Request::builder().uri("/check").extension(ConnectInfo(SocketAddr::from(([100, 64, 0, 7], 5000))));
                if let Some(a) = auth {
                    req = req.header(header::AUTHORIZATION, a);
                }
                app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap().status()
            }
        };
        assert_eq!(ask(None).await, StatusCode::UNAUTHORIZED);
        assert_eq!(ask(Some(format!("Bearer {TOKEN}"))).await, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn tailscale_addresses_may_upload_without_the_token_but_others_may_not() {
        let dir = tempfile::tempdir().unwrap();
        let opts = Options { token: Some(TOKEN.into()), tailnet: true, max_upload: 1 << 20, sso: None, apk: None };
        let app = router(dir.path().to_path_buf(), opts, Box::new(|_| {}));
        let from = |ip: [u8; 4]| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .method(Method::PUT)
                    .uri("/upload/t.txt")
                    .extension(ConnectInfo(SocketAddr::from((ip, 5000))));
                app.oneshot(req.body(Body::from("hi")).unwrap()).await.unwrap().status()
            }
        };
        assert_eq!(from([100, 93, 80, 45]).await, StatusCode::OK);
        assert_eq!(from([192, 168, 1, 50]).await, StatusCode::UNAUTHORIZED);
        assert_eq!(from([100, 128, 0, 1]).await, StatusCode::UNAUTHORIZED, "just outside 100.64.0.0/10");
    }

    #[tokio::test]
    async fn uploads_need_the_token() {
        let (dir, app) = app(Some(TOKEN), 1 << 20);
        let ok = format!("Bearer {TOKEN}");
        assert_eq!(put_file(&app, "/upload/a.txt", None, b"x").await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(put_file(&app, "/upload/a.txt", Some("Bearer nope"), b"x").await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            put_file(&app, "/upload/a.txt", Some(TOKEN), b"x").await.0,
            StatusCode::UNAUTHORIZED,
            "must be a Bearer header"
        );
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
    async fn the_android_app_is_downloadable_only_with_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("quicdrop.apk");
        let opts = Options {
            token: Some(TOKEN.into()),
            tailnet: false,
            max_upload: 1 << 20,
            sso: None,
            apk: Some(file.clone()),
        };
        let app = router(dir.path().to_path_buf(), opts, Box::new(|_| {}));
        let get = |auth: Option<String>| {
            let mut req = Request::get("/app.apk").extension(ConnectInfo(SocketAddr::from(([100, 64, 0, 7], 5000))));
            if let Some(a) = auth {
                req = req.header(header::AUTHORIZATION, a);
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        let ok = Some(format!("Bearer {TOKEN}"));
        assert_eq!(get(ok.clone()).await.unwrap().status(), StatusCode::NOT_FOUND, "nothing built yet");
        std::fs::write(&file, b"PK-fake-apk").unwrap();
        assert_eq!(get(None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(get(Some("Bearer nope".into())).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let res = get(ok).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_TYPE], "application/vnd.android.package-archive");
        assert_eq!(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().as_ref(), b"PK-fake-apk");
    }

    #[tokio::test]
    async fn the_qr_code_is_only_for_callers_with_the_token() {
        let (_dir, app) = app(Some(TOKEN), 1 << 20);
        let get_qr = |auth: Option<String>| {
            let mut req = Request::get("/qr")
                .header(header::HOST, "100.1.2.3:4456")
                .extension(ConnectInfo(SocketAddr::from(([100, 64, 0, 7], 5000))));
            if let Some(a) = auth {
                req = req.header(header::AUTHORIZATION, a);
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        assert_eq!(get_qr(None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let res = get_qr(Some(format!("Bearer {TOKEN}"))).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_TYPE], "image/svg+xml");
        let svg = String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert!(svg.contains("<svg") && !svg.contains(TOKEN), "the code is an image, not text containing the secret");
        let bad = app
            .clone()
            .oneshot(
                Request::get("/qr")
                    .extension(ConnectInfo(SocketAddr::from(([100, 64, 0, 7], 5000))))
                    .header(header::HOST, "a b<")
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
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
        for (uri, saved) in [
            ("/upload/..%2F..%2Fescape.txt", "escape.txt"),
            ("/upload/C%3Aevil.txt", "C_evil.txt"),
            ("/upload/con.txt", "_con.txt"),
        ] {
            assert_eq!(put_file(&app, uri, None, b"x").await, (StatusCode::OK, saved.into()), "{uri}");
            assert!(dir.path().join(saved).exists());
        }
        assert_eq!(put_file(&app, "/upload/..", None, b"x").await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn other_methods_are_not_accepted() {
        let (_dir, app) = app(None, 1 << 20);
        for method in [Method::POST, Method::DELETE] {
            let res = app
                .clone()
                .oneshot(Request::builder().method(method).uri("/upload/x.txt").body(Body::from("x")).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
        }
    }

    // ---- SSO gateway

    fn sso_app(group: Option<&str>, token: Option<&str>) -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let sso = Sso { from: "10.244.0.0/16".parse().unwrap(), group: group.map(String::from) };
        let opts =
            Options { token: token.map(String::from), tailnet: false, max_upload: 1 << 20, sso: Some(sso), apk: None };
        let router = router(dir_path(&dir), opts, Box::new(|_| {}));
        (dir, router)
    }

    fn dir_path(d: &tempfile::TempDir) -> PathBuf {
        d.path().to_path_buf()
    }

    async fn put_from(app: &Router, peer: [u8; 4], headers: &[(&str, &str)]) -> StatusCode {
        let mut req = Request::builder()
            .method(Method::PUT)
            .uri("/upload/f.txt")
            .extension(ConnectInfo(SocketAddr::from((peer, 4000))));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        app.clone().oneshot(req.body(Body::from("x")).unwrap()).await.unwrap().status()
    }

    #[tokio::test]
    async fn the_gateway_vouches_for_signed_in_admins() {
        let (dir, app) = sso_app(Some("admins"), Some(TOKEN));
        let gw = [10, 244, 0, 35];
        let user = [("x-forwarded-user", "jdmldm"), ("x-forwarded-groups", "family,admins")];
        assert_eq!(put_from(&app, gw, &user).await, StatusCode::OK, "no token needed behind the gateway");
        assert!(dir.path().join("f.txt").exists());
        assert_eq!(
            put_from(&app, gw, &[("x-forwarded-user", "jdmldm"), ("x-forwarded-groups", "/admins")]).await,
            StatusCode::OK,
            "Keycloak path-style group names"
        );
        assert_eq!(
            put_from(&app, gw, &[("x-forwarded-user", "kid"), ("x-forwarded-groups", "family")]).await,
            StatusCode::UNAUTHORIZED,
            "wrong group"
        );
        assert_eq!(put_from(&app, gw, &[]).await, StatusCode::UNAUTHORIZED, "no identity from the gateway");
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(
            put_from(&app, gw, &[("authorization", &bearer)]).await,
            StatusCode::UNAUTHORIZED,
            "the gateway path does not fall back to the token"
        );
    }

    #[tokio::test]
    async fn direct_clients_cannot_forge_the_gateway_headers() {
        let (dir, app) = sso_app(Some("admins"), Some(TOKEN));
        let forged = [("x-forwarded-user", "jdmldm"), ("x-forwarded-groups", "admins")];
        for tailnet_peer in [[100, 74, 16, 89], [100, 93, 80, 45], [192, 168, 1, 5]] {
            assert_eq!(put_from(&app, tailnet_peer, &forged).await, StatusCode::UNAUTHORIZED, "{tailnet_peer:?}");
        }
        assert!(!dir.path().join("f.txt").exists());
        // Direct clients still work the old way, with the secret.
        let bearer = format!("Bearer {TOKEN}");
        assert_eq!(put_from(&app, [100, 74, 16, 89], &[("authorization", &bearer)]).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn the_qr_behind_the_gateway_is_the_plain_https_address() {
        let (_dir, app) = sso_app(Some("admins"), Some(TOKEN));
        let req = Request::get("/qr")
            .extension(ConnectInfo(SocketAddr::from(([10, 244, 0, 35], 4000))))
            .header(header::HOST, "100.93.80.45:4456")
            .header("x-forwarded-host", "drop.tail6b5a01.ts.net")
            .header("x-forwarded-user", "jdmldm")
            .header("x-forwarded-groups", "admins");
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let svg = String::from_utf8(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert!(svg.contains("<svg") && !svg.contains(TOKEN));
    }
}
