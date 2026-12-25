//! `…Ref`/`…Refs` fields: references to other resources of this operator, replaced by the box
//! ids the API expects. The kind's [`Kind::REFS`] table says which field each sibling fills and
//! how; the parent reference prefixes `name` with the parent's external name.

use std::{borrow::Cow, future::Future};

use kube::{Api, ResourceExt, api::ListParams};
use serde_json::{Map, Value};

use crate::{
    Error,
    crd::Managed,
    kind::{Identity, Kind, Ref},
    kinds::RefKind,
};

/// Looks up the external name (box id) of a referenced resource.
pub trait Resolver: Sync {
    fn external_name(
        &self,
        kind: RefKind,
        name: &str,
    ) -> impl Future<Output = Result<Option<String>, Error>> + Send;
}

/// The names a `…Ref` sibling holds: one for an object, several for a list, none for null.
fn names_of(sibling: &Value, list: bool) -> Result<Vec<String>, Error> {
    let name_of = |r: &Value| r.get("name").and_then(Value::as_str).map(str::to_owned);
    match (list, sibling) {
        (_, Value::Null) => Ok(vec![]),
        (true, Value::Array(items)) => items
            .iter()
            .map(|i| {
                name_of(i)
                    .ok_or_else(|| Error::Invalid("a reference list item needs {name}".into()))
            })
            .collect(),
        (false, Value::Object(_)) => Ok(name_of(sibling).into_iter().collect()),
        _ => Err(Error::Invalid(format!(
            "a reference is {{name}}{}",
            if list { " or a list of them" } else { "" }
        ))),
    }
}

/// The JSON a resolved external name becomes for the referenced kind, or through `format`.
fn id_value(kind: RefKind, format: Option<&str>, external: &str) -> Result<Value, Error> {
    if let Some(f) = format {
        return Ok(Value::String(f.replace("{}", external)));
    }
    match kind.identity() {
        Identity::Integer { .. } => external.parse::<i64>().map(Value::from).map_err(|_| {
            Error::Invalid(format!(
                "{kind} external name {external:?} is not an integer id"
            ))
        }),
        Identity::Name { .. } | Identity::Singleton => Ok(Value::String(external.to_string())),
    }
}

fn parent_object<'v>(
    value: &'v mut Value,
    pointer: &str,
) -> Result<&'v mut Map<String, Value>, Error> {
    let parent = pointer.rsplit_once('/').map_or("", |(p, _)| p);
    value
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| Error::Invalid(format!("{pointer}: parent is not an object")))
}

fn field_name(pointer: &str) -> &str {
    pointer.rsplit_once('/').map_or(pointer, |(_, f)| f)
}

async fn resolve_one(kind: RefKind, name: &str, resolver: &impl Resolver) -> Result<String, Error> {
    resolver
        .external_name(kind, name)
        .await?
        .ok_or_else(|| Error::UnresolvedRef {
            kind,
            name: name.to_string(),
        })
}

/// Replace every reference under `value` with the box id, per [`Kind::REFS`] and [`Kind::PARENT`].
pub async fn resolve_refs<K: Kind>(
    value: &mut Value,
    resolver: &impl Resolver,
) -> Result<(), Error> {
    for r in K::REFS {
        let Some(sibling) = parent_object(value, r.pointer)?.remove(r.sibling) else {
            continue;
        };
        let names = names_of(&sibling, r.list)?;
        if names.is_empty() {
            continue;
        }
        let mut ids = Vec::with_capacity(names.len());
        for name in &names {
            ids.push(id_value(
                r.kind,
                r.format,
                &resolve_one(r.kind, name, resolver).await?,
            )?);
        }
        let object = parent_object(value, r.pointer)?;
        let field = field_name(r.pointer);
        if r.list {
            let list = object
                .entry(field)
                .or_insert_with(|| Value::Array(Vec::new()));
            let Value::Array(items) = list else {
                return Err(Error::Invalid(format!("{} is not a list", r.pointer)));
            };
            for id in ids {
                if !items.contains(&id) {
                    items.push(id);
                }
            }
        } else {
            object.insert(field.to_string(), ids.swap_remove(0));
        }
    }
    if let Some(kind) = K::PARENT {
        let root = value
            .as_object_mut()
            .ok_or_else(|| Error::Invalid("forProvider is not an object".into()))?;
        if let Some(sibling) = root.remove("parentRef")
            && let Some(parent) = names_of(&sibling, false)?.pop()
        {
            let external = resolve_one(kind, &parent, resolver).await?;
            let name = root
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Invalid("parentRef needs a `name` to prefix".into()))?;
            let full = format!("{external}/{name}");
            root.insert("name".into(), Value::String(full));
        }
    }
    Ok(())
}

