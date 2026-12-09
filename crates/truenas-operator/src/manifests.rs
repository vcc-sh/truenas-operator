//! Load custom resources from YAML text (a directory, stdin or a git blob) for `truenasctl diff`.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::Value;

/// The API group every custom resource of this operator lives in, or a subgroup of.
const GROUP: &str = "truenas.vcc.sh";

/// One custom resource found in the input.
#[derive(Debug, Clone)]
pub struct Manifest {
    /// `<path>#<0-based document index>`.
    pub source: String,
    pub kind: &'static str,
    /// Empty when absent and no namespace was given to fill in.
    pub namespace: String,
    pub name: String,
    /// The whole document.
    pub value: Value,
}

/// Every managed custom resource found, in input order.
#[derive(Debug, Default)]
pub struct Set {
    pub items: Vec<Manifest>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{source_name}: {source}")]
    Yaml {
        source_name: String,
        source: serde_yaml_ng::Error,
    },
    #[error("{source_name}: unknown kind {kind}")]
    UnknownKind { source_name: String, kind: String },
    #[error("{source_name}: {message}")]
    Invalid {
        source_name: String,
        message: String,
    },
    #[error("duplicate {kind} {namespace}/{name}: {first} and {second}")]
    Duplicate {
        kind: String,
        namespace: String,
        name: String,
        first: String,
        second: String,
    },
    #[error("{source_name}: metadata.name is missing")]
    MissingName { source_name: String },
}

impl Set {
    pub fn get(&self, kind: &str, namespace: &str, name: &str) -> Option<&Manifest> {
        self.items
            .iter()
            .find(|m| m.kind == kind && m.namespace == namespace && m.name == name)
    }

    /// The ProviderConfig of every resource of the set, as [`provider_key`] writes it.
    pub fn provider_configs(&self) -> BTreeSet<String> {
        self.items.iter().filter_map(provider_key).collect()
    }

    /// Keep only the resources that reference the ProviderConfig `key` (as in
    /// [`Set::provider_configs`]).
    pub fn retain_provider(&mut self, key: &str) {
        self.items
            .retain(|m| provider_key(m).as_deref() == Some(key));
    }
}

/// The ProviderConfig `m` references, as `namespace/name`: the reference names a
/// ProviderConfig in the resource's own namespace. A bare `name` when `m` has no namespace;
/// `None` when the name is not a string.
pub fn provider_key(m: &Manifest) -> Option<String> {
    // An absent reference is the CRD's default.
    let name = match m.value.pointer("/spec/providerConfigRef/name") {
        None => "default",
        Some(name) => name.as_str()?,
    };
    Some(if m.namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", m.namespace)
    })
}

/// Load `(source name, YAML text)` pairs. `namespace` fills in `metadata.namespace` where absent.
pub fn load_files(
    files: impl IntoIterator<Item = (String, String)>,
    namespace: Option<&str>,
) -> Result<Set, Error> {
    let mut items: Vec<Manifest> = Vec::new();
    let mut seen: BTreeMap<(&'static str, String, String), String> = BTreeMap::new();
    for (file, text) in files {
        for (index, de) in serde_yaml_ng::Deserializer::from_str(&text).enumerate() {
            let source = format!("{file}#{index}");
            let mut doc = Value::deserialize(de).map_err(|e| Error::Yaml {
                source_name: source.clone(),
                source: e,
            })?;
            if doc.is_null() {
                continue;
            }
            let Some(kind) = classify(&doc, &source)? else {
                continue;
            };
            let name = doc
                .pointer("/metadata/name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| Error::MissingName {
                    source_name: source.clone(),
                })?
                .to_owned();
            let mut ns = doc
                .pointer("/metadata/namespace")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if ns.is_empty()
                && let Some(fill) = namespace
            {
                ns = fill.to_owned();
                doc["metadata"]["namespace"] = Value::String(ns.clone());
            }
            if let Some(first) = seen.insert((kind, ns.clone(), name.clone()), source.clone()) {
                return Err(Error::Duplicate {
                    kind: kind.to_owned(),
                    namespace: ns,
                    name,
                    first,
                    second: source,
                });
            }
            items.push(Manifest {
                source,
                kind,
                namespace: ns,
                name,
                value: doc,
            });
        }
    }
    Ok(Set { items })
}

