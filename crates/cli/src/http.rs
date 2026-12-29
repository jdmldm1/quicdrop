use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse},
};
use std::fmt::Display;

pub type Failure = (StatusCode, String);

/// The pages carry their own script and style, and may talk to nothing but the server they came from.
const CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
                   connect-src 'self'; img-src data:";

pub const NO_STORE: (header::HeaderName, &str) = (header::CACHE_CONTROL, "no-store");

pub fn page(html: impl Into<String>) -> impl IntoResponse {
    ([(header::CONTENT_SECURITY_POLICY, CSP), NO_STORE], Html(html.into()))
}

pub fn json(value: serde_json::Value) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], value.to_string())
}

pub fn internal(e: impl Display) -> Failure {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    header_str(headers, header::AUTHORIZATION.as_str())?.strip_prefix("Bearer ").map(str::trim)
}

pub fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().map(str::trim).filter(|v| !v.is_empty())
}

pub fn url_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}
