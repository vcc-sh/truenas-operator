//! The client against the mock box: handshake, calls, errors, timeouts.

#![cfg(not(truenas_api_fixture))]

use std::time::Duration;

use serde_json::json;
use truenas_api::{Client, Credentials, Endpoint, Error, secret::Secret};
use truenas_mock::{MockBox, Reply, TEST_KEY};

fn builder(m: &MockBox, key: &str) -> truenas_api::ClientBuilder {
    Client::builder(
        Endpoint::parse(&m.url()).unwrap(),
        Credentials {
            username: "admin".into(),
            api_key: Secret::new(key),
        },
    )
    .call_timeout(Duration::from_millis(500))
}

async fn client(m: &MockBox) -> Client {
    builder(m, TEST_KEY).connect().await.unwrap()
}

#[tokio::test]
async fn connect_sets_options_logs_in_and_subscribes_in_order() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    let received = m.received();
    let methods: Vec<&str> = received.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        ["core.set_options", "auth.login_ex", "core.subscribe"]
    );
    // Legacy job behaviour: a job method answers with its id and the result arrives through
    // `core.get_jobs`; without it the box blocks and answers with the result, and the id (what a
    // restart resumes from) is never seen.
    assert_eq!(received[0].params, vec![json!({ "legacy_jobs": true })]);
    assert_eq!(received[1].params[0]["mechanism"], "API_KEY_PLAIN");
    assert_eq!(received[1].params[0]["username"], "admin");
    assert_eq!(received[2].params, vec![json!("core.get_jobs")]);
    assert_eq!(c.session().roles, ["FULL_ADMIN"]);
    assert_eq!(c.session().username, "admin");
}

#[tokio::test]
async fn wrong_key_is_auth_failed() {
    let m = MockBox::start().await;
    let err = builder(&m, "nope").connect().await.err().unwrap();
    assert!(matches!(err, Error::AuthFailed), "{err:?}");
}

#[tokio::test]
async fn call_raw_round_trips() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    assert_eq!(
        c.call_raw("system.version", vec![]).await.unwrap(),
        json!("TrueNAS-25.10.5")
    );
}

#[tokio::test]
async fn replies_route_by_id_out_of_order() {
    let m = MockBox::start().await;
    m.on("slow", |_| {
        Reply::delayed(Duration::from_millis(200), Reply::ok(json!("slow")))
    });
    m.on("fast", |_| Reply::ok(json!("fast")));
    let c = client(&m).await;
    let (slow, fast) = tokio::join!(c.call_raw("slow", vec![]), c.call_raw("fast", vec![]));
    assert_eq!(slow.unwrap(), json!("slow"));
    assert_eq!(fast.unwrap(), json!("fast"));
}

#[tokio::test]
async fn api_error_is_typed() {
    let m = MockBox::start().await;
    m.on("x.bad", |_| Reply::errname("EINVAL", "name is required"));
    let c = client(&m).await;
    let err = c.call_raw("x.bad", vec![]).await.err().unwrap();
    match &err {
        Error::Api(api) => {
            assert_eq!(api.method, "x.bad");
            assert_eq!(api.code, -32001);
            assert_eq!(api.errname.as_deref(), Some("EINVAL"));
            assert_eq!(api.reason.as_deref(), Some("name is required"));
        }
        other => panic!("{other:?}"),
    }
    assert!(err.to_string().contains("name is required"), "{err}");
    assert!(!err.is_retryable());
}

#[tokio::test]
async fn eperm_is_role_denied_and_32000_is_too_many_calls() {
    let m = MockBox::start().await;
    m.on("pool.dataset.create", |_| {
        Reply::errname("EPERM", "Not authorized")
    });
    m.on("busy", |_| {
        Reply::err(
            -32000,
            "Too many concurrent calls",
            truenas_api::protocol::ErrorData::default(),
        )
    });
    let c = client(&m).await;
    let err = c
        .call_raw("pool.dataset.create", vec![])
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&err, Error::RoleDenied { method } if method == "pool.dataset.create"),
        "{err:?}"
    );
    let err = c.call_raw("busy", vec![]).await.err().unwrap();
    assert!(matches!(err, Error::TooManyCalls { .. }), "{err:?}");
    assert!(err.is_retryable());
}