/// Every `(kind, name)` referenced under `value`, for watching the resources a kind depends on.
/// Malformed references do not count here; [`resolve_refs`] reports them.
pub fn references<K: Kind>(value: &Value) -> Vec<(RefKind, String)> {
    references_where::<K>(value, |_| true)
}

/// The references under `value` that keep their target from being deleted on the box: every
/// [`Ref`] with `holds`, and the parent.
pub fn holding_references<K: Kind>(value: &Value) -> Vec<(RefKind, String)> {
    references_where::<K>(value, |r| r.holds)
}

fn references_where<K: Kind>(value: &Value, keep: impl Fn(&Ref) -> bool) -> Vec<(RefKind, String)> {
    let mut out = Vec::new();
    let refs = K::REFS
        .iter()
        .filter(|r| keep(r))
        .map(|r: &Ref| (r.pointer, r.sibling, r.kind, r.list));
    let parent = K::PARENT.map(|k| ("/name", "parentRef", k, false));
    for (pointer, sibling, kind, list) in refs.chain(parent) {
        let parent_pointer = pointer.rsplit_once('/').map_or("", |(p, _)| p);
        let Some(v) = value.pointer(parent_pointer).and_then(|p| p.get(sibling)) else {
            continue;
        };
        if let Ok(names) = names_of(v, list) {
            out.extend(names.into_iter().map(|n| (kind, n)));
        }
    }
    out
}

/// A resource holding a reference to another, as a condition or a log line names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Referrer {
    pub kind: Cow<'static, str>,
    pub name: String,
}

impl std::fmt::Display for Referrer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.kind, self.name)
    }
}

/// Whether the `R` called `referrer`, with this `forProvider`, holds a reference to the `kind`
/// called `name`. A resource naming itself (a `Dataset` whose `parentRef` is its own name) does
/// not count: it would wait for itself forever.
pub fn holds<R: Kind>(referrer: &str, for_provider: &Value, kind: RefKind, name: &str) -> bool {
    let itself = referrer == name && R::kind(&()) == <&'static str>::from(kind);
    !itself
        && holding_references::<R>(for_provider)
            .iter()
            .any(|(k, n)| *k == kind && n == name)
}

/// Append the `R`s in `namespace` that hold a reference to the `kind` called `name`.
///
/// A quorum list, not a reflector store: a store that has not synced yet (the operator just
/// started) or has not dropped a deleted referrer yet would answer for a moment that is not now.
pub(crate) async fn referrers_among<R: Kind>(
    client: &kube::Client,
    namespace: &str,
    kind: RefKind,
    name: &str,
    out: &mut Vec<Referrer>,
) -> Result<(), kube::Error> {
    let api: Api<R> = Api::namespaced(client.clone(), namespace);
    for obj in api.list(&ListParams::default()).await? {
        // A `forProvider` that does not serialize holds no reference anyone could resolve.
        let held = serde_json::to_value(obj.for_provider())
            .is_ok_and(|params| holds::<R>(&obj.name_any(), &params, kind, name));
        if held {
            out.push(Referrer {
                kind: R::kind(&()),
                name: obj.name_any(),
            });
        }
    }
    Ok(())
}

/// Resolves references through the Kubernetes API, in one namespace.
pub struct KubeResolver {
    client: kube::Client,
    namespace: String,
}

impl KubeResolver {
    pub fn new(client: kube::Client, namespace: &str) -> Self {
        Self {
            client,
            namespace: namespace.to_string(),
        }
    }
}

impl Resolver for KubeResolver {
    async fn external_name(&self, kind: RefKind, name: &str) -> Result<Option<String>, Error> {
        Ok(kind
            .external_name_of(self.client.clone(), &self.namespace, name)
            .await?)
    }
}

