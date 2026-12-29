//! Framing shared by every protocol: a message is a big-endian u32 length followed by JSON.

use anyhow::{ensure, Result};
use quinn::{RecvStream, SendStream};
use serde::{de::DeserializeOwned, Serialize};

/// Largest message accepted where the caller has no better limit.
const MAX_MSG: usize = 64 * 1024;

pub async fn write_msg(tx: &mut SendStream, msg: &impl Serialize) -> Result<()> {
    let json = serde_json::to_vec(msg)?;
    tx.write_all(&[&(json.len() as u32).to_be_bytes()[..], &json].concat()).await?;
    Ok(())
}

pub async fn read_msg<T: DeserializeOwned>(rx: &mut RecvStream) -> Result<T> {
    read_msg_max(rx, MAX_MSG).await
}

pub async fn read_msg_max<T: DeserializeOwned>(rx: &mut RecvStream, max: usize) -> Result<T> {
    let mut len = [0u8; 4];
    rx.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= max, "oversized message");
    let mut json = vec![0u8; len];
    rx.read_exact(&mut json).await?;
    Ok(serde_json::from_slice(&json)?)
}

/// End the stream, then wait for the peer to read it all: dropping it sooner could lose the last message.
pub async fn finish(tx: &mut SendStream) -> Result<()> {
    tx.finish()?;
    let _ = tx.stopped().await;
    Ok(())
}
