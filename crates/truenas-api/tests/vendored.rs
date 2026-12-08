//! Smoke checks on the crate as built from the vendored dump.

#![cfg(not(truenas_api_fixture))]

use serde_json::json;
use truenas_api::{op, operation::Operation};

#[test]
fn vendored_dump_is_whole() {
    assert!(op::ALL.len() > 700, "{} methods", op::ALL.len());
    assert!(op::ALL.contains(&"pool.dataset.create"));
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
