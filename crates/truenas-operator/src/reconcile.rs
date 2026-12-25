//! The generic reconciler: one implementation of the Crossplane managed-resource lifecycle,
//! parameterised by [`External`] for the per-kind box calls.
//!
//! Each reconcile: resolve the provider, build the desired object from `spec.forProvider`
//! (references and Secrets resolved), find the box object by external name, then create,
//! update, or only report, as `spec.managementPolicies` allows. The outcome lands in `status`.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fmt::Debug,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use chrono::{DateTime, SecondsFormat, Utc};
use futures::StreamExt;
use kube::{
    Api, Resource, ResourceExt,
    api::{Patch, PatchParams},
    core::DynamicObject,
    runtime::{
        Controller, controller,
        controller::Action,
        finalizer::{self, Event, finalizer},
        reflector::{ObjectRef, Store},
        watcher,
    },
};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use truenas_api::job::JobId;

use crate::{
    Error, FINALIZER, MANAGER, annotations,
    compare::update_body,
    crd::{
        AppliedSecret, Condition, ConditionType, DeletionPolicy, Managed, ManagementPolicies,
        ManagementPolicy, ProviderConfig, Reason, merge_conditions,
    },
    external::{Deletion, External, ExternalContext, JobBracket},
    hooks,
    kind::{Identity, Kind},
    kinds::RefKind,
    metrics::{ExternalAction, Metrics, ReconcileOutcome},
    provider::Providers,
    refs::{KubeResolver, Referrer, holding_references, references, resolve_refs},
    secrets::{KubeSecretResolver, Sensitive, redact, resolve_secret_refs, secrets_changed},
};

/// What every controller shares: the cluster client, the box clients, the metrics.
pub struct Context {
    pub kube: kube::Client,
    pub providers: Providers,
    pub metrics: Arc<Metrics>,
    /// How often an in-sync resource is re-checked, unless its annotation says otherwise.
    pub default_poll: Duration,
    /// Consecutive failures per object, for the backoff.
    failures: Mutex<HashMap<String, u32>>,
}

impl Context {
    pub fn new(kube: kube::Client, default_poll: Duration) -> Self {
        let metrics = Metrics::new();
        Self {
            kube,
            providers: Providers::new(metrics.clone()),
            metrics,
            default_poll,
            failures: Mutex::new(HashMap::new()),
        }
    }
}

/// One kind's controller context: the shared [`Context`] and the kind's reflector store,
/// which singleton kinds read to find a sibling managing the same box.
pub struct Controlled<K: Managed> {
    pub ctx: Arc<Context>,
    pub store: Store<K>,
}

impl<K: Managed> Controlled<K> {
    /// Without a controller feeding the store (tests, one-off reconciles): the store stays empty.
    pub fn detached(ctx: Arc<Context>) -> Arc<Self> {
        let (store, _writer) = kube::runtime::reflector::store();
        Arc::new(Self { ctx, store })
    }
}

/// Entry point for every managed kind's controller.
#[tracing::instrument(skip_all, fields(
    kind = %K::kind(&()),
    resource = %obj.name_any(),
    namespace = %obj.namespace().unwrap_or_default(),
))]
pub async fn reconcile<K: External>(obj: Arc<K>, cc: Arc<Controlled<K>>) -> Result<Action, Error> {
    let started = Instant::now();
    let result = reconcile_inner::<K>(obj.clone(), cc.clone()).await;
    let kind = K::kind(&());
    let namespace = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    let metrics = &cc.ctx.metrics;
    let outcome = match &result {
        Ok(Reconciled::Paused(_)) => ReconcileOutcome::Paused,
        // Nothing was applied and nothing left: neither series moves.
        Ok(Reconciled::Held(_)) => ReconcileOutcome::Ok,
        Ok(Reconciled::Done(_)) => {
            metrics.resource_reconciled(kind.clone(), &namespace, &name, SystemTime::now());
            ReconcileOutcome::Ok
        }
        Ok(Reconciled::Gone(_)) => {
            metrics.resource_gone(kind.clone(), &namespace, &name);
            ReconcileOutcome::Ok
        }
        Err(_) => ReconcileOutcome::Error,
    };
    metrics.reconciled(kind, outcome, started.elapsed());
    result.map(Reconciled::into_action)
}

/// How a reconcile ended, for the metrics the wrapper records.
#[derive(Debug)]
enum Reconciled {
    /// The resource is paused; nothing was checked.
    Paused(Action),
    /// Applied: the resource exists and was brought in line (or found in line).
    Done(Action),
    /// The resource is leaving the cluster: cleanup ran, or it vanished under the finalizer.
    Gone(Action),
    /// The resource is Terminating and waits for the resources that reference it.
    Held(Action),
}

impl Reconciled {
    fn into_action(self) -> Action {
        match self {
            Self::Paused(a) | Self::Done(a) | Self::Gone(a) | Self::Held(a) => a,
        }
    }
}

async fn reconcile_inner<K: External>(
    obj: Arc<K>,
    cc: Arc<Controlled<K>>,
) -> Result<Reconciled, Error> {
    let namespace = obj.namespace().unwrap_or_default();
    let api: Api<K> = Api::namespaced(cc.ctx.kube.clone(), &namespace);
    let paused = obj
        .annotations()
        .get(annotations::PAUSED)
        .is_some_and(|v| v == "true")
        || obj.management_policies().is_paused();
    if paused {
        let conditions = vec![Condition::new(
            ConditionType::Synced,
            false,
            Reason::ReconcilePaused,
            "reconciliation paused",
        )];
        write_managed_status(&api, &obj, None, obj.external_name(), conditions, None).await?;
        return Ok(Reconciled::Paused(Action::await_change()));
    }

    let deleting = obj.meta().deletion_timestamp.is_some();
    // Decided before the finalizer helper runs: it removes the finalizer after any cleanup that
    // returns `Ok`, and a wait is not a failure.
    if deleting && obj.finalizers().iter().any(|f| f == FINALIZER) {
        match held_by::<K>(&obj, &cc.ctx).await {
            Ok(referrers) if referrers.is_empty() => {}
            Ok(referrers) => {
                let message = dependents_message(&referrers);
                info!(dependents = %summarize_referrers(&referrers), "waiting for dependents");
                let held = Condition::new(
                    ConditionType::Ready,
                    false,
                    Reason::DependentsExist,
                    message,
                );
                // Only `Ready` changes: what the last reconcile said about the box still holds.
                let mut conditions =
                    merge_conditions(obj.conditions(), vec![held], obj.meta().generation);
                conditions.extend(
                    obj.conditions()
                        .iter()
                        .filter(|c| c.type_ != ConditionType::Ready)
                        .cloned(),
                );
                conditions.sort_by_key(|c| c.type_);
                write_status(&api, &obj.name_any(), json!({ "conditions": conditions })).await?;
                return Ok(Reconciled::Held(Action::requeue(WAIT_FOR_REFERENCE)));
            }
            Err(e) => {
                record_error(&api, &obj, &e).await;
                return Err(e);
            }
        }
    }
    let result = finalizer(&api, FINALIZER, obj.clone(), |event| {
        let cc = cc.clone();
        let api = api.clone();
        async move {
            let (obj, outcome) = match event {
                Event::Apply(obj) => {
                    let outcome = apply::<K>(&api, &obj, &cc).await;
                    (obj, outcome)
                }
                Event::Cleanup(obj) => {
                    let outcome = cleanup::<K>(&obj, &cc).await;
                    (obj, outcome)
                }
            };
            if let Err(e) = &outcome {
                record_error(&api, &obj, e).await;
            }
            outcome
        }
    })
    .await;

    let key = format!("{}/{namespace}/{}", K::kind(&()), obj.name_any());
    let outcome = finalizer_outcome(result, deleting);
    if outcome.is_ok() {
        cc.ctx.failures.lock().remove(&key);
    }
    outcome
}

