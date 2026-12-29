//! Pushing a piece of text (the clipboard) to a paired device, over its own protocol so it never
//! mixes with file transfers. The receiving side reports it through the normal log as
//! `clipboard <who> <json string>`; [`parse_log`] takes that apart again.

use crate::{
    connect::connect_peer,
    wire::{finish, read_msg_max, write_msg},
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
    let conn = connect_peer(id, peer, None, &[ALPN_CLIP]).await?;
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
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let push: Push = read_msg_max(&mut rx, MAX_TEXT + 1024).await?;
    ensure!(push.text.len() <= MAX_TEXT, "text too long");
    write_msg(&mut tx, &Ack { ok: true }).await?;
    finish(&mut tx).await?;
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
    use crate::testing::{device, eventually, free_addr};
    use std::sync::{Arc, Mutex};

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
        let (hub, laptop, stranger) = (device(), device(), device());
        hub.trust("laptop", &laptop, None);
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = lines.clone();
        let addr = free_addr();
        let server = hub.serve(addr, move |line| sink.lock().unwrap().push(line)).await;
        let hub_peer = hub.as_peer(addr);

        let text = "hello\nworld \"quoted\"";
        push(&laptop.id, &hub_peer, text).await.unwrap();
        let seen = eventually(|| lines.lock().unwrap().iter().find_map(|l| parse_log(l))).await;
        assert_eq!(seen, Some(("laptop".into(), text.into())));

        assert!(push(&stranger.id, &hub_peer, "nope").await.is_err(), "an unpaired device is refused");
        assert!(push(&laptop.id, &hub_peer, &"x".repeat(MAX_TEXT + 1)).await.is_err(), "too long");
        server.abort();
    }
}
