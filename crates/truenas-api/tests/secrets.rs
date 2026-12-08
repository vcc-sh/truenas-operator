//! Secret-valued fields, checked against the vendored dump.

#![cfg(not(truenas_api_fixture))]

use serde_json::json;
use truenas_api::secret::Secret;

#[test]
fn secret_debug_is_redacted() {
    let s = Secret::new("hunter2");
    let shown = format!("{s:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
    assert_eq!(s.expose(), "hunter2");
    assert_eq!(serde_json::to_value(&s).unwrap(), json!("hunter2"));
    let back: Secret = serde_json::from_value(json!("hunter2")).unwrap();
    assert_eq!(back, s);
}

#[test]
fn nested_secret_field_is_secret_type() {
    use truenas_api::{op, types};

    // A model field.
    let creds: types::S3CredentialsModel = serde_json::from_value(json!({
        "type": "S3", "access_key_id": "AKIA", "secret_access_key": "wJalrXUtnFEMI"
    }))
    .unwrap();
    let shown = format!("{creds:?}");
    assert!(
        shown.contains("AKIA") && !shown.contains("wJalrXUtnFEMI"),
        "{shown}"
    );
    assert_eq!(creds.secret_access_key.expose(), "wJalrXUtnFEMI");

    // An optional model field keeps its optionality.
    let args: types::UserSetPasswordArgs = serde_json::from_value(
        json!({"username": "u", "new_password": "n3w", "old_password": "0ld"}),
    )
    .unwrap();
    let shown = format!("{args:?}");
    assert!(!shown.contains("n3w") && !shown.contains("0ld"), "{shown}");
    assert_eq!(args.old_password.as_ref().map(Secret::expose), Some("0ld"));

    // A positional parameter.
    let params = op::auth::LoginParams {
        username: "u".into(),
        password: Secret::new("pw"),
        otp_token: None,
    };
    let shown = format!("{params:?}");
    assert!(shown.contains("\"u\"") && !shown.contains("pw"), "{shown}");
    assert_eq!(serde_json::to_value(&params).unwrap(), json!(["u", "pw"]));
}
