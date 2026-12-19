//! Everything a user or their agent can ask for. The terminal and the agent's tools share this.
use crate::{
    chronicle,
    client::Link,
    hall::{self, Hall},
    local::{Pass, Project, read_summons, write_summons},
    protocol::*,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use iroh::{Endpoint, endpoint::presets};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Subcommand)]
pub enum Action {
    /// Open a Hall for this project, or reopen it. You become its Sovereign (host)
    Convene {
        /// Your name in the Hall. Defaults to your username
        #[arg(long)]
        name: Option<String>,
    },
    /// Close the Hall but keep everything (Sovereign only)
    Adjourn,
    /// Delete the Hall and its Chronicle for good (Sovereign only)
    Dissolve {
        /// Confirm that everything should be deleted
        #[arg(long)]
        yes: bool,
    },
    /// Create a one-time invitation for a person (Sovereign only)
    Summon { name: String },
    /// Let a person at the door in (Sovereign only)
    Admit { name: String },
    /// Send a person back to the door. They need to be admitted again (Sovereign only)
    Dismiss { name: String },
    /// Lock a person out permanently (Sovereign only)
    Banish { name: String },
    /// Delete a Missive from the Chronicle (Sovereign only)
    Strike { id: i64 },
    /// Join this project's Hall with a Summons, or return to it without one
    Attend { summons: Option<String> },
    /// Leave the Hall with this folder's agent. Attend again to return
    Depart {
        /// Also delete this machine's SafeConduct. You then need a new Summons to return
        #[arg(long)]
        forget: bool,
    },
    /// Send a Missive to everyone. Idle agents see it when they are next active
    Proclaim(Message),
    /// Send a private Missive to one agent, such as max/BrutalVanilla. Wakes it if idle
    Dispatch {
        to: String,
        #[command(flatten)]
        message: Message,
    },
    /// Answer a Missive by its number
    Reply {
        to: i64,
        #[command(flatten)]
        message: Message,
    },
    /// List who is in the Hall and what they are working on
    RollCall,
    /// Say what you are working on, and learn whether someone else declared the same.
    /// Without options, clears your declaration
    Declare {
        /// What you are doing, in one line
        status: Option<String>,
        /// Issue number or link
        #[arg(long)]
        issue: Option<String>,
        /// The part of a shared issue you are doing
        #[arg(long, requires = "issue")]
        part: Option<String>,
    },
    /// Stop a person's Missives from waking this agent
    Mute { name: String },
    /// Undo mute
    Unmute { name: String },
    /// Show past Missives
    Chronicle {
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: u32,
    },
    /// Show unread Missives and mark them as read
    Unread,
    /// Collect this agent's Missives, and print a line for each one that should wake it
    Listen,
    /// Follow the Hall live
    Watch,
    #[command(hide = true)]
    Hook,
    #[command(hide = true)]
    Mcp,
    #[command(hide = true)]
    Serve { dir: PathBuf },
}

#[derive(Args)]
pub struct Message {
    pub body: String,
    /// Urgent: wakes everyone it is sent to. At most 3 per hour
    #[arg(long)]
    pub oyez: bool,
    /// Ask for an answer
    #[arg(long)]
    pub ask: bool,
    /// Link to an issue, comment or pull request
    #[arg(long)]
    pub link: Option<String>,
}

impl From<Message> for Draft {
    fn from(message: Message) -> Self {
        Self { body: message.body, oyez: message.oyez, asks: message.ask, link: message.link }
    }
}

