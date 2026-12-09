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

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Usage or configuration: bad arguments, missing or refused credentials, parameters the API document rejects, an unknown method |
| 2 | The box answered the call with an error (`EINVAL`, `ENOENT`, ...); the message is on stderr |
| 3 | The job ended failed or aborted, vanished from the box, or did not finish |
| 4 | The API key's roles do not allow the call |
| 5 | The box is unreachable, closed the connection, dropped the client (key refused on reconnect), or does not serve API v25.10.5 |

Every error is one line on stderr starting with `truenasctl:`; `--output` never changes
stderr. Set `RUST_LOG=debug` for the client's own log (connection events, retries); the API key
never appears in it.
