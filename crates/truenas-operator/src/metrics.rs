//! Prometheus metrics: one registry with the operator's families (`truenas_operator_*`) and the
//! shared client families (`truenas_client_*`) every box client records into.
//!
//! Metric names and labels are a public contract (dashboards and alerts match on them): add,
//! never rename. Labels never carry a URL, a box id, a hostname or a secret.

use std::{
    borrow::Cow,
    collections::HashMap,
    fmt::{self, Write as _},
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use prometheus_client::{
    encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder, text},
    metrics::{counter::Counter, family::Family, gauge::Gauge, histogram::Histogram},
    registry::{Registry, Unit},
};
use strum::IntoStaticStr;

use crate::{
    Error,
    crd::{ConditionStatus, ConditionType},
    metrics::resources::ResourceCollector,
};

pub mod resources;

/// Prefix of every operator series.
pub const PREFIX: &str = "truenas_operator";
/// Histogram buckets for a reconcile, in seconds: one box round trip is tens of milliseconds,
/// a create with references a few seconds, a job-backed one up to minutes.
pub const RECONCILE_BUCKETS: [f64; 11] =
    [0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 300.0];

/// How a reconcile ended.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum ReconcileOutcome {
    Ok,
    Error,
    Paused,
}

/// A box call that changed something.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum ExternalAction {
    Create,
    Update,
    Delete,
}

