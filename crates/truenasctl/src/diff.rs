//! `truenasctl diff`: what the operator would do on its next reconcile of a directory of custom
//! resources, and, with `--base`, what removing the ones gone since a git ref would do to the box.
//! Reads the box only.

use std::{
    collections::BTreeSet,
    fmt::Write as _,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use tracing::info;
use truenas_api::Client;
use truenas_operator::{
    diff::{self, Action, Options, Plan, Row},
    external::ExternalContext,
    manifests,
};

use crate::{exit, git};

#[derive(Args, Debug)]
pub struct DiffArgs {
    /// Root directory of the custom resources, or `-` for a YAML stream on stdin.
    pub dir: PathBuf,
    /// Also report resources removed since this git ref (default: the remote's default branch).
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "REF")]
    pub base: Option<String>,
    /// The ProviderConfig whose resources are planned, `NAMESPACE/NAME` or a `NAME` used in one
    /// namespace only; required when the input names several.
    #[arg(long, value_name = "[NAMESPACE/]NAME")]
    pub provider_config: Option<String>,
    /// `metadata.namespace` for resources that have none.
    #[arg(long, short)]
    pub namespace: Option<String>,
    /// How the plan is printed.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    pub format: Format,
    /// Show the box value and the git value of every differing field.
    #[arg(long, short)]
    pub verbose: bool,
    /// Exit 6 when the operator would do anything (any row neither in sync nor paused).
    #[arg(long)]
    pub exit_code: bool,
    /// Box lookups in flight at once.
    #[arg(long, default_value_t = 8)]
    pub concurrency: usize,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
    Yaml,
}

/// How the command ended, for the process exit code.
pub struct Outcome {
    pub exit: u8,
}

/// The input, read and checked before the box is contacted.
pub struct Prepared(diff::Prepared);

fn options(args: &DiffArgs) -> Options {
    Options {
        provider_config: args.provider_config.clone(),
        concurrency: args.concurrency,
        verbose: args.verbose,
    }
}

/// Read the resources, and with `--base` the committed ones, then choose the ProviderConfig
/// and order the references, all without contacting the box.
pub fn prepare(args: &DiffArgs) -> Result<Prepared> {
    let namespace = args.namespace.as_deref();
    let stdin = args.dir == Path::new("-");
    if stdin && args.base.is_some() {
        anyhow::bail!("--base needs a directory in a git repository, not stdin");
    }
    if !stdin && args.dir.is_file() {
        anyhow::bail!("DIR is a file; pass the directory, or - for stdin");
    }
    let current = if stdin {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("read stdin")?;
        manifests::load_stream(&text, "stdin", namespace)?
    } else {
        manifests::load_dir(&args.dir, namespace)?
    };
    let base = match args.base.as_deref() {
        None => None,
        Some(reference) => {
            let reference = Some(reference).filter(|r| !r.is_empty());
            let base = git::read_base(&args.dir, reference)?;
            info!(reference = %base.reference, commit = %base.commit, files = base.files.len(), "base");
            let set = manifests::load_files(base.files, namespace).with_context(|| {
                format!("the resources at {} ({})", base.reference, base.commit)
            })?;
            Some(set)
        }
    };
    let prepared = diff::prepare(current, base, &options(args)).map_err(|e| match e {
        diff::Error::Providers(names) => anyhow::anyhow!(
            "the input names several ProviderConfigs ({}); pass --provider-config to choose one",
            names.into_iter().collect::<Vec<_>>().join(", ")
        ),
        diff::Error::ProviderChoice { .. } => anyhow::anyhow!("--provider-config: {e}"),
        e => anyhow::Error::new(e),
    })?;
    Ok(Prepared(prepared))
}

