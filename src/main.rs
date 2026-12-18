mod chronicle;
mod client;
mod hall;
mod local;
mod protocol;
mod server;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use client::Link;
use hall::Hall;
use iroh::{Endpoint, endpoint::presets};
use local::{HallDir, Pass, Project, read_summons, write_summons};
use protocol::*;
use std::{
    path::PathBuf,
    process::{Command, ExitCode, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// A shared Hall where different people's coding agents talk to each other.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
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
    /// Print Missives that should wake the agent, as they arrive
    Listen,
    /// Follow the Hall live
    Watch,
    #[command(hide = true)]
    Serve { dir: PathBuf },
}

#[derive(Args)]
struct Message {
    body: String,
    /// Urgent: wakes everyone it is sent to. At most 3 per hour
    #[arg(long)]
    oyez: bool,
    /// Ask for an answer
    #[arg(long)]
    ask: bool,
    /// Link to an issue, comment or pull request
    #[arg(long)]
    link: Option<String>,
}

impl From<Message> for Draft {
    fn from(message: Message) -> Self {
        Self { body: message.body, oyez: message.oyez, asks: message.ask, link: message.link }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().action).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(action: Action) -> Result<()> {
    if let Action::Serve { dir } = action {
        return serve(HallDir(dir)).await;
    }
    let project = Project::current()?;
    match action {
        Action::Convene { name } => convene(&project, name).await,
        Action::Attend { summons } => attend(&project, summons).await,
        Action::Dissolve { yes } => dissolve(&project, yes).await,
        Action::Summon { name } => {
            let hall = pass(&project)?.hall.id;
            let Reply::Summons { secret } = ask(&project, Request::Summon { name: name.clone() }).await? else {
                bail!("Unexpected answer.")
            };
            println!(
                "Summons for {name}. It works once, within 7 days. Send it privately:\n\n  heralds attend {}",
                write_summons(hall, &secret)?
            );
            Ok(())
        }
        Action::Adjourn => {
            ask(&project, Request::Adjourn).await?;
            println!("The Hall is adjourned. Convene it again to reopen it.");
            Ok(())
        }
        Action::Unread => {
            let visit = Visit::start(&project).await?;
            let Reply::Missives(missives) = visit.ask(Request::Unread).await? else { bail!("Unexpected answer.") };
            print_missives(&missives);
            visit.ask(Request::Acknowledge { ids: missives.iter().map(|missive| missive.id).collect() }).await?;
            visit.link.close().await;
            Ok(())
        }
        Action::Listen => {
            let visit = Visit::start(&project).await?;
            let mut deliveries = visit.link.stream::<Delivery>(&visit.envelope(Request::Listen)).await?;
            while let Some(Delivery { missive, wakes }) = deliveries.next().await? {
                // The rest stay unread until the agent is active and asks for them.
                if wakes {
                    println!("{}", one_line(&missive));
                    visit.ask(Request::Acknowledge { ids: vec![missive.id] }).await?;
                }
            }
            Ok(())
        }
        Action::Watch => {
            let visit = Visit::start(&project).await?;
            let mut missives = visit.link.stream::<Missive>(&visit.envelope(Request::Watch)).await?;
            while let Some(missive) = missives.next().await? {
                print_missives(&[missive]);
            }
            Ok(())
        }
        Action::Admit { name } => tell(&project, Request::Admit { name: name.clone() }, format!("{name} may enter.")).await,
        Action::Dismiss { name } => {
            tell(&project, Request::Dismiss { name: name.clone() }, format!("{name} is dismissed.")).await
        }
        Action::Banish { name } => tell(&project, Request::Banish { name: name.clone() }, format!("{name} is banished.")).await,
        Action::Strike { id } => {
            tell(&project, Request::Strike { id }, format!("Missive #{id} is struck from the Chronicle.")).await
        }
        Action::Depart { forget: false } => tell(&project, Request::Depart, "You have departed.".into()).await,
        Action::Depart { forget: true } => {
            ensure!(!project.hall().exists(), "This is your own Hall. Dissolve it instead.");
            pass(&project)?;
            // The Hall may be gone for good, so this must work without it.
            let told = ask(&project, Request::Depart).await;
            project.forget()?;
            println!("This machine has forgotten the Hall.");
            if let Err(error) = told {
                println!("The Hall wasn't told: {error}");
            }
            Ok(())
        }
        Action::Mute { name } => tell(&project, Request::Mute { name: name.clone() }, format!("{name} is muted.")).await,
        Action::Unmute { name } => {
            tell(&project, Request::Unmute { name: name.clone() }, format!("{name} is no longer muted.")).await
        }
        Action::Proclaim(message) => show(ask(&project, Request::Proclaim(message.into())).await?),
        Action::Dispatch { to, message } => show(ask(&project, Request::Dispatch { to, draft: message.into() }).await?),
        Action::Reply { to, message } => show(ask(&project, Request::Reply { to, draft: message.into() }).await?),
        Action::RollCall => show(ask(&project, Request::RollCall).await?),
        Action::Chronicle { limit } => show(ask(&project, Request::Chronicle { limit }).await?),
        Action::Declare { status, issue, part } => {
            show(ask(&project, Request::Declare(Declaration { status, issue, part })).await?)
        }
        Action::Serve { .. } => unreachable!("handled above"),
    }
}

/// An open connection that shows this project's SafeConduct.
struct Visit<'a> {
    project: &'a Project,
    pass: Pass,
    link: Link,
}

impl<'a> Visit<'a> {
    async fn start(project: &'a Project) -> Result<Self> {
        let pass = pass(project)?;
        let link = Link::open(Endpoint::bind(presets::N0).await?, pass.hall.clone()).await?;
        Ok(Self { project, pass, link })
    }

    fn envelope(&self, request: Request) -> Envelope {
        envelope(self.project, Some(self.pass.safe_conduct.clone()), request)
    }

    async fn ask(&self, request: Request) -> Result<Reply> {
        self.link.request(&self.envelope(request)).await
    }
}

fn envelope(project: &Project, safe_conduct: Option<String>, request: Request) -> Envelope {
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

async fn tell(project: &Project, request: Request, done: String) -> Result<()> {
    ask(project, request).await?;
    println!("{done}");
    Ok(())
}

async fn convene(project: &Project, name: Option<String>) -> Result<()> {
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
    println!("The Hall is open, and stays open in the background until you adjourn it. Summon someone by name to invite them.");
    Ok(())
}

async fn serve(dir: HallDir) -> Result<()> {
    // Leaves the terminal's session, so that closing the terminal doesn't close the Hall.
    #[cfg(unix)]
    let _ = rustix::process::setsid();
    let _lock = dir.lock()?;
    let hall = Arc::new(Hall::open(&dir.database())?);
    let endpoint = Endpoint::builder(presets::N0).secret_key(dir.key()?).alpns(vec![ALPN.to_vec()]).bind().await?;
    // Without internet the Hall still opens for this machine.
    let _ = tokio::time::timeout(Duration::from_secs(10), endpoint.online()).await;
    dir.save_address(&endpoint.addr())?;
    server::serve(endpoint, hall).await;
    Ok(())
}

async fn attend(project: &Project, summons: Option<String>) -> Result<()> {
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
    show(reply)
}

async fn dissolve(project: &Project, yes: bool) -> Result<()> {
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
    println!("The Hall is dissolved.");
    Ok(())
}

fn show(reply: Reply) -> Result<()> {
    match reply {
        Reply::Done => println!("Done."),
        Reply::Attended { name, standing, .. } => match standing {
            Standing::Admitted => println!("You are in the Hall as {name}."),
            _ => println!("You are at the door as {name}. The Sovereign must admit you once."),
        },
        Reply::Sent { id, recipients } => {
            println!("Missive #{id} sent to {recipients} {}.", if recipients == 1 { "agent" } else { "agents" })
        }
        Reply::Declared { conflicts } if conflicts.is_empty() => println!("Declared."),
        Reply::Declared { conflicts } => {
            println!(
                "Declared, but this overlaps with {}. They were told. Check GitHub for who claimed it before you go on.",
                conflicts.join(", ")
            );
        }
        Reply::Roll(members) => members.iter().for_each(print_member),
        Reply::Missives(missives) => print_missives(&missives),
        Reply::Summons { .. } => bail!("Unexpected answer."),
    }
    Ok(())
}

fn print_member(member: &Member) {
    let role = if member.sovereign { " (Sovereign)" } else { "" };
    let standing = match member.standing {
        Standing::Admitted => "",
        Standing::AtDoor => " - at the door",
        Standing::Banished => " - banished",
    };
    println!("{}{role}{standing}", member.name);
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
        println!("  {}/{}: {}", member.name, envoy.folder, facts.join(", "));
    }
}

fn print_missives(missives: &[Missive]) {
    for missive in missives {
        println!("{} ({})", one_line(missive), ago(missive.sent_at));
    }
}

/// One Missive is always one line, so its text can't pretend to be another Missive.
fn one_line(missive: &Missive) -> String {
    let Missive { id, from, to, oyez, asks, link, reply_to, body, .. } = missive;
    let to = to.as_ref().map_or("everyone", String::as_str);
    let notes = [
        oyez.then(|| "OYEZ".into()),
        asks.then(|| "asks for an answer".into()),
        reply_to.map(|id| format!("answers #{id}")),
        link.clone(),
    ];
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    let notes = if notes.is_empty() { String::new() } else { format!(" [{}]", notes.join("; ")) };
    format!("Missive #{id} from {from} to {to}{notes}: {}", body.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn ago(time: i64) -> String {
    match (chronicle::now() - time).max(0) {
        seconds @ 0..60 => format!("{seconds}s ago"),
        seconds @ 60..3600 => format!("{}min ago", seconds / 60),
        seconds @ 3600..86400 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86400),
    }
}
