//! Long-running jobs: their id, state, and the `core.get_jobs` item the API describes them with.

use serde::{Deserialize, Serialize};

/// A job's id as `core.get_jobs` and job-returning methods report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub i64);

impl std::fmt::Display for JobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// The states the middleware's job queue reports; the dump types the field as free text.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum JobState {
    Pending,
    Running,
    Hold,
    Error,
    Failed,
    Aborted,
    Success,
    Finished,
    Locked,
    Waiting,
}

impl JobState {
    /// Whether the job will not change state again.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Success | Self::Failed | Self::Aborted | Self::Error | Self::Finished
        )
    }
}

/// A `state` string the middleware sent that this crate does not know.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown job state {0:?}")]
pub struct UnknownJobState(pub String);

/// What `core.get_jobs` returns per job.
#[cfg(not(truenas_api_fixture))]
pub type Job = crate::types::CoreGetJobsItem;

#[cfg(not(truenas_api_fixture))]
impl Job {
    /// The job's id.
    pub fn job_id(&self) -> JobId {
        JobId(self.id)
    }

    /// The typed state.
    ///
    /// # Errors
    /// When the middleware reports a state this crate does not know.
    pub fn job_state(&self) -> Result<JobState, UnknownJobState> {
        self.state
            .parse()
            .map_err(|_| UnknownJobState(self.state.clone()))
    }
}

#[cfg(all(test, not(truenas_api_fixture)))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_job_decodes_the_middleware_date_encoding() {
        // The middleware's JSON encoder writes every datetime as `{"$date": <ms since epoch>}`,
        // not the RFC 3339 string the dump's `format: date-time` suggests.
        let mut item = truenas_mock::job_item(7, "SUCCESS", json!(true), None);
        item["time_started"] = json!({ "$date": 1_733_700_000_000_i64 });
        let job: Job = serde_json::from_value(item).expect("decodes");
        let started = job.time_started.expect("started is set");
        assert_eq!(started.0.timestamp_millis(), 1_733_700_000_000);
        assert!(job.time_finished.is_none());
        let back = serde_json::to_value(&job).unwrap();
        assert_eq!(
            back["time_started"],
            json!({ "$date": 1_733_700_000_000_i64 })
        );
    }
}
