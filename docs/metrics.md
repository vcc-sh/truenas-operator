# Metrics

`/metrics` serves one OpenMetrics registry: the operator's families under `truenas_operator_`
and the client's under `truenas_client_` ([`client.md`](client.md#metrics)). Names and labels
are an interface dashboards and alerts match on: add, never rename. No label carries a URL, a
box id, a hostname or a secret.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `truenas_operator_reconciles_total` | counter | `kind`, `outcome` (`ok`, `error`, `paused`) | Reconciles by kind and how they ended. |
| `truenas_operator_reconcile_duration_seconds` | histogram | `kind` | Duration of a reconcile, paused ones included. |
| `truenas_operator_reconcile_errors_total` | counter | `kind`, `reason` | Failed reconciles; `reason` is the error variant in snake_case (`api`, `role`, `provider`, `invalid`, `unresolved_ref`, `unresolved_secret`, `conflict`, `delete_options_required`, `job_pending`, `kube`, `serde`, `finalizer`). |
| `truenas_operator_external_actions_total` | counter | `kind`, `action` (`create`, `update`, `delete`) | Box objects the operator changed. |
| `truenas_operator_resource_last_reconcile_timestamp_seconds` | gauge | `kind`, `namespace`, `name` | Unix time of a resource's last completed reconcile; the series is removed when the resource is deleted. |
| `truenas_operator_provider_ready` | gauge | `namespace`, `name` | 1 when the `ProviderConfig`'s box answered the last check, else 0; removed with the `ProviderConfig`. |
| `truenas_operator_provider_info` | gauge | `namespace`, `name`, `version` | 1 for a reachable provider, carrying the box's `system.version`; absent while unreachable. |
| `truenas_operator_controller_stream_errors_total` | counter | `kind` | Controller watch-stream errors that were not reconcile failures. |
| `truenas_operator_resources` | gauge | `kind`, `condition` (`Ready`, `Synced`, `UpToDate`), `status` (`true`, `false`, `unknown`) | How many resources of each kind are in each condition state, read from the controllers' caches on every scrape. Every combination is present, 0 included. |
| `truenas_operator_resource_condition` | gauge | `kind`, `namespace`, `name`, `condition` | 1 when that resource's condition is True, 0 when False; an Unknown or absent condition is not emitted. |

The chart's `monitoring.serviceMonitor.enabled` creates a `ServiceMonitor` with `honorLabels`,
so the `namespace` label above stays the resource's rather than the pod's.

## Enabling

On a cluster with the Prometheus Operator and a Grafana dashboards sidecar (kube-prometheus-stack
gives you both), the chart installs the ServiceMonitor, the Grafana dashboard and the alert
rules. All three are off by default:

```sh
helm upgrade --install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  --namespace truenas-system --create-namespace \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.dashboard.annotations.grafana_folder=TrueNAS \
  --set monitoring.prometheusRule.enabled=true
```

or in a values file, which also shows the knobs:

```yaml
monitoring:
  serviceMonitor:
    enabled: true
    interval: 30s
    labels: {}               # whatever your Prometheus selects ServiceMonitors by
  dashboard:
    enabled: true            # a ConfigMap for the Grafana sidecar
    label: grafana_dashboard
    labelValue: "1"
    annotations: {}          # for example the sidecar's folder annotation
  prometheusRule:
    enabled: true            # needs the Prometheus Operator CRDs
    labels: {}
```

The ServiceMonitor and PrometheusRule need the Prometheus Operator's `monitoring.coreos.com`
CRDs and a Prometheus that selects them (kube-prometheus-stack selects everything when its
`*SelectorNilUsesHelmValues` settings are false; otherwise put its selector labels under
`labels`). The dashboard ConfigMap needs a Grafana dashboards sidecar watching the label; with
the folder annotation it lands in that folder, without it at Grafana's top level. Argo CD and
Flux users set the same keys in the Application or HelmRelease values.

## Reading them

- A resource that stopped reconciling: its `resource_last_reconcile_timestamp_seconds` stops
  moving while `reconcile_errors_total` for its kind climbs.
- A key without a needed role: `reconcile_errors_total{reason="role"}` and
  `truenas_client_role_rejections_total{method}` name the call; [`roles.md`](roles.md) names
  the role.
- A box down or on the wrong version: `provider_ready` at 0, `provider_info` gone.

## Dashboard

`monitoring.dashboard.enabled` installs a ConfigMap holding the **TrueNAS Operator** dashboard
(uid `truenas-operator`) for the Grafana sidecar to pick up. It has a data source variable and
namespace/pod variables (the operator's own namespace and pod), and four rows. The operator
works in waves, every resource once per poll interval and little in between, so the panels
show bar groups with flat lines between them; that is the healthy shape.

- **Box API**: calls to the box over the range, role rejections, failed calls, reconnects,
  p95 latency and calls in flight, then calls and failures per method and the latency
  percentiles. The series are the client's (`truenas_client_*`, [`client.md`](client.md#metrics)).
- **Reconciles**: reconciles by outcome, box changes (creates, updates, deletes), watch-stream
  errors and the p95 duration; then by kind, with errors by kind and reason.
- **Resources**: how many resources are managed, Ready, not Ready and Unknown, the provider's
  readiness and TrueNAS version, Ready counts per kind, a table of the resources that are not
  Ready, and the age of the oldest reconcile per kind (a climbing line is a resource no longer
  being reconciled).
- **Pod**: CPU, memory, network and restarts of the operator container, from the kubelet's
  cAdvisor and kube-state-metrics series kube-prometheus-stack scrapes.

## Alerts

`monitoring.prometheusRule.enabled` installs one rule group, `truenas-operator`:

| Alert | Fires when | What it means |
|---|---|---|
| `TruenasOperatorDown` | no successful scrape for 5 minutes (`up == 0` or no `up` series at all) | The pod is down or not Ready, or no Prometheus selects the ServiceMonitor. |
| `TruenasOperatorProviderUnavailable` | `provider_ready == 0` for 10 minutes | The box behind that `ProviderConfig` is not answering; its resources are not reconciled. |
| `TruenasOperatorResourcesNotReady` | a kind has `Ready=False` resources for 30 minutes | Something is wrong on the box or in the specs; the dashboard table and `kubectl describe` say what. |
| `TruenasOperatorReconcileErrors` | a kind's reconciles keep failing for 15 minutes | Persistent errors of one reason; the reason label says which. |
| `TruenasOperatorRoleDenied` | the box keeps refusing a method for a missing role for 15 minutes | The API key's user lacks a role the operator needs; [`roles.md`](roles.md) names it. |

Thresholds are defaults; edit the rendered PrometheusRule or disable the group and write your
own against the same series.
