//! A raw WebSocket client talks to the mock, as the real client will.

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use truenas_mock::{MockBox, Reply};

async fn frame(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Value {
    let msg = ws.next().await.unwrap().unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}

#[tokio::test]
async fn mock_answers_registered_method_and_records_frames() {
    let m = MockBox::start().await;
    m.on("x.y", |p| Reply::ok(json!({ "got": p })));
    let (mut ws, _) = connect_async(format!("{}/api/v25.10.5", m.url()))
        .await
        .unwrap();
    ws.send(Message::text(
        r#"{"jsonrpc":"2.0","id":"1","method":"x.y","params":[1]}"#,
    ))
    .await
    .unwrap();
    let reply = frame(&mut ws).await;
    assert_eq!(reply["id"], "1");
    assert_eq!(reply["result"]["got"], json!([1]));
    assert_eq!(m.received()[0].method, "x.y");
    assert_eq!(m.connections(), 1);
}

#[tokio::test]
async fn mock_redacts_api_key_in_recorded_login() {
    let m = MockBox::start().await;
    let (mut ws, _) = connect_async(format!("{}/api/v25.10.5", m.url()))
        .await
        .unwrap();
    ws.send(Message::text(
        r#"{"jsonrpc":"2.0","id":"1","method":"auth.login_ex","params":[{"mechanism":"API_KEY_PLAIN","username":"admin","api_key":"s3cret"}]}"#,
    ))
    .await
    .unwrap();
    let reply = frame(&mut ws).await;
    assert_eq!(
        reply["result"]["response_type"], "AUTH_ERR",
        "only test-key logs in"
    );
    let recorded = m.received();
    assert_eq!(recorded[0].params[0]["api_key"], "<redacted>");
    assert!(!format!("{recorded:?}").contains("s3cret"));
}

#[tokio::test]
async fn mock_404s_other_version_paths() {
    let m = MockBox::start().await;
    m.require_version("/api/v25.10.5");
    let err = connect_async(format!("{}/api/v99.0.0", m.url()))
        .await
        .err()
        .unwrap();
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 404),
        other => panic!("expected an HTTP error, got {other:?}"),
    }
    assert!(
        connect_async(format!("{}/api/v25.10.5", m.url()))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn mock_pushes_events_and_drops_connections() {
    let m = MockBox::start().await;
    let (mut ws, _) = connect_async(format!("{}/api/v25.10.5", m.url()))
        .await
        .unwrap();
    m.push_event(truenas_api::protocol::CollectionUpdate {
        msg: truenas_api::protocol::UpdateKind::Changed,
        collection: "core.get_jobs".into(),
        id: Some(json!(7)),
        fields: Some(json!({ "id": 7, "state": "SUCCESS" })),
    });
    let ev = frame(&mut ws).await;
    assert_eq!(ev["method"], "collection_update");
    assert_eq!(ev["params"]["fields"]["state"], "SUCCESS");
    m.drop_connections();
    let next = ws.next().await;
    assert!(
        matches!(next, None | Some(Ok(Message::Close(_))) | Some(Err(_))),
        "{next:?}"
    );
}
