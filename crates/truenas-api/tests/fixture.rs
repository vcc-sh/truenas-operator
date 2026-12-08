//! Generator behaviour, checked against the small fixture under `tests/fixtures/`.
//! Build with `TRUENAS_API_SPEC=tests/fixtures/mini-dump.json`; see `build.rs`.

#![cfg(truenas_api_fixture)]

use serde_json::json;
use truenas_api::{
    op,
    operation::{Operation, Positional},
    types,
};

#[test]
fn every_method_has_an_operation() {
    assert_eq!(
        op::ALL,
        [
            "core.ping",
            "svc.one.query",
            "svc.two.create",
            "svc.three.get"
        ]
    );
    assert_eq!(<op::core::Ping as Operation>::METHOD, "core.ping");
    assert_eq!(<op::svc_one::Query as Operation>::METHOD, "svc.one.query");
    assert_eq!(<op::svc_two::Create as Operation>::METHOD, "svc.two.create");
    let jobs: Vec<bool> = vec![
        <op::svc_one::Query as Operation>::JOB,
        <op::svc_two::Create as Operation>::JOB,
    ];
    assert_eq!(jobs, [false, true]);
    assert_eq!(<op::svc_two::Create as Operation>::ROLES, ["SVC_WRITE"]);
}

#[test]
fn params_omit_trailing_none() {
    let none = op::svc_one::QueryParams {
        filters: None,
        options: None,
    };
    assert_eq!(none.positional().unwrap(), Vec::<serde_json::Value>::new());

    let first_only = op::svc_one::QueryParams {
        filters: Some(vec![json!(["id", "=", 1])]),
        options: None,
    };
    assert_eq!(
        serde_json::to_value(&first_only).unwrap(),
        json!([[["id", "=", 1]]])
    );

    let gap = op::svc_one::QueryParams {
        filters: None,
        options: Some(types::Opt { limit: 5 }),
    };
    assert_eq!(
        serde_json::to_value(&gap).unwrap(),
        json!([null, {"limit": 5}])
    );

    let no_params = op::core::PingParams;
    assert_eq!(serde_json::to_value(no_params).unwrap(), json!([]));
}

#[test]
fn dedup_conflicting_defs_get_distinct_names() {
    // `Opt` in svc.one.query keeps the name; svc.two.create's differently shaped `Opt` is
    // renamed after the method and side that introduced it.
    let _ = types::Opt { limit: 1 };
    let renamed = types::OptSvcTwoCreateAccepts {
        purpose: "x".into(),
    };
    let create = op::svc_two::CreateParams {
        id: 7,
        options: renamed,
    };
    assert_eq!(
        serde_json::to_value(&create).unwrap(),
        json!([7, {"purpose": "x"}])
    );
}

#[test]
fn unsupported_schema_falls_back_to_value() {
    // `Broken` has minLength > maxLength; typify rejects it and the generator substitutes Value.
    let v: <op::svc_two::Create as Operation>::Result =
        serde_json::from_value(json!({"any": 1})).unwrap();
    assert_eq!(v, json!({"any": 1}));
}

#[test]
fn result_type_is_the_result_property() {
    let entries: <op::svc_one::Query as Operation>::Result =
        serde_json::from_value(json!([{"id": 1, "name": "a"}])).unwrap();
    assert_eq!(
        entries,
        vec![types::Entry {
            id: 1,
            name: "a".into()
        }]
    );

    let pong: <op::core::Ping as Operation>::Result =
        serde_json::from_value(json!("pong")).unwrap();
    assert_eq!(serde_json::to_value(pong).unwrap(), json!("pong"));
    assert!(
        serde_json::from_value::<<op::core::Ping as Operation>::Result>(json!("ping")).is_err()
    );
}

#[test]
fn fields_named_like_schema_keywords_survive() {
    // `title`, `default`, `description` and `properties` are API field names here, not keywords.
    let k: types::Keywordy = serde_json::from_value(json!({
        "title": "t", "default": "d", "description": "x", "properties": 3
    }))
    .unwrap();
    // Typed moves: a field degraded to `serde_json::Value` would still compare equal to "t".
    let (title, default): (String, String) = (k.title, k.default);
    let (description, properties): (Option<String>, i64) = (k.description, k.properties);
    assert_eq!(
        (
            title.as_str(),
            default.as_str(),
            description.as_deref(),
            properties
        ),
        ("t", "d", Some("x"), 3)
    );
    assert_eq!(<op::svc_three::Get as Operation>::METHOD, "svc.three.get");
}

#[test]
fn fixture_build_names_itself() {
    assert_eq!(truenas_api::API_VERSION, "v0.0.0-fixture");
}
