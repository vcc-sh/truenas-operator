# truenasctl

A command-line companion to `truenas-api`: call any method of a TrueNAS box, with the parameters
checked against the API document before anything is sent, and jobs waited on. It is the
operator's transport in a shell: the same client, the same pinned API version (v25.10.5). The
`export` and `import` commands at the end are how an existing box is
[adopted](getting-started.md#4-adopt-the-whole-box); [Secrets](secrets.md) says what happens to
the secret-valued fields on the way.

```sh
cargo install --path crates/truenasctl        # pre-alpha: no published binary yet
```

## Connecting

| Flag | Environment | Meaning |
|---|---|---|
| `--url` | `TRUENAS_URL` | The box: `https://nas.example.test`, `https://192.0.2.10:444`, or `http://` for a box without TLS. Scheme, host and port only |
| `--username` | `TRUENAS_USER` | The user the API key belongs to (API keys are bound to a user since TrueNAS 25.04) |
| | `TRUENAS_API_KEY` | The API key. **Never a flag**: flags are visible to every user of the machine through `ps` |
| `--api-key-file` | `TRUENAS_API_KEY_FILE` | Read the API key from this file instead |
| `--insecure` | `TRUENAS_INSECURE` | Accept the box's certificate without verification (factory self-signed certificate) |
| `--timeout` | | Seconds to wait for each call's reply (30) |
| `--output` | `TRUENAS_OUTPUT` | `json` (default) or `yaml` |

```sh
export TRUENAS_URL=https://nas.example.test
export TRUENAS_USER=svc-operator
export TRUENAS_API_KEY_FILE=~/.config/truenasctl/key
```

Make the key in the TrueNAS UI under Credentials → Users → the user → API Keys. Scope the user's
roles to what the key will do; `call --roles` (below) tells you what a method needs.

!!! warning "Never over plain HTTP"
    TrueNAS revokes an API key the first time it is used over an insecure transport (an
    `http://` URL), with an alert saying so; the key must then be renewed or replaced. Use
    `https://` always, with `--insecure` for a factory self-signed certificate.

## `info`

```sh
$ truenasctl info
{
  "version": "TrueNAS-25.10.5",
  "hostname": "nas.example.test",
  "api": "v25.10.5",
  "username": "svc-operator",
  "roles": ["READONLY_ADMIN", "DATASET_WRITE"]
}
```

`hostname` comes from `system.info`, which needs `READONLY_ADMIN`; a key without it sees
`"<READONLY_ADMIN needed>"` there and the command still succeeds.

## `call <method> [params]`

Positional parameters as one JSON array; omitted means none.

```sh
$ truenasctl call system.version
"TrueNAS-25.10.5"

$ truenasctl call pool.dataset.query '[[["name", "^", "tank/apps"]]]'
[ { "id": "tank/apps", ... } ]

$ truenasctl call pool.dataset.create '[{"name": "tank/apps/media", "type": "FILESYSTEM"}]'
{ "id": "tank/apps/media", ... }
```

Before anything is sent, the parameters are checked against the method's schema in the API
document. A bad call never reaches the box:

```sh
$ truenasctl call pool.dataset.create '[{"name": 5}]'
truenasctl: pool.dataset.create rejects these parameters: /data: {"name":5} is not valid under any of the schemas listed in the 'anyOf' keyword
$ echo $?
1
```

`--no-validate` sends the parameters as given and allows a method the document does not list.

### Jobs

A job method returns a job id. Without `--wait` that is what is printed; with it, `truenasctl`
follows the job and prints its result (or fails with the job's error, exit 3):

```sh
$ truenasctl call pool.scrub.scrub '["tank"]'
{ "job": 1234 }

$ truenasctl call pool.scrub.scrub '["tank"]' --wait
null
```

`--wait` has no timeout: a replication can run for hours. Ctrl-C leaves the job running on the
box; `jobs wait <id>` picks it up again.

### Roles, for a scoped key

```sh
$ truenasctl call pool.dataset.create --roles
{
  "method": "pool.dataset.create",
  "roles": ["DATASET_WRITE"],
  "session_roles": ["READONLY_ADMIN"],
  "granted": false
}
```

Nothing is sent. `granted` is true when the method needs no role, the session has
`FULL_ADMIN`, or the session has one of the listed roles. Use it to build the minimal role set
for an operator's key: run it for each method the kinds you deploy use.

## `jobs`

```sh
truenasctl jobs list                     # every job the box still lists
truenasctl jobs list --state RUNNING
truenasctl jobs wait 1234                # follow a job and print its result
truenasctl jobs abort 1234
truenasctl jobs logs 1234                # the job's log excerpt
```

## `export [--out DIR]`

Writes every managed object of the box as the box reports it, secrets redacted, one YAML file
per object: `<out>/box.yaml` (version, hostname, API version, what was included) and
`<out>/<plural>/<name>.yaml` for each object (`datasets/tank-media.yaml`, `users/alice.yaml`;
a settings singleton is `sshsettings/sshsettings.yaml`). The file name is the object's
identifying field made into a DNS label; two objects that collide get a stable suffix. `--out`
must be empty, missing, or a previous export (it holds `box.yaml`); anything else is refused, so
a stray `apps/` directory of yours is never cleaned. In a previous export, files for objects
that no longer exist are removed on the next run and files that are not `*.yaml` are left alone,
so the directory can live in a repository and diff cleanly.

What the system owns is left out unless asked for:

| Flag | Includes |
|---|---|
| `--include-system` | builtin users, groups, ACL templates and privileges, the default certificate, pool roots, the `.system` and `ix-apps` datasets, disks |
| `--include-csi` | datasets carrying a `democratic-csi:` ZFS property, and the shares, extents, NVMe-oF namespaces and snapshots on them |
| `--include-snapshots` | ZFS snapshots (data rather than configuration; often thousands) |
| `--include-app-compose` | each `App`'s compose file, which may carry secrets in its environment; without it an app exports as its summary and `import` skips it |

A kind the API key's roles cannot read is reported and skipped (see [`docs/roles.md`](roles.md)).
Nothing secret is written: entries pass through the same projection and redaction as
`status.atProvider`, and the box never returns a secret value in the first place. What the
export cannot tell apart is free-form content you typed: a cron task's command, a VM device's
attributes, an app's compose environment (behind `--include-app-compose`). Read those files
before they enter a repository.

## `import [EXPORT] [--out DIR]`

Turns an export into manifests, offline, one `<plural>.yaml` per kind (multi-document) under
`--out` (default `manifests`). Each resource adopts its object by the `truenas.vcc.sh/external-name`
annotation and starts with `managementPolicies: [Observe]`: applying the manifests changes
nothing on the box, and `UpToDate` says whether the written `forProvider` matches it. Flip a
resource's policies to `["*"]` once it reads right.

- `--namespace NS` sets `metadata.namespace`; `--provider-config NAME` sets `providerConfigRef`.
- `--management-policies Observe|*|Create,Update,...` applies to every resource (a value the
  operator does not know is refused); an observe-only kind (`Interface`, `StaticRoute`,
  `NetworkSettings`) stays `[Observe]` with a warning.
- An object an observe-only kind's CRD cannot describe (a physical interface: `Interface`
  only knows a bridge, a LAG or a VLAN) is skipped with the reason.
- `SystemService` and `App` have their own `forProvider` shapes: a service's `running` comes
  from its state; an app's compose is written back from the exported config (needs
  `--include-app-compose`, else the app is skipped with a warning), with the scalars a YAML
  1.1 reader would mistake quoted.