/// Report a failed reconcile on the resource; a failure to do so is logged, the reconcile's
/// own error is what the caller returns.
async fn record_error<K: Managed>(api: &Api<K>, obj: &K, err: &Error) {
    let conditions = vec![Condition::new(
        ConditionType::Synced,
        false,
        reason_for(err),
        err.to_string(),
    )];
    if let Err(w) =
        write_managed_status(api, obj, None, obj.external_name(), conditions, None).await
    {
        warn!(error = %w, "could not record reconcile error");
    }
}

/// The condition reason a failed reconcile reports: the specific ones users act on by name,
/// everything else `ReconcileError` with the message.
fn reason_for(err: &Error) -> Reason {
    match err {
        Error::Conflict { .. } => Reason::Conflict,
        Error::DeleteOptionsRequired => Reason::DeleteOptionsRequired,
        Error::JobPending(_) => Reason::JobPending,
        Error::ObserveOnly => Reason::ObserveOnly,
        Error::Hook { .. } => Reason::HookFailed,
        Error::Api(truenas_api::Error::ApiVersionUnsupported { .. }) => {
            Reason::ApiVersionUnsupported
        }
        Error::Kube(_)
        | Error::Api(_)
        | Error::Role { .. }
        | Error::Provider(_)
        | Error::Invalid(_)
        | Error::UnresolvedRef { .. }
        | Error::UnresolvedSecret { .. }
        | Error::Serde(_)
        | Error::Finalizer(_) => Reason::ReconcileError,
    }
}

/// The finalizer wrapper's result as ours. A 404 while adding or removing the finalizer means
/// the object was deleted under us (two reconciles race on a delete, and a rename is a delete
/// plus a create); its deletion was the point, so that is not a failure, and the object is
/// gone either way.
fn finalizer_outcome(
    result: Result<Action, finalizer::Error<Error>>,
    deleting: bool,
) -> Result<Reconciled, Error> {
    match result {
        Ok(action) if deleting => Ok(Reconciled::Gone(action)),
        Ok(action) => Ok(Reconciled::Done(action)),
        Err(finalizer::Error::ApplyFailed(e) | finalizer::Error::CleanupFailed(e)) => Err(e),
        Err(
            finalizer::Error::AddFinalizer(kube::Error::Api(r))
            | finalizer::Error::RemoveFinalizer(kube::Error::Api(r)),
        ) if r.is_not_found() => {
            debug!("object gone before its finalizer was updated");
            Ok(Reconciled::Gone(Action::await_change()))
        }
        Err(other) => Err(Error::Finalizer(other.to_string())),
    }
}

/// The external name of a singleton kind: there is one object, named after its service.
pub fn singleton_name<K: Kind>() -> Option<String> {
    matches!(K::IDENTITY, Identity::Singleton).then(|| K::SERVICE.to_string())
}

/// Another resource of a singleton kind in the same namespace managing the same box: the
/// lowest-named one, or `None`. Both resources see each other, so both report the conflict.
pub fn conflict<K: Kind>(siblings: impl IntoIterator<Item = Arc<K>>, obj: &K) -> Option<String> {
    let name = obj.name_any();
    siblings
        .into_iter()
        .filter(|s| s.namespace() == obj.namespace() && s.name_any() != name)
        .filter(|s| s.meta().deletion_timestamp.is_none())
        .filter(|s| s.provider_config_ref().name == obj.provider_config_ref().name)
        .map(|s| s.name_any())
        .min()
}

/// Records the job id of a create on the resource the moment the box hands it out.
struct AnnotationBracket<'a, K: Managed> {
    api: &'a Api<K>,
    name: &'a str,
}

impl<K: Managed> JobBracket for AnnotationBracket<'_, K> {
    async fn record(&mut self, id: JobId) -> Result<(), Error> {
        annotate(
            self.api,
            self.name,
            [(annotations::EXTERNAL_CREATE_JOB, Some(id.0.to_string()))],
        )
        .await
    }
}

/// The create job a previous reconcile submitted and did not see finish.
pub fn pending_job(annotations: &BTreeMap<String, String>) -> Option<JobId> {
    annotations
        .get(annotations::EXTERNAL_CREATE_JOB)
        .and_then(|v| v.parse::<i64>().ok())
        .map(JobId)
}

/// The desired fields the box does not match: the kind's comparison, plus every secret field
/// when a Secret behind `applied` changed since `previous` was sent (secret values are never
/// compared, so a rotation shows up only this way).
pub fn drift_with_secrets<K: External>(
    desired: &Value,
    observed: &Value,
    previous: &[AppliedSecret],
    applied: &[AppliedSecret],
) -> Vec<String> {
    let mut drift = K::drift(desired, observed);
    if secrets_changed(previous, applied) {
        for pointer in K::SECRET_BODY {
            if desired.pointer(pointer).is_some_and(|v| !v.is_null())
                && !create_only::<K>(pointer)
                && !drift.iter().any(|d| d == pointer)
            {
                drift.push((*pointer).to_string());
            }
        }
    }
    drift
}

/// The secret fields a changed Secret would set but the update method cannot take (a
/// dataset's encryption is fixed at create): reported in a condition, never sent.
pub fn unsendable_secrets<K: External>(
    desired: &Value,
    previous: &[AppliedSecret],
    applied: &[AppliedSecret],
) -> Vec<String> {
    if !secrets_changed(previous, applied) {
        return Vec::new();
    }
    K::SECRET_BODY
        .iter()
        .filter(|p| desired.pointer(p).is_some_and(|v| !v.is_null()) && create_only::<K>(p))
        .map(|p| (*p).to_string())
        .collect()
}

fn create_only<K: Kind>(pointer: &str) -> bool {
    K::CREATE_ONLY
        .iter()
        .any(|c| pointer == *c || pointer.starts_with(&format!("{c}/")))
}

