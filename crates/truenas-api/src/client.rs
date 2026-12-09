//! The client: one WebSocket connection to one box, logged in with an API key.

mod connection;
mod jobs;
mod reconnect;
mod tls;

use std::{fmt, str::FromStr, sync::Arc, time::Duration};

pub(crate) use connection::{Closed, Connection, RequestFailure};
pub use jobs::{JobHandle, JobProgress};
pub use reconnect::{ReconnectConfig, RetryPolicy};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{RwLock, Semaphore, watch};

use crate::{
    error::{Error, Result},
    metrics::{Metrics, Outcome},
    secret::Secret,
};

/// The default per-call timeout.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The default time allowed for the TCP, TLS and WebSocket handshakes together.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often `core.ping` is sent, as the official client does.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(20);
/// The middleware allows 20 concurrent calls per connection; two are kept for pings and
/// the client's own job bookkeeping.
pub const MAX_INFLIGHT: usize = 18;
const JOBS_EVENT: &str = "core.get_jobs";

/// Where the client is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientState {
    /// Logged in; calls go out.
    Connected,
    /// The connection was lost and is being reopened; calls wait.
    Connecting,
    /// `close()` was called or reconnecting was given up; calls fail with `Disconnected`.
    Closed,
}

/// Where a box is: scheme, host and port, nothing else. `https://nas.example.test`,
/// `wss://nas.example.test:444`, `http://` and `ws://` for a box without TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint(url::Url);

impl Endpoint {
    /// Parse and check an address.
    ///
    /// # Errors
    /// `Error::Config` for an unparsable URL, a scheme other than `http(s)`/`ws(s)`, a missing
    /// host, or a path, query or fragment: the API path is this crate's to add.
    pub fn parse(address: &str) -> Result<Self> {
        let url = url::Url::parse(address)
            .map_err(|e| Error::Config(format!("endpoint {address:?}: {e}")))?;
        if !matches!(url.scheme(), "https" | "http" | "wss" | "ws") {
            return Err(Error::Config(format!(
                "endpoint {address:?}: scheme must be https, http, wss or ws"
            )));
        }
        if url.host_str().is_none() {
            return Err(Error::Config(format!("endpoint {address:?}: no host")));
        }
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err(Error::Config(format!(
                "endpoint {address:?}: give scheme, host and port only; the API path is added"
            )));
        }
        Ok(Self(url))
    }

    /// Whether the connection is TLS.
    pub fn is_tls(&self) -> bool {
        matches!(self.0.scheme(), "https" | "wss")
    }

    /// The WebSocket URL of the pinned API version on this box.
    pub fn websocket_url(&self) -> String {
        let scheme = if self.is_tls() { "wss" } else { "ws" };
        let port = self.0.port().map(|p| format!(":{p}")).unwrap_or_default();
        format!(
            "{scheme}://{}{port}{}",
            self.0.host_str().unwrap_or_default(),
            crate::api_path()
        )
    }
}

impl FromStr for Endpoint {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let port = self.0.port().map(|p| format!(":{p}")).unwrap_or_default();
        write!(
            f,
            "{}://{}{port}",
            self.0.scheme(),
            self.0.host_str().unwrap_or_default()
        )
    }
}

/// Who logs in. API keys are bound to a user since TrueNAS 25.04.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub api_key: Secret,
}

/// What the login reply says about the session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionInfo {
    pub username: String,
    pub roles: Vec<String>,
}

/// Builds a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientBuilder {
    endpoint: Endpoint,
    credentials: Credentials,
    insecure_skip_verify: bool,
    ca_pem: Option<Vec<u8>>,
    call_timeout: Duration,
    connect_timeout: Duration,
    ping_interval: Duration,
    user_agent: String,
    reconnect: ReconnectConfig,
    metrics: Option<Metrics>,
}

impl ClientBuilder {
    /// How a lost connection is reopened.
    pub fn reconnect(mut self, config: ReconnectConfig) -> Self {
        self.reconnect = config;
        self
    }

    /// Record calls, jobs and connection state into these metrics.
    pub fn metrics(mut self, metrics: Metrics) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Accept any TLS certificate (a box on its factory self-signed certificate).
    pub fn insecure_skip_verify(mut self, yes: bool) -> Self {
        self.insecure_skip_verify = yes;
        self
    }

