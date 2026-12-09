//! The managed kinds: the ones the build generates from `kinds.toml`, `SystemService` and `App`.

pub mod app;
pub mod system_service;

pub use app::{App, AppState};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::CustomResourceExt;
pub use system_service::{ServiceName, SystemService};

use crate::{
    crd::managed::managed_kind,
    kind::{Hook, Identity, Kind, Method, Methods, Mode, Overlay, Ref, Roles, schema_newtype},
};

include!(concat!(env!("OUT_DIR"), "/kinds.rs"));
