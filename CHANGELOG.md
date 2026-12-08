# Changelog

All notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The operator, `truenasctl` and the Helm chart share
one version.

## [Unreleased]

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
  API groups with `view`/`edit` aggregation, optional ServiceMonitor; the distroless image; the
  publish workflow (image on every push to master, signed chart and binaries on a release tag).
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
