//! Keeping the client connected: the supervisor that reopens a lost connection, and the
//! retry policy for calls that are safe to repeat.

use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use tokio::time::Instant;

use crate::{
    client::{ClientState, Closed, Inner},
    error::Error,
};

/// How a lost connection is reopened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectConfig {
    /// The first wait after a loss; doubles each failed attempt.
    pub initial: Duration,
    /// The longest wait between attempts.
    pub max: Duration,
    /// Stop trying after this long since the loss (`None`: never).
    pub give_up_after: Option<Duration>,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            give_up_after: None,
        }
    }
}

/// Repeating a call that failed before it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts, including the first.
    pub attempts: u32,
    /// The wait before the second attempt; doubles each time.
    pub backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            backoff: Duration::from_millis(200),
        }
    }
}

/// `base` scaled by a factor in `[0.8, 1.2)`.
pub(crate) fn jittered(base: Duration) -> Duration {
    base.mul_f64(0.8 + fastrand::f64() * 0.4)
}

/// Runs while a `Client` exists: whenever the current connection ends for a reason other than
/// `close()`, reopen it with backoff and re-run the handshake. Holds the client weakly so
/// dropping every handle ends the connection and this task with it.
pub(crate) async fn supervise(inner: Weak<Inner>) {
    loop {
        let connection = {
            let Some(inner) = inner.upgrade() else { return };
            inner.connection.read().await.clone()
        };
        // `None` with a live `Inner` means `close()` already took the connection.
        let Some(connection) = connection else { return };
        let why = connection.closed().await;
        drop(connection);
        let Some(strong) = inner.upgrade() else {
            return;
        };
        if strong.is_closed() {
            return;
        }
        if why == Closed::Requested {
            strong.set_closed("close() was called");
            return;
        }
        tracing::warn!(endpoint = %strong.config.endpoint, ?why, "connection lost; reconnecting");
        *strong.connection.write().await = None;
        strong.set_state(ClientState::Connecting);
        if let Some(m) = &strong.config.metrics {
            m.connected(false);
        }
        let config = strong.config.reconnect.clone();
        drop(strong);
        if !reopen(&inner, &config).await {
            return;
        }
    }
}

/// Reopen with backoff. `false` when the client went away or was closed meanwhile.
async fn reopen(inner: &Weak<Inner>, config: &ReconnectConfig) -> bool {
    let lost_at = Instant::now();
    let mut wait = config.initial;
    loop {
        tokio::time::sleep(jittered(wait)).await;
        wait = (wait * 2).min(config.max);
        let Some(strong) = inner.upgrade() else {
            return false;
        };
        if strong.is_closed() {
            return false;
        }
        if let Some(limit) = config.give_up_after
            && lost_at.elapsed() > limit
        {
            tracing::error!(endpoint = %strong.config.endpoint, "giving up on reconnecting");
            strong.set_closed(format!("gave up reconnecting after {limit:?}"));
            return false;
        }
        match strong.open().await {
            Ok((connection, session)) => {
                *strong.connection.write().await = Some(connection);
                *strong.session.lock() = session;
                strong.set_state(ClientState::Connected);
                if let Some(m) = &strong.config.metrics {
                    m.connected(true);
                    m.reconnected();
                }
                return true;
            }
            Err(e) if is_terminal(&e) => {
                tracing::error!(endpoint = %strong.config.endpoint, error = %e, "reconnect failed for good");
                strong.set_closed(format!("reconnect failed: {e}"));
                return false;
            }
            Err(e) => {
                tracing::warn!(endpoint = %strong.config.endpoint, error = %e, "reconnect failed")
            }
        }
    }
}

/// A handshake failure another attempt cannot cure: the key, the API version or the TLS
/// configuration changed under the client.
fn is_terminal(e: &Error) -> bool {
    matches!(
        e,
        Error::AuthFailed | Error::ApiVersionUnsupported { .. } | Error::Config(_) | Error::Tls(_)
    )
}

/// `true` when another attempt is allowed under `policy` after `attempt` failures.
pub(crate) fn may_retry(policy: RetryPolicy, attempt: u32, error: &Error) -> bool {
    attempt < policy.attempts && error.is_retryable()
}

/// The wait before attempt `attempt` (1-based count of failures so far).
pub(crate) fn backoff(policy: RetryPolicy, attempt: u32) -> Duration {
    jittered(policy.backoff * 2u32.saturating_pow(attempt.saturating_sub(1)))
}

/// Keeps `Arc` in the signature's vocabulary for `connect()`.
pub(crate) fn weak(inner: &Arc<Inner>) -> Weak<Inner> {
    Arc::downgrade(inner)
}