/// Plan against the box, print the plan, and say what to exit with.
pub async fn run(client: &Client, args: &DiffArgs, prepared: Prepared) -> Result<Outcome> {
    let Prepared(prepared) = prepared;
    info!(
        resources = prepared.resources(),
        removed = prepared.removed(),
        "planning"
    );
    let cx = ExternalContext::new(client.clone());
    let plan = diff::plan(prepared, &cx, &options(args))
        .await
        .map_err(|e| match e {
            // Unwrapped, so the exit code can tell a role or transport failure apart.
            diff::Error::Operator(e) => anyhow::Error::new(e),
            e => anyhow::Error::new(e),
        })?;
    match args.format {
        Format::Text => print!(
            "{}",
            render_text(&plan, args.verbose, many_namespaces(&plan))
        ),
        Format::Json => println!("{}", serde_json::to_string_pretty(&plan)?),
        Format::Yaml => print!("{}", serde_yaml_ng::to_string(&plan)?),
    }
    let exit = if plan.all_role_denied() {
        exit::ROLE
    } else if args.exit_code && plan.has_work() {
        exit::PLAN
    } else {
        exit::OK
    };
    Ok(Outcome { exit })
}

/// Whether the rows span more than one namespace, so names need theirs.
fn many_namespaces(plan: &Plan) -> bool {
    plan.rows
        .iter()
        .map(|r| r.namespace.as_str())
        .collect::<BTreeSet<_>>()
        .len()
        > 1
}

