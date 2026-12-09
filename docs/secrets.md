# Secrets

Two kinds of secret are involved: the **API key** the operator uses to reach the box, and the
**secrets inside the configuration itself**: user passwords, dataset encryption keys and
passphrases, replication encryption keys, cloud credentials, iSCSI CHAP secrets, SNMP and mail
passwords, certificate private keys. Both live in ordinary Kubernetes Secrets, so any tool that
produces a Secret from an encrypted or external source works unchanged. This page shows the
three common ones.

## What the operator does with them

- The `ProviderConfig` names a Secret and key for the API key. The operator reads it when it
  opens the connection and again whenever the Secret's `resourceVersion` changes, so a rotated
  key is picked up without a restart.
- Every secret-valued field of an API body has a `…SecretRef {name, key}` sibling in
  `forProvider` (`passwordSecretRef` on a `User`, `encryption_options.passphraseSecretRef` on a
  `Dataset`, `provider.keySecretRef` on a `CloudCredential`). The CRD keeps the plain field with
  `maxLength: 0`, so an inline value fails at `kubectl apply`. The operator reads the Secret in
  the resource's namespace at reconcile time, places the value in the request, and discards it.
- The box never reports a secret back, so the operator never compares one. It records the
  Secret's `resourceVersion` in `status.appliedSecrets` and sends the value again when that
  changes. A secret the update method cannot take (a dataset's encryption options are set at
  create only) is never sent again; `UpToDate` says the Secret changed and the box keeps its
  value.
- `status.atProvider` has every secret field the box's entry carries replaced by `<redacted>`,
  the password hashes a `User` entry carries and the VNC passwords inside a `VirtualMachine`'s
  device list included. What a write answers with is redacted the same way: the plaintext key
  `api_key.create` hands out once never reaches `status`.
- RBAC: the operator's ClusterRole has `get` on Secrets and nothing else. It can read only the
  Secrets that resources name, by name, and cannot list them.

## Layout

One Secret for the API key and one Secret for the configuration's secrets, keyed
`<plural>-<resource>-<field>`, is what `truenasctl import` writes and what the recipes below
produce:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: truenas-box
  namespace: truenas-system
stringData:
  api-key: "<key>"
---
apiVersion: v1
kind: Secret
metadata:
  name: truenas-secrets
  namespace: truenas-system
stringData:
  users-alice-password: "<password>"
  cloudcredentials-b2-provider-key: "<application key>"
  replicationtasks-offsite-encryption_key: "<hex key>"
```

referenced as

```yaml
apiVersion: truenas.vcc.sh/v1alpha1
kind: ProviderConfig
metadata:
  name: default
  namespace: truenas-system
spec:
  url: https://192.0.2.10
  username: k8s-operator
  insecureSkipVerify: true
  apiKeySecretRef: { name: truenas-box, key: api-key }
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
    groupRef: { name: media }
    passwordSecretRef: { name: truenas-secrets, key: users-alice-password }
```

`truenasctl import --secret-name` changes the Secret's name. The export never carries secret
values (the box does not hand them out), so the stub Secret the import writes has empty values
and a header asking for them to be filled and sealed before the file enters a repository.

## Sealed Secrets

[Sealed Secrets](https://github.com/bitnami-labs/sealed-secrets) encrypts a Secret with the
cluster's public key so the result can be committed; the controller in the cluster decrypts it
into a Secret.

```sh
kubeseal --controller-namespace kube-system --format yaml < truenas-box.yaml     > truenas-box.sealed.yaml
kubeseal --controller-namespace kube-system --format yaml < truenas-secrets.yaml > truenas-secrets.sealed.yaml
```

```yaml
apiVersion: bitnami.com/v1alpha1
kind: SealedSecret
metadata:
  name: truenas-secrets
  namespace: truenas-system
spec:
  encryptedData:
    users-alice-password: AgBy3i4OJSWK+PiTySYZZA9rO43cGDEq…
    cloudcredentials-b2-provider-key: AgAKq2hMJcQl1v9ZRYfWdjGq3gvZ2nQw…
  template:
    metadata:
      name: truenas-secrets
      namespace: truenas-system
```

Commit the `.sealed.yaml` files next to the manifests. Rotating a password is a new `kubeseal`
run and a merge request; the operator applies it at the next reconcile.

## External Secrets Operator

[External Secrets Operator](https://external-secrets.io/) pulls values from a secret manager
(Vault, 1Password, AWS Secrets Manager, Bitwarden, …) into a Secret and keeps them refreshed.
Store the API key and each secret in the manager, then declare the shape the operator expects:

```yaml
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: truenas-box
  namespace: truenas-system
spec:
  refreshInterval: 1h
  secretStoreRef: { kind: ClusterSecretStore, name: vault }
  target: { name: truenas-box }
  data:
    - secretKey: api-key
      remoteRef: { key: truenas/box, property: api-key }
---
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: truenas-secrets
  namespace: truenas-system
spec:
  refreshInterval: 1h
  secretStoreRef: { kind: ClusterSecretStore, name: vault }
  target: { name: truenas-secrets }
  dataFrom:
    - extract: { key: truenas/secrets }
```

`dataFrom` with `extract` turns one JSON object in the manager into the whole Secret without
listing keys. Rotation happens in the manager; ESO refreshes the Secret, and the operator sends
the new value at its next poll.

## SOPS

With [SOPS](https://github.com/getsops/sops) the plain Secret manifest is encrypted in place
(age or a KMS key) and decrypted by the applier: Flux's kustomize-controller natively
(`spec.decryption`), Argo CD through a plugin such as KSOPS.

```sh
sops --encrypt --encrypted-regex '^(data|stringData)$' --age <public key> \
  truenas-secrets.yaml > truenas-secrets.enc.yaml
```

```yaml
# Flux Kustomization
spec:
  decryption:
    provider: sops
    secretRef: { name: sops-age }
```

The encrypted file keeps readable keys (`users-alice-password`) and encrypts only the values, so
a review still shows *which* secret changed.

## Observe-only without any secrets

To watch a box without being able to change it, create the API key from a user with read roles
only ([roles](roles.md) lists them). The key carries the user's roles, so even a resource with
`managementPolicies: ["*"]` cannot write: the box refuses the call and the resource reports it.
A resource in `Observe` does not need its `…SecretRef` at all: leave it out and nothing is read.
`truenasctl import` writes the reference anyway so the manifest is complete when you later allow
`Update`; delete it if you would rather not create the Secret.

## What is never written

- A custom resource and `status.atProvider` never hold a secret value; the operator redacts box
  entries before storing them, write results included.
- `truenasctl export` writes every entry through the same projection and redaction, and the
  box does not return secret values in the first place; an `App`'s compose (whose environment
  may hold secrets) is written only with `--include-app-compose`. `truenasctl import` writes a
  stub Secret with empty values.
- Logs and error messages never contain secret values. The in-memory copy is a guard that
  redacts on `Debug` and is zeroized when the reconcile finishes.
- An `App`'s compose file may carry secrets in environment variables; `status.atProvider` for an
  `App` keeps the summary (state, version, workloads, portals) and not the compose.
