//! Typed calls and jobs against the mock box.

#![cfg(not(truenas_api_fixture))]

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::json;
use truenas_api::{
    Client, Credentials, Endpoint, Error, ReconnectConfig,
    job::{JobId, JobState},
    op,
    protocol::{CollectionUpdate, UpdateKind},
    secret::Secret,
};
use truenas_mock::{MockBox, Reply, TEST_KEY, job_event, job_item};

async fn client(m: &MockBox) -> Client {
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
    .connect()
    .await
    .unwrap()
}

/// `core.get_jobs` answers from `snapshots` in order, repeating the last one.
fn get_jobs_sequence(m: &MockBox, snapshots: Vec<serde_json::Value>) {
    let n = Arc::new(AtomicUsize::new(0));
    m.on("core.get_jobs", move |_| {
        let i = n.fetch_add(1, Ordering::SeqCst).min(snapshots.len() - 1);
        Reply::ok(snapshots[i].clone())
    });
}

#[tokio::test]
async fn typed_call_decodes_result() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    let v = c
        .call::<op::system::Version>(op::system::VersionParams)
        .await
        .unwrap();
    assert_eq!(v, "TrueNAS-25.10.5");
    assert_eq!(
        m.received_for("system.version")[0].params,
        Vec::<serde_json::Value>::new()
    );
}

#[tokio::test]
async fn typed_call_sends_positional_params_and_reports_decode_errors() {
    let m = MockBox::start().await;
    m.on("core.get_jobs", |_| Reply::ok(json!("not a list")));
    let c = client(&m).await;
    let err = c
        .call::<op::core::GetJobs>(op::core::GetJobsParams {
            filters: Some(vec![json!(["id", "=", 7])]),
            options: None,
        })
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&err, Error::Decode { method, .. } if method == "core.get_jobs"),
        "{err:?}"
    );
    assert_eq!(
        m.received_for("core.get_jobs")[0].params,
        vec![json!([["id", "=", 7]])]
    );
}

#[tokio::test]
async fn typed_call_on_a_job_method_is_refused_before_sending() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    let err = c
        .call::<op::core::JobWait>(op::core::JobWaitParams { id: 1 })
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&err, Error::JobMethod { method } if method == "core.job_wait"),
        "{err:?}"
    );
    assert!(m.received_for("core.job_wait").is_empty());
}

#[tokio::test]
async fn submit_returns_job_id_then_events_complete_it() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(42, "RUNNING", json!(null), None)]))
    });
    let c = client(&m).await;
    let handle = c
        .submit::<op::core::JobWait>(op::core::JobWaitParams { id: 5 })
        .await
        .unwrap();
    assert_eq!(handle.id(), JobId(42));
    let mut progress = handle.progress();
    let m2 = m.clone_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        m2.push_event(job_event(42, "RUNNING", json!(null), None));
        tokio::time::sleep(Duration::from_millis(50)).await;
        m2.push_event(job_event(42, "SUCCESS", json!({ "done": true }), None));
    });
    let result = handle.wait(Some(Duration::from_secs(2))).await.unwrap();
    assert_eq!(result, json!({ "done": true }));
    let seen = progress.borrow_and_update().clone();
    assert_eq!(seen.as_ref().map(|p| p.percent), Some(100.0), "{seen:?}");
}

#[tokio::test]
async fn failed_job_is_error_job() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(
            42,
            "FAILED",
            json!(null),
            Some("ZFS: dataset exists")
        )]))
    });
    let c = client(&m).await;
    let err = c
        .call_job::<op::core::JobWait>(
            op::core::JobWaitParams { id: 5 },
            Some(Duration::from_secs(1)),
        )
        .await
        .err()
        .unwrap();
    match err {
        Error::Job { id, state, error } => {
            assert_eq!((id, state), (JobId(42), JobState::Failed));
            assert_eq!(error.as_deref(), Some("ZFS: dataset exists"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn wait_job_finds_an_already_finished_job_via_get_jobs() {
    let m = MockBox::start().await;
    m.on("core.get_jobs", |p| {
        assert_eq!(p[0], json!([["id", "=", 7]]));
        Reply::ok(json!([job_item(7, "SUCCESS", json!("done"), None)]))
    });
    let c = client(&m).await;
    let r: String = c.wait_job(JobId(7), None).await.unwrap();
    assert_eq!(r, "done");
}

#[tokio::test]
async fn wait_job_on_an_unknown_id_is_job_gone() {
    let m = MockBox::start().await;
    let c = client(&m).await;
    let err = c.wait_job::<String>(JobId(9), None).await.err().unwrap();
    assert!(matches!(err, Error::JobGone(JobId(9))), "{err:?}");
    let err = c.job(JobId(9)).await.err().unwrap();
    assert!(matches!(err, Error::JobGone(JobId(9))), "{err:?}");
}

#[tokio::test]
async fn job_wait_times_out() {
    let m = MockBox::start().await;
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(3, "RUNNING", json!(null), None)]))
    });
    let c = client(&m).await;
    let err = c
        .wait_job::<serde_json::Value>(JobId(3), Some(Duration::from_millis(300)))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::JobTimeout(JobId(3))), "{err:?}");
}

