//! What the operator would do on its next reconcile, for `truenasctl diff`.
//!
//! The plan types, the reference ordering of a set of manifests, the stand-in reference
//! resolver and the removal decision are pure; [`plan`] runs them against the box, reading
//! only.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use kube::{Resource, ResourceExt};
use serde::Serialize;
use serde_json::Value;

use crate::{
    annotations,
    crd::Managed,
    external::{External, ExternalContext},
    kind::{Identity, Kind},
    kinds::RefKind,
    manifests::{self, Manifest, Set},
    reconcile::{
        self, Cleanup, Step, cleanup_decision, conflict, observe_only_check, singleton_name,
        summarize,
    },
    refs::{self, holding_references, references, resolve_refs},
    secrets::{redact, strip_secret_refs},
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
    #[error("ProviderConfigs in the input: {}", list(.0))]
    Providers(BTreeSet<String>),
    /// The chosen ProviderConfig is none of the input's, or a bare name in several namespaces.
    #[error(
        "{}; the input names: {}",
        if *ambiguous {
            format!("ProviderConfig {given} is in several namespaces, pass namespace/name")
        } else {
            format!("no resource names ProviderConfig {given}")
        },
        list(found)
    )]
    ProviderChoice {
        given: String,
        ambiguous: bool,
        found: BTreeSet<String>,
    },
    #[error(transparent)]
    Operator(#[from] crate::Error),
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
}

fn list(keys: &BTreeSet<String>) -> String {
    if keys.is_empty() {
        return "none".to_owned();
    }
    keys.iter().cloned().collect::<Vec<_>>().join(", ")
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
    /// No lookup is possible: no external-name annotation and nothing to match by.
    Undecidable,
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
    /// Paused: the operator returns before cleanup, so the resource sticks on its finalizer.
    Stuck,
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
    /// The object could not be looked up (no external-name annotation in git and nothing to
    /// match it by): the outcome is the one that applies if it exists.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
    /// Resources still in the input that hold a reference to this one, as `Kind name`: the
    /// operator would keep it Terminating (`DependentsExist`) and destroy nothing until they
    /// are removed too. Only ever set on a [`CleanupKind::Destroy`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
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
    /// The row's resource was looked up on the box (whatever the answer); not part of the
    /// output.
    #[serde(skip)]
    pub reached_box: bool,
}

