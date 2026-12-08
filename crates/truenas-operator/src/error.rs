//! The reconciler's error type, shared by the modules that run under it.

use crate::kinds::RefKind;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes: {0}")]
    Kube(#[from] kube::Error),
    #[error("box: {0}")]
    Api(#[from] truenas_api::Error),
    #[error("{method}: the API key's roles do not allow this call")]
    Role { method: String },
    #[error("provider: {0}")]
    Provider(String),
    #[error("invalid spec: {0}")]
    Invalid(String),
    #[error("{kind} {name:?} not found or has no external name yet")]
    UnresolvedRef { kind: RefKind, name: String },
    #[error("Secret {name:?} not found or has no key {key:?}")]
    UnresolvedSecret { name: String, key: String },
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
}
