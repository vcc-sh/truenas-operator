# Security

## Reporting a vulnerability

Report vulnerabilities privately through
[GitHub security advisories](https://github.com/vcc-sh/truenas-operator/security/advisories/new)
rather than a public issue. Expect an acknowledgement within a week. Fixes ship as a patch
release with a note in the changelog; credit is given unless you ask otherwise.

There are no releases yet. Once there are, the latest minor release receives fixes and there
are no backports.

## What the tools hold and where

- **The TrueNAS API key** (and the user it belongs to) lives in a Kubernetes Secret named by the
  `ProviderConfig`. It is kept in memory in a type that is redacted in debug output and zeroed
  on drop, and is never written to a resource, a status, a log line or a metric label.
- **Passwords, credentials and keys** in resources are read from Secrets named by `…SecretRef`
  fields the same way. Every secret-valued field of the API is listed in
  `crates/truenas-api/secrets.toml` and typed so it cannot be printed by accident; a CI lint fails
  when a new field looks like a secret and nobody has classified it.
- **`truenasctl`** redacts secret-valued fields in output unless asked not to, and `export` writes
  Secret references, never values. An export still describes your storage layout, shares and
  users; treat it as private.
- The API key carries the roles of its user. The documentation lists the roles each kind needs,
  so a read-only key can be used for observe-only operation.

## Supply chain

Release binaries and images will be built by a publish workflow in this repository from a
tagged commit, statically linked, in a `distroless/static` image running as a non-root user,
with SHA-256 sums and a Sigstore signature on the chart. `cargo audit` runs on every pull
request.
