//! The command line.

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use truenas_api::{Client, Credentials, Endpoint, secret::Secret};

use crate::{
    call::CallArgs, diff::DiffArgs, export::ExportArgs, import::ImportArgs, jobs::JobsArgs,
    output::Output,
};

#[derive(Parser, Debug)]
#[command(name = "truenasctl", version, about, propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub connection: ConnectionArgs,
    /// How results are printed.
    #[arg(long, global = true, value_enum, default_value_t = Output::Json, env = "TRUENAS_OUTPUT")]
    pub output: Output,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Show the box's version, hostname and the session's roles.
    Info,
    /// Call any API method with positional JSON parameters.
    Call(CallArgs),
    /// List, wait for, abort, or read the logs of jobs.
    Jobs(JobsArgs),
    /// Write every managed object of the box as YAML files, secrets redacted.
    Export(ExportArgs),
    /// Turn an export into custom resources that adopt the box's objects (offline).
    Import(ImportArgs),
    /// Show what the operator would do for a directory of custom resources (reads the box only).
    Diff(DiffArgs),
}

/// Where the box is and who logs in. The API key comes from `TRUENAS_API_KEY` or a file,
/// never from a flag: flags are visible to every user of the machine through `ps`.
#[derive(Args, Debug)]
pub struct ConnectionArgs {
    /// The box: `https://nas.example.test`, `https://192.0.2.10:444`, or `http://` without TLS.
    #[arg(long, global = true, env = "TRUENAS_URL", value_parser = Endpoint::parse)]
    pub url: Option<Endpoint>,
    /// The user the API key belongs to.
    #[arg(long, global = true, env = "TRUENAS_USER")]
    pub username: Option<String>,
    /// Read the API key from this file (the `TRUENAS_API_KEY` environment variable is the
    /// alternative).
    #[arg(long, global = true, env = "TRUENAS_API_KEY_FILE")]
    pub api_key_file: Option<PathBuf>,
    /// Accept the box's TLS certificate without verification (factory self-signed certificate).
    #[arg(long, global = true, env = "TRUENAS_INSECURE")]
    pub insecure: bool,
    /// Seconds to wait for each call's reply.
    #[arg(long, global = true, default_value_t = 30)]
    pub timeout: u64,
}

const API_KEY_ENV: &str = "TRUENAS_API_KEY";

impl ConnectionArgs {
    /// Connect and log in.
    pub async fn connect(&self) -> Result<Client> {
        let endpoint = self
            .url
            .clone()
            .context("box address missing: set TRUENAS_URL or pass --url")?;
        let username = self
            .username
            .clone()
            .context("username missing: set TRUENAS_USER or pass --username")?;
        let api_key = self.api_key()?;
        let client = Client::builder(endpoint, Credentials { username, api_key })
            .insecure_skip_verify(self.insecure)
            .call_timeout(Duration::from_secs(self.timeout))
            .user_agent(concat!("truenasctl/", env!("CARGO_PKG_VERSION")))
            .connect()
            .await?;
        Ok(client)
    }

    fn api_key(&self) -> Result<Secret> {
        if let Ok(key) = std::env::var(API_KEY_ENV)
            && !key.trim().is_empty()
        {
            return Ok(Secret::new(key.trim()));
        }
        let path = self
            .api_key_file
            .as_ref()
            .context("API key missing: set TRUENAS_API_KEY or TRUENAS_API_KEY_FILE")?;
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("read API key from {}", path.display()))?;
        let key = contents.trim();
        anyhow::ensure!(!key.is_empty(), "API key file {} is empty", path.display());
        Ok(Secret::new(key))
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_key_is_never_a_flag() {
        let cmd = Cli::command();
        for arg in cmd.get_arguments() {
            assert_ne!(
                arg.get_long(),
                Some("api-key"),
                "the key must not be a flag"
            );
            assert_ne!(arg.get_env().map(|e| e.to_str()), Some(Some(API_KEY_ENV)));
        }
    }

    #[test]
    fn the_definition_is_consistent() {
        Cli::command().debug_assert();
    }
}
