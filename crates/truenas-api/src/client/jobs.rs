//! Typed calls and long-running jobs.

use std::{marker::PhantomData, time::Duration};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use super::{Client, ClientState};
use crate::{
    error::{Error, Result},
    job::{Job, JobId, JobState},
    operation::{Operation, Positional},
    protocol::{CollectionUpdate, UpdateKind},
};

const GET_JOBS: &str = "core.get_jobs";
const JOB_ABORT: &str = "core.job_abort";
const JOBS_COLLECTION: &str = "core.get_jobs";
/// The `method` label for a job waited on by id alone, whose method the client never saw.
const RESUMED: &str = "resumed";

/// How far a job has got, from its `progress` field.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobProgress {
    pub percent: f64,
    pub description: String,
}

/// A submitted job: its id, its progress while waited on, and its result.
pub struct JobHandle<T> {
    client: Client,
    id: JobId,
    method: &'static str,
    progress: watch::Sender<Option<JobProgress>>,
    _result: PhantomData<fn() -> T>,
}

impl<T> std::fmt::Debug for JobHandle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl<T: DeserializeOwned> JobHandle<T> {
    /// The job's id, for a later [`Client::wait_job`] (the operator records it in an annotation).
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Progress updates; they arrive while [`JobHandle::wait`] runs.
    pub fn progress(&self) -> watch::Receiver<Option<JobProgress>> {
        self.progress.subscribe()
    }

    /// Wait for the job to finish and decode its result.
    ///
    /// # Errors
    /// `Job` when it ends failed or aborted, `JobGone` when the box no longer lists it,
    /// `JobTimeout` after `timeout`, `Decode` when the result is not a `T`.
    pub async fn wait(self, timeout: Option<Duration>) -> Result<T> {
        self.client
            .wait_job_reporting(self.id, timeout, Some(&self.progress), self.method)
            .await
    }
}

impl Client {
    /// Call a method that returns its result directly.
    ///
    /// # Errors
    /// `JobMethod` for a job method (use [`Client::submit`] or [`Client::call_job`]); otherwise
    /// as [`Client::call_raw`], plus `Decode` when the reply is not the documented result type.
    pub async fn call<O: Operation>(&self, params: O::Params) -> Result<O::Result> {
        if O::JOB {
            return Err(Error::JobMethod {
                method: O::METHOD.to_string(),
            });
        }
        self.call_decoded(O::METHOD, positional::<O>(&params)?, |v| {
            decode::<O::Result>(O::METHOD, v)
        })
        .await
    }

    /// Submit a job method and get a handle to wait on.
    ///
    /// # Errors
    /// `Config` for a method that is not a job; otherwise as [`Client::call_raw`].
    pub async fn submit<O: Operation>(&self, params: O::Params) -> Result<JobHandle<O::Result>> {
        if !O::JOB {
            return Err(Error::Config(format!(
                "{} is not a job; use call",
                O::METHOD
            )));
        }
        let id: JobId = self
            .call_decoded(O::METHOD, positional::<O>(&params)?, |v| {
                decode(O::METHOD, v)
            })
            .await?;
        Ok(JobHandle {
            client: self.clone(),
            id,
            method: O::METHOD,
            progress: watch::channel(None).0,
            _result: PhantomData,
        })
    }

    /// Submit a job and wait for its result.
    ///
    /// # Errors
    /// As [`Client::submit`] and [`JobHandle::wait`].
    pub async fn call_job<O: Operation>(
        &self,
        params: O::Params,
        timeout: Option<Duration>,
    ) -> Result<O::Result> {
        self.submit::<O>(params).await?.wait(timeout).await
    }

    /// One job by id.
    ///
    /// # Errors
    /// `JobGone` when the box does not list it.
    pub async fn job(&self, id: JobId) -> Result<Job> {
        self.jobs(vec![json!(["id", "=", id.0])])
            .await?
            .into_iter()
            .next()
            .ok_or(Error::JobGone(id))
    }

    /// The jobs matching `filters` (`[["state", "=", "RUNNING"]]`; empty for all).
    pub async fn jobs(&self, filters: Vec<Value>) -> Result<Vec<Job>> {
        self.call_decoded(GET_JOBS, vec![Value::Array(filters)], |v| {
            decode(GET_JOBS, v)
        })
        .await
    }

    /// Abort a running job.
    pub async fn abort_job(&self, id: JobId) -> Result<()> {
        self.call_raw(JOB_ABORT, vec![json!(id.0)]).await?;
        Ok(())
    }

    /// Wait for a job submitted earlier (its id came from [`JobHandle::id`]) and decode its result.
    ///
    /// # Errors
    /// As [`JobHandle::wait`].
    pub async fn wait_job<T: DeserializeOwned>(
        &self,
        id: JobId,
        timeout: Option<Duration>,
    ) -> Result<T> {
        self.wait_job_reporting(id, timeout, None, RESUMED).await
    }

    async fn wait_job_reporting<T: DeserializeOwned>(
        &self,
        id: JobId,
        timeout: Option<Duration>,
        progress: Option<&watch::Sender<Option<JobProgress>>>,
        method: &str,
    ) -> Result<T> {
        let settled = self.wait_job_inner(id, timeout, progress).await;
        if let (Some(m), Some(state)) = (self.metrics(), settled_state(&settled)) {
            m.job_settled(method, state);
        }
        settled
    }

