//! The shape shared by every managed kind, and the macro that stamps it out.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

/// Arbitrary JSON kept verbatim by the API server (`x-kubernetes-preserve-unknown-fields`).
/// Used for `status.atProvider`, which mirrors whatever the box returned, secrets redacted.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(transparent)]
pub struct Preserved(pub serde_json::Value);

impl JsonSchema for Preserved {
    fn schema_name() -> Cow<'static, str> {
        "Preserved".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "x-kubernetes-preserve-unknown-fields": true
        })
    }
}

/// `spec.deleteOptions` for a kind whose delete method takes none: never valid, so the
/// property is absent from the CRD.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum NoDeleteOptions {}

impl JsonSchema for NoDeleteOptions {
    fn schema_name() -> Cow<'static, str> {
        "NoDeleteOptions".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        // Never rendered: the macro skips the field when this is its type.
        json_schema!({ "type": "object" })
    }
}

/// Define a managed kind: the custom resource (spec, status, CRD metadata) and its
/// [`crate::reconcile::ManagedResource`] implementation.
///
/// `for_provider` is the `spec.forProvider` type, normally a generated newtype over JSON whose
/// schema the build derived from the API's create body; `delete_options` is the delete method's
/// options type, or [`NoDeleteOptions`].
// Used by the generated kinds (Task 2); the allow goes with them.
#[allow(unused_macros)]
macro_rules! managed_kind {
    (@define
        $(#[doc = $doc:literal])*
        group: $group:literal,
        kind: $kind:ident = $kind_lit:literal,
        plural: $plural:literal,
        shortname: $short:literal,
        spec: $spec:ident,
        status: $status:ident = $status_lit:literal,
        for_provider: $params:ty,
        delete_options: $opts:ty,
        schema_skip: [$($skip:meta)*]
    ) => {
        $(#[doc = $doc])*
        #[derive(
            ::kube::CustomResource,
            Clone,
            Debug,
            ::serde::Deserialize,
            ::serde::Serialize,
            ::schemars::JsonSchema,
        )]
        #[kube(
            group = $group,
            version = "v1alpha1",
            kind = $kind_lit,
            plural = $plural,
            shortname = $short,
            namespaced,
            status = $status_lit,
            category = "truenas",
            printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
            printcolumn = r#"{"name":"Synced","type":"string","jsonPath":".status.conditions[?(@.type==\"Synced\")].status"}"#,
            printcolumn = r#"{"name":"UpToDate","type":"string","jsonPath":".status.conditions[?(@.type==\"UpToDate\")].status"}"#,
            printcolumn = r#"{"name":"External-Name","type":"string","jsonPath":".status.externalName"}"#,
            printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
        )]
        #[serde(rename_all = "camelCase")]
        pub struct $spec {
            /// ProviderConfig in this namespace that reaches the box.
            #[serde(default)]
            pub provider_config_ref: $crate::crd::ProviderConfigRef,
            /// What the operator may do: `["*"]`, or any of `Observe`, `Create`, `Update`,
            /// `Delete`. `["Observe"]` adopts and reports without ever writing.
            #[serde(default)]
            pub management_policies: $crate::crd::ManagementPolicies,
            /// Whether deleting this resource deletes the box object. Default `Orphan`.
            #[serde(default)]
            pub deletion_policy: $crate::crd::DeletionPolicy,
            /// Options passed verbatim to the delete call. A data-bearing kind is deleted only
            /// when this is present.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            $(#[$skip])*
            pub delete_options: Option<$opts>,
            /// The box object, in the API's own shape. Fields ending in `Ref`/`Refs` name
            /// resources of this operator instead of box ids; `…SecretRef` fields name Secrets.
            pub for_provider: $params,
        }

        #[derive(Clone, Debug, Default, ::serde::Deserialize, ::serde::Serialize, ::schemars::JsonSchema)]
        #[serde(rename_all = "camelCase")]
        pub struct $status {
            /// The box's current object, secrets redacted.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub at_provider: Option<$crate::crd::Preserved>,
            /// Id of the managed box object.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub external_name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub observed_generation: Option<i64>,
            #[serde(default)]
            pub conditions: Vec<$crate::crd::Condition>,
            /// The Secrets whose values were last sent, by `resourceVersion`.
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            pub applied_secrets: Vec<$crate::crd::AppliedSecret>,
        }

        impl $crate::crd::Managed for $kind {
            type ForProvider = $params;
            type DeleteOptions = $opts;

            fn for_provider(&self) -> &Self::ForProvider {
                &self.spec.for_provider
            }
            fn delete_options(&self) -> Option<&Self::DeleteOptions> {
                self.spec.delete_options.as_ref()
            }
            fn provider_config_ref(&self) -> &$crate::crd::ProviderConfigRef {
                &self.spec.provider_config_ref
            }
            fn management_policies(&self) -> &$crate::crd::ManagementPolicies {
                &self.spec.management_policies
            }
            fn deletion_policy(&self) -> $crate::crd::DeletionPolicy {
                self.spec.deletion_policy
            }
            fn status_external_name(&self) -> Option<&str> {
                self.status.as_ref()?.external_name.as_deref()
            }
            fn conditions(&self) -> &[$crate::crd::Condition] {
                self.status
                    .as_ref()
                    .map(|s| s.conditions.as_slice())
                    .unwrap_or_default()
            }
            fn applied_secrets(&self) -> &[$crate::crd::AppliedSecret] {
                self.status
                    .as_ref()
                    .map(|s| s.applied_secrets.as_slice())
                    .unwrap_or_default()
            }
        }
    };
    // With `delete_options`: the delete method takes options, so `spec.deleteOptions` exists.
    (
        $(#[doc = $doc:literal])*
        group: $group:literal,
        kind: $kind:ident = $kind_lit:literal,
        plural: $plural:literal,
        shortname: $short:literal,
        spec: $spec:ident,
        status: $status:ident = $status_lit:literal,
        for_provider: $params:ty,
        delete_options: $opts:ty $(,)?
    ) => {
        $crate::crd::managed::managed_kind!(@define
            $(#[doc = $doc])*
            group: $group, kind: $kind = $kind_lit, plural: $plural, shortname: $short,
            spec: $spec, status: $status = $status_lit, for_provider: $params,
            delete_options: $opts, schema_skip: []
        );
    };
    // Without: the field is kept (so `Managed` has one shape) but left out of the CRD schema.
    (
        $(#[doc = $doc:literal])*
        group: $group:literal,
        kind: $kind:ident = $kind_lit:literal,
        plural: $plural:literal,
        shortname: $short:literal,
        spec: $spec:ident,
        status: $status:ident = $status_lit:literal,
        for_provider: $params:ty $(,)?
    ) => {
        $crate::crd::managed::managed_kind!(@define
            $(#[doc = $doc])*
            group: $group, kind: $kind = $kind_lit, plural: $plural, shortname: $short,
            spec: $spec, status: $status = $status_lit, for_provider: $params,
            delete_options: $crate::crd::NoDeleteOptions, schema_skip: [schemars(skip)]
        );
    };
}
#[allow(unused_imports)]
pub(crate) use managed_kind;

/// The fields every managed custom resource has; implemented by [`managed_kind!`].
pub trait Managed:
    kube::Resource<DynamicType = (), Scope = kube::core::NamespaceResourceScope>
    + kube::CustomResourceExt
    + Clone
    + serde::de::DeserializeOwned
    + Serialize
    + std::fmt::Debug
    + Send
    + Sync
    + 'static
{
    /// The `spec.forProvider` type.
    type ForProvider: Serialize + serde::de::DeserializeOwned + Clone + Send + Sync;
    /// The `spec.deleteOptions` type.
    type DeleteOptions: Serialize + serde::de::DeserializeOwned + Clone + Send + Sync;

    fn for_provider(&self) -> &Self::ForProvider;
    fn delete_options(&self) -> Option<&Self::DeleteOptions>;
    fn provider_config_ref(&self) -> &super::ProviderConfigRef;
    fn management_policies(&self) -> &super::ManagementPolicies;
    fn deletion_policy(&self) -> super::DeletionPolicy;
    fn status_external_name(&self) -> Option<&str>;
    fn conditions(&self) -> &[super::Condition];
    fn applied_secrets(&self) -> &[super::AppliedSecret];

    /// The box id: the annotation first, then what status recorded.
    fn external_name(&self) -> Option<String> {
        use kube::ResourceExt;
        self.annotations()
            .get(crate::annotations::EXTERNAL_NAME)
            .cloned()
            .or_else(|| self.status_external_name().map(str::to_owned))
    }
}

#[cfg(test)]
mod tests {
    use kube::CustomResourceExt;

    use super::*;

    managed_kind! {
        /// A kind that exists only to exercise the macro.
        group: "system.truenas.vcc.sh",
        kind: Probe = "Probe",
        plural: "probes",
        shortname: "tnprobe",
        spec: ProbeSpec,
        status: ProbeStatus = "ProbeStatus",
        for_provider: Preserved,
    }

    #[test]
    fn the_macro_builds_a_structural_crd_without_delete_options() {
        let crd = serde_json::to_value(Probe::crd()).unwrap();
        assert_eq!(crd["spec"]["group"], "system.truenas.vcc.sh");
        assert_eq!(crd["spec"]["names"]["categories"][0], "truenas");
        let spec = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
        assert!(spec["properties"].get("deleteOptions").is_none(), "{spec}");
        assert_eq!(
            spec["properties"]["forProvider"]["x-kubernetes-preserve-unknown-fields"],
            true
        );
        assert_eq!(spec["required"], serde_json::json!(["forProvider"]));
        let status =
            &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["status"];
        assert_eq!(status["properties"]["appliedSecrets"]["type"], "array");
    }
}
