//! `ProviderConfig`: how to reach one box and which key to log in with.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Condition, SecretKeyRef};

/// Connection to one TrueNAS box. Managed resources in the same namespace select it by name
/// through `spec.providerConfigRef`. The operator connects to the pinned API version only
/// (`truenas_api::API_VERSION`); a box that does not serve it is reported `Ready=False`.
#[derive(CustomResource, Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[kube(
    group = "truenas.vcc.sh",
    version = "v1alpha1",
    kind = "ProviderConfig",
    plural = "providerconfigs",
    namespaced,
    status = "ProviderConfigStatus",
    shortname = "tnpc",
    category = "truenas",
    printcolumn = r#"{"name":"URL","type":"string","jsonPath":".spec.url"}"#,
    printcolumn = r#"{"name":"Version","type":"string","jsonPath":".status.version"}"#,
    printcolumn = r#"{"name":"Hostname","type":"string","jsonPath":".status.hostname"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigSpec {
    /// The box, for example `https://nas.example.net` or `192.0.2.10:444`. `https://` is assumed
    /// when the scheme is missing.
    #[schemars(length(min = 1))]
    pub url: String,
    /// The user the API key belongs to.
    #[schemars(length(min = 1))]
    pub username: String,
    /// Secret holding the API key (key `api-key` unless said otherwise).
    pub api_key_secret_ref: SecretKeyRef,
    /// Accept the box's certificate without verification (factory self-signed certificate).
    #[serde(default)]
    pub insecure_skip_verify: bool,
    /// PEM certificates to trust in addition to the system roots, for a private CA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigStatus {
    /// The box's `system.version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}
