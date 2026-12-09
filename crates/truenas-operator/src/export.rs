//! Exporting a box: every managed object as the box reports it, secrets redacted, one file per
//! object, so an existing box can be adopted through `import`.
//!
//! Not everything on a box is the user's to manage. By default the export leaves out what the
//! system owns (builtin users, groups, ACL templates and privileges, the default certificate,
//! pool roots and the system and apps datasets, disks) and what democratic-csi owns (datasets
//! carrying a `democratic-csi:` user property, and the shares, extents, namespaces and snapshots
//! that sit on them). `Options` lifts either rule.

use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use chrono::Utc;
use serde_json::{Value, json};

use crate::{
    crd::Managed,
    external::{External, ExternalContext},
    kind::Kind,
    kinds::Dataset,
    secrets::redact,
    yaml,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path}: {source}")]
    Yaml {
        path: PathBuf,
        source: serde_yaml_ng::Error,
    },
    #[error(
        "{path}: is not empty and holds no box.yaml; export into an empty directory or a previous export"
    )]
    NotAnExport { path: PathBuf },
    #[error(transparent)]
    Api(#[from] crate::Error),
}

impl From<truenas_api::Error> for Error {
    fn from(e: truenas_api::Error) -> Self {
        Self::Api(e.into())
    }
}

/// What the export includes beyond the user's own objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Builtin users, groups, ACL templates and privileges, the default certificate, pool roots,
    /// the system and apps datasets, disks.
    pub include_system: bool,
    /// Datasets democratic-csi created and what sits on them.
    pub include_csi: bool,
    /// ZFS snapshots: data, not configuration, and often thousands of them.
    pub include_snapshots: bool,
    /// An `App`'s compose (its `config`), which may carry secrets in environment variables;
    /// without it an app exports as its summary and cannot be imported.
    pub include_app_compose: bool,
}

/// Why an entry was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Skip {
    /// The system's own object; the reason names it.
    System(&'static str),
    /// Created by democratic-csi, or sitting on a dataset that was.
    Csi,
    /// A snapshot, left out unless asked for.
    Snapshots,
}

const CSI_PROPERTY_PREFIX: &str = "democratic-csi:";

/// The datasets democratic-csi owns: those carrying a `democratic-csi:` ZFS user property.
pub fn csi_datasets(datasets: &[Value]) -> BTreeSet<String> {
    datasets
        .iter()
        .filter(|d| {
            d["user_properties"]
                .as_object()
                .is_some_and(|props| props.keys().any(|k| k.starts_with(CSI_PROPERTY_PREFIX)))
        })
        .filter_map(|d| d["name"].as_str().map(str::to_string))
        .collect()
}

/// Whether the export leaves `entry` out, and why.
pub fn skip<K: Kind>(entry: &Value, csi: &BTreeSet<String>, options: &Options) -> Option<Skip> {
    let system = |reason: &'static str| (!options.include_system).then_some(Skip::System(reason));
    let csi_hit = |hit: bool| (hit && !options.include_csi).then_some(Skip::Csi);
    let str_at = |field: &str| entry[field].as_str();
    match K::SERVICE {
        "user" | "group" | "filesystem.acltemplate" if entry["builtin"] == true => {
            system("builtin")
        }
        "privilege" if entry["builtin_name"].is_string() => system("builtin"),
        "certificate" if entry["name"] == "truenas_default" => system("the default certificate"),
        "disk" => system("hardware"),
        "pool.dataset" => {
            let name = str_at("name")?;
            let mut parts = name.splitn(3, '/');
            let (_pool, child) = (parts.next(), parts.next());
            match child {
                None => system("a pool root"),
                Some(".system") => system("the system dataset"),
                Some("ix-apps") => system("the apps dataset"),
                Some(_) => csi_hit(
                    csi.contains(name) || csi.iter().any(|c| name.starts_with(&format!("{c}/"))),
                ),
            }
        }
        "pool.snapshot" => {
            if !options.include_snapshots {
                return Some(Skip::Snapshots);
            }
            let dataset =
                str_at("dataset").or_else(|| str_at("name").and_then(|n| n.split('@').next()))?;
            csi_hit(under_dataset(dataset, csi))
        }
        "sharing.smb" | "sharing.nfs" => csi_hit(str_at("path").is_some_and(|p| under_mnt(p, csi))),
        "iscsi.extent" => csi_hit(
            str_at("disk").is_some_and(|d| under_zvol(d, csi))
                || str_at("path").is_some_and(|p| under_mnt(p, csi)),
        ),
        "nvmet.namespace" => {
            csi_hit(str_at("device_path").is_some_and(|d| under_zvol(d, csi) || under_mnt(d, csi)))
        }
        _ => None,
    }
}

