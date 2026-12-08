# Working in this repository

Read this before changing anything, whether you are a person or a coding agent. It is short on
purpose; the documents it points to hold the detail.

## What this is

A Rust workspace, pre-alpha, built in milestones:

| Path | Crate / artefact | Notes |
|---|---|---|
| `crates/truenas-api` | Library | Hand-written JSON-RPC 2.0 transport (`client`, `error`, `job`, `metrics`; `spec` behind a feature) over `types` and one `op::<service>::<Method>` struct per API method, both **generated at build time** from `crates/truenas-api/specs/` (the middleware's API dump for the pinned version, vendored unmodified). `build.rs` adjusts the dump in memory. Never edit generated code; change `build.rs`. |
| `crates/truenasctl` | Binary | `info`, `call`, `jobs`. Parameters are validated against the dump (`truenas_api::spec`) before a connection is opened. The API key is read from `TRUENAS_API_KEY` or a file, never a flag. Exit codes are documented in `docs/truenasctl.md`; keep them stable. |
| `crates/truenas-mock` | Test support | A WebSocket server speaking the box's protocol with canned replies; every client behaviour is tested against it. Not published. |
| `crates/truenas-operator/kinds.toml` | Overlay | The hand-maintained description of the resource surface: one entry per kind, naming its API service, methods, identity, references and secrets. `scripts/coverage.py` validates it against the dump and generates `docs/coverage.md`. The operator crate itself arrives in milestone 3. |
| `scripts/` | Tooling | `dump-api.sh` produces the API dump from the published middleware container; `slice-dump.py` extracts one version; `coverage.py` writes the coverage table; `lint-secrets.py` fails on a secret-looking field nobody has classified; `live-smoke.sh` runs `truenasctl` against a real box (needs `TRUENAS_SMOKE_POOL`; touches only `<pool>/k8s-test`). |

## Before you commit

```sh
cargo +nightly fmt --all -- --config imports_granularity=crate,group_imports=StdExternalCrate
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
TRUENAS_API_SPEC=tests/fixtures/mini-dump.json cargo test -p truenas-api --all-features
```

CI (`.github/workflows/ci.yml`) runs all of them on every pull request. The import options are
unstable, hence `+nightly` for `fmt` only; the code builds on stable 1.91 or later.

## Rules that are not obvious from the code

- **Secrets never leave their guard.** Passwords, keys, tokens and the API key are `Secret`
  types that redact on `Debug` and zeroize on drop. `crates/truenas-api/secrets.toml` lists
  every secret-valued field by model and field; `build.rs` types each as `Secret`. Do not
  `.expose()` one except to place it in a request or a file the user explicitly asked for. Never
  log, never put in an error message, never store in `status`.
- **The overlay is the API surface.** A new kind, reference field or secret field is an entry
  in `kinds.toml` (and `secrets.toml`), never hand-written code, unless the overlay vocabulary
  cannot express it; then extend the vocabulary.
- **No `unwrap`/`expect` in non-test code**, no panics reachable from runtime data. Errors are
  typed (`thiserror`) in the libraries; the binaries use `anyhow` at the top only.
- **Enums over strings** for anything with a closed set of values, derived `strum`/`serde` over
  hand-written mappings, newtypes at boundaries.
- **Every delete is opt-in.** `deletionPolicy` defaults to `Orphan`; data-bearing kinds need
  `spec.deleteOptions` as well before anything is removed.
- **The API version is pinned by path.** The client connects to `/api/v25.10.5` and nothing
  else; a box without it is `ApiVersionUnsupported`. Never `/api/current`. Changing the pin is a
  new dump (below) and a new `API_VERSION`.
- **The client's behaviour is specified in `docs/client.md`** (handshake, 18 calls in flight,
  subscribe-before-snapshot for jobs, reconnect semantics, metric names). A change there is a
  change to that document and to the mock-box tests in the same pull request. Metric names and
  label values are an interface: dashboards match on them.
- **Tests use the mock box, never a real one.** `crates/truenas-mock` is the only server the
  suite talks to; `scripts/live-smoke.sh` is the one thing that touches a box, by hand.
- Use RFC 5737 / RFC 1918 addresses and `example.*` names in anything committed. Nothing in
  this repository describes a specific deployment.

## Changing the API dump

Run `scripts/dump-api.sh` and `scripts/slice-dump.py` (see `crates/truenas-api/specs/README.md`),
replace the file under `specs/`, point `build.rs` at it, build, review `GENERATED.md` for new
conflicts or fallbacks, then run `scripts/coverage.py` and `scripts/lint-secrets.py`.
