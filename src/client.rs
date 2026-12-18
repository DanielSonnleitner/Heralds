//! An Envoy's connection to a Hall.
use crate::protocol::*;
use anyhow::{Context, Result, anyhow};
use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, RecvStream},
};
use serde::de::DeserializeOwned;
use std::{marker::PhantomData, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    time::timeout,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Link {
    endpoint: Endpoint,
    connection: Connection,
}

impl Link {
    pub async fn open(endpoint: Endpoint, hall: EndpointAddr) -> Result<Self> {
        let connection = timeout(CONNECT_TIMEOUT, endpoint.connect(hall, ALPN))
            .await
            .ok()
            .and_then(Result::ok)
            .context("Can't reach the Hall. The Sovereign may have adjourned it, or their machine is off.")?;
        Ok(Self { endpoint, connection })
    }

    pub async fn request(&self, envelope: &Envelope) -> Result<Reply> {
        self.stream(envelope).await?.next().await?.context("The Hall closed without answering.")
    }

    pub async fn stream<T: DeserializeOwned>(&self, envelope: &Envelope) -> Result<Stream<T>> {
        let (mut send, receive) = self.connection.open_bi().await?;
        send.write_all(&serde_json::to_vec(envelope)?).await?;
        send.finish()?;
        Ok(Stream { lines: BufReader::new(receive).lines(), message: PhantomData })
    }

    pub async fn close(self) {
        self.connection.close(0u32.into(), b"");
        self.endpoint.close().await;
    }
}

pub struct Stream<T> {
    lines: Lines<BufReader<RecvStream>>,
    message: PhantomData<T>,
}

impl<T: DeserializeOwned> Stream<T> {
    pub async fn next(&mut self) -> Result<Option<T>> {
        let Some(line) = self.lines.next_line().await? else {
            return Ok(None);
        };
        let message: Result<T, String> =
            serde_json::from_str(&line).context("Couldn't understand the Hall. Both sides need the same Heralds version.")?;
        message.map(Some).map_err(|reason| anyhow!(reason))
    }
}
