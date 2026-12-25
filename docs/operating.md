# Operating

What the operator tells you, what you can tell it, and what to do when something is off.

## Reading status

```sh
kubectl get truenas -n truenas-system        # every managed kind at once (API category `truenas`)
kubectl get tnds,tnsmb,tnuser -A             # short names: `kubectl api-resources --categories=truenas`
kubectl describe dataset media -n truenas-system
```

Every short name starts with `tn`: `tnpc` (`ProviderConfig`), `tnds` (`Dataset`), `tnsnap`,
`tnst` (`SnapshotTask`), `tnrepl`, `tnsmb`, `tnnfs`, `tnit` (`IscsiTarget`), `tnuser`,
`tngroup`, `tncron`, `tnssh`, `tnsvc` (`SystemService`), `tnvm`, `tnapp`, and so on for all 82.

Every managed resource carries three conditions, in the shape of `metav1.Condition` with
`observedGeneration`, so `kubectl wait --for=condition=Ready` works:

| Condition | True | False, with reason |
|---|---|---|
| `Synced` | The last reconcile completed. | `ReconcileError`: the message is the error (API error, a role the key lacks, invalid `forProvider`, ProviderConfig or Secret missing). `ReconcilePaused`: the resource is paused. `Conflict`: two singleton resources name the same box. `DeleteOptionsRequired`: a data-bearing delete without `deleteOptions`. `JobPending`: a create's job is still running. `ApiVersionUnsupported`: the box does not serve the pinned API. `ObserveOnly`: a write asked of an observe-only kind. `HookFailed`: the after-update call failed. |
| `Ready` | The object exists on the box and its external name is known. | `Unavailable`: no object and `Create` not allowed. `ReferenceNotReady`: a `…Ref` or `…SecretRef` cannot be resolved yet. `CreateIncomplete`: a create's outcome was lost (see below). `DependentsExist`: the resource is being deleted and other resources still reference it. |
| `UpToDate` | The box matches `forProvider`. | `UpdateNotAllowed`: it differs and `Update` is not allowed; the message lists the paths. `Drift`: it still differs after an update, usually because the box normalised a value. |

`status.externalName` is the box's id, `status.atProvider` the box's entry as last seen (secrets
redacted), `status.appliedSecrets` the `resourceVersion` of each Secret whose value was sent. A
`ProviderConfig` has `Ready` only, with the box's version and hostname in `status`.

## Annotations

| Annotation | Meaning |
|---|---|
| `truenas.vcc.sh/external-name` | The box's id of the object this resource manages. Set it to adopt an object the identifying fields cannot find, or to resolve an incomplete create. Written by the operator after a create or adoption; `truenasctl import` writes it for everything it imports. |
| `truenas.vcc.sh/paused: "true"` | Stop reconciling this resource until the annotation is removed. `Synced=False/ReconcilePaused` while paused. `managementPolicies: []` has the same effect. |
| `truenas.vcc.sh/poll-interval` | Per-resource drift check interval (`30s`, `15m`, `1h 30m`), overriding the operator's default. |
| `truenas.vcc.sh/external-create-pending`, `-succeeded`, `-failed` | RFC 3339 times bracketing a create. Written by the operator. |
| `truenas.vcc.sh/external-create-job` | The job id of a create still running on the box; the next reconcile waits for it instead of submitting again. Written by the operator. |

The names mirror Crossplane's (`crossplane.io/external-name` and friends) under this project's
own group.

## Policies in practice

| I want to… | `managementPolicies` | `deletionPolicy` |
|---|---|---|
| see whether git matches the box, change nothing | `["Observe"]` | any |
| keep the box in step with git, but never create or delete | `["Observe", "Update"]` | `Orphan` |
| fully manage the object, keep it on the box if the resource goes away | `["*"]` | `Orphan` (default) |
| fully manage it and remove it from the box when the resource is deleted | `["*"]` | `Delete` (plus `deleteOptions` for a data-bearing kind) |
| stop touching it for a while | `[]`, or the `paused` annotation | any |

Observe-only resources still adopt: with an `external-name` annotation by id, otherwise by the
kind's identifying field when a box object matches. That is how an imported box becomes visible
without a single write.

## Polling and backoff

- **Poll interval.** An in-sync resource is re-checked every `pollInterval` (chart value,
  default `5m`), or its own `poll-interval` annotation. Changes to the resource, to a resource it
  references, or to its ProviderConfig trigger a reconcile immediately. Changes to Secrets do
  not; they are seen at the next poll.
- **Waiting on a reference.** `ReferenceNotReady` requeues in 30 s, and the watch on the
  referenced kind usually wakes it sooner.
- **Waiting for dependents.** `DependentsExist` requeues in 30 s, and the watch on the
  referring kinds wakes it when one of them is deleted. A referrer edited to point elsewhere
  is seen at the requeue.
- **Jobs.** A create whose job is still running is checked every 30 s.
- **Errors.** Exponential backoff from 5 s to 10 min per object.
- **Shutdown.** SIGTERM lets in-flight reconciles finish (within the pod's grace period); a
  controller that stops unexpectedly exits the process non-zero so the pod restarts.

## Logs

One JSON object per line on stdout (`logging.format: text` in the chart for a terminal), filtered
by `RUST_LOG` (`logging.filter`, default `info,kube=warn`). Every line of a reconcile carries
`kind`, `resource` and `namespace` in its span, so a collector can index them:

```json
{"timestamp":"…","level":"INFO","fields":{"message":"created","external":"tank/media"},
 "span":{"kind":"Dataset","name":"reconcile","namespace":"truenas-system","resource":"media"}}
```

What to expect at `info`: `connected` per ProviderConfig, `created`/`updated` (with the
differing fields)/`deleted from the box`/`adopted by name` per action, `waiting` with the
reference being waited on, `running hook after update`, `create job finished`, and a
`reconcile failed` warning with the retry delay when something went wrong. No line ever carries
a request body, a result or a secret.

The operator does not ship logs anywhere itself. Point the cluster's collector (Alloy, Fluent
Bit, Vector, Promtail) at the pod; `podAnnotations` in the chart is the place for an opt-in
marker if your collector uses one.

