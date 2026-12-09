//! Typed client for the TrueNAS JSON-RPC API.
//!
//! `types` and `op` are generated at build time from the vendored API dump under `specs/`;
//! see `build.rs`. Nothing in them is written by hand.

/// Every model the API's methods accept or return, one Rust type each.
// typify's untagged enums for the API's unions carry variants of very different sizes; boxing
// them is typify's call, not something to patch in generated output.
#[allow(clippy::large_enum_variant)]
pub mod types {
    include!(concat!(env!("OUT_DIR"), "/types.rs"));
}

/// One module per API service, one unit struct per method, each implementing
/// [`Operation`](operation::Operation).
pub mod op {
    include!(concat!(env!("OUT_DIR"), "/op.rs"));
}

#[cfg(not(truenas_api_fixture))]
pub mod client;
pub mod datetime;
#[cfg(not(truenas_api_fixture))]
pub mod error;
pub mod job;
#[cfg(not(truenas_api_fixture))]
pub mod metrics;
pub mod operation;
pub mod protocol;
pub mod secret;
#[cfg(feature = "spec")]
pub mod spec;

#[cfg(not(truenas_api_fixture))]
pub use client::{
    Client, ClientBuilder, ClientState, Credentials, Endpoint, JobHandle, JobProgress,
    ReconnectConfig, RetryPolicy, SessionInfo,
};
#[cfg(not(truenas_api_fixture))]
pub use error::{ApiError, Error, Result};
#[cfg(not(truenas_api_fixture))]
pub use metrics::Metrics;

include!(concat!(env!("OUT_DIR"), "/version.rs"));

/// The WebSocket path of the pinned API version, `/api/v25.10.5`. A box serves its own version
/// and the earlier ones it still carries; one that lacks this path refuses the upgrade.
pub fn api_path() -> String {
    format!("/api/{API_VERSION}")
}