    /// Trust these PEM certificates in addition to the system roots.
    pub fn ca_certificates_pem(mut self, pem: impl Into<Vec<u8>>) -> Self {
        self.ca_pem = Some(pem.into());
        self
    }

    /// How long one call may wait for its reply.
    pub fn call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// How long the handshakes may take together.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// How often `core.ping` keeps the connection alive; two unanswered pings drop it.
    pub fn ping_interval(mut self, interval: Duration) -> Self {
        self.ping_interval = interval;
        self
    }

    /// The `User-Agent` header of the WebSocket upgrade.
    pub fn user_agent(mut self, value: impl Into<String>) -> Self {
        self.user_agent = value.into();
        self
    }

    /// Connect, set connection options, log in and subscribe to job events.
    ///
    /// # Errors
    /// `ApiVersionUnsupported` when the box lacks the pinned path, `AuthFailed` when the key is
    /// refused, `Transport`/`Tls`/`Timeout` when the socket cannot be opened.
    pub async fn connect(self) -> Result<Client> {
        if self.ping_interval.is_zero() {
            return Err(Error::Config("ping interval must be non-zero".into()));
        }
        let (state, _) = watch::channel(ClientState::Connecting);
        let inner = Arc::new(Inner {
            config: self,
            connection: RwLock::new(None),
            session: parking_lot::Mutex::new(SessionInfo::default()),
            state,
            closed_reason: parking_lot::Mutex::new(None),
            inflight: Semaphore::new(MAX_INFLIGHT),
        });
        let (connection, session) = inner.open().await?;
        *inner.connection.write().await = Some(connection);
        *inner.session.lock() = session;
        inner.set_state(ClientState::Connected);
        if let Some(m) = &inner.config.metrics {
            m.connected(true);
        }
        tokio::spawn(reconnect::supervise(reconnect::weak(&inner)));
        Ok(Client { inner })
    }
}

pub(crate) struct Inner {
    pub(crate) config: ClientBuilder,
    pub(crate) connection: RwLock<Option<Connection>>,
    pub(crate) session: parking_lot::Mutex<SessionInfo>,
    state: watch::Sender<ClientState>,
    /// Why the client is `Closed`, for the error every later call gets.
    closed_reason: parking_lot::Mutex<Option<String>>,
    inflight: Semaphore,
}

impl Inner {
    pub(crate) fn set_state(&self, state: ClientState) {
        // `send` refuses to store a value while nobody holds a receiver; `send_replace` stores
        // it for the next `state()` and for `live_connection`.
        self.state.send_replace(state);
    }

    pub(crate) fn is_closed(&self) -> bool {
        *self.state.borrow() == ClientState::Closed
    }

    /// Close for good. The first reason wins; later ones describe consequences, not causes.
    pub(crate) fn set_closed(&self, reason: impl Into<String>) {
        {
            let mut current = self.closed_reason.lock();
            if current.is_none() {
                *current = Some(reason.into());
            }
        }
        self.set_state(ClientState::Closed);
        if let Some(m) = &self.config.metrics {
            m.connected(false);
        }
    }

    /// The error a call gets once the client is closed.
    pub(crate) fn closed_error(&self, method: &str) -> Error {
        Error::Closed {
            method: method.to_string(),
            reason: self
                .closed_reason
                .lock()
                .clone()
                .unwrap_or_else(|| "closed".to_string()),
        }
    }

