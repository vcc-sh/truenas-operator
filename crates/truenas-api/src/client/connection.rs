//! One WebSocket connection: a task that owns the socket, sends requests, routes replies to
//! their callers by id, fans notifications out, and keeps the connection alive with pings.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{self, Message, client::IntoClientRequest, http::StatusCode},
};

use crate::{
    error::Error,
    protocol::{CollectionUpdate, ErrorFrame, Incoming, Notification, NotificationMethod, Request},
};

/// How many `core.ping`s may go unanswered before the connection is treated as dead.
const MAX_UNANSWERED_PINGS: usize = 2;
const PING_METHOD: &str = "core.ping";

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// What a waiting caller hears back.
enum Delivery {
    Reply(Result<Value, Box<ErrorFrame>>),
    /// The frame never left this process: the socket failed before or during the write.
    NotSent,
}

/// What the task does with an outgoing message.
enum Outgoing {
    Call {
        request: Request,
        reply: oneshot::Sender<Delivery>,
    },
    /// The caller stopped waiting; a reply for this id is dropped on arrival.
    Cancel(String),
    Close,
}

/// Why a request produced no result.
pub(crate) enum RequestFailure {
    /// Nothing reached the box; the call is safe to send again on another connection.
    NotSent,
    Failed(Error),
}

/// Why the connection task stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// `close()` was called or every handle on the connection was dropped.
    Requested,
    /// The server closed the socket or the transport failed.
    Lost,
    /// Too many pings went unanswered, or a write did not complete in time.
    Unresponsive,
}

pub(crate) struct ConnectOptions<'a> {
    pub url: &'a str,
    pub connector: Connector,
    pub user_agent: &'a str,
    pub connect_timeout: Duration,
    /// Also the time one socket write may take before the connection is declared dead.
    pub ping_interval: Duration,
}

/// A live connection. Cheap to clone; the task runs until the socket closes.
#[derive(Clone)]
pub(crate) struct Connection {
    tx: mpsc::Sender<Outgoing>,
    events: broadcast::Sender<CollectionUpdate>,
    closed: watch::Receiver<Option<Closed>>,
}

impl Connection {
    /// Open the socket and start the task.
    pub(crate) async fn open(options: ConnectOptions<'_>) -> Result<Self, Error> {
        if options.ping_interval.is_zero() {
            return Err(Error::Config("ping interval must be non-zero".into()));
        }
        let mut request = options
            .url
            .into_client_request()
            .map_err(Error::transport)?;
        request.headers_mut().insert(
            "User-Agent",
            options
                .user_agent
                .parse()
                .map_err(|_| Error::Config("user agent is not a valid header value".into()))?,
        );
        let connecting =
            connect_async_tls_with_config(request, None, true, Some(options.connector));
        let (socket, _response) = tokio::time::timeout(options.connect_timeout, connecting)
            .await
            .map_err(|_| Error::Timeout {
                method: "connect".into(),
                after: options.connect_timeout,
            })?
            .map_err(|e| match e {
                tungstenite::Error::Http(response)
                    if matches!(
                        response.status(),
                        StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST
                    ) =>
                {
                    Error::ApiVersionUnsupported {
                        pinned: crate::API_VERSION,
                        status: response.status().as_u16(),
                    }
                }
                other => Error::transport(other),
            })?;
        let (tx, rx) = mpsc::channel(64);
        let (events, _) = broadcast::channel(256);
        let (closed_tx, closed) = watch::channel(None);
        tokio::spawn(run(
            socket,
            rx,
            events.clone(),
            closed_tx,
            options.ping_interval,
        ));
        Ok(Self { tx, events, closed })
    }

    /// Send one request and wait for its reply until `deadline`; `budget` is the whole call
    /// timeout, for the error message.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Vec<Value>,
        deadline: Instant,
        budget: Duration,
    ) -> Result<Value, RequestFailure> {
        let request = Request::new(method, params);
        let id = request.id.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        let queued = tokio::time::timeout_at(
            deadline,
            self.tx.send(Outgoing::Call {
                request,
                reply: reply_tx,
            }),
        )
        .await;
        match queued {
            Ok(Ok(())) => {}
            // The task is gone: the frame was never written.
            Ok(Err(_)) => return Err(RequestFailure::NotSent),
            Err(_elapsed) => {
                return Err(RequestFailure::Failed(Error::Timeout {
                    method: method.to_string(),
                    after: budget,
                }));
            }
        }
        match tokio::time::timeout_at(deadline, reply_rx).await {
            Ok(Ok(Delivery::Reply(Ok(value)))) => Ok(value),
            Ok(Ok(Delivery::Reply(Err(frame)))) => {
                // `trace` and `extra` stay out: they carry server paths and call arguments.
                let data = frame.data.as_ref();
                tracing::debug!(
                    method,
                    code = frame.code,
                    errname = data.and_then(|d| d.errname.as_deref()),
                    reason = data.and_then(|d| d.reason.as_deref()),
                    "call failed"
                );
                Err(RequestFailure::Failed(Error::from_frame(method, *frame)))
            }
            Ok(Ok(Delivery::NotSent)) => Err(RequestFailure::NotSent),
            // The task ended with the call pending: it may or may not have run.
            Ok(Err(_dropped)) => Err(RequestFailure::Failed(Error::Disconnected {
                method: method.to_string(),
            })),
            Err(_elapsed) => {
                // Best effort: if the task is gone the id can no longer be answered anyway.
                let _ = self.tx.try_send(Outgoing::Cancel(id));
                Err(RequestFailure::Failed(Error::Timeout {
                    method: method.to_string(),
                    after: budget,
                }))
            }
        }
    }

    /// Every `collection_update` from now on. Lagging receivers lose the oldest events.
    pub(crate) fn events(&self) -> broadcast::Receiver<CollectionUpdate> {
        self.events.subscribe()
    }

    /// Resolves when the task has stopped, with why.
    pub(crate) async fn closed(&self) -> Closed {
        let mut rx = self.closed.clone();
        loop {
            if let Some(why) = *rx.borrow_and_update() {
                return why;
            }
            if rx.changed().await.is_err() {
                return Closed::Lost;
            }
        }
    }

    /// Whether the task has stopped.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.borrow().is_some()
    }

    /// Ask the task to send a close frame and stop.
    pub(crate) async fn close(&self) {
        let _ = self.tx.send(Outgoing::Close).await;
    }
}