impl EncodeLabelValue for ReconcileOutcome {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for ExternalAction {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for ConditionType {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for ConditionStatus {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabels {
    kind: Cow<'static, str>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ReconcileLabels {
    kind: Cow<'static, str>,
    outcome: ReconcileOutcome,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ErrorLabels {
    kind: Cow<'static, str>,
    reason: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ActionLabels {
    kind: Cow<'static, str>,
    action: ExternalAction,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ResourceLabels {
    kind: Cow<'static, str>,
    namespace: String,
    name: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderLabels {
    namespace: String,
    name: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderInfoLabels {
    namespace: String,
    name: String,
    version: String,
}

/// The registry and every family the operator records into. One per process, shared through
/// `Context`; the HTTP server encodes it on each scrape.
#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    /// The box client families (`truenas_client_*`); every ProviderConfig's client records
    /// into the same series.
    pub client: truenas_api::Metrics,
    reconciles: Family<ReconcileLabels, Counter>,
    reconcile_duration: Family<KindLabels, Histogram>,
    reconcile_errors: Family<ErrorLabels, Counter>,
    external_actions: Family<ActionLabels, Counter>,
    resource_last_reconcile: Family<ResourceLabels, Gauge<f64, AtomicU64>>,
    provider_ready: Family<ProviderLabels, Gauge>,
    provider_info: Family<ProviderInfoLabels, Gauge>,
    /// The `provider_info` series currently exposed per provider, so a version change or an
    /// outage removes the old series instead of leaving it at 1 beside the new one.
    provider_versions: Mutex<HashMap<(String, String), String>>,
    controller_stream_errors: Family<KindLabels, Counter>,
    /// Reads every registered reflector store on each scrape (`resources`,
    /// `resource_condition`).
    resources: Arc<ResourceCollector>,
}

impl Default for Metrics {
    fn default() -> Self {
        let mut registry = Registry::default();
        let client = truenas_api::Metrics::new(&mut registry);
        let ops = registry.sub_registry_with_prefix(PREFIX);

        let reconciles = Family::<ReconcileLabels, Counter>::default();
        ops.register(
            "reconciles",
            "Reconciles by kind and outcome",
            reconciles.clone(),
        );
        let reconcile_duration = Family::<KindLabels, Histogram>::new_with_constructor(|| {
            Histogram::new(RECONCILE_BUCKETS)
        });
        ops.register_with_unit(
            "reconcile_duration",
            "Duration of a reconcile, paused ones included",
            Unit::Seconds,
            reconcile_duration.clone(),
        );
        let reconcile_errors = Family::<ErrorLabels, Counter>::default();
        ops.register(
            "reconcile_errors",
            "Failed reconciles by kind and error reason",
            reconcile_errors.clone(),
        );
        let external_actions = Family::<ActionLabels, Counter>::default();
        ops.register(
            "external_actions",
            "Box objects created, updated or deleted by the operator",
            external_actions.clone(),
        );
        let resource_last_reconcile = Family::<ResourceLabels, Gauge<f64, AtomicU64>>::default();
        ops.register_with_unit(
            "resource_last_reconcile_timestamp",
            "Unix time of the last completed reconcile of a resource",
            Unit::Seconds,
            resource_last_reconcile.clone(),
        );
        let provider_ready = Family::<ProviderLabels, Gauge>::default();
        ops.register(
            "provider_ready",
            "1 when the ProviderConfig's box answered the last check, else 0",
            provider_ready.clone(),
        );
        let provider_info = Family::<ProviderInfoLabels, Gauge>::default();
        ops.register(
            "provider_info",
            "TrueNAS version of a reachable ProviderConfig's box",
            provider_info.clone(),
        );
        let controller_stream_errors = Family::<KindLabels, Counter>::default();
        ops.register(
            "controller_stream_errors",
            "Controller watch stream errors by kind (not reconcile failures)",
            controller_stream_errors.clone(),
        );
        let resources = Arc::new(ResourceCollector::default());
        ops.register_collector(Box::new(resources.clone()));

        Self {
            registry,
            client,
            reconciles,
            reconcile_duration,
            reconcile_errors,
            external_actions,
            resource_last_reconcile,
            provider_ready,
            provider_info,
            provider_versions: Mutex::new(HashMap::new()),
            controller_stream_errors,
            resources,
        }
    }
}

impl Metrics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The registry in the OpenMetrics text format.
    pub fn encode(&self) -> Result<String, fmt::Error> {
        let mut out = String::new();
        text::encode(&mut out, &self.registry)?;
        Ok(out)
    }

    /// A reconcile of `kind` ended with `outcome` after `elapsed`.
    pub fn reconciled(
        &self,
        kind: impl Into<Cow<'static, str>>,
        outcome: ReconcileOutcome,
        elapsed: Duration,
    ) {
        let kind = kind.into();
        self.reconciles
            .get_or_create(&ReconcileLabels {
                kind: kind.clone(),
                outcome,
            })
            .inc();
        self.reconcile_duration
            .get_or_create(&KindLabels { kind })
            .observe(elapsed.as_secs_f64());
    }

    /// A reconcile of `kind` failed with `err`; the reason is the error's variant.
    pub fn reconcile_error(&self, kind: impl Into<Cow<'static, str>>, err: &Error) {
        self.reconcile_errors
            .get_or_create(&ErrorLabels {
                kind: kind.into(),
                reason: err.into(),
            })
            .inc();
    }

    /// The operator changed a box object.
    pub fn external_action(&self, kind: impl Into<Cow<'static, str>>, action: ExternalAction) {
        self.external_actions
            .get_or_create(&ActionLabels {
                kind: kind.into(),
                action,
            })
            .inc();
    }

    /// A resource completed a reconcile at `at`.
    pub fn resource_reconciled(
        &self,
        kind: impl Into<Cow<'static, str>>,
        namespace: &str,
        name: &str,
        at: SystemTime,
    ) {
        let unix = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        self.resource_last_reconcile
            .get_or_create(&ResourceLabels {
                kind: kind.into(),
                namespace: namespace.to_string(),
                name: name.to_string(),
            })
            .set(unix);
    }

    /// A resource left the cluster: drop its per-resource series.
    pub fn resource_gone(&self, kind: impl Into<Cow<'static, str>>, namespace: &str, name: &str) {
        self.resource_last_reconcile.remove(&ResourceLabels {
            kind: kind.into(),
            namespace: namespace.to_string(),
            name: name.to_string(),
        });
    }

    /// A ProviderConfig was checked: `ready` with the box's `version`, or not. An unreachable
    /// provider keeps no `provider_info` series, stale or otherwise.
    pub fn provider(&self, namespace: &str, name: &str, ready: bool, version: Option<&str>) {
        self.provider_ready
            .get_or_create(&ProviderLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
            })
            .set(i64::from(ready));
        let key = (namespace.to_string(), name.to_string());
        let current = version.filter(|_| ready).map(str::to_string);
        let previous = {
            let mut versions = self.provider_versions.lock();
            match &current {
                Some(v) => versions.insert(key, v.clone()),
                None => versions.remove(&key),
            }
        };
        if let Some(old) = previous.filter(|old| Some(old) != current.as_ref()) {
            self.provider_info.remove(&ProviderInfoLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
                version: old,
            });
        }
        if let Some(v) = current {
            self.provider_info
                .get_or_create(&ProviderInfoLabels {
                    namespace: namespace.to_string(),
                    name: name.to_string(),
                    version: v,
                })
                .set(1);
        }
    }

    /// Read `kind`'s resources from `store` on every scrape (counts by condition, and each
    /// resource's conditions).
    pub fn register_store<K: crate::crd::Managed>(
        &self,
        store: kube::runtime::reflector::Store<K>,
    ) {
        self.resources.register(store);
    }

    /// A ProviderConfig left the cluster: drop its series so a stale `provider_ready=0` cannot
    /// keep an alert firing for an object that no longer exists.
    pub fn provider_gone(&self, namespace: &str, name: &str) {
        let key = (namespace.to_string(), name.to_string());
        self.provider_ready.remove(&ProviderLabels {
            namespace: namespace.to_string(),
            name: name.to_string(),
        });
        if let Some(version) = self.provider_versions.lock().remove(&key) {
            self.provider_info.remove(&ProviderInfoLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
                version,
            });
        }
    }

