//! Reconnect, retry, the in-flight cap and metrics against the mock box.

#![cfg(not(truenas_api_fixture))]

use std::time::Duration;

use prometheus_client::{encoding::text::encode, registry::Registry};
use serde_json::json;
use truenas_api::{
    Client, ClientBuilder, ClientState, Credentials, Endpoint, Error, Metrics, ReconnectConfig,
    RetryPolicy, secret::Secret,
};
use truenas_mock::{MockBox, Reply, TEST_KEY};

fn builder(m: &MockBox) -> ClientBuilder {
    Client::builder(
        Endpoint::parse(&m.url()).unwrap(),
        Credentials {
            username: "admin".into(),
            api_key: Secret::new(TEST_KEY),
        },
    )
    .call_timeout(Duration::from_millis(500))
    .reconnect(ReconnectConfig {
        initial: Duration::from_millis(50),
        max: Duration::from_millis(200),
        give_up_after: None,
    })
}

#[tokio::test]
async fn a_lost_connection_is_reopened_and_logged_in_again() {
    let m = MockBox::start().await;
    let c = builder(&m).connect().await.unwrap();
    let mut state = c.state();
    assert_eq!(*state.borrow_and_update(), ClientState::Connected);
    m.drop_connections();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            state.changed().await.unwrap();
            if *state.borrow_and_update() == ClientState::Connected {
                break;
            }
        }
    })
    .await
    .expect("reconnected within two seconds");
    assert_eq!(m.received_for("auth.login_ex").len(), 2);
    assert_eq!(
        c.call_raw("system.version", vec![]).await.unwrap(),
        json!("TrueNAS-25.10.5")
    );
}

#[tokio::test]
async fn a_call_during_the_outage_waits_for_the_new_connection() {
    let m = MockBox::start().await;
    let c = builder(&m).connect().await.unwrap();
    m.drop_connections();
    // No sleep: the call arrives while the supervisor is still reopening.
    let v = c
        .call_with_retry("system.version", vec![], RetryPolicy::default())
        .await
        .unwrap();
    assert_eq!(v, json!("TrueNAS-25.10.5"));
}

#[tokio::test]
async fn retry_repeats_too_many_calls_but_not_api_errors() {
    let m = MockBox::start().await;
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let a = attempts.clone();
    m.on("flaky", move |_| {
        if a.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
            Reply::err(-32000, "Too many concurrent calls", Default::default())
        } else {
            Reply::ok(json!("finally"))
        }
    });
    m.on("bad", |_| Reply::errname("EINVAL", "nope"));
    let c = builder(&m).connect().await.unwrap();
    let policy = RetryPolicy {
        attempts: 3,
        backoff: Duration::from_millis(10),
    };
    assert_eq!(
        c.call_with_retry("flaky", vec![], policy).await.unwrap(),
        json!("finally")
    );
    assert_eq!(m.received_for("flaky").len(), 3);
    let err = c
        .call_with_retry("bad", vec![], policy)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::Api(_)), "{err:?}");
    assert_eq!(m.received_for("bad").len(), 1);
}

#[tokio::test]
async fn retry_gives_up_after_the_policy_attempts() {
    let m = MockBox::start().await;
    m.on("busy", |_| {
        Reply::err(-32000, "Too many concurrent calls", Default::default())
    });
    let c = builder(&m).connect().await.unwrap();
    let policy = RetryPolicy {
        attempts: 2,
        backoff: Duration::from_millis(10),
    };
    let err = c
        .call_with_retry("busy", vec![], policy)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::TooManyCalls { .. }), "{err:?}");
    assert_eq!(m.received_for("busy").len(), 2);
}

#[tokio::test]
async fn at_most_eighteen_calls_are_in_flight_per_connection() {
    let m = MockBox::start().await;
    m.on("slow", |_| {
        Reply::delayed(Duration::from_millis(100), Reply::ok(json!(1)))
    });
    let c = builder(&m).connect().await.unwrap();
    let calls: Vec<_> = (0..25)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { c.call_raw("slow", vec![]).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(m.received_for("slow").len(), 18, "the first wave is capped");
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(m.received_for("slow").len(), 25);
}

#[tokio::test]
async fn metrics_count_calls_outcomes_and_connection_state() {
    let m = MockBox::start().await;
    m.on("pool.dataset.create", |_| {
        Reply::errname("EPERM", "Not authorized")
    });
    let mut registry = Registry::default();
    let metrics = Metrics::new(&mut registry);
    let c = builder(&m).metrics(metrics).connect().await.unwrap();
    c.call_raw("system.version", vec![]).await.unwrap();
    let _ = c.call_raw("pool.dataset.create", vec![]).await;
    let mut out = String::new();
    encode(&mut out, &registry).unwrap();
    assert!(
        out.contains(r#"truenas_client_calls_total{method="system.version",outcome="ok"} 1"#),
        "{out}"
    );
    assert!(
        out.contains(
            r#"truenas_client_calls_total{method="pool.dataset.create",outcome="role_denied"} 1"#
        ),
        "{out}"
    );
    assert!(
        out.contains(r#"truenas_client_role_rejections_total{method="pool.dataset.create"} 1"#),
        "{out}"
    );
    assert!(out.contains("truenas_client_connected 1"), "{out}");
    assert!(
        out.contains(r#"truenas_client_call_duration_seconds_count{method="system.version"} 1"#),
        "{out}"
    );
    assert!(out.contains("truenas_client_inflight 0"), "{out}");
    c.close().await.unwrap();
    let mut out = String::new();
    encode(&mut out, &registry).unwrap();
    assert!(out.contains("truenas_client_connected 0"), "{out}");
}

#[tokio::test]
async fn close_stops_the_supervisor_and_reports_closed() {
    let m = MockBox::start().await;
    let c = builder(&m).connect().await.unwrap();
    let mut state = c.state();
    c.clone().close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while *state.borrow_and_update() != ClientState::Closed {
            state.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        m.received_for("auth.login_ex").len(),
        1,
        "no reconnect after close"
    );
    let err = c.call_raw("system.version", vec![]).await.err().unwrap();
    assert!(matches!(err, Error::Disconnected { .. }), "{err:?}");
}