/// The update body: the drifted top-level fields, or all of `forProvider` for a kind whose update
/// method validates the whole body.
pub fn body_for_update<K: Kind>(desired: &Value, drift: &[String]) -> Value {
    if K::UPDATE_FULL {
        desired.clone()
    } else {
        update_body(desired, drift)
    }
}

/// An observed box object as `status.atProvider` may show it: secret fields redacted.
pub fn at_provider<K: External>(observed: Value) -> Value {
    let mut observed = K::at_provider(observed);
    redact(&mut observed, K::SECRET_ENTRY);
    redact(&mut observed, K::SECRET_BODY);
    observed
}

/// An observe-only kind with a policy that allows a write: refused before anything is read, so
/// a CRD edited past the schema's `enum` still cannot make the operator write.
pub fn observe_only_check<K: Kind>(policies: &ManagementPolicies) -> Result<(), Error> {
    if K::OBSERVE_ONLY
        && (policies.allows(ManagementPolicy::Create)
            || policies.allows(ManagementPolicy::Update)
            || policies.allows(ManagementPolicy::Delete))
    {
        return Err(Error::ObserveOnly);
    }
    Ok(())
}

/// The update, then every `after_update` hook in order. A failed update runs no hook; a failed
/// hook is [`Error::Hook`], the update already applied.
pub async fn update_with_hooks<K: External>(
    cx: &ExternalContext,
    external: &str,
    body: Value,
) -> Result<Value, Error> {
    let updated = K::update(cx, external, body).await?;
    for hook in K::AFTER_UPDATE {
        info!(hook = %hook, "running hook after update");
        hooks::run(cx, *hook).await?;
    }
    Ok(updated)
}

async fn apply<K: External>(api: &Api<K>, obj: &K, cc: &Controlled<K>) -> Result<Action, Error> {
    let ctx = &cc.ctx;
    let namespace = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    let policies = obj.management_policies();
    let supports_create = K::METHODS.create.is_some();
    observe_only_check::<K>(policies)?;

    if matches!(K::IDENTITY, Identity::Singleton)
        && let Some(other) = conflict(cc.store.state(), obj)
    {
        return Err(Error::Conflict { other });
    }

    let cx = ctx
        .providers
        .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
        .await?;

    let mut annotations = obj.annotations().clone();
    // A create job a previous reconcile submitted: wait for it rather than creating again.
    if let Some(job) = pending_job(&annotations) {
        match cx.client.wait_job::<Value>(job, Some(cx.job_timeout)).await {
            Ok(result) => {
                let mut patch = vec![(annotations::EXTERNAL_CREATE_JOB, None)];
                match K::external_name_of(&result) {
                    Some(id) => {
                        info!(external = %id, job = job.0, "create job finished");
                        patch.push((annotations::EXTERNAL_NAME, Some(id.clone())));
                        patch.push((annotations::EXTERNAL_CREATE_SUCCEEDED, Some(now())));
                        annotations.insert(annotations::EXTERNAL_NAME.into(), id);
                        annotations.insert(annotations::EXTERNAL_CREATE_SUCCEEDED.into(), now());
                    }
                    // Pending stays newest, so the next check reports the create incomplete.
                    None => warn!(job = job.0, "create job finished without an id"),
                }
                annotations.remove(annotations::EXTERNAL_CREATE_JOB);
                annotate(api, &name, patch).await?;
            }
            Err(truenas_api::Error::JobTimeout(_)) => return Err(Error::JobPending(job)),
            Err(e @ truenas_api::Error::JobGone(_)) => {
                warn!(job = job.0, error = %e, "create job vanished");
                annotate(api, &name, [(annotations::EXTERNAL_CREATE_JOB, None)]).await?;
                annotations.remove(annotations::EXTERNAL_CREATE_JOB);
            }
            Err(e) => {
                annotate(
                    api,
                    &name,
                    [
                        (annotations::EXTERNAL_CREATE_JOB, None),
                        (annotations::EXTERNAL_CREATE_FAILED, Some(now())),
                    ],
                )
                .await?;
                return Err(Error::Api(e));
            }
        }
    }

    // A create whose result was never recorded: the box may hold the object under an id this
    // resource does not know. Creating again would duplicate it and adopting by name could
    // pick the wrong one, so nothing happens until a human resolves it. An external name set
    // by hand is that resolution.
    if !annotations.contains_key(annotations::EXTERNAL_NAME)
        && let Some(since) = create_incomplete(&annotations)
    {
        let message = format!(
            "a create started at {} never recorded its result; set the {} annotation to the id \
             of the box object (look it up by name), or delete and recreate this resource",
            since.to_rfc3339_opts(SecondsFormat::Secs, true),
            annotations::EXTERNAL_NAME,
        );
        warn!("create incomplete");
        let incomplete = Condition::new(
            ConditionType::Ready,
            false,
            Reason::CreateIncomplete,
            message,
        );
        write_managed_status(api, obj, None, obj.external_name(), vec![incomplete], None).await?;
        return Ok(Action::requeue(poll_interval(obj, ctx)));
    }

    // Desired state: forProvider with references and Secrets resolved. Guarded from the
    // moment it holds secret values.
    let mut raw = serde_json::to_value(obj.for_provider())?;
    let resolved = async {
        resolve_refs::<K>(&mut raw, &KubeResolver::new(ctx.kube.clone(), &namespace)).await?;
        resolve_secret_refs(
            &mut raw,
            &KubeSecretResolver::new(ctx.kube.clone(), &namespace),
        )
        .await
    }
    .await;
    let applied = match resolved {
        Ok(applied) => applied,
        Err(e) => {
            let Some(waiting) = waiting_on(&e) else {
                return Err(e);
            };
            info!(on = %e, "waiting");
            write_managed_status(api, obj, None, obj.external_name(), vec![waiting], None).await?;
            return Ok(Action::requeue(WAIT_FOR_REFERENCE));
        }
    };
    let desired = Sensitive::with_secrets(raw, K::SECRET_BODY);

    let mut external = annotations
        .get(annotations::EXTERNAL_NAME)
        .cloned()
        .or_else(|| obj.status_external_name().map(str::to_owned))
        .or_else(singleton_name::<K>);
    let mut observed = match &external {
        Some(id) => K::observe(&cx, id).await?,
        None => None,
    };
    if observed.is_none()
        && external.is_none()
        && let Some(found) = K::find(&cx, &desired).await?
    {
        external = K::external_name_of(&found);
        if let Some(id) = &external {
            info!(external = %id, "adopted by name");
            // Recorded where a user looks for it, and where status loss cannot undo it.
            annotate(api, &name, [(annotations::EXTERNAL_NAME, Some(id.clone()))]).await?;
            observed = Some(found);
        }
    }

    let drift = observed
        .as_ref()
        .map(|current| drift_with_secrets::<K>(&desired, current, obj.applied_secrets(), &applied))
        .unwrap_or_default();
    let mut conditions = Vec::new();
    let mut applied_now = None;
    match plan(
        observed.as_ref(),
        &desired,
        external.as_deref(),
        policies,
        supports_create,
        drift,
    )? {
        Step::Create => {
            // Bracketed by timestamps so a create whose outcome is lost (the process dies
            // between the call and recording the id) is detected on the next reconcile
            // instead of being repeated.
            annotate(
                api,
                &name,
                [(annotations::EXTERNAL_CREATE_PENDING, Some(now()))],
            )
            .await?;
            let mut bracket = AnnotationBracket { api, name: &name };
            let created = match K::create(&cx, desired.to_value(), &mut bracket).await {
                Ok(created) => created,
                Err(Error::Api(truenas_api::Error::JobTimeout(job))) => {
                    return Err(Error::JobPending(job));
                }
                Err(e) => {
                    if let Err(record) = annotate(
                        api,
                        &name,
                        [
                            (annotations::EXTERNAL_CREATE_FAILED, Some(now())),
                            (annotations::EXTERNAL_CREATE_JOB, None),
                        ],
                    )
                    .await
                    {
                        warn!(error = %record, "failed create not recorded");
                    }
                    return Err(e);
                }
            };
            // No id in the response leaves `pending` newest, which is the honest state.
            let id = K::external_name_of(&created)
                .or_else(singleton_name::<K>)
                .ok_or_else(|| {
                    Error::Invalid("the box returned a created object without an id".into())
                })?;
            info!(external = %id, "created");
            ctx.metrics
                .external_action(K::kind(&()), ExternalAction::Create);
            annotate(
                api,
                &name,
                [
                    (annotations::EXTERNAL_NAME, Some(id.clone())),
                    (annotations::EXTERNAL_CREATE_SUCCEEDED, Some(now())),
                    (annotations::EXTERNAL_CREATE_JOB, None),
                ],
            )
            .await?;
            external = Some(id);
            conditions.push(ready());
            conditions.push(in_sync());
            observed = Some(created);
            applied_now = Some(applied);
        }
        Step::Missing { why } => {
            conditions.push(Condition::new(
                ConditionType::Ready,
                false,
                Reason::Unavailable,
                why,
            ));
        }
        Step::InSync => {
            conditions.push(ready());
            let unsendable = unsendable_secrets::<K>(&desired, obj.applied_secrets(), &applied);
            conditions.push(if unsendable.is_empty() {
                in_sync()
            } else {
                Condition::new(
                    ConditionType::UpToDate,
                    true,
                    Reason::InSync,
                    format!(
                        "a referenced Secret changed but {} is set at create only; the box keeps its value",
                        summarize(&unsendable)
                    ),
                )
            });
        }
        Step::Update { id, drift } => {
            let updated =
                update_with_hooks::<K>(&cx, &id, body_for_update::<K>(&desired, &drift)).await?;
            info!(external = %id, fields = ?drift, "updated");
            ctx.metrics
                .external_action(K::kind(&()), ExternalAction::Update);
            let remaining = K::drift(&desired, &updated);
            conditions.push(ready());
            conditions.push(if remaining.is_empty() {
                in_sync()
            } else {
                Condition::new(
                    ConditionType::UpToDate,
                    false,
                    Reason::Drift,
                    format!("differs after update at {}", summarize(&remaining)),
                )
            });
            observed = Some(updated);
            applied_now = Some(applied);
        }
        Step::Drift { drift } => {
            conditions.push(ready());
            conditions.push(Condition::new(
                ConditionType::UpToDate,
                false,
                Reason::UpdateNotAllowed,
                format!("the box differs at {}", summarize(&drift)),
            ));
        }
    }
    conditions.push(Condition::new(
        ConditionType::Synced,
        true,
        Reason::ReconcileSuccess,
        "",
    ));

    let at = observed.map(at_provider::<K>);
    write_managed_status(api, obj, at, external, conditions, applied_now).await?;
    Ok(Action::requeue(poll_interval(obj, ctx)))
}

