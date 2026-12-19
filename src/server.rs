//! Serves a Hall over iroh.
use crate::{hall::Hall, protocol::*};
use anyhow::{Context, Result};
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use serde::Serialize;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{sync::Notify, time::timeout};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Runs until the Sovereign adjourns the Hall.
pub async fn serve(endpoint: Endpoint, hall: Arc<Hall>) {
    let adjourned = Arc::new(Notify::new());
    loop {
        tokio::select! {
            () = adjourned.notified() => break,
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                tokio::spawn(welcome(incoming, hall.clone(), adjourned.clone()));
            }
        }
    }
    // Guests that vanished without a goodbye would hold this up for half a minute.
    let _ = timeout(CLOSE_TIMEOUT, endpoint.close()).await;
}

async fn welcome(incoming: Incoming, hall: Arc<Hall>, adjourned: Arc<Notify>) {
    let Ok(connection) = incoming.await else { return };
    while let Ok((send, receive)) = connection.accept_bi().await {
        let (connection, hall, adjourned) = (connection.clone(), hall.clone(), adjourned.clone());
        tokio::spawn(async move {
            // A failure here means the caller went away, which needs no answer.
            let _ = answer(connection, send, receive, &hall, &adjourned).await;
        });
    }
}

async fn answer(
    connection: Connection,
    mut send: SendStream,
    mut receive: RecvStream,
    hall: &Hall,
    adjourned: &Notify,
) -> Result<()> {
    let bytes = timeout(REQUEST_TIMEOUT, receive.read_to_end(MAX_REQUEST)).await??;
    let envelope: Envelope = match serde_json::from_slice(&bytes) {
        Ok(envelope) => envelope,
        Err(_) => return refuse(&mut send, "The Hall didn't understand. Both sides need the same Heralds version.").await,
    };
    let adjourns = matches!(envelope.request, Request::Adjourn);
    let streamed = match envelope.request {
        Request::Listen => listen(&mut send, hall, &envelope).await,
        Request::Watch => watch(&mut send, hall, &envelope).await,
        _ => {
            let reply = hall.handle(envelope);
            let done = reply.is_ok();
            write(&mut send, &reply.map_err(|error| error.to_string())).await?;
            send.finish()?;
            if adjourns && done {
                let _ = timeout(REQUEST_TIMEOUT, connection.closed()).await;
                adjourned.notify_one();
            }
            return Ok(());
        }
    };
    match streamed {
        Ok(()) => Ok(()),
        Err(error) => refuse(&mut send, &error.to_string()).await,
    }
}

async fn listen(send: &mut SendStream, hall: &Hall, envelope: &Envelope) -> Result<()> {
    let mut changes = hall.changes();
    let caller = hall.enter(envelope)?;
    let _presence = hall.listen(&caller);
    let mut sent = HashSet::new();
    loop {
        changes.borrow_and_update();
        for delivery in hall.deliveries(&caller, &mut sent)? {
            write(send, &Ok(delivery)).await?;
        }
        wait(send, &mut changes).await?;
    }
}

async fn watch(send: &mut SendStream, hall: &Hall, envelope: &Envelope) -> Result<()> {
    let mut changes = hall.changes();
    let caller = hall.enter(envelope)?;
    let mut last = 0;
    loop {
        changes.borrow_and_update();
        for missive in hall.watch(&caller, last)? {
            last = missive.id;
            write(send, &Ok(missive)).await?;
        }
        wait(send, &mut changes).await?;
    }
}

/// Waits for something to change, or fails once the caller is gone.
async fn wait(send: &mut SendStream, changes: &mut tokio::sync::watch::Receiver<()>) -> Result<()> {
    tokio::select! {
        changed = changes.changed() => changed.context("The Hall is closing."),
        _ = send.stopped() => anyhow::bail!("The caller left."),
    }
}

async fn refuse(send: &mut SendStream, reason: &str) -> Result<()> {
    write::<Reply>(send, &Err(reason.into())).await?;
    send.finish()?;
    Ok(())
}

async fn write<T: Serialize>(send: &mut SendStream, message: &Result<T, String>) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    send.write_all(&line).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Link;
    use iroh::{RelayMode, endpoint::presets};

    async fn endpoint() -> Endpoint {
        let builder = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled);
        builder.alpns(vec![ALPN.to_vec()]).bind().await.unwrap()
    }

    fn envelope(token: &str, request: Request) -> Envelope {
        Envelope { safe_conduct: Some(token.into()), folder: "home".into(), branch: None, request }
    }

    #[tokio::test]
    async fn a_listener_hears_missives_until_banished_and_the_hall_closes() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("chronicle.db");
        let daniel = Hall::found(&file, "daniel").unwrap();
        let hall_endpoint = endpoint().await;
        let address = hall_endpoint.addr();
        let hall = tokio::spawn(serve(hall_endpoint, Arc::new(Hall::open(&file).unwrap())));

        let sovereign = Link::open(endpoint().await, address.clone()).await.unwrap();
        let Reply::Summons { secret } =
            sovereign.request(&envelope(&daniel, Request::Summon { name: "max".into() })).await.unwrap()
        else {
            panic!()
        };
        let guest = Link::open(endpoint().await, address).await.unwrap();
        let attend = envelope("none", Request::Attend { summons: Some(secret) });
        let Reply::Attended { safe_conduct: Some(max), .. } = guest.request(&attend).await.unwrap() else { panic!() };
        assert!(guest.request(&envelope(&max, Request::RollCall)).await.is_err());
        sovereign.request(&envelope(&daniel, Request::Admit { name: "max".into() })).await.unwrap();

        let mut heard = guest.stream::<Delivery>(&envelope(&max, Request::Listen)).await.unwrap();
        // The Envoy joins the Roll once its listener is registered.
        loop {
            let Reply::Roll(roll) = sovereign.request(&envelope(&daniel, Request::RollCall)).await.unwrap() else { panic!() };
            if roll.iter().any(|member| member.envoys.iter().any(|envoy| envoy.listening)) {
                break;
            }
        }
        let draft = Draft { body: "hello".into(), ..Draft::default() };
        sovereign.request(&envelope(&daniel, Request::Dispatch { to: "max".into(), draft })).await.unwrap();
        let delivery = heard.next().await.unwrap().unwrap();
        assert_eq!((delivery.missive.from.as_str(), delivery.missive.body.as_str()), ("daniel/home", "hello"));

        sovereign.request(&envelope(&daniel, Request::Banish { name: "max".into() })).await.unwrap();
        let cut_off = timeout(REQUEST_TIMEOUT, heard.next()).await.unwrap();
        assert!(cut_off.unwrap_err().to_string().contains("banished"));

        sovereign.request(&envelope(&daniel, Request::Adjourn)).await.unwrap();
        sovereign.close().await;
        timeout(REQUEST_TIMEOUT * 2, hall).await.unwrap().unwrap();
    }
}
