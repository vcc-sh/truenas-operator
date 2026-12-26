# Changelog

All notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The operator, `truenasctl` and the Helm chart share
one version.

## [Unreleased]

### Added

- `truenasctl diff DIR [--base[=REF]]`: the operator's next step for every resource in a directory
  (or `-` for a YAML stream), read from the box without writing to it, so the plan is known before
  the pull request. `--base` also reads the resources at a git ref through gitoxide and reports
  what the removals since then would do, including destroys and refusals. `--format text|json|yaml`,
  `--verbose`, and `--exit-code` (exit 6 when there is something to do).
- A resource being deleted waits for the resources that reference it. A `Dataset` with
  `deletionPolicy: Delete` whose `SmbShare` still exists stays Terminating with
  `Ready=False/DependentsExist`, naming the share, and is deleted from the box the moment the
  last referrer leaves the cluster; before, the box removed the share along with the dataset and
  the `SmbShare` resource was left describing something gone. Every `refs` and `parent` entry of
  the overlay counts, unless marked `holds = false` (`Group.users`); the build fails when holding
  references form a cycle. A delete that does not reach the box (`Orphan`) never waits. The CRDs
  gain the condition reason, so upgrade them with the operator (the chart does both).
- `truenasctl diff --base` reports a destroy that resources still in the directory hold back:
  `destroy tank/media on the box, ..., blocked by SmbShare media (still in the directory)`,
  with `removal.blocked_by` in the JSON and YAML output and a `blocked` count in the summary
  (`N removed (N destroy, N blocked, N refused)`; a blocked destroy is no longer counted under
  `destroy`).
- `NOTICE`, naming the copyright holder as The vcc.sh Authors. The `LICENSE` boilerplate,
  the README and the docs footer say the same.

### Changed

- The minimum supported Rust version is 1.95 (gitoxide, used by `diff --base`).

### Fixed

- A failed delete no longer counts as "already gone" on the error's text. A `Dataset` deleted
  together with an `SmbShare` that references it could lose the race on the box (the dataset
  delete removes the share first and fails with an `ENOENT` about the share), and the operator
  dropped the finalizer with the dataset still there. The object is now queried after a failed
  delete: gone is done, anything else keeps the resource Terminating and retries (#21).
- The client logs the method, errno name and reason of a failed call at debug level.

## [0.1.0] - 2026-12-09

The first release: the `truenas-api` crate generated from the TrueNAS 25.10 API document, its
client and the `truenasctl` CLI with export and import, and the operator with its 82 kinds, 67
of them verified against a TrueNAS 25.10 box by the live suite.

### Added

- Workspace, CI and the `truenas-api` crate skeleton.
- `truenas-api` types and operations generated at build time from the vendored TrueNAS API dump
  (v25.10.5: 748 methods, 98 of them jobs); `GENERATED.md` records what the generator produced.
- `Secret`, a zeroizing string with a redacted `Debug`, as the type of every secret-valued field
  and parameter listed in `secrets.toml`; `scripts/lint-secrets.py` fails CI when a new dump has
  a secret-looking name nobody has decided on.
- `kinds.toml`, the resource surface (82 kinds, all planned), and `docs/coverage.md`, the
  generated table of which API service each kind covers and how far along it is.
- `truenas-api` client: one WebSocket to the pinned `/api/v25.10.5` path, the official
  client's handshake (`core.set_options`, `auth.login_ex` with an API key, `core.subscribe`),
  multiplexed calls routed by id, typed errors (`Api`, `RoleDenied`, `TooManyCalls`, `Timeout`,
  `Disconnected`, `ApiVersionUnsupported`, ...), rustls with system roots, extra PEM roots or
  no verification.
- Jobs: `submit` with progress, `call_job`, `wait_job` to resume a job from a recorded id,
  `jobs`, `job`, `abort_job`; waits subscribe to `core.get_jobs` events before reading the
  snapshot so no terminal state is missed, and report `JobGone` when the box no longer lists it.
- Reconnect with jittered exponential backoff and a `ClientState` watch; calls made during an
  outage wait for the new connection; `call_with_retry` for calls that failed before running;
  at most 18 calls in flight per connection.
- `truenas_api::datetime::DateTime` for every `format: date-time` field: the middleware encodes
  timestamps as `{"$date": ms}`, which the generated `chrono` type refused, so every job wait
  failed to decode `core.get_jobs` against a real box.
- Prometheus metrics under `truenas_client_` (calls by method and outcome, duration, in-flight,
  reconnects, connected, jobs by final state, role rejections).
- `spec` feature: the vendored dump at runtime, with `MethodSpec::validate` checking positional
  parameters against a method's schema offline.
- `truenasctl`: `info`, `call` (offline validation, `--wait` for jobs, `--roles` to see what a
  method needs without sending it, `--no-validate`), `jobs list|wait|abort|logs`; the API key
  comes from the environment or a file, never a flag; exit codes 1–5 separate usage, API, job,
  role and reachability failures.
- `truenas-mock`, a WebSocket server speaking the box's protocol for the test suite, and
  `scripts/live-smoke.sh` for a hand-run check against a real box.
- `truenas-operator`: `ProviderConfig` (URL, username, API key Secret, TLS options; status
  carries the box's version, hostname and `Ready`) and the first fourteen kinds, generated at
  build time from `kinds.toml` and the API dump: `Dataset`, `SnapshotTask`, `ReplicationTask`,
  `SmbShare`, `NfsShare`, `SmbSettings`, `NfsSettings`, `User`, `Group`, `CronTask`,
  `SshSettings`, `SystemService`, `VirtualMachine`, `VmDevice`. Each CRD's `forProvider` schema
  is the API's own create body, so the API server rejects a wrong field.
- Crossplane's managed-resource conventions: `managementPolicies` (`Observe` adopts an existing
  object by its identifying fields and reports drift), `deletionPolicy` (`Orphan` by default;
  `Delete` needs the Delete policy, and `spec.deleteOptions` on a data-bearing kind), the
  `external-name`, `paused` and `poll-interval` annotations, `Ready`/`Synced`/`UpToDate`
  conditions, `status.atProvider` with secrets redacted.
- `…Ref` fields resolve to the referenced resource's external name (`datasetRef`, `groupRefs`,
  `pathRef`, `vmRef`, `parentRef`); `…SecretRef` fields read a Secret and are re-sent once when
  its `resourceVersion` changes, recorded in `status.appliedSecrets`.
