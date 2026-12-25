# Architecture

How a line of YAML becomes a change on the box, and how the operator decides whether it may
make that change.

## The pieces

```mermaid
flowchart LR
    subgraph git["Git repository"]
        M["manifests/*.yaml<br/>Dataset, SmbShare, User, …"]
        S["Secrets<br/>(sealed / external / SOPS)"]
    end
    subgraph k8s["Kubernetes"]
        A["Argo CD / Flux / kubectl"]
        CR["Custom resources<br/>*.truenas.vcc.sh/v1alpha1"]
        SEC["Secret<br/>API key, passwords, keys"]
        PC["ProviderConfig"]
        OP["truenas-operator<br/>one controller per kind"]
        PR["Prometheus"]
    end
    B["TrueNAS box<br/>JSON-RPC 2.0 over one WebSocket<br/>/api/v25.10.5"]
    X["truenasctl export"]
    I["truenasctl import"]

    M --> A --> CR
    S --> A --> SEC
    CR --> OP
    PC --> OP
    SEC -. read at reconcile .-> OP
    OP -. "/metrics" .-> PR
    OP <-- "query / create / update / delete, jobs" --> B
    B -. "YAML, one file per object" .-> X --> I -. "resources that adopt" .-> M
```

The operator also serves `/metrics`, `/healthz` and `/readyz` on one HTTP port; the chart can
install a ServiceMonitor, a Grafana dashboard and alert rules for it ([metrics](metrics.md)).

**Custom resources** are the desired state. Each managed kind has the same shape, borrowed from
Crossplane so that habits and tooling carry over:

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
metadata:
  name: media
  annotations:
    truenas.vcc.sh/external-name: tank/media     # the box's id; set it to adopt an existing object
spec:
  providerConfigRef: { name: default }           # which box
  managementPolicies: ["*"]                      # what the operator may do
  deletionPolicy: Orphan                         # what deleting the resource does to the box
  forProvider:                                   # the API's create body, with …Ref and …SecretRef fields
    name: tank/media
    compression: ZSTD
