# truenas-api

Typed client for the TrueNAS JSON-RPC API. Types and one operation per method are generated at
build time from the middleware's own API dump, vendored under `specs/`; the transport is
hand-written. Pre-alpha: the generated surface arrives first, the transport after it.

## Generation

`build.rs` reads `specs/v25.10.5.json` and writes `types` (one Rust type per model) and `op`
(one module per service, one unit struct per method implementing `Operation`). What it produced,
including models renamed on a name clash and any it could not generate, is in `GENERATED.md`.

`TRUENAS_API_SPEC=<path>` builds against another dump; the tests under `tests/` run both against
the small fixture in `tests/fixtures/` and against the vendored dump:

```sh
cargo test -p truenas-api
TRUENAS_API_SPEC=tests/fixtures/mini-dump.json cargo test -p truenas-api
```
