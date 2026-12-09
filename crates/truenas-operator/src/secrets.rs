//! `…SecretRef` fields: values read from Kubernetes Secrets at reconcile time and put where the
//! API expects them, so the custom resource never holds a secret. The desired state then lives
//! in a [`Sensitive`] that prints redacted and wipes its secret fields on drop, and the entry
//! that reaches `status.atProvider` is [`redact`]ed first.

use std::{fmt, future::Future, ops::Deref};

use k8s_openapi::api::core::v1::Secret;
use kube::{Api, ResourceExt};
use serde_json::Value;
use truenas_api::secret::REDACTED;
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, compare::child_pointer, crd::AppliedSecret};

/// A value read from a Secret: redacted `Debug`, zeroized on drop.
pub type SecretValue = truenas_api::secret::Secret;

const SUFFIX: &str = "SecretRef";

/// Reads one key of a Secret, returning the value and the Secret's `resourceVersion`.
pub trait SecretResolver: Sync {
    fn secret(
        &self,
        name: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<(SecretValue, String)>, Error>> + Send;
}

struct Pending {
    pointer: String,
    field: String,
    name: String,
    key: String,
}

/// Replace every `…SecretRef` under `value` with the Secret's value under the field's own name
/// (`passwordSecretRef` becomes `password`). Returns the Secrets used, one entry per name.
pub async fn resolve_secret_refs(
    value: &mut Value,
    resolver: &impl SecretResolver,
) -> Result<Vec<AppliedSecret>, Error> {
    let mut pending = Vec::new();
    collect(value, String::new(), &mut pending)?;
    let mut applied: Vec<AppliedSecret> = Vec::new();
    for p in pending {
        let (secret, resource_version) =
            resolver
                .secret(&p.name, &p.key)
                .await?
                .ok_or_else(|| Error::UnresolvedSecret {
                    name: p.name.clone(),
                    key: p.key.clone(),
                })?;
        let object = value
            .pointer_mut(&p.pointer)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| Error::Invalid(format!("secret parent {} vanished", p.pointer)))?;
        object.remove(&p.field);
        let base = p.field.trim_end_matches(SUFFIX);
        object.insert(base.to_string(), Value::String(secret.expose().to_string()));
        if !applied.iter().any(|a| a.name == p.name) {
            applied.push(AppliedSecret {
                name: p.name,
                resource_version,
            });
        }
    }
    applied.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(applied)
}

/// Remove every non-null `…SecretRef` under `value`, as [`resolve_secret_refs`] would replace
/// them, without reading any Secret. Returns, sorted, the pointers of the fields they would have
/// filled (`passwordSecretRef` at the root names `/password`). A malformed reference (not
/// `{name, key}`) is an [`Error::Invalid`], as in [`resolve_secret_refs`]; `value` is left
/// untouched in that case.
pub fn strip_secret_refs(value: &mut Value) -> Result<Vec<String>, Error> {
    let mut pending = Vec::new();
    collect(value, String::new(), &mut pending)?;
    let mut filled = Vec::with_capacity(pending.len());
    for p in pending {
        if let Some(object) = value.pointer_mut(&p.pointer).and_then(Value::as_object_mut) {
            object.remove(&p.field);
            filled.push(child_pointer(&p.pointer, p.field.trim_end_matches(SUFFIX)));
        }
    }
    filled.sort();
    Ok(filled)
}