/// What cleanup does with the box object.
#[derive(Debug, PartialEq, Eq)]
pub enum Cleanup {
    /// Delete it, with these options as the delete method's second parameter.
    Delete(Option<Value>),
    /// Leave it on the box.
    Orphan,
    /// Refuse: a data-bearing kind with `deletionPolicy: Delete` and no `deleteOptions`.
    Refuse,
}

/// The delete gate. Orphan unless the policy and the management policies both allow deleting;
/// a data-bearing kind (datasets, their snapshots) then also needs `spec.deleteOptions`, so
/// what the delete destroys was spelled out rather than defaulted.
pub fn cleanup_decision(
    policy: DeletionPolicy,
    policies: &ManagementPolicies,
    data_bearing: bool,
    delete_options: Option<&Value>,
    observe_only: bool,
) -> Cleanup {
    match policy {
        // An observe-only kind never writes, a delete included, whatever a CRD edited past its
        // schema let through; orphaning (rather than an error) lets the resource go.
        _ if observe_only => Cleanup::Orphan,
        DeletionPolicy::Orphan => Cleanup::Orphan,
        DeletionPolicy::Delete if !policies.allows(ManagementPolicy::Delete) => Cleanup::Orphan,
        DeletionPolicy::Delete if data_bearing && delete_options.is_none() => Cleanup::Refuse,
        DeletionPolicy::Delete => Cleanup::Delete(delete_options.cloned()),
    }
}

/// Whether a cleanup with this decision would call the box: a delete of an object the
/// resource knows by external name. Only such a cleanup waits for dependents; an orphaned or
/// refused one touches nothing a dependent relies on.
pub fn reaches_the_box(decision: &Cleanup, external: Option<&str>) -> bool {
    match decision {
        Cleanup::Delete(_) => external.is_some(),
        Cleanup::Orphan | Cleanup::Refuse => false,
    }
}

/// The resources that keep a Terminating `obj` from being deleted on the box: every resource
/// in its namespace with a holding reference to it, when its cleanup would call the box;
/// nobody otherwise.
async fn held_by<K: External>(obj: &K, ctx: &Context) -> Result<Vec<Referrer>, Error> {
    // A kind nothing refers to has no `RefKind`.
    let Ok(kind) = K::kind(&()).parse::<RefKind>() else {
        return Ok(Vec::new());
    };
    if K::METHODS.delete.is_none() {
        return Ok(Vec::new());
    }
    let options = obj.delete_options().map(serde_json::to_value).transpose()?;
    let decision = cleanup_decision(
        obj.deletion_policy(),
        obj.management_policies(),
        K::DATA_BEARING,
        options.as_ref(),
        K::OBSERVE_ONLY,
    );
    if !reaches_the_box(&decision, obj.external_name().as_deref()) {
        return Ok(Vec::new());
    }
    let namespace = obj.namespace().unwrap_or_default();
    Ok(kind
        .referrers(&ctx.kube, &namespace, &obj.name_any())
        .await?)
}

