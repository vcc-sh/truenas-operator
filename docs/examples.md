# Examples

One worked manifest per group, building up a small box: a dataset, the snapshot task and
replication that protect it, the SMB share on it and the user who reads it, a cron task, SSH
settings, a service and a custom app. The field names are the TrueNAS API's own (`snake_case`,
as the API document has them); the enum values are the API's too.

Names are RFC 5737 placeholders. All resources are in `truenas-system` and use the
`ProviderConfig` called `default`; both can be changed with `metadata.namespace` and
`spec.providerConfigRef`.

## storage: Dataset

A dataset with its ZFS properties. Only the properties you write are compared; `atime: "OFF"`
is quoted because YAML would otherwise read it as a boolean. `parentRef` is the alternative to
spelling the parent's path in `name`.

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: Dataset
metadata:
  name: media
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  deletionPolicy: Orphan
  forProvider:
    name: tank/media
    compression: ZSTD
    atime: "OFF"
    recordsize: 1M
    comments: Movies and shows
```

A dataset that may be destroyed with its resource says so twice: the policy and the delete's own
options. Without `deleteOptions` the resource stays `Terminating` with
`Synced=False/DeleteOptionsRequired` and the dataset stays.

```yaml
spec:
  managementPolicies: ["*"]
  deletionPolicy: Delete
  deleteOptions: { recursive: true, force: false }
```

An encrypted dataset takes its passphrase from a Secret. Encryption is set at create only, so a
later change of the Secret is reported, not applied.

```yaml
  forProvider:
    name: tank/vault
    encryption: true
    inherit_encryption: false
    encryption_options:
      algorithm: AES-256-GCM
      passphraseSecretRef: { name: truenas-secrets, key: datasets-vault-passphrase }
```

## storage: SnapshotTask and ReplicationTask

The task references the dataset by resource name; the operator resolves it to `tank/media` and
waits (`Ready=False/ReferenceNotReady`) if the dataset has no external name yet. `schedule` is
cron, field by field.

```yaml
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: SnapshotTask
metadata:
  name: media-daily
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    datasetRef: { name: media }
    recursive: true
    lifetime_value: 2
    lifetime_unit: WEEK
    naming_schema: auto-%Y-%m-%d_%H-%M
    schedule: { minute: "0", hour: "3", dom: "*", month: "*", dow: "*" }
    enabled: true
---
apiVersion: storage.truenas.vcc.sh/v1alpha1
kind: ReplicationTask
metadata:
  name: media-to-backup
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: media to backup
    direction: PUSH
    transport: LOCAL
    sourceDatasetRefs: [{ name: media }]
    targetDatasetRef: { name: backup-media }
    periodicSnapshotTaskRefs: [{ name: media-daily }]
    recursive: true
    auto: true
    retention_policy: SOURCE
```

## sharing: SmbShare

`pathRef` is the dataset's mountpoint; `path` spelled out works as well.

```yaml
apiVersion: sharing.truenas.vcc.sh/v1alpha1
kind: SmbShare
metadata:
  name: media
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: media
    pathRef: { name: media }
    comment: Movies and shows
    browsable: true
    readonly: true
    enabled: true
```

The `SmbSettings` singleton (one per box, named after its kind by convention) and the
`SystemService` that must be running are separate resources; see below.

## accounts: Group and User

The user's primary group is a reference; so is the list of auxiliary groups. The password is a
Secret, never a field.

```yaml
apiVersion: accounts.truenas.vcc.sh/v1alpha1
kind: Group
metadata:
  name: media
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: media
    gid: 3000
---
apiVersion: accounts.truenas.vcc.sh/v1alpha1
kind: User
metadata:
  name: alice
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    username: alice
    full_name: Alice Example
    uid: 3001
    groupRef: { name: media }
    groupRefs: [{ name: media }]
    shell: /usr/sbin/nologin
    smb: true
    passwordSecretRef: { name: truenas-secrets, key: users-alice-password }
```

## system: CronTask, SshSettings, SystemService

```yaml
apiVersion: system.truenas.vcc.sh/v1alpha1
kind: CronTask
metadata:
  name: scrub-report
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    description: Mail the pool status
    user: root
    command: zpool status -x | mail -s "zpool status" root
    schedule: { minute: "30", hour: "6", dom: "*", month: "*", dow: "1" }
    stdout: false
    stderr: true
    enabled: true
---
apiVersion: system.truenas.vcc.sh/v1alpha1
kind: SshSettings
metadata:
  name: sshsettings
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    tcpport: 22
    passwordauth: false
    tcpfwd: false
---
apiVersion: system.truenas.vcc.sh/v1alpha1
kind: SystemService
metadata:
  name: ssh
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  forProvider:
    service: ssh
    enable: true
    running: true
```

A settings singleton describes the one object the box has: it is always adopted, never created,
and deleting the resource leaves the settings as they are. `SystemService` is the same for a
service: `enable` is the boot setting, `running` is enforced with a start or stop when the
observed state disagrees.

## apps: App

A custom (compose-defined) application. The compose is compared parsed, so formatting is not
drift. `state: RUNNING` is met by a deploying app, and a crashed app is restarted. Deleting one
is data-bearing: `deleteOptions` says what goes with it.

```yaml
apiVersion: apps.truenas.vcc.sh/v1alpha1
kind: App
metadata:
  name: whoami
  namespace: truenas-system
spec:
  managementPolicies: ["*"]
  deletionPolicy: Delete
  deleteOptions: { remove_images: true, remove_ix_volumes: false }
  forProvider:
    name: whoami
    state: RUNNING
    compose: |
      services:
        whoami:
          image: traefik/whoami:v1.10
          ports:
            - "8081:80"
```

Quote port mappings and anything else YAML 1.1 would read as a number or boolean (`"53:53"`,
`"yes"`), as the box parses the compose with a YAML 1.1 reader.

## A GitOps layout

One directory per box, one file per kind, secrets sealed next to them:

```text
truenas/
├── nas1/
│   ├── providerconfig.yaml
│   ├── secrets.sealed.yaml
│   ├── datasets.yaml
│   ├── snapshottasks.yaml
│   ├── replicationtasks.yaml
│   ├── smbshares.yaml
│   ├── users.yaml
│   ├── groups.yaml
│   ├── crontasks.yaml
│   ├── sshsettings.yaml
│   └── systemservices.yaml
└── kustomization.yaml
```

That is the layout `truenasctl import` writes, so an adopted box and a hand-written one look
the same. Argo CD or Flux applies the directory; `kubectl get truenas -n truenas-system` shows
whether the box agrees with git. Resources that reference each other may be applied in any
order: a dependent waits for its reference and is woken when it is ready.
