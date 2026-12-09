//! Resource state read from the controllers' reflector stores on every scrape: how many of each
//! kind are in each condition state, and each resource's conditions as 0/1.

use std::fmt;

use kube::{ResourceExt, runtime::reflector::Store};
use parking_lot::Mutex;
use prometheus_client::{
    collector::Collector,
    encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric},
    metrics::{MetricType, gauge::ConstGauge},
};
use strum::IntoEnumIterator;

use crate::crd::{ConditionStatus, ConditionType, Managed};

/// One resource's conditions, as read from a store.
pub struct ResourceState {
    pub namespace: String,
    pub name: String,
    pub conditions: Vec<(ConditionType, ConditionStatus)>,
}

/// A reflector store of one kind, erased so the collector can hold them all.
pub trait StoreSnapshot: Send + Sync {
    fn kind(&self) -> &str;
    fn snapshot(&self) -> Vec<ResourceState>;
}

struct KindStore<K: Managed> {
    kind: String,
    store: Store<K>,
}

impl<K: Managed> StoreSnapshot for KindStore<K> {
    fn kind(&self) -> &str {
        &self.kind
    }

    fn snapshot(&self) -> Vec<ResourceState> {
        self.store
            .state()
            .iter()
            .map(|obj| ResourceState {
                namespace: obj.namespace().unwrap_or_default(),
                name: obj.name_any(),
                conditions: obj
                    .conditions()
                    .iter()
                    .map(|c| (c.type_, c.status))
                    .collect(),
            })
            .collect()
    }
}

/// Encodes `truenas_operator_resources{kind,condition,status}` (counts; every combination
/// present, 0 included, so panels never gap) and
/// `truenas_operator_resource_condition{kind,namespace,name,condition}` (1 for True, 0 for
/// False; an Unknown or absent condition is not emitted) from the registered stores.
#[derive(Default)]
pub struct ResourceCollector {
    stores: Mutex<Vec<Box<dyn StoreSnapshot>>>,
}

impl fmt::Debug for ResourceCollector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kinds: Vec<String> = self
            .stores
            .lock()
            .iter()
            .map(|s| s.kind().to_owned())
            .collect();
        f.debug_struct("ResourceCollector")
            .field("kinds", &kinds)
            .finish()
    }
}

impl ResourceCollector {
    pub fn register<K: Managed>(&self, store: Store<K>) {
        let kind = K::kind(&()).into_owned();
        self.stores.lock().push(Box::new(KindStore { kind, store }));
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct CountLabels {
    kind: String,
    condition: ConditionType,
    status: ConditionStatus,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ConditionLabels {
    kind: String,
    namespace: String,
    name: String,
    condition: ConditionType,
}

impl Collector for ResourceCollector {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        // Snapshot every store first so the two families describe the same instant and the
        // lock is not held while encoding.
        let snapshots: Vec<(String, Vec<ResourceState>)> = self
            .stores
            .lock()
            .iter()
            .map(|s| (s.kind().to_owned(), s.snapshot()))
            .collect();

        {
            let mut counts = encoder.encode_descriptor(
                "resources",
                "Managed resources by kind, condition and condition status",
                None,
                MetricType::Gauge,
            )?;
            for (kind, states) in &snapshots {
                for condition in ConditionType::iter() {
                    for status in ConditionStatus::iter() {
                        let n = states
                            .iter()
                            .filter(|s| s.conditions.contains(&(condition, status)))
                            .count();
                        let labels = CountLabels {
                            kind: kind.clone(),
                            condition,
                            status,
                        };
                        ConstGauge::new(n as i64).encode(counts.encode_family(&labels)?)?;
                    }
                }
            }
        }

        let mut per_resource = encoder.encode_descriptor(
            "resource_condition",
            "1 when the resource's condition is True, 0 when False",
            None,
            MetricType::Gauge,
        )?;
        for (kind, states) in &snapshots {
            for state in states {
                for (condition, status) in &state.conditions {
                    let value = match status {
                        ConditionStatus::True => 1,
                        ConditionStatus::False => 0,
                        ConditionStatus::Unknown => continue,
                    };
                    let labels = ConditionLabels {
                        kind: kind.clone(),
                        namespace: state.namespace.clone(),
                        name: state.name.clone(),
                        condition: *condition,
                    };
                    ConstGauge::new(value).encode(per_resource.encode_family(&labels)?)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use kube::runtime::{reflector, watcher};
    use serde_json::json;

    use crate::{kinds::SshSettings, metrics::Metrics};

    fn ssh(name: &str, ready: bool) -> SshSettings {
        serde_json::from_value(json!({
            "apiVersion": "system.truenas.vcc.sh/v1alpha1", "kind": "SshSettings",
            "metadata": {"name": name, "namespace": "n", "uid": name},
            "spec": {"forProvider": {}, "providerConfigRef": {"name": "default"}},
            "status": {"conditions": [
                {"type": "Ready", "status": if ready { "True" } else { "False" },
                 "reason": if ready { "Available" } else { "Unavailable" }, "message": ""}
            ]}
        }))
        .expect("valid SshSettings")
    }

    #[test]
    fn counts_and_per_resource_conditions_follow_the_store() {
        let m = Metrics::new();
        let (store, mut writer) = reflector::store::<SshSettings>();
        writer.apply_watcher_event(&watcher::Event::InitApply(ssh("a", true)));
        writer.apply_watcher_event(&watcher::Event::InitApply(ssh("b", false)));
        writer.apply_watcher_event(&watcher::Event::InitDone);
        m.register_store(store);

        let out = m.encode().unwrap();
        for line in [
            r#"truenas_operator_resources{kind="SshSettings",condition="Ready",status="true"} 1"#,
            r#"truenas_operator_resources{kind="SshSettings",condition="Ready",status="false"} 1"#,
            r#"truenas_operator_resources{kind="SshSettings",condition="Ready",status="unknown"} 0"#,
            r#"truenas_operator_resources{kind="SshSettings",condition="Synced",status="true"} 0"#,
            r#"truenas_operator_resource_condition{kind="SshSettings",namespace="n",name="a",condition="Ready"} 1"#,
            r#"truenas_operator_resource_condition{kind="SshSettings",namespace="n",name="b",condition="Ready"} 0"#,
        ] {
            assert!(out.contains(line), "missing {line}\n{out}");
        }
        // An absent condition is not emitted (b has no Synced condition yet).
        assert!(!out.contains(r#"name="b",condition="Synced""#), "{out}");

        writer.apply_watcher_event(&watcher::Event::Delete(ssh("a", true)));
        let out = m.encode().unwrap();
        assert!(
            out.contains(
                r#"truenas_operator_resources{kind="SshSettings",condition="Ready",status="true"} 0"#
            ),
            "{out}"
        );
        assert!(!out.contains(r#"name="a""#), "{out}");
    }
}