fn collect(value: &Value, pointer: String, out: &mut Vec<Pending>) -> Result<(), Error> {
    match value {
        Value::Object(map) => {
            for (field, v) in map {
                if field.ends_with(SUFFIX) && field.len() > SUFFIX.len() {
                    if v.is_null() {
                        continue;
                    }
                    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
                    let (Some(name), Some(key)) = (text("name"), text("key")) else {
                        return Err(Error::Invalid(format!("{field}: expected {{name, key}}")));
                    };
                    out.push(Pending {
                        pointer: pointer.clone(),
                        field: field.clone(),
                        name,
                        key,
                    });
                    continue;
                }
                collect(v, child_pointer(&pointer, field), out)?;
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                collect(v, format!("{pointer}/{i}"), out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether the Secrets behind `current` differ from the ones last sent: a Secret edited since
/// has a new `resourceVersion`, one newly referenced has no record at all.
pub fn secrets_changed(applied: &[AppliedSecret], current: &[AppliedSecret]) -> bool {
    current.iter().any(|c| {
        !applied
            .iter()
            .any(|a| a.name == c.name && a.resource_version == c.resource_version)
    })
}

/// Overwrite the value at each present, non-null pointer with [`REDACTED`]. A `*` segment
/// stands for every element of the array at that point.
pub fn redact(value: &mut Value, pointers: &[&str]) {
    for pointer in pointers {
        redact_at(value, pointer);
    }
}

fn redact_at(value: &mut Value, pointer: &str) {
    match pointer.split_once("/*") {
        Some((head, tail)) => {
            if let Some(Value::Array(items)) = value.pointer_mut(head) {
                for item in items {
                    redact_at(item, tail);
                }
            }
        }
        None => {
            if let Some(v) = value.pointer_mut(pointer)
                && !v.is_null()
            {
                wipe(v);
                *v = Value::String(REDACTED.to_string());
            }
        }
    }
}

fn wipe(v: &mut Value) {
    match v {
        Value::String(s) => s.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(wipe),
        Value::Object(map) => map.values_mut().for_each(wipe),
        _ => {}
    }
}

/// Reads Secrets in one namespace.
pub struct KubeSecretResolver {
    api: Api<Secret>,
}

impl KubeSecretResolver {
    pub fn new(client: kube::Client, namespace: &str) -> Self {
        Self {
            api: Api::namespaced(client, namespace),
        }
    }
}

impl SecretResolver for KubeSecretResolver {
    async fn secret(&self, name: &str, key: &str) -> Result<Option<(SecretValue, String)>, Error> {
        let Some(mut secret) = self.api.get_opt(name).await? else {
            return Ok(None);
        };
        let version = secret.resource_version().unwrap_or_default();
        let Some(mut data) = secret.data.take() else {
            return Ok(None);
        };
        let wanted = data.remove(key);
        // The other keys came along with the one asked for; wipe them too.
        for other in data.values_mut() {
            drop(Zeroizing::new(std::mem::take(&mut other.0)));
        }
        let Some(bytes) = wanted else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes.0)
            .map_err(|_| Error::Invalid(format!("Secret {name:?} key {key:?} is not UTF-8")))?;
        Ok(Some((SecretValue::new(text), version)))
    }
}

/// Desired state once secrets are filled in. Derefs to the JSON, prints redacted, and wipes the
/// secret fields when dropped. [`Sensitive::to_value`] hands out an unguarded copy for a
/// request body, which the client's frame cannot zeroize: the same limit the API key has once
/// it is on the wire.
pub struct Sensitive {
    value: Value,
    secrets: &'static [&'static str],
}

impl Sensitive {
    /// A value whose secret fields are unknown; nothing is wiped on drop.
    pub fn new(value: Value) -> Self {
        Self {
            value,
            secrets: &[],
        }
    }

    /// A value whose fields at `secrets` are wiped on drop.
    pub fn with_secrets(value: Value, secrets: &'static [&'static str]) -> Self {
        Self { value, secrets }
    }

    pub fn to_value(&self) -> Value {
        self.value.clone()
    }
}

impl Deref for Sensitive {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.value
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sensitive({REDACTED})")
    }
}

impl Drop for Sensitive {
    fn drop(&mut self) {
        redact(&mut self.value, self.secrets);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Table(Vec<(&'static str, &'static str, &'static str, &'static str)>);

    impl SecretResolver for Table {
        async fn secret(
            &self,
            name: &str,
            key: &str,
        ) -> Result<Option<(SecretValue, String)>, Error> {
            Ok(self
                .0
                .iter()
                .find(|(n, k, _, _)| *n == name && *k == key)
                .map(|(_, _, v, rv)| (SecretValue::new(*v), rv.to_string())))
        }
    }

    #[tokio::test]
    async fn secret_refs_become_values_and_are_recorded() {
        let table = Table(vec![
            ("nas-user", "password", "hunter2", "101"),
            ("ds-keys", "passphrase", "open sesame", "7"),
        ]);
        let mut user =
            json!({"username": "s", "passwordSecretRef": {"name": "nas-user", "key": "password"}});
        let applied = resolve_secret_refs(&mut user, &table).await.unwrap();
        assert_eq!(user, json!({"username": "s", "password": "hunter2"}));
        assert_eq!(
            applied,
            [AppliedSecret {
                name: "nas-user".into(),
                resource_version: "101".into()
            }]
        );
        let mut ds = json!({"name": "x", "encryption_options": {"passphraseSecretRef": {"name": "ds-keys", "key": "passphrase"}, "keySecretRef": null}});
        let applied = resolve_secret_refs(&mut ds, &table).await.unwrap();
        assert_eq!(
            ds,
            json!({"name": "x", "encryption_options": {"passphrase": "open sesame", "keySecretRef": null}})
        );
        assert_eq!(applied.len(), 1);
    }

    #[tokio::test]
    async fn a_missing_secret_or_key_is_unresolved() {
        let table = Table(vec![("nas-user", "password", "hunter2", "101")]);
        let err = resolve_secret_refs(
            &mut json!({"passwordSecretRef": {"name": "nas-user", "key": "pw"}}),
            &table,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Secret \"nas-user\" not found or has no key \"pw\""
        );
        let err = resolve_secret_refs(
            &mut json!({"passwordSecretRef": {"name": "nas-user"}}),
            &table,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
    }

    #[test]
    fn redact_expands_a_wildcard_over_array_elements() {
        let mut v = json!({"devices": [
            {"attributes": {"dtype": "DISPLAY", "password": "p1"}},
            {"attributes": {"dtype": "DISK"}},
            {"attributes": {"dtype": "DISPLAY", "password": "p2"}}
        ]});
        redact(&mut v, &["/devices/*/attributes/password"]);
        assert_eq!(v["devices"][0]["attributes"]["password"], REDACTED);
        assert!(v["devices"][1]["attributes"].get("password").is_none());
        assert_eq!(v["devices"][2]["attributes"]["password"], REDACTED);
        let mut none = json!({"devices": []});
        redact(&mut none, &["/devices/*/attributes/password"]);
        assert_eq!(none, json!({"devices": []}));
    }

    #[test]
    fn redact_touches_only_present_pointers() {
        let mut entry =
            json!({"id": 1, "privatekey": "-----BEGIN", "host_rsa_key": null, "tcpport": 22});
        redact(
            &mut entry,
            &["/privatekey", "/host_rsa_key", "/host_dsa_key"],
        );
        assert_eq!(
            entry,
            json!({"id": 1, "privatekey": REDACTED, "host_rsa_key": null, "tcpport": 22})
        );
    }

    #[test]
    fn sensitive_debug_is_redacted_and_drop_wipes() {
        let s = Sensitive::new(json!({"password": "x"}));
        assert_eq!(format!("{s:?}"), "Sensitive(<redacted>)");
        assert_eq!(s["password"], "x");
        let s = Sensitive::with_secrets(json!({"password": "x"}), &["/password"]);
        assert_eq!(s.to_value()["password"], "x");
        drop(s);
    }

    #[test]
    fn rotated_or_new_secrets_count_as_changed() {
        let applied = vec![AppliedSecret {
            name: "a".into(),
            resource_version: "1".into(),
        }];
        assert!(!secrets_changed(&applied, &applied));
        assert!(secrets_changed(
            &applied,
            &[AppliedSecret {
                name: "a".into(),
                resource_version: "2".into()
            }]
        ));
        assert!(secrets_changed(
            &applied,
            &[AppliedSecret {
                name: "b".into(),
                resource_version: "1".into()
            }]
        ));
        assert!(!secrets_changed(&applied, &[]));
    }

    #[test]
    fn strip_removes_secret_refs_and_names_their_fields() {
        let mut v = json!({"username": "a", "passwordSecretRef": {"name": "s", "key": "p"},
            "encryption_options": {"passphraseSecretRef": {"name": "s", "key": "e"}}, "nullSecretRef": null});
        let stripped = strip_secret_refs(&mut v).unwrap();
        assert_eq!(
            stripped,
            vec!["/encryption_options/passphrase", "/password"]
        );
        assert_eq!(
            v,
            json!({"username": "a", "encryption_options": {}, "nullSecretRef": null})
        );
    }

    #[test]
    fn strip_leaves_a_value_without_refs_alone() {
        let mut v = json!({"a": 1});
        assert!(strip_secret_refs(&mut v).unwrap().is_empty());
        assert_eq!(v, json!({"a": 1}));
    }

    #[test]
    fn strip_rejects_a_malformed_ref() {
        let mut v = json!({"passwordSecretRef": {"name": 1}});
        assert!(matches!(strip_secret_refs(&mut v), Err(Error::Invalid(_))));
    }
}
