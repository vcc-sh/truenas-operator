//! What a call can fail with.

use std::time::Duration;

use serde_json::Value;

use crate::{
    job::{JobId, JobState},
    protocol::{CODE_TOO_MANY_CALLS, ErrorFrame},
};

/// `Result` with this crate's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything the client reports. Server stack traces (`data.trace`) are dropped on purpose:
/// they carry server paths and call arguments.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The middleware answered with an error (boxed: it is the one wide variant).
    #[error("{0}")]
    Api(Box<ApiError>),
    /// The username and API key were not accepted.
    #[error("authentication failed: the box did not accept the username and API key")]
    AuthFailed,
    /// The key's roles do not allow this method (`EPERM`/`EACCES` from the middleware).
    #[error("{method}: the API key's roles do not allow this call")]
    RoleDenied { method: String },
    /// The box did not serve the pinned API version's WebSocket path.
    #[error(
        "the box does not serve API version {pinned} (HTTP {status} on its path); upgrade the \
         box or this client"
    )]
    ApiVersionUnsupported { pinned: &'static str, status: u16 },
    /// The connection closed while the call was in flight; the call may or may not have run.
    #[error("disconnected while {method} was in flight")]
    Disconnected { method: String },
    /// The connection was lost and had not come back within the call timeout; nothing was
    /// sent.
    #[error("{method} was not sent: the connection was lost and not back after {after:?}")]
    NotConnected { method: String, after: Duration },
    /// The client is closed: `close()` was called, or reconnecting stopped for the stated
    /// reason (the key was refused, the box lost the API version, the retries were exhausted).
    #[error("{method} was not sent: the client is closed ({reason})")]
    Closed { method: String, reason: String },
    /// No reply within the call timeout; the call may or may not have run.
    #[error("{method}: no reply after {after:?}")]
    Timeout { method: String, after: Duration },
    /// The middleware refused the call because the connection has too many in flight.
    #[error("{method}: too many concurrent calls on this connection")]
    TooManyCalls { method: String },
    /// A reply that does not match the API document's result type.
    #[error("{method}: reply does not match the API document: {source}")]
    Decode {
        method: String,
        #[source]
        source: serde_json::Error,
    },
    /// The parameters could not be represented as JSON.
    #[error("{method}: parameters are not JSON: {source}")]
    Encode {
        method: String,
        #[source]
        source: serde_json::Error,
    },
    /// The WebSocket or the TCP connection failed.
    #[error("transport: {0}")]
    Transport(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The TLS configuration or handshake failed.
    #[error("tls: {0}")]
    Tls(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A builder or endpoint value that cannot work.
    #[error("{0}")]
    Config(String),
    /// A typed `call` on a method that returns a job; use `submit` or `call_job`.
    #[error("{method} is a job; use submit or call_job")]
    JobMethod { method: String },
    /// The job finished in a state other than success.
    #[error("job {id} ended {state}{}", .error.as_deref().map(|e| format!(": {e}")).unwrap_or_default())]
    Job {
        id: JobId,
        state: JobState,
        error: Option<String>,
    },
    /// `core.get_jobs` no longer lists the job (the middleware restarted or pruned it).
    #[error("job {0} is no longer listed by the box")]
    JobGone(JobId),
    /// The job did not finish within the wait.
    #[error("job {0} did not finish in time")]
    JobTimeout(JobId),
}

/// What the middleware said when it refused or failed a call.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{method}: {}", describe(.message, .errname.as_deref(), .reason.as_deref()))]
pub struct ApiError {
    pub method: String,
    pub code: i64,
    pub message: String,
    pub errname: Option<String>,
    pub reason: Option<String>,
    /// Validation details for an `EINVAL`, as the server sent them.
    pub extra: Option<Value>,
}

impl Error {
    /// Whether the same call may be sent again without risk of running twice: the server
    /// refused it before running it, or it never reached the server.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::TooManyCalls { .. }
                | Self::Disconnected { .. }
                | Self::NotConnected { .. }
                | Self::Timeout { .. }
        )
    }

    /// The error for a JSON-RPC error frame answering `method`.
    pub(crate) fn from_frame(method: &str, frame: ErrorFrame) -> Self {
        let data = frame.data.unwrap_or_default();
        if frame.code == CODE_TOO_MANY_CALLS {
            return Self::TooManyCalls {
                method: method.to_string(),
            };
        }
        if matches!(data.errname.as_deref(), Some("EPERM" | "EACCES")) {
            return Self::RoleDenied {
                method: method.to_string(),
            };
        }
        Self::Api(Box::new(ApiError {
            method: method.to_string(),
            code: frame.code,
            message: frame.message,
            errname: data.errname,
            reason: data.reason,
            extra: data.extra,
        }))
    }

    pub(crate) fn transport(e: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Transport(Box::new(e))
    }

    pub(crate) fn tls(e: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Tls(Box::new(e))
    }
}

fn describe(message: &str, errname: Option<&str>, reason: Option<&str>) -> String {
    match (errname, reason) {
        (Some(n), Some(r)) => format!("{n}: {r}"),
        (None, Some(r)) => r.to_string(),
        (Some(n), None) => format!("{message} ({n})"),
        (None, None) => message.to_string(),
    }
}