impl Row {
    pub fn symbol(&self) -> char {
        match self.action {
            Action::Create => '+',
            Action::Update | Action::Drift => '~',
            Action::InSync => '=',
            Action::Missing | Action::Error => '!',
            Action::Waiting | Action::Undecidable => '?',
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
    pub undecidable: usize,
    pub paused: usize,
    pub removed: usize,
    /// Removals that destroy the box object as soon as the resource is deleted.
    pub destroy: usize,
    /// Destroys that wait for resources still in the input that reference the removed one.
    pub blocked: usize,
    /// Removals that would stick on their finalizer: refused, or paused.
    pub refused: usize,
    pub in_sync: usize,
    /// [`Action::Error`] rows; `failed` in the text summary.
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
                Action::Undecidable => s.undecidable += 1,
                Action::Paused => s.paused += 1,
                Action::Error => s.errors += 1,
                Action::Removed => {
                    s.removed += 1;
                    match r
                        .removal
                        .as_ref()
                        .map(|r| (r.cleanup, r.blocked_by.is_empty()))
                    {
                        Some((CleanupKind::Destroy, true)) => s.destroy += 1,
                        Some((CleanupKind::Destroy, false)) => s.blocked += 1,
                        Some((CleanupKind::Refused | CleanupKind::Stuck, _)) => s.refused += 1,
                        Some((CleanupKind::Orphan | CleanupKind::Gone, _)) | None => {}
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

    /// Whether every row that reached the box failed because the API key's roles forbid the
    /// call, and at least one did. Rows that never asked the box (waiting, undecidable, a check
    /// made before any call) do not count either way.
    pub fn all_role_denied(&self) -> bool {
        self.rows.iter().any(|r| r.role_denied)
            && self
                .rows
                .iter()
                .filter(|r| r.reached_box)
                .all(|r| r.role_denied)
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

/// The references of `m` that keep their target from being deleted on the box.
fn holding_references_of(m: &Manifest) -> Vec<(RefKind, String)> {
    let for_provider = m.value.pointer("/spec/forProvider").unwrap_or(&Value::Null);
    macro_rules! dispatch {
        ($k:ident) => {
            if m.kind == <$k as Resource>::kind(&()) {
                return holding_references::<$k>(for_provider);
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    Vec::new()
}

/// The resources of `current` that hold a reference to the removed `m`, as `Kind name` in
/// input order: the operator's rule for `DependentsExist`, applied to the manifests. A referrer
/// removed along with `m` is not in `current` and does not count; the operator orders the two.
pub fn blocked_by(current: &Set, m: &Manifest) -> Vec<String> {
    let Ok(kind) = m.kind.parse::<RefKind>() else {
        return Vec::new();
    };
    current
        .items
        .iter()
        .filter(|r| r.namespace == m.namespace)
        .filter(|r| {
            holding_references_of(r)
                .iter()
                .any(|(k, name)| *k == kind && *name == m.name)
        })
        .map(|r| format!("{} {}", r.kind, r.name))
        .collect()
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

/// What the operator would do on the box if `m` were deleted from the cluster. A paused `m`
/// is stuck whatever the box holds.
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
    if is_paused(m) {
        return Ok(stuck::<K>());
    }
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
        unverified: false,
        blocked_by: Vec::new(),
    }
}

/// The removal of a paused resource: cleanup never runs.
fn stuck<K: Kind>() -> Removal {
    Removal {
        cleanup: CleanupKind::Stuck,
        ..gone::<K>()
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
        unverified: false,
        blocked_by: Vec::new(),
    })
}

/// The row message for a removal (the CLI prefixes `removed: `).
pub fn removal_message(external: &str, r: &Removal) -> String {
    let message = cleanup_message(external, r);
    if r.unverified {
        format!(
            "if the object exists on the box: {message}; git lacks the external-name annotation"
        )
    } else {
        message
    }
}

fn cleanup_message(external: &str, r: &Removal) -> String {
    match r.cleanup {
        CleanupKind::Gone => "nothing on the box".to_owned(),
        CleanupKind::Stuck => {
            "paused: cleanup would not run; the resource would stick, nothing destroyed".to_owned()
        }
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
            if !r.blocked_by.is_empty() {
                s.push_str(&format!(
                    ", blocked by {} (still in the directory)",
                    summarize(&r.blocked_by)
                ));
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

// ---------------------------------------------------------------------------------------------
// Planning against the box
// ---------------------------------------------------------------------------------------------

/// How [`plan`] runs.
#[derive(Debug, Clone)]
pub struct Options {
    /// The ProviderConfig whose resources are planned, `namespace/name` or a bare name that is
    /// in one namespace only; required when the input names several.
    pub provider_config: Option<String>,
    /// Box lookups in flight at once within one dependency level.
    pub concurrency: usize,
    /// Add the box value and the desired value of every differing field to the row.
    pub verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            provider_config: None,
            concurrency: 8,
            verbose: false,
        }
    }
}

/// A set in dependency levels, as [`order`] gives them.
struct Ordered {
    set: Set,
    levels: Vec<Vec<usize>>,
}

impl Ordered {
    fn new(set: Set) -> Result<Self, Error> {
        let levels = order(&set)?;
        Ok(Self { set, levels })
    }
}

/// The input, checked without the box: the chosen ProviderConfig's resources, and the removed
/// ones, each in dependency order.
pub struct Prepared {
    current: Ordered,
    removed: Option<Ordered>,
}

impl Prepared {
    /// The resources planned for the next reconcile.
    pub fn resources(&self) -> usize {
        self.current.set.items.len()
    }

    /// With a base, the resources it has that the input no longer has.
    pub fn removed(&self) -> Option<usize> {
        self.removed.as_ref().map(|r| r.set.items.len())
    }
}

/// Everything [`plan`] can check before the box is contacted: the ProviderConfig choice
/// ([`Error::Providers`], [`Error::ProviderChoice`]) and the reference order of `current` and
/// of the resources of `base` that `current` no longer has ([`Error::Cycle`]).
pub fn prepare(current: Set, base: Option<Set>, options: &Options) -> Result<Prepared, Error> {
    let (current, base) = select_provider(current, base, options)?;
    let removed = base
        .map(|base| {
            let items = base
                .items
                .into_iter()
                .filter(|m| current.get(m.kind, &m.namespace, &m.name).is_none())
                .collect();
            Ordered::new(Set { items })
        })
        .transpose()?;
    Ok(Prepared {
        current: Ordered::new(current)?,
        removed,
    })
}

/// What the operator would do on its next reconcile of every prepared resource, and, with a
/// base, what its cleanup would do for every resource of the base the input no longer has.
///
/// Reads the box only. A per-resource failure is an [`Action::Error`] row; only a transport
/// failure (the connection, TLS, the key, the API version) ends the run, as
/// [`Error::Operator`].
pub async fn plan(
    prepared: Prepared,
    cx: &ExternalContext,
    options: &Options,
) -> Result<Plan, Error> {
    let Prepared { current, removed } = prepared;
    let mut resolvers = HashMap::new();
    let mut rows = plan_set(&current, Pass::Current, &mut resolvers, cx, options).await?;
    if let Some(removed) = removed {
        let pass = Pass::Removed {
            current: &current.set,
        };
        rows.extend(plan_set(&removed, pass, &mut resolvers, cx, options).await?);
    }
    Ok(Plan::new(rows))
}

/// The resources of the chosen ProviderConfig. Without a choice the input (base included: its
/// removals are planned against the same box) must name one ProviderConfig at most. A choice
/// is `namespace/name`, or a bare name that matches one ProviderConfig of the input.
fn select_provider(
    mut current: Set,
    mut base: Option<Set>,
    options: &Options,
) -> Result<(Set, Option<Set>), Error> {
    let mut found = current.provider_configs();
    if let Some(base) = &base {
        found.extend(base.provider_configs());
    }
    let Some(given) = &options.provider_config else {
        if found.len() > 1 {
            return Err(Error::Providers(found));
        }
        return Ok((current, base));
    };
    let matches: Vec<&String> = found
        .iter()
        .filter(|key| {
            *key == given
                || (!given.contains('/')
                    && key.split_once('/').is_some_and(|(_, name)| name == given))
        })
        .collect();
    let [key] = matches[..] else {
        return Err(Error::ProviderChoice {
            given: given.clone(),
            ambiguous: matches.len() > 1,
            found,
        });
    };
    current.retain_provider(key);
    if let Some(base) = &mut base {
        base.retain_provider(key);
    }
    Ok((current, base))
}

/// Which question a row answers: the next reconcile, or the cleanup after a removal.
#[derive(Clone, Copy)]
enum Pass<'a> {
    Current,
    /// `current` is the input the resource was removed from: what still references it there
    /// holds its destroy back.
    Removed {
        current: &'a Set,
    },
}

/// A row, and what references to its resource resolve to from now on (`None`: unknown).
struct Planned {
    row: Row,
    resolution: Option<Resolution>,
}

/// Every resource of `set` in dependency order: a level at a time, up to
/// `options.concurrency` resources of a level at once, each level's resolutions recorded
/// before the next level starts. Rows come out level by level, within a level in kind order,
/// then namespace, then name.
async fn plan_set(
    ordered: &Ordered,
    pass: Pass<'_>,
    resolvers: &mut HashMap<String, ManifestResolver>,
    cx: &ExternalContext,
    options: &Options,
) -> Result<Vec<Row>, Error> {
    let set = &ordered.set;
    let none = ManifestResolver::new();
    let mut rows = Vec::with_capacity(set.items.len());
    for level in &ordered.levels {
        let mut level = level.clone();
        level.sort_by(|&a, &b| {
            let (a, b) = (&set.items[a], &set.items[b]);
            (kind_rank(a.kind), &a.namespace, &a.name).cmp(&(
                kind_rank(b.kind),
                &b.namespace,
                &b.name,
            ))
        });
        let shared = &*resolvers;
        let mut planned: Vec<(usize, Result<Planned, crate::Error>)> =
            stream::iter(level.iter().copied().enumerate())
                .map(|(position, i)| {
                    let m = &set.items[i];
                    let resolver = shared.get(&m.namespace).unwrap_or(&none);
                    async move {
                        (
                            position,
                            plan_one(m, set, pass, resolver, cx, options).await,
                        )
                    }
                })
                .buffer_unordered(options.concurrency.max(1))
                .collect()
                .await;
        planned.sort_by_key(|(position, _)| *position);
        for (position, result) in planned {
            let Planned { row, resolution } = result?;
            let m = &set.items[level[position]];
            if let (Some(resolution), Ok(kind)) = (resolution, m.kind.parse::<RefKind>()) {
                resolvers
                    .entry(m.namespace.clone())
                    .or_default()
                    .set(kind, &m.name, resolution);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

/// The position of a kind in `for_each_kind!`, the order rows of one level are listed in.
fn kind_rank(kind: &str) -> usize {
    let mut rank = 0;
    macro_rules! dispatch {
        ($k:ident) => {
            if kind == <$k as Resource>::kind(&()) {
                return rank;
            }
            rank += 1;
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    rank
}

/// [`row_for`] or [`removed_row_for`] for `m`'s kind.
fn plan_one<'a>(
    m: &'a Manifest,
    set: &'a Set,
    pass: Pass<'a>,
    resolver: &'a ManifestResolver,
    cx: &'a ExternalContext,
    options: &'a Options,
) -> BoxFuture<'a, Result<Planned, crate::Error>> {
    macro_rules! dispatch {
        ($k:ident) => {
            if m.kind == <$k as Resource>::kind(&()) {
                return match pass {
                    Pass::Current => row_for::<$k>(m, set, resolver, cx, options).boxed(),
                    Pass::Removed { current } => {
                        removed_row_for::<$k>(m, current, resolver, cx).boxed()
                    }
                };
            }
        };
    }
    {
        use crate::kinds::*;
        for_each_kind!(dispatch);
    }
    let row = error_row(
        m,
        &crate::Error::Invalid(format!("unknown kind {}", m.kind)),
        false,
    );
    async move {
        Ok(Planned {
            row,
            resolution: None,
        })
    }
    .boxed()
}

/// The next reconcile of `m`, as the operator's apply would decide it. `Err` only for a
/// transport failure.
async fn row_for<K: External>(
    m: &Manifest,
    set: &Set,
    resolver: &ManifestResolver,
    cx: &ExternalContext,
    options: &Options,
) -> Result<Planned, crate::Error> {
    let failed = |e: &crate::Error, reached_box| Planned {
        row: error_row(m, e, reached_box),
        resolution: Some(Resolution::Blocked),
    };
    let obj: K = match serde_json::from_value(m.value.clone()) {
        Ok(obj) => obj,
        Err(e) => return Ok(failed(&crate::Error::Serde(e), false)),
    };
    let paused = is_paused(m);
    // What the operator refuses before reading anything; a paused resource is never applied.
    if !paused {
        let policies = obj.management_policies();
        if let Err(e) = observe_only_check::<K>(policies) {
            return Ok(failed(&e, false));
        }
        if matches!(K::IDENTITY, Identity::Singleton) {
            let siblings = set
                .items
                .iter()
                .filter(|s| s.kind == m.kind)
                .filter_map(|s| serde_json::from_value::<K>(s.value.clone()).ok())
                .map(Arc::new);
            if let Some(other) = conflict(siblings, &obj) {
                return Ok(failed(&crate::Error::Conflict { other }, false));
            }
        }
    }

    let Desired {
        desired,
        not_compared,
    } = match desired_of(&obj, resolver).await {
        Ok(desired) => desired,
        Err(crate::Error::UnresolvedRef { kind, name }) => {
            let waits = format!("waits on {kind} {name} ({})", resolver.why(kind, &name));
            let (action, message) = if paused {
                (Action::Paused, format!("paused; {waits}"))
            } else {
                (Action::Waiting, waits)
            };
            return Ok(Planned {
                row: new_row(m, action, message),
                resolution: Some(Resolution::Blocked),
            });
        }
        Err(e) => return Ok(failed(&e, false)),
    };
    let Found {
        external,
        observed,
        unfindable,
    } = match look_up(&obj, &desired, cx).await {
        Ok(found) => found,
        Err(e) if is_transport(&e) => return Err(e),
        Err(e) => return Ok(failed(&e, true)),
    };
    // Without an id or anything to match by, the box cannot say whether the object exists:
    // the operator, which keeps the id in the resource's status, may well know it.
    if let Some(why) = unfindable {
        let (action, message) = if paused {
            (Action::Paused, format!("paused; {why}"))
        } else {
            (Action::Undecidable, why)
        };
        let mut row = new_row(m, action, message);
        row.not_compared = not_compared;
        return Ok(Planned {
            row,
            resolution: Some(Resolution::Blocked),
        });
    }

    let drift = observed
        .as_ref()
        .map(|current| K::drift(&desired, current))
        .unwrap_or_default();
    let mut resolution = match (&observed, &external) {
        (Some(_), Some(id)) => Resolution::Known(id.clone()),
        _ => Resolution::Blocked,
    };
    let (action, message, fields) = if paused {
        let message = match &observed {
            None => "paused; not on the box".to_owned(),
            Some(_) if drift.is_empty() => "paused; in sync".to_owned(),
            Some(_) => format!("paused; the box differs at {}", summarize(&drift)),
        };
        (Action::Paused, message, drift)
    } else {
        let step = reconcile::plan(
            observed.as_ref(),
            &desired,
            external.as_deref(),
            obj.management_policies(),
            K::METHODS.create.is_some(),
            drift,
        );
        match step {
            Ok(Step::Create) => {
                resolution = Resolution::Create;
                (Action::Create, "create".to_owned(), Vec::new())
            }
            Ok(Step::Missing { why }) => (Action::Missing, why, Vec::new()),
            Ok(Step::InSync) => (Action::InSync, "in sync".to_owned(), Vec::new()),
            Ok(Step::Update { drift, .. }) => {
                let message = format!("update: {}", summarize(&drift));
                (Action::Update, message, drift)
            }
            Ok(Step::Drift { drift }) => {
                let message = format!("drift at {}; policy forbids update", summarize(&drift));
                (Action::Drift, message, drift)
            }
            Err(e) => return Ok(failed(&e, true)),
        }
    };
    let values = if options.verbose {
        field_values::<K>(&fields, &desired, observed.as_ref())
    } else {
        Vec::new()
    };
    let mut row = new_row(m, action, message);
    row.fields = fields;
    row.not_compared = not_compared;
    row.values = values;
    row.reached_box = true;
    Ok(Planned {
        row,
        resolution: Some(resolution),
    })
}

/// What the operator's cleanup would do with `m`'s box object once `m` leaves the cluster.
/// `Err` only for a transport failure.
async fn removed_row_for<K: External>(
    m: &Manifest,
    current: &Set,
    resolver: &ManifestResolver,
    cx: &ExternalContext,
) -> Result<Planned, crate::Error> {
    let failed = |row| Planned {
        row,
        resolution: None,
    };
    let obj: K = match serde_json::from_value(m.value.clone()) {
        Ok(obj) => obj,
        Err(e) => return Ok(failed(error_row(m, &crate::Error::Serde(e), false))),
    };
    // The operator returns before cleanup for a paused resource: the box is not asked.
    if is_paused(m) {
        let removal = stuck::<K>();
        let mut row = new_row(m, Action::Removed, removal_message(&m.name, &removal));
        row.removal = Some(removal);
        let resolution = obj
            .annotations()
            .get(annotations::EXTERNAL_NAME)
            .cloned()
            .or_else(singleton_name::<K>)
            .map_or(Resolution::Blocked, Resolution::Known);
        return Ok(Planned {
            row,
            resolution: Some(resolution),
        });
    }
    let desired = match desired_of(&obj, resolver).await {
        Ok(desired) => desired.desired,
        Err(crate::Error::UnresolvedRef { kind, name }) => {
            let message = format!(
                "cannot be looked up: waits on {kind} {name} ({})",
                resolver.why(kind, &name)
            );
            return Ok(failed(new_row(m, Action::Error, message)));
        }
        Err(e) => return Ok(failed(error_row(m, &e, false))),
    };
    let looked = match look_up(&obj, &desired, cx).await {
        Ok(found) => found,
        Err(e) if is_transport(&e) => return Err(e),
        Err(e) => return Ok(failed(error_row(m, &e, true))),
    };
    let reached_box = looked.unfindable.is_none();
    // `nothing on the box` only when the box was asked; otherwise the outcome if it exists.
    let removal = match (&looked.observed, &looked.unfindable) {
        (None, None) => gone::<K>(),
        (Some(_), _) | (None, Some(_)) => match removal_decision(&obj) {
            Ok(removal) => Removal {
                unverified: looked.unfindable.is_some(),
                // Only a destroy calls the box, so only a destroy waits for dependents.
                blocked_by: match removal.cleanup {
                    CleanupKind::Destroy => blocked_by(current, m),
                    CleanupKind::Orphan
                    | CleanupKind::Refused
                    | CleanupKind::Stuck
                    | CleanupKind::Gone => Vec::new(),
                },
                ..removal
            },
            Err(e) => {
                let mut row = new_row(m, Action::Error, e.to_string());
                row.reached_box = reached_box;
                return Ok(failed(row));
            }
        },
    };
    // A box id that is a number says nothing to a reader; the resource name does.
    let object = match (K::IDENTITY, &looked.external) {
        (Identity::Integer { .. }, _) | (_, None) => m.name.clone(),
        (_, Some(id)) => id.clone(),
    };
    let mut row = new_row(m, Action::Removed, removal_message(&object, &removal));
    row.removal = Some(removal);
    row.reached_box = reached_box;
    let resolution = looked
        .observed
        .is_some()
        .then_some(looked.external)
        .flatten()
        .map(Resolution::Known);
    Ok(Planned { row, resolution })
}

/// The desired state, as the operator's apply builds it.
struct Desired {
    /// `forProvider` with references resolved and secret references removed.
    desired: Value,
    /// Pointers of the fields the removed secret references would fill.
    not_compared: Vec<String>,
}

/// `forProvider` with references resolved through `resolver` and secret references stripped
/// (the CLI has no Secret values). Never asks the box.
async fn desired_of<K: External>(
    obj: &K,
    resolver: &ManifestResolver,
) -> Result<Desired, crate::Error> {
    let mut desired = serde_json::to_value(obj.for_provider())?;
    resolve_refs::<K>(&mut desired, resolver).await?;
    let not_compared = strip_secret_refs(&mut desired)?;
    Ok(Desired {
        desired,
        not_compared,
    })
}

/// The box object, as the operator's apply finds it.
struct Found {
    external: Option<String>,
    observed: Option<Value>,
    /// Why the box could not be asked: no external name and nothing to match by.
    unfindable: Option<String>,
}

/// The box object for `desired`: by the external-name annotation (status is not available
/// offline) or a singleton's service name, else by the kind's `MATCH_BY` fields. Without
/// either, the box is not asked and [`Found::unfindable`] says why.
async fn look_up<K: External>(
    obj: &K,
    desired: &Value,
    cx: &ExternalContext,
) -> Result<Found, crate::Error> {
    let mut external = obj
        .annotations()
        .get(annotations::EXTERNAL_NAME)
        .cloned()
        .or_else(singleton_name::<K>);
    let unfindable = match &external {
        Some(_) => None,
        None => unmatched::<K>(desired),
    };
    let mut observed = match &external {
        Some(id) => K::observe(cx, id).await?,
        None => None,
    };
    if observed.is_none()
        && external.is_none()
        && unfindable.is_none()
        && let Some(found) = K::find(cx, desired).await?
    {
        external = K::external_name_of(&found);
        if external.is_some() {
            observed = Some(found);
        }
    }
    Ok(Found {
        external,
        observed,
        unfindable,
    })
}

/// Why `find` cannot look `desired` up, if it cannot: the kind has no match fields, or
/// `desired` leaves one unset (`find` then answers "none" without asking the box).
fn unmatched<K: Kind>(desired: &Value) -> Option<String> {
    if K::MATCH_BY.is_empty() {
        return Some("no external-name annotation in git and the kind has no match fields".into());
    }
    let unset: Vec<&str> = K::MATCH_BY
        .iter()
        .copied()
        .filter(|f| desired.get(*f).is_none_or(Value::is_null))
        .collect();
    (!unset.is_empty()).then(|| {
        format!(
            "no external-name annotation in git and the match field {} is not set",
            unset.join(", ")
        )
    })
}

/// The box value and the desired value at each pointer, the box's secrets redacted.
fn field_values<K: Kind>(
    fields: &[String],
    desired: &Value,
    observed: Option<&Value>,
) -> Vec<FieldValue> {
    let mut observed = observed.cloned().unwrap_or(Value::Null);
    redact(&mut observed, K::SECRET_ENTRY);
    redact(&mut observed, K::SECRET_BODY);
    let at = |v: &Value, p: &str| v.pointer(p).cloned().unwrap_or(Value::Null);
    fields
        .iter()
        .map(|p| FieldValue {
            pointer: p.clone(),
            observed: at(&observed, p),
            desired: at(desired, p),
        })
        .collect()
}

fn new_row(m: &Manifest, action: Action, message: impl Into<String>) -> Row {
    Row {
        kind: m.kind.to_owned(),
        namespace: m.namespace.clone(),
        name: m.name.clone(),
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

/// An error row; `reached_box`: the box answered with the error (or after it, a local check
/// failed), as opposed to a check made before any box call.
fn error_row(m: &Manifest, e: &crate::Error, reached_box: bool) -> Row {
    let mut row = new_row(m, Action::Error, e.to_string());
    row.reached_box = reached_box;
    row.role_denied = matches!(
        e,
        crate::Error::Role { .. } | crate::Error::Api(truenas_api::Error::RoleDenied { .. })
    );
    row
}

/// The box cannot be reached or will not talk to this client: no row can be planned.
fn is_transport(e: &crate::Error) -> bool {
    use truenas_api::Error as E;
    matches!(
        e,
        crate::Error::Api(
            E::Transport(_)
                | E::Tls(_)
                | E::Disconnected { .. }
                | E::NotConnected { .. }
                | E::Closed { .. }
                | E::Timeout { .. }
                | E::ApiVersionUnsupported { .. }
                | E::AuthFailed
        )
    )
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

        let paused = one(dataset(
            "a",
            None,
            "  deletionPolicy: Delete\n  managementPolicies: []\n",
        ));
        for observed in [Some(&on_box), None] {
            let r = removal_for(&paused, observed).unwrap();
            assert_eq!(r.cleanup, CleanupKind::Stuck);
        }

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
            reached_box: false,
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
        assert!(!busy.all_role_denied());
    }

    #[test]
    fn all_role_denied_looks_only_at_rows_that_reached_the_box() {
        let denied = || {
            let mut r = row(Action::Error, "Not authorized");
            r.role_denied = true;
            r.reached_box = true;
            r
        };
        let reached = |action| {
            let mut r = row(action, "");
            r.reached_box = true;
            r
        };
        let local_error = row(Action::Error, "observe-only");
        assert!(Plan::new(vec![denied()]).all_role_denied());
        assert!(
            Plan::new(vec![
                denied(),
                row(Action::Waiting, "waits on Dataset a (blocked above)"),
                row(Action::Undecidable, "no external-name annotation"),
                local_error,
            ])
            .all_role_denied()
        );
        assert!(!Plan::new(vec![denied(), reached(Action::InSync)]).all_role_denied());
        assert!(!Plan::new(vec![denied(), reached(Action::Error)]).all_role_denied());
        assert!(!Plan::new(vec![row(Action::Error, "x")]).all_role_denied());
        assert!(!Plan::new(vec![row(Action::Waiting, "")]).all_role_denied());
        assert!(!Plan::new(vec![]).all_role_denied());
    }
}

#[cfg(test)]
mod plan_tests {
    use std::time::Duration;

    use serde_json::json;
    use truenas_api::{Client, Credentials, Endpoint, ReconnectConfig, secret::Secret};
    use truenas_mock::{MockBox, Reply, TEST_KEY};

    use super::*;
    use crate::{external::ExternalContext, kind::Kind, kinds::*};

    /// Every kind's read method answers with nothing.
    fn empty_box(m: &MockBox) {
        macro_rules! register {
            ($k:ident) => {
                m.on(<$k as Kind>::METHODS.read.name, |_| Reply::ok(json!([])));
            };
        }
        for_each_kind!(register);
        m.on("system.version", |_| Reply::ok(json!("TrueNAS-25.10.5")));
        m.on("system.info", |_| {
            Reply::ok(json!({"hostname": "nas.example.test"}))
        });
    }

    /// A query method over `entries`: the entries matching every `[field, "=", value]` filter.
    fn table(m: &MockBox, method: &str, entries: Value) {
        m.on(method, move |params| {
            let filters = params
                .first()
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let rows: Vec<Value> = entries
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| {
                    filters
                        .iter()
                        .all(|f| f[1] == json!("=") && e.get(f[0].as_str().unwrap()) == Some(&f[2]))
                })
                .cloned()
                .collect();
            Reply::ok(Value::Array(rows))
        });
    }

    fn compression(v: &str) -> Value {
        json!({"parsed": v, "value": v, "rawvalue": v.to_lowercase(), "source": "LOCAL"})
    }

    fn box_dataset(name: &str) -> Value {
        json!({"id": name, "name": name, "type": "FILESYSTEM", "user_properties": {},
               "compression": compression("LZ4")})
    }

    async fn connect(m: &MockBox) -> ExternalContext {
        let client = Client::builder(
            Endpoint::parse(&m.url()).unwrap(),
            Credentials {
                username: "admin".into(),
                api_key: Secret::new(TEST_KEY),
            },
        )
        .call_timeout(Duration::from_millis(500))
        .reconnect(ReconnectConfig {
            initial: Duration::from_secs(30),
            max: Duration::from_secs(30),
            give_up_after: None,
        })
        .connect()
        .await
        .unwrap();
        ExternalContext::new(client)
    }

    fn load(text: &str) -> Set {
        manifests::load_stream(text, "t.yaml", Some("ns")).unwrap()
    }

    async fn try_plan(
        m: &MockBox,
        current: &str,
        base: Option<&str>,
        opts: Options,
    ) -> Result<Plan, Error> {
        let cx = connect(m).await;
        let prepared = prepare(load(current), base.map(load), &opts)?;
        plan(prepared, &cx, &opts).await
    }

    #[test]
    fn prepare_refuses_without_the_box() {
        let several = [
            dataset("one", "    name: tank/one\n", "").replace("name: nas", "name: a"),
            dataset("two", "    name: tank/two\n", "").replace("name: nas", "name: b"),
        ]
        .concat();
        assert!(matches!(
            prepare(load(&several), None, &Options::default()),
            Err(Error::Providers(_))
        ));
        let cycle = [
            dataset("a", "    name: a\n    parentRef:\n      name: b\n", ""),
            dataset("b", "    name: b\n    parentRef:\n      name: a\n", ""),
        ]
        .concat();
        assert!(matches!(
            prepare(load(&cycle), None, &Options::default()),
            Err(Error::Cycle(_))
        ));
        // A cycle among the removed resources is found offline too.
        assert!(matches!(
            prepare(load(""), Some(load(&cycle)), &Options::default()),
            Err(Error::Cycle(_))
        ));
        let prepared = prepare(load(&cycle[..0]), None, &Options::default()).unwrap();
        assert_eq!((prepared.resources(), prepared.removed()), (0, None));
    }

    async fn plan_text(m: &MockBox, current: &str, base: Option<&str>, opts: Options) -> Plan {
        try_plan(m, current, base, opts).await.unwrap()
    }

    fn doc(kind: &str, group: &str, name: &str, spec: &str) -> String {
        format!(
            "---\napiVersion: {group}.truenas.vcc.sh/v1alpha1\nkind: {kind}\nmetadata:\n  name: {name}\nspec:\n  providerConfigRef:\n    name: nas\n{spec}"
        )
    }

    fn dataset(name: &str, for_provider: &str, extra: &str) -> String {
        doc(
            "Dataset",
            "storage",
            name,
            &format!("  forProvider:\n{for_provider}{extra}"),
        )
    }

    fn ssh(name: &str) -> String {
        doc(
            "SshSettings",
            "system",
            name,
            "  forProvider:\n    tcpport: 22\n",
        )
    }

    fn snapshot_task(name: &str, dataset: &str) -> String {
        doc(
            "SnapshotTask",
            "storage",
            name,
            &format!(
                "  forProvider:\n    naming_schema: auto-%Y\n    datasetRef:\n      name: {dataset}\n"
            ),
        )
    }

    fn user(spec: &str) -> String {
        doc(
            "User",
            "accounts",
            "alice",
            &format!("  forProvider:\n    username: alice\n    full_name: Alice\n{spec}"),
        )
    }

    fn row<'p>(plan: &'p Plan, namespace: &str, name: &str) -> &'p Row {
        plan.rows
            .iter()
            .find(|r| r.namespace == namespace && r.name == name)
            .unwrap_or_else(|| panic!("no row {namespace}/{name} in {plan:#?}"))
    }

    fn no_writes(m: &MockBox) {
        for r in m.received() {
            let method = r.method.as_str();
            assert!(
                !(method.ends_with(".create")
                    || method.ends_with(".update")
                    || method.ends_with(".delete")),
                "the plan wrote: {method}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn create_update_in_sync_and_drift_rows() {
        let m = MockBox::start().await;
        empty_box(&m);
        let mut media = box_dataset("tank/media");
        media["comments"] = json!("films");
        table(
            &m,
            "pool.dataset.query",
            json!([media, box_dataset("tank/films")]),
        );
        m.on("ssh.config", |_| {
            Reply::ok(json!({"id": 1, "tcpport": 22, "passwordauth": false}))
        });
        let text = [
            ssh("ssh"),
            dataset("media", "    name: tank/media\n    compression: ZSTD\n", ""),
            dataset("backups", "    name: tank/backups\n", ""),
            dataset(
                "films",
                "    name: tank/films\n    compression: ZSTD\n",
                "  managementPolicies: [Observe]\n",
            ),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let order: Vec<(&str, &str)> = plan
            .rows
            .iter()
            .map(|r| (r.namespace.as_str(), r.name.as_str()))
            .collect();
        assert_eq!(
            order,
            [
                ("ns", "backups"),
                ("ns", "films"),
                ("ns", "media"),
                ("ns", "ssh")
            ]
        );

        let create = row(&plan, "ns", "backups");
        assert_eq!(create.action, Action::Create);
        assert_eq!(create.message, "create");

        let update = row(&plan, "ns", "media");
        assert_eq!(update.action, Action::Update);
        assert_eq!(update.fields, ["/compression"]);
        assert_eq!(update.message, "update: /compression");
        assert!(update.values.is_empty(), "values only with verbose");

        let drift = row(&plan, "ns", "films");
        assert_eq!(drift.action, Action::Drift);
        assert_eq!(drift.fields, ["/compression"]);
        assert_eq!(
            drift.message,
            "drift at /compression; policy forbids update"
        );

        let in_sync = row(&plan, "ns", "ssh");
        assert_eq!(in_sync.action, Action::InSync);
        assert_eq!(in_sync.message, "in sync");

        assert_eq!(
            plan.summary,
            Summary {
                create: 1,
                update: 1,
                drift: 1,
                in_sync: 1,
                ..Summary::default()
            }
        );
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn waiting_rows_follow_their_targets() {
        let m = MockBox::start().await;
        empty_box(&m);
        let text = [
            snapshot_task("hourly", "backups"),
            snapshot_task("daily", "nowhere"),
            snapshot_task("weekly", "archive"),
            dataset("backups", "    name: tank/backups\n", ""),
            // Not on the box and may not be created: missing, so what depends on it is blocked.
            dataset(
                "archive",
                "    name: tank/archive\n",
                "  managementPolicies: [Observe]\n",
            ),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        assert_eq!(row(&plan, "ns", "backups").action, Action::Create);
        assert_eq!(row(&plan, "ns", "archive").action, Action::Missing);
        for (name, message) in [
            ("hourly", "waits on Dataset backups (created above)"),
            ("daily", "waits on Dataset nowhere (not in DIR)"),
            ("weekly", "waits on Dataset archive (blocked above)"),
        ] {
            let r = row(&plan, "ns", name);
            assert_eq!(r.action, Action::Waiting, "{name}");
            assert_eq!(r.message, message);
            assert_eq!(r.symbol(), '?');
        }
        assert!(m.received_for("pool.snapshottask.query").is_empty());
        // Waiting rows come after the level that holds their targets.
        let last: Vec<&str> = plan.rows[2..].iter().map(|r| r.name.as_str()).collect();
        assert_eq!(last, ["daily", "hourly", "weekly"]);
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reference_in_a_match_by_field_is_resolved_before_find() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "pool.dataset.query",
            json!([box_dataset("tank"), box_dataset("tank/media")]),
        );
        let text = [
            dataset(
                "media",
                "    name: media\n    parentRef:\n      name: tank\n",
                "",
            ),
            dataset("tank", "    name: tank\n", ""),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        assert_eq!(row(&plan, "ns", "tank").action, Action::InSync);
        assert_eq!(row(&plan, "ns", "media").action, Action::InSync);
        let asked: Vec<Value> = m
            .received_for("pool.dataset.query")
            .into_iter()
            .map(|r| r.params[0].clone())
            .collect();
        assert!(
            asked.contains(&json!([["name", "=", "tank/media"]])),
            "{asked:?}"
        );
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secrets_are_stripped_and_listed() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "user.query",
            json!([{"id": 3, "username": "alice", "full_name": "Alice",
                    "unixhash": "not-a-real-hash"}]),
        );
        let text = user("    passwordSecretRef:\n      name: alice-pw\n      key: password\n");
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let r = row(&plan, "ns", "alice");
        assert_eq!(r.action, Action::InSync, "{r:?}");
        assert_eq!(r.not_compared, ["/password"]);
        for request in m.received() {
            let body = serde_json::to_string(&request.params).unwrap();
            assert!(!body.contains("password"), "{}: {body}", request.method);
        }
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_box_error_is_one_row() {
        let m = MockBox::start().await;
        empty_box(&m);
        m.on("ssh.config", |_| {
            Reply::errname("EINVAL", "ssh is not ready")
        });
        let text = [
            ssh("ssh"),
            dataset("backups", "    name: tank/backups\n", ""),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let failed = row(&plan, "ns", "ssh");
        assert_eq!(failed.action, Action::Error);
        assert!(failed.message.contains("ssh is not ready"), "{failed:?}");
        assert!(!failed.role_denied);
        assert_eq!(row(&plan, "ns", "backups").action, Action::Create);
        assert!(!plan.all_role_denied());
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn role_errors_set_all_role_denied() {
        let m = MockBox::start().await;
        empty_box(&m);
        for method in ["ssh.config", "pool.dataset.query"] {
            m.on(method, |_| Reply::errname("EACCES", "Not authorized"));
        }
        let text = [
            ssh("ssh"),
            dataset("backups", "    name: tank/backups\n", ""),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        assert_eq!(plan.rows.len(), 2);
        for r in &plan.rows {
            assert_eq!(r.action, Action::Error);
            assert!(r.role_denied, "{r:?}");
        }
        assert!(plan.all_role_denied());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_denied_lookup_with_waiting_dependants_is_all_role_denied() {
        let m = MockBox::start().await;
        empty_box(&m);
        m.on("pool.dataset.query", |_| {
            Reply::errname("EACCES", "Not authorized")
        });
        let text = [
            dataset("backups", "    name: tank/backups\n", ""),
            snapshot_task("hourly", "backups"),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        assert!(row(&plan, "ns", "backups").role_denied);
        assert_eq!(row(&plan, "ns", "hourly").action, Action::Waiting);
        assert!(plan.all_role_denied());
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn paused_rows_are_observed_but_not_work() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "pool.dataset.query",
            json!([box_dataset("tank/media"), box_dataset("tank/films")]),
        );
        let text = [
            dataset("media", "    name: tank/media\n    compression: ZSTD\n", "").replace(
                "metadata:\n",
                "metadata:\n  annotations:\n    truenas.vcc.sh/paused: \"true\"\n",
            ),
            dataset(
                "films",
                "    name: tank/films\n    compression: LZ4\n",
                "  managementPolicies: []\n",
            ),
        ]
        .concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let differs = row(&plan, "ns", "media");
        assert_eq!(differs.action, Action::Paused);
        assert_eq!(differs.message, "paused; the box differs at /compression");
        assert_eq!(differs.fields, ["/compression"]);
        let same = row(&plan, "ns", "films");
        assert_eq!(same.action, Action::Paused);
        assert_eq!(same.message, "paused; in sync");
        assert_eq!(m.received_for("pool.dataset.query").len(), 2);
        assert!(!plan.has_work());
        assert_eq!(plan.summary.paused, 2);
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn singleton_conflict_is_an_error_row() {
        let m = MockBox::start().await;
        empty_box(&m);
        let text = [ssh("b"), ssh("a")].concat();
        let plan = plan_text(&m, &text, None, Options::default()).await;

        assert_eq!(
            row(&plan, "ns", "a").message,
            crate::Error::Conflict { other: "b".into() }.to_string()
        );
        assert_eq!(
            row(&plan, "ns", "b").message,
            crate::Error::Conflict { other: "a".into() }.to_string()
        );
        assert!(plan.rows.iter().all(|r| r.action == Action::Error));
        assert!(m.received_for("ssh.config").is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_observe_only_kind_with_a_write_policy_is_an_error_row() {
        let m = MockBox::start().await;
        empty_box(&m);
        let text = doc(
            "NetworkSettings",
            "network",
            "net",
            "  forProvider:\n    hostname: nas\n",
        );
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let r = row(&plan, "ns", "net");
        assert_eq!(r.action, Action::Error);
        assert_eq!(r.message, crate::Error::ObserveOnly.to_string());
        assert!(m.received_for("network.configuration.config").is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn several_provider_configs_need_a_choice() {
        let m = MockBox::start().await;
        empty_box(&m);
        let text = [
            dataset("one", "    name: tank/one\n", "").replace("name: nas", "name: a"),
            dataset("two", "    name: tank/two\n", "").replace("name: nas", "name: b"),
        ]
        .concat();
        let Err(Error::Providers(names)) = try_plan(&m, &text, None, Options::default()).await
        else {
            panic!("expected Providers");
        };
        assert_eq!(
            names,
            BTreeSet::from(["ns/a".to_owned(), "ns/b".to_owned()])
        );

        for choice in ["a", "ns/a"] {
            let opts = Options {
                provider_config: Some(choice.into()),
                ..Options::default()
            };
            let plan = plan_text(&m, &text, None, opts).await;
            let names: Vec<&str> = plan.rows.iter().map(|r| r.name.as_str()).collect();
            assert_eq!(names, ["one"], "{choice}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn provider_configs_are_told_apart_by_namespace() {
        let m = MockBox::start().await;
        empty_box(&m);
        let text = [
            dataset("one", "    name: tank/one\n", ""),
            dataset("two", "    name: tank/two\n", "")
                .replace("  name: two\n", "  name: two\n  namespace: other\n"),
        ]
        .concat();
        let found = BTreeSet::from(["ns/nas".to_owned(), "other/nas".to_owned()]);
        let Err(Error::Providers(names)) = try_plan(&m, &text, None, Options::default()).await
        else {
            panic!("expected Providers");
        };
        assert_eq!(names, found);

        let choose = |choice: &str| Options {
            provider_config: Some(choice.into()),
            ..Options::default()
        };
        let plan = plan_text(&m, &text, None, choose("other/nas")).await;
        let names: Vec<&str> = plan.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["two"]);

        for (choice, ambiguous) in [("nas", true), ("nsa", false), ("ns/nsa", false)] {
            let result = try_plan(&m, &text, None, choose(choice)).await;
            let Err(e @ Error::ProviderChoice { .. }) = result else {
                panic!("{choice}: expected ProviderChoice, got {result:?}");
            };
            let Error::ProviderChoice {
                given,
                ambiguous: a,
                found: f,
            } = &e
            else {
                unreachable!()
            };
            assert_eq!((given.as_str(), *a, f), (choice, ambiguous, &found));
            let message = e.to_string();
            assert!(
                message.contains("ns/nas") && message.contains("other/nas"),
                "{message}"
            );
        }
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removed_rows_come_from_the_base_set() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "pool.dataset.query",
            json!([
                box_dataset("tank/scratch"),
                box_dataset("tank/old"),
                box_dataset("tank/photos")
            ]),
        );
        table(
            &m,
            "sharing.smb.query",
            json!([{"id": 7, "name": "temp", "path": "/mnt/tank/temp"}]),
        );
        let base = [
            dataset(
                "scratch",
                "    name: tank/scratch\n",
                "  deletionPolicy: Orphan\n",
            ),
            doc(
                "SmbShare",
                "sharing",
                "temp",
                "  deletionPolicy: Delete\n  forProvider:\n    name: temp\n    path: /mnt/tank/temp\n",
            ),
            dataset(
                "old",
                "    name: tank/old\n",
                "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n",
            ),
            dataset("photos", "    name: tank/photos\n", "  deletionPolicy: Delete\n"),
            dataset("gone", "    name: tank/gone\n", "  deletionPolicy: Delete\n"),
        ]
        .concat();
        let plan = plan_text(&m, "", Some(&base), Options::default()).await;

        let rows: Vec<(&str, CleanupKind, &str)> = plan
            .rows
            .iter()
            .map(|r| {
                assert_eq!(r.action, Action::Removed, "{r:?}");
                (
                    r.name.as_str(),
                    r.removal.as_ref().unwrap().cleanup,
                    r.message.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("gone", CleanupKind::Gone, "nothing on the box"),
                (
                    "old",
                    CleanupKind::Destroy,
                    "destroy tank/old on the box, recursive, data-bearing"
                ),
                (
                    "photos",
                    CleanupKind::Refused,
                    "refused: deleteOptions required; nothing destroyed, the resource would stick"
                ),
                (
                    "scratch",
                    CleanupKind::Orphan,
                    "orphan, box keeps tank/scratch"
                ),
                ("temp", CleanupKind::Destroy, "destroy temp on the box"),
            ]
        );
        assert_eq!(plan.summary.removed, 5);
        assert_eq!(plan.summary.destroy, 2);
        assert_eq!(plan.summary.refused, 1);
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_destroy_is_blocked_by_what_still_references_it() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "pool.dataset.query",
            json!([
                box_dataset("tank/media"),
                box_dataset("tank/media/films"),
                box_dataset("tank/kept"),
                box_dataset("tank/both")
            ]),
        );
        table(
            &m,
            "sharing.smb.query",
            json!([{"id": 7, "name": "both", "path": "/mnt/tank/both"}]),
        );
        let destroy = "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n";
        let share = |name: &str, dataset: &str| {
            doc(
                "SmbShare",
                "sharing",
                name,
                &format!(
                    "  deletionPolicy: Delete\n  forProvider:\n    name: {name}\n    pathRef:\n      name: {dataset}\n"
                ),
            )
        };
        // Still in the directory: a child dataset and a share of `media`, a snapshot task on
        // `kept`. Removed with their target: the share of `both`.
        let current = [
            dataset(
                "films",
                "    name: films\n    parentRef:\n      name: media\n",
                "",
            ),
            share("media", "media"),
            snapshot_task("hourly", "kept"),
        ]
        .concat();
        let base = [
            current.clone(),
            dataset("media", "    name: tank/media\n", destroy),
            dataset(
                "kept",
                "    name: tank/kept\n",
                "  deletionPolicy: Orphan\n",
            ),
            dataset("both", "    name: tank/both\n", destroy),
            share("both", "both"),
        ]
        .concat();
        let plan = plan_text(&m, &current, Some(&base), Options::default()).await;

        let removal = |name: &str| {
            let r = plan
                .rows
                .iter()
                .find(|r| r.action == Action::Removed && r.kind == "Dataset" && r.name == name)
                .unwrap_or_else(|| panic!("no removed Dataset {name} in {:?}", plan.rows));
            (
                r.message.as_str(),
                r.removal.as_ref().unwrap().blocked_by.clone(),
            )
        };
        assert_eq!(
            removal("media"),
            (
                "destroy tank/media on the box, recursive, data-bearing, blocked by Dataset \
                 films, SmbShare media (still in the directory)",
                vec!["Dataset films".to_string(), "SmbShare media".to_string()]
            )
        );
        // An orphan reaches nothing on the box: what references it holds nothing back.
        assert_eq!(removal("kept"), ("orphan, box keeps tank/kept", vec![]));
        // Its only referrer is removed with it: the operator orders the two.
        assert_eq!(
            removal("both"),
            (
                "destroy tank/both on the box, recursive, data-bearing",
                vec![]
            )
        );
        assert_eq!(plan.summary.removed, 4);
        assert_eq!(plan.summary.destroy, 2);
        assert_eq!(plan.summary.blocked, 1);
        let json = serde_json::to_value(&plan).unwrap();
        let media = json["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["action"] == "removed" && r["name"] == "media")
            .unwrap();
        assert_eq!(
            media["removal"]["blocked_by"],
            json!(["Dataset films", "SmbShare media"])
        );
        assert_eq!(json["summary"]["blocked"], 1);
        no_writes(&m);
    }

    #[test]
    fn a_non_holding_reference_blocks_nothing() {
        let user = doc(
            "User",
            "accounts",
            "steve",
            "  forProvider:\n    username: steve\n    groupRef:\n      name: media\n",
        );
        let group = doc(
            "Group",
            "accounts",
            "media",
            "  forProvider:\n    name: media\n    usersRefs:\n      - name: steve\n",
        );
        // The user holds its group; the group's member list holds no user.
        let with_user = load(&user);
        let with_group = load(&group);
        assert_eq!(blocked_by(&with_user, &with_group.items[0]), ["User steve"]);
        assert!(blocked_by(&with_group, &with_user.items[0]).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_paused_removal_is_stuck() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(&m, "pool.dataset.query", json!([box_dataset("tank/old")]));
        let base = [
            dataset(
                "old",
                "    name: tank/old\n",
                "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n",
            )
            .replace(
                "metadata:\n",
                "metadata:\n  annotations:\n    truenas.vcc.sh/paused: \"true\"\n",
            ),
            dataset(
                "idle",
                "    name: tank/idle\n",
                "  deletionPolicy: Orphan\n  managementPolicies: []\n",
            ),
        ]
        .concat();
        let plan = plan_text(&m, "", Some(&base), Options::default()).await;

        for name in ["old", "idle"] {
            let r = row(&plan, "ns", name);
            assert_eq!(r.action, Action::Removed, "{r:?}");
            assert_eq!(r.removal.as_ref().unwrap().cleanup, CleanupKind::Stuck);
            assert_eq!(
                r.message,
                "paused: cleanup would not run; the resource would stick, nothing destroyed"
            );
        }
        assert_eq!(plan.summary.refused, 2);
        assert_eq!(plan.summary.destroy, 0);
        assert!(plan.has_work());
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["rows"][0]["removal"]["cleanup"], "stuck");
        assert!(m.received_for("pool.dataset.query").is_empty());
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removed_rows_follow_current_rows() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(&m, "pool.dataset.query", json!([box_dataset("tank/old")]));
        let kept = dataset("kept", "    name: tank/kept\n", "");
        let base = [
            kept.clone(),
            dataset("old", "    name: tank/old\n", "  deletionPolicy: Orphan\n"),
        ]
        .concat();
        let plan = plan_text(&m, &kept, Some(&base), Options::default()).await;

        let rows: Vec<(&str, Action)> = plan
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.action))
            .collect();
        assert_eq!(rows, [("kept", Action::Create), ("old", Action::Removed)]);
    }

    fn snapshot(name: &str, extra: &str) -> String {
        doc(
            "Snapshot",
            "storage",
            name,
            &format!("  forProvider:\n    dataset: tank/a\n    name: {name}\n{extra}"),
        )
    }

    fn annotated(text: &str, external: &str) -> String {
        text.replace(
            "metadata:\n",
            &format!("metadata:\n  annotations:\n    truenas.vcc.sh/external-name: {external}\n"),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_kind_without_match_fields_is_undecidable_without_the_annotation() {
        let m = MockBox::start().await;
        empty_box(&m);
        let plan = plan_text(&m, &snapshot("s1", ""), None, Options::default()).await;

        let r = row(&plan, "ns", "s1");
        assert_eq!(r.action, Action::Undecidable, "{r:?}");
        assert_eq!(r.symbol(), '?');
        assert_eq!(
            r.message,
            "no external-name annotation in git and the kind has no match fields"
        );
        assert!(m.received_for("pool.snapshot.query").is_empty());
        assert!(plan.has_work());
        assert_eq!(plan.summary.undecidable, 1);
        assert_eq!(
            serde_json::to_value(&plan).unwrap()["rows"][0]["action"],
            "undecidable"
        );
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_kind_without_match_fields_is_observed_by_its_annotation() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "pool.snapshot.query",
            json!([{"id": "tank/a@s1", "name": "tank/a@s1", "dataset": "tank/a",
                    "snapshot_name": "s1"}]),
        );
        let text = annotated(&snapshot("s1", ""), "tank/a@s1");
        let plan = plan_text(&m, &text, None, Options::default()).await;

        let r = row(&plan, "ns", "s1");
        assert_eq!(r.action, Action::InSync, "{r:?}");
        assert_eq!(m.received_for("pool.snapshot.query").len(), 1);
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removal_that_cannot_be_looked_up_is_unverified_not_gone() {
        let m = MockBox::start().await;
        empty_box(&m);
        let base = snapshot(
            "s1",
            "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n",
        );
        let plan = plan_text(&m, "", Some(&base), Options::default()).await;

        let r = row(&plan, "ns", "s1");
        assert_eq!(r.action, Action::Removed, "{r:?}");
        let removal = r.removal.as_ref().unwrap();
        assert_eq!(removal.cleanup, CleanupKind::Destroy);
        assert!(removal.unverified);
        assert_eq!(
            r.message,
            "if the object exists on the box: destroy s1 on the box, recursive, data-bearing; \
             git lacks the external-name annotation"
        );
        assert_eq!(plan.summary.destroy, 1);
        assert!(m.received_for("pool.snapshot.query").is_empty());
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["rows"][0]["removal"]["unverified"], true);
        no_writes(&m);

        // Looked up by the annotation and absent: really gone, and `unverified` is not printed.
        let plan = plan_text(
            &m,
            "",
            Some(&annotated(&base, "tank/a@s1")),
            Options::default(),
        )
        .await;
        let r = row(&plan, "ns", "s1");
        assert_eq!(r.message, "nothing on the box");
        assert!(!r.removal.as_ref().unwrap().unverified);
        let json = serde_json::to_value(&plan).unwrap();
        assert!(json["rows"][0]["removal"].get("unverified").is_none());
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn verbose_values_are_redacted() {
        let m = MockBox::start().await;
        empty_box(&m);
        table(
            &m,
            "user.query",
            json!([{"id": 3, "username": "alice", "full_name": "Alice",
                    "shell": "/usr/bin/bash", "unixhash": "not-a-real-hash"}]),
        );
        // A desired value at a secret entry pointer, so the box's value at it is shown (redacted).
        let text = user("    shell: /usr/bin/zsh\n    unixhash: other\n");
        let opts = Options {
            verbose: true,
            ..Options::default()
        };
        let plan = plan_text(&m, &text, None, opts).await;

        let r = row(&plan, "ns", "alice");
        assert_eq!(r.action, Action::Update);
        assert_eq!(r.fields, ["/shell", "/unixhash"]);
        let shell = r.values.iter().find(|v| v.pointer == "/shell").unwrap();
        assert_eq!(shell.observed, json!("/usr/bin/bash"));
        assert_eq!(shell.desired, json!("/usr/bin/zsh"));
        let text = serde_json::to_string(&plan).unwrap();
        assert!(!text.contains("not-a-real-hash"), "{text}");
        no_writes(&m);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn transport_failure_aborts() {
        let m = MockBox::start().await;
        empty_box(&m);
        let cx = connect(&m).await;
        let mut state = cx.client.state();
        m.drop_connections();
        tokio::time::timeout(Duration::from_secs(2), async {
            while *state.borrow_and_update() == truenas_api::ClientState::Connected {
                state.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let text = dataset("backups", "    name: tank/backups\n", "");
        let prepared = prepare(load(&text), None, &Options::default()).unwrap();
        let result = plan(prepared, &cx, &Options::default()).await;
        let Err(Error::Operator(e)) = result else {
            panic!("expected a transport abort, got {result:?}");
        };
        assert!(is_transport(&e), "{e:?}");
    }
}
