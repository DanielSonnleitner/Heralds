//! Throwaway prototype: proves that a message can travel over iroh and reach an agent session.
//!   heralds-prototype host <dir>              prints each message on stdout; writes the id to <dir>/id
//!   heralds-prototype send <id> <message>     add --relay-only to forbid a direct connection
use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointId, SecretKey, endpoint::presets};
use std::{path::Path, time::Instant};

const ALPN: &[u8] = b"heralds-prototype/0";
const MAX_MESSAGE: usize = 4096;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["host", dir] => host(Path::new(dir)).await,
        ["send", id, message] => send(id, message, false).await,
        ["send", "--relay-only", id, message] => send(id, message, true).await,
        _ => bail!("usage: host <dir> | send [--relay-only] <id> <message>"),
    }
}

/// Reuses the saved key so the id stays the same after a restart.
fn load_key(dir: &Path) -> Result<SecretKey> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join("key");
    if let Ok(bytes) = std::fs::read(&file) {
        let bytes: [u8; 32] = bytes.as_slice().try_into().context("damaged key file")?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    std::fs::write(&file, key.to_bytes())?;
    Ok(key)
}

async fn host(dir: &Path) -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(load_key(dir)?)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    endpoint.online().await;
    std::fs::write(dir.join("id"), endpoint.id().to_string())?;
    eprintln!("hosting as {}", endpoint.id());
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(async move {
            if let Err(error) = receive(incoming).await {
                eprintln!("connection failed: {error:#}");
            }
        });
    }
    Ok(())
}

async fn receive(incoming: iroh::endpoint::Incoming) -> Result<()> {
    let connection = incoming.await?;
    let (mut reply, mut stream) = connection.accept_bi().await?;
    let message = String::from_utf8(stream.read_to_end(MAX_MESSAGE).await?)?;
    // One message is one stdout line, so a sender cannot fake a second message.
    let message = message.replace(char::is_control, " ");
    println!("Missive from {}: {message}", connection.remote_id().fmt_short());
    reply.write_all(b"received").await?;
    reply.finish()?;
    connection.closed().await;
    Ok(())
}

async fn send(id: &str, message: &str, relay_only: bool) -> Result<()> {
    let id: EndpointId = id.parse()?;
    let mut builder = Endpoint::builder(presets::N0);
    if relay_only {
        builder = builder.clear_ip_transports();
    }
    let endpoint = builder.bind().await?;
    let start = Instant::now();
    let connection = endpoint.connect(id, ALPN).await?;
    let (mut stream, mut reply) = connection.open_bi().await?;
    stream.write_all(message.as_bytes()).await?;
    stream.finish()?;
    let answer = reply.read_to_end(64).await?;
    println!("{} after {:?}", String::from_utf8_lossy(&answer), start.elapsed());
    for path in connection.paths().iter() {
        println!("path: {:?} selected={}", path.remote_addr(), path.is_selected());
    }
    connection.close(0u32.into(), b"done");
    endpoint.close().await;
    Ok(())
}
