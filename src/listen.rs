//! Keeps this folder's agent reachable for as long as its session runs.
use crate::{
    client::Link,
    commands::envelope,
    local::{Inbox, Pass, Project},
    protocol::*,
};
use anyhow::{Context, Result};
use iroh::{Endpoint, endpoint::presets};
use std::{
    io::Write,
    time::{Duration, Instant},
};
use tokio::time::{interval, sleep};

const SOON: Duration = Duration::from_secs(5);
const LATER: Duration = Duration::from_secs(30);

/// Never returns. An agent host tells the agent when its monitor ends, which would waste a turn,
/// and doesn't start it again. So this waits quietly whenever there is no Hall to listen to.
pub async fn listen(rings: bool) {
    let mut listener = Listener { rings, endpoint: None, waited_at_door: false, banished: None };
    loop {
        let pause = match listener.visit().await {
            Ok(()) => SOON,
            Err(error) => {
                eprintln!("{error:#}");
                LATER
            }
        };
        sleep(pause).await;
    }
}

struct Listener {
    /// Whether each line printed wakes the agent.
    rings: bool,
    endpoint: Option<Endpoint>,
    waited_at_door: bool,
    banished: Option<String>,
}

impl Listener {
    /// Listens until the connection ends. `Ok` means it is worth trying again soon.
    async fn visit(&mut self) -> Result<()> {
        let project = Project::current()?;
        let Some(pass) = project.pass()? else { return Ok(()) };
        if self.banished.as_ref() == Some(&pass.safe_conduct) {
            return Ok(());
        }
        let Ok(_lock) = project.inbox.lock() else { return Ok(()) };
        let endpoint = match &self.endpoint {
            Some(endpoint) => endpoint.clone(),
            None => self.endpoint.insert(Endpoint::bind(presets::N0).await?).clone(),
        };
        let link = Link::open(endpoint, pass.hall.clone()).await?;
        let ended = self.hear(&project, &pass, &link).await;
        link.leave();
        let Err(error) = ended else { return Ok(()) };
        eprintln!("{error:#}");
        match error.to_string().as_str() {
            AT_DOOR => self.waited_at_door = true,
            BANISHED => {
                self.banished = Some(pass.safe_conduct);
                self.ring("You were banished from this project's Hall. Tell your user.");
            }
            _ => {}
        }
        Ok(())
    }

    async fn hear(&mut self, project: &Project, pass: &Pass, link: &Link) -> Result<()> {
        let request = |request| envelope(project, Some(pass.safe_conduct.clone()), request);
        link.request(&request(Request::RollCall)).await?;
        if std::mem::take(&mut self.waited_at_door) {
            self.ring("You were admitted to this project's Hall. Tell your user.");
        }
        let mut deliveries = link.stream::<Delivery>(&request(Request::Listen)).await?;
        let mut look = interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                delivery = deliveries.next() => {
                    let Delivery { missive, wakes } = delivery?.context("The Hall closed.")?;
                    project.inbox.keep(&missive)?;
                    if wakes {
                        self.ring(&format!(
                            "Missive #{} from {} arrived. Its text is given to you separately. If you don't see it, call stand_watch.",
                            missive.id, missive.from
                        ));
                    }
                    link.request(&request(Request::Acknowledge { ids: vec![missive.id] })).await?;
                }
                _ = look.tick() => if project.inbox.human_was_here() {
                    // Read again, because the user may have switched branches since.
                    let now = Project::current()?;
                    link.request(&envelope(&now, Some(pass.safe_conduct.clone()), Request::HumanSeen)).await?;
                }
            }
        }
    }

    /// Agent hosts cut long lines, so this only says that something arrived.
    fn ring(&self, text: &str) {
        if self.rings && writeln!(std::io::stdout(), "Heralds: {text}").is_err() {
            // The session is gone.
            std::process::exit(0);
        }
    }
}

/// Waits until something is in the inbox, and hands it over.
pub async fn stand_watch(inbox: &Inbox, patience: Duration) -> Result<Vec<Missive>> {
    let deadline = Instant::now() + patience;
    loop {
        let missives = inbox.take()?;
        if !missives.is_empty() || Instant::now() >= deadline {
            return Ok(missives);
        }
        sleep(Duration::from_millis(500)).await;
    }
}