fn under_dataset(dataset: &str, csi: &BTreeSet<String>) -> bool {
    csi.contains(dataset) || csi.iter().any(|c| dataset.starts_with(&format!("{c}/")))
}

fn under_mnt(path: &str, csi: &BTreeSet<String>) -> bool {
    path.strip_prefix("/mnt/")
        .is_some_and(|rest| under_dataset(rest, csi))
}

fn under_zvol(disk: &str, csi: &BTreeSet<String>) -> bool {
    disk.strip_prefix("zvol/")
        .is_some_and(|rest| under_dataset(rest, csi))
}

/// The entry with the kind's secret fields redacted.
pub fn redacted<K: Kind>(mut entry: Value) -> Value {
    redact(&mut entry, K::SECRET_ENTRY);
    redact(&mut entry, K::SECRET_BODY);
    entry
}

/// What is written for an entry: what `status.atProvider` would show (an `App` without its
/// compose, unless asked for), a referenced object the entry nests reduced to its id, and the
/// kind's secret fields redacted.
pub fn exported<K: External>(entry: Value, options: &Options) -> Value {
    let mut kept = if options.include_app_compose {
        entry
    } else {
        K::at_provider(entry)
    };
    flatten_nested::<K>(&mut kept);
    redacted::<K>(kept)
}

/// A field the entry reports as the referenced object (`group: {id, ...}`, `ui_certificate:
/// {id, privatekey, ...}`) becomes that object's id: the body's shape, and the nested object's
/// own secrets never reach the file.
fn flatten_nested<K: Kind>(entry: &mut Value) {
    let pointers = K::COMPARE
        .iter()
        .filter(|(_, mode)| *mode == crate::kind::Mode::IdOf)
        .map(|(p, _)| *p)
        .chain(K::REFS.iter().filter(|r| !r.list).map(|r| r.pointer));
    for pointer in pointers {
        if let Some(v @ Value::Object(_)) = entry.pointer_mut(pointer)
            && let Some(id) = v.get("id").cloned()
        {
            *v = id;
        }
    }
}

/// A short, stable tag of a string: FNV-1a, so a collision suffix does not move between runs.
fn tag(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:06x}", h & 0xff_ffff)
}

/// `stem` made distinct from every stem already used, within 63 characters: a tag of the
/// external name first, then a counter.
fn distinct_stem(stem: &str, external: Option<&str>, used: &BTreeSet<String>) -> String {
    if !used.contains(stem) {
        return stem.to_string();
    }
    let with = |suffix: &str| {
        let room = 63 - suffix.len() - 1;
        let base = stem[..stem.len().min(room)].trim_end_matches('-');
        format!("{base}-{suffix}")
    };
    if let Some(ext) = external {
        let candidate = with(&tag(ext));
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    (2..)
        .map(|n| with(&n.to_string()))
        .find(|c| !used.contains(c))
        .expect("the counter is unbounded")
}

/// An RFC 1123 label from any string: lower-case `[a-z0-9-]`, runs of anything else collapsed to
/// one dash, no leading or trailing dash, at most 63 characters, `unnamed` when nothing is left.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut dash = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.truncate(63);
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "unnamed".into()
    } else {
        trimmed.to_string()
    }
}

