//! TrueNAS configuration as Kubernetes custom resources.
//!
//! Every managed kind follows the Crossplane managed-resource conventions (`spec.forProvider`,
//! `spec.managementPolicies`, `spec.providerConfigRef`, `status.atProvider`, `Ready`/`Synced`/
//! `UpToDate` conditions, an `external-name` annotation) without requiring Crossplane.
//!
//! - [`crd`]: the shared custom-resource types and the `ProviderConfig` CRD.
//! - [`compare`], [`refs`], [`secrets`]: desired against observed, `…Ref` and `…SecretRef`
//!   resolution, all over JSON so one implementation serves every kind.
//! - [`external`]: observe, create, update and delete on the box, generic over a kind.
//! - [`reconcile`]: the managed-resource lifecycle, one implementation for every kind;
//!   [`provider`]: `ProviderConfig` to a connected client; [`metrics`] and [`http`]: what
//!   Prometheus and the kubelet see.
//! - [`kind`]: what the build knows about a kind; [`kinds`]: the kinds themselves, generated
//!   from `kinds.toml` and the API dump.
//! - [`logging`]: the process-wide tracing subscriber; [`yaml`]: YAML a YAML 1.1 reader agrees
//!   with.

pub mod compare;
pub mod crd;
pub mod error;
pub mod external;
pub mod hooks;
pub mod http;
pub mod kind;
#[macro_use]
pub mod kinds;
// After `kinds`: `export` uses the generated `for_each_kind!`, which is textually scoped.
#[cfg(feature = "diff")]
pub mod diff;
pub mod export;
#[cfg(feature = "import")]
pub mod import;
pub mod logging;
#[cfg(feature = "diff")]
pub mod manifests;
pub mod metrics;
pub mod provider;
pub mod reconcile;
pub mod refs;
pub mod secrets;
pub mod yaml;

pub use error::Error;

/// The operator's domain: API group of [`ProviderConfig`](crd::ProviderConfig) and the prefix of
/// every annotation, label and finalizer. The managed kinds live in groups under it.
pub const DOMAIN: &str = "truenas.vcc.sh";
/// Field manager used for status and annotation patches.
pub const MANAGER: &str = "truenas-operator";
/// Finalizer placed on managed resources.
pub const FINALIZER: &str = "truenas.vcc.sh/managed";

/// The API areas the managed kinds are grouped by; each is `<area>.truenas.vcc.sh`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, strum::Display, strum::EnumIter, strum::EnumString,
)]
#[strum(serialize_all = "snake_case")]
pub enum Area {
    Storage,
    Sharing,
    Accounts,
    System,
    Network,
    Virt,
    Apps,
}

/// The API group of an area's kinds.
pub fn group(area: Area) -> String {
    format!("{area}.{DOMAIN}")
}

/// Annotations the operator reads and writes. Same meanings as Crossplane's `external-name`,
/// `paused` and `poll-interval`, under this operator's own domain.
pub mod annotations {
    /// Id of the box object a resource manages (an integer id as decimal, a dataset path, a
    /// service name); set it to adopt an existing object.
    pub const EXTERNAL_NAME: &str = "truenas.vcc.sh/external-name";
    /// `"true"` stops reconciling the resource until removed.
    pub const PAUSED: &str = "truenas.vcc.sh/paused";
    /// Per-resource drift poll interval (humantime), overriding the operator's default.
    pub const POLL_INTERVAL: &str = "truenas.vcc.sh/poll-interval";
    /// RFC 3339 time of the last create attempt, written before the call.
    pub const EXTERNAL_CREATE_PENDING: &str = "truenas.vcc.sh/external-create-pending";
    /// RFC 3339 time the last create's id was recorded, written with `external-name`.
    pub const EXTERNAL_CREATE_SUCCEEDED: &str = "truenas.vcc.sh/external-create-succeeded";
    /// RFC 3339 time the last create was reported failed by the box.
    pub const EXTERNAL_CREATE_FAILED: &str = "truenas.vcc.sh/external-create-failed";
    /// Id of the job a create submitted and has not yet seen finish; the next reconcile waits
    /// for it instead of creating again.
    pub const EXTERNAL_CREATE_JOB: &str = "truenas.vcc.sh/external-create-job";

    /// Every annotation, for tests and docs.
    pub const ALL: [&str; 7] = [
        EXTERNAL_NAME,
        PAUSED,
        POLL_INTERVAL,
        EXTERNAL_CREATE_PENDING,
        EXTERNAL_CREATE_SUCCEEDED,
        EXTERNAL_CREATE_FAILED,
        EXTERNAL_CREATE_JOB,
    ];
}

#[cfg(test)]
mod tests {
    use kube::Resource;
    use strum::IntoEnumIterator;

    use super::*;

    #[test]
    fn groups_hang_off_the_domain() {
        assert_eq!(group(Area::Storage), "storage.truenas.vcc.sh");
        assert_eq!(group(Area::Virt), "virt.truenas.vcc.sh");
        assert_eq!(crd::ProviderConfig::group(&()), DOMAIN);
        for area in Area::iter() {
            assert!(group(area).ends_with(&format!(".{DOMAIN}")));
        }
        for key in annotations::ALL.iter().chain([&FINALIZER]) {
            assert_eq!(key.split_once('/').map(|(g, _)| g), Some(DOMAIN), "{key}");
        }
    }
}
