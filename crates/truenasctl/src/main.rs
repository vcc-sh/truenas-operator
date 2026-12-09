//! `truenasctl`: call any method of a TrueNAS box from the command line, with the parameters
//! checked against the API document before anything is sent, and jobs waited on.

use std::process::ExitCode;

use anyhow::Result;
use clap::{CommandFactory, Parser, error::ErrorKind};
use tracing_subscriber::EnvFilter;

mod call;
mod cli;
mod export;
// Task 6 wires `diff --base` to this; remove the allow then.
#[allow(dead_code)]
mod git;
mod import;
mod info;
mod jobs;
mod output;

use cli::{Cli, Command};

/// What the process exits with, by what went wrong.
mod exit {
    pub const OK: u8 = 0;
    /// Bad arguments, missing or refused credentials, parameters the API document rejects.
    pub const USAGE: u8 = 1;
    /// The box answered the call with an error.
    pub const API: u8 = 2;
    /// The job ended failed or aborted, vanished, or did not finish in time.
    pub const JOB: u8 = 3;
    /// The API key's roles do not allow the call.
    pub const ROLE: u8 = 4;
    /// The box is unreachable, closed the connection, or lacks the pinned API version.
    pub const UNREACHABLE: u8 = 5;
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => {
            e.exit()
        }
        Err(e) => {
            // clap would exit 2; usage errors are 1 here so 2 can mean "the box said no".
            let _ = e.format(&mut Cli::command()).print();
            return ExitCode::from(exit::USAGE);
        }
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    match run(cli).await {
        Ok(()) => ExitCode::from(exit::OK),
        Err(e) => {
            eprintln!("truenasctl: {e:#}");
            ExitCode::from(exit_code(&e))
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let Cli {
        connection,
        output,
        command,
    } = cli;
    // Import reads files only; no box is contacted.
    if let Command::Import(args) = command {
        return import::run(args);
    }
    // Everything that can be checked offline happens before the connection is opened.
    let prepared = match &command {
        Command::Call(args) => Some(call::prepare(args)?),
        Command::Info | Command::Jobs(_) | Command::Export(_) | Command::Import(_) => None,
    };
    let client = connection.connect().await?;
    let result = match (command, prepared) {
        (Command::Info, _) => info::run(&client, output).await,
        (Command::Call(args), Some(prepared)) => call::run(&client, &args, prepared, output).await,
        (Command::Jobs(args), _) => jobs::run(&client, &args, output).await,
        (Command::Export(args), _) => export::run_export(&client, args).await,
        (Command::Import(_), _) => unreachable!("import returns before connecting"),
        (Command::Call(_), None) => unreachable!("call is prepared before connecting"),
    };
    // Closing is a courtesy to the box; the command's own outcome is what matters.
    let _ = client.close().await;
    result
}

fn exit_code(err: &anyhow::Error) -> u8 {
    use truenas_api::Error as E;
    match err.downcast_ref::<E>() {
        Some(
            E::Api(_)
            | E::TooManyCalls { .. }
            | E::Decode { .. }
            | E::Encode { .. }
            | E::JobMethod { .. },
        ) => exit::API,
        Some(E::Job { .. } | E::JobGone(_) | E::JobTimeout(_)) => exit::JOB,
        Some(E::RoleDenied { .. }) => exit::ROLE,
        Some(
            E::ApiVersionUnsupported { .. }
            | E::Transport(_)
            | E::Tls(_)
            | E::Disconnected { .. }
            | E::NotConnected { .. }
            | E::Closed { .. }
            | E::Timeout { .. },
        ) => exit::UNREACHABLE,
        // AuthFailed and Config are the caller's to fix; anything else is a usage error too.
        Some(_) | None => exit::USAGE,
    }
}