/// The file an entry is written to (without `.yaml`): the slug of the first identifying field,
/// else of the external name; a singleton is named after its kind's plural.
pub fn file_stem<K: External + Managed>(entry: &Value) -> String {
    let identifying = K::MATCH_BY
        .first()
        .and_then(|f| entry.get(*f))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
    match identifying.or_else(|| K::external_name_of(entry)) {
        Some(s) => slug(&s),
        None => K::plural(&()).to_string(),
    }
}

/// What an export did.
#[derive(Debug, Default)]
pub struct Report {
    pub written: usize,
    pub removed: usize,
    /// Entries left out, by kind plural and reason.
    pub skipped: Vec<(String, Skip, usize)>,
    /// Kinds the API key's roles could not read.
    pub denied: Vec<&'static str>,
}

/// Export the box into `out`: `box.yaml` plus `<plural>/<stem>.yaml` for every object, files of
/// objects that no longer exist removed, other files left alone.
pub async fn run(cx: &ExternalContext, out: &Path, options: &Options) -> Result<Report, Error> {
    let version = cx.client.call_raw("system.version", vec![]).await?;
    let hostname = match cx.client.call_raw("system.info", vec![]).await {
        Ok(info) => info["hostname"].clone(),
        Err(truenas_api::Error::RoleDenied { .. }) => Value::Null,
        Err(e) => return Err(e.into()),
    };
    // Pruning removes `*.yaml` files this run did not write from the kind directories, so a
    // directory that is not a previous export is refused rather than cleaned.
    let previous_export = out.join("box.yaml").is_file();
    if !previous_export && fs::read_dir(out).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(Error::NotAnExport {
            path: out.to_path_buf(),
        });
    }
    let mut writer = Writer::new(out);
    writer.write(
        Path::new("box.yaml"),
        &json!({
            "version": version,
            "hostname": hostname,
            "apiVersion": truenas_api::API_VERSION,
            "exportedAt": Utc::now().to_rfc3339(),
            "system": if options.include_system { "included" } else { "omitted" },
            "csi": if options.include_csi { "included" } else { "omitted" },
            "snapshots": if options.include_snapshots { "included" } else { "omitted" },
        }),
    )?;
    let mut report = Report::default();
    // Datasets first: the CSI rule for shares, extents and snapshots needs them. A key that
    // cannot read them is reported like any other and the CSI set is empty.
    let mut datasets = match Dataset::list(cx).await {
        Ok(d) => Some(d),
        Err(crate::Error::Role { .. }) => {
            report.denied.push(Dataset::SERVICE);
            Some(vec![])
        }
        Err(e) => return Err(e.into()),
    };
    // The flat list still nests each root's `children`; the entries are exported on their own.
    if let Some(d) = datasets.as_mut() {
        for entry in d.iter_mut() {
            if let Some(o) = entry.as_object_mut() {
                o.remove("children");
            }
        }
    }
    let csi = csi_datasets(datasets.as_deref().unwrap_or_default());
    macro_rules! one {
        ($k:ident) => {
            let pre = (TypeId::of::<$k>() == TypeId::of::<Dataset>())
                .then(|| datasets.take())
                .flatten();
            export_kind::<$k>(cx, &mut writer, &csi, options, &mut report, pre).await?;
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(one);
    }
    report.written = writer.written.len();
    report.removed = if previous_export { writer.prune()? } else { 0 };
    Ok(report)
}

