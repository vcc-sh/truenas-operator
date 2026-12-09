# Getting started

Four steps: install the operator, give it a box, adopt one dataset, then bring in the rest of
the box with `truenasctl`. Nothing on the box changes until step 3 says so.

## 1. Install the operator

=== "From the chart registry"

    Release tags publish the chart to GHCR as an OCI artifact, signed with Sigstore:

    ```sh
    helm install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
      --namespace truenas-system --create-namespace --version 0.1.0
    ```

    The chart's `appVersion` is the image tag, so no tag override is needed; `--version`
    pins the release (leave it off for the latest).

=== "From the repository"

    ```sh
    git clone https://github.com/vcc-sh/truenas-operator
    cd truenas-operator
    helm install truenas-operator charts/truenas-operator \
      --namespace truenas-system --create-namespace
    ```

    The chart defaults `image.tag` to `v<appVersion>`, the matching release; set it to `latest`
    or a short commit sha to run a build from the default branch.

=== "Without Helm"

    Every release carries an `install.yaml`: the namespace, the CRDs, RBAC and the Deployment as
    the chart renders them with its defaults.

    ```sh
    kubectl apply -f https://github.com/vcc-sh/truenas-operator/releases/latest/download/install.yaml
    ```

The chart installs the CRDs as templates (so upgrades update them), a ServiceAccount, a
ClusterRole limited to the operator's own API groups plus `get` on Secrets, and a Deployment
running as a non-root distroless image with a read-only root filesystem. Everything is in
`values.yaml`; the defaults are sensible for one box.

```sh
kubectl -n truenas-system get pods
kubectl api-resources --categories=truenas
```

The pod is Ready once every controller is running. Its metrics are a port-forward away
(`kubectl -n truenas-system port-forward svc/truenas-operator 8080`, then
`curl localhost:8080/metrics`).

On a cluster with the Prometheus Operator and a Grafana dashboards sidecar (kube-prometheus-stack
gives you both), the chart can also install a ServiceMonitor, the Grafana dashboard and the
alert rules. All three are off by default; turn them on at install time:

```sh
helm upgrade --install truenas-operator oci://ghcr.io/vcc-sh/charts/truenas-operator \
  --namespace truenas-system \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.dashboard.annotations.grafana_folder=TrueNAS \
  --set monitoring.prometheusRule.enabled=true
```

