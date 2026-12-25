//! The custom-resource types every managed kind shares, and the `ProviderConfig` CRD.

use chrono::{SecondsFormat, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod managed;
pub mod provider_config;

pub use managed::*;
pub use provider_config::{ProviderConfig, ProviderConfigSpec, ProviderConfigStatus};

/// Reference to a `ProviderConfig` in the resource's namespace.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigRef {
    pub name: String,
}

impl Default for ProviderConfigRef {
    fn default() -> Self {
        Self {
            name: "default".into(),
        }
    }
}

/// Key in a Secret.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyRef {
    /// Secret in the resource's namespace.
    pub name: String,
    /// Key holding the value.
    #[serde(default = "SecretKeyRef::default_key")]
    pub key: String,
}

impl SecretKeyRef {
    pub const DEFAULT_KEY: &str = "api-key";

    fn default_key() -> String {
        Self::DEFAULT_KEY.into()
    }
}

/// Reference to another resource of this operator, in the same namespace.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRef {
    pub name: String,
}

/// A Secret whose value was sent to the box, and the version that was sent. No value and no
/// hash: an edit to the Secret changes its `resourceVersion`, which is all the operator needs.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppliedSecret {
    pub name: String,
    pub resource_version: String,
}

/// What the operator may do to the box object. Crossplane semantics: `*` is everything, an
/// empty list pauses reconciliation.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, strum::EnumString,
)]
pub enum ManagementPolicy {
    #[serde(rename = "*")]
    #[strum(serialize = "*")]
    All,
    Observe,
    Create,
    Update,
    Delete,
    LateInitialize,
}

/// The `managementPolicies` list with its default of `["*"]`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(transparent)]
pub struct ManagementPolicies(pub Vec<ManagementPolicy>);

impl Default for ManagementPolicies {
    fn default() -> Self {
        Self(vec![ManagementPolicy::All])
    }
}

impl ManagementPolicies {
    pub fn allows(&self, policy: ManagementPolicy) -> bool {
        self.0
            .iter()
            .any(|p| *p == ManagementPolicy::All || *p == policy)
    }

    pub fn is_paused(&self) -> bool {
        self.0.is_empty()
    }

    pub fn observe_only(&self) -> bool {
        !self.is_paused()
            && !self.allows(ManagementPolicy::Create)
            && !self.allows(ManagementPolicy::Update)
            && !self.allows(ManagementPolicy::Delete)
    }
}

/// What happens to the box object when the custom resource is deleted. Defaults to `Orphan`:
/// deleting a resource never removes anything from the box unless asked.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum DeletionPolicy {
    #[default]
    Orphan,
    Delete,
}

/// The conditions every managed resource reports. Sorted in this order in `status.conditions`.
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Serialize,
    JsonSchema,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    strum::IntoStaticStr,
    strum::EnumIter,
)]
pub enum ConditionType {
    /// The box object exists.
    Ready,
    /// The last reconcile completed.
    Synced,
    /// The box object matches `forProvider`.
    UpToDate,
}

/// `metav1.ConditionStatus`.
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Serialize,
    JsonSchema,
    PartialEq,
    Eq,
    Hash,
    strum::IntoStaticStr,
    strum::EnumIter,
)]
#[strum(serialize_all = "lowercase")]
pub enum ConditionStatus {
    True,
    False,
    Unknown,
}

impl From<bool> for ConditionStatus {
    fn from(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }
}

/// Why a condition has its status.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum Reason {
    Available,
    Unavailable,
    ReconcileSuccess,
    ReconcileError,
    ReconcilePaused,
    InSync,
    Drift,
    UpdateNotAllowed,
    /// A referenced resource or Secret does not exist yet; the operator is waiting for it.
    ReferenceNotReady,
    /// A create started but its result was never recorded; the resource stays untouched until
    /// a human sets the external name or deletes it.
    CreateIncomplete,
    /// A create or update job is still running on the box.
    JobPending,
    /// `deletionPolicy: Delete` on a data-bearing kind without `spec.deleteOptions`: nothing
    /// is destroyed until the options are added or the policy switched to `Orphan`.
    DeleteOptionsRequired,
    /// Two resources manage the same singleton through the same ProviderConfig.
    Conflict,
    /// The box does not serve the pinned API version.
    ApiVersionUnsupported,
    /// The kind admits `Observe` only and the policies ask for a write.
    ObserveOnly,
    /// The update succeeded but a hook after it (`ui-restart`, `service-reload`) failed.
    HookFailed,
    /// The resource is being deleted and its delete would reach the box, but other resources
    /// still reference it; it waits until they are gone.
    DependentsExist,
}

