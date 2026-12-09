//! Importing an export: every exported object becomes a custom resource that adopts it by
//! external name, with `managementPolicies: [Observe]` unless asked otherwise, `…Ref` siblings
//! for fields whose value names another exported object, and `…SecretRef`s into one stub
//! Secret for the write-only fields the object has. Bodies are checked against the create
//! method's schema before anything is written, so a mistake is found here, not at `kubectl apply`.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use kube::Resource;
use serde_json::{Map, Value, json};
use truenas_api::spec::Spec;

use crate::{
    annotations,
    crd::Managed,
    external::External,
    kind::{Identity, Kind, Mode},
    kinds::RefKind,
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
    #[error("{path}: not an export directory (no box.yaml)")]
    NoBox { path: PathBuf },
    #[error("{path}: {kind} body fails the API document: {}", errors.join("; "))]
    Invalid {
        path: PathBuf,
        kind: &'static str,
        errors: Vec<String>,
    },
    #[error("the vendored API document does not parse: {0}")]
    Spec(String),
}

/// How the resources are written.
#[derive(Clone, Debug)]
pub struct Options {
    /// `metadata.namespace` on every resource and the Secret; none leaves it to `kubectl -n`.
    pub namespace: Option<String>,
    /// `spec.providerConfigRef.name`; none leaves the default.
    pub provider_config: Option<String>,
    /// `spec.managementPolicies`; `["Observe"]` adopts without ever writing.
    pub management_policies: Vec<String>,
    /// The stub Secret every `…SecretRef` points into.
    pub secret_name: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            namespace: None,
            provider_config: None,
            management_policies: vec!["Observe".to_string()],
            secret_name: "truenas-secrets".to_string(),
        }
    }
}

/// The manifests an export becomes.
#[derive(Debug, Default)]
pub struct Import {
    /// Resources by kind plural, in file order.
    pub resources: BTreeMap<String, Vec<Value>>,
    /// The stub Secret, when any resource has a `…SecretRef`.
    pub secret: Option<Value>,
    /// References that could not be resolved and policies that were overridden.
    pub warnings: Vec<String>,
}

/// One exported file, read once.
struct Loaded {
    path: PathBuf,
    stem: String,
    entry: Value,
}

