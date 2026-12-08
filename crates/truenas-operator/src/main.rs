//! `truenas-operator`: run the controllers, or print the CRDs.

use std::{net::SocketAddr, time::Duration};

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use kube::CustomResourceExt;
use truenas_operator::{
    crd::ProviderConfig,
    logging::{self, LogFormat},
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(flatten)]
    logging: Logging,
    #[command(subcommand)]
    command: Command,
}

/// `RUST_LOG` sets the filter (default `info,kube=warn`).
#[derive(Args)]
struct Logging {
    /// Line format on stdout.
    #[arg(
        long,
        env = "TRUENAS_OPERATOR_LOG_FORMAT",
        default_value = "json",
        value_enum,
        global = true
    )]
    log_format: LogFormat,
}

#[derive(Subcommand)]
enum Command {
    /// Watch the custom resources and reconcile them against the box.
    Run {
        /// How often an in-sync resource is re-checked for drift, for example `5m` or `1h 30m`.
        #[arg(
            long,
            env = "TRUENAS_OPERATOR_POLL_INTERVAL",
            default_value = "5m",
            value_parser = humantime::parse_duration
        )]
        poll_interval: Duration,
        /// Address for `/metrics`, `/healthz` and `/readyz`.
        #[arg(
            long,
            env = "TRUENAS_OPERATOR_HTTP_ADDR",
            default_value = "0.0.0.0:8080"
        )]
        http_addr: SocketAddr,
    },
    /// Print the CustomResourceDefinitions as a multi-document YAML stream.
    Crds,
}

/// Every CRD this operator serves, in install order.
fn crds()
-> Vec<k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition>
{
    vec![ProviderConfig::crd()]
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    logging::init(cli.logging.log_format).context("initialise logging")?;
    match cli.command {
        Command::Crds => {
            for crd in crds() {
                print!("---\n{}", serde_yaml_ng::to_string(&crd)?);
            }
            Ok(())
        }
        Command::Run { .. } => anyhow::bail!("the controllers arrive with the reconciler"),
    }
}
