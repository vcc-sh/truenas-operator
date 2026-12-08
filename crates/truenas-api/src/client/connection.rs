//! One WebSocket connection: a task that owns the socket, sends requests, routes replies to
//! their callers by id, fans notifications out, and keeps the connection alive with pings.

use std::{collections::HashMap, time::Duration};

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{self, Message, client::IntoClientRequest, http::StatusCode},
};

use crate::{
    error::{Error, Result},
    protocol::{CollectionUpdate, ErrorFrame, Incoming, Notification, NotificationMethod, Request},
};

/// How many `core.ping`s may go unanswered before the connection is treated as dead.
const MAX_UNANSWERED_PINGS: u32 = 2;
const PING_METHOD: &str = "core.ping";

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// What the task does with an outgoing message.
enum Outgoing {
    Call {
        request: Request,
        reply: oneshot::Sender<std::result::Result<Value, Box<ErrorFrame>>>,
    },
    /// The caller stopped waiting; a reply for this id is dropped on arrival.
    Cancel(String),
    Close,
}

/// Why the connection task stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// `close()` was called.
    Requested,
    /// The server closed the socket or the transport failed.
    Lost,
    /// Too many pings went unanswered.
    Unresponsive,
}

pub(crate) struct ConnectOptions<'a> {
    pub url: &'a str,
    pub connector: Connector,
    pub user_agent: &'a str,
    pub connect_timeout: Duration,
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
    pub(crate) async fn open(options: ConnectOptions<'_>) -> Result<Self> {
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

    /// Send one request and wait for its reply, up to `timeout`.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let request = Request::new(method, params);
        let id = request.id.clone();
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Outgoing::Call {
                request,
                reply: reply_tx,
            })
            .await
            .map_err(|_| Error::Disconnected {
                method: method.to_string(),
            })?;
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(frame))) => Err(Error::from_frame(method, *frame)),
            Ok(Err(_dropped)) => Err(Error::Disconnected {
                method: method.to_string(),
            }),
            Err(_elapsed) => {
                // Best effort: if the task is gone the id can no longer be answered anyway.
                let _ = self.tx.try_send(Outgoing::Cancel(id));
                Err(Error::Timeout {
                    method: method.to_string(),
                    after: timeout,
                })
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

async fn run(
    mut socket: Socket,
    mut rx: mpsc::Receiver<Outgoing>,
    events: broadcast::Sender<CollectionUpdate>,
    closed: watch::Sender<Option<Closed>>,
    ping_interval: Duration,
) {
    let mut pending: HashMap<String, oneshot::Sender<std::result::Result<Value, Box<ErrorFrame>>>> =
        HashMap::new();
    let mut pings_in_flight: HashMap<String, ()> = HashMap::new();
    let mut ping = tokio::time::interval(ping_interval);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await; // the first tick is immediate
    let why = loop {
        tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(Outgoing::Call { request, reply }) => {
                    let text = match serde_json::to_string(&request) {
                        Ok(t) => t,
                        Err(_) => continue, // Request is plain data; this cannot fail
                    };
                    tracing::debug!(method = %request.method, "call");
                    pending.insert(request.id, reply);
                    if socket.send(Message::text(text)).await.is_err() {
                        break Closed::Lost;
                    }
                }
                Some(Outgoing::Cancel(id)) => {
                    pending.remove(&id);
                }
                Some(Outgoing::Close) => {
                    let _ = socket.close(None).await;
                    break Closed::Requested;
                }
                None => {
                    let _ = socket.close(None).await;
                    break Closed::Requested;
                }
            },
            _ = ping.tick() => {
                if pings_in_flight.len() as u32 >= MAX_UNANSWERED_PINGS {
                    tracing::warn!("the box did not answer {} pings; dropping the connection", pings_in_flight.len());
                    break Closed::Unresponsive;
                }
                let request = Request::new(PING_METHOD, vec![]);
                let Ok(text) = serde_json::to_string(&request) else { continue };
                pings_in_flight.insert(request.id, ());
                if socket.send(Message::text(text)).await.is_err() {
                    break Closed::Lost;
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
                        if pings_in_flight.remove(&reply.id).is_some() {
                            continue;
                        }
                        match pending.remove(&reply.id) {
                            // The caller may have stopped waiting; nothing to do then.
                            Some(waiter) => { let _ = waiter.send(reply.into_result()); }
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
                            tracing::warn!(params = %params, "the box ended a subscription");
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
    // Every waiter learns the connection is gone; a dropped receiver is a caller that left.
    for (_, waiter) in pending.drain() {
        drop(waiter);
    }
    let _ = closed.send(Some(why));
}