struct Index {
    /// `(service, external name)` → resource name, for every loaded object.
    names: BTreeMap<(&'static str, String), String>,
}

/// Read `export_dir` and build the manifests.
///
/// # Errors
/// A file that cannot be read or parsed, a missing `box.yaml`, or a body the API document rejects.
pub fn import(export_dir: &Path, options: &Options) -> Result<Import, Error> {
    if !export_dir.join("box.yaml").is_file() {
        return Err(Error::NoBox {
            path: export_dir.to_path_buf(),
        });
    }
    let spec = Spec::vendored().map_err(|e| Error::Spec(e.to_string()))?;
    let mut loaded: Vec<(&'static str, Vec<Loaded>)> = Vec::new();
    let mut index = Index {
        names: BTreeMap::new(),
    };
    macro_rules! load_kind {
        ($k:ident) => {
            let files = load::<$k>(export_dir)?;
            for f in &files {
                if let Some(ext) = <$k as External>::external_name_of(&f.entry) {
                    index
                        .names
                        .insert((<$k as Kind>::SERVICE, ext), f.stem.clone());
                }
            }
            loaded.push((<$k as Kind>::SERVICE, files));
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(load_kind);
    }
    let mut out = Import::default();
    let mut secret_keys: BTreeMap<String, Value> = BTreeMap::new();
    let mut loaded = loaded.into_iter();
    macro_rules! convert_kind {
        ($k:ident) => {
            let (service, files) = loaded.next().expect("one entry per kind, in macro order");
            debug_assert_eq!(service, <$k as Kind>::SERVICE);
            let plural = <$k as Resource>::plural(&()).to_string();
            for f in files {
                let resource = convert::<$k>(
                    &f,
                    &index,
                    options,
                    spec,
                    &mut secret_keys,
                    &mut out.warnings,
                )?;
                out.resources
                    .entry(plural.clone())
                    .or_default()
                    .push(resource);
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(convert_kind);
    }
    if !secret_keys.is_empty() {
        let mut metadata = json!({ "name": options.secret_name });
        if let Some(ns) = &options.namespace {
            metadata["namespace"] = json!(ns);
        }
        out.secret = Some(json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": metadata,
            "type": "Opaque",
            "stringData": Value::Object(secret_keys.into_iter().collect()),
        }));
    }
    Ok(out)
}

fn load<K: Kind + Resource<DynamicType = ()>>(export_dir: &Path) -> Result<Vec<Loaded>, Error> {
    let dir = export_dir.join(K::plural(&()).as_ref());
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(source) => return Err(Error::Io { path: dir, source }),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml") && p.is_file())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
            let entry: Value = serde_yaml_ng::from_str(&text).map_err(|source| Error::Yaml {
                path: path.clone(),
                source,
            })?;
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unnamed")
                .to_string();
            Ok(Loaded { path, stem, entry })
        })
        .collect()
}

/// Hand-written kinds whose `forProvider` is not the API's create body.
const UNVALIDATED: &[&str] = &["service", "app"];

fn convert<K: External + Managed>(
    file: &Loaded,
    index: &Index,
    options: &Options,
    spec: &Spec,
    secret_keys: &mut BTreeMap<String, Value>,
    warnings: &mut Vec<String>,
) -> Result<Value, Error> {
    let kind_name = K::kind(&()).to_string();
    let plural = K::plural(&()).to_string();
    let mut body = body_fields::<K>(&file.entry);
    flatten_zfs_properties::<K>(&mut body);
    entry_to_body_shape::<K>(&mut body);
    validate::<K>(&file.path, &body, spec)?;
    secretify::<K>(
        &mut body,
        &plural,
        &file.stem,
        &options.secret_name,
        secret_keys,
    );
    referencify::<K>(&mut body, index, &file.path, warnings);

    let mut metadata = json!({ "name": file.stem });
    if let Some(ns) = &options.namespace {
        metadata["namespace"] = json!(ns);
    }
    if !matches!(K::IDENTITY, Identity::Singleton)
        && let Some(ext) = K::external_name_of(&file.entry)
    {
        metadata["annotations"] = json!({ annotations::EXTERNAL_NAME: ext });
    }
    let mut policies = options.management_policies.clone();
    if K::OBSERVE_ONLY && policies != ["Observe"] {
        warnings.push(format!(
            "{}: {kind_name} is observe-only; managementPolicies set to [Observe]",
            file.path.display()
        ));
        policies = vec!["Observe".to_string()];
    }
    let mut spec_value = json!({
        "managementPolicies": policies,
        "forProvider": body,
    });
    if let Some(pc) = &options.provider_config {
        spec_value["providerConfigRef"] = json!({ "name": pc });
    }
    Ok(json!({
        "apiVersion": format!("{}/{}", K::group(&()), K::version(&())),
        "kind": kind_name,
        "metadata": metadata,
        "spec": spec_value,
    }))
}

/// The entry reduced to the `forProvider` properties, nulls dropped.
fn body_fields<K: Managed>(entry: &Value) -> Value {
    let crd = serde_json::to_value(K::crd()).unwrap_or_default();
    let props = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["forProvider"];
    let keep: Option<Vec<&str>> = props["properties"]
        .as_object()
        .map(|p| p.keys().map(String::as_str).collect());
    let Some(obj) = entry.as_object() else {
        return Value::Object(Map::new());
    };
    let out: Map<String, Value> = obj
        .iter()
        .filter(|(k, v)| {
            !v.is_null() && keep.as_ref().is_none_or(|keep| keep.contains(&k.as_str()))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Value::Object(out)
}

/// A ZFS property the entry reports as `{parsed, value, source, ...}` becomes its value; one
/// the dataset inherits or leaves at the default is not the user's and is dropped.
fn flatten_zfs_properties<K: Kind>(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    for (pointer, mode) in K::COMPARE {
        if *mode != Mode::ZfsProperty {
            continue;
        }
        let field = pointer.trim_start_matches('/');
        let Some(prop) = obj.get(field).and_then(Value::as_object) else {
            continue;
        };
        let source = prop.get("source").and_then(Value::as_str).unwrap_or("");
        if matches!(source, "INHERITED" | "DEFAULT" | "NONE") {
            obj.remove(field);
            continue;
        }
        let parsed = prop.get("parsed").cloned().unwrap_or(Value::Null);
        let flat = if parsed.is_number() || parsed.is_boolean() {
            parsed
        } else {
            prop.get("value").cloned().unwrap_or(Value::Null)
        };
        if flat.is_null() {
            obj.remove(field);
        } else {
            obj.insert(field.to_string(), flat);
        }
    }
}

/// Fields the entry reports in a shape other than the create body's.
fn entry_to_body_shape<K: Kind>(body: &mut Value) {
    // A field the entry nests as the referenced object (`group: {id, ...}`) is its id in the body.
    for (pointer, mode) in K::COMPARE {
        if *mode != Mode::IdOf {
            continue;
        }
        if let Some(v) = body.pointer_mut(pointer) {
            *v = id_of(v);
        }
    }
    if K::SERVICE != "pool.dataset" {
        return;
    }
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    // The entry reports `user_properties` as `{key: {value, source}}`; the body takes a list of
    // `{key, value}`. The system's own (`org.freenas:description` is `comments`) are dropped.
    if let Some(Value::Object(props)) = obj.remove("user_properties") {
        let list: Vec<Value> = props
            .iter()
            .filter(|(k, v)| {
                !k.starts_with("org.freenas:")
                    && !k.starts_with("org.truenas:")
                    && v["source"] == "LOCAL"
            })
            .map(|(k, v)| json!({ "key": k, "value": v["value"] }))
            .collect();
        if !list.is_empty() {
            obj.insert("user_properties".to_string(), Value::Array(list));
        }
    }
}

fn id_of(value: &Value) -> Value {
    match value {
        Value::Object(o) => o.get("id").cloned().unwrap_or(Value::Null),
        Value::Array(items) => Value::Array(items.iter().map(id_of).collect()),
        other => other.clone(),
    }
}

fn validate<K: Kind>(path: &Path, body: &Value, spec: &Spec) -> Result<(), Error> {
    if UNVALIDATED.contains(&K::SERVICE) {
        return Ok(());
    }
    let Some(method) = K::METHODS.create.as_ref().or(K::METHODS.update.as_ref()) else {
        return Ok(());
    };
    let Some(m) = spec.method(method.name) else {
        return Ok(());
    };
    // The body is the last positional parameter: the whole call for a create, `[id, data]` for
    // an update whose id is not the body's to carry.
    let names = m.param_names();
    let Some(last) = names.last() else {
        return Ok(());
    };
    m.validate_param(last, body).map_err(|errs| Error::Invalid {
        path: path.to_path_buf(),
        kind: K::SERVICE,
        errors: errs
            .into_iter()
            .map(|e| {
                if e.path.is_empty() {
                    e.message
                } else {
                    format!("{}: {}", e.path, e.message)
                }
            })
            .collect(),
    })
}

/// Every write-only field the entry has becomes a `…SecretRef` beside it, into one stub Secret.
fn secretify<K: Kind>(
    body: &mut Value,
    plural: &str,
    stem: &str,
    secret_name: &str,
    keys: &mut BTreeMap<String, Value>,
) {
    for pointer in K::SECRET_BODY {
        let (parent, field) = pointer.rsplit_once('/').unwrap_or(("", pointer));
        let Some(obj) = body.pointer_mut(parent).and_then(Value::as_object_mut) else {
            continue;
        };
        if obj.get(field).is_none_or(Value::is_null) {
            continue;
        }
        obj.remove(field);
        let key = format!(
            "{plural}-{stem}-{}",
            pointer.trim_start_matches('/').replace('/', "-")
        );
        obj.insert(
            format!("{}SecretRef", lower_camel(field)),
            json!({ "name": secret_name, "key": key }),
        );
        keys.insert(key, Value::String(String::new()));
    }
}

fn lower_camel(snake: &str) -> String {
    let mut out = String::with_capacity(snake.len());
    let mut upper = false;
    for c in snake.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// A field whose value is another exported object's id becomes its `…Ref` sibling.
fn referencify<K: Kind>(body: &mut Value, index: &Index, path: &Path, warnings: &mut Vec<String>) {
    for r in K::REFS {
        let (parent, field) = r.pointer.rsplit_once('/').unwrap_or(("", r.pointer));
        let Some(obj) = body.pointer_mut(parent).and_then(Value::as_object_mut) else {
            continue;
        };
        let Some(value) = obj.get(field).cloned() else {
            continue;
        };
        let resolved: Option<Value> = if r.list {
            value.as_array().and_then(|items| {
                items
                    .iter()
                    .map(|v| referent(index, r.kind, r.format, v).map(|n| json!({ "name": n })))
                    .collect::<Option<Vec<Value>>>()
                    .map(Value::Array)
            })
        } else {
            referent(index, r.kind, r.format, &value).map(|n| json!({ "name": n }))
        };
        match resolved {
            Some(sibling) => {
                obj.remove(field);
                obj.insert(r.sibling.to_string(), sibling);
            }
            None if value.is_null() || value.as_array().is_some_and(Vec::is_empty) => {}
            None => warnings.push(format!(
                "{}: {} {value} names no exported {}; kept as is",
                path.display(),
                r.pointer,
                r.kind
            )),
        }
    }
}

/// The resource name of the exported object `value` refers to, if it was exported.
fn referent(index: &Index, kind: RefKind, format: Option<&str>, value: &Value) -> Option<String> {
    // The field holds the external name, rendered through `format` or as the identity's type;
    // an object (the entry nests the referenced credential) is matched by its id.
    let candidate = match value {
        Value::Object(o) => o.get("id")?.clone(),
        other => other.clone(),
    };
    index
        .names
        .iter()
        .filter(|((service, _), _)| *service == kind.service())
        .find(|((_, ext), _)| {
            let rendered = match format {
                Some(f) => Value::String(f.replace("{}", ext)),
                None => match kind.identity() {
                    Identity::Integer { .. } => {
                        ext.parse::<i64>().map(Value::from).unwrap_or(Value::Null)
                    }
                    _ => Value::String(ext.clone()),
                },
            };
            rendered == candidate
        })
        .map(|(_, name)| name.clone())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn write(dir: &Path, rel: &str, value: Value) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, crate::yaml::to_string(&value).unwrap()).unwrap();
    }

    fn export() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "box.yaml",
            json!({ "version": "TrueNAS-25.10.5" }),
        );
        dir
    }