- A field whose value names another exported object becomes its `…Ref` (`datasetRef`,
  `groupRefs`); one that names an object the export skipped keeps the raw id and is reported.
- Every write-only field the object has becomes a `…SecretRef` into one stub Secret written to
  `secrets.yaml` (`--secret-name`, default `truenas-secrets`) with empty values and a header
  saying to fill and seal it. The export never carried the values.
- Bodies are checked against the create method's schema in the API document before anything is
  written; a failure names the file.

```sh
truenasctl export --out box && truenasctl import box --out manifests -n truenas-system
kubectl apply -f manifests/        # adopts everything, writes nothing
```

## `diff DIR [--base[=REF]]`

The plan before the pull request: what the operator would do on its next reconcile of every
resource under `DIR`, read from the box without a cluster. It only reads (the roles are in
[`docs/roles.md`](roles.md), and the key may be read-only) and never writes to the box.

```
+ Dataset backups      create
~ Dataset media        update: /compression
. CronTask prune       paused; in sync
? SnapshotTask hourly  waits on Dataset backups (created above)
= User alice           in sync
  · not compared: password (Secret)
- Dataset scratch      removed: orphan, box keeps tank/scratch
- Dataset old          removed: destroy tank/old on the box, recursive, data-bearing
- Dataset photos       removed: refused: deleteOptions required; nothing destroyed, the resource would stick

Plan: 1 to create, 1 to update, 0 drift not corrected, 0 missing, 1 waiting, 0 undecidable, 1 paused, 3 removed (1 destroy, 0 blocked, 1 refused), 1 in sync, 0 failed
```

Field names carry a leading slash (`update: /compression`, `drift at /compression; policy
forbids update`): the same wording as the operator's `UpToDate` condition, so `kubectl get` and
the plan agree. The other row marks are `!` (no matching box object, or an error), `~ ...
drift at ...; policy forbids update` (drift the policy will not correct), and `?` for a row that
cannot be decided yet: it waits on a resource above it, or it cannot be looked up at all
(below). `failed` in the summary counts the `!` error rows.

- Every `.yaml` and `.yml` file under `DIR` is parsed (directories starting with `.` are
  skipped). A file that is not valid YAML, such as an un-rendered Helm template, is an error,
  not ignored: render first, or pipe `kustomize build` or `helm template` output to
  `truenasctl diff -`. Documents that are not one of the operator's kinds are ignored.
