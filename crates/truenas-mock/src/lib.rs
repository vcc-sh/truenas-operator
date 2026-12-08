//! An in-process TrueNAS for tests: a plain-`ws://` JSON-RPC server that answers the methods it
//! is told to, pushes `collection_update` events, drops its connections on demand, and records
//! every request it received (with the API key of a login redacted).
//!
//! Not published; the `truenas-api` tests and `truenasctl` tests depend on it.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, broadcast},
};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{ErrorResponse, Request as HsRequest, Response as HsResponse},
    http::StatusCode,
};
use truenas_api::protocol::{
    CollectionUpdate, ErrorData, ErrorFrame, JsonRpcVersion, NotificationMethod,
    Reply as WireReply, Request,
};

/// The key the default `auth.login_ex` handler accepts.
pub const TEST_KEY: &str = "test-key";
const REDACTED: &str = "<redacted>";

/// What a handler answers.
#[derive(Debug, Clone)]
pub enum Reply {
    Ok(Value),
    Err(ErrorFrame),
    /// Never answer: the caller's timeout fires.
    Silent,
    /// Answer after a delay.
    Delayed(Duration, Box<Reply>),
}

impl Reply {
    pub fn ok(value: Value) -> Self {
        Self::Ok(value)
    }

    pub fn err(code: i64, message: &str, data: ErrorData) -> Self {
        Self::Err(ErrorFrame {
            code,
            message: message.to_string(),
            data: Some(data),
        })
    }

    /// A middleware-style call error with an errno name and a reason.
    pub fn errname(errname: &str, reason: &str) -> Self {
        Self::err(
            truenas_api::protocol::CODE_CALL_ERROR,
            "Method call error",
            ErrorData {
                errname: Some(errname.to_string()),
                reason: Some(reason.to_string()),
                ..ErrorData::default()
            },
        )
    }

    pub fn silent() -> Self {
        Self::Silent
    }

    pub fn delayed(after: Duration, then: Reply) -> Self {
        Self::Delayed(after, Box::new(then))
    }
}

type Handler = Arc<dyn Fn(Vec<Value>) -> Reply + Send + Sync>;

#[derive(Default)]
struct State {
    handlers: Vec<(String, Handler)>,
    received: Vec<Request>,
    connections: usize,
    required_path: Option<String>,
}

/// The mock server; dropping it stops accepting (open connections end with the runtime).
pub struct MockBox {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    outgoing: broadcast::Sender<String>,
    drop_all: Arc<Notify>,
}

impl MockBox {
    /// Bind an ephemeral port on the loopback interface and start accepting.
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("loopback bind in a test");
        let addr = listener.local_addr().expect("bound socket has an address");
        let state = Arc::new(Mutex::new(State::default()));
        let (outgoing, _) = broadcast::channel(256);
        let drop_all = Arc::new(Notify::new());
        let mock = Self {
            addr,
            state: state.clone(),
            outgoing: outgoing.clone(),
            drop_all: drop_all.clone(),
        };
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(
                    stream,
                    state.clone(),
                    outgoing.clone(),
                    drop_all.clone(),
                ));
            }
        });
        mock
    }

    /// A second handle on the same server, for a task that pushes events while a test waits.
    pub fn clone_handle(&self) -> Self {
        Self {
            addr: self.addr,
            state: self.state.clone(),
            outgoing: self.outgoing.clone(),
            drop_all: self.drop_all.clone(),
        }
    }

    /// `ws://127.0.0.1:<port>`, without the API path.
    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// Answer `method` with `handler`; a later registration for the same method wins.
    pub fn on(&self, method: &str, handler: impl Fn(Vec<Value>) -> Reply + Send + Sync + 'static) {
        self.state
            .lock()
            .handlers
            .push((method.to_string(), Arc::new(handler)));
    }

    /// Only this upgrade path is served; any other gets HTTP 404.
    pub fn require_version(&self, path: &str) {
        self.state.lock().required_path = Some(path.to_string());
    }

    /// Send a `collection_update` to every open connection.
    pub fn push_event(&self, update: CollectionUpdate) {
        let frame = json!({
            "jsonrpc": JsonRpcVersion::V2,
            "method": NotificationMethod::CollectionUpdate,
            "params": update,
        });
        // No receivers means no open connection; nothing to deliver.
        let _ = self.outgoing.send(frame.to_string());
    }

    /// Send any frame to every open connection (a late reply, a malformed message).
    pub fn send_raw(&self, frame: &str) {
        let _ = self.outgoing.send(frame.to_string());
    }

    /// Close every open connection without a close handshake.
    pub fn drop_connections(&self) {
        self.drop_all.notify_waiters();
    }

    /// Open connections right now.
    pub fn connections(&self) -> usize {
        self.state.lock().connections
    }

    /// Every request received so far, in arrival order; a login's `api_key` is redacted.
    pub fn received(&self) -> Vec<Request> {
        self.state.lock().received.clone()
    }

    /// The requests for one method, in arrival order.
    pub fn received_for(&self, method: &str) -> Vec<Request> {
        self.received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }
}