/// One socket write, bounded: a peer that stops reading must not park the whole task.
async fn write(socket: &mut Socket, text: String, limit: Duration) -> Result<(), Closed> {
    match tokio::time::timeout(limit, socket.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "socket write failed");
            Err(Closed::Lost)
        }
        Err(_elapsed) => {
            tracing::warn!(
                ?limit,
                "a socket write did not complete; dropping the connection"
            );
            Err(Closed::Unresponsive)
        }
    }
}

async fn run(
    mut socket: Socket,
    mut rx: mpsc::Receiver<Outgoing>,
    events: broadcast::Sender<CollectionUpdate>,
    closed: watch::Sender<Option<Closed>>,
    ping_interval: Duration,
) {
    let mut pending: HashMap<String, oneshot::Sender<Delivery>> = HashMap::new();
    let mut pings_in_flight: HashSet<String> = HashSet::new();
    let mut ping = tokio::time::interval(ping_interval);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await; // the first tick is immediate
    let why = loop {
        tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(Outgoing::Call { request, reply }) => {
                    let Ok(text) = serde_json::to_string(&request) else {
                        continue; // Request is plain data; this cannot fail
                    };
                    tracing::debug!(method = %request.method, "call");
                    if let Err(why) = write(&mut socket, text, ping_interval).await {
                        // The caller may send it again elsewhere; the frame never left.
                        let _ = reply.send(Delivery::NotSent);
                        break why;
                    }
                    pending.insert(request.id, reply);
                }
                Some(Outgoing::Cancel(id)) => {
                    pending.remove(&id);
                }
                // `None`: every handle on the connection is gone.
                Some(Outgoing::Close) | None => {
                    let _ = tokio::time::timeout(ping_interval, socket.close(None)).await;
                    break Closed::Requested;
                }
            },
            _ = ping.tick() => {
                if pings_in_flight.len() >= MAX_UNANSWERED_PINGS {
                    tracing::warn!(unanswered = pings_in_flight.len(), "the box did not answer pings; dropping the connection");
                    break Closed::Unresponsive;
                }
                let request = Request::new(PING_METHOD, vec![]);
                let Ok(text) = serde_json::to_string(&request) else { continue };
                pings_in_flight.insert(request.id);
                if let Err(why) = write(&mut socket, text, ping_interval).await {
                    break why;
                }
            }
            incoming = socket.next() => {
                let message = match incoming {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => {
                        tracing::debug!(error = %e, "socket error");
                        break Closed::Lost;
                    }
                    None => break Closed::Lost,
                };
                let text = match message {
                    Message::Text(t) => t,
                    Message::Close(_) => break Closed::Lost,
                    Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => continue,
                };
                match serde_json::from_str::<Incoming>(&text) {
                    Ok(Incoming::Reply(reply)) => {
                        let reply = *reply;
                        if pings_in_flight.remove(&reply.id) {
                            continue;
                        }
                        match pending.remove(&reply.id) {
                            // The caller may have stopped waiting; nothing to do then.
                            Some(waiter) => { let _ = waiter.send(Delivery::Reply(reply.into_result())); }
                            None => tracing::debug!(id = %reply.id, "reply for no pending call (timed out or unknown); dropped"),
                        }
                    }
                    Ok(Incoming::Notification(Notification { method, params })) => match method {
                        NotificationMethod::CollectionUpdate => {
                            match serde_json::from_value::<CollectionUpdate>(params) {
                                // No subscribers is the normal idle state.
                                Ok(update) => { let _ = events.send(update); }
                                Err(e) => tracing::debug!(error = %e, "collection_update with an unexpected shape; dropped"),
                            }
                        }
                        NotificationMethod::NotifyUnsubscribed => {
                            // Only the collection name: the params may carry server detail.
                            tracing::warn!(collection = %params["collection"], "the box ended a subscription");
                        }
                        NotificationMethod::Other(name) => {
                            tracing::debug!(%name, "unknown notification; dropped");
                        }
                    },
                    Err(e) => tracing::debug!(error = %e, "frame is not JSON-RPC; dropped"),
                }
            }
        }
    };
    // Dropping the waiters tells every pending caller the connection is gone.
    pending.clear();
    let _ = closed.send(Some(why));
}
