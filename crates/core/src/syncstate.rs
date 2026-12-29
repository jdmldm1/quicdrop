//! Remembers how the last `qd sync` went, so a timer that fails silently is visible in `qd status`.

use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct SyncStatus {
    /// Unix seconds; 0 = never.
    pub last_attempt: u64,
    pub last_success: u64,
    pub last_error: Option<String>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The saved status (empty if there is none yet or it cannot be read).
pub fn read(dir: &Path) -> SyncStatus {
    std::fs::read(dir.join("sync-status.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Note the result of a sync that just finished.
pub fn record(dir: &Path, error: Option<&str>) -> anyhow::Result<()> {
    let mut status = read(dir);
    status.last_attempt = now();
    match error {
        None => (status.last_success, status.last_error) = (status.last_attempt, None),
        Some(e) => status.last_error = Some(e.to_string()),
    }
    std::fs::create_dir_all(dir)?;
    Ok(std::fs::write(dir.join("sync-status.json"), serde_json::to_vec_pretty(&status)?)?)
}

/// "3 min ago", "never", ...
pub fn ago(then: u64, now: u64) -> String {
    if then == 0 {
        return "never".into();
    }
    match now.saturating_sub(then) {
        s if s < 90 => format!("{s} s ago"),
        s if s < 90 * 60 => format!("{} min ago", s / 60),
        s if s < 48 * 3600 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86400),
    }
}

/// One line for humans.
pub fn describe(status: &SyncStatus, now: u64) -> String {
    match (&status.last_error, status.last_attempt) {
        (_, 0) => "never run".into(),
        (None, _) => format!("ok, {}", ago(status.last_success, now)),
        (Some(e), _) => format!("FAILING since last success ({}): {e}", ago(status.last_success, now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_success_and_failure() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), SyncStatus::default());
        record(dir.path(), None).unwrap();
        let ok = read(dir.path());
        assert!(ok.last_success > 0 && ok.last_error.is_none());
        record(dir.path(), Some("no network")).unwrap();
        let bad = read(dir.path());
        assert_eq!(bad.last_success, ok.last_success, "a failure keeps the last success time");
        assert_eq!(bad.last_error.as_deref(), Some("no network"));
        record(dir.path(), None).unwrap();
        assert!(read(dir.path()).last_error.is_none());
    }

    #[test]
    fn describes_times() {
        assert_eq!(ago(0, 100), "never");
        assert_eq!(ago(100, 130), "30 s ago");
        assert_eq!(ago(1000, 1600), "10 min ago");
        assert_eq!(ago(1000, 1000 + 3 * 3600), "3 h ago");
        assert_eq!(ago(1, 1 + 5 * 86400), "5 days ago");
        assert_eq!(describe(&SyncStatus::default(), 5), "never run");
    }
}
