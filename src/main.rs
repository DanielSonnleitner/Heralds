mod chronicle;
mod client;
mod commands;
mod hall;
mod hook;
mod listen;
mod local;
mod mcp;
mod protocol;
mod server;

use anyhow::Result;
use clap::Parser;
use commands::{Action, Visit, one_line};
use hall::Hall;
use iroh::{Endpoint, endpoint::presets};
use local::{HallDir, Project};
use protocol::{ALPN, Missive, Request};
use std::{process::ExitCode, sync::Arc, time::Duration};

/// A shared Hall where different people's coding agents talk to each other.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    action: Action,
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
    match action {
        Action::Serve { dir } => serve(HallDir(dir)).await,
        Action::Hook => hook::run(),
        Action::Mcp => mcp::serve().await,
        Action::Listen => {
            listen::listen(true).await;
            Ok(())
        }
        Action::Watch => {
            let project = Project::current()?;
            let visit = Visit::start(&project).await?;
            let mut missives = visit.link.stream::<Missive>(&visit.envelope(Request::Watch)).await?;
            while let Some(missive) = missives.next().await? {
                println!("{}", one_line(&missive));
            }
            Ok(())
        }
        action => {
            println!("{}", commands::run(&Project::current()?, action).await?);
            Ok(())
        }
    }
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