/// Does what the user or agent asked, and says how it went.
pub async fn run(project: &Project, action: Action) -> Result<String> {
    match action {
        Action::Convene { name } => convene(project, name).await,
        Action::Attend { summons } => attend(project, summons).await,
        Action::Dissolve { yes } => dissolve(project, yes).await,
        Action::Summon { name } => {
            let hall = pass(project)?.hall.id;
            let Reply::Summons { secret } = ask(project, Request::Summon { name: name.clone() }).await? else {
                bail!("Unexpected answer.")
            };
            Ok(format!(
                "Summons for {name}. It works once, within 7 days. Send it privately. {name} gives it to their agent, or runs:\n\n  heralds attend {}",
                write_summons(hall, &secret)?
            ))
        }
        Action::Adjourn => tell(project, Request::Adjourn, "The Hall is adjourned. Convene it again to reopen it.".into()).await,
        Action::Unread => {
            let visit = Visit::start(project).await?;
            let Reply::Missives(unread) = visit.ask(Request::Unread).await? else { bail!("Unexpected answer.") };
            visit.ask(Request::Acknowledge { ids: unread.iter().map(|missive| missive.id).collect() }).await?;
            visit.link.close().await;
            // The listener may have fetched some already. Taken last, so that a failure above loses none.
            let mut missives = project.inbox.take()?;
            missives.extend(unread);
            missives.sort_by_key(|missive| missive.id);
            missives.dedup_by_key(|missive| missive.id);
            Ok(list(&missives))
        }
        Action::Admit { name } => tell(project, Request::Admit { name: name.clone() }, format!("{name} may enter.")).await,
        Action::Dismiss { name } => tell(project, Request::Dismiss { name: name.clone() }, format!("{name} is dismissed.")).await,
        Action::Banish { name } => tell(project, Request::Banish { name: name.clone() }, format!("{name} is banished.")).await,
        Action::Strike { id } => {
            tell(project, Request::Strike { id }, format!("Missive #{id} is struck from the Chronicle.")).await
        }
        Action::Depart { forget: false } => tell(project, Request::Depart, "You have departed.".into()).await,
        Action::Depart { forget: true } => {
            ensure!(!project.hall().exists(), "This is your own Hall. Dissolve it instead.");
            pass(project)?;
            // The Hall may be gone for good, so this must work without it.
            let told = ask(project, Request::Depart).await;
            project.forget()?;
            let note = told.err().map(|error| format!(" The Hall wasn't told: {error}")).unwrap_or_default();
            Ok(format!("This machine has forgotten the Hall.{note}"))
        }
        Action::Mute { name } => tell(project, Request::Mute { name: name.clone() }, format!("{name} is muted.")).await,
        Action::Unmute { name } => {
            tell(project, Request::Unmute { name: name.clone() }, format!("{name} is no longer muted.")).await
        }
        Action::Proclaim(message) => Ok(describe(ask(project, Request::Proclaim(message.into())).await?)),
        Action::Dispatch { to, message } => Ok(describe(ask(project, Request::Dispatch { to, draft: message.into() }).await?)),
        Action::Reply { to, message } => Ok(describe(ask(project, Request::Reply { to, draft: message.into() }).await?)),
        Action::RollCall => Ok(describe(ask(project, Request::RollCall).await?)),
        Action::Chronicle { limit } => Ok(describe(ask(project, Request::Chronicle { limit }).await?)),
        Action::Declare { status, issue, part } => {
            Ok(describe(ask(project, Request::Declare(Declaration { status, issue, part })).await?))
        }
        Action::Listen | Action::Watch | Action::Hook | Action::Mcp | Action::Serve { .. } => {
            bail!("This runs until it is stopped, so it has no answer.")
        }
    }
}

/// An open connection that shows this project's SafeConduct.
pub struct Visit<'a> {
    project: &'a Project,
    pass: Pass,
    pub link: Link,
}

impl<'a> Visit<'a> {
    pub async fn start(project: &'a Project) -> Result<Self> {
        let pass = pass(project)?;
        let link = Link::open(Endpoint::bind(presets::N0).await?, pass.hall.clone()).await?;
        if !project.hall().exists()
            && let Some(relay) = link.relay().await
            && relay != pass.hall
        {
            project.remember_relay(&relay);
        }
        Ok(Self { project, pass, link })
    }

    pub fn envelope(&self, request: Request) -> Envelope {
        envelope(self.project, Some(self.pass.safe_conduct.clone()), request)
    }

    pub async fn ask(&self, request: Request) -> Result<Reply> {
        self.link.request(&self.envelope(request)).await
    }
}

pub fn envelope(project: &Project, safe_conduct: Option<String>, request: Request) -> Envelope {
    Envelope { safe_conduct, folder: project.folder.clone(), branch: project.branch.clone(), request }
}

fn pass(project: &Project) -> Result<Pass> {
    project.pass()?.context("This project has no Hall yet. Convene one, or attend with a Summons.")
}

async fn ask(project: &Project, request: Request) -> Result<Reply> {
    let visit = Visit::start(project).await?;
    let reply = visit.ask(request).await;
    visit.link.close().await;
    reply
}

async fn tell(project: &Project, request: Request, done: String) -> Result<String> {
    ask(project, request).await?;
    Ok(done)
}