    /// Open a connection and run the handshake the official client runs: options, login,
    /// job events.
    pub(crate) async fn open(&self) -> Result<(Connection, SessionInfo)> {
        let connector = tls::connector(
            self.config.insecure_skip_verify,
            self.config.ca_pem.as_deref(),
        )?;
        let url = self.config.endpoint.websocket_url();
        let connection = Connection::open(connection::ConnectOptions {
            url: &url,
            connector,
            user_agent: &self.config.user_agent,
            connect_timeout: self.config.connect_timeout,
            ping_interval: self.config.ping_interval,
        })
        .await?;
        let budget = self.config.call_timeout;
        let handshake = |method: &'static str, params: Vec<Value>| {
            let connection = &connection;
            async move {
                connection
                    .request(method, params, tokio::time::Instant::now() + budget, budget)
                    .await
                    .map_err(|f| match f {
                        RequestFailure::NotSent
                        | RequestFailure::Failed(Error::Disconnected { .. }) => {
                            Error::Disconnected {
                                method: method.to_string(),
                            }
                        }
                        RequestFailure::Failed(e) => e,
                    })
            }
        };
        // Legacy job behaviour: a job method answers with its id at once and the result comes
        // through `core.get_jobs`. Without it the box blocks until the job ends and answers with
        // the result, so the id, which a restarted caller resumes from, is never seen.
        handshake("core.set_options", vec![json!({ "legacy_jobs": true })]).await?;
        let session = {
            // The one place the key is read: into the login frame, which is sent and dropped.
            let login = json!({
                "mechanism": "API_KEY_PLAIN",
                "username": self.config.credentials.username,
                "api_key": self.config.credentials.api_key.expose(),
            });
            let reply = handshake("auth.login_ex", vec![login]).await?;
            session_from_login(&self.config.credentials.username, reply)?
        };
        handshake("core.subscribe", vec![json!(JOBS_EVENT)]).await?;
        tracing::info!(endpoint = %self.config.endpoint, user = %session.username, "connected");
        Ok((connection, session))
    }
}

#[derive(Deserialize)]
struct LoginReply {
    response_type: LoginResponseType,
    #[serde(default)]
    user_info: Option<Value>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum LoginResponseType {
    Success,
    AuthErr,
    Expired,
    Otp,
    Redirect,
    #[serde(other)]
    Other,
}

fn session_from_login(username: &str, reply: Value) -> Result<SessionInfo> {
    let reply: LoginReply = serde_json::from_value(reply).map_err(|source| Error::Decode {
        method: "auth.login_ex".into(),
        source,
    })?;
    match reply.response_type {
        LoginResponseType::Success => {}
        LoginResponseType::AuthErr | LoginResponseType::Expired => return Err(Error::AuthFailed),
        other => {
            return Err(Error::Config(format!(
                "auth.login_ex answered {other:?}; API keys need no second factor or redirect"
            )));
        }
    }
    let info = reply.user_info.unwrap_or(Value::Null);
    let roles = info["privilege"]["roles"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Ok(SessionInfo {
        username: info["pw_name"].as_str().unwrap_or(username).to_string(),
        roles,
    })
}

/// A logged-in connection to one box. Cheap to clone; every clone shares the connection.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.inner.config.endpoint)
            .field("username", &self.inner.config.credentials.username)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Start building a client for `endpoint` as `credentials`.
    pub fn builder(endpoint: Endpoint, credentials: Credentials) -> ClientBuilder {
        ClientBuilder {
            endpoint,
            credentials,
            insecure_skip_verify: false,
            ca_pem: None,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            user_agent: concat!("truenas-api/", env!("CARGO_PKG_VERSION")).to_string(),
            reconnect: ReconnectConfig::default(),
            metrics: None,
        }
    }

    /// Where the client is; changes arrive on the receiver.
    pub fn state(&self) -> watch::Receiver<ClientState> {
        self.inner.state.subscribe()
    }

    /// The metrics this client records into, if any.
    pub fn metrics(&self) -> Option<&Metrics> {
        self.inner.config.metrics.as_ref()
    }

    /// The box this client talks to.
    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.config.endpoint
    }

    /// What the login said about the session.
    pub fn session(&self) -> SessionInfo {
        self.inner.session.lock().clone()
    }

    /// Call any method with positional JSON parameters.
    ///
    /// # Errors
    /// `Api`/`RoleDenied`/`TooManyCalls` for a server-side refusal, `Timeout` after the call
    /// timeout, `Disconnected` if the connection dropped meanwhile.
    pub async fn call_raw(&self, method: &str, params: Vec<Value>) -> Result<Value> {
        self.call_decoded(method, params, Ok).await
    }

