# The `truenas-api` client

The transport the operator and `truenasctl` share; usable on its own. How the operator uses it
is on the [Architecture](architecture.md) page.

How the hand-written transport under the generated types behaves: what a call does, what a
job does, what happens when the connection drops, and what the metrics mean. The generated
surface (`types`, `op`) is described in [`crates/truenas-api/README.md`](https://github.com/vcc-sh/truenas-operator/blob/master/crates/truenas-api/README.md).

## Connecting

```rust
use truenas_api::{Client, Credentials, Endpoint, secret::Secret};

let client = Client::builder(
    Endpoint::parse("https://nas.example.test")?,
    Credentials { username: "svc-operator".into(), api_key: Secret::new(key) },
)
.insecure_skip_verify(false)   // true accepts a factory self-signed certificate (logs a warning)
.ca_certificates_pem(pem)      // extra roots for a private CA, in addition to the system's
.call_timeout(Duration::from_secs(30))
.connect()
.await?;
```

`Endpoint` is scheme, host and port only; the API path is the crate's. Connecting opens one
WebSocket to `/api/v25.10.5` and runs this handshake:
`core.set_options` (`legacy_jobs: true`, so a job method answers with its id at once and the
result arrives through `core.get_jobs`; without it the box blocks until the job ends and the id a
restarted caller resumes from is never seen), `auth.login_ex` with `API_KEY_PLAIN`, then
`core.subscribe` to `core.get_jobs`. The API key is read exactly once, into the login frame.
`client.session()` returns the username and roles the login reported.

The version is pinned by path. A box that does not serve `/api/v25.10.5` refuses the upgrade
with HTTP 404, which surfaces as `Error::ApiVersionUnsupported { pinned, status }`: upgrade the
box or this crate. The crate never asks for `/api/current`.

TLS is rustls on aws-lc-rs: one stack on a workstation, in CI and in a distroless container.

## Calls

```rust
use truenas_api::op;

// Typed: the generated operation names the method, its parameters and its result type.
let version = client.call::<op::system::Version>(op::system::VersionParams).await?;

// Raw: any method, positional JSON parameters, a JSON result.
let jobs = client.call_raw("core.get_jobs", vec![json!([["state", "=", "RUNNING"]])]).await?;
```

Calls are multiplexed on the one connection: each request carries a UUID id and the reply is
routed back by it, so replies may arrive in any order. At most **18 calls are in flight** per
connection (the middleware allows 20; two are kept for the client's own pings and job
bookkeeping); a 19th waits for a permit within its own timeout. `core.ping` goes out every
20 seconds; two unanswered pings drop the connection.

`call` refuses a job method with `Error::JobMethod`; use `submit` or `call_job`.

### Errors

| Variant | Meaning | Retry the same call? |
|---|---|---|
| `Api(ApiError)` | The middleware refused or failed the call: `code`, `message`, `errname` (`EINVAL`, `ENOENT`, ...), `reason`, `extra` (validation details) | no |
| `AuthFailed` | The username and API key were not accepted | no |
| `RoleDenied { method }` | The key's roles do not allow the method (`EPERM`/`EACCES`) | no |
| `ApiVersionUnsupported { pinned, status }` | The box lacks the pinned API path | no |
| `TooManyCalls { method }` | The connection had too many calls in flight (`-32000`) | yes |
| `Timeout { method, after }` | No reply within the call timeout; the call may or may not have run | yes, if harmless twice |
| `Disconnected { method }` | The connection closed while the call was in flight; the call may or may not have run | yes, if harmless twice |
| `NotConnected { method, after }` | The connection was lost and had not come back within the call timeout; nothing was sent | yes |
| `Closed { method, reason }` | The client is closed: `close()` was called, or reconnecting stopped (`reason` says why: key refused, API version gone, retries exhausted) | no |
| `Decode`/`Encode` | A reply or a parameter does not match the API document | no |
| `Transport`/`Tls`/`Config` | The socket, the TLS handshake, or a builder value | no |
| `Job`/`JobGone`/`JobTimeout` | See jobs | no |

`Error::is_retryable()` is true for the four the client knows failed before running or whose
outcome is unknown. A frame the socket refused to take (the connection died under it) is
never reported: the client sends it again on the next connection within the same timeout. `call_with_retry(method, params, RetryPolicy { attempts, backoff })`
repeats a call on those with jittered exponential backoff. It never retries an `Api` error.
Server stack traces are dropped on purpose; they carry paths and arguments.

Timestamps (`time_started`, `created_at`, `expires_at`, ...) are `truenas_api::datetime::DateTime`:
the middleware writes them as `{"$date": <ms since the epoch>}` rather than the RFC 3339 string the
dump's `format: date-time` suggests, and the type reads both forms and writes the `$date` one. It
derefs to a `chrono::DateTime<Utc>`.

## Jobs

A job method returns a job id, not a result. Three ways to use one:

```rust
// Submit and wait, with progress available meanwhile.
let handle = client.submit::<op::pool_scrub::Scrub>(params).await?;
let mut progress = handle.progress();          // watch::Receiver<Option<JobProgress>>
let id = handle.id();                           // record it before waiting (see below)
let result = handle.wait(Some(Duration::from_secs(600))).await?;

// Submit and wait in one call.
let result = client.call_job::<op::pool_scrub::Scrub>(params, None).await?;

// Resume a job from an id recorded earlier.
let result: Value = client.wait_job(JobId(42), None).await?;
```

Waiting subscribes to `core.get_jobs` events **before** taking a snapshot of the job, so a job
that finishes between the two is not missed; the snapshot settles an already-finished job
immediately. `SUCCESS` and `FINISHED` decode the result; `FAILED`, `ABORTED` and `ERROR`
return `Error::Job { id, state, error }`. If the box no longer lists the job (the middleware
restarted or pruned it, or a `removed` event named it) the wait returns `Error::JobGone(id)`;
after the optional timeout, `Error::JobTimeout(id)`. If the event stream falls behind, or the
connection is replaced, the client subscribes again and re-reads the snapshot.

`jobs(filters)`, `job(id)` and `abort_job(id)` wrap `core.get_jobs` and `core.job_abort`.

An operator records the job id in the resource's status as soon as `submit` returns, so a
restart mid-job resumes with `wait_job` instead of running the method twice.

## Reconnecting

When the connection is lost (socket closed, transport error, two unanswered pings, a write
that does not complete within the ping interval) a supervisor task reopens it with jittered
exponential backoff (`ReconnectConfig`: 1 s doubling to 30 s, forever by default) and re-runs
the handshake. Meanwhile:

- calls in flight fail with `Disconnected`; the client cannot know whether they ran;
- new calls wait for the new connection, within their own call timeout, and go out on it; one
  that waits the timeout out fails with `NotConnected`;
- `client.state()` is a `watch::Receiver<ClientState>`: `Connected`, `Connecting`, `Closed`;
- a job being waited on is subscribed and re-read from `core.get_jobs` once the connection is
  back, so the wait survives the outage (or reports `JobGone`).

A handshake failure another attempt cannot cure ends the reconnecting: a refused key, a box
that no longer serves the pinned API version, a TLS or configuration error. The client then
becomes `Closed` and every call fails with `Closed { reason }` naming the cause, instead of
retrying forever and timing every caller out.

`client.close()` closes for good: it logs out and closes the socket if there is one, stops
the supervisor, and works during an outage too. The state becomes `Closed` and every later
call fails with `Closed`. Dropping every `Client` handle has the same effect.

## Metrics

`Metrics::new(&mut registry)` registers these under the `truenas_client_` prefix and
`ClientBuilder::metrics(metrics)` makes a client record into them.

| Series | Labels | Meaning |
|---|---|---|
| `truenas_client_calls_total` | `method`, `outcome` | Calls by result, recorded after the reply is decoded. `outcome` is `ok`, `api_error`, `role_denied`, `timeout`, `disconnected` (lost in flight, never sent, or client closed), `too_many_calls`, `decode` (reply does not match the API document) or `client_error` (the call could not be made: TLS, transport, parameters not JSON) |
| `truenas_client_call_duration_seconds` | `method` | Histogram, from sending the call to its reply |
| `truenas_client_inflight` | | Calls waiting for a reply |
| `truenas_client_reconnects_total` | | Connections re-established after a loss |
| `truenas_client_connected` | | 1 while logged in, 0 otherwise |
| `truenas_client_jobs_total` | `method`, `state` | Jobs waited on, by final state; `method` is `resumed` for a job waited on by id alone |
| `truenas_client_role_rejections_total` | `method` | Calls the box refused for missing roles |

## The dump at runtime (`spec` feature)

With the `spec` feature the crate also parses the vendored dump at runtime:
`Spec::vendored().method("pool.dataset.create")` gives the method's roles, whether it is a job,
its documentation and its schemas, and `MethodSpec::validate(&params)` checks positional
parameters against the `accepts` schema without sending anything. `truenasctl` uses it to
refuse a bad call before opening a connection.

## Testing against a mock box

`crates/truenas-mock` is a WebSocket server that speaks the same protocol with canned replies:
register handlers per method, push `collection_update` events, drop connections, and read back
what the client sent (the API key is redacted in the record). Every behaviour above has a test
against it under `crates/truenas-api/tests/`.
