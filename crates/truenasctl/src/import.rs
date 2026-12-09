//! `truenasctl import`: an export directory becomes manifests that adopt the box's objects.

use std::{fs, path::PathBuf, str::FromStr};

use anyhow::{Context, Result};
use clap::Args;
use serde_json::Value;
use tracing::{info, warn};
use truenas_operator::{
    crd::ManagementPolicy,
    import::{Options, import},
    yaml,
};

#[derive(Args, Debug)]
pub struct ImportArgs {
    /// The directory `truenasctl export` wrote.
    #[arg(default_value = "export")]
    export: PathBuf,
    /// Directory to write the manifests into: one `<plural>.yaml` per kind with resources, and
    /// `secrets.yaml` when any resource has a `…SecretRef`.
    #[arg(long, short, default_value = "manifests")]
    out: PathBuf,
    /// `metadata.namespace` on every resource; omitted, `kubectl -n` decides.
    #[arg(long, short)]
    namespace: Option<String>,
    /// `spec.providerConfigRef.name`; omitted, the default ProviderConfig.
    #[arg(long)]
    provider_config: Option<String>,
    /// `spec.managementPolicies`, comma-separated: `Observe` (default: adopt and report without
    /// writing), `*`, or any of Observe, Create, Update, Delete.
    #[arg(long, default_value = "Observe", value_delimiter = ',', value_parser = ManagementPolicy::from_str)]
    management_policies: Vec<ManagementPolicy>,
    /// Name of the stub Secret the `…SecretRef`s point into.
    #[arg(long, default_value = "truenas-secrets")]
    secret_name: String,
}

pub fn run(args: ImportArgs) -> Result<()> {
    let options = Options {
        namespace: args.namespace,
        provider_config: args.provider_config,
        management_policies: args.management_policies,
        secret_name: args.secret_name,
    };
    let imported = import(&args.export, &options)?;
    for w in &imported.warnings {
        warn!("{w}");
    }
    fs::create_dir_all(&args.out).with_context(|| format!("create {}", args.out.display()))?;
    let mut files = 0;
    let mut resources = 0;
    for (plural, docs) in &imported.resources {
        if docs.is_empty() {
            continue;
        }
        let path = args.out.join(format!("{plural}.yaml"));
        fs::write(&path, multi_document(docs)?)
            .with_context(|| format!("write {}", path.display()))?;
        files += 1;
        resources += docs.len();
    }
    if let Some(secret) = &imported.secret {
        let path = args.out.join("secrets.yaml");
        let keys = secret["stringData"]
            .as_object()
            .map(serde_json::Map::len)
            .unwrap_or_default();
        let text = format!(
            "# Stub for the {keys} write-only value(s) the resources reference. Fill every key, \
             then seal or encrypt this file before it enters a repository; the export never \
             carried the values.\n{}",
            yaml::to_string(secret)?
        );
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
        files += 1;
    }
    info!(
        resources,
        files,
        warnings = imported.warnings.len(),
        out = %args.out.display(),
        "import complete"
    );
    Ok(())
}

fn multi_document(docs: &[Value]) -> Result<String> {
    let mut out = String::new();
    for doc in docs {
        out.push_str("---\n");
        out.push_str(&yaml::to_string(doc)?);
    }
    Ok(out)
}
