//! What the operator would do on its next reconcile, for `truenasctl diff`.
//!
//! This file holds the pure pieces: the plan types, the reference ordering of a set of
//! manifests, the stand-in reference resolver and the removal decision. None of it touches the
//! network.

use std::collections::{BTreeSet, HashMap};

use kube::Resource;
use serde::Serialize;
use serde_json::Value;

use crate::{
    annotations,
    crd::Managed,
    kind::Kind,
    kinds::RefKind,
    manifests::{self, Manifest, Set},
    reconcile::{Cleanup, cleanup_decision},
    refs::{self, references},
};

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Manifests(#[from] manifests::Error),
    #[error("references form a cycle: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("ProviderConfigs in the input: {}", .0.iter().cloned().collect::<Vec<_>>().join(", "))]
    Providers(BTreeSet<String>),
    #[error(transparent)]
    Operator(#[from] crate::Error),
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
}

// ---------------------------------------------------------------------------------------------
// Plan types
// ---------------------------------------------------------------------------------------------

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Create,
    Update,
    Drift,
    InSync,
    Missing,
    Waiting,
    Paused,
    Removed,
    Error,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    Orphan,
    Destroy,
    Refused,
    Gone,
}

#[derive(Serialize, Debug)]
pub struct Removal {
    pub cleanup: CleanupKind,
    pub data_bearing: bool,
    pub delete_options: Option<Value>,
    /// The kind has no delete method, so the box always keeps the object; not part of the
    /// output.
    #[serde(skip)]
    pub no_delete_method: bool,
}

#[derive(Serialize, Debug)]
pub struct FieldValue {
    pub pointer: String,
    pub observed: Value,
    pub desired: Value,
}

#[derive(Serialize, Debug)]
pub struct Row {
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub action: Action,
    pub message: String,
    pub fields: Vec<String>,
    pub not_compared: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removal: Option<Removal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<FieldValue>,
    /// The error was the API key's roles forbidding the call; not part of the output.
    #[serde(skip)]
    pub role_denied: bool,
}

impl Row {
    pub fn symbol(&self) -> char {
        match self.action {
            Action::Create => '+',
            Action::Update | Action::Drift => '~',
            Action::InSync => '=',
            Action::Missing | Action::Error => '!',
            Action::Waiting => '?',
            Action::Paused => '.',
            Action::Removed => '-',
        }
    }
}

#[derive(Serialize, Default, PartialEq, Eq, Debug)]
pub struct Summary {
    pub create: usize,
    pub update: usize,
    pub drift: usize,
    pub missing: usize,
    pub waiting: usize,
    pub paused: usize,
    pub removed: usize,
    pub destroy: usize,
    pub refused: usize,
    pub in_sync: usize,
    pub errors: usize,
}

#[derive(Serialize, Debug)]
pub struct Plan {
    pub rows: Vec<Row>,
    pub summary: Summary,
}

impl Plan {
    /// A plan over `rows`, with its summary counted.
    pub fn new(rows: Vec<Row>) -> Self {
        let mut s = Summary::default();
        for r in &rows {
            match r.action {
                Action::Create => s.create += 1,
                Action::Update => s.update += 1,
                Action::Drift => s.drift += 1,
                Action::InSync => s.in_sync += 1,
                Action::Missing => s.missing += 1,
                Action::Waiting => s.waiting += 1,
                Action::Paused => s.paused += 1,
                Action::Error => s.errors += 1,
                Action::Removed => {
                    s.removed += 1;
                    match r.removal.as_ref().map(|r| r.cleanup) {
                        Some(CleanupKind::Destroy) => s.destroy += 1,
                        Some(CleanupKind::Refused) => s.refused += 1,
                        _ => {}
                    }
                }
            }
        }
        Self { rows, summary: s }
    }

    /// Whether the operator would do anything: any row that is neither in sync nor paused.
    pub fn has_work(&self) -> bool {
        self.rows
            .iter()
            .any(|r| !matches!(r.action, Action::InSync | Action::Paused))
    }

    /// Whether every row failed because the API key's roles forbid the call.
    pub fn all_role_denied(&self) -> bool {
        !self.rows.is_empty()
            && self
                .rows
                .iter()
                .all(|r| r.action == Action::Error && r.role_denied)
    }
}