/// How many dependents a condition names before it counts the rest.
const MAX_DEPENDENTS_NAMED: usize = 10;

/// `SmbShare media, SmbShare films and 3 more`.
fn summarize_referrers(referrers: &[Referrer]) -> String {
    let named: Vec<String> = referrers
        .iter()
        .take(MAX_DEPENDENTS_NAMED)
        .map(Referrer::to_string)
        .collect();
    match referrers.len().saturating_sub(MAX_DEPENDENTS_NAMED) {
        0 => named.join(", "),
        more => format!("{} and {more} more", named.join(", ")),
    }
}

/// The `DependentsExist` message: who holds the resource, and the two ways out.
pub fn dependents_message(referrers: &[Referrer]) -> String {
    let (verb, them) = match referrers {
        [_] => ("references", "it"),
        _ => ("reference", "them"),
    };
    format!(
        "{} still {verb} this resource; delete {them} first or switch this resource to \
         deletionPolicy: Orphan",
        summarize_referrers(referrers)
    )
}

async fn cleanup<K: External>(obj: &K, cc: &Controlled<K>) -> Result<Action, Error> {
    if K::METHODS.delete.is_none() {
        debug!("kind has no delete; leaving the box object");
        return Ok(Action::await_change());
    }
    let options = obj.delete_options().map(serde_json::to_value).transpose()?;
    match cleanup_decision(
        obj.deletion_policy(),
        obj.management_policies(),
        K::DATA_BEARING,
        options.as_ref(),
        K::OBSERVE_ONLY,
    ) {
        Cleanup::Orphan => debug!("orphaning box object"),
        Cleanup::Refuse => return Err(Error::DeleteOptionsRequired),
        Cleanup::Delete(options) => {
            let Some(id) = obj.external_name() else {
                debug!("no external name; nothing to delete");
                return Ok(Action::await_change());
            };
            let ctx = &cc.ctx;
            let namespace = obj.namespace().unwrap_or_default();
            let cx = ctx
                .providers
                .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
                .await?;
            match K::delete(&cx, &id, options).await? {
                Deletion::Deleted => {
                    info!(external = %id, "deleted from the box");
                    ctx.metrics
                        .external_action(K::kind(&()), ExternalAction::Delete);
                }
                Deletion::AlreadyGone => debug!(external = %id, "already gone from the box"),
            }
        }
    }
    Ok(Action::await_change())
}

/// How soon a resource waiting on a reference is checked again. Short, because the watches on
/// referenced kinds usually wake it earlier; this is the fallback.
const WAIT_FOR_REFERENCE: Duration = Duration::from_secs(30);

/// The condition to report when `err` means "not yet" rather than "failed": a referenced
/// resource has no external name, or a referenced Secret does not exist.
fn waiting_on(err: &Error) -> Option<Condition> {
    match err {
        Error::UnresolvedRef { .. } | Error::UnresolvedSecret { .. } => Some(Condition::new(
            ConditionType::Ready,
            false,
            Reason::ReferenceNotReady,
            err.to_string(),
        )),
        Error::Kube(_)
        | Error::Api(_)
        | Error::Role { .. }
        | Error::Provider(_)
        | Error::Invalid(_)
        | Error::Serde(_)
        | Error::Finalizer(_)
        | Error::DeleteOptionsRequired
        | Error::Conflict { .. }
        | Error::JobPending(_)
        | Error::ObserveOnly
        | Error::Hook { .. } => None,
    }
}

fn ready() -> Condition {
    Condition::new(ConditionType::Ready, true, Reason::Available, "")
}

fn in_sync() -> Condition {
    Condition::new(ConditionType::UpToDate, true, Reason::InSync, "")
}

/// What to do about the box object, from what was observed and what the management policies
/// allow. Pure, so the lifecycle rules are testable without a cluster.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// No box object, and the operator may create one.
    Create,
    /// No box object, and the operator may not create one.
    Missing { why: String },
    /// The box object matches `forProvider`.
    InSync,
    /// The box object differs, and the operator may update it.
    Update { id: String, drift: Vec<String> },
    /// The box object differs, and the operator may only report it.
    Drift { drift: Vec<String> },
}

pub fn plan(
    observed: Option<&Value>,
    _desired: &Value,
    external: Option<&str>,
    policies: &ManagementPolicies,
    supports_create: bool,
    drift: Vec<String>,
) -> Result<Step, Error> {
    if observed.is_none() {
        if supports_create && policies.allows(ManagementPolicy::Create) {
            return Ok(Step::Create);
        }
        let why = match external {
            Some(id) => format!("the box has no object {id}"),
            None => {
                "no matching box object; set the external-name annotation or allow Create".into()
            }
        };
        return Ok(Step::Missing { why });
    }
    if drift.is_empty() {
        Ok(Step::InSync)
    } else if policies.allows(ManagementPolicy::Update) {
        let id = external.ok_or_else(|| Error::Invalid("update without external name".into()))?;
        Ok(Step::Update {
            id: id.to_string(),
            drift,
        })
    } else {
        Ok(Step::Drift { drift })
    }
}

/// Exponential backoff per object: 5 s, 10 s, 20 s, … capped at 10 min.
pub fn error_policy<K: External>(obj: Arc<K>, err: &Error, cc: Arc<Controlled<K>>) -> Action {
    let key = format!(
        "{}/{}/{}",
        K::kind(&()),
        obj.namespace().unwrap_or_default(),
        obj.name_any()
    );
    let attempts = {
        let mut failures = cc.ctx.failures.lock();
        let n = failures.entry(key).or_insert(0);
        *n = n.saturating_add(1);
        *n
    };
    let delay = retry_delay(err, attempts);
    cc.ctx.metrics.reconcile_error(K::kind(&()), err);
    warn!(kind = K::kind(&()).as_ref(), name = obj.name_any(), attempts, error = %err, retry_in_s = delay.as_secs(), "reconcile failed");
    Action::requeue(delay)
}

/// Longest wait between attempts.
const MAX_RETRY: Duration = Duration::from_secs(600);
/// How often a resource whose create job is still running checks on it.
const JOB_POLL: Duration = Duration::from_secs(30);

/// Delay before the next attempt: a running job is polled, everything else backs off.
fn retry_delay(err: &Error, attempts: u32) -> Duration {
    match err {
        Error::JobPending(_) => JOB_POLL,
        _ => backoff(attempts),
    }
}