    /// One call, decoded by `decode`, with the metrics recorded once from the final outcome.
    /// A frame that never left this process (the socket died under it) is sent again on the
    /// next connection within the same timeout.
    pub(crate) async fn call_decoded<T>(
        &self,
        method: &str,
        params: Vec<Value>,
        decode: impl Fn(Value) -> Result<T>,
    ) -> Result<T> {
        let budget = self.inner.config.call_timeout;
        let deadline = tokio::time::Instant::now() + budget;
        let metrics = self.inner.config.metrics.as_ref();
        loop {
            let connection = self.live_connection(method, deadline, budget).await?;
            let _permit = tokio::time::timeout_at(deadline, self.inner.inflight.acquire())
                .await
                .map_err(|_| Error::Timeout {
                    method: method.to_string(),
                    after: budget,
                })?
                .map_err(|_| self.inner.closed_error(method))?;
            if let Some(m) = metrics {
                m.call_started();
            }
            let started = tokio::time::Instant::now();
            let result = match connection
                .request(method, params.clone(), deadline, budget)
                .await
            {
                Err(RequestFailure::NotSent) => {
                    if let Some(m) = metrics {
                        m.call_abandoned();
                    }
                    // The connection is dying; wait for the task to say so, then go again.
                    if tokio::time::timeout_at(deadline, connection.closed())
                        .await
                        .is_err()
                    {
                        return Err(Error::NotConnected {
                            method: method.to_string(),
                            after: budget,
                        });
                    }
                    continue;
                }
                Err(RequestFailure::Failed(e)) => Err(e),
                Ok(value) => decode(value),
            };
            if let Some(m) = metrics {
                let outcome = result.as_ref().map_or_else(Outcome::of, |_| Outcome::Ok);
                m.call_finished(method, outcome, started.elapsed());
            }
            return result;
        }
    }

    /// `call_raw`, repeated under `policy` when the call failed before it ran
    /// (`TooManyCalls`, `Disconnected`, `Timeout`). A method with side effects should be
    /// retried only when running it twice is harmless.
    pub async fn call_with_retry(
        &self,
        method: &str,
        params: Vec<Value>,
        policy: RetryPolicy,
    ) -> Result<Value> {
        let mut failures = 0;
        loop {
            match self.call_raw(method, params.clone()).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    failures += 1;
                    if !reconnect::may_retry(policy, failures, &e) {
                        return Err(e);
                    }
                    tracing::debug!(method, attempt = failures, error = %e, "retrying");
                    tokio::time::sleep(reconnect::backoff(policy, failures)).await;
                }
            }
        }
    }

    /// The current connection, waiting through a reconnect until `deadline`.
    ///
    /// # Errors
    /// `Closed` with the reason once the client is closed; `NotConnected` when the deadline
    /// passes while the connection is still being reopened.
    pub(crate) async fn live_connection(
        &self,
        method: &str,
        deadline: tokio::time::Instant,
        budget: Duration,
    ) -> Result<Connection> {
        let mut state = self.inner.state.subscribe();
        loop {
            let current = *state.borrow_and_update();
            match current {
                ClientState::Connected => {
                    if let Some(c) = self.inner.connection.read().await.clone()
                        && !c.is_closed()
                    {
                        return Ok(c);
                    }
                    // Lost but the supervisor has not noticed yet; wait for its state change.
                }
                ClientState::Connecting => {}
                ClientState::Closed => return Err(self.inner.closed_error(method)),
            }
            if tokio::time::timeout_at(deadline, state.changed())
                .await
                .is_err()
            {
                return Err(Error::NotConnected {
                    method: method.to_string(),
                    after: budget,
                });
            }
        }
    }

    /// Every `collection_update` the box pushes from now on (job progress, subscribed
    /// collections) **on the current connection**: the receiver ends when that connection
    /// does, and a reconnected client needs a new one. A receiver that falls behind loses
    /// the oldest events.
    ///
    /// # Errors
    /// `Closed` once the client is closed, `NotConnected` while a reconnect is in progress.
    pub async fn events(
        &self,
    ) -> Result<tokio::sync::broadcast::Receiver<crate::protocol::CollectionUpdate>> {
        let budget = self.inner.config.call_timeout;
        let connection = self
            .live_connection("subscribe", tokio::time::Instant::now() + budget, budget)
            .await?;
        Ok(connection.events())
    }

    /// Log out and close the connection, and stop reconnecting. Closing a client that is
    /// already closed, or is between connections, is fine.
    pub async fn close(self) -> Result<()> {
        self.inner.set_closed("close() was called");
        let connection = self.inner.connection.write().await.take();
        if let Some(connection) = connection {
            // Logging out is a courtesy; the close is what matters.
            let budget = self.inner.config.call_timeout;
            let _ = connection
                .request(
                    "auth.logout",
                    vec![],
                    tokio::time::Instant::now() + budget,
                    budget,
                )
                .await;
            connection.close().await;
            let _ = tokio::time::timeout(budget, connection.closed()).await;
        }
        Ok(())
    }
}