## Troubleshooting

The [dashboard](metrics.md#dashboard) shows the shape of a problem before the status does:
which kinds are failing, whether the box is slow or refusing a role, how many resources are not
Ready and since when. The [alerts](metrics.md#alerts) cover the cases below that last.

**`Synced=False` with `ProviderConfig … not found` or `Secret … not found`.** The resource's
`providerConfigRef` (default `default`) must exist in the resource's namespace, and the Secret
the ProviderConfig names must hold the key. `kubectl get providerconfig -n <ns>` shows whether
the box is reachable.

**`ProviderConfig` is `Ready=False/ApiVersionUnsupported`.** The box does not serve
`/api/v25.10.5`. Upgrade the box to 25.10, or run the operator release that pins the box's
version. Nothing is reconciled against it meanwhile.

**`Synced=False` naming a role (`RoleDenied`, `role …`).** The API key's user lacks the role
behind that call. [Roles](roles.md) names it per kind and action; add it to the user on the
box. The `truenas_operator_reconcile_errors_total{reason="role"}` series counts these.

**`Ready=False/ReferenceNotReady`.** The message names the missing reference: a `Dataset` that
does not exist or has no external name yet, or a Secret key. Create it, or fix the name; the
dependent recovers on its own.

**`UpToDate=False/UpdateNotAllowed` after an import.** Expected while policies are `Observe`.
The message lists what differs. Either the box changed since the export (re-export and
compare), or a value is represented differently (make the manifest match the box's
`status.atProvider`).

**`UpToDate=False/Drift` right after an update.** The box accepted the update and returned
something that still differs: it normalised a value (a size rounded to a block, a path made
canonical). Compare `forProvider` with `status.atProvider` and write what the box wrote.

**`Ready=False/CreateIncomplete`.** The operator started a create and never learned the result,
typically because it was restarted mid-call and the method was not a job. The box may or may
not hold the object. Look it up on the box by name; if it exists, set the `external-name`
annotation to its id; if not, delete and recreate the resource. Nothing happens until one of
those is done, which is the point.

**`Synced=False/JobPending` for a long time.** The create's job is still running on the box
(`truenasctl jobs` shows it). A failed job surfaces as `ReconcileError` with the job's error.

**`Synced=False/DeleteOptionsRequired` on a deleted resource.** The kind is data-bearing and
`deletionPolicy: Delete` was set without `spec.deleteOptions`. Add the options (`recursive`,
`force`, `remove_ix_volumes`, …) to let the delete happen, or switch the policy to `Orphan` to
let the resource go and keep the object.

**A resource stays `Terminating` with `Ready=False/DependentsExist`.** Its delete would remove
the object from the box, and the resources named in the message still reference it (a share on
a dataset, a child dataset, a user in a group). Delete those first and the resource goes by
itself; or switch it to `deletionPolicy: Orphan` to let it go and keep the object on the box.
Deleting a dataset and its shares together, as a GitOps prune does, needs nothing: the dataset
waits for the shares and then goes.

**`Synced=False/Conflict`.** Two resources of a settings kind in one namespace name the same
`ProviderConfig`. The box is left alone until one is removed.

**`Synced=False/ObserveOnly`.** An `Interface`, `StaticRoute` or `NetworkSettings` resource asked
for a write. These kinds only observe; change the network on the box.

**A resource was deleted but the box object is still there.** `deletionPolicy` defaults to
`Orphan`. Set `Delete` and allow the `Delete` policy before deleting if the object should go too.

**Everything flipped to `Synced=False` at once.** Usually the box: unreachable, rebooting, or a
revoked API key. `kubectl get providerconfig` names the failure; the resources recover on the
next reconcile once the connection is back.

## RBAC

The chart's ClusterRole gives the operator `get`, `list`, `watch`, `patch` and `update` on its
own API groups (`truenas.vcc.sh` and the seven `*.truenas.vcc.sh` groups) and `get` on Secrets,
nothing more. It also aggregates the operator's resources into the built-in `view`, `edit` and
`admin` ClusterRoles (`rbac.aggregateToDefaultRoles`), so an account that can `edit` a namespace
can manage its TrueNAS resources without a dedicated role. Set it to `false` if your cluster
manages aggregation elsewhere.

Because the API key carries the roles of the box user it belongs to, a user with read roles
only gives a key that cannot write even if a resource asks to. That is a reasonable
belt-and-braces setup for an observe-only deployment.

## Upgrading

The CRDs are chart templates, so `helm upgrade` updates them along with the Deployment; set
`crds.install: false` only if something else owns them. CI guarantees the committed CRDs match
the binary that ships in the image, and each release notes the schema changes it brings.

```sh
helm upgrade truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  -n truenas-system --reuse-values
kubectl -n truenas-system rollout status deploy/truenas-operator
kubectl get truenas -A    # everything should return to Ready/UpToDate within one poll interval
```

A release that moves to a new TrueNAS API version says so in its changelog; the box must be on
that version before the operator is upgraded, or every ProviderConfig turns
`ApiVersionUnsupported` and nothing is reconciled until it is.
