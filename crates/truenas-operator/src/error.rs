//! The reconciler's error type, shared by the modules that run under it.

use truenas_api::job::JobId;

use crate::kinds::RefKind;

/// The `IntoStaticStr` form (snake_case variant name) is the `reason` label of
/// `truenas_operator_reconcile_errors_total`: a public contract, so variants are renamed with care.
#[derive(Debug, thiserror::Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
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
    #[error("finalizer: {0}")]
    Finalizer(String),
    /// `deletionPolicy: Delete` on a data-bearing kind without `spec.deleteOptions`.
    #[error(
        "deletionPolicy is Delete on a data-bearing kind: set spec.deleteOptions to confirm what is destroyed, or switch to Orphan"
    )]
    DeleteOptionsRequired,
    /// Another resource of a singleton kind manages the same box through the same ProviderConfig.
    #[error("{other} manages the same box settings; one resource per ProviderConfig")]
    Conflict { other: String },
    /// A create job is still running on the box past the wait; checked again next reconcile.
    #[error("job {} is still running on the box", .0.0)]
    JobPending(JobId),
    /// The kind admits `managementPolicies: [Observe]` only.
    #[error("this kind is observe-only: managementPolicies may name Observe alone")]
    ObserveOnly,
    /// The update was applied but the hook after it failed; the box may need the call by hand.
    #[error("hook {hook} after the update failed: {message}")]
    Hook { hook: String, message: String },
}
