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

The chart's `monitoring.serviceMonitor.enabled` creates a `ServiceMonitor` with `honorLabels`,
so the `namespace` label above stays the resource's rather than the pod's.

## Reading them

- A resource that stopped reconciling: its `resource_last_reconcile_timestamp_seconds` stops
  moving while `reconcile_errors_total` for its kind climbs.
- A key without a needed role: `reconcile_errors_total{reason="role"}` and
  `truenas_client_role_rejections_total{method}` name the call; [`roles.md`](roles.md) names
  the role.
- A box down or on the wrong version: `provider_ready` at 0, `provider_info` gone.