    /// A controller's watch stream reported an error that was not a reconcile failure.
    pub fn stream_error(&self, kind: impl Into<Cow<'static, str>>) {
        self.controller_stream_errors
            .get_or_create(&KindLabels { kind: kind.into() })
            .inc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_outcome_and_duration_are_recorded() {
        let m = Metrics::new();
        m.reconciled(
            "Dataset",
            ReconcileOutcome::Error,
            Duration::from_millis(120),
        );
        let out = m.encode().unwrap();
        assert!(
            out.contains(r#"truenas_operator_reconciles_total{kind="Dataset",outcome="error"} 1"#),
            "{out}"
        );
        assert!(
            out.contains(r#"truenas_operator_reconcile_duration_seconds_count{kind="Dataset"} 1"#),
            "{out}"
        );
    }

    #[test]
    fn error_reasons_are_the_variant_names() {
        let m = Metrics::new();
        m.reconcile_error("Dataset", &Error::DeleteOptionsRequired);
        m.reconcile_error("SshSettings", &Error::Conflict { other: "x".into() });
        let out = m.encode().unwrap();
        assert!(
            out.contains(
                r#"reconcile_errors_total{kind="Dataset",reason="delete_options_required"} 1"#
            ),
            "{out}"
        );
        assert!(
            out.contains(r#"reconcile_errors_total{kind="SshSettings",reason="conflict"} 1"#),
            "{out}"
        );
    }

    #[test]
    fn provider_info_follows_the_version_and_readiness() {
        let m = Metrics::new();
        m.provider("truenas-system", "default", true, Some("TrueNAS-25.10.5"));
        let out = m.encode().unwrap();
        assert!(
            out.contains(r#"truenas_operator_provider_info{namespace="truenas-system",name="default",version="TrueNAS-25.10.5"} 1"#),
            "{out}"
        );
        m.provider("truenas-system", "default", true, Some("TrueNAS-25.10.6"));
        let out = m.encode().unwrap();
        assert!(!out.contains("TrueNAS-25.10.5"), "{out}");
        m.provider("truenas-system", "default", false, None);
        let out = m.encode().unwrap();
        assert!(!out.contains("provider_info{"), "{out}");
        assert!(
            out.contains(r#"provider_ready{namespace="truenas-system",name="default"} 0"#),
            "{out}"
        );
        m.provider_gone("truenas-system", "default");
        assert!(!m.encode().unwrap().contains("provider_ready{"));
    }

    #[test]
    fn client_series_share_the_registry_under_their_own_prefix() {
        let m = Metrics::new();
        let out = m.encode().unwrap();
        assert!(out.contains("truenas_client_connected"), "{out}");
        assert!(!out.contains("truenas_operator_truenas_client"), "{out}");
    }
}
