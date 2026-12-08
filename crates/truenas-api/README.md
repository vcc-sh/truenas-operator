# truenas-api

Typed client for the TrueNAS JSON-RPC API. Types and one operation per method are generated at
build time from the middleware's own API dump, vendored under `specs/`; the transport is
hand-written: one WebSocket per `Client`, API-key login, multiplexed calls, jobs with progress
and recovery by id, reconnect with backoff, Prometheus metrics. Pre-alpha.

```rust
let client = Client::builder(Endpoint::parse("https://nas.example.test")?, credentials)
    .connect()
    .await?;
let version = client.call::<op::system::Version>(op::system::VersionParams).await?;
let result = client.call_job::<op::pool_scrub::Scrub>(params, None).await?;
```

How the client behaves, what each error means and what the metrics measure is in
[`docs/client.md`](../../docs/client.md). The `spec` feature parses the dump at runtime for
method lookup and offline parameter validation (`truenasctl` uses it).

## Generation

`build.rs` reads `specs/v25.10.5.json` and writes `types` (one Rust type per model) and `op`
(one module per service, one unit struct per method implementing `Operation`). What it produced,
including models renamed on a name clash and any it could not generate, is in `GENERATED.md`.

`TRUENAS_API_SPEC=<path>` builds against another dump; the tests under `tests/` run both against
the small fixture in `tests/fixtures/` and against the vendored dump:

```sh
cargo test -p truenas-api --all-features
TRUENAS_API_SPEC=tests/fixtures/mini-dump.json cargo test -p truenas-api --all-features
```

The client tests run against `crates/truenas-mock`, a WebSocket server that speaks the box's
protocol with canned replies; nothing in the suite talks to a real box.
