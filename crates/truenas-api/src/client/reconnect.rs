//! Keeping the client connected: the supervisor that reopens a lost connection, and the
//! retry policy for calls that are safe to repeat.

use std::{sync::Arc, time::Duration};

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

/// Runs for the client's lifetime: whenever the current connection ends for a reason other
/// than `close()`, reopen it with backoff and re-run the handshake.
pub(crate) async fn supervise(inner: Arc<Inner>) {
    loop {
        let Some(connection) = inner.connection.read().await.clone() else {
            return;
        };
        let why = connection.closed().await;
        if why == Closed::Requested {
            inner.set_state(ClientState::Closed);
            return;
        }
        tracing::warn!(endpoint = %inner.config.endpoint, ?why, "connection lost; reconnecting");
        *inner.connection.write().await = None;
        inner.set_state(ClientState::Connecting);
        if let Some(m) = &inner.config.metrics {
            m.connected(false);
        }
        let lost_at = tokio::time::Instant::now();
        let mut wait = inner.config.reconnect.initial;
        loop {
            if let Some(limit) = inner.config.reconnect.give_up_after
                && lost_at.elapsed() > limit
            {
                tracing::error!(endpoint = %inner.config.endpoint, "giving up on reconnecting");
                inner.set_state(ClientState::Closed);
                return;
            }
            tokio::time::sleep(jittered(wait)).await;
            wait = (wait * 2).min(inner.config.reconnect.max);
            match inner.open().await {
                Ok((connection, session)) => {
                    *inner.connection.write().await = Some(connection);
                    *inner.session.lock() = session;
                    inner.set_state(ClientState::Connected);
                    if let Some(m) = &inner.config.metrics {
                        m.connected(true);
                        m.reconnected();
                    }
                    break;
                }
                Err(e) => {
                    tracing::warn!(endpoint = %inner.config.endpoint, error = %e, "reconnect failed")
                }
            }
        }
    }
}

/// `true` when another attempt is allowed under `policy` after `attempt` failures.
pub(crate) fn may_retry(policy: RetryPolicy, attempt: u32, error: &Error) -> bool {
    attempt < policy.attempts && error.is_retryable()
}

/// The wait before attempt `attempt` (1-based count of failures so far).
pub(crate) fn backoff(policy: RetryPolicy, attempt: u32) -> Duration {
    jittered(policy.backoff * 2u32.saturating_pow(attempt.saturating_sub(1)))
}