async fn export_kind<K: External + Managed>(
    cx: &ExternalContext,
    writer: &mut Writer,
    csi: &BTreeSet<String>,
    options: &Options,
    report: &mut Report,
    pre: Option<Vec<Value>>,
) -> Result<(), Error> {
    let plural = K::plural(&()).to_string();
    let entries = match pre {
        Some(e) => e,
        None => match K::list(cx).await {
            Ok(e) => e,
            Err(crate::Error::Role { .. }) => {
                report.denied.push(K::SERVICE);
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        },
    };
    writer.dir(Path::new(&plural))?;
    let mut skipped: BTreeMap<Skip, usize> = BTreeMap::new();
    let mut used: BTreeSet<String> = BTreeSet::new();
    for entry in entries {
        if let Some(why) = skip::<K>(&entry, csi, options) {
            *skipped.entry(why).or_default() += 1;
            continue;
        }
        // Two objects with one identifying slug (`tank/a_b` and `tank/a-b`): the second gets a
        // suffix that stays the same from run to run and never a name a third one has.
        let external = K::external_name_of(&entry);
        let stem = distinct_stem(&file_stem::<K>(&entry), external.as_deref(), &used);
        used.insert(stem.clone());
        let path = Path::new(&plural).join(format!("{stem}.yaml"));
        writer.write(&path, &sorted(exported::<K>(entry, options)))?;
    }
    for (why, n) in skipped {
        report.skipped.push((plural.clone(), why, n));
    }
    Ok(())
}

/// JSON with object keys sorted at every level, so a re-export diffs cleanly.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(m) => {
            let tree: BTreeMap<String, Value> =
                m.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            Value::Object(tree.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

struct Writer {
    root: PathBuf,
    written: BTreeSet<PathBuf>,
    dirs: BTreeSet<PathBuf>,
}

impl Writer {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            written: BTreeSet::new(),
            dirs: BTreeSet::new(),
        }
    }

    fn dir(&mut self, rel: &Path) -> Result<(), Error> {
        let path = self.root.join(rel);
        fs::create_dir_all(&path).map_err(|e| io_error(&path, e))?;
        self.dirs.insert(rel.to_path_buf());
        Ok(())
    }

    fn write(&mut self, rel: &Path, value: &Value) -> Result<(), Error> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        }
        let text = yaml::to_string(value).map_err(|source| Error::Yaml {
            path: path.clone(),
            source,
        })?;
        fs::write(&path, text).map_err(|e| io_error(&path, e))?;
        self.written.insert(rel.to_path_buf());
        Ok(())
    }

    /// Remove `*.yaml` files under the kind directories that this run did not write.
    fn prune(&self) -> Result<usize, Error> {
        let mut removed = 0;
        for dir in &self.dirs {
            let path = self.root.join(dir);
            for entry in fs::read_dir(&path).map_err(|e| io_error(&path, e))? {
                let entry = entry.map_err(|e| io_error(&path, e))?;
                let rel = dir.join(entry.file_name());
                let is_yaml = rel.extension().is_some_and(|x| x == "yaml");
                if is_yaml && !self.written.contains(&rel) && entry.path().is_file() {
                    fs::remove_file(entry.path()).map_err(|e| io_error(&entry.path(), e))?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

fn io_error(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::kinds::{
        AclTemplate, Certificate, Dataset, Disk, IscsiExtent, NfsShare, Privilege, SmbShare,
        Snapshot, User,
    };

    fn none() -> Options {
        Options::default()
    }

    #[test]
    fn builtin_and_system_objects_are_skipped_by_default() {
        let csi = BTreeSet::new();
        let system = |skip: Option<Skip>| matches!(skip, Some(Skip::System(_)));
        assert!(system(skip::<User>(
            &json!({"username": "root", "builtin": true}),
            &csi,
            &none()
        )));
        assert!(
            skip::<User>(
                &json!({"username": "alice", "builtin": false}),
                &csi,
                &none()
            )
            .is_none()
        );
        assert!(system(skip::<AclTemplate>(
            &json!({"name": "POSIX_OPEN", "builtin": true}),
            &csi,
            &none()
        )));
        assert!(system(skip::<Privilege>(
            &json!({"name": "Local Administrator", "builtin_name": "LOCAL_ADMINISTRATOR"}),
            &csi,
            &none()
        )));
        assert!(
            skip::<Privilege>(&json!({"name": "ops", "builtin_name": null}), &csi, &none())
                .is_none()
        );
        assert!(system(skip::<Certificate>(
            &json!({"name": "truenas_default"}),
            &csi,
            &none()
        )));
        for root in [
            "tank",
            "tank/.system",
            "tank/.system/samba4",
            "tank/ix-apps",
            "tank/ix-apps/docker",
        ] {
            assert!(
                system(skip::<Dataset>(
                    &json!({"name": root, "user_properties": {}}),
                    &csi,
                    &none()
                )),
                "{root}"
            );
        }
        assert!(
            skip::<Dataset>(
                &json!({"name": "tank/media", "user_properties": {}}),
                &csi,
                &none()
            )
            .is_none()
        );
        assert!(system(skip::<Disk>(
            &json!({"identifier": "{serial}X"}),
            &csi,
            &none()
        )));
        let lifted = Options {
            include_system: true,
            ..none()
        };
        assert!(
            skip::<User>(&json!({"username": "root", "builtin": true}), &csi, &lifted).is_none()
        );
        assert!(
            skip::<Dataset>(
                &json!({"name": "tank", "user_properties": {}}),
                &csi,
                &lifted
            )
            .is_none()
        );
    }

    #[test]
    fn csi_datasets_and_what_sits_on_them_are_skipped() {
        let datasets = vec![
            json!({"name": "tank/csi", "user_properties": {}}),
            json!({"name": "tank/csi/v1", "user_properties": {"democratic-csi:csi_share_id": {"value": "pvc-1", "source": "LOCAL"}}}),
            json!({"name": "tank/csi/v2", "user_properties": {"democratic-csi:csi_volume_name": {"value": "pvc-2", "source": "LOCAL"}}}),
            json!({"name": "tank/media", "user_properties": {"org.freenas:description": {"value": "x", "source": "LOCAL"}}}),
        ];
        let csi = csi_datasets(&datasets);
        assert_eq!(
            csi,
            ["tank/csi/v1", "tank/csi/v2"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        assert_eq!(
            skip::<Dataset>(&datasets[1], &csi, &none()),
            Some(Skip::Csi)
        );
        assert_eq!(skip::<Dataset>(&datasets[0], &csi, &none()), None);
        assert_eq!(
            skip::<SmbShare>(&json!({"path": "/mnt/tank/csi/v1"}), &csi, &none()),
            Some(Skip::Csi)
        );
        assert_eq!(
            skip::<NfsShare>(&json!({"path": "/mnt/tank/csi/v1/sub"}), &csi, &none()),
            Some(Skip::Csi)
        );
        assert_eq!(
            skip::<SmbShare>(&json!({"path": "/mnt/tank/csi/v10"}), &csi, &none()),
            None
        );
        assert_eq!(
            skip::<IscsiExtent>(
                &json!({"type": "DISK", "disk": "zvol/tank/csi/v2", "path": null}),
                &csi,
                &none()
            ),
            Some(Skip::Csi)
        );
        assert_eq!(
            skip::<IscsiExtent>(
                &json!({"type": "FILE", "disk": null, "path": "/mnt/tank/csi/v1/x.img"}),
                &csi,
                &none()
            ),
            Some(Skip::Csi)
        );
        let snap = json!({"name": "tank/csi/v1@auto", "dataset": "tank/csi/v1"});
        assert_eq!(
            skip::<Snapshot>(&snap, &csi, &none()),
            Some(Skip::Snapshots)
        );
        let with_snapshots = Options {
            include_snapshots: true,
            ..none()
        };
        assert_eq!(
            skip::<Snapshot>(&snap, &csi, &with_snapshots),
            Some(Skip::Csi)
        );
        let own = json!({"name": "tank/media@auto", "dataset": "tank/media"});
        assert_eq!(skip::<Snapshot>(&own, &csi, &with_snapshots), None);
        let lifted = Options {
            include_csi: true,
            ..none()
        };
        assert_eq!(skip::<Dataset>(&datasets[1], &csi, &lifted), None);
        assert_eq!(
            skip::<SmbShare>(&json!({"path": "/mnt/tank/csi/v1"}), &csi, &lifted),
            None
        );
    }

    #[test]
    fn slugs_are_rfc_1123_labels() {
        assert_eq!(slug("tank/media"), "tank-media");
        assert_eq!(slug("Guest WiFi (2.4 GHz)"), "guest-wifi-2-4-ghz");
        assert_eq!(slug("  IoT  "), "iot");
        assert_eq!(slug("***"), "unnamed");
        assert_eq!(slug("TNOP.EXAMPLE.TEST"), "tnop-example-test");
        assert_eq!(slug(&"a".repeat(80)).len(), 63);
        assert!(!slug(&format!("{}-b", "a".repeat(63))).ends_with('-'));
    }

    #[test]
    fn file_stems_use_the_identifying_field_then_the_external_name() {
        assert_eq!(
            file_stem::<Dataset>(&json!({"id": "tank/media", "name": "tank/media"})),
            "tank-media"
        );
        assert_eq!(
            file_stem::<User>(&json!({"id": 3, "username": "alice"})),
            "alice"
        );
        assert_eq!(
            file_stem::<Snapshot>(&json!({"id": "tank/media@now", "name": "tank/media@now"})),
            "tank-media-now"
        );
    }

    #[test]
    fn colliding_stems_stay_distinct_stable_and_within_63_characters() {
        let mut used = BTreeSet::new();
        let first = distinct_stem("tank-a-b", Some("tank/a_b"), &used);
        assert_eq!(first, "tank-a-b");
        used.insert(first);
        let second = distinct_stem("tank-a-b", Some("tank/a-b"), &used);
        assert_ne!(second, "tank-a-b");
        assert_eq!(
            second,
            distinct_stem("tank-a-b", Some("tank/a-b"), &used),
            "stable"
        );
        used.insert(second.clone());
        // A third collider that would land on the second's name is pushed on.
        let third = distinct_stem(&second, Some("tank/a-b"), &used);
        assert_ne!(third, second);
        // A long stem keeps room for the suffix.
        let long = "x".repeat(63);
        used.insert(long.clone());
        let suffixed = distinct_stem(&long, Some(&"y".repeat(100)), &used);
        assert!(suffixed.len() <= 63, "{suffixed}");
        assert!(suffixed.ends_with(&format!("-{}", tag(&"y".repeat(100)))));
    }

    #[test]
    fn an_app_exports_without_its_compose_unless_asked() {
        use crate::kinds::App;
        let entry = json!({
            "name": "whoami", "id": "whoami", "state": "RUNNING", "custom_app": true,
            "config": {"services": {"w": {"environment": {"TOKEN": "not-a-real-token"}}}}
        });
        let summary = exported::<App>(entry.clone(), &none());
        assert!(summary.get("config").is_none(), "{summary}");
        assert_eq!(summary["name"], "whoami");
        let full = exported::<App>(
            entry,
            &Options {
                include_app_compose: true,
                ..none()
            },
        );
        assert_eq!(
            full["config"]["services"]["w"]["environment"]["TOKEN"],
            "not-a-real-token"
        );
    }

    #[test]
    fn a_nested_referenced_object_is_exported_as_its_id() {
        use crate::kinds::SystemGeneralSettings;
        let user = exported::<User>(
            json!({"id": 3, "username": "alice", "group": {"id": 5, "bsdgrp_group": "alice"}}),
            &none(),
        );
        assert_eq!(user["group"], 5);
        let general = exported::<SystemGeneralSettings>(
            json!({"ui_certificate": {"id": 1, "name": "x", "privatekey": "-----BEGIN PRIVATE KEY-----"}}),
            &none(),
        );
        assert_eq!(general["ui_certificate"], 1, "{general}");
    }

    #[test]
    fn exported_entries_are_redacted() {
        let entry = json!({"id": 3, "username": "alice", "unixhash": "$6$abc", "smbhash": "x", "email": null});
        let out = redacted::<User>(entry);
        assert_eq!(out["unixhash"], truenas_api::secret::REDACTED);
        assert_eq!(out["smbhash"], truenas_api::secret::REDACTED);
        assert_eq!(out["username"], "alice");
    }
}