status:
  externalName: tank/media
  atProvider: { … the box's entry, secrets redacted … }
  appliedSecrets: { … Secret resourceVersions … }
  conditions:
    - { type: Synced,   status: "True", reason: ReconcileSuccess }
    - { type: Ready,    status: "True", reason: Available }
    - { type: UpToDate, status: "True", reason: InSync }
```

`forProvider` *is* the API body: the create method's parameter for most kinds, the update
method's for a settings singleton. Its schema is generated from the TrueNAS API document, with
two additions: next to every field that names another box object there is a `…Ref`/`…Refs`
sibling taking a Kubernetes resource name, and next to every secret-valued field a
`…SecretRef`. Field names, types and enum values are validated by the CRD schema at admission.

**ProviderConfig** names a box and a Secret key holding the API key. Several can coexist; a
resource picks one with `providerConfigRef` and defaults to the one called `default` in its
namespace. The operator keeps one WebSocket per ProviderConfig, reconnects it by itself, and
rebuilds it when the config or the Secret changes.

**The operator** runs one controller per kind, all in one process. Each controller watches its
own kind, the kinds its `forProvider` can reference (so a `SnapshotTask` is re-reconciled the
moment the `Dataset` it references gets its external name), and ProviderConfigs. The
controllers run under one cancellation token: SIGTERM lets in-flight reconciles finish, and a
controller that stops on its own takes the process down so Kubernetes restarts it.

**truenasctl** is the on-ramp and the escape hatch. `export` writes the box's objects as YAML
and `import` turns that into resources that adopt them without changing anything; `call` sends
any API method with its parameters checked against the API document first, for the actions that
are not state (a scrub, a replication run). The [truenasctl](truenasctl.md) page has both.

## One reconcile

```mermaid
flowchart TD
    E([event: resource changed,<br/>referenced resource changed,<br/>or poll interval elapsed]) --> P{paused?}
    P -- "annotation or []" --> PS[Synced=False/ReconcilePaused] --> END([wait for change])
    P -- no --> CI{create incomplete?}
    CI -- yes --> CIC[Ready=False/CreateIncomplete<br/>touch nothing] --> RQ
    CI -- no --> R[resolve …Ref and …SecretRef<br/>build the API body]
    R -- "ref or Secret missing" --> W[Ready=False/ReferenceNotReady] --> RQ30([requeue 30 s])
    R -- ok --> ID{external name known?<br/>annotation, then status}
    ID -- yes --> GET[query by id]
    ID -- no --> FIND["find by the identifying field<br/>(adopt if one matches)"]
    FIND -- found --> GET
    FIND -- none --> CREATE?{Create allowed?}
    CREATE? -- yes --> CR["annotate create-pending<br/>create (a job: record its id, wait)<br/>annotate external-name + create-succeeded"] --> OK
    CREATE? -- no --> U[Ready=False/Unavailable] --> RQ
    GET -- gone --> CREATE?
    GET -- entry --> D{differs from<br/>forProvider?}
    D -- no --> OK[Ready=True<br/>UpToDate=True/InSync]
    D -- yes --> UP?{Update allowed?}
    UP? -- yes --> PUT[update with the differing fields<br/>then any after-update hook] --> OK
    UP? -- no --> DR[Ready=True<br/>UpToDate=False/UpdateNotAllowed<br/>message lists the fields]
    OK --> RQ([requeue after poll interval])
    DR --> RQ
```

A few details that matter in practice:

- **The diff is one-sided.** Only fields present in `forProvider` are compared, so everything
  the box adds (ids, mountpoints, statistics, the children of a dataset) never counts as drift.
  ZFS properties compare their parsed value, and `INHERIT` against the entry's `source`; lists
  the box stores as sets (`groups`, `networks`, a portal's `listen`) compare unordered; sizes
  compare as bytes; a certificate's SANs without their `DNS:`/`IP:` prefixes. The `UpToDate`
  message names the differing paths as JSON pointers (`/comments, /compression`).
- **Updates send what differs.** TrueNAS update methods take partial bodies, so an update is
  the drifted fields only, except for the few kinds whose update refuses a partial body
  (`MailSettings`, `UpsSettings`, `AlertService`), which send the whole `forProvider`. What the
  box returns is compared again; if it still differs (the box normalised a value),
  `UpToDate=False/Drift` says where.
- **Jobs are resumable.** Many methods (`pool.dataset.create`, `app.create`, `tunable.create`)
  are jobs. The operator records the job id on the resource before waiting, so a restart
  mid-job waits for the same job instead of submitting a second one. A job still running at the
  next reconcile is `Synced=False/JobPending` and checked every 30 s.
- **A create is bracketed.** Before the call the operator writes an `external-create-pending`
  timestamp; after it, the external name and `external-create-succeeded`, or
  `external-create-failed`. If the process dies in between (and no job id was recorded), the
  next reconcile finds `pending` newest and stops with `Ready=False/CreateIncomplete`, rather
  than creating the object twice or adopting the wrong one by name. A human sets the external
  name (or deletes the resource) to resolve it.
- **Adoption by identity is deliberate and narrow.** It happens only when the resource has no
  external name and a box object matches by the kind's identifying field (a dataset's `name`, a
  user's `username`, a share's `name` or `path`). It writes `status.externalName` and the
  annotation, nothing in `spec`, so the manifest in git is not edited behind your back.
- **Some settings need a second call.** `SystemGeneralSettings` is followed by
  `system.general.ui_restart`; the hook runs once after a successful update and reports
  `Synced=False/HookFailed` if it fails, without repeating the update the box already holds.
- **Errors back off.** A failed reconcile is retried from 5 s up to 10 min per object. A role
  the key lacks is an error like any other, named in the message and in the
  `reconcile_errors_total{reason="role"}` metric. Kube API errors from a resource deleted
  mid-reconcile are not failures.

## Deletion

```mermaid
flowchart LR
    DEL([resource deleted]) --> Q{deletionPolicy: Delete<br/>and Delete allowed<br/>and the kind has a delete?}
    Q -- yes --> DB{data-bearing kind?}
    DB -- "yes, deleteOptions absent" --> HOLD[Synced=False/DeleteOptionsRequired<br/>stays Terminating] --> DEL
    DB -- "no, or options given" --> DEP{another resource<br/>still references it?}
    DEP -- yes --> WAIT[Ready=False/DependentsExist<br/>stays Terminating] --> DEL
    DEP -- no --> API["delete on the box<br/>(gone by a query counts as done;<br/>any other failure stays Terminating)"] --> F[remove finalizer]
    Q -- no --> O[orphan: box untouched] --> F
```

The default is `Orphan`. Deleting a resource, or an entire `kubectl apply --prune`, never
removes anything from the box unless the resource said it may. A data-bearing kind (`Dataset`,
`Snapshot`, `IscsiExtent`, `NvmetNamespace`, `App`, `VirtualMachine`) additionally needs
`spec.deleteOptions`, the delete method's own options, so what the delete destroys was spelled
out rather than defaulted. Kinds with no delete on the box (the settings singletons,
`SystemService`, `Disk`) are always orphaned.

A delete that would reach the box waits while any resource in the namespace still references
the one being deleted: an `SmbShare` on a `Dataset`, a child `Dataset` under its parent, a
`User` in a `Group`. The box would otherwise remove the share along with the dataset (or refuse
the delete), and the share's resource would be left describing something that is gone. The
resource reports `Ready=False/DependentsExist` naming the referrers, read from the API server
at that moment, and is reconciled again the moment one of them changes or leaves, with a 30 s
requeue as the fallback. Every `refs` and `parent` entry of the overlay counts unless it says
`holds = false` (`Group.users` mirrors `User.group` and holds nothing); the build fails if
holding references form a cycle between kinds. An orphaned or refused delete does not wait:
nothing on the box changes, so nothing can be taken from under a dependent.

## Management policies

| `managementPolicies` | Observe | Create | Update | Delete |
|---|:-:|:-:|:-:|:-:|
| `["Observe"]` (what `import` writes) | ✓ | | | |
| `["Observe", "Update"]` | ✓ | | ✓ | |
| `["Observe", "Create", "Update"]` | ✓ | ✓ | ✓ | |
| `["*"]` (the default when omitted) | ✓ | ✓ | ✓ | ✓ |
| `[]` | paused | | | |

`Delete` only matters together with `deletionPolicy: Delete`. Three kinds admit `Observe` and
nothing else, because a change needs `interface.commit` and `interface.checkin` afterwards and
can cut the operator off from the box: `Interface`, `StaticRoute` and `NetworkSettings`. Their
CRDs reject every other policy and the reconciler refuses a write with `Synced=False/ObserveOnly`.

## References and secrets

```mermaid
sequenceDiagram
    participant T as SnapshotTask media-daily
    participant O as operator
    participant D as Dataset media
    participant S as Secret truenas-secrets
    participant B as box
    O->>D: status.externalName?
    D-->>O: tank/media
    O->>S: key "replicationtasks-offsite-encryption_key"?
    S-->>O: value (zeroized after use)
    O->>B: replication.update [id, { encryption_key: … }]
    B-->>O: entry
    O->>T: status.atProvider (secrets redacted), appliedSecrets, conditions
```

A `…Ref` resolves to the referenced resource's external name, from its annotation or its status
(a share's `pathRef` resolves to the dataset's mountpoint; a dataset's `parentRef` prefixes its
`name`). If the referenced resource does not exist yet, or has no external name yet, the
dependent reports `Ready=False/ReferenceNotReady`, requeues in 30 s, and is also woken by the
watch the moment the reference gains its name.

A `…SecretRef` is read from a Secret in the resource's namespace at reconcile time. The value is
held in a guard that redacts on `Debug` and zeroizes on drop, placed into the request body, and
discarded. The box never reports it back, so `status.appliedSecrets` records the Secret's
`resourceVersion` instead and the value is sent again when that changes. It never reaches
`status`, the logs, or an error message. The [Secrets](secrets.md) page covers how to get it
into the Secret in the first place.

## Generated, not transcribed

```mermaid
flowchart LR
    DOC["TrueNAS API document<br/>(the middleware's own dump, vendored unmodified)"] --> B["truenas-api build.rs<br/>in-memory adjustments, Secret and DateTime types"]
    B --> CL["truenas-api<br/>generated types + one op per method<br/>hand-written JSON-RPC transport"]
    KT["kinds.toml<br/>the overlay: 82 kinds, their methods,<br/>identity, references, secrets, compare rules"] --> OB["truenas-operator build.rs"]
    CL --> OB
    OB --> OP["truenas-operator<br/>CRDs via schemars, Kind constants"]
    OP --> CRD["charts/…/crds.yaml<br/>(committed, CI-checked)"]
    CRD --> REF["CRD reference<br/>JSON schemas<br/>kubectl explain"]
    KT --> COV["coverage.md, roles.md<br/>(generated, committed)"]
```

The types the client uses, the `forProvider` schemas and every field description are derived
from one vendored copy of the TrueNAS middleware's API document for the pinned version. The
overlay, `kinds.toml`, says which API service each kind wraps and how to treat it: the
reconciler itself knows no kind. Moving to a new TrueNAS release means dropping in the new
document, building, and reading what the generator reports; CI fails if the committed CRDs no
longer match the binary. Two kinds are hand-written because the overlay vocabulary cannot
express them: `SystemService` (a service's `running` is a start or stop call) and `App` (a
compose file compared parsed, a state machine of start and stop). Everything a write returns
goes through the same redaction as a read, so the plaintext key `api_key.create` hands out once
never reaches `status`. The [operator in depth](operator.md) page has the full account, and the
[client crate](client.md) page the transport's.
