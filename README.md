# truenas-operator

[![CI](https://github.com/vcc-sh/truenas-operator/actions/workflows/ci.yml/badge.svg)](https://github.com/vcc-sh/truenas-operator/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/vcc-sh/truenas-operator?sort=semver)](https://github.com/vcc-sh/truenas-operator/releases/latest)
[![Artifact Hub](https://img.shields.io/endpoint?url=https://artifacthub.io/badge/repository/truenas-operator)](https://artifacthub.io/packages/helm/truenas-operator/truenas-operator)
[![Docs](https://img.shields.io/badge/docs-vcc--sh.github.io-blue)](https://vcc-sh.github.io/truenas-operator/)
[![License](https://img.shields.io/github/license/vcc-sh/truenas-operator)](LICENSE)

**Manage a TrueNAS system from Kubernetes.** Datasets, snapshot and replication tasks, shares,
users, cron tasks, services and their settings become custom resources: declared in YAML,
reviewed in pull requests, applied with `kubectl` or Argo CD or Flux, and kept in line with the
box by an operator that notices drift. Actions that are not state (a scrub, a replication run)
are the CLI's job, so a cron job or an agent outside TrueNAS can trigger them.

**Status: 0.1.0 released.** All 82 kinds reconcile; 67 are verified against a TrueNAS 25.10 VM and
15 are implemented but not exercised there (failover, Fibre Channel, KMIP, TrueCommand, JBOFs,
IPMI, directory services, Kerberos keytabs, VMware snapshots, cloud backup, disks, UPS with no
driver, a registry with no credentials, TrueNAS Connect). An existing box is adopted with
`truenasctl export` and `truenasctl import`, which write resources that observe before they
manage, and `truenasctl diff` shows what the operator would do with a directory of resources (and,
against a git ref, what the removals would destroy) before the pull request.
[`docs/coverage.md`](docs/coverage.md) is the honest status of every kind at any moment.

A Dataset and an SmbShare applied from two short manifests, both reported Ready, the dataset
and the share showing up in the TrueNAS UI, then removed again from the same YAML:

![Terminal applying a Dataset and an SmbShare; both go Ready, the dataset and share appear in the TrueNAS UI, then kubectl delete removes them again](docs/demo.gif)

**Documentation: <https://vcc-sh.github.io/truenas-operator/>**: getting started, architecture,
examples, secrets, operating, the CRD reference and JSON schemas for editors.

```sh
helm install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  --namespace truenas-system --create-namespace --version 0.1.0
```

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
| `crates/truenasctl` | The CLI: `info`, `call` with offline parameter checks and job waiting, `jobs`, `export`/`import`, and `diff`, the operator's next step for every resource before the PR |
| `crates/truenas-mock` | A mock box for the tests (not published) |
| `crates/truenas-operator` | The operator: generated kinds from `kinds.toml`, the reconciler, `crds` and `run` |
| `charts/truenas-operator` | The Helm chart: CRDs, Deployment, RBAC, optional ServiceMonitor |
| `docs/` | The documentation site's pages (mkdocs); `coverage.md` and `roles.md` are generated |

See `AGENTS.md` for how to work in the repository.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Copyright The vcc.sh Authors. Contributions are accepted under the same licence, as its section 5
provides; contributors keep the copyright in what they write.
