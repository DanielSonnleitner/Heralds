//! An Envoy's connection to a Hall.
use crate::protocol::*;
use anyhow::{Context, Result, anyhow};
use iroh::{
    Endpoint, EndpointAddr, TransportAddr,
    endpoint::{Connection, RecvStream},
};
use serde::de::DeserializeOwned;
use std::{marker::PhantomData, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    time::timeout,
};

const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Link {
    endpoint: Endpoint,
    connection: Connection,
}

impl Link {
    pub async fn open(endpoint: Endpoint, hall: EndpointAddr) -> Result<Self> {
        // Single attempts sometimes get stuck. Nothing was sent yet, so trying again is safe.
        // The second one ignores the remembered relay, in case the Hall has moved to another.
        let attempts = [hall.clone(), hall.id.into(), hall];
        let mut failure = anyhow!("no answer");
        for address in attempts {
            match timeout(ATTEMPT_TIMEOUT, endpoint.connect(address, ALPN)).await {
                Ok(Ok(connection)) => return Ok(Self { endpoint, connection }),
                Ok(Err(error)) => failure = error.into(),
                Err(_) => {}
            }
        }
        Err(failure.context("Can't reach the Hall. The Sovereign may have adjourned it, or their machine is off."))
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

    /// The Hall's address without the parts that only work on this network.
    pub async fn relay(&self) -> Option<EndpointAddr> {
        let hall = self.endpoint.remote_info(self.connection.remote_id()).await?;
        let relays: Vec<_> = hall.addrs().map(|known| known.addr().clone()).filter(TransportAddr::is_relay).collect();
        (!relays.is_empty()).then(|| EndpointAddr::from_parts(hall.id(), relays))
    }

    /// Ends this connection, but keeps the endpoint for the next one.
    pub fn leave(self) {
        self.connection.close(0u32.into(), b"");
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
