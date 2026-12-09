//! The vendored dump at runtime: lookup and offline parameter validation.

#![cfg(feature = "spec")]

#[cfg(not(truenas_api_fixture))]
use serde_json::json;
use truenas_api::{op, spec::Spec};

#[test]
fn vendored_spec_knows_every_generated_method() {
    let spec = Spec::vendored().unwrap();
    assert_eq!(spec.methods().count(), op::ALL.len());
    for name in op::ALL {
        assert!(
            spec.method(name).is_some(),
            "{name} is generated but not in the spec"
        );
    }
    assert!(spec.method("no.such.method").is_none());
}

// Names methods of the vendored dump; the fixture build has its own, smaller spec.
#[cfg(not(truenas_api_fixture))]
#[test]
fn method_spec_carries_job_roles_and_doc() {
    let m = Spec::vendored().unwrap().method("system.info").unwrap();
    assert!(!m.job);
    assert_eq!(m.roles, ["READONLY_ADMIN"]);
    assert!(!m.doc.is_empty());
    assert!(
        Spec::vendored()
            .unwrap()
            .method("core.job_wait")
            .unwrap()
            .job
    );
}

// Names methods of the vendored dump; the fixture build has its own, smaller spec.
#[cfg(not(truenas_api_fixture))]
#[test]
fn validate_accepts_good_and_rejects_bad_params() {
    let m = Spec::vendored()
        .unwrap()
        .method("pool.dataset.create")
        .unwrap();
    m.validate(&[json!({ "name": "tank/x", "type": "FILESYSTEM" })])
        .unwrap();
    let errs = m.validate(&[json!({ "name": 5 })]).unwrap_err();
    assert!(
        errs.iter().any(|e| e.to_string().contains("name")),
        "{errs:?}"
    );
    assert!(
        m.validate(&[json!({ "name": "a" }), json!(1)]).is_err(),
        "too many params"
    );
    let errs = m.validate(&[]).unwrap_err();
    assert!(
        errs.iter().any(|e| e.to_string().contains("data")),
        "{errs:?}"
    );
}

// Names methods of the vendored dump; the fixture build has its own, smaller spec.
#[cfg(not(truenas_api_fixture))]
#[test]
fn validate_maps_positional_params_onto_properties_in_order() {
    let m = Spec::vendored().unwrap().method("core.get_jobs").unwrap();
    m.validate(&[]).unwrap();
    m.validate(&[json!([["id", "=", 1]]), json!({ "get": true })])
        .unwrap();
    let errs = m
        .validate(&[json!("not filters"), json!({ "get": "yes" })])
        .unwrap_err();
    assert!(
        errs.iter().any(|e| e.path.starts_with("/filters")),
        "{errs:?}"
    );
    assert!(
        errs.iter().any(|e| e.path.starts_with("/options")),
        "{errs:?}"
    );
}

#[cfg(not(truenas_api_fixture))]
#[test]
fn one_parameter_is_checked_on_its_own() {
    // An update's body is checked without the id the caller would put first.
    let spec = Spec::vendored().unwrap();
    let m = spec.method("pool.dataset.update").unwrap();
    assert_eq!(m.param_names(), ["id", "data"]);
    m.validate_param("data", &json!({ "comments": "x" }))
        .unwrap();
    let errs = m
        .validate_param("data", &json!({ "comments": 5 }))
        .unwrap_err();
    assert!(errs.iter().any(|e| e.path == "/data/comments"), "{errs:?}");
    assert!(
        m.validate_param("nope", &json!({})).is_err(),
        "an unknown parameter is an error"
    );
}
