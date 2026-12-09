!!! info
    This page is the repository's `AGENTS.md`, included verbatim: the one file to read before
    changing code, whether you are a contributor or a coding agent pointed at the checkout.

--8<-- "AGENTS.md"

## The documentation site

The site is [mkdocs-material](https://squidfunk.github.io/mkdocs-material/), built strictly in
CI on every pull request and deployed to GitHub Pages from `master`. Two parts are generated at
build time and never committed: the [CRD reference](reference.md) (crdoc) and the
[JSON schemas](schemas.md) (`scripts/crd-schemas.py`). Locally:

```sh
pip install -r docs/requirements.txt
scripts/docs-generated.sh          # --no-crdoc without Docker; the reference page stays a stub
mkdocs serve                       # or: mkdocs build --strict
```

## The live suite

`crates/truenas-operator/tests/live.rs` runs against a real box and skips without one. It
creates, updates and deletes objects named `tnop-<kind>-<pid>` on the pool `TRUENAS_SMOKE_POOL`
names and cleans up after itself; point it only at a box you can afford to mess up. The
variables are those of [truenasctl](truenasctl.md#connecting) plus `TRUENAS_SMOKE_POOL`; the
key file is the sensible way to pass the key, and the URL must be `https://` (the box revokes
a key used over plain HTTP).

```sh
export TRUENAS_URL=https://192.0.2.10 TRUENAS_INSECURE=true TRUENAS_USER=truenas_admin
export TRUENAS_API_KEY_FILE=/path/to/key TRUENAS_SMOKE_POOL=scratch
cargo test -p truenas-operator --features import --test live -- --test-threads=2
```

`tests/e2e.rs` wants a Kubernetes API server (`TRUENAS_OPERATOR_E2E_KUBECONFIG`; a throwaway
k3s does) and exercises the CRDs and controllers end to end against the mock box.
