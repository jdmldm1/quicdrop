//! Pushing a piece of text (the clipboard) to a paired device, over its own protocol so it never
//! mixes with file transfers. The receiving side reports it through the normal log as
//! `clipboard <who> <json string>`; [`parse_log`] takes that apart again.

use crate::{
    tls,
    transfer::{self, read_msg_max, write_msg},
    Identity, Peer, ALPN_CLIP,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Longest text accepted (1 MiB): a clipboard, not a file.
pub const MAX_TEXT: usize = 1 << 20;

#[derive(Serialize, Deserialize)]
struct Push {
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Ack {
    ok: bool,
}

/// Send `text` to `peer`, trying each of its addresses.
pub async fn push(id: &Identity, peer: &Peer, text: &str) -> Result<()> {
    ensure!(text.len() <= MAX_TEXT, "the text is over 1 MiB; send it as a file instead");
    let conn = transfer::connect_peer_alpn(id, peer, None, &[ALPN_CLIP]).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Push { text: text.to_string() }).await?;
    tx.finish()?;
    let ack: Ack = read_msg_max(&mut rx, 1024).await?;
    conn.close(0u32.into(), b"done");
    ensure!(ack.ok, "the other device refused the text");
    Ok(())
}

/// Receive one pushed text from an already-authenticated connection.
pub(crate) async fn serve_conn(conn: quinn::Connection) -> Result<String> {
    debug_assert!(tls::is_clip(&conn));
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let push: Push = read_msg_max(&mut rx, MAX_TEXT + 1024).await?;
    ensure!(push.text.len() <= MAX_TEXT, "text too long");
    write_msg(&mut tx, &Ack { ok: true }).await?;
    tx.finish()?;
    let _ = tx.stopped().await;
    Ok(push.text)
}

pub(crate) fn log_line(who: &str, text: &str) -> String {
    format!("clipboard {who} {}", serde_json::to_string(text).unwrap_or_default())
}

/// `(who, text)` if `line` is a clipboard log line.
pub fn parse_log(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("clipboard ")?;
    let (who, json) = rest.split_once(' ')?;
    Some((who.to_string(), serde_json::from_str(json).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_round_trip_any_text() {
        for text in ["plain", "multi\nline \"quoted\" \\ tab\t", "unicode ✓ 漢字", ""] {
            let line = log_line("laptop", text);
            assert!(!line.contains('\n'), "one line");
            assert_eq!(parse_log(&line), Some(("laptop".into(), text.into())));
        }
        assert_eq!(parse_log("received x from y"), None);
    }

    #[tokio::test]
    async fn a_paired_device_can_push_text_and_a_stranger_cannot() {
        use crate::Peers;
        use std::sync::{Arc, Mutex};
        let mk = || {
            let dir = tempfile::tempdir().unwrap();
            let id = Identity::load_or_create(dir.path()).unwrap();
            (dir, id)
        };
        let ((hub_dir, hub), (a_dir, a), (s_dir, stranger)) = (mk(), mk(), mk());
        let mut peers = Peers::load(hub_dir.path(), &hub.fingerprint).unwrap();
        peers.add("laptop", &a.fingerprint, None).unwrap();
        peers.save().unwrap();
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = seen.clone();
        let (hub_id, dir) = (hub.clone(), hub_dir.path().to_path_buf());
        let out = std::env::temp_dir().join("qd-clip-test");
        let server = tokio::spawn(async move {
            crate::transfer::serve_mesh(&hub_id, &dir, format!("127.0.0.1:{port}").parse().unwrap(), out, move |l| sink.lock().unwrap().push(l)).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        let hub_peer = Peer { fingerprint: hub.fingerprint.clone(), addr: Some(format!("127.0.0.1:{port}")), alt: vec![] };
        push(&a, &hub_peer, "hello
world \"quoted\"").await.unwrap();
        let mut line = None;
        for _ in 0..40 {
            line = seen.lock().unwrap().iter().find(|l| l.starts_with("clipboard ")).cloned();
            if line.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let line = line.expect("hub logged the clipboard");
        assert_eq!(parse_log(&line), Some(("laptop".into(), "hello
world \"quoted\"".into())));

        assert!(push(&stranger, &hub_peer, "nope").await.is_err(), "an unpaired device is refused");
        assert!(push(&a, &hub_peer, &"x".repeat(MAX_TEXT + 1)).await.is_err(), "too long");
        drop((a_dir, s_dir));
        server.abort();
    }
}