#[tokio::test]
async fn silent_method_times_out_and_late_reply_is_dropped() {
    let m = MockBox::start().await;
    m.on("slow", |_| Reply::silent());
    let c = client(&m).await;
    let err = c.call_raw("slow", vec![]).await.err().unwrap();
    assert!(
        matches!(&err, Error::Timeout { method, after } if method == "slow" && *after == Duration::from_millis(500)),
        "{err:?}"
    );
    let id = m.received_for("slow")[0].id.clone();
    m.send_raw(&format!(
        r#"{{"jsonrpc":"2.0","id":"{id}","result":"late"}}"#
    ));
    m.send_raw(r#"{"jsonrpc":"2.0","id":"never-asked","result":1}"#);
    m.send_raw("not json at all");
    assert_eq!(
        c.call_raw("system.version", vec![]).await.unwrap(),
        json!("TrueNAS-25.10.5")
    );
}

#[tokio::test]
async fn unsupported_version_is_named() {
    let m = MockBox::start().await;
    m.require_version("/api/v99.0.0");
    let err = builder(&m, TEST_KEY).connect().await.err().unwrap();
    assert!(
        matches!(
            err,
            Error::ApiVersionUnsupported {
                pinned: "v25.10.5",
                status: 404
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("v25.10.5"), "{err}");
}

#[tokio::test]
async fn server_closing_the_socket_fails_in_flight_calls_with_disconnected() {
    let m = MockBox::start().await;
    m.on("slow", |_| Reply::silent());
    let c = client(&m).await;
    let call = tokio::spawn({
        let c = c.clone();
        async move { c.call_raw("slow", vec![]).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    m.drop_connections();
    let err = call.await.unwrap().err().unwrap();
    assert!(matches!(err, Error::Disconnected { .. }), "{err:?}");
    // The default reconnect waits a second before the first attempt, longer than this
    // client's 500 ms call timeout: a call now waits the timeout out and reports that it
    // was never sent.
    let err = c.call_raw("system.version", vec![]).await.err().unwrap();
    assert!(matches!(err, Error::NotConnected { .. }), "{err:?}");
}

#[tokio::test]
async fn a_zero_ping_interval_is_a_config_error() {
    let m = MockBox::start().await;
    let err = builder(&m, TEST_KEY)
        .ping_interval(Duration::ZERO)
        .connect()
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::Config(_)), "{err:?}");
    assert!(m.received().is_empty());
}

#[tokio::test]
async fn close_twice_is_fine() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    c.clone().close().await.unwrap();
    c.close().await.unwrap();
}

#[tokio::test]
async fn close_logs_out_and_ends_the_connection() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    c.close().await.unwrap();
    assert_eq!(m.received().last().unwrap().method, "auth.logout");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(m.connections(), 0);
}

#[tokio::test]
async fn debug_of_builder_client_and_errors_never_shows_the_key() {
    let m = MockBox::start().await;
    let b = builder(&m, "hunter2-key");
    assert!(!format!("{b:?}").contains("hunter2-key"), "{b:?}");
    let err = b.clone().connect().await.err().unwrap();
    assert!(!format!("{err:?}").contains("hunter2-key"));
    let c = client(&m).await;
    assert!(!format!("{c:?}").contains(TEST_KEY), "{c:?}");
}

#[test]
fn endpoint_accepts_hosts_and_rejects_paths() {
    let e = Endpoint::parse("https://nas.example.test:444").unwrap();
    assert_eq!(e.to_string(), "https://nas.example.test:444");
    assert_eq!(e.websocket_url(), "wss://nas.example.test:444/api/v25.10.5");
    assert!(e.is_tls());
    let e = Endpoint::parse("http://192.0.2.10/").unwrap();
    assert_eq!(e.websocket_url(), "ws://192.0.2.10/api/v25.10.5");
    assert!(!e.is_tls());
    for bad in [
        "https://nas.example.test/api",
        "https://nas.example.test/?x=1",
        "ftp://nas.example.test",
        "nas.example.test",
    ] {
        assert!(
            matches!(Endpoint::parse(bad), Err(Error::Config(_))),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn pushed_events_reach_every_subscriber() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    let mut a = c.events().await.unwrap();
    let mut b = c.events().await.unwrap();
    m.push_event(truenas_api::protocol::CollectionUpdate {
        msg: truenas_api::protocol::UpdateKind::Changed,
        collection: "core.get_jobs".into(),
        id: Some(json!(7)),
        fields: Some(json!({ "id": 7, "state": "RUNNING" })),
    });
    let got = tokio::time::timeout(Duration::from_secs(1), a.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.fields.unwrap()["state"], "RUNNING");
    assert_eq!(b.recv().await.unwrap().id, Some(json!(7)));
}