    fn one<'a>(import: &'a Import, plural: &str, name: &str) -> &'a Value {
        import.resources[plural]
            .iter()
            .find(|r| r["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("no {plural}/{name} in {:?}", import.resources.keys()))
    }

    fn dataset(name: &str) -> Value {
        json!({
            "id": name, "name": name, "type": "FILESYSTEM", "pool": "tank", "mountpoint": format!("/mnt/{name}"),
            "compression": {"parsed": "zstd", "rawvalue": "zstd", "value": "ZSTD", "source": "LOCAL"},
            "atime": {"parsed": true, "rawvalue": "on", "value": "ON", "source": "INHERITED"},
            "quota": {"parsed": 0, "rawvalue": "0", "value": "0", "source": "LOCAL"},
            "comments": {"parsed": "Movies", "rawvalue": "Movies", "value": "Movies", "source": "LOCAL"},
            "user_properties": {},
            "encryption_options": null
        })
    }

    #[test]
    fn a_dataset_becomes_a_resource_that_adopts_by_external_name() {
        let dir = export();
        write(
            dir.path(),
            "datasets/tank-media.yaml",
            dataset("tank/media"),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let r = one(&import, "datasets", "tank-media");
        assert_eq!(r["apiVersion"], "storage.truenas.vcc.sh/v1alpha1");
        assert_eq!(r["kind"], "Dataset");
        assert_eq!(
            r["metadata"]["annotations"][annotations::EXTERNAL_NAME],
            "tank/media"
        );
        assert_eq!(r["spec"]["managementPolicies"], json!(["Observe"]));
        let fp = &r["spec"]["forProvider"];
        assert_eq!(fp["name"], "tank/media");
        assert_eq!(fp["compression"], "ZSTD", "{fp}");
        assert_eq!(fp["quota"], 0);
        assert_eq!(fp["comments"], "Movies");
        assert!(
            fp.get("atime").is_none(),
            "inherited properties are not the user's: {fp}"
        );
        assert!(
            fp.get("mountpoint").is_none() && fp.get("pool").is_none(),
            "entry-only fields are dropped: {fp}"
        );
        assert!(fp.get("encryption_options").is_none(), "nulls are dropped");
        assert!(import.secret.is_none());
        assert!(import.warnings.is_empty(), "{:?}", import.warnings);
    }

    #[test]
    fn references_name_exported_objects() {
        let dir = export();
        write(
            dir.path(),
            "datasets/tank-media.yaml",
            dataset("tank/media"),
        );
        write(
            dir.path(),
            "snapshottasks/tank-media-auto-d.yaml",
            json!({
                "id": 4, "dataset": "tank/media", "recursive": false, "lifetime_value": 2, "lifetime_unit": "WEEK",
                "naming_schema": "auto-%Y-%m-%d", "schedule": {"minute": "0", "hour": "0", "dom": "*", "month": "*", "dow": "*"}
            }),
        );
        write(
            dir.path(),
            "groups/media.yaml",
            json!({"id": 1001, "gid": 1001, "name": "media", "builtin": false, "smb": true}),
        );
        write(
            dir.path(),
            "users/steve.yaml",
            json!({
                "id": 3, "uid": 1000, "username": "steve", "full_name": "Steve", "group": {"id": 1001, "bsdgrp_gid": 1001},
                "groups": [1001], "shell": "/usr/bin/zsh", "builtin": false
            }),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let task = one(&import, "snapshottasks", "tank-media-auto-d");
        assert_eq!(
            task["spec"]["forProvider"]["datasetRef"],
            json!({"name": "tank-media"})
        );
        assert!(task["spec"]["forProvider"].get("dataset").is_none());
        let user = one(&import, "users", "steve");
        let fp = &user["spec"]["forProvider"];
        assert_eq!(fp["groupRef"], json!({"name": "media"}), "{fp}");
        assert_eq!(fp["groupRefs"], json!([{"name": "media"}]), "{fp}");
        assert!(fp.get("group").is_none() && fp.get("groups").is_none());
        assert!(import.warnings.is_empty(), "{:?}", import.warnings);
    }

    #[test]
    fn a_missing_referent_keeps_the_raw_value_and_warns() {
        let dir = export();
        write(
            dir.path(),
            "snapshottasks/x.yaml",
            json!({
                "id": 4, "dataset": "tank/csi/v1", "recursive": false, "lifetime_value": 2, "lifetime_unit": "WEEK",
                "naming_schema": "auto-%Y-%m-%d", "schedule": {"minute": "0", "hour": "0", "dom": "*", "month": "*", "dow": "*"}
            }),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let task = one(&import, "snapshottasks", "x");
        assert_eq!(task["spec"]["forProvider"]["dataset"], "tank/csi/v1");
        assert!(task["spec"]["forProvider"].get("datasetRef").is_none());
        assert_eq!(import.warnings.len(), 1, "{:?}", import.warnings);
        assert!(
            import.warnings[0].contains("snapshottasks/x.yaml")
                && import.warnings[0].contains("/dataset"),
            "{}",
            import.warnings[0]
        );
    }

    #[test]
    fn secret_fields_become_refs_into_one_stub_secret() {
        let dir = export();
        write(
            dir.path(),
            "cloudcredentials/b2.yaml",
            json!({
                "id": 2, "name": "b2", "provider": {"type": "B2", "account": "0001", "key": "<redacted>"}
            }),
        );
        write(
            dir.path(),
            "cloudcredentials/ftp.yaml",
            json!({
                "id": 3, "name": "ftp", "provider": {"type": "FTP", "host": "ftp.example.com", "port": 21, "user": "u", "pass": "<redacted>"}
            }),
        );
        let options = Options {
            namespace: Some("truenas-system".into()),
            ..Options::default()
        };
        let import = import(dir.path(), &options).unwrap();
        let b2 = &one(&import, "cloudcredentials", "b2")["spec"]["forProvider"]["provider"];
        assert_eq!(
            b2["keySecretRef"],
            json!({"name": "truenas-secrets", "key": "cloudcredentials-b2-provider-key"}),
            "{b2}"
        );
        assert!(
            b2.get("key").is_none() && b2.get("passSecretRef").is_none(),
            "only the fields the object has: {b2}"
        );
        let ftp = &one(&import, "cloudcredentials", "ftp")["spec"]["forProvider"]["provider"];
        assert_eq!(
            ftp["passSecretRef"]["key"],
            "cloudcredentials-ftp-provider-pass"
        );
        let secret = import.secret.as_ref().unwrap();
        assert_eq!(secret["metadata"]["namespace"], "truenas-system");
        assert_eq!(
            secret["stringData"],
            json!({"cloudcredentials-b2-provider-key": "", "cloudcredentials-ftp-provider-pass": ""})
        );
        assert_eq!(
            one(&import, "cloudcredentials", "b2")["metadata"]["namespace"],
            "truenas-system"
        );
    }

    #[test]
    fn an_observe_only_kind_stays_observe() {
        let dir = export();
        write(
            dir.path(),
            "staticroutes/10-0-0-0-8.yaml",
            json!({"id": 1, "destination": "10.0.0.0/8", "gateway": "192.0.2.1", "description": ""}),
        );
        let options = Options {
            management_policies: vec!["*".into()],
            ..Options::default()
        };
        let import = import(dir.path(), &options).unwrap();
        let r = one(&import, "staticroutes", "10-0-0-0-8");
        assert_eq!(r["spec"]["managementPolicies"], json!(["Observe"]));
        assert_eq!(import.warnings.len(), 1, "{:?}", import.warnings);
    }

    #[test]
    fn singletons_are_named_after_their_kind_and_carry_no_external_name() {
        let dir = export();
        write(
            dir.path(),
            "sshsettings/sshsettings.yaml",
            json!({"id": 1, "tcpport": 22, "passwordauth": false, "bindiface": []}),
        );
        let options = Options {
            provider_config: Some("nas".into()),
            ..Options::default()
        };
        let import = import(dir.path(), &options).unwrap();
        let r = one(&import, "sshsettings", "sshsettings");
        assert!(r["metadata"].get("annotations").is_none(), "{r}");
        assert_eq!(r["spec"]["providerConfigRef"], json!({"name": "nas"}));
        assert_eq!(r["spec"]["forProvider"]["tcpport"], 22);
        assert!(r["spec"]["forProvider"].get("id").is_none(), "{r}");
    }

    #[test]
    fn colliding_slugs_get_distinct_names() {
        let dir = export();
        write(dir.path(), "datasets/tank-a-b.yaml", dataset("tank/a_b"));
        write(dir.path(), "datasets/tank-a-b-2.yaml", dataset("tank/a-b"));
        let import = import(dir.path(), &Options::default()).unwrap();
        let a = one(&import, "datasets", "tank-a-b");
        let b = one(&import, "datasets", "tank-a-b-2");
        assert_eq!(
            a["metadata"]["annotations"][annotations::EXTERNAL_NAME],
            "tank/a_b"
        );
        assert_eq!(
            b["metadata"]["annotations"][annotations::EXTERNAL_NAME],
            "tank/a-b"
        );
    }

    #[test]
    fn an_invalid_body_is_reported_with_the_file() {
        let dir = export();
        write(
            dir.path(),
            "datasets/x.yaml",
            json!({"id": "tank/x", "type": "NOT_A_TYPE", "user_properties": {}}),
        );
        let err = import(dir.path(), &Options::default()).unwrap_err();
        match err {
            Error::Invalid { path, kind, errors } => {
                assert!(path.ends_with("datasets/x.yaml"), "{}", path.display());
                assert_eq!(kind, "pool.dataset");
                assert!(!errors.is_empty());
            }
            other => panic!("{other}"),
        }
    }

    #[test]
    fn a_directory_without_box_yaml_is_not_an_export() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            import(dir.path(), &Options::default()),
            Err(Error::NoBox { .. })
        ));
    }
}