/// The plan as text: one row per resource, its sub-lines, a blank line and the summary.
pub fn render_text(plan: &Plan, verbose: bool, many_namespaces: bool) -> String {
    let label = |r: &Row| {
        if many_namespaces {
            format!("{} {}/{}", r.kind, r.namespace, r.name)
        } else {
            format!("{} {}", r.kind, r.name)
        }
    };
    let width = plan
        .rows
        .iter()
        .map(|r| label(r).chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for r in &plan.rows {
        let message = if r.action == Action::Removed {
            format!("removed: {}", r.message)
        } else {
            r.message.clone()
        };
        let _ = writeln!(out, "{} {:<width$}  {message}", r.symbol(), label(r));
        if !r.not_compared.is_empty() {
            let fields: Vec<&str> = r
                .not_compared
                .iter()
                .map(|p| p.strip_prefix('/').unwrap_or(p))
                .collect();
            let _ = writeln!(out, "  · not compared: {} (Secret)", fields.join(", "));
        }
        if verbose {
            for v in &r.values {
                let _ = writeln!(
                    out,
                    "    {}: {} → {}",
                    v.pointer,
                    serde_json::to_string(&v.observed).unwrap_or_default(),
                    serde_json::to_string(&v.desired).unwrap_or_default()
                );
            }
        }
    }
    if !plan.rows.is_empty() {
        out.push('\n');
    }
    let s = &plan.summary;
    let _ = writeln!(
        out,
        "Plan: {} to create, {} to update, {} drift not corrected, {} missing, {} waiting, \
         {} undecidable, {} paused, {} removed ({} destroy, {} blocked, {} refused), {} in sync, {} failed",
        s.create,
        s.update,
        s.drift,
        s.missing,
        s.waiting,
        s.undecidable,
        s.paused,
        s.removed,
        s.destroy,
        s.blocked,
        s.refused,
        s.in_sync,
        s.errors
    );
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use truenas_operator::diff::{Action, CleanupKind, FieldValue, Removal, Row, Summary};

    use super::*;

    fn row(kind: &str, name: &str, action: Action, message: &str) -> Row {
        Row {
            kind: kind.into(),
            namespace: "ns".into(),
            name: name.into(),
            action,
            message: message.into(),
            fields: Vec::new(),
            not_compared: Vec::new(),
            removal: None,
            values: Vec::new(),
            role_denied: false,
            reached_box: false,
        }
    }

    fn removed(name: &str, cleanup: CleanupKind, kind: &str, message: &str) -> Row {
        let mut r = row(kind, name, Action::Removed, message);
        r.removal = Some(Removal {
            cleanup,
            data_bearing: kind == "Dataset",
            delete_options: None,
            no_delete_method: false,
            unverified: false,
            blocked_by: Vec::new(),
        });
        r
    }

    /// The rows of the spec's sample output.
    fn sample() -> Plan {
        let mut update = row("SmbShare", "media", Action::Update, "update: path, comment");
        update.fields = vec!["/path".into(), "/comment".into()];
        let mut drift = row(
            "Dataset",
            "tank/media",
            Action::Drift,
            "drift at compression; policy forbids update",
        );
        drift.fields = vec!["/compression".into()];
        let mut user = row("User", "steve", Action::InSync, "in sync");
        user.not_compared = vec!["/password".into()];
        let rows = vec![
            row("Dataset", "tank/backups", Action::Create, "create"),
            update,
            drift,
            user,
            row(
                "ReplicationTask",
                "offsite",
                Action::Missing,
                "the box has no object 7",
            ),
            row(
                "SnapshotTask",
                "hourly",
                Action::Waiting,
                "waits on Dataset tank/backups (created above)",
            ),
            row("CronTask", "prune", Action::Paused, "paused; in sync"),
            removed(
                "tank/scratch",
                CleanupKind::Orphan,
                "Dataset",
                "orphan, box keeps tank/scratch",
            ),
            removed(
                "temp",
                CleanupKind::Destroy,
                "SmbShare",
                "destroy temp on the box",
            ),
            removed(
                "tank/old",
                CleanupKind::Destroy,
                "Dataset",
                "destroy tank/old on the box, recursive, data-bearing",
            ),
            removed(
                "tank/photos",
                CleanupKind::Refused,
                "Dataset",
                "refused: deleteOptions required; nothing destroyed, the resource would stick",
            ),
        ];
        Plan {
            rows,
            summary: Summary {
                create: 1,
                update: 1,
                drift: 1,
                missing: 1,
                waiting: 1,
                undecidable: 0,
                paused: 1,
                removed: 4,
                destroy: 2,
                blocked: 0,
                refused: 1,
                in_sync: 12,
                errors: 0,
            },
        }
    }

    #[test]
    fn render_matches_the_spec_sample() {
        let expected = "\
+ Dataset tank/backups     create
~ SmbShare media           update: path, comment
~ Dataset tank/media       drift at compression; policy forbids update
= User steve               in sync
  · not compared: password (Secret)
! ReplicationTask offsite  the box has no object 7
? SnapshotTask hourly      waits on Dataset tank/backups (created above)
. CronTask prune           paused; in sync
- Dataset tank/scratch     removed: orphan, box keeps tank/scratch
- SmbShare temp            removed: destroy temp on the box
- Dataset tank/old         removed: destroy tank/old on the box, recursive, data-bearing
- Dataset tank/photos      removed: refused: deleteOptions required; nothing destroyed, the resource would stick

Plan: 1 to create, 1 to update, 1 drift not corrected, 1 missing, 1 waiting, 0 undecidable, 1 paused, 4 removed (2 destroy, 0 blocked, 1 refused), 12 in sync, 0 failed
";
        assert_eq!(render_text(&sample(), false, false), expected);
    }

    #[test]
    fn render_prefixes_namespaces_only_when_several() {
        let mut other = row("Dataset", "media", Action::InSync, "in sync");
        other.namespace = "other".into();
        let plan = Plan::new(vec![
            row("Dataset", "media", Action::Create, "create"),
            other,
        ]);
        let expected = "\
+ Dataset ns/media     create
= Dataset other/media  in sync

Plan: 1 to create, 0 to update, 0 drift not corrected, 0 missing, 0 waiting, 0 undecidable, 0 paused, 0 removed (0 destroy, 0 blocked, 0 refused), 1 in sync, 0 failed
";
        assert_eq!(render_text(&plan, false, true), expected);

        let single = Plan::new(vec![row("Dataset", "media", Action::Create, "create")]);
        assert!(
            render_text(&single, false, false).starts_with("+ Dataset media  create\n"),
            "{}",
            render_text(&single, false, false)
        );
    }

    #[test]
    fn render_verbose_lists_each_field_under_its_row() {
        let mut update = row("Dataset", "media", Action::Update, "update: /compression");
        update.fields = vec!["/compression".into()];
        update.not_compared = vec!["/a".into(), "/b".into()];
        update.values = vec![FieldValue {
            pointer: "/compression".into(),
            observed: json!("LZ4"),
            desired: json!({"x": 1}),
        }];
        let plan = Plan::new(vec![update]);
        let expected = "\
~ Dataset media  update: /compression
  · not compared: a, b (Secret)
    /compression: \"LZ4\" → {\"x\":1}
";
        assert!(
            render_text(&plan, true, false).starts_with(expected),
            "{}",
            render_text(&plan, true, false)
        );
        assert!(
            !render_text(&plan, false, false).contains("LZ4"),
            "values only with verbose"
        );
    }
}
