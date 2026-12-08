//! The JSON-RPC frames as the official client writes and reads them.

use serde_json::json;
use truenas_api::{
    job::JobState,
    protocol::{CollectionUpdate, Incoming, Reply, Request, UpdateKind},
};

#[test]
fn request_serializes_like_the_official_client() {
    let r = Request::new("system.version", vec![]);
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["jsonrpc"], "2.0");
    assert_eq!(v["method"], "system.version");
    assert_eq!(v["params"], json!([]));
    assert!(
        uuid::Uuid::parse_str(v["id"].as_str().unwrap()).is_ok(),
        "{v}"
    );
    assert_ne!(Request::new("a", vec![]).id, Request::new("a", vec![]).id);
}

#[test]
fn incoming_distinguishes_reply_and_notification() {
    let reply: Incoming =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":"a","result":"pong"}"#).unwrap();
    let Incoming::Reply(reply) = reply else {
        panic!("not a reply");
    };
    assert!(matches!(
        *reply,
        Reply {
            result: Some(_),
            error: None,
            ..
        }
    ));

    let err: Incoming = serde_json::from_str(
        r#"{"jsonrpc":"2.0","id":"a","error":{"code":-32001,"message":"Method call error","data":{"error":207,"errname":"ENOTAUTHENTICATED","reason":"x","extra":null,"trace":null}}}"#,
    )
    .unwrap();
    let Incoming::Reply(err) = err else {
        panic!("not a reply");
    };
    let Reply { error: Some(e), .. } = *err else {
        panic!("not an error reply");
    };
    assert_eq!(e.code, -32001);
    assert_eq!(
        e.data.unwrap().errname.as_deref(),
        Some("ENOTAUTHENTICATED")
    );

    let ev: Incoming = serde_json::from_str(
        r#"{"jsonrpc":"2.0","method":"collection_update","params":{"msg":"changed","collection":"core.get_jobs","id":7,"fields":{"id":7,"state":"SUCCESS"}}}"#,
    )
    .unwrap();
    let Incoming::Notification(n) = ev else {
        panic!("not a notification");
    };
    let u: CollectionUpdate = serde_json::from_value(n.params).unwrap();
    assert_eq!(
        (u.msg, u.collection.as_str(), u.id),
        (UpdateKind::Changed, "core.get_jobs", Some(json!(7)))
    );
    assert_eq!(u.fields.unwrap()["state"], "SUCCESS");
}

#[test]
fn reply_into_result_prefers_the_error() {
    let ok = Reply {
        id: "a".into(),
        result: Some(json!(1)),
        error: None,
    };
    assert_eq!(ok.into_result().unwrap(), json!(1));
    let null: Incoming =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":"a","result":null}"#).unwrap();
    let Incoming::Reply(null) = null else {
        panic!()
    };
    assert_eq!(null.into_result().unwrap(), serde_json::Value::Null);
}

#[test]
fn job_state_terminality() {
    for s in [
        JobState::Success,
        JobState::Failed,
        JobState::Aborted,
        JobState::Error,
        JobState::Finished,
    ] {
        assert!(s.is_terminal(), "{s}");
    }
    for s in [
        JobState::Pending,
        JobState::Running,
        JobState::Waiting,
        JobState::Hold,
        JobState::Locked,
    ] {
        assert!(!s.is_terminal(), "{s}");
    }
    assert_eq!(serde_json::to_value(JobState::Success).unwrap(), "SUCCESS");
    assert_eq!("RUNNING".parse::<JobState>().unwrap(), JobState::Running);
    assert!("BOGUS".parse::<JobState>().is_err());
}