async fn serve(
    stream: TcpStream,
    state: Arc<Mutex<State>>,
    outgoing: broadcast::Sender<String>,
    drop_all: Arc<Notify>,
) {
    let required = state.lock().required_path.clone();
    let check = |req: &HsRequest, resp: HsResponse| -> Result<HsResponse, ErrorResponse> {
        match &required {
            Some(path) if req.uri().path() != path => {
                let mut r = ErrorResponse::new(Some("unknown API version".into()));
                *r.status_mut() = StatusCode::NOT_FOUND;
                Err(r)
            }
            _ => Ok(resp),
        }
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, check).await else {
        return;
    };
    let (mut tx, mut rx) = ws.split();
    let mut events = outgoing.subscribe();
    let dropped = drop_all.notified();
    tokio::pin!(dropped);
    state.lock().connections += 1;
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    loop {
        tokio::select! {
            () = &mut dropped => break,
            Ok(frame) = events.recv() => {
                if tx.send(Message::text(frame)).await.is_err() { break; }
            }
            Some(frame) = reply_rx.recv() => {
                if tx.send(Message::text(frame)).await.is_err() { break; }
            }
            incoming = rx.next() => {
                let Some(Ok(msg)) = incoming else { break };
                let Ok(text) = msg.to_text() else { continue };
                let Ok(request) = serde_json::from_str::<Request>(text) else { continue };
                let reply = handle(&state, &request);
                let id = request.id.clone();
                let reply_tx = reply_tx.clone();
                tokio::spawn(async move {
                    let mut reply = reply;
                    while let Reply::Delayed(after, then) = reply {
                        tokio::time::sleep(after).await;
                        reply = *then;
                    }
                    let wire = match reply {
                        Reply::Ok(v) => WireReply { id, result: Some(v), error: None },
                        Reply::Err(e) => WireReply { id, result: None, error: Some(e) },
                        Reply::Silent | Reply::Delayed(..) => return,
                    };
                    let frame = json!({ "jsonrpc": JsonRpcVersion::V2, "id": wire.id, "result": wire.result, "error": wire.error });
                    let mut frame = frame;
                    if let Some(o) = frame.as_object_mut() {
                        if wire_is_ok(o) { o.remove("error"); } else { o.remove("result"); }
                    }
                    let _ = reply_tx.send(frame.to_string());
                });
            }
        }
    }
    state.lock().connections -= 1;
}

fn wire_is_ok(o: &serde_json::Map<String, Value>) -> bool {
    o.get("error").is_none_or(Value::is_null)
}

/// Record the request and pick its reply: a registered handler, else a built-in default, else
/// a "method does not exist" error.
fn handle(state: &Mutex<State>, request: &Request) -> Reply {
    let mut recorded = request.clone();
    if recorded.method == "auth.login_ex" {
        for p in &mut recorded.params {
            if let Some(key) = p.get_mut("api_key") {
                *key = Value::String(REDACTED.into());
            }
        }
    }
    let handler = {
        let mut s = state.lock();
        s.received.push(recorded);
        s.handlers
            .iter()
            .rev()
            .find(|(m, _)| *m == request.method)
            .map(|(_, h)| h.clone())
    };
    if let Some(h) = handler {
        return h(request.params.clone());
    }
    default_reply(request)
}

fn default_reply(request: &Request) -> Reply {
    match request.method.as_str() {
        "core.set_options" => Reply::ok(request.params.first().cloned().unwrap_or(json!({}))),
        "auth.login_ex" => {
            let login = request.params.first().cloned().unwrap_or(Value::Null);
            if login["mechanism"] == "API_KEY_PLAIN" && login["api_key"] == TEST_KEY {
                Reply::ok(json!({
                    "response_type": "SUCCESS",
                    "user_info": {
                        "pw_name": login["username"],
                        "privilege": { "roles": ["FULL_ADMIN"] }
                    }
                }))
            } else {
                Reply::ok(json!({ "response_type": "AUTH_ERR" }))
            }
        }
        "auth.logout" => Reply::ok(json!(true)),
        "core.subscribe" => Reply::ok(json!("sub-1")),
        "core.unsubscribe" => Reply::ok(Value::Null),
        "core.ping" => Reply::ok(json!("pong")),
        "system.version" => Reply::ok(json!("TrueNAS-25.10.5")),
        "core.get_jobs" => Reply::ok(json!([])),
        _ => Reply::err(
            -32601,
            "Method does not exist",
            ErrorData {
                reason: Some(format!("{} is not registered on the mock", request.method)),
                ..ErrorData::default()
            },
        ),
    }
}

/// A `core.get_jobs` item with every required field, as the middleware returns it.
pub fn job_item(id: i64, state: &str, result: Value, error: Option<&str>) -> Value {
    json!({
        "id": id,
        "method": "test.method",
        "arguments": [],
        "transient": false,
        "description": null,
        "abortable": true,
        "logs_path": null,
        "logs_excerpt": null,
        "progress": { "percent": if state == "RUNNING" { json!(50) } else { json!(100) }, "description": "working", "extra": null },
        "result": result,
        "result_encoding_error": null,
        "error": error,
        "exception": null,
        "exc_info": null,
        "state": state,
        "time_started": null,
        "time_finished": null,
        "credentials": null,
        "message_ids": [],
    })
}

/// A `collection_update` for a job, as `core.get_jobs` events carry it.
pub fn job_event(id: i64, state: &str, result: Value, error: Option<&str>) -> CollectionUpdate {
    CollectionUpdate {
        msg: truenas_api::protocol::UpdateKind::Changed,
        collection: "core.get_jobs".into(),
        id: Some(json!(id)),
        fields: Some(job_item(id, state, result, error)),
    }
}