/// The CRD with `managementPolicies` narrowed to `Observe` when the kind is observe-only; the
/// API server then refuses a write policy before the reconciler ever sees it.
pub fn restrict_observe_only(
    mut crd: k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition,
    observe_only: bool,
) -> k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition {
    use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::{
        JSON, JSONSchemaPropsOrArray,
    };
    if !observe_only {
        return crd;
    }
    for version in &mut crd.spec.versions {
        let Some(policies) = version
            .schema
            .as_mut()
            .and_then(|s| s.open_api_v3_schema.as_mut())
            .and_then(|s| s.properties.as_mut())
            .and_then(|p| p.get_mut("spec"))
            .and_then(|s| s.properties.as_mut())
            .and_then(|p| p.get_mut("managementPolicies"))
        else {
            continue;
        };
        // The API server checks a default against its schema, so the default must move with
        // the enum; it also makes an omitted field mean the one policy the kind accepts.
        policies.default = Some(JSON(serde_json::json!(["Observe"])));
        if let Some(JSONSchemaPropsOrArray::Schema(schema)) = policies.items.as_mut() {
            schema.enum_ = Some(vec![JSON(serde_json::json!("Observe"))]);
        }
    }
    crd
}

/// A status condition, in the shape of `metav1.Condition`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub type_: ConditionType,
    pub status: ConditionStatus,
    pub reason: Reason,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}

impl Condition {
    pub fn new(
        type_: ConditionType,
        status: impl Into<ConditionStatus>,
        reason: Reason,
        message: impl Into<String>,
    ) -> Self {
        Self {
            type_,
            status: status.into(),
            reason,
            message: message.into(),
            last_transition_time: None,
            observed_generation: None,
        }
    }

    pub fn is_true(&self) -> bool {
        self.status == ConditionStatus::True
    }
}

/// Merge new conditions into the existing list, keeping `lastTransitionTime` where status and
/// reason did not change.
pub fn merge_conditions(
    existing: &[Condition],
    mut new: Vec<Condition>,
    generation: Option<i64>,
) -> Vec<Condition> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    for c in &mut new {
        c.observed_generation = generation;
        c.last_transition_time = existing
            .iter()
            .find(|e| e.type_ == c.type_ && e.status == c.status && e.reason == c.reason)
            .and_then(|e| e.last_transition_time.clone())
            .or_else(|| Some(now.clone()));
    }
    new.sort_by_key(|c| c.type_);
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_parse_with_their_wire_spellings() {
        assert_eq!("*".parse(), Ok(ManagementPolicy::All));
        assert_eq!("Observe".parse(), Ok(ManagementPolicy::Observe));
        assert_eq!(
            "LateInitialize".parse(),
            Ok(ManagementPolicy::LateInitialize)
        );
        assert!("observe".parse::<ManagementPolicy>().is_err());
    }

    #[test]
    fn default_policies_allow_everything() {
        let p = ManagementPolicies::default();
        assert!(p.allows(ManagementPolicy::Delete));
        assert!(!p.observe_only());
        let o = ManagementPolicies(vec![ManagementPolicy::Observe]);
        assert!(o.observe_only());
        assert!(!o.allows(ManagementPolicy::Update));
        assert!(ManagementPolicies(vec![]).is_paused());
    }

    #[test]
    fn policies_serialize_like_crossplane() {
        let json = serde_json::to_string(&ManagementPolicies::default()).unwrap();
        assert_eq!(json, r#"["*"]"#);
        let parsed: ManagementPolicies = serde_json::from_str(r#"["Observe","Update"]"#).unwrap();
        assert!(parsed.allows(ManagementPolicy::Update));
    }

    #[test]
    fn conditions_serialize_like_metav1() {
        let c = Condition::new(
            ConditionType::UpToDate,
            false,
            Reason::DeleteOptionsRequired,
            "x",
        );
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({
                "type": "UpToDate", "status": "False", "reason": "DeleteOptionsRequired", "message": "x"
            })
        );
    }

    #[test]
    fn transition_time_survives_unchanged_conditions() {
        let old = vec![Condition {
            last_transition_time: Some("2026-01-01T00:00:00Z".into()),
            ..Condition::new(ConditionType::Ready, true, Reason::Available, "")
        }];
        let merged = merge_conditions(
            &old,
            vec![
                Condition::new(ConditionType::Synced, false, Reason::ReconcileError, "boom"),
                Condition::new(ConditionType::Ready, true, Reason::Available, "still fine"),
            ],
            Some(3),
        );
        assert_eq!(merged[0].type_, ConditionType::Ready);
        assert_eq!(
            merged[0].last_transition_time.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(merged[0].observed_generation, Some(3));
        assert!(merged[1].last_transition_time.is_some());
    }

    #[test]
    fn a_secret_key_ref_defaults_its_key() {
        let r: SecretKeyRef = serde_json::from_str(r#"{"name": "nas"}"#).unwrap();
        assert_eq!(r.key, "api-key");
    }
}
