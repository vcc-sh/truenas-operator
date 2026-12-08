//! Smoke checks on the crate as built from the vendored dump.

#![cfg(not(truenas_api_fixture))]

use serde_json::json;
use truenas_api::{op, operation::Operation};

#[test]
fn vendored_dump_is_whole() {
    let spec = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/specs/v25.10.5.json"))
        .unwrap();
    let dump: serde_json::Value = serde_json::from_str(&spec).unwrap();
    let methods: Vec<&str> = dump["methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(op::ALL, methods.as_slice());
    assert_eq!(<op::core::Ping as Operation>::METHOD, "core.ping");
    let jobs: Vec<bool> = vec![
        <op::pool::Create as Operation>::JOB,
        <op::core::Ping as Operation>::JOB,
    ];
    assert_eq!(jobs, [true, false]);
}

#[test]
fn query_result_accepts_a_list_of_entries() {
    let r: <op::pool::Query as Operation>::Result = serde_json::from_value(json!([])).unwrap();
    assert_eq!(serde_json::to_value(r).unwrap(), json!([]));
}

#[test]
fn api_version_is_the_pinned_path() {
    assert_eq!(truenas_api::API_VERSION, "v25.10.5");
    assert_eq!(truenas_api::api_path(), "/api/v25.10.5");
}