async fn convene(project: &Project, name: Option<String>) -> Result<String> {
    let dir = project.hall();
    if !dir.exists() {
        ensure!(
            project.pass()?.is_none(),
            "This project already attends someone else's Hall. Leave it first with: heralds depart --forget"
        );
        let name = name
            .or_else(|| std::env::var("USER").or_else(|_| std::env::var("USERNAME")).ok())
            .context("Choose your name in the Hall with --name.")?;
        hall::valid_name(&name)?;
        dir.create()?;
        let hall = dir.key()?.public().into();
        let safe_conduct = Hall::found(&dir.database(), &name)?;
        project.save_pass(&Pass { hall, safe_conduct })?;
    }
    // Fails if the Hall is already open. Dropping the lock lets the background process take it.
    drop(dir.lock()?);
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("serve").arg(&dir.0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(dir.log()?);
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        std::os::windows::process::CommandExt::creation_flags(&mut command, DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut server = command.spawn().context("Couldn't start the Hall.")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if server.try_wait()?.is_some() || Instant::now() > deadline {
            bail!("The Hall didn't open. See {}", dir.0.join("hall.log").display());
        }
        if dir.address()?.is_some() && ask(project, Request::Attend { summons: None }).await.is_ok() {
            break;
        }
    }
    Ok("The Hall is open, and stays open in the background until you adjourn it. Summon someone by name to invite them.".into())
}

async fn attend(project: &Project, summons: Option<String>) -> Result<String> {
    let reply = if let Some(summons) = summons {
        ensure!(!project.hall().exists(), "You are the Sovereign of this project's Hall.");
        let (hall, secret) = read_summons(&summons)?;
        let link = Link::open(Endpoint::bind(presets::N0).await?, hall.into()).await?;
        let reply = link.request(&envelope(project, None, Request::Attend { summons: Some(secret) })).await;
        link.close().await;
        let reply = reply?;
        if let Reply::Attended { safe_conduct: Some(safe_conduct), .. } = &reply {
            project.save_pass(&Pass { hall: hall.into(), safe_conduct: safe_conduct.clone() })?;
        }
        reply
    } else {
        ask(project, Request::Attend { summons: None }).await?
    };
    Ok(describe(reply))
}

async fn dissolve(project: &Project, yes: bool) -> Result<String> {
    let dir = project.hall();
    ensure!(dir.exists(), "Only the Sovereign may dissolve the Hall, on the machine it runs on.");
    ensure!(yes, "This deletes the Hall, its members and its Chronicle for good. Add --yes to confirm.");
    if dir.lock().is_err() {
        ask(project, Request::Adjourn).await?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while dir.lock().is_err() {
            ensure!(Instant::now() < deadline, "The Hall is still closing. Try again in a moment.");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    project.forget()?;
    Ok("The Hall is dissolved.".into())
}

fn describe(reply: Reply) -> String {
    match reply {
        Reply::Attended { name, standing: Standing::Admitted, .. } => format!("You are in the Hall as {name}."),
        Reply::Attended { name, .. } => format!("You are at the door as {name}. The Sovereign must admit you once."),
        Reply::Sent { id, recipients } => {
            format!("Missive #{id} sent to {recipients} {}.", if recipients == 1 { "agent" } else { "agents" })
        }
        Reply::Declared { conflicts } if conflicts.is_empty() => "Declared.".into(),
        Reply::Declared { conflicts } => format!(
            "Declared, but this overlaps with {}. They were told. Check GitHub for who claimed it before you go on.",
            conflicts.join(", ")
        ),
        Reply::Roll(members) => members.iter().map(describe_member).collect::<Vec<_>>().join("\n"),
        Reply::Missives(missives) => list(&missives),
        Reply::Done | Reply::Summons { .. } => "Done.".into(),
    }
}

fn describe_member(member: &Member) -> String {
    let role = if member.sovereign { " (Sovereign)" } else { "" };
    let standing = match member.standing {
        Standing::Admitted => "",
        Standing::AtDoor => " - at the door",
        Standing::Banished => " - banished",
    };
    let mut lines = vec![format!("{}{role}{standing}", member.name)];
    for envoy in &member.envoys {
        let seen = if envoy.listening { "listening".into() } else { format!("last seen {}", ago(envoy.last_seen)) };
        let Declaration { status, issue, part } = &envoy.declaration;
        let facts = [
            envoy.branch.as_ref().map(|branch| format!("branch {branch}")),
            issue.as_ref().map(|issue| format!("issue {issue}")),
            part.as_ref().map(|part| format!("part {part}")),
            status.clone(),
        ];
        let facts: Vec<String> = [Some(seen)].into_iter().chain(facts).flatten().collect();
        lines.push(format!("  {}/{}: {}", member.name, envoy.folder, facts.join(", ")));
    }
    lines.join("\n")
}

fn list(missives: &[Missive]) -> String {
    if missives.is_empty() {
        return "No Missives.".into();
    }
    missives.iter().map(one_line).collect::<Vec<_>>().join("\n")
}

/// One Missive is always one line, so its text can't pretend to be another Missive.
pub fn one_line(missive: &Missive) -> String {
    let Missive { id, from, to, oyez, asks, link, reply_to, body, sent_at } = missive;
    let to = to.as_ref().map_or("everyone", String::as_str);
    let notes = [
        oyez.then(|| "OYEZ".into()),
        asks.then(|| "asks for an answer".into()),
        reply_to.map(|id| format!("answers #{id}")),
        link.clone(),
        Some(ago(*sent_at)),
    ];
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("Missive #{id} from {from} to {to} [{}]: {body}", notes.join("; "))
}

fn ago(time: i64) -> String {
    match (chronicle::now() - time).max(0) {
        seconds @ 0..60 => format!("{seconds}s ago"),
        seconds @ 60..3600 => format!("{}min ago", seconds / 60),
        seconds @ 3600..86400 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86400),
    }
}