- Field-by-field comparison that understands ZFS properties (`INHERIT`, parsed values), unordered
  lists and sizes; updates send only the fields that differ; a create job's id is recorded on
  the resource before it is awaited and resumed after a restart; a lost create reports
  `CreateIncomplete` rather than creating twice; two singletons on one `ProviderConfig` report
  `Conflict`.
- Metrics under `truenas_operator_` (reconciles, duration, errors by reason, external actions,
  per-resource last reconcile, provider readiness and version, stream errors) beside the
  client's; `/healthz` and `/readyz`; graceful shutdown.
- The Helm chart (`charts/truenas-operator`): CRDs as templates, Deployment, RBAC over the eight
  API groups with `view`/`edit` aggregation; optional `monitoring.serviceMonitor`,
  `monitoring.dashboard` (a Grafana dashboard ConfigMap for the sidecar) and
  `monitoring.prometheusRule` (operator down, box unavailable, resources not Ready, reconcile
  errors, role denied), all off by default; the distroless image; the publish workflow (image on
  every push to master, signed chart and binaries on a release tag).
- `truenas_operator_resources{kind,condition,status}` and
  `truenas_operator_resource_condition{kind,namespace,name,condition}`, read from the
  controllers' caches on every scrape: how many resources of each kind are in each condition
  state, and each resource's conditions as 0/1.
- `docs/operator.md`, `docs/roles.md` (generated: the API key roles each kind needs) and
  `docs/metrics.md`; the live suite (`tests/live.rs`) and the cluster e2e (`tests/e2e.rs`), both
  gated on the environment. All fourteen kinds passed the live suite on a TrueNAS 25.10 VM and
  are `verified` in the coverage table.
- Secret redaction covers a `User` entry's `unixhash`/`smbhash`, an API key's `keyhash` and the
  display passwords inside a `VirtualMachine`'s device list (`*` in an entry pointer stands for
  every array element); `scripts/lint-secrets.py` now asks about `hash` names.
- A secret the update method cannot take (`Dataset.encryption_options`) is reported in the
  `UpToDate` condition when its Secret changes, never sent as an update the box would refuse.
- The `ProviderConfig` tick keeps the shared client instead of closing it under in-flight
  reconciles; a `Dataset` is queried without its child tree (`query_extra` in the overlay).
- The rest of the surface: all 68 remaining kinds are generated (storage and sharing: snapshots,
  scrub, rsync, cloud sync and cloud backup tasks, cloud and keychain credentials, disks, iSCSI,
  NVMe-oF and Fibre Channel; accounts and system: privileges, API keys, two-factor, ACL
  templates, init scripts, NTP, every settings singleton, alert services, reporting exporters,
  Kerberos, ACME DNS authenticators, tunables, certificates, JBOFs, IPMI; network, virt and
  apps), and `App` is hand-written: a name, a compose file compared parsed, and a wanted state
  reached with `app.start`/`app.stop`.