- `-` reads a YAML stream from stdin; `--base` cannot be used with it.
- `--namespace NS` fills `metadata.namespace` where a resource has none. Rows show the namespace
  only when the input spans several.
- `--provider-config NAMESPACE/NAME` picks the `ProviderConfig` to plan; it is required when the
  input names several. A `ProviderConfig` is namespaced, so the same name in two namespaces is
  two of them; a bare `NAME` works when only one namespace has it. A value that matches none of
  the input's (a typo) or several is an error listing the ones found.
- Secret-valued fields are never compared or printed; a resource that has any lists them as
  `not compared`. `--verbose` adds the box value and the git value of each differing field, never a
  secret. It lists the fields that drifted; for the few kinds whose update takes the whole body
  (`MailSettings`, `AlertService`, `UpsSettings`) the operator sends all of `forProvider`.
- A resource is found on the box by its `truenas.vcc.sh/external-name` annotation (the cluster's
  `status` is not available to the CLI), else by the fields its kind is matched by. `Snapshot`,
  `RsyncTask`, `NvmetNamespace`, `NvmetHostSubsystem`, `NvmetPortSubsystem`, `FcPort`, `IpmiLan`
  and `VmDevice` have no such fields, so without the annotation in git their row is `? ... no
  external-name annotation in git and the kind has no match fields`, and a removal says what
  cleanup would do *if the object exists*. Copy the annotation into git for these kinds, as
  `import` writes it. The same holds for any kind whose match field is left unset.
- Renaming the field a kind is matched by, such as a `CronTask`'s `description` or an
  `NfsShare`'s `path`, shows as a create plus (with `--base`) a removal unless the annotation is
  in git: the operator updates the object in place by the id it recorded.
- A paused resource (`truenas.vcc.sh/paused`, or an empty `managementPolicies`) shows as
  `paused`. Removed from git while paused, its cleanup never runs (the operator returns early
  and the resource sticks on its finalizer): the row is `removed: paused: cleanup would not run;
  the resource would stick, nothing destroyed`, counted with the refused ones. Unpause it before
  removing it.
- `--concurrency N` caps the box lookups in flight at once (default 8); resources are looked up
  after the ones they reference.
- `--format text|json|yaml` chooses the output (default `text`). The global `--output` flag is
  not used by `diff`. Progress lines go to stderr with `RUST_LOG=info`.

`--base` adds the resources that were in git at a ref and are not in `DIR` now, each with what
the operator's cleanup would do once it is removed:

- `orphan, box keeps ...`: the object stays on the box (`deletionPolicy: Orphan`, an
  observe-only policy, or a kind that cannot be deleted).
- `destroy ... on the box`: deleted, with the `deleteOptions` in force and `data-bearing` where
  the kind holds data.
- `destroy ..., blocked by SmbShare media (still in the directory)`: the same destroy, held back:
  the named resources are still in `DIR` and reference the removed one, so the operator keeps
  it Terminating with `DependentsExist` and destroys nothing until they are removed too.
  Counted as `blocked`, not `destroy`; `removal.blocked_by` in the JSON and YAML output. A
  referrer removed in the same change does not block, and resources that exist only in the
  cluster are not seen, as `diff` never reads it.
- `refused: deleteOptions required ...`: a data-bearing kind under `deletionPolicy: Delete`
  without `deleteOptions`; nothing is destroyed and the resource sticks.
- `paused: cleanup would not run ...`: stuck, as above.
- `nothing on the box`: the object was looked up and is already gone.
- `if the object exists on the box: ...; git lacks the external-name annotation`: unverified,
  the object could not be looked up (above), so this is the outcome if it is there.
- `!` `cannot be looked up: ...`: it references a resource that could not be resolved.

The working tree is "now" and follows symlinks; the ref's side does not follow them. Without a value `--base` tries `origin/HEAD`, then `origin/main`,
`origin/master`, `main` and `master`. It takes a ref name or a full commit id, not `HEAD~3`.

`--exit-code` exits 6 when the operator would do anything: any row that is neither in sync nor
paused, removals included. Whatever the flag, the command exits 4 when every row that reached
the box was refused by the key's roles.

```sh
truenasctl diff truenas/nas1 --base --exit-code
```

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Usage or configuration: bad arguments, missing or refused credentials, parameters the API document rejects, an unknown method |
| 2 | The box answered the call with an error (`EINVAL`, `ENOENT`, ...); the message is on stderr |
| 3 | The job ended failed or aborted, vanished from the box, or did not finish |
| 4 | The API key's roles do not allow the call |
| 5 | The box is unreachable, closed the connection, dropped the client (key refused on reconnect), or does not serve API v25.10.5 |
| 6 | `diff --exit-code`: the plan has something to do. Paused rows do not count; 4 (roles) wins over 6 |

Every error is one line on stderr starting with `truenasctl:`; `--output` never changes
stderr. Set `RUST_LOG=debug` for the client's own log (connection events, retries); the API key
never appears in it.
