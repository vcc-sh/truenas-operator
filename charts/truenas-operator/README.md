# truenas-operator

Manage a TrueNAS system from Kubernetes. Datasets, snapshot and replication tasks, SMB and NFS
shares and their settings, users and groups, cron tasks, virtual machines and their devices,
SSH settings and services are custom resources, applied with `kubectl` or a GitOps tool and
kept in line with the box by an operator that reports drift. An existing box is adopted as-is:
nothing changes until you widen a resource's management policy, and nothing on the box is
deleted unless a resource asks for it (`deletionPolicy: Delete`; data-bearing kinds also need
`deleteOptions`).

- Source and README: <https://github.com/vcc-sh/truenas-operator>
- Operator guide: <https://github.com/vcc-sh/truenas-operator/blob/master/docs/operator.md>
- Which API key roles each kind needs: <https://github.com/vcc-sh/truenas-operator/blob/master/docs/roles.md>
- Metrics: <https://github.com/vcc-sh/truenas-operator/blob/master/docs/metrics.md>

Unofficial. Not affiliated with or endorsed by iXsystems, Inc. "TrueNAS" is a trademark of
iXsystems, Inc.

## Install

Requires TrueNAS 25.10 (the operator pins API version v25.10.5) and an API key.

```sh
helm install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  --namespace truenas-system --create-namespace --version 0.1.0
```

Then connect a box with a Secret and a `ProviderConfig`:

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
  username: admin
  insecureSkipVerify: true           # factory self-signed certificate
  apiKeySecretRef: { name: truenas-box, key: api-key }
```

`kubectl -n truenas-system get providerconfig default` reports `Ready=True` with the TrueNAS
version once the operator reaches the box.

## What the chart installs

The CustomResourceDefinitions (as templates, so upgrades update them), a ServiceAccount,
ClusterRoles and binding, the operator Deployment, and a ClusterIP Service for `/metrics`,
`/healthz` and `/readyz`. Behind flags: a `ServiceMonitor`, a Grafana dashboard ConfigMap and
a `PrometheusRule`.

```sh
helm install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  --namespace truenas-system --create-namespace \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.prometheusRule.enabled=true
```

The `ServiceMonitor` and `PrometheusRule` need the Prometheus Operator CRDs
(kube-prometheus-stack); the dashboard needs a Grafana dashboards sidecar watching for the
`grafana_dashboard` label. Without them the install fails on an unknown kind, or the
ConfigMap sits unused.

## Values

| Key | Default | Description |
|---|---|---|
| `image.repository` | `ghcr.io/vcc-sh/truenas-operator` | Operator image. |
| `image.tag` | `""` | Defaults to `v<appVersion>`, the release matching the chart. `latest` or a short commit sha runs a build from the default branch. |
| `image.pullPolicy` | `IfNotPresent` | |
| `crds.install` | `true` | Install the CRDs as templates. Set to `false` if another release owns them. |
| `pollInterval` | `5m` | How often an in-sync resource is re-checked against the box. |
| `logging.filter` | `info,kube=warn` | `RUST_LOG` filter. |
| `logging.format` | `json` | `json` (one object per line) or `text`. |
| `http.port` | `8080` | Port for `/metrics`, `/healthz` and `/readyz`. |
| `monitoring.serviceMonitor.enabled` | `false` | Create a `ServiceMonitor` (Prometheus Operator). |
| `monitoring.serviceMonitor.interval` | `30s` | Scrape interval. |
| `monitoring.serviceMonitor.labels` | `{}` | Extra labels, for example a Prometheus instance's release selector. |
| `monitoring.dashboard.enabled` | `false` | Create the Grafana dashboard ConfigMap. |
| `monitoring.dashboard.label` | `grafana_dashboard` | Label the Grafana sidecar selects dashboards by. |
| `monitoring.dashboard.labelValue` | `"1"` | A string or a number; rendered as a string. |
| `monitoring.dashboard.annotations` | `{}` | For example the sidecar's folder annotation. |
| `monitoring.prometheusRule.enabled` | `false` | Create the alert rules (operator down, box unavailable, resources not Ready, reconcile errors, role denied). |
| `monitoring.prometheusRule.labels` | `{}` | |
| `replicaCount` | `1` | |
| `podAnnotations` | `{}` | |
| `resources` | 20m CPU, 64Mi memory requested; 256Mi limit | |
| `serviceAccount.create` | `true` | |
| `serviceAccount.name` | `""` | Defaults to the release's full name. |
| `rbac.aggregateToDefaultRoles` | `true` | Fold the operator's kinds into the built-in `view`, `edit` and `admin` ClusterRoles. |
| `podSecurityContext`, `securityContext` | non-root uid 65532, read-only root filesystem, no capabilities, `RuntimeDefault` seccomp | |
| `nodeSelector`, `tolerations`, `affinity` | `{}`, `[]`, `{}` | |

## Verifying the chart

Every chart version is signed by the publish workflow with Sigstore. To verify before
installing:

```sh
cosign verify ghcr.io/vcc-sh/charts/truenas-operator:<version> \
  --certificate-identity-regexp '^https://github.com/vcc-sh/truenas-operator/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## Upgrading

The CRDs are templates, so `helm upgrade` updates them with the operator. The operator,
`truenasctl` and the chart share a version; the image tag follows `appVersion` unless
overridden. Release notes are in the repository's
[CHANGELOG](https://github.com/vcc-sh/truenas-operator/blob/master/CHANGELOG.md).