/// Delay before retry number `attempt` (counted from 1).
fn backoff(attempt: u32) -> Duration {
    let doublings = attempt.saturating_sub(1).min(7);
    Duration::from_secs(5u64.saturating_mul(1u64 << doublings)).min(MAX_RETRY)
}

/// The `poll-interval` annotation when it parses, otherwise the operator's default.
fn poll_interval<K: Managed>(obj: &K, ctx: &Context) -> Duration {
    obj.annotations()
        .get(annotations::POLL_INTERVAL)
        .and_then(|s| humantime::parse_duration(s).ok())
        .unwrap_or(ctx.default_poll)
}

pub fn summarize(paths: &[String]) -> String {
    const MAX: usize = 8;
    let shown: Vec<&str> = paths.iter().take(MAX).map(String::as_str).collect();
    if paths.len() > MAX {
        format!("{} (+{} more)", shown.join(", "), paths.len() - MAX)
    } else {
        shown.join(", ")
    }
}

/// When a create started and neither succeeded nor failed was recorded afterwards.
pub(crate) fn create_incomplete(annotations: &BTreeMap<String, String>) -> Option<DateTime<Utc>> {
    let at = |key: &str| {
        annotations
            .get(key)
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let pending = at(annotations::EXTERNAL_CREATE_PENDING)?;
    let settled = [
        at(annotations::EXTERNAL_CREATE_SUCCEEDED),
        at(annotations::EXTERNAL_CREATE_FAILED),
    ]
    .into_iter()
    .flatten()
    .max();
    settled.is_none_or(|t| pending > t).then_some(pending)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

/// Merge-patch annotations; `None` removes one.
async fn annotate<K: Managed>(
    api: &Api<K>,
    name: &str,
    annotations: impl IntoIterator<Item = (&'static str, Option<String>)>,
) -> Result<(), Error> {
    let annotations: BTreeMap<&str, Option<String>> = annotations.into_iter().collect();
    api.patch(
        name,
        &PatchParams::default(),
        &Patch::Merge(json!({ "metadata": { "annotations": annotations } })),
    )
    .await?;
    Ok(())
}

/// `at_provider` comes through [`at_provider`], so it is already redacted; `applied` is
/// written only when given, so a reconcile that sent no secrets keeps the last record.
async fn write_managed_status<K: Managed>(
    api: &Api<K>,
    obj: &K,
    at_provider: Option<Value>,
    external_name: Option<String>,
    conditions: Vec<Condition>,
    applied: Option<Vec<AppliedSecret>>,
) -> Result<(), Error> {
    let conditions = merge_conditions(obj.conditions(), conditions, obj.meta().generation);
    let mut status = json!({
        "atProvider": at_provider,
        "externalName": external_name,
        "observedGeneration": obj.meta().generation,
        "conditions": conditions,
    });
    if let Some(applied) = applied {
        status["appliedSecrets"] = serde_json::to_value(applied)?;
    }
    write_status(api, &obj.name_any(), status).await
}

/// Merge-patch the status subresource.
pub async fn write_status<K>(api: &Api<K>, name: &str, status: Value) -> Result<(), Error>
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug,
{
    api.patch_status(
        name,
        &PatchParams::apply(MANAGER),
        &Patch::Merge(json!({ "status": status })),
    )
    .await?;
    Ok(())
}

/// Kinds `K`'s `forProvider` can reference, from its overlay.
pub fn referenced_kinds<K: Kind>() -> Vec<RefKind> {
    let mut out: Vec<RefKind> = Vec::new();
    for kind in K::REFS.iter().map(|r| r.kind).chain(K::PARENT) {
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    out
}

/// Log one item of a controller's output stream and record what the metrics need from it.
///
/// `ObjectNotFound` is a requeue that outlived its object (a resource deleted inside its poll
/// interval, or whose finalizer was removed by hand): not an error, but the last chance to drop
/// the object's series, which `gone` does. Anything else that is not a reconcile failure is a
/// stream error.
pub(crate) fn observe_stream_item<K, E>(
    metrics: &Metrics,
    kind: impl Into<Cow<'static, str>>,
    item: &Result<(ObjectRef<K>, Action), controller::Error<Error, E>>,
    gone: impl FnOnce(&ObjectRef<DynamicObject>),
) where
    K: Resource,
    K::DynamicType: Debug,
    E: std::error::Error,
{
    match item {
        Ok((obj, action)) => debug!(object = %obj, ?action, "reconciled"),
        // Already logged by the error policy with the retry delay.
        Err(e @ controller::Error::ReconcilerFailed(..)) => debug!(error = %e, "reconcile failed"),
        Err(controller::Error::ObjectNotFound(obj)) => {
            debug!(object = %obj, "object gone before its requeue");
            gone(obj);
        }
        Err(e) => {
            metrics.stream_error(kind);
            warn!(error = %e, "controller error")
        }
    }
}

/// Resources in `store` that reference `(kind, name)` in `namespace`.
fn dependents<K: Kind>(
    store: &Store<K>,
    kind: RefKind,
    namespace: Option<&str>,
    name: &str,
) -> Vec<ObjectRef<K>> {
    store
        .state()
        .into_iter()
        .filter(|obj| obj.namespace().as_deref() == namespace)
        .filter(|obj| {
            serde_json::to_value(obj.for_provider()).is_ok_and(|params| {
                references::<K>(&params)
                    .iter()
                    .any(|(k, n)| *k == kind && n == name)
            })
        })
        .map(|obj| ObjectRef::from_obj(&*obj))
        .collect()
}

/// Re-reconcile the `K`s that reference an `R` whenever that `R` changes (it may just have
/// gained its external name).
pub(crate) fn watch_referenced<K: External, R: Managed>(
    controller: Controller<K>,
    kube: &kube::Client,
    kind: RefKind,
) -> Controller<K> {
    let store = controller.store();
    controller.watches(
        Api::<R>::all(kube.clone()),
        watcher::Config::default(),
        move |referenced: R| {
            dependents(
                &store,
                kind,
                referenced.namespace().as_deref(),
                &referenced.name_any(),
            )
        },
    )
}

/// Re-reconcile a Terminating `T` whenever an `R` holding a reference to it changes or is
/// deleted (the delete event carries the last known `R`), so a `T` waiting for its dependents
/// goes when the last one does rather than at the next requeue. `kind` is `T`'s.
pub(crate) fn watch_referrer<T: External, R: Kind>(
    controller: Controller<T>,
    kube: &kube::Client,
    kind: RefKind,
) -> Controller<T> {
    let store = controller.store();
    controller.watches(
        Api::<R>::all(kube.clone()),
        watcher::Config::default(),
        move |referrer: R| {
            let Some(namespace) = referrer.namespace() else {
                return Vec::new();
            };
            let params = serde_json::to_value(referrer.for_provider()).unwrap_or_default();
            holding_references::<R>(&params)
                .into_iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, name)| ObjectRef::<T>::new(&name).within(&namespace))
                // Only a Terminating target is waiting for anything. One the store has not
                // seen Terminating yet is reconciled by its own event.
                .filter(|target| {
                    store
                        .get(target)
                        .is_some_and(|t| t.meta().deletion_timestamp.is_some())
                })
                .collect()
        },
    )
}

/// Run the controller for one kind until `shutdown` is cancelled (in-flight reconciles finish
/// first) or its watch stream ends.
pub async fn run_controller<K: External>(ctx: Arc<Context>, shutdown: CancellationToken) {
    let api: Api<K> = Api::all(ctx.kube.clone());
    let referenced = referenced_kinds::<K>();
    info!(kind = K::kind(&()).as_ref(), ?referenced, "watching");
    let mut controller = Controller::new(api, watcher::Config::default());
    let store = controller.store();
    ctx.metrics.register_store(store.clone());
    let cc = Arc::new(Controlled {
        ctx: ctx.clone(),
        store,
    });
    for kind in referenced {
        controller = kind.watch(controller, &ctx.kube);
    }
    if let Ok(own) = K::kind(&()).parse::<RefKind>() {
        controller = own.watch_referrers(controller, &ctx.kube);
    }
    // A changed ProviderConfig (new box, rotated key) re-reconciles what uses it.
    let store = controller.store();
    controller = controller.watches(
        Api::<ProviderConfig>::all(ctx.kube.clone()),
        watcher::Config::default(),
        move |config: ProviderConfig| {
            let name = config.name_any();
            store
                .state()
                .into_iter()
                .filter(|obj| obj.namespace() == config.namespace())
                .filter(|obj| obj.provider_config_ref().name == name)
                .map(|obj| ObjectRef::from_obj(&*obj))
                .collect::<Vec<_>>()
        },
    );
    let metrics = ctx.metrics.clone();
    controller
        .graceful_shutdown_on(shutdown.cancelled_owned())
        .run(reconcile::<K>, error_policy::<K>, cc)
        .for_each(|outcome| {
            let metrics = metrics.clone();
            async move {
                observe_stream_item(&metrics, K::kind(&()), &outcome, |gone| {
                    metrics.resource_gone(
                        K::kind(&()),
                        gone.namespace.as_deref().unwrap_or_default(),
                        &gone.name,
                    )
                });
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use serde_json::json;
    use truenas_api::job::JobId;

    use super::*;
    use crate::{
        crd::{AppliedSecret, DeletionPolicy, ManagementPolicies, ManagementPolicy},
        kinds::{Dataset, SshSettings, StaticRoute, User},
    };

    fn all() -> ManagementPolicies {
        ManagementPolicies::default()
    }

    #[test]
    fn only_a_delete_of_a_known_object_waits_for_dependents() {
        assert!(reaches_the_box(&Cleanup::Delete(None), Some("tank/media")));
        assert!(reaches_the_box(
            &Cleanup::Delete(Some(json!({"recursive": true}))),
            Some("tank/media")
        ));
        // Never created or adopted: there is nothing to delete, so nothing to protect.
        assert!(!reaches_the_box(&Cleanup::Delete(None), None));
        assert!(!reaches_the_box(&Cleanup::Orphan, Some("tank/media")));
        assert!(!reaches_the_box(&Cleanup::Refuse, Some("tank/media")));
    }

    fn referrer(kind: &'static str, name: &str) -> Referrer {
        Referrer {
            kind: kind.into(),
            name: name.into(),
        }
    }

    #[test]
    fn the_dependents_message_names_them_and_caps_the_list() {
        assert_eq!(
            dependents_message(&[referrer("SmbShare", "media")]),
            "SmbShare media still references this resource; delete it first or switch this \
             resource to deletionPolicy: Orphan"
        );
        assert_eq!(
            dependents_message(&[referrer("SmbShare", "media"), referrer("Dataset", "films")]),
            "SmbShare media, Dataset films still reference this resource; delete them first or \
             switch this resource to deletionPolicy: Orphan"
        );
        let many: Vec<Referrer> = (0..13)
            .map(|i| referrer("Snapshot", &format!("s{i}")))
            .collect();
        let message = dependents_message(&many);
        assert!(
            message.starts_with("Snapshot s0, Snapshot s1, "),
            "{message}"
        );
        assert!(
            message.contains("Snapshot s9 and 3 more still reference"),
            "{message}"
        );
        assert!(!message.contains("s10"), "{message}");
    }

    #[test]
    fn data_bearing_delete_without_options_is_refused() {
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &all(), true, None, false),
            Cleanup::Refuse
        );
    }

    #[test]
    fn data_bearing_delete_with_options_passes_them_verbatim() {
        assert_eq!(
            cleanup_decision(
                DeletionPolicy::Delete,
                &all(),
                true,
                Some(&json!({"recursive": false})),
                false
            ),
            Cleanup::Delete(Some(json!({"recursive": false})))
        );
    }

    #[test]
    fn orphan_never_deletes_and_non_data_bearing_needs_no_options() {
        assert_eq!(
            cleanup_decision(
                DeletionPolicy::Orphan,
                &all(),
                true,
                Some(&json!({})),
                false
            ),
            Cleanup::Orphan
        );
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &all(), false, None, false),
            Cleanup::Delete(None)
        );
        let observe = ManagementPolicies(vec![ManagementPolicy::Observe]);
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &observe, false, None, false),
            Cleanup::Orphan,
            "Delete not in the policies orphans"
        );
    }

    #[test]
    fn a_rotated_secret_is_sent_once() {
        let desired = json!({"username": "bob", "full_name": "Bob", "password": "pw2"});
        let observed = json!({"id": 3, "username": "bob", "full_name": "Bob"});
        let v1 = vec![AppliedSecret {
            name: "bob-password".into(),
            resource_version: "1".into(),
        }];
        let v2 = vec![AppliedSecret {
            name: "bob-password".into(),
            resource_version: "2".into(),
        }];
        assert_eq!(
            drift_with_secrets::<User>(&desired, &observed, &v1, &v2),
            vec!["/password".to_string()]
        );
        assert!(drift_with_secrets::<User>(&desired, &observed, &v2, &v2).is_empty());
        assert_eq!(
            drift_with_secrets::<User>(&desired, &observed, &[], &v2),
            vec!["/password".to_string()],
            "a Secret never sent is sent"
        );
    }

    #[test]
    fn a_create_only_secret_is_never_resent() {
        // A Dataset's passphrase cannot go through `pool.dataset.update`: a rotated Secret
        // behind it is reported, not sent as an update the box would refuse forever.
        let desired = json!({"name": "tank/vault", "encryption_options": {"passphrase": "pw2"}});
        let observed = json!({"id": "tank/vault", "name": "tank/vault"});
        let v2 = vec![AppliedSecret {
            name: "vault-passphrase".into(),
            resource_version: "2".into(),
        }];
        assert!(drift_with_secrets::<Dataset>(&desired, &observed, &[], &v2).is_empty());
        assert_eq!(
            unsendable_secrets::<Dataset>(&desired, &[], &v2),
            vec!["/encryption_options/passphrase".to_string()]
        );
        assert!(unsendable_secrets::<Dataset>(&desired, &v2, &v2).is_empty());
    }

    #[test]
    fn a_full_update_kind_sends_the_whole_desired_body() {
        use crate::kinds::MailSettings;
        let desired = json!({"fromemail": "nas@example.test", "fromname": "nas", "smtp": false});
        let drift = vec!["/fromname".to_string()];
        assert_eq!(
            body_for_update::<SshSettings>(
                &json!({"tcpport": 22, "passwordauth": false}),
                &["/tcpport".to_string()]
            ),
            json!({"tcpport": 22})
        );
        assert_eq!(body_for_update::<MailSettings>(&desired, &drift), desired);
    }

    #[test]
    fn boolean_delete_options_pass_verbatim() {
        // `iscsi.extent.delete [id, remove]`: the option is one boolean, present is the gate.
        let policies = all();
        assert_eq!(
            cleanup_decision(
                DeletionPolicy::Delete,
                &policies,
                true,
                Some(&json!(false)),
                false
            ),
            Cleanup::Delete(Some(json!(false)))
        );
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &policies, true, None, false),
            Cleanup::Refuse
        );
    }

    #[test]
    fn observe_only_kind_is_never_deleted_from_the_box() {
        // Even with Delete allowed and asked for: the finalizer path writes nothing either.
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &all(), false, None, true),
            Cleanup::Orphan
        );
        assert_eq!(
            cleanup_decision(DeletionPolicy::Delete, &all(), true, Some(&json!({})), true),
            Cleanup::Orphan
        );
    }

    #[test]
    fn observe_only_kind_refuses_writes() {
        assert!(matches!(
            observe_only_check::<StaticRoute>(&all()),
            Err(Error::ObserveOnly)
        ));
        assert!(
            observe_only_check::<StaticRoute>(&ManagementPolicies(vec![ManagementPolicy::Update]))
                .is_err()
        );
        assert!(
            observe_only_check::<StaticRoute>(&ManagementPolicies(vec![ManagementPolicy::Observe]))
                .is_ok()
        );
        assert!(observe_only_check::<StaticRoute>(&ManagementPolicies(vec![])).is_ok());
        assert!(observe_only_check::<User>(&all()).is_ok());
    }

    #[test]
    fn secret_values_never_reach_status() {
        let observed = json!({
            "id": 1, "bindiface": [], "tcpport": 22,
            "privatekey": "-----BEGIN OPENSSH PRIVATE KEY-----", "host_rsa_key": "k", "host_key": null
        });
        let at = at_provider::<SshSettings>(observed);
        assert_eq!(at["privatekey"], "<redacted>");
        assert_eq!(at["host_rsa_key"], "<redacted>");
        assert!(at["host_key"].is_null(), "absent keys stay null");
        assert_eq!(at["tcpport"], 22);
        let applied = serde_json::to_value(AppliedSecret {
            name: "s".into(),
            resource_version: "7".into(),
        })
        .unwrap();
        assert_eq!(applied, json!({"name": "s", "resourceVersion": "7"}));
    }

    fn ssh(name: &str, provider: &str) -> Arc<SshSettings> {
        Arc::new(
            serde_json::from_value(json!({
                "apiVersion": "system.truenas.vcc.sh/v1alpha1", "kind": "SshSettings",
                "metadata": {"name": name, "namespace": "truenas", "uid": name},
                "spec": {"forProvider": {}, "providerConfigRef": {"name": provider}}
            }))
            .expect("valid SshSettings"),
        )
    }

    #[test]
    fn two_singletons_for_one_provider_conflict() {
        let a = ssh("a", "default");
        let b = ssh("b", "default");
        let c = ssh("c", "other-box");
        let store = vec![a.clone(), b.clone(), c.clone()];
        assert_eq!(conflict(store.clone(), &a), Some("b".to_string()));
        assert_eq!(conflict(store.clone(), &b), Some("a".to_string()));
        assert_eq!(conflict(store, &c), None, "a different box is no conflict");
    }

    #[test]
    fn a_pending_job_is_resumed_not_resubmitted() {
        let mut annotations = BTreeMap::new();
        assert_eq!(pending_job(&annotations), None);
        annotations.insert(
            annotations::EXTERNAL_CREATE_JOB.to_string(),
            "99".to_string(),
        );
        assert_eq!(pending_job(&annotations), Some(JobId(99)));
        annotations.insert(
            annotations::EXTERNAL_CREATE_JOB.to_string(),
            "x".to_string(),
        );
        assert_eq!(pending_job(&annotations), None, "garbage is not a job");
    }

    fn policies(list: &[ManagementPolicy]) -> ManagementPolicies {
        ManagementPolicies(list.to_vec())
    }

    #[test]
    fn missing_object_is_created_only_when_allowed() {
        let desired = json!({"name": "ops"});
        assert_eq!(
            plan(None, &desired, None, &all(), true, vec![]).unwrap(),
            Step::Create
        );
        assert!(matches!(
            plan(None, &desired, None, &all(), false, vec![]).unwrap(),
            Step::Missing { .. }
        ));
        assert_eq!(
            plan(
                None,
                &desired,
                Some("7"),
                &policies(&[ManagementPolicy::Observe]),
                true,
                vec![]
            )
            .unwrap(),
            Step::Missing {
                why: "the box has no object 7".into()
            }
        );
        let drift = vec!["/gid".to_string()];
        assert_eq!(
            plan(
                Some(&desired),
                &desired,
                Some("7"),
                &all(),
                true,
                drift.clone()
            )
            .unwrap(),
            Step::Update {
                id: "7".into(),
                drift: drift.clone()
            }
        );
        assert_eq!(
            plan(
                Some(&desired),
                &desired,
                Some("7"),
                &policies(&[ManagementPolicy::Observe]),
                true,
                drift.clone()
            )
            .unwrap(),
            Step::Drift { drift }
        );
        assert_eq!(
            plan(Some(&desired), &desired, Some("7"), &all(), true, vec![]).unwrap(),
            Step::InSync
        );
    }

    #[test]
    fn retry_delays_back_off_except_a_pending_job() {
        assert_eq!(backoff(1), Duration::from_secs(5));
        assert_eq!(backoff(2), Duration::from_secs(10));
        assert_eq!(backoff(20), MAX_RETRY);
        assert_eq!(retry_delay(&Error::JobPending(JobId(1)), 5), JOB_POLL);
        assert_eq!(retry_delay(&Error::Provider("down".into()), 3), backoff(3));
    }
}