The ServiceMonitor and PrometheusRule need the `monitoring.coreos.com` CRDs; the dashboard
needs a sidecar watching for the `grafana_dashboard` label (the folder annotation is optional,
without it the dashboard lands at Grafana's top level). [Metrics](metrics.md) lists every
series, what the dashboard shows and what each alert means.

## 2. Connect a box

### Create an API key

Since TrueNAS 25.04 an API key is bound to a user and carries that user's roles, and the box
attributes every change made with it to that user. Make a user for the operator rather than
reusing the admin account:

1. In the TrueNAS UI open **Credentials → Users → Add**. Name it for the operator
   (`k8s-operator`), give it no shell and no home directory, and tick nothing under SMB.
2. Under **Roles** pick what the key may do. For this walkthrough `DATASET_READ` is enough; add
   `DATASET_WRITE` before step 3 widens the policy. The [roles](roles.md) page lists the role
   behind every call the operator makes per kind, and two ready-made sets: an observe-only key
   and a key for everything. (`READONLY_ADMIN` lets the `ProviderConfig` report the hostname;
   without it everything still works.)
3. Open the user's row, **API Keys → Add**, name the key after the cluster that will hold it,
   and copy it. It is shown once.

Check it from a machine that can reach the box before it goes anywhere near the cluster:

```sh
TRUENAS_URL=https://192.0.2.10 TRUENAS_USER=k8s-operator \
  TRUENAS_API_KEY_FILE=/path/to/key truenasctl info --insecure
```

```json
{ "version": "TrueNAS-25.10.5", "hostname": "nas.example.test", "api": "v25.10.5",
  "username": "k8s-operator", "roles": ["DATASET_READ"] }
```

One key per cluster makes rotation and revocation a matter of deleting the right one. Rotation
is a new key in the Secret; the operator picks it up at the next reconcile without a restart.

### Reachability and TLS

The operator opens one WebSocket to the box's web port from inside the cluster, so the pods'
network must be allowed to reach the box on 443 (or 80 for a box without TLS). The factory
certificate is self-signed: set `insecureSkipVerify: true` to start, or give the box a real
certificate (a `Certificate` resource with an ACME authenticator can do that later) and drop
the flag. A private CA goes in `caBundle`.

### Create the ProviderConfig

Put the key in a Secret and point a `ProviderConfig` at it:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: truenas-box
  namespace: truenas-system
stringData:
  api-key: "<the key>"
---
apiVersion: truenas.vcc.sh/v1alpha1
kind: ProviderConfig
metadata:
  name: default
  namespace: truenas-system
spec:
  url: https://192.0.2.10
  username: k8s-operator            # the user the key belongs to
  apiKeySecretRef: { name: truenas-box, key: api-key }
  insecureSkipVerify: true           # factory self-signed certificate
  # caBundle: |                      # or: extra PEM roots for a private CA
```

A plain Secret is fine to start; [Secrets](secrets.md) shows the same thing with Sealed Secrets,
External Secrets Operator and SOPS for when it goes into git.

```sh
kubectl apply -f providerconfig.yaml
kubectl -n truenas-system get providerconfig default
```

`Ready=True` with the TrueNAS version in the message means the operator reached the box. A
resource whose `providerConfigRef` is omitted uses the one named `default` in its own namespace.
A box on another TrueNAS version is `Ready=False/ApiVersionUnsupported` and nothing is
reconciled against it.

## 3. Adopt a dataset

Start with something that exists and that you only want to watch. Pick a dataset on the box,
say `tank/media`, and declare it with `managementPolicies: [Observe]`:

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
metadata:
  name: media
  namespace: truenas-system
spec:
  managementPolicies: [Observe]
  forProvider:
    name: tank/media
    compression: ZSTD
```

```sh
kubectl apply -f media.yaml
kubectl -n truenas-system get dataset media -o wide
```

Within seconds the resource has `Ready=True`, `Synced=True`, `status.externalName: tank/media`
(the operator found the dataset by its name and adopted it) and `status.atProvider` holding the
dataset as the box reports it. `UpToDate` says whether `forProvider` matches: `True/InSync` if
the dataset really is ZSTD, otherwise `False/UpdateNotAllowed` with `/compression` in the
message. Only the fields you wrote are compared, so a two-line `forProvider` is a complete,
valid resource.

Nothing has been written. Now let it manage:

```yaml
spec:
  managementPolicies: ["*"]
```

With the key's `DATASET_WRITE` role in place, a differing compression is written back on the
next reconcile and `UpToDate` turns `True`. Change it in the UI and wait for the next poll (five
minutes by default): `UpToDate` flips to `False/Drift`, the operator writes it back, and the
condition returns to `True`. `["Observe", "Update"]` keeps the dataset in step but never
creates or deletes one; `["Observe"]` only reports. This is the dial you turn per object.

Delete the resource and the dataset stays: `deletionPolicy` defaults to `Orphan`. A dataset is
data-bearing, so even `deletionPolicy: Delete` does nothing until `spec.deleteOptions`
(`recursive`, `force`) says what the delete may destroy.

## 4. Adopt the whole box

A real box has shares, users, tasks and a dozen settings pages. Rather than retype them, export
and import:

```sh
export TRUENAS_URL=https://192.0.2.10 TRUENAS_USER=k8s-operator
export TRUENAS_API_KEY_FILE=/path/to/key TRUENAS_INSECURE=1
truenasctl export --out ./export
truenasctl import ./export --namespace truenas-system --out ./manifests
```

The export is one YAML file per object, the box's own view of it, secrets redacted. The import
is one manifest file per kind, every resource carrying the box's id in its
`truenas.vcc.sh/external-name` annotation and `managementPolicies: [Observe]`. Fields that named
other exported objects are now `…Ref` fields naming those resources; write-only fields are
`…SecretRef`s into one stub Secret written to `manifests/secrets.yaml`, to fill and seal.

```sh
kubectl apply -f ./manifests
kubectl get truenas -n truenas-system
```

Nothing on the box changes. Every resource reports whether the box matches it (it does, you
just exported it). From here:

1. Commit `manifests/` to a repository and let Argo CD, Flux or a pipeline apply it.
2. Pick an object, widen its policies to `["Observe", "Update"]`, and make your next change to
   it in git instead of the UI.
3. Repeat until the box is managed, or stop wherever observe-only is enough.

The [truenasctl](truenasctl.md) page covers the export layout, what is left out by default
(the system's own users and datasets, democratic-csi's volumes, snapshots), re-exporting to see
drift as a diff, and what `import` does with secrets.

## Editor support

Before writing manifests by hand, wire the schemas into your editor: completion for every field
and enum value, the API document's own descriptions on hover, and a red underline for a
misspelt key. It takes one setting; see [Schemas and editor support](schemas.md).

```yaml
# yaml-language-server: $schema=https://vcc-sh.github.io/truenas-operator/schemas/storage.truenas.vcc.sh/dataset_v1alpha1.json
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
```

With the CRDs installed, `kubectl explain dataset.spec.forProvider` gives the same text at the
terminal.