- Observe-only kinds: `Interface`, `StaticRoute` and `NetworkSettings` admit
  `managementPolicies: [Observe]` alone (the CRD enum says so) and a write is refused with
  `Synced=False/ObserveOnly`; a change there can cut the operator off from the box.
- After-update hooks: `SystemGeneralSettings` is followed by `system.general.ui_restart`; a
  failed hook reports `Synced=False/HookFailed` and the update is not repeated.
- A write result's secrets are entry secrets: the plaintext key `api_key.create` answers with
  is redacted from `status.atProvider`. The mail password, UPS monitor password, Kerberos
  keytab and the FTP/SFTP/WebDAV/MEGA cloud-credential passwords are listed as secrets; the
  lint asks about `pwd` and a bare `pass`.
- Lessons from the live suite on a real box: the client asks for `legacy_jobs: true` (otherwise a
  job method blocks and answers with the result, and the id a restarted operator resumes from is
  never seen); a delete that answers `null` is a success, absence is the `ENOENT`-style error;
  an unordered list of objects matches on the desired fields, so a portal listener's box-added
  `port` is not drift; `update_full` in the overlay (`MailSettings`, `UpsSettings`,
  `AlertService`) sends the whole `forProvider` because those update methods validate every
  required field each time; a `Snapshot` ignores the box's `dataset@name` name and the cloud
  tasks compare `credentials` by id; a certificate's `san` matches with or without its `DNS:`
  prefix (`normalized:san`) and an extent's `filesize` as a size. 67 of the 82 kinds are
  `verified` in the coverage table; the 15 that stay `implemented` say why in the README.
- From the whole-branch review: an observe-only kind's CRD defaults `managementPolicies` to
  `["Observe"]` (a default outside the enum makes the CRD itself invalid) and its resources are
  orphaned on deletion whatever the policies say; an `App`'s compose is compared as the box's
  YAML 1.1 reader parses it (a plain `yes`, `53:53` or `0755` is a boolean or a number, a quoted
  `"53:53"` is text, anchors and `<<` merge), so neither is drift and the app is not redeployed
  every poll; `format: date-time` body fields (`ApiKey.expires_at`) compare as
  instants across the RFC 3339 and `{"$date": ms}` encodings (`normalized:datetime`, inferred);
  an unordered list matches its most specific desired items first; the UI restart hook uses the
  API's default delay so its reply arrives before the UI goes down.
- `truenasctl export`: every managed object of the box as YAML, secrets redacted, one file per
  object under `<plural>/`, with the system's own objects, democratic-csi's and snapshots left
  out unless `--include-system`, `--include-csi` or `--include-snapshots` ask; stale files
  pruned. `truenasctl import`: an export becomes manifests that adopt by external name with
  `managementPolicies: [Observe]`, `…Ref`s for fields naming other exported objects,
  `…SecretRef`s into one stub Secret, bodies checked against the API document first
  (`MethodSpec::validate_param` in `truenas-api`; the `import` feature of `truenas-operator`).
- From the whole-branch review: an `App` exports as its summary unless `--include-app-compose`
  asks for the compose (its environment may hold secrets), and the import builds the
  hand-written kinds' own `forProvider` (`SystemService.running` from the state, an `App`'s
  compose written back with YAML 1.1 scalars quoted); ZFS properties flatten to the API's
  spelling (`OFF`, `128K`, `16K`) rather than the parsed value; `--out` must be empty or a
  previous export before anything is pruned; collision suffixes are stable and stay within 63
  characters; a key that cannot read datasets is reported like any other; management policies
  are typed end to end; `export` has its own error type.
- From the live round trip: a query that takes one `{query-filters, query-options}` object
  (`ipmi.lan.query`) is called that way (`QUERY_OBJECT`, read off the API document); a kind may
  list with other options than it reads one object (`list_extra`: a dataset list is flat, a
  single dataset is read without its children); an entry's nested referenced object (a user's
  `group`, the general settings' `ui_certificate`, private key included) is exported as its id;
  the `{"$set": [...]}` encoding becomes a list on import; an object an observe-only kind's CRD
  cannot describe (a physical interface) is skipped with the reason.
- A closed empty object inside a union (`EmptyDict`, the "nothing configured" member of
  `MailSettings.oauth`) no longer makes the merged schema opaque, so the OAuth secret fields
  keep their `…SecretRef` siblings.
- A delete that takes one boolean (`iscsi.extent.delete`'s `remove`) is a boolean
  `spec.deleteOptions`; `External::at_provider` lets a kind keep less than the whole entry in
  status; the reference-kind watches are generated with `RefKind`.

[Unreleased]: https://github.com/vcc-sh/truenas-operator/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/vcc-sh/truenas-operator/releases/tag/v0.1.0
