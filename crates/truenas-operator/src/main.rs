//! `truenas-operator`: run the controllers, or print the CRDs.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use tokio::{
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, error, info, info_span, warn};
use truenas_operator::{
    external::External,
    for_each_kind,
    http::{self, Readiness},
    kinds::{
        self, CronTask, Dataset, Group, NfsSettings, NfsShare, ReplicationTask, SmbSettings,
        SmbShare, SnapshotTask, SshSettings, SystemService, User, VirtualMachine, VmDevice,
    },
    logging::{self, LogFormat},
    provider::run_provider_controller,
    reconcile::{Context, run_controller},
};

/// How long in-flight reconciles get to finish after shutdown starts; inside the pod's
/// termination grace period (30 s) so Kubernetes does not kill them first.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(25);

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

/// Why a supervised task returned.
enum Outcome {
    /// SIGTERM or SIGINT arrived.
    Signal,
    /// A controller's stream ended. Expected after shutdown began, a fault before.
    ControllerEnded { kind: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    logging::init(cli.logging.log_format).context("initialise logging")?;
    match cli.command {
        Command::Crds => {
            for crd in kinds::crds() {
                print!("---\n{}", truenas_operator::yaml::to_string(&crd)?);
            }
            Ok(())
        }
        Command::Run {
            poll_interval,
            http_addr,
        } => run(poll_interval, http_addr).await,
    }
}

async fn run(poll_interval: Duration, http_addr: SocketAddr) -> Result<()> {
    let kube = kube::Client::try_default()
        .await
        .context("connect to the Kubernetes API")?;
    let ctx = Arc::new(Context::new(kube, poll_interval));
    let shutdown = CancellationToken::new();
    // The server outlives the controllers: it stops on its own token, cancelled by the
    // supervisor once everything else has drained, so a scrape or probe during the drain still
    // gets an answer (`/readyz` already says 503).
    let http_shutdown = CancellationToken::new();
    let readiness = Readiness::default();
    let mut tasks = JoinSet::new();

    // Bound before the controllers start so a bad address or a busy port is a plain startup
    // error rather than a half-running operator.
    let listener = http::bind(http_addr).await?;
    let metrics = ctx.metrics.clone();
    let ready = readiness.clone();
    let token = http_shutdown.clone();
    tasks.spawn(
        async move {
            if let Err(e) = http::serve_on(listener, metrics, ready, token).await {
                error!(error = %e, "http server failed");
            }
            Outcome::ControllerEnded {
                kind: "http".into(),
            }
        }
        .instrument(info_span!("http")),
    );

    let mut term = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
    let mut int = signal(SignalKind::interrupt()).context("install SIGINT handler")?;
    let token = shutdown.clone();
    tasks.spawn(
        async move {
            tokio::select! {
                _ = term.recv() => Outcome::Signal,
                _ = int.recv() => Outcome::Signal,
                _ = token.cancelled() => Outcome::ControllerEnded { kind: "signals".into() },
            }
        }
        .instrument(info_span!("signals")),
    );

    let ctx_p = ctx.clone();
    let token = shutdown.clone();
    tasks.spawn(
        async move {
            run_provider_controller(ctx_p, token).await;
            Outcome::ControllerEnded {
                kind: "ProviderConfig".into(),
            }
        }
        .instrument(info_span!("controller", kind = "ProviderConfig")),
    );
    macro_rules! spawn {
        ($kind:ident) => {
            spawn_controller::<$kind>(&mut tasks, &ctx, &shutdown);
        };
    }
    for_each_kind!(spawn);
    readiness.ready();

    supervise(tasks, shutdown, http_shutdown, readiness).await
}

fn spawn_controller<K: External>(
    tasks: &mut JoinSet<Outcome>,
    ctx: &Arc<Context>,
    shutdown: &CancellationToken,
) {
    let kind = K::kind(&()).into_owned();
    let span = info_span!("controller", kind = %kind);
    let ctx = ctx.clone();
    let shutdown = shutdown.clone();
    tasks.spawn(
        async move {
            run_controller::<K>(ctx, shutdown).await;
            Outcome::ControllerEnded { kind }
        }
        .instrument(span),
    );
}

/// Wait for the tasks. A signal starts a graceful shutdown; a controller ending before one
/// started is a fault that also starts the shutdown and makes the process exit non-zero, so
/// Kubernetes restarts it instead of leaving a half-running operator. `/readyz` goes to 503 the
/// moment shutdown starts; the HTTP server itself is the last task stopped, once only it is left.
async fn supervise(
    mut tasks: JoinSet<Outcome>,
    shutdown: CancellationToken,
    http_shutdown: CancellationToken,
    readiness: Readiness,
) -> Result<()> {
    let mut fault = false;
    loop {
        let next = if shutdown.is_cancelled() {
            // Every other task observes `shutdown`, so the one task left is the server.
            if tasks.len() == 1 {
                http_shutdown.cancel();
            }
            match tokio::time::timeout(DRAIN_TIMEOUT, tasks.join_next()).await {
                Ok(next) => next,
                Err(_elapsed) => {
                    warn!(
                        remaining = tasks.len(),
                        "drain timed out; aborting remaining tasks"
                    );
                    tasks.shutdown().await;
                    None
                }
            }
        } else {
            tasks.join_next().await
        };
        let Some(result) = next else {
            break;
        };
        match result {
            Ok(Outcome::Signal) => {
                info!("shutdown signal received; finishing in-flight reconciles");
                readiness.not_ready();
                shutdown.cancel();
            }
            Ok(Outcome::ControllerEnded { kind }) if shutdown.is_cancelled() => {
                debug!(kind, "stopped");
            }
            Ok(Outcome::ControllerEnded { kind }) => {
                error!(kind, "controller stopped unexpectedly; shutting down");
                fault = true;
                readiness.not_ready();
                shutdown.cancel();
            }
            Err(join) => {
                error!(error = %join, "controller task failed; shutting down");
                fault = true;
                readiness.not_ready();
                shutdown.cancel();
            }
        }
    }
    if fault {
        anyhow::bail!("a controller stopped; exiting so the pod restarts");
    }
    Ok(())
}