/// The external name of one resource, if it exists and has one.
pub(crate) async fn external_name_of<K: Managed>(
    client: kube::Client,
    namespace: &str,
    name: &str,
) -> Result<Option<String>, kube::Error> {
    let api: Api<K> = Api::namespaced(client, namespace);
    Ok(api.get_opt(name).await?.and_then(|r| r.external_name()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::kinds::{Dataset, Group, SmbShare, User};

    struct Table(Vec<(RefKind, &'static str, &'static str)>);

    impl Resolver for Table {
        async fn external_name(&self, kind: RefKind, name: &str) -> Result<Option<String>, Error> {
            Ok(self
                .0
                .iter()
                .find(|(k, n, _)| *k == kind && *n == name)
                .map(|(_, _, id)| id.to_string()))
        }
    }

    #[tokio::test]
    async fn a_ref_is_written_as_the_target_type() {
        let table = Table(vec![
            (RefKind::Group, "media", "41"),
            (RefKind::Group, "adm", "7"),
            (RefKind::Dataset, "media", "tank/media"),
        ]);
        let mut user = json!({"username": "s", "groupRef": {"name": "media"}, "groupRefs": [{"name": "adm"}, {"name": "media"}], "groups": [41]});
        resolve_refs::<User>(&mut user, &table).await.unwrap();
        assert_eq!(
            user,
            json!({"username": "s", "group": 41, "groups": [41, 7]})
        );
        let mut share = json!({"name": "media", "pathRef": {"name": "media"}});
        resolve_refs::<SmbShare>(&mut share, &table).await.unwrap();
        assert_eq!(share, json!({"name": "media", "path": "/mnt/tank/media"}));
    }

    #[tokio::test]
    async fn parent_ref_prefixes_the_name() {
        let table = Table(vec![(RefKind::Dataset, "apps", "tank/apps")]);
        let mut ds = json!({"name": "media", "parentRef": {"name": "apps"}, "atime": "OFF"});
        resolve_refs::<Dataset>(&mut ds, &table).await.unwrap();
        assert_eq!(ds, json!({"name": "tank/apps/media", "atime": "OFF"}));
        let mut plain = json!({"name": "tank/media"});
        resolve_refs::<Dataset>(&mut plain, &table).await.unwrap();
        assert_eq!(plain, json!({"name": "tank/media"}));
    }

    #[tokio::test]
    async fn an_unknown_ref_is_unresolved_not_invalid() {
        let table = Table(vec![]);
        let err = resolve_refs::<User>(&mut json!({"groupRef": {"name": "ghost"}}), &table)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::UnresolvedRef { kind: RefKind::Group, name } if name == "ghost"),
            "{err}"
        );
        assert_eq!(
            err.to_string(),
            "Group \"ghost\" not found or has no external name yet"
        );
        let err = resolve_refs::<User>(&mut json!({"groupRef": "media"}), &table)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
        let bad = Table(vec![(RefKind::Group, "media", "not-a-number")]);
        let err = resolve_refs::<User>(&mut json!({"groupRef": {"name": "media"}}), &bad)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
    }

    #[test]
    fn a_non_holding_reference_is_a_reference_but_holds_nothing() {
        let group = json!({"name": "media", "userRefs": [{"name": "steve"}]});
        assert_eq!(
            references::<Group>(&group),
            [(RefKind::User, "steve".to_string())]
        );
        assert!(holding_references::<Group>(&group).is_empty());
        assert!(!holds::<Group>("media", &group, RefKind::User, "steve"));

        let user = json!({"groupRef": {"name": "media"}, "groupRefs": [{"name": "adm"}]});
        assert!(holds::<User>("steve", &user, RefKind::Group, "media"));
        assert!(holds::<User>("steve", &user, RefKind::Group, "adm"));
        assert!(!holds::<User>("steve", &user, RefKind::Group, "ops"));
        // Same name, another kind: the name alone decides nothing.
        assert!(!holds::<User>("steve", &user, RefKind::Dataset, "media"));
    }

    #[test]
    fn a_child_holds_its_parent_and_nothing_holds_itself() {
        let child = json!({"name": "films", "parentRef": {"name": "media"}});
        assert!(holds::<Dataset>("films", &child, RefKind::Dataset, "media"));
        let own = json!({"name": "media", "parentRef": {"name": "media"}});
        assert!(!holds::<Dataset>("media", &own, RefKind::Dataset, "media"));
        // A share called like the dataset it sits on is another resource, and holds it.
        let share = json!({"name": "media", "pathRef": {"name": "media"}});
        assert!(holds::<SmbShare>(
            "media",
            &share,
            RefKind::Dataset,
            "media"
        ));
    }

    #[test]
    fn references_lists_every_target() {
        let ds = json!({"name": "media", "parentRef": {"name": "apps"}});
        assert_eq!(
            references::<Dataset>(&ds),
            [(RefKind::Dataset, "apps".to_string())]
        );
        let user = json!({"groupRef": {"name": "media"}, "groupRefs": [{"name": "adm"}]});
        assert_eq!(
            references::<User>(&user),
            [
                (RefKind::Group, "media".to_string()),
                (RefKind::Group, "adm".to_string())
            ]
        );
        assert!(references::<User>(&json!({"username": "x"})).is_empty());
    }
}