// ---------------------------------------------------------------------------------------------
// Ordering
// ---------------------------------------------------------------------------------------------

/// The `(kind, name)` pairs `m` references, from `spec.forProvider`.
fn references_of(m: &Manifest) -> Vec<(RefKind, String)> {
    let for_provider = m.value.pointer("/spec/forProvider").unwrap_or(&Value::Null);
    macro_rules! dispatch {
        ($k:ident) => {
            if m.kind == <$k as Resource>::kind(&()) {
                return references::<$k>(for_provider);
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    Vec::new()
}

/// `set.items` indices in dependency levels: every resource comes after the resources it
/// references (same namespace; references to names not in the set are ignored). Within a level
/// the input order is kept.
pub fn order(set: &Set) -> Result<Vec<Vec<usize>>, Error> {
    let index: HashMap<(&str, &str, &str), usize> = set
        .items
        .iter()
        .enumerate()
        .map(|(i, m)| ((m.kind, m.namespace.as_str(), m.name.as_str()), i))
        .collect();
    let deps: Vec<BTreeSet<usize>> = set
        .items
        .iter()
        .map(|m| {
            references_of(m)
                .into_iter()
                .filter_map(|(kind, name)| {
                    index
                        .get(&(
                            <&'static str>::from(kind),
                            m.namespace.as_str(),
                            name.as_str(),
                        ))
                        .copied()
                })
                .collect()
        })
        .collect();

    let mut done = vec![false; set.items.len()];
    let mut levels = Vec::new();
    let mut remaining: Vec<usize> = (0..set.items.len()).collect();
    while !remaining.is_empty() {
        let level: Vec<usize> = remaining
            .iter()
            .copied()
            .filter(|&i| deps[i].iter().all(|&d| done[d]))
            .collect();
        if level.is_empty() {
            return Err(Error::Cycle(cycle_members(set, &deps, remaining)));
        }
        for &i in &level {
            done[i] = true;
        }
        remaining.retain(|&i| !done[i]);
        levels.push(level);
    }
    Ok(levels)
}

/// The stuck nodes that are not merely waiting on a cycle from outside it: peel off the ones
/// nothing else stuck depends on.
fn cycle_members(set: &Set, deps: &[BTreeSet<usize>], mut stuck: Vec<usize>) -> Vec<String> {
    loop {
        let before = stuck.len();
        let snapshot = stuck.clone();
        stuck.retain(|&i| snapshot.iter().any(|&o| deps[o].contains(&i)));
        if stuck.len() == before {
            break;
        }
    }
    stuck
        .into_iter()
        .map(|i| {
            let m = &set.items[i];
            format!("{} {}/{}", m.kind, m.namespace, m.name)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Pause and removal
// ---------------------------------------------------------------------------------------------

/// Whether the operator skips `m`: the paused annotation or an empty `managementPolicies`.
pub fn is_paused(m: &Manifest) -> bool {
    let annotated = m
        .value
        .pointer("/metadata/annotations")
        .and_then(|a| a.get(annotations::PAUSED))
        .and_then(Value::as_str)
        == Some("true");
    let empty = m
        .value
        .pointer("/spec/managementPolicies")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    annotated || empty
}

/// What the operator would do on the box if `m` were deleted from the cluster.
pub fn removal_for(m: &Manifest, observed: Option<&Value>) -> Result<Removal, Error> {
    macro_rules! dispatch {
        ($k:ident) => {
            if m.kind == <$k as Resource>::kind(&()) {
                return removal_of::<$k>(m, observed);
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    Err(Error::Operator(crate::Error::Invalid(format!(
        "unknown kind {}",
        m.kind
    ))))
}

fn removal_of<K: Managed + Kind>(m: &Manifest, observed: Option<&Value>) -> Result<Removal, Error> {
    if observed.is_none() {
        return Ok(gone::<K>());
    }
    let obj: K = serde_json::from_value(m.value.clone())?;
    removal_decision(&obj)
}

/// The removal of an object the box no longer has.
fn gone<K: Kind>() -> Removal {
    Removal {
        cleanup: CleanupKind::Gone,
        data_bearing: K::DATA_BEARING,
        delete_options: None,
        no_delete_method: K::METHODS.delete.is_none(),
    }
}

/// What cleanup does with `obj`'s box object, which exists.
fn removal_decision<K: Managed + Kind>(obj: &K) -> Result<Removal, Error> {
    let data_bearing = K::DATA_BEARING;
    let no_delete_method = K::METHODS.delete.is_none();
    let options = obj.delete_options().map(serde_json::to_value).transpose()?;
    let (cleanup, delete_options) = if no_delete_method {
        (CleanupKind::Orphan, None)
    } else {
        match cleanup_decision(
            obj.deletion_policy(),
            obj.management_policies(),
            data_bearing,
            options.as_ref(),
            K::OBSERVE_ONLY,
        ) {
            Cleanup::Delete(o) => (CleanupKind::Destroy, o),
            Cleanup::Orphan => (CleanupKind::Orphan, None),
            Cleanup::Refuse => (CleanupKind::Refused, None),
        }
    };
    Ok(Removal {
        cleanup,
        data_bearing,
        delete_options,
        no_delete_method,
    })
}

/// The row message for a removal (the CLI prefixes `removed: `).
pub fn removal_message(external: &str, r: &Removal) -> String {
    match r.cleanup {
        CleanupKind::Gone => "nothing on the box".to_owned(),
        CleanupKind::Orphan if r.no_delete_method => {
            format!("box keeps {external}: the kind cannot be deleted")
        }
        CleanupKind::Orphan => format!("orphan, box keeps {external}"),
        CleanupKind::Refused => {
            "refused: deleteOptions required; nothing destroyed, the resource would stick"
                .to_owned()
        }
        CleanupKind::Destroy => {
            let mut s = format!("destroy {external} on the box");
            if let Some(Value::Object(o)) = &r.delete_options {
                for (k, v) in o {
                    if v == &Value::Bool(true) {
                        s.push_str(", ");
                        s.push_str(k);
                    }
                }
            }
            if r.data_bearing {
                s.push_str(", data-bearing");
            }
            s
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reference resolution
// ---------------------------------------------------------------------------------------------

/// What a referenced resource of the set is known as, while planning in dependency order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// On the box already, under this external name.
    Known(String),
    /// Not on the box yet; the plan creates it.
    Create,
    /// Cannot be planned yet itself.
    Blocked,
    /// Not in the input.
    Absent,
}

/// Resolves references from the plan so far instead of the cluster; one namespace.
#[derive(Debug, Default)]
pub struct ManifestResolver {
    map: HashMap<(RefKind, String), Resolution>,
}

impl ManifestResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, kind: RefKind, name: &str, resolution: Resolution) {
        self.map.insert((kind, name.to_owned()), resolution);
    }

    /// Why a reference did not resolve.
    pub fn why(&self, kind: RefKind, name: &str) -> &'static str {
        match self.map.get(&(kind, name.to_owned())) {
            Some(Resolution::Create) => "created above",
            Some(Resolution::Blocked) => "blocked above",
            _ => "not in DIR",
        }
    }
}

impl refs::Resolver for ManifestResolver {
    async fn external_name(
        &self,
        kind: RefKind,
        name: &str,
    ) -> Result<Option<String>, crate::Error> {
        Ok(match self.map.get(&(kind, name.to_owned())) {
            Some(Resolution::Known(id)) => Some(id.clone()),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::refs::Resolver;

    fn dataset(name: &str, parent: Option<&str>, extra_spec: &str) -> String {
        let parent = parent
            .map(|p| format!("    parentRef:\n      name: {p}\n"))
            .unwrap_or_default();
        format!(
            "apiVersion: storage.truenas.vcc.sh/v1alpha1\nkind: Dataset\nmetadata:\n  name: {name}\nspec:\n  forProvider:\n    name: tank/{name}\n{parent}  providerConfigRef:\n    name: nas\n{extra_spec}"
        )
    }

    fn snapshot_task(name: &str, dataset: &str) -> String {
        format!(
            "apiVersion: storage.truenas.vcc.sh/v1alpha1\nkind: SnapshotTask\nmetadata:\n  name: {name}\nspec:\n  forProvider:\n    datasetRef:\n      name: {dataset}\n  providerConfigRef:\n    name: nas\n"
        )
    }

    fn load(docs: &[String]) -> Set {
        manifests::load_stream(&docs.join("---\n"), "t.yaml", Some("ns")).unwrap()
    }

    fn name_of(set: &Set, levels: &[Vec<usize>]) -> Vec<Vec<String>> {
        levels
            .iter()
            .map(|l| l.iter().map(|&i| set.items[i].name.clone()).collect())
            .collect()
    }

    #[test]
    fn order_puts_referenced_resources_first() {
        let set = load(&[
            snapshot_task("hourly", "media"),
            dataset("media", Some("tank"), ""),
            dataset("tank", None, ""),
        ]);
        let levels = order(&set).unwrap();
        assert_eq!(name_of(&set, &levels), [["tank"], ["media"], ["hourly"]]);
    }

    #[test]
    fn order_ignores_dangling_and_cross_namespace_references() {
        let a = dataset("a", Some("missing"), "");
        let b = manifests::load_stream(&dataset("b", None, ""), "o.yaml", Some("other")).unwrap();
        let c = manifests::load_stream(&dataset("c", Some("b"), ""), "n.yaml", Some("ns")).unwrap();
        let mut set = manifests::load_stream(&a, "n.yaml", Some("ns")).unwrap();
        set.items.extend(b.items);
        set.items.extend(c.items);
        let levels = order(&set).unwrap();
        assert_eq!(levels, [[0, 1, 2]]);
    }

    #[test]
    fn order_reports_a_cycle() {
        let set = load(&[
            dataset("a", Some("b"), ""),
            dataset("b", Some("a"), ""),
            dataset("c", Some("a"), ""),
        ]);
        let Err(Error::Cycle(members)) = order(&set) else {
            panic!("expected a cycle");
        };
        assert_eq!(members, ["Dataset ns/a", "Dataset ns/b"]);
    }

    fn one(text: String) -> Manifest {
        load(&[text]).items.remove(0)
    }

    #[test]
    fn paused_by_annotation_or_empty_policies() {
        assert!(!is_paused(&one(dataset("a", None, ""))));
        assert!(is_paused(&one(dataset(
            "a",
            None,
            "  managementPolicies: []\n"
        ))));
        assert!(!is_paused(&one(dataset(
            "a",
            None,
            "  managementPolicies: ['*']\n"
        ))));
        let annotated = dataset("a", None, "").replace(
            "metadata:\n",
            "metadata:\n  annotations:\n    truenas.vcc.sh/paused: \"true\"\n",
        );
        assert!(is_paused(&one(annotated)));
        let off = dataset("a", None, "").replace(
            "metadata:\n",
            "metadata:\n  annotations:\n    truenas.vcc.sh/paused: \"false\"\n",
        );
        assert!(!is_paused(&one(off)));
    }

    #[test]
    fn removal_outcomes() {
        let on_box = json!({"name": "tank/a"});

        let destroy = one(dataset(
            "a",
            None,
            "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n    force: false\n",
        ));
        let r = removal_for(&destroy, Some(&on_box)).unwrap();
        assert_eq!(r.cleanup, CleanupKind::Destroy);
        assert!(r.data_bearing);
        assert_eq!(r.delete_options.as_ref().unwrap()["recursive"], json!(true));
        assert_eq!(
            removal_message("tank/a", &r),
            "destroy tank/a on the box, recursive, data-bearing"
        );

        let refused = one(dataset("a", None, "  deletionPolicy: Delete\n"));
        let r = removal_for(&refused, Some(&on_box)).unwrap();
        assert_eq!(r.cleanup, CleanupKind::Refused);
        assert_eq!(
            removal_message("tank/a", &r),
            "refused: deleteOptions required; nothing destroyed, the resource would stick"
        );

        let orphan = one(dataset("a", None, "  deletionPolicy: Orphan\n"));
        let r = removal_for(&orphan, Some(&on_box)).unwrap();
        assert_eq!(r.cleanup, CleanupKind::Orphan);
        assert_eq!(removal_message("tank/a", &r), "orphan, box keeps tank/a");

        let observe = one(dataset(
            "a",
            None,
            "  deletionPolicy: Delete\n  managementPolicies: [Observe]\n",
        ));
        let r = removal_for(&observe, Some(&on_box)).unwrap();
        assert_eq!(r.cleanup, CleanupKind::Orphan);

        let service = one(
            "apiVersion: system.truenas.vcc.sh/v1alpha1\nkind: SystemService\nmetadata:\n  name: ssh\nspec:\n  deletionPolicy: Delete\n  forProvider:\n    service: ssh\n    enable: true\n    running: true\n  providerConfigRef:\n    name: nas\n"
                .to_owned(),
        );
        let r = removal_for(&service, Some(&json!({"service": "ssh"}))).unwrap();
        assert_eq!(r.cleanup, CleanupKind::Orphan);
        assert!(r.no_delete_method);
        assert_eq!(
            removal_message("ssh", &r),
            "box keeps ssh: the kind cannot be deleted"
        );
        assert!(
            !removal_for(&destroy, Some(&on_box))
                .unwrap()
                .no_delete_method
        );

        for m in [&destroy, &service] {
            let r = removal_for(m, None).unwrap();
            assert_eq!(r.cleanup, CleanupKind::Gone);
            assert_eq!(removal_message("x", &r), "nothing on the box");
        }
    }

    #[test]
    fn a_gone_removal_does_not_read_the_manifest() {
        let mut bad = one(dataset("a", None, ""));
        bad.value["spec"]["deletionPolicy"] = json!("Sometimes");
        assert_eq!(removal_for(&bad, None).unwrap().cleanup, CleanupKind::Gone);
        assert!(removal_for(&bad, Some(&json!({"name": "tank/a"}))).is_err());
    }

    #[tokio::test]
    async fn resolver_answers_known_only_and_explains_the_rest() {
        let mut r = ManifestResolver::new();
        r.set(
            RefKind::Dataset,
            "known",
            Resolution::Known("tank/known".into()),
        );
        r.set(RefKind::Dataset, "new", Resolution::Create);
        r.set(RefKind::Dataset, "stuck", Resolution::Blocked);
        assert_eq!(
            r.external_name(RefKind::Dataset, "known").await.unwrap(),
            Some("tank/known".to_owned())
        );
        for name in ["new", "stuck", "nowhere"] {
            assert_eq!(r.external_name(RefKind::Dataset, name).await.unwrap(), None);
        }
        assert_eq!(r.why(RefKind::Dataset, "new"), "created above");
        assert_eq!(r.why(RefKind::Dataset, "stuck"), "blocked above");
        assert_eq!(r.why(RefKind::Dataset, "nowhere"), "not in DIR");
        // Same name, other kind: unknown.
        assert_eq!(
            r.external_name(RefKind::Group, "known").await.unwrap(),
            None
        );
    }

    fn row(action: Action, message: &str) -> Row {
        Row {
            kind: "Dataset".into(),
            namespace: "ns".into(),
            name: "a".into(),
            action,
            message: message.into(),
            fields: vec![],
            not_compared: vec![],
            removal: None,
            values: vec![],
            role_denied: false,
        }
    }

    #[test]
    fn has_work_ignores_in_sync_and_paused_rows() {
        let quiet = Plan::new(vec![row(Action::InSync, ""), row(Action::Paused, "")]);
        assert!(!quiet.has_work());
        let busy = Plan::new(vec![row(Action::InSync, ""), row(Action::Create, "")]);
        assert!(busy.has_work());
        assert_eq!(busy.summary.create, 1);
        assert_eq!(busy.summary.in_sync, 1);
        assert_eq!(row(Action::Drift, "").symbol(), '~');
        assert_eq!(row(Action::Removed, "").symbol(), '-');
        let mut denied_row = row(Action::Error, "x");
        denied_row.role_denied = true;
        let denied = Plan::new(vec![denied_row]);
        assert!(denied.all_role_denied());
        assert!(!Plan::new(vec![row(Action::Error, "x")]).all_role_denied());
        assert!(!Plan::new(vec![]).all_role_denied());
        assert!(!busy.all_role_denied());
    }
}
