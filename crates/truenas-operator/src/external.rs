//! Talking to the box: observe, find, create, update and delete one object of a kind. Every
//! generated kind ([`Overlay`]) gets the generic implementation from its `Kind` constants;
//! a hand-written kind implements [`External`] itself.

use std::{future::Future, time::Duration};

use serde_json::{Value, json};
use tracing::debug;
use truenas_api::{RetryPolicy, job::JobId};

use crate::{
    Error,
    compare::{self, Rules},
    kind::{Identity, Kind, Method, Overlay},
};

/// A connected client and how long a job may run before the reconcile gives up on it.
#[derive(Clone)]
pub struct ExternalContext {
    pub client: truenas_api::Client,
    pub job_timeout: Duration,
}

impl ExternalContext {
    pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_secs(10 * 60);

    pub fn new(client: truenas_api::Client) -> Self {
        Self {
            client,
            job_timeout: Self::DEFAULT_JOB_TIMEOUT,
        }
    }
}

/// What a delete found: an object to remove, or none (someone else removed it first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletion {
    Deleted,
    AlreadyGone,
}

/// Where a job id goes the moment the box hands it out, before the result is awaited: the
/// reconciler writes it to the resource so a crash mid-job resumes it instead of resubmitting.
pub trait JobBracket: Send {
    fn record(&mut self, id: JobId) -> impl Future<Output = Result<(), Error>> + Send;
}

/// For calls whose job id needs no record (none of the first kinds' methods are jobs).
pub struct NoBracket;

impl JobBracket for NoBracket {
    async fn record(&mut self, _: JobId) -> Result<(), Error> {
        Ok(())
    }
}

fn map_err(e: truenas_api::Error) -> Error {
    match e {
        truenas_api::Error::RoleDenied { method } => Error::Role { method },
        other => Error::Api(other),
    }
}

/// One call. A job method's id is recorded through `bracket`, then awaited for up to
/// `cx.job_timeout`. Reads are retried when they failed before running; writes are sent once.
pub async fn call(
    cx: &ExternalContext,
    method: &Method,
    params: Vec<Value>,
    bracket: &mut impl JobBracket,
) -> Result<Value, Error> {
    let result = cx
        .client
        .call_raw(method.name, params)
        .await
        .map_err(map_err)?;
    if !method.job {
        return Ok(result);
    }
    let id = result.as_i64().map(JobId).ok_or_else(|| {
        Error::Invalid(format!(
            "{}: a job method returned {result} instead of a job id",
            method.name
        ))
    })?;
    bracket.record(id).await?;
    cx.client
        .wait_job::<Value>(id, Some(cx.job_timeout))
        .await
        .map_err(map_err)
}

/// A read (`query`/`config`), retried when it failed before reaching the box.
pub async fn read(
    cx: &ExternalContext,
    method: &Method,
    params: Vec<Value>,
) -> Result<Value, Error> {
    cx.client
        .call_with_retry(method.name, params, RetryPolicy::default())
        .await
        .map_err(map_err)
}

/// The box-side operations of a kind.
pub trait External: Kind {
    /// The object with this external name, or `None` when the box has none.
    fn observe(
        cx: &ExternalContext,
        external: &str,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;
    /// An object matching the desired state's identifying fields ([`Kind::MATCH_BY`]), for
    /// adopting what already exists.
    fn find(
        cx: &ExternalContext,
        desired: &Value,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;
    /// Create and return the new object as the box reports it.
    fn create(
        cx: &ExternalContext,
        body: Value,
        bracket: &mut impl JobBracket,
    ) -> impl Future<Output = Result<Value, Error>> + Send;
    /// Send a partial update and return the object as the box reports it afterwards.
    fn update(
        cx: &ExternalContext,
        external: &str,
        body: Value,
    ) -> impl Future<Output = Result<Value, Error>> + Send;
    fn delete(
        cx: &ExternalContext,
        external: &str,
        options: Option<Value>,
    ) -> impl Future<Output = Result<Deletion, Error>> + Send;
    /// Every object of the kind the box has: the entries of a collection, the one object of a
    /// singleton.
    fn list(cx: &ExternalContext) -> impl Future<Output = Result<Vec<Value>, Error>> + Send;
    /// The external name of an observed object: its identity field, integers as decimal strings.
    fn external_name_of(observed: &Value) -> Option<String>;
    /// Pointers of the desired fields the observed object does not match.
    fn drift(desired: &Value, observed: &Value) -> Vec<String> {
        compare::diff(desired, observed, &Rules::for_kind::<Self>())
    }
    /// The observed object as `status.atProvider` shows it, before redaction: the whole entry
    /// unless the kind keeps less.
    fn at_provider(observed: Value) -> Value {
        observed
    }
    /// For a hand-written kind, the `forProvider` an exported entry becomes; `None` leaves it
    /// to the generic conversion (the entry reduced to the create body's fields). `Some(Err)`
    /// says why the entry cannot be imported, and the import skips it with that warning.
    fn import_body(entry: &Value) -> Option<Result<Value, String>> {
        let _ = entry;
        None
    }
}

/// The external name as the box's identity type.
fn id_value<K: Kind>(external: &str) -> Result<Value, Error> {
    match K::IDENTITY {
        Identity::Integer { .. } => external.parse::<i64>().map(Value::from).map_err(|_| {
            Error::Invalid(format!(
                "{} external name {external:?} is not an integer id",
                K::SERVICE
            ))
        }),
        Identity::Name { .. } | Identity::Singleton => Ok(Value::String(external.to_string())),
    }
}

fn identity_field<K: Kind>() -> Option<&'static str> {
    match K::IDENTITY {
        Identity::Name { field } | Identity::Integer { field } => Some(field),
        Identity::Singleton => None,
    }
}

fn first_item(result: Value) -> Result<Option<Value>, Error> {
    match result {
        Value::Array(mut items) => Ok(if items.is_empty() {
            None
        } else {
            Some(items.swap_remove(0))
        }),
        Value::Null => Ok(None),
        other => Err(Error::Invalid(format!(
            "a query returned {other} instead of a list"
        ))),
    }
}

/// What a failed delete means, decided by a query of the object and never by the error's
/// text: a dataset delete removes the dataset's shares first and fails with an `ENOENT` about a
/// share its own controller removed moments earlier, while the dataset is still there (#21).
/// Gone is `AlreadyGone`; still there, or unknowable, is the delete's error, so the finalizer
/// stays and the delete is tried again.
pub(crate) async fn deletion_after_error<K: External>(
    cx: &ExternalContext,
    external: &str,
    error: Error,
) -> Result<Deletion, Error> {
    match K::observe(cx, external).await {
        Ok(None) => Ok(Deletion::AlreadyGone),
        Ok(Some(_)) => Err(error),
        Err(observe) => {
            debug!(error = %observe, "could not check whether the object is gone");
            Err(error)
        }
    }
}

impl<K: Overlay> External for K {
    async fn observe(cx: &ExternalContext, external: &str) -> Result<Option<Value>, Error> {
        match identity_field::<K>() {
            None => Ok(Some(read(cx, &K::METHODS.read, vec![]).await?)),
            Some(field) => {
                let filters = json!([[field, "=", id_value::<K>(external)?]]);
                first_item(
                    read(
                        cx,
                        &K::METHODS.read,
                        K::query_params(filters, K::query_options()),
                    )
                    .await?,
                )
            }
        }
    }

