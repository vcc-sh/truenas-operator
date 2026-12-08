//! `jobs`: the box's job table.

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use truenas_api::{
    Client,
    job::{JobId, JobState},
};

use crate::output::Output;

#[derive(Args, Debug)]
pub struct JobsArgs {
    #[command(subcommand)]
    pub command: JobsCommand,
}

#[derive(Subcommand, Debug)]
pub enum JobsCommand {
    /// List jobs, newest last.
    List {
        /// Only jobs in this state (RUNNING, SUCCESS, FAILED, ...).
        #[arg(long, value_parser = clap::value_parser!(JobState))]
        state: Option<JobState>,
    },
    /// Wait for a job to finish and print its result.
    Wait { id: i64 },
    /// Abort a running job.
    Abort { id: i64 },
    /// Print the job's log excerpt.
    Logs { id: i64 },
}

pub async fn run(client: &Client, args: &JobsArgs, output: Output) -> Result<()> {
    match &args.command {
        JobsCommand::List { state } => {
            let filters = state
                .as_ref()
                .map(|s| vec![json!(["state", "=", s.to_string()])])
                .unwrap_or_default();
            let jobs = client.jobs(filters).await?;
            output.print(&jobs)
        }
        JobsCommand::Wait { id } => {
            let result: Value = client.wait_job(JobId(*id), None).await?;
            output.print(&result)
        }
        JobsCommand::Abort { id } => {
            client.abort_job(JobId(*id)).await?;
            Ok(())
        }
        JobsCommand::Logs { id } => {
            let job = client.job(JobId(*id)).await?;
            // The newtype derefs to its string; the Value route keeps this free of the
            // generated type's name.
            let excerpt = serde_json::to_value(&job)?["logs_excerpt"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            println!("{excerpt}");
            Ok(())
        }
    }
}
