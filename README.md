# truenas-operator

[![CI](https://github.com/vcc-sh/truenas-operator/actions/workflows/ci.yml/badge.svg)](https://github.com/vcc-sh/truenas-operator/actions/workflows/ci.yml)
[![License](https://img.shields.io/github/license/vcc-sh/truenas-operator)](LICENSE)

**Manage a TrueNAS system from Kubernetes.** Datasets, snapshot and replication tasks, shares,
users, cron tasks, services and their settings become custom resources: declared in YAML,
reviewed in pull requests, applied with `kubectl` or Argo CD or Flux, and kept in line with the
box by an operator that notices drift. Actions that are not state (a scrub, a replication run)
are the CLI's job, so a cron job or an agent outside TrueNAS can trigger them.

**Status: pre-alpha, no release yet.** The project is built in milestones, in the open.
Milestone 1 is done: `truenas-api` carries types and one operation per method for the whole
API, generated from the middleware's own dump, with secret-valued fields typed so they cannot be
printed; [`docs/coverage.md`](docs/coverage.md) lists every API service, which resource kind
covers it, and how far along it is. That table is the honest status of the project at any
moment. Milestone 2 is done: the client speaks the box's JSON-RPC over one WebSocket, logs in
with an API key, follows jobs, reconnects with backoff and exports metrics
([`docs/client.md`](docs/client.md)); `truenasctl` puts it in a shell, checking every call
against the API document before sending it ([`docs/truenasctl.md`](docs/truenasctl.md)).
Milestone 3 is done: the operator reconciles the first fourteen kinds (datasets, snapshot and
replication tasks, SMB and NFS shares and settings, users, groups, cron tasks, SSH settings,
services, virtual machines and their devices) with Crossplane's management and deletion
policies, references between resources, write-only secrets and a Helm chart
([`docs/operator.md`](docs/operator.md), [`docs/roles.md`](docs/roles.md),
[`docs/metrics.md`](docs/metrics.md)); all fourteen are verified against a TrueNAS 25.10 VM.
Milestone 4 is done: the whole surface, 82 kinds, reconciles; 67 are verified against the VM
and 15 are implemented but not exercised there (failover, Fibre Channel, KMIP, TrueCommand,
JBOFs, IPMI, directory services, Kerberos keytabs, VMware snapshots, cloud backup, disks, UPS
with no driver, a registry with no credentials, TrueNAS Connect). Milestone 5 is done: an
existing box is adopted with `truenasctl export` and `truenasctl import`, which write resources
that observe before they manage. The first release follows milestone 6.

Built the way [unifi-operator](https://github.com/vcc-sh/unifi-operator) is: a generated API
crate, a CLI with export and import, and a kube-rs operator following Crossplane's resource
conventions, with `deletionPolicy: Orphan` as the default so nothing on the box is removed
unless a resource asks for it.

Targets the versioned JSON-RPC 2.0 API introduced in TrueNAS 25.04; the first pinned version is
v25.10.5.

Unofficial. Not affiliated with or endorsed by iXsystems, Inc. "TrueNAS" is a trademark of
iXsystems, Inc.

## Repository

| Path | What |
|---|---|
| `crates/truenas-api` | Generated types and operations over a hand-written JSON-RPC transport |
| `crates/truenasctl` | The CLI: `info`, `call` with offline parameter checks and job waiting, `jobs` |
| `crates/truenas-mock` | A mock box for the tests (not published) |
| `crates/truenas-operator` | The operator: generated kinds from `kinds.toml`, the reconciler, `crds` and `run` |
| `charts/truenas-operator` | The Helm chart: CRDs, Deployment, RBAC, optional ServiceMonitor |
| `docs/client.md` | How the client behaves: calls, jobs, reconnecting, metrics |
| `docs/truenasctl.md` | The CLI guide, exit codes, the `--roles` workflow |
| `docs/coverage.md` | The resource surface and its status (generated) |
| `docs/operator.md` | Resources, policies, references, secrets, deletion, annotations |
| `docs/roles.md` | The API key roles each kind needs (generated) |
| `docs/metrics.md` | The operator's metrics |

See `AGENTS.md` for how to work in the repository.

## License

Apache-2.0.
