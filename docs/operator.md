# The operator

How `truenas-operator` turns custom resources into TrueNAS configuration: the shape every
resource has, what the operator may do to the box, how it treats secrets, and what it never
does. The kinds themselves and their status are in [`coverage.md`](coverage.md); the roles an
API key needs are in [`roles.md`](roles.md); the metrics in [`metrics.md`](metrics.md). New
here? [Getting started](getting-started.md) walks through an install; [Architecture](architecture.md)
has the diagrams; [Operating](operating.md) the troubleshooting.

## Install and connect

The chart (`charts/truenas-operator`) installs the CustomResourceDefinitions, the Deployment and
its RBAC; `truenas-operator crds` prints the CRDs on their own. A box is connected with a
`ProviderConfig` and a Secret holding an API key:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: truenas-box
  namespace: truenas-system
stringData:
  api-key: "<API key>"
---
apiVersion: truenas.vcc.sh/v1alpha1
kind: ProviderConfig
metadata:
  name: default
  namespace: truenas-system
spec:
  url: https://192.0.2.1
  username: admin                    # the user the key belongs to
  apiKeySecretRef: { name: truenas-box, key: api-key }
  insecureSkipVerify: true           # factory self-signed certificate
  # caBundle: |                      # or: extra PEM roots for a private CA
```

The operator opens one WebSocket per `ProviderConfig` to `/api/v25.10.5` and keeps it; the
client reconnects by itself. `status` reports the box's version and hostname and a `Ready`
condition. A box that does not serve the pinned API version is `Ready=False` with reason
`ApiVersionUnsupported`: upgrade the box or the operator, nothing is reconciled against it.

Resources name their `ProviderConfig` with `spec.providerConfigRef` (default `default`) in
their own namespace.

## A managed resource

Every kind follows the Crossplane managed-resource conventions without requiring Crossplane:

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
metadata:
  name: media
  namespace: truenas-system
  annotations:
    truenas.vcc.sh/external-name: tank/media     # the box's id; set it to adopt an existing object
spec:
  providerConfigRef: { name: default }
  managementPolicies: ["*"]                      # or any of Observe, Create, Update, Delete
  deletionPolicy: Orphan                         # the default; Delete removes the box object
  forProvider:                                   # the API's create body, snake_case as the API has it
    name: tank/media
    compression: ZSTD
    comments: Movies and shows
status:
  externalName: tank/media
  atProvider: { ... }                            # the box's object, secrets redacted
  observedGeneration: 3
  conditions:
    - { type: Ready, status: "True", reason: Available }
    - { type: Synced, status: "True", reason: ReconcileSuccess }
    - { type: UpToDate, status: "True", reason: InSync }
```

`forProvider` is the API's own create body (the update body for a singleton), validated by the
API server against a schema generated from the API document, so a wrong field name or type is
rejected at `kubectl apply`. Fields the entry never reports back (`create_ancestors`,
`inherit_encryption`) are accepted and not compared.

### Conditions

| Condition | True | False reasons |
|---|---|---|
| `Ready` | the box object exists | `Unavailable` (no object and no Create policy), `ReferenceNotReady`, `CreateIncomplete`, `DependentsExist` (being deleted, still referenced) |
| `Synced` | the last reconcile completed | `ReconcilePaused`, `ReconcileError`, `Conflict`, `DeleteOptionsRequired`, `JobPending`, `ApiVersionUnsupported` |
| `UpToDate` | the box object matches `forProvider` | `Drift` (differs after an update), `UpdateNotAllowed` (differs and Update is not allowed) |

The message of a `False` condition names the fields that differ as JSON pointers
(`/comments, /compression`).

### Management policies

`spec.managementPolicies` lists what the operator may do: `*` (everything, the default),
`Observe`, `Create`, `Update`, `Delete`. An empty list pauses the resource, as does the
`truenas.vcc.sh/paused: "true"` annotation.

With only `Observe`, the operator adopts an existing object (by the external-name annotation,
or by the kind's identifying fields: a dataset's `name`, a user's `username`, a share's `name`
or `path`) and reports drift in `UpToDate` without changing anything. This is how an existing
box is taken under management one resource at a time.