    async fn find(cx: &ExternalContext, desired: &Value) -> Result<Option<Value>, Error> {
        if identity_field::<K>().is_none() {
            return Self::observe(cx, "").await;
        }
        if K::MATCH_BY.is_empty() {
            return Ok(None);
        }
        let mut filters = Vec::with_capacity(K::MATCH_BY.len());
        for field in K::MATCH_BY {
            let Some(v) = desired.get(*field).filter(|v| !v.is_null()) else {
                return Ok(None);
            };
            filters.push(json!([field, "=", v]));
        }
        first_item(
            read(
                cx,
                &K::METHODS.read,
                K::query_params(Value::Array(filters), K::query_options()),
            )
            .await?,
        )
    }

    async fn create(
        cx: &ExternalContext,
        body: Value,
        bracket: &mut impl JobBracket,
    ) -> Result<Value, Error> {
        let method = K::METHODS
            .create
            .as_ref()
            .ok_or_else(|| Error::Invalid(format!("{} objects cannot be created", K::SERVICE)))?;
        let result = call(cx, method, vec![body], bracket).await?;
        reobserve::<K>(cx, result, method.name).await
    }

    async fn update(cx: &ExternalContext, external: &str, body: Value) -> Result<Value, Error> {
        let method = K::METHODS
            .update
            .as_ref()
            .ok_or_else(|| Error::Invalid(format!("{} objects cannot be updated", K::SERVICE)))?;
        let params = match identity_field::<K>() {
            None => vec![body],
            Some(_) => vec![id_value::<K>(external)?, body],
        };
        let result = call(cx, method, params, &mut NoBracket).await?;
        match identity_field::<K>() {
            None => Ok(result),
            Some(_) => reobserve::<K>(cx, result, method.name).await,
        }
    }

    async fn delete(
        cx: &ExternalContext,
        external: &str,
        options: Option<Value>,
    ) -> Result<Deletion, Error> {
        let method = K::METHODS
            .delete
            .as_ref()
            .ok_or_else(|| Error::Invalid(format!("{} objects cannot be deleted", K::SERVICE)))?;
        let mut params = vec![id_value::<K>(external)?];
        params.extend(options);
        // Delete methods answer `true`, the id or `null`.
        match call(cx, method, params, &mut NoBracket).await {
            Ok(_) => Ok(Deletion::Deleted),
            Err(e) => deletion_after_error::<Self>(cx, external, e).await,
        }
    }

    async fn list(cx: &ExternalContext) -> Result<Vec<Value>, Error> {
        if identity_field::<K>().is_none() {
            return Ok(Self::observe(cx, "").await?.into_iter().collect());
        }
        match read(
            cx,
            &K::METHODS.read,
            K::query_params(json!([]), K::list_options()),
        )
        .await?
        {
            Value::Array(items) => Ok(items),
            other => Err(Error::Invalid(format!(
                "{} returned {other} instead of a list",
                K::METHODS.read.name
            ))),
        }
    }

    fn external_name_of(observed: &Value) -> Option<String> {
        let field = identity_field::<K>()?;
        match observed.get(field)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
}

/// A write's result when it is the entry itself, else the entry observed by the id it returned
/// (`group.create` answers with the new id alone).
async fn reobserve<K: Overlay>(
    cx: &ExternalContext,
    result: Value,
    method: &str,
) -> Result<Value, Error> {
    let Some(field) = identity_field::<K>() else {
        return Ok(result);
    };
    if result.is_object() && result.get(field).is_some() {
        return Ok(result);
    }
    let external = match &result {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Object(o) => match o.get("id") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => {
                return Err(Error::Invalid(format!(
                    "{method} returned an object without {field}"
                )));
            }
        },
        other => {
            return Err(Error::Invalid(format!(
                "{method} returned {other}, not an entry or an id"
            )));
        }
    };
    K::observe(cx, &external).await?.ok_or_else(|| {
        Error::Invalid(format!(
            "{method} returned id {external} but the box has no such object"
        ))
    })
}