/// Load one text, e.g. stdin.
pub fn load_stream(text: &str, source: &str, namespace: Option<&str>) -> Result<Set, Error> {
    load_files(
        std::iter::once((source.to_owned(), text.to_owned())),
        namespace,
    )
}

/// Load every `.yaml`/`.yml` file under `root`, skipping directories whose name starts with `.`.
pub fn load_dir(root: &Path, namespace: Option<&str>) -> Result<Set, Error> {
    let mut paths = Vec::new();
    walk(root, &mut paths)?;
    paths.sort();
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let text = fs::read_to_string(&path).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        files.push((path.display().to_string(), text));
    }
    load_files(files, namespace)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Error> {
    let io_err = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    for entry in fs::read_dir(dir).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        if path.is_dir() {
            if !entry.file_name().to_string_lossy().starts_with('.') {
                walk(&path, out)?;
            }
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml" | "yml")
        ) {
            out.push(path);
        }
    }
    Ok(())
}

/// The managed kind of `doc`; `None` for anything that is not this operator's (to be ignored).
fn classify(doc: &Value, source: &str) -> Result<Option<&'static str>, Error> {
    let Some(api_version) = doc.get("apiVersion").and_then(Value::as_str) else {
        return Ok(None);
    };
    let group = api_version.rsplit_once('/').map_or("", |(g, _)| g);
    if group != GROUP && !group.ends_with(".truenas.vcc.sh") {
        return Ok(None);
    }
    let kind = doc.get("kind").and_then(Value::as_str).unwrap_or_default();
    if group == GROUP && kind == "ProviderConfig" {
        return Ok(None);
    }
    macro_rules! dispatch {
        ($k:ident) => {
            if kind == <$k as kube::Resource>::kind(&())
                && group == <$k as kube::Resource>::group(&())
            {
                serde_json::from_value::<$k>(doc.clone()).map_err(|e| Error::Invalid {
                    source_name: source.to_owned(),
                    message: e.to_string(),
                })?;
                let Cow::Borrowed(k) = <$k as kube::Resource>::kind(&()) else {
                    unreachable!("generated kinds are static strings")
                };
                return Ok(Some(k));
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    Err(Error::UnknownKind {
        source_name: source.to_owned(),
        kind: kind.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::*;

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn dataset(name: &str) -> String {
        format!(
            "apiVersion: storage.truenas.vcc.sh/v1alpha1\nkind: Dataset\nmetadata:\n  name: {name}\nspec:\n  forProvider:\n    name: tank/{name}\n  providerConfigRef:\n    name: nas\n"
        )
    }

    fn user(name: &str) -> String {
        format!(
            "apiVersion: accounts.truenas.vcc.sh/v1alpha1\nkind: User\nmetadata:\n  name: {name}\nspec:\n  forProvider:\n    username: {name}\n  providerConfigRef:\n    name: nas\n"
        )
    }

    #[test]
    fn loads_multi_document_files_from_nested_directories() {
        let d = tempfile::tempdir().unwrap();
        let text = format!("{}---\n{}", dataset("a"), dataset("b"));
        write(d.path(), "nas1/datasets.yaml", &text);
        write(d.path(), "nas1/deeper/users.yaml", &user("bob"));
        let set = load_dir(d.path(), None).unwrap();
        let got: Vec<_> = set
            .items
            .iter()
            .map(|m| (m.source.clone(), m.kind, m.name.clone()))
            .collect();
        let root = d.path().display();
        assert_eq!(
            got,
            vec![
                (
                    format!("{root}/nas1/datasets.yaml#0"),
                    "Dataset",
                    "a".into()
                ),
                (
                    format!("{root}/nas1/datasets.yaml#1"),
                    "Dataset",
                    "b".into()
                ),
                (
                    format!("{root}/nas1/deeper/users.yaml#0"),
                    "User",
                    "bob".into()
                ),
            ]
        );
    }

    #[test]
    fn skips_hidden_directories_and_foreign_documents() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), ".git/config.yaml", &dataset("hidden"));
        let foreign = "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\n---\napiVersion: bitnami.com/v1alpha1\nkind: SealedSecret\nmetadata:\n  name: s\n---\napiVersion: kustomize.config.k8s.io/v1beta1\nkind: Kustomization\n---\napiVersion: truenas.vcc.sh/v1alpha1\nkind: ProviderConfig\nmetadata:\n  name: nas\n---\nsite_name: docs\n";
        write(d.path(), "x.yaml", foreign);
        let set = load_dir(d.path(), None).unwrap();
        assert!(set.items.is_empty());
    }

    #[test]
    fn unknown_kind_in_the_operator_group_names_the_document() {
        let text = format!(
            "{}---\napiVersion: storage.truenas.vcc.sh/v1alpha1\nkind: Volume\nmetadata:\n  name: v\n",
            dataset("a")
        );
        match load_stream(&text, "f.yaml", None) {
            Err(Error::UnknownKind { source_name, kind }) => {
                assert!(source_name.ends_with("#1"), "{source_name}");
                assert_eq!(kind, "Volume");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn bad_yaml_and_bad_shape_name_the_document() {
        assert!(matches!(
            load_stream("a: [", "f.yaml", None),
            Err(Error::Yaml { .. })
        ));
        let bad = "apiVersion: storage.truenas.vcc.sh/v1alpha1\nkind: Dataset\nmetadata:\n  name: a\nspec:\n  forProvider:\n    name: tank/a\n  providerConfigRef: nas\n";
        match load_stream(bad, "f.yaml", None) {
            Err(Error::Invalid { source_name, .. }) => assert_eq!(source_name, "f.yaml#0"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn duplicate_identity_is_an_error() {
        let files = vec![
            ("a.yaml".to_string(), dataset("x")),
            ("b.yaml".to_string(), dataset("x")),
        ];
        match load_files(files, None) {
            Err(Error::Duplicate { first, second, .. }) => {
                assert_eq!(first, "a.yaml#0");
                assert_eq!(second, "b.yaml#0");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn namespace_fill_applies_only_to_absent() {
        let with = dataset("a").replace("  name: a\n", "  name: a\n  namespace: a\n");
        let text = format!("{with}---\n{}", dataset("b"));
        let set = load_stream(&text, "f.yaml", Some("b")).unwrap();
        assert_eq!(set.items[0].namespace, "a");
        assert_eq!(set.items[1].namespace, "b");
        assert!(set.get("Dataset", "b", "b").is_some());
        let none = load_stream(&dataset("c"), "f.yaml", None).unwrap();
        assert_eq!(none.items[0].namespace, "");
    }

    #[test]
    fn yml_extension_and_stream_input_load() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "x.yml", &dataset("a"));
        write(d.path(), "ignored.txt", &dataset("b"));
        assert_eq!(load_dir(d.path(), None).unwrap().items.len(), 1);
        let text = format!("---\n{}---\n{}", dataset("a"), user("u"));
        assert_eq!(load_stream(&text, "-", None).unwrap().items.len(), 2);
    }

    #[test]
    fn provider_configs_lists_names_and_retain_filters() {
        let other = dataset("b").replace("name: nas", "name: nas2");
        let text = format!("{}---\n{other}", dataset("a"));
        let mut set = load_stream(&text, "f.yaml", None).unwrap();
        let names: Vec<_> = set.provider_configs().into_iter().collect();
        assert_eq!(names, ["nas", "nas2"]);
        set.retain_provider("nas2");
        assert_eq!(set.items.len(), 1);
        assert_eq!(set.items[0].name, "b");
    }

    #[test]
    fn provider_config_keys_carry_the_namespace() {
        let text = format!(
            "{}---\n{}",
            dataset("a"),
            dataset("b").replace("  name: b\n", "  name: b\n  namespace: two\n")
        );
        let mut set = load_stream(&text, "f.yaml", Some("one")).unwrap();
        let keys: Vec<_> = set.provider_configs().into_iter().collect();
        assert_eq!(keys, ["one/nas", "two/nas"]);
        set.retain_provider("two/nas");
        assert_eq!(set.items.len(), 1);
        assert_eq!(set.items[0].name, "b");

        let unset = dataset("c").replace("  providerConfigRef:\n    name: nas\n", "");
        assert!(!unset.contains("providerConfigRef"), "{unset}");
        let set = load_stream(&unset, "f.yaml", Some("one")).unwrap();
        let keys: Vec<_> = set.provider_configs().into_iter().collect();
        assert_eq!(keys, ["one/default"]);
    }
}
