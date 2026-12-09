//! `truenasctl export`: the box's managed objects as YAML files, for `import` to turn into
//! custom resources.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Args;
use tracing::{info, warn};
use truenas_api::Client;
use truenas_operator::export::{Options, Skip, run};

#[derive(Args, Debug)]
pub struct ExportArgs {
    /// Directory to write into: empty, missing, or a previous export (it holds `box.yaml`),
    /// anything else is refused. In a previous export, files for objects that no longer exist
    /// are removed and files that are not `*.yaml` are left alone.
    #[arg(long, short, default_value = "export")]
    out: PathBuf,
    /// Also export what the system owns: builtin users, groups, ACL templates and privileges,
    /// the default certificate, pool roots, the system and apps datasets, disks.
    #[arg(long)]
    include_system: bool,
    /// Also export datasets democratic-csi created and the shares, extents, namespaces and
    /// snapshots on them.
    #[arg(long)]
    include_csi: bool,
    /// Also export ZFS snapshots (data rather than configuration, often thousands).
    #[arg(long)]
    include_snapshots: bool,
    /// Also export each App's compose (its environment may hold secrets); without it an app
    /// exports as its summary and `import` skips it.
    #[arg(long)]
    include_app_compose: bool,
}

pub async fn run_export(client: &Client, args: ExportArgs) -> Result<()> {
    let options = Options {
        include_system: args.include_system,
        include_csi: args.include_csi,
        include_snapshots: args.include_snapshots,
        include_app_compose: args.include_app_compose,
    };
    let cx = truenas_operator::external::ExternalContext::new(client.clone());
    let report = run(&cx, &args.out, &options)
        .await
        .with_context(|| format!("export into {}", args.out.display()))?;
    for (plural, why, n) in &report.skipped {
        let reason = match why {
            Skip::System(what) => format!("{what} (--include-system)"),
            Skip::Csi => "democratic-csi's (--include-csi)".to_string(),
            Skip::Snapshots => "snapshots (--include-snapshots)".to_string(),
        };
        info!(kind = %plural, count = n, "skipped {reason}");
    }
    for service in &report.denied {
        warn!(service, "not exported: the API key's roles cannot read it");
    }
    info!(
        files = report.written,
        removed = report.removed,
        out = %args.out.display(),
        "export complete"
    );
    Ok(())
}