    async fn wait_job_inner<T: DeserializeOwned>(
        &self,
        id: JobId,
        timeout: Option<Duration>,
        progress: Option<&watch::Sender<Option<JobProgress>>>,
    ) -> Result<T> {
        let deadline = timeout.map(|t| tokio::time::Instant::now() + t);
        // Subscribe before the snapshot so a terminal event between the two is not missed.
        let mut events = self.events_when_connected(id, deadline).await?;
        if let Some(done) = self.snapshot::<T>(id, progress).await? {
            return done;
        }
        loop {
            let next = match deadline {
                Some(d) => match tokio::time::timeout_at(d, events.recv()).await {
                    Ok(next) => next,
                    Err(_) => return Err(Error::JobTimeout(id)),
                },
                None => events.recv().await,
            };
            match next {
                Ok(update) => match about(&update, id) {
                    About::Fields(fields) => {
                        report(progress, &fields);
                        if let Some(done) = settle::<T>(&fields, id)? {
                            return done;
                        }
                    }
                    // The box pruned the job (or finished and dropped it): the snapshot says
                    // which, `JobGone` when it is simply not there any more.
                    About::Removed => {
                        if let Some(done) = self.snapshot::<T>(id, progress).await? {
                            return done;
                        }
                    }
                    About::Other => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Events were dropped; the snapshot is the truth again.
                    if let Some(done) = self.snapshot::<T>(id, progress).await? {
                        return done;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    // The connection went; the job did not. Subscribe on the next one and
                    // re-read the job, which may have finished (or vanished) meanwhile.
                    events = self.events_when_connected(id, deadline).await?;
                    if let Some(done) = self.snapshot::<T>(id, progress).await? {
                        return done;
                    }
                }
            }
        }
    }

    /// Re-read the job: its outcome if it is terminal, else its progress.
    async fn snapshot<T: DeserializeOwned>(
        &self,
        id: JobId,
        progress: Option<&watch::Sender<Option<JobProgress>>>,
    ) -> Result<Option<Result<T>>> {
        let job = job_value(&self.job(id).await?)?;
        if let Some(done) = settle::<T>(&job, id)? {
            return Ok(Some(done));
        }
        report(progress, &job);
        Ok(None)
    }

    /// An event receiver on the current connection, waiting through a reconnect.
    ///
    /// # Errors
    /// `Closed` once the client is closed; `JobTimeout` when `deadline` passes first.
    async fn events_when_connected(
        &self,
        id: JobId,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<broadcast::Receiver<CollectionUpdate>> {
        let mut state = self.state();
        loop {
            // Copied out: a `watch::Ref` held across the await would make the future `!Send`.
            let current = *state.borrow_and_update();
            match current {
                ClientState::Connected => match self.events().await {
                    Ok(events) => return Ok(events),
                    // Lost again between the state read and the subscribe.
                    Err(Error::NotConnected { .. }) => {}
                    Err(e) => return Err(e),
                },
                ClientState::Connecting => {}
                ClientState::Closed => return Err(self.inner.closed_error("wait for job")),
            }
            let changed = match deadline {
                Some(d) => tokio::time::timeout_at(d, state.changed())
                    .await
                    .map_err(|_| Error::JobTimeout(id))?,
                None => state.changed().await,
            };
            if changed.is_err() {
                return Err(self.inner.closed_error("wait for job"));
            }
        }
    }
}

/// What an event says about job `id`.
enum About {
    Fields(Value),
    Removed,
    Other,
}

fn about(update: &CollectionUpdate, id: JobId) -> About {
    if update.collection != JOBS_COLLECTION {
        return About::Other;
    }
    match update.msg {
        UpdateKind::Removed => {
            if update.id.as_ref().and_then(Value::as_i64) == Some(id.0) {
                About::Removed
            } else {
                About::Other
            }
        }
        UpdateKind::Added | UpdateKind::Changed => match &update.fields {
            Some(fields) if fields["id"].as_i64() == Some(id.0) => About::Fields(fields.clone()),
            _ => About::Other,
        },
    }
}

/// The terminal state a wait ended in, for the jobs metric; `None` when it did not end.
fn settled_state<T>(outcome: &Result<T>) -> Option<JobState> {
    match outcome {
        Ok(_) => Some(JobState::Success),
        Err(Error::Job { state, .. }) => Some(*state),
        Err(_) => None,
    }
}

fn positional<O: Operation>(params: &O::Params) -> Result<Vec<Value>> {
    params.positional().map_err(|source| Error::Encode {
        method: O::METHOD.to_string(),
        source,
    })
}

fn decode<T: DeserializeOwned>(method: &str, value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|source| Error::Decode {
        method: method.to_string(),
        source,
    })
}

/// The job as JSON, the shape both `core.get_jobs` and its events use.
fn job_value(job: &Job) -> Result<Value> {
    serde_json::to_value(job).map_err(|source| Error::Encode {
        method: GET_JOBS.to_string(),
        source,
    })
}

fn report(progress: Option<&watch::Sender<Option<JobProgress>>>, fields: &Value) {
    let Some(progress) = progress else { return };
    let p = &fields["progress"];
    let percent = p["percent"].as_f64().unwrap_or_default();
    let description = p["description"].as_str().unwrap_or_default().to_string();
    // No receiver left is fine: nobody is watching.
    let _ = progress.send(Some(JobProgress {
        percent,
        description,
    }));
}

/// `Some(outcome)` once the job is terminal: the decoded result, or the job's failure.
fn settle<T: DeserializeOwned>(fields: &Value, id: JobId) -> Result<Option<Result<T>>> {
    let state_text = fields["state"].as_str().unwrap_or_default();
    let Ok(state) = state_text.parse::<JobState>() else {
        tracing::debug!(job = %id, state = state_text, "unknown job state; waiting on");
        return Ok(None);
    };
    if !state.is_terminal() {
        return Ok(None);
    }
    Ok(Some(match state {
        JobState::Success | JobState::Finished => {
            decode::<T>(&format!("job {id} result"), fields["result"].clone())
        }
        _ => Err(Error::Job {
            id,
            state,
            error: fields["error"].as_str().map(String::from),
        }),
    }))
}
