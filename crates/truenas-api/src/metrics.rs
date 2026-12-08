//! Prometheus metrics for the client, registered under the `truenas_client` prefix.

use std::time::Duration;

use prometheus_client::{
    encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder},
    metrics::{counter::Counter, family::Family, gauge::Gauge, histogram::Histogram},
    registry::Registry,
};

use crate::{error::Error, job::JobState};

/// Seconds; API calls are quick, jobs are waited on separately.
const DURATION_BUCKETS: [f64; 11] = [0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];

/// How a call ended, as the `outcome` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::AsRefStr)]
#[strum(serialize_all = "snake_case")]
pub enum Outcome {
    Ok,
    /// The box refused or failed the call.
    ApiError,
    RoleDenied,
    Timeout,
    /// Lost in flight, never sent during an outage, or the client is closed.
    Disconnected,
    TooManyCalls,
    /// The reply does not match the API document.
    Decode,
    /// The call could not be made at all: parameters not JSON, a refused login, TLS, a
    /// transport failure, a job method called as a plain one.
    ClientError,
}

impl EncodeLabelValue for Outcome {
    fn encode(&self, encoder: &mut LabelValueEncoder<'_>) -> std::fmt::Result {
        use std::fmt::Write;
        encoder.write_str(self.as_ref())
    }
}

impl Outcome {
    /// The outcome for a call that failed with `error`.
    pub fn of(error: &Error) -> Self {
        match error {
            Error::Api(_) => Self::ApiError,
            Error::RoleDenied { .. } => Self::RoleDenied,
            Error::Timeout { .. } => Self::Timeout,
            Error::Disconnected { .. } | Error::NotConnected { .. } | Error::Closed { .. } => {
                Self::Disconnected
            }
            Error::TooManyCalls { .. } => Self::TooManyCalls,
            Error::Decode { .. } => Self::Decode,
            Error::AuthFailed
            | Error::ApiVersionUnsupported { .. }
            | Error::Encode { .. }
            | Error::Transport(_)
            | Error::Tls(_)
            | Error::Config(_)
            | Error::JobMethod { .. }
            | Error::Job { .. }
            | Error::JobGone(_)
            | Error::JobTimeout(_) => Self::ClientError,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct CallLabels {
    method: String,
    outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct MethodLabel {
    method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct JobLabels {
    method: String,
    state: String,
}

/// The client's metrics. Cheap to clone; every clone records into the same series.
#[derive(Debug, Clone)]
pub struct Metrics {
    calls: Family<CallLabels, Counter>,
    duration: Family<MethodLabel, Histogram>,
    inflight: Gauge,
    reconnects: Counter,
    connected: Gauge,
    jobs: Family<JobLabels, Counter>,
    role_rejections: Family<MethodLabel, Counter>,
}

impl Metrics {
    /// Create and register every series under `truenas_client_`.
    pub fn new(registry: &mut Registry) -> Self {
        let r = registry.sub_registry_with_prefix("truenas_client");
        let calls = Family::<CallLabels, Counter>::default();
        r.register("calls", "API calls by method and outcome", calls.clone());
        let duration = Family::<MethodLabel, Histogram>::new_with_constructor(|| {
            Histogram::new(DURATION_BUCKETS)
        });
        r.register(
            "call_duration_seconds",
            "Time from sending a call to its reply",
            duration.clone(),
        );
        let inflight = Gauge::default();
        r.register("inflight", "Calls waiting for a reply", inflight.clone());
        let reconnects = Counter::default();
        r.register(
            "reconnects",
            "Connections re-established after a loss",
            reconnects.clone(),
        );
        let connected = Gauge::default();
        r.register(
            "connected",
            "1 while logged in to the box, else 0",
            connected.clone(),
        );
        let jobs = Family::<JobLabels, Counter>::default();
        r.register(
            "jobs",
            "Jobs waited on, by method and final state",
            jobs.clone(),
        );
        let role_rejections = Family::<MethodLabel, Counter>::default();
        r.register(
            "role_rejections",
            "Calls the box refused for missing roles",
            role_rejections.clone(),
        );
        Self {
            calls,
            duration,
            inflight,
            reconnects,
            connected,
            jobs,
            role_rejections,
        }
    }

    pub(crate) fn call_started(&self) {
        self.inflight.inc();
    }

    /// The frame never left: not a call, so nothing but the in-flight gauge changes.
    pub(crate) fn call_abandoned(&self) {
        self.inflight.dec();
    }

    pub(crate) fn call_finished(&self, method: &str, outcome: Outcome, elapsed: Duration) {
        self.inflight.dec();
        self.calls
            .get_or_create(&CallLabels {
                method: method.to_string(),
                outcome,
            })
            .inc();
        self.duration
            .get_or_create(&MethodLabel {
                method: method.to_string(),
            })
            .observe(elapsed.as_secs_f64());
        if outcome == Outcome::RoleDenied {
            self.role_rejections
                .get_or_create(&MethodLabel {
                    method: method.to_string(),
                })
                .inc();
        }
    }

    pub(crate) fn job_settled(&self, method: &str, state: JobState) {
        self.jobs
            .get_or_create(&JobLabels {
                method: method.to_string(),
                state: state.to_string(),
            })
            .inc();
    }

    pub(crate) fn connected(&self, yes: bool) {
        self.connected.set(i64::from(yes));
    }

    pub(crate) fn reconnected(&self) {
        self.reconnects.inc();
    }
}
