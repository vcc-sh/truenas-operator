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
use truenas_api::spec::{MethodSpec, Spec};

use crate::{
    annotations,
    crd::{Managed, ManagementPolicy},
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
    #[error("the {0} CRD does not serialize: {1}")]
    Crd(&'static str, String),
}

/// How the resources are written.
#[derive(Clone, Debug)]
pub struct Options {
    /// `metadata.namespace` on every resource and the Secret; none leaves it to `kubectl -n`.
    pub namespace: Option<String>,
    /// `spec.providerConfigRef.name`; none leaves the default.
    pub provider_config: Option<String>,
    /// `spec.managementPolicies`; `["Observe"]` adopts without ever writing.
    pub management_policies: Vec<ManagementPolicy>,
    /// The stub Secret every `…SecretRef` points into.
    pub secret_name: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            namespace: None,
            provider_config: None,
            management_policies: vec![ManagementPolicy::Observe],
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
            let fields = for_provider_fields::<$k>()?;
            for f in files {
                let Some(resource) = convert::<$k>(
                    &f,
                    &fields,
                    &index,
                    options,
                    spec,
                    &mut secret_keys,
                    &mut out.warnings,
                )?
                else {
                    continue;
                };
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
        .map(|e| {
            e.map(|e| e.path()).map_err(|source| Error::Io {
                path: dir.clone(),
                source,
            })
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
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

/// One file's resource; `None` when the kind's own conversion declined it (with a warning).
fn convert<K: External + Managed>(
    file: &Loaded,
    fields: &[String],
    index: &Index,
    options: &Options,
    spec: &Spec,
    secret_keys: &mut BTreeMap<String, Value>,
    warnings: &mut Vec<String>,
) -> Result<Option<Value>, Error> {
    let kind_name = K::kind(&()).to_string();
    let plural = K::plural(&()).to_string();
    let mut body = match K::import_body(&file.entry) {
        Some(Ok(body)) => body,
        Some(Err(why)) => {
            warnings.push(format!("{}: skipped: {why}", file.path.display()));
            return Ok(None);
        }
        None => {
            let mut body = body_fields(&file.entry, fields);
            unwrap_sets(&mut body);
            flatten_zfs_properties::<K>(&mut body, spec);
            entry_to_body_shape::<K>(&mut body);
            // An observe-only kind never writes, and its CRD (the write schema) may not describe
            // every object the box has: a physical interface is no bridge, LAG or VLAN. Such an
            // object cannot be a resource yet, so it is skipped with the reason, not an error.
            match validate::<K>(&file.path, &body, spec) {
                Ok(()) => {}
                Err(Error::Invalid { errors, .. }) if K::OBSERVE_ONLY => {
                    warnings.push(format!(
                        "{}: skipped: {} is observe-only and its CRD cannot describe this object ({})",
                        file.path.display(),
                        K::kind(&()),
                        errors.join("; ")
                    ));
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
            body
        }
    };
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
    if K::OBSERVE_ONLY && policies != [ManagementPolicy::Observe] {
        warnings.push(format!(
            "{}: {kind_name} is observe-only; managementPolicies set to [Observe]",
            file.path.display()
        ));
        policies = vec![ManagementPolicy::Observe];
    }
    let mut spec_value = json!({
        "managementPolicies": policies,
        "forProvider": body,
    });
    if let Some(pc) = &options.provider_config {
        spec_value["providerConfigRef"] = json!({ "name": pc });
    }
    Ok(Some(json!({
        "apiVersion": format!("{}/{}", K::group(&()), K::version(&())),
        "kind": kind_name,
        "metadata": metadata,
        "spec": spec_value,
    })))
}

/// The `forProvider` property names of a kind, read once from its CRD.
fn for_provider_fields<K: Managed + Kind>() -> Result<Vec<String>, Error> {
    let crd = serde_json::to_value(K::crd()).map_err(|e| Error::Crd(K::SERVICE, e.to_string()))?;
    let props = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["forProvider"]["properties"];
    props
        .as_object()
        .map(|p| p.keys().cloned().collect())
        .ok_or_else(|| Error::Crd(K::SERVICE, "forProvider has no properties".into()))
}

/// The entry reduced to the `forProvider` properties, nulls dropped.
fn body_fields(entry: &Value, fields: &[String]) -> Value {
    let Some(obj) = entry.as_object() else {
        return Value::Object(Map::new());
    };
    let out: Map<String, Value> = obj
        .iter()
        .filter(|(k, v)| !v.is_null() && fields.contains(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Value::Object(out)
}

/// A ZFS property the entry reports as `{parsed, value, source, ...}` becomes its value; one
/// the dataset inherits or leaves at the default is not the user's and is dropped.
fn flatten_zfs_properties<K: Kind>(body: &mut Value, spec: &Spec) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let param = body_param::<K>(spec);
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
        // The create body wants the API's spelling: `ON`/`OFF` where the entry parses a boolean,
        // `128K` where it parses 131072, but bytes where the schema says integer (`volsize`,
        // `quota`). Without a schema, only a value that is itself all digits is the number.
        let parsed = prop.get("parsed").cloned().unwrap_or(Value::Null);
        let value = prop.get("value").cloned().unwrap_or(Value::Null);
        let wants_integer = match &param {
            Some((m, name)) => admits_integer(m.accepts, name, field),
            None => value
                .as_str()
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())),
        };
        let flat = if parsed.is_number() && wants_integer {
            parsed
        } else {
            value
        };
        if flat.is_null() {
            obj.remove(field);
        } else {
            obj.insert(field.to_string(), flat);
        }
    }
}

/// The API encodes a Python set as `{"$set": [...]}` (`password_complexity_ruleset`); the body
/// takes the list.
fn unwrap_sets(value: &mut Value) {
    match value {
        Value::Object(o) if o.len() == 1 && o.get("$set").is_some_and(Value::is_array) => {
            *value = o.remove("$set").unwrap_or_default();
        }
        Value::Object(o) => o.values_mut().for_each(unwrap_sets),
        Value::Array(items) => items.iter_mut().for_each(unwrap_sets),
        _ => {}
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

/// The write method the body is checked against and the name of its body parameter: the last
/// positional one, the whole call for a create, `[id, data]` for an update.
fn body_param<K: Kind>(spec: &Spec) -> Option<(MethodSpec<'_>, String)> {
    let method = K::METHODS.create.as_ref().or(K::METHODS.update.as_ref())?;
    let m = spec.method(method.name)?;
    let last = m.param_names().last()?.to_string();
    Some((m, last))
}

/// Whether the schema of `param` (any of its alternatives) declares `field` as admitting an
/// integer. `$ref`s resolve through the method's `$defs`.
fn admits_integer(accepts: &Value, param: &str, field: &str) -> bool {
    fn deref<'a>(schema: &'a Value, defs: &'a Value) -> &'a Value {
        match schema.get("$ref").and_then(Value::as_str) {
            Some(r) => defs
                .get(r.rsplit('/').next().unwrap_or_default())
                .map_or(schema, |s| deref(s, defs)),
            None => schema,
        }
    }
    fn has_integer(schema: &Value, defs: &Value) -> bool {
        let schema = deref(schema, defs);
        match schema.get("type") {
            Some(Value::String(t)) if t == "integer" => return true,
            Some(Value::Array(ts)) if ts.iter().any(|t| t == "integer") => return true,
            _ => {}
        }
        ["anyOf", "oneOf"]
            .iter()
            .filter_map(|k| schema.get(k).and_then(Value::as_array))
            .flatten()
            .any(|alt| has_integer(alt, defs))
    }
    let defs = accepts.get("$defs").cloned().unwrap_or(Value::Null);
    let Some(schema) = accepts["properties"].get(param) else {
        return false;
    };
    let schema = deref(schema, &defs);
    let mut alternatives = ["anyOf", "oneOf"]
        .iter()
        .filter_map(|k| schema.get(k).and_then(Value::as_array))
        .flatten()
        .chain(std::iter::once(schema));
    alternatives.any(|alt| {
        deref(alt, &defs)["properties"]
            .get(field)
            .is_some_and(|f| has_integer(f, &defs))
    })
}

/// How the body fails the write method's schema: `(field pointer, message)` per violation, the
/// pointer relative to the body (empty for the body as a whole).
fn violations<K: Kind>(body: &Value, spec: &Spec) -> Vec<(String, String)> {
    if UNVALIDATED.contains(&K::SERVICE) {
        return vec![];
    }
    let Some((m, last)) = body_param::<K>(spec) else {
        return vec![];
    };
    let prefix = format!("/{last}");
    match m.validate_param(&last, body) {
        Ok(()) => vec![],
        Err(errs) => errs
            .into_iter()
            .map(|e| {
                // The path names a `forProvider` field, not the parameter it was wrapped in.
                let field = e.path.strip_prefix(&prefix).unwrap_or(&e.path).to_string();
                (field, e.message)
            })
            .collect(),
    }
}

fn validate<K: Kind>(path: &Path, body: &Value, spec: &Spec) -> Result<(), Error> {
    let errors = violations::<K>(body, spec);
    if errors.is_empty() {
        return Ok(());
    }
    Err(Error::Invalid {
        path: path.to_path_buf(),
        kind: K::SERVICE,
        errors: errors
            .into_iter()
            .map(|(field, message)| {
                if field.is_empty() {
                    message
                } else {
                    format!("{field}: {message}")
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
    fn an_object_an_observe_only_crd_cannot_describe_is_skipped_with_the_reason() {
        // A physical interface: `type` admits only what interface.create can make.
        let dir = export();
        write(
            dir.path(),
            "interfaces/enp1s0.yaml",
            json!({"id": "enp1s0", "name": "enp1s0", "type": "PHYSICAL", "description": "lan",
                   "aliases": [], "ipv4_dhcp": true, "ipv6_auto": false, "mtu": 1500}),
        );
        write(
            dir.path(),
            "interfaces/br0.yaml",
            json!({"id": "br0", "name": "br0", "type": "BRIDGE", "bridge_members": ["enp1s0"],
                   "aliases": [], "ipv4_dhcp": false, "ipv6_auto": false, "mtu": 1500}),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let names: Vec<&Value> = import.resources["interfaces"]
            .iter()
            .map(|r| &r["metadata"]["name"])
            .collect();
        assert_eq!(names, vec![&json!("br0")], "{names:?}");
        assert!(
            import
                .warnings
                .iter()
                .any(|w| w.contains("enp1s0") && w.contains("observe-only") && w.contains("type")),
            "{:?}",
            import.warnings
        );
    }

    #[test]
    fn a_set_the_api_encodes_as_an_object_becomes_a_list() {
        let mut v = json!({"rules": {"$set": ["UPPER", "NUMBER"]}, "nested": [{"$set": []}], "keep": {"$set": 1}});
        unwrap_sets(&mut v);
        assert_eq!(
            v,
            json!({"rules": ["UPPER", "NUMBER"], "nested": [[]], "keep": {"$set": 1}})
        );
    }

    #[test]
    fn zfs_properties_flatten_to_the_api_spelling() {
        // A LOCAL boolean property, a size with a unit and a zvol's block size are strings in the
        // create body; a plain count stays a number.
        let dir = export();
        let mut fs_entry = dataset("tank/media");
        fs_entry["atime"] =
            json!({"parsed": false, "rawvalue": "off", "value": "OFF", "source": "LOCAL"});
        fs_entry["recordsize"] =
            json!({"parsed": 131072, "rawvalue": "131072", "value": "128K", "source": "LOCAL"});
        fs_entry["copies"] = json!({"parsed": 1, "rawvalue": "1", "value": "1", "source": "LOCAL"});
        write(dir.path(), "datasets/tank-media.yaml", fs_entry);
        write(
            dir.path(),
            "datasets/tank-vol.yaml",
            json!({
                "id": "tank/vol", "name": "tank/vol", "type": "VOLUME", "pool": "tank",
                "volsize": {"parsed": 1073741824, "rawvalue": "1073741824", "value": "1G", "source": "LOCAL"},
                "volblocksize": {"parsed": 16384, "rawvalue": "16384", "value": "16K", "source": "LOCAL"},
                "user_properties": {}
            }),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let fp = &one(&import, "datasets", "tank-media")["spec"]["forProvider"];
        assert_eq!(fp["atime"], "OFF");
        assert_eq!(fp["recordsize"], "128K");
        assert_eq!(fp["copies"], 1);
        assert_eq!(fp["quota"], 0);
        let vol = &one(&import, "datasets", "tank-vol")["spec"]["forProvider"];
        assert_eq!(vol["volblocksize"], "16K");
        assert_eq!(vol["volsize"], 1_073_741_824_u64, "the schema wants bytes");
    }

    #[test]
    fn hand_written_kinds_build_their_own_bodies() {
        use crate::kinds::{app::AppForProvider, system_service::SystemServiceForProvider};
        let dir = export();
        write(
            dir.path(),
            "systemservices/ssh.yaml",
            json!({"id": 11, "service": "ssh", "enable": true, "state": "RUNNING", "pids": [1]}),
        );
        write(
            dir.path(),
            "apps/whoami.yaml",
            json!({"id": "whoami", "name": "whoami", "state": "DEPLOYING", "custom_app": true,
                   "config": {"services": {"w": {"image": "x", "ports": ["53:53"]}}}}),
        );
        write(
            dir.path(),
            "apps/summary-only.yaml",
            json!({"id": "summary-only", "name": "summary-only", "state": "RUNNING"}),
        );
        let import = import(dir.path(), &Options::default()).unwrap();
        let ssh = &one(&import, "systemservices", "ssh")["spec"]["forProvider"];
        let parsed: SystemServiceForProvider = serde_json::from_value(ssh.clone()).unwrap();
        assert!(parsed.enable && parsed.running);
        let app = &one(&import, "apps", "whoami")["spec"]["forProvider"];
        let parsed: AppForProvider = serde_json::from_value(app.clone()).unwrap();
        assert_eq!(parsed.state, crate::kinds::app::AppState::Running);
        assert!(
            parsed.compose.contains("\"53:53\""),
            "a YAML 1.1 scalar is quoted: {}",
            parsed.compose
        );
        assert!(
            !import.resources["apps"]
                .iter()
                .any(|r| r["metadata"]["name"] == "summary-only"),
            "an app exported without its compose is skipped"
        );
        assert!(
            import
                .warnings
                .iter()
                .any(|w| w.contains("summary-only") && w.contains("include-app-compose")),
            "{:?}",
            import.warnings
        );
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
            "users/alice.yaml",
            json!({
                "id": 3, "uid": 1000, "username": "alice", "full_name": "Alice Example", "group": {"id": 1001, "bsdgrp_gid": 1001},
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
        let user = one(&import, "users", "alice");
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
            management_policies: vec![ManagementPolicy::All],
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
