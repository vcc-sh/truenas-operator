//! Typed client for the TrueNAS JSON-RPC API.
//!
//! `types` and `op` are generated at build time from the vendored API dump under `specs/`;
//! see `build.rs`. Nothing in them is written by hand.

#![allow(clippy::large_enum_variant)]

/// Every model the API's methods accept or return, one Rust type each.
pub mod types {
    include!(concat!(env!("OUT_DIR"), "/types.rs"));
}

/// One module per API service, one unit struct per method, each implementing
/// [`Operation`](operation::Operation).
pub mod op {
    include!(concat!(env!("OUT_DIR"), "/op.rs"));
}

pub mod operation;
pub mod secret;
