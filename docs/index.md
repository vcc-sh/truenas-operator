# truenas-operator

**Manage a TrueNAS system from Kubernetes.** Datasets, snapshot and replication tasks, SMB, NFS,
iSCSI and NVMe-oF shares, users and groups, cron tasks, certificates, services and every
settings page become custom resources: declared in YAML, reviewed in pull requests, applied with
`kubectl` or a GitOps tool such as Argo CD or Flux, and kept in line with the box by an operator
that notices drift. An existing box is adopted as it is with `truenasctl`, without changing
anything on it.

Unofficial. Not affiliated with or endorsed by iXsystems, Inc. "TrueNAS" is a trademark of
iXsystems, Inc.

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
metadata:
  name: media
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: tank/media
    compression: ZSTD
    atime: "OFF"
    recordsize: 1M
    comments: Movies and shows
```

## Why

A NAS is configured by clicking. That works until you want to know *what changed last Tuesday*,
review a share's permissions before they go live, rebuild a box after a failed upgrade, or keep
two boxes in step. Those are the problems Kubernetes and GitOps already solve for everything
else in a cluster: a declared desired state in git, a controller that notices drift, a status
that says whether reality matches.

- **Review before apply.** A new share is a merge request. The reviewer sees the exact path,
  the options, and the dataset it sits on before anything touches the box.
- **Drift is a condition, not a surprise.** Every resource carries an `UpToDate` condition
  naming the fields that differ. Someone changed a dataset's compression in the UI?
  `kubectl get truenas` tells you, and the operator either reports it or puts it back,
  depending on the policy you chose for that object.
- **Adopt, do not rebuild.** `truenasctl export` writes what the box has today; `truenasctl
  import` turns it into resources that *observe only*. The first apply changes nothing. You widen
  the management policies one object at a time, when you are ready.
- **Nothing is deleted by accident.** Deleting a resource orphans the box object unless the
  resource said otherwise, and a data-bearing kind (a dataset, a snapshot, an iSCSI extent) also
  needs the delete's own options spelled out before the operator will remove it.
- **Secrets stay secrets.** Passwords, encryption keys and cloud credentials live in Kubernetes
  Secrets (sealed, external or SOPS-encrypted, your choice) and are read at reconcile time.
  They never appear in a resource, a status, a log line or an export.
- **Generated from the source of truth.** The types, the CRD schemas and the field
  documentation in `kubectl explain` and in your editor all come from the TrueNAS middleware's
  own API document for one pinned version. A new TrueNAS release is a one-file change.

## What is in the box

| Component | What it does |
|---|---|
| **truenas-operator** | 83 CRDs (`ProviderConfig` plus 82 managed kinds across the `storage`, `sharing`, `accounts`, `system`, `network`, `virt` and `apps` groups) and their controllers, following [Crossplane](https://www.crossplane.io/) managed-resource conventions: `forProvider`, `managementPolicies`, `deletionPolicy`, `status.atProvider`, external names. Runs on any cluster; Crossplane is not required. |
| **truenasctl** | Command-line companion: `export` a box to a directory of YAML, `import` that export as custom resources, `call` any API method with the parameters checked first, `jobs`, `info`. |
| **truenas-api** | Rust client speaking the box's JSON-RPC 2.0 over one WebSocket, with types and one operation per method generated from the API document, jobs, reconnects and metrics. Usable on its own. |
| **Helm chart** | CRDs, RBAC (aggregated into `view`/`edit`/`admin`), hardened Deployment, optional ServiceMonitor. Signed, on GHCR. |

## Where to go next

<div class="grid cards" markdown>

- **[Getting started](getting-started.md)**: install the chart, connect a box, adopt a first
  dataset, then the whole box.
- **[Architecture](architecture.md)**: how a resource becomes an API call, with diagrams of the
  components and the reconcile loop.
- **[truenasctl](truenasctl.md)**: export, import, `call`, and the git workflow around them.
- **[Secrets](secrets.md)**: the API key and the configuration's own secrets with Sealed
  Secrets, External Secrets Operator or SOPS.
- **[Examples](examples.md)**: one worked manifest per group, and a GitOps repository layout.
- **[Operating](operating.md)**: conditions, policies, annotations, logs, troubleshooting.
- **[Coverage](coverage.md)** and **[API key roles](roles.md)**: every kind, its status, and the
  roles its key needs.
- **[Schemas and editor support](schemas.md)** and the **[CRD reference](reference.md)**.

</div>

## Requirements

- A box running **TrueNAS 25.10**: the operator speaks the versioned API at `/api/v25.10.5` and
  nothing else. A box without that version is reported, not reconciled.
- An **API key** bound to a user whose roles cover what the operator will do. An observe-only
  deployment needs read roles only; [roles](roles.md) lists both sets.
- A Kubernetes cluster and Helm 3.

## Status

Pre-1.0. All 82 kinds reconcile; 67 are verified against a TrueNAS 25.10 VM and 15 are
implemented but not exercised there (hardware or services a VM does not have: failover, Fibre
Channel, JBOFs, IPMI, UPS, KMIP, TrueCommand, TrueNAS Connect, directory services, Kerberos
keytabs, VMware snapshots, cloud backup, disks, a registry with credentials). The
[coverage table](coverage.md) is the honest status at any moment. Resource shapes follow the API
document and may change when it does.