Three kinds admit `Observe` and nothing else: `Interface`, `StaticRoute` and `NetworkSettings`.
A change to any of them needs `interface.commit` and `interface.checkin` afterwards and can cut
the operator off from the box, so until that dance has a design of its own their CRDs reject
every other policy and the reconciler refuses a write with `Synced=False/ObserveOnly`. Their
objects can still be adopted and watched for drift.

### After-update hooks

Some settings take effect only after a further call. `SystemGeneralSettings` is followed by
`system.general.ui_restart` (the UI's address, port, protocol and certificate are read at start).
The hook runs once, after a successful update; when it fails the resource reports
`Synced=False/HookFailed` and the update is not repeated, since the box already holds it.

### References

A field that names another box object takes a reference to the resource that manages it
instead of the box's id: `datasetRef: { name: media }` on a `SnapshotTask`, `groupRef` and
`groupsRefs` on a `User`, `pathRef` on a share (the dataset's mountpoint), `vmRef` on a
`VmDevice`, `parentRef` on a `Dataset` (prefixes `name` with the parent's path). A resource whose
reference has no external name yet waits with `Ready=False/ReferenceNotReady` and is woken when
the referenced resource gains one.

### Secrets

A secret-valued field (`password`, an encryption passphrase, a replication key) is never written
in a resource. It is a `…SecretRef` naming a Secret and key in the resource's namespace:

```yaml
forProvider:
  username: alice
  passwordSecretRef: { name: alice-password, key: password }
```

The schema keeps the plain field with `maxLength: 0`, so an inline value fails at apply time.
The value is read when the resource reconciles, sent to the box, and recorded in
`status.appliedSecrets` by the Secret's `resourceVersion` only. The box never reports the value
back and the operator never compares it: a change is detected by the Secret's `resourceVersion`
and sent once. A secret the update method cannot take (a dataset's encryption options are set
at create only) is never sent again: the `UpToDate` condition says the Secret changed and the box
keeps its value. `status.atProvider` has every secret field the entry carries replaced by
`<redacted>`, the hashes a `User` entry carries and the display passwords inside a
`VirtualMachine`'s device list included. What a write answers with is redacted the same way: the
plaintext key `api_key.create` hands out once never reaches `status`. A `Dataset` is read
without its child tree.

### Deletion

Deleting a resource never deletes the box object unless the resource asked for it: it needs
`deletionPolicy: Delete` **and** `Delete` in `managementPolicies`. A data-bearing kind
(`Dataset`, `Snapshot`, `IscsiExtent`, `NvmetNamespace`, `App`) additionally needs
`spec.deleteOptions`, the delete method's own options (`recursive`, `force`, `remove_ix_volumes`,
…), so what the delete destroys was spelled out rather than defaulted; a `Dataset` deleted with
`deletionPolicy: Delete` and no `deleteOptions` stays `Terminating` with
`Synced=False/DeleteOptionsRequired` until the options are added or the policy is switched to
`Orphan`. Where the API's delete takes one boolean rather than an options object
(`iscsi.extent.delete`'s `remove`), `deleteOptions` is that boolean: `deleteOptions: true`
removes the extent's backing file, `false` keeps it, and either satisfies the data-bearing check.
Kinds that have no delete on the box (the settings singletons, `SystemService`, `Disk`) are
always orphaned.

A resource that others reference is not deleted from the box while they exist. Delete a
`Dataset` whose `SmbShare` is still there and the dataset stays `Terminating` with
`Ready=False/DependentsExist`, its message naming the share; delete the share and the dataset
follows at once. This holds for every reference (`pathRef`, `datasetRef`, `parentRef`,
`groupRef`, `vmRef`, …) except a `Group`'s `usersRefs`, which only mirrors the users' own
references. It applies only when the delete would reach the box: a resource with
`deletionPolicy: Orphan` goes immediately.

### Annotations

| Annotation | Meaning |
|---|---|
| `truenas.vcc.sh/external-name` | The box's id of the managed object. Written on create and adoption; set it by hand to adopt an object the identifying fields cannot find, or to resolve an incomplete create. |
| `truenas.vcc.sh/paused` | `"true"` stops reconciling until removed. |
| `truenas.vcc.sh/poll-interval` | How often this resource is re-checked for drift (`5m`, `1h 30m`), overriding the operator's `--poll-interval`. |
| `truenas.vcc.sh/external-create-pending`, `-succeeded`, `-failed` | RFC 3339 times bracketing a create. A pending time newer than both others means a create's result was lost (the process died mid-call): the resource reports `CreateIncomplete` and nothing happens until the external name is set by hand or the resource is recreated, so an object is never created twice. |
| `truenas.vcc.sh/external-create-job` | The job id of a create still running on the box; the next reconcile waits for it instead of submitting again. |

### Singletons

The settings kinds (`SmbSettings`, `NfsSettings`, `SshSettings`, `MailSettings`,
`DockerSettings`, …) describe one object per box. Two resources of such a kind in one namespace
naming the same `ProviderConfig` both report `Synced=False/Conflict`; the box is left as it is
until one is removed.

### `SystemService`

`SystemService` is hand-written, not generated: the service name (`ssh`, `cifs`, `nfs`, …) is
the identity, `enable` is a field of `service.update`, and `running` is a `service.start` or
`service.stop` call made when the observed state disagrees. Nothing is created or deleted;
deleting the resource leaves the service as it is.

### `App`

`App` is the other hand-written kind: a custom (compose-defined) application. `forProvider` is
the app's `name`, its `compose` file as a YAML string, and the wanted `state` (`RUNNING`, the
default, or `STOPPED`). The compose is compared parsed against the configuration the box
reports, so formatting is not drift; `RUNNING` is met by a `DEPLOYING` app and `STOPPED` by a
`STOPPING` one, while `CRASHED` meets neither, so a crashed app is restarted. A create sends the
compose as a custom app; an edited compose is an `app.update`; a changed state is `app.start` or
`app.stop`. `status.atProvider` keeps the summary (state, version, workloads, portals) and not
the compose, which may carry secrets in environment variables. `App` is data-bearing: deleting
one needs `deleteOptions` (`remove_ix_volumes`, `remove_images`, …). Catalog apps are not
managed; TrueNAS's catalog is the place for those.

## Adopting an existing box

`truenasctl export` writes the box's objects as files and `truenasctl import` turns them into
resources that adopt by external name with `managementPolicies: [Observe]`; `kubectl apply` of
the result changes nothing on the box. Read the `UpToDate` condition of each resource: `True`
means the written `forProvider` is what the box has, and the resource can move to `["*"]`.
Secret-valued fields come out as `…SecretRef`s into a stub Secret to fill and seal. See
[`docs/truenasctl.md`](truenasctl.md) for the flags and what is skipped by default.

## Reconciling

A reconcile resolves the provider, builds the desired body (references and Secrets resolved),
observes the box object by external name (or finds it by the identifying fields), compares, and
acts as the policies allow. Updates send only the fields that differ, except for the kinds whose
update method refuses a partial body (`MailSettings`, `UpsSettings`, `AlertService`; `update_full`
in the overlay), which send the whole `forProvider`. An in-sync resource is
re-checked every `--poll-interval` (default `5m`); a change to the resource, to a resource it
references, or to its `ProviderConfig` reconciles it at once. A failed reconcile is retried
with exponential backoff from 5 s to 10 min; a create whose job is still running is checked
every 30 s.

Comparing is field by field over the desired body: ZFS properties compare their parsed value
and `INHERIT` against the entry's `source`; lists the box stores as sets (`groups`, `networks`,
`bindip`) compare unordered; sizes compare as bytes; timestamps compare as instants whether
written as RFC 3339 or reported as the middleware's `{"$date": ms}`. A field the kind marks
`custom` is compared by its own code (`SystemService.running`, an `App`'s compose).

## Running outside a cluster

`truenas-operator run` uses the ambient kubeconfig, serves `/metrics`, `/healthz` and `/readyz`
on `--http-addr` (default `0.0.0.0:8080`), logs JSON (or `--log-format text`) under `RUST_LOG`
(default `info,kube=warn`), and stops cleanly on SIGTERM, finishing in-flight reconciles within
the pod's grace period.