#[tokio::test]
async fn jobs_and_abort_use_the_core_methods() {
    let m = MockBox::start().await;
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([
            job_item(1, "RUNNING", json!(null), None),
            job_item(2, "SUCCESS", json!(1), None)
        ]))
    });
    m.on("core.job_abort", |_| Reply::ok(json!(null)));
    let c = client(&m).await;
    let jobs = c
        .jobs(vec![json!(["state", "=", "RUNNING"])])
        .await
        .unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].job_state().unwrap(), JobState::Running);
    assert_eq!(jobs[1].job_id(), JobId(2));
    c.abort_job(JobId(1)).await.unwrap();
    assert_eq!(m.received_for("core.job_abort")[0].params, vec![json!(1)]);
}

#[tokio::test]
async fn job_wait_recovers_over_reconnect() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(42, "RUNNING", json!(null), None)]))
    });
    let c = client(&m).await;
    let handle = c
        .submit::<op::core::JobWait>(op::core::JobWaitParams { id: 5 })
        .await
        .unwrap();
    let m2 = m.clone_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        m2.drop_connections();
        // Well after the 50 ms reconnect: the event must arrive on the new connection.
        tokio::time::sleep(Duration::from_millis(400)).await;
        m2.push_event(job_event(42, "SUCCESS", json!("after the outage"), None));
    });
    let result = handle.wait(Some(Duration::from_secs(3))).await.unwrap();
    assert_eq!(result, json!("after the outage"));
    assert_eq!(m.received_for("auth.login_ex").len(), 2);
}

#[tokio::test]
async fn job_missing_after_reconnect_is_job_gone() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    get_jobs_sequence(
        &m,
        vec![
            json!([job_item(42, "RUNNING", json!(null), None)]),
            json!([]),
        ],
    );
    let c = client(&m).await;
    let handle = c
        .submit::<op::core::JobWait>(op::core::JobWaitParams { id: 5 })
        .await
        .unwrap();
    let m2 = m.clone_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        m2.drop_connections();
    });
    let err = handle
        .wait(Some(Duration::from_secs(3)))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::JobGone(JobId(42))), "{err:?}");
}

#[tokio::test]
async fn a_removed_event_makes_the_wait_job_gone() {
    let m = MockBox::start().await;
    get_jobs_sequence(
        &m,
        vec![
            json!([job_item(7, "RUNNING", json!(null), None)]),
            json!([]),
        ],
    );
    let c = client(&m).await;
    let m2 = m.clone_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        m2.push_event(CollectionUpdate {
            msg: UpdateKind::Removed,
            collection: "core.get_jobs".into(),
            id: Some(json!(7)),
            fields: None,
        });
    });
    // No timeout: the removal itself must end the wait.
    let err = c
        .wait_job::<serde_json::Value>(JobId(7), None)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, Error::JobGone(JobId(7))), "{err:?}");
}

/// The operator runs calls inside spawned tasks: every client future must be `Send`.
#[tokio::test]
async fn client_futures_are_send() {
    fn assert_send<T: Send>(_: &T) {}
    let m = MockBox::start().await;
    let c = client(&m).await;
    let call = c.call_raw("system.version", vec![]);
    assert_send(&call);
    call.await.unwrap();
    let wait = c.wait_job::<serde_json::Value>(JobId(1), Some(Duration::from_millis(10)));
    assert_send(&wait);
    let _ = wait.await;
    let retry = c.call_with_retry(
        "system.version",
        vec![],
        truenas_api::RetryPolicy::default(),
    );
    assert_send(&retry);
    retry.await.unwrap();
}
