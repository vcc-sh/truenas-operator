# truenasctl

A command-line companion to `truenas-api`: call any method of a TrueNAS box, with the parameters
checked against the API document before anything is sent, and jobs waited on. It is the
operator's transport in a shell: the same client, the same pinned API version (v25.10.5).

```sh
cargo install --path crates/truenasctl        # pre-alpha: no published binary yet
```

## Connecting

| Flag | Environment | Meaning |
|---|---|---|
| `--url` | `TRUENAS_URL` | The box: `https://nas.example.test`, `https://192.0.2.10:444`, or `http://` for a box without TLS. Scheme, host and port only |
| `--username` | `TRUENAS_USER` | The user the API key belongs to (API keys are bound to a user since TrueNAS 25.04) |
| | `TRUENAS_API_KEY` | The API key. **Never a flag**: flags are visible to every user of the machine through `ps` |
| `--api-key-file` | `TRUENAS_API_KEY_FILE` | Read the API key from this file instead |
| `--insecure` | `TRUENAS_INSECURE` | Accept the box's certificate without verification (factory self-signed certificate) |
| `--timeout` | | Seconds to wait for each call's reply (30) |
| `--output` | `TRUENAS_OUTPUT` | `json` (default) or `yaml` |

```sh
export TRUENAS_URL=https://nas.example.test
export TRUENAS_USER=svc-operator
export TRUENAS_API_KEY_FILE=~/.config/truenasctl/key
```

Make the key in the TrueNAS UI under Credentials → Users → the user → API Keys. Scope the user's
roles to what the key will do; `call --roles` (below) tells you what a method needs.

!!! warning "Never over plain HTTP"
    TrueNAS revokes an API key the first time it is used over an insecure transport (an
    `http://` URL), with an alert saying so; the key must then be renewed or replaced. Use
    `https://` always, with `--insecure` for a factory self-signed certificate.

## `info`

```sh
$ truenasctl info
{
  "version": "TrueNAS-25.10.5",
  "hostname": "nas.example.test",
  "api": "v25.10.5",
  "username": "svc-operator",
  "roles": ["READONLY_ADMIN", "DATASET_WRITE"]
}
```

`hostname` comes from `system.info`, which needs `READONLY_ADMIN`; a key without it sees
`"<READONLY_ADMIN needed>"` there and the command still succeeds.

## `call <method> [params]`

Positional parameters as one JSON array; omitted means none.

```sh
$ truenasctl call system.version
"TrueNAS-25.10.5"

$ truenasctl call pool.dataset.query '[[["name", "^", "tank/apps"]]]'
[ { "id": "tank/apps", ... } ]

$ truenasctl call pool.dataset.create '[{"name": "tank/apps/media", "type": "FILESYSTEM"}]'
{ "id": "tank/apps/media", ... }
```

Before anything is sent, the parameters are checked against the method's schema in the API
document. A bad call never reaches the box:

```sh
$ truenasctl call pool.dataset.create '[{"name": 5}]'
truenasctl: pool.dataset.create rejects these parameters: /data: {"name":5} is not valid under any of the schemas listed in the 'anyOf' keyword
$ echo $?
1
```

`--no-validate` sends the parameters as given and allows a method the document does not list.

### Jobs

A job method returns a job id. Without `--wait` that is what is printed; with it, `truenasctl`
follows the job and prints its result (or fails with the job's error, exit 3):

```sh
$ truenasctl call pool.scrub.scrub '["tank"]'
{ "job": 1234 }

$ truenasctl call pool.scrub.scrub '["tank"]' --wait
null
```

`--wait` has no timeout: a replication can run for hours. Ctrl-C leaves the job running on the
box; `jobs wait <id>` picks it up again.

### Roles, for a scoped key

```sh
$ truenasctl call pool.dataset.create --roles
{
  "method": "pool.dataset.create",
  "roles": ["DATASET_WRITE"],
  "session_roles": ["READONLY_ADMIN"],
  "granted": false
}
```

Nothing is sent. `granted` is true when the method needs no role, the session has
`FULL_ADMIN`, or the session has one of the listed roles. Use it to build the minimal role set
for an operator's key: run it for each method the kinds you deploy use.

## `jobs`

```sh
truenasctl jobs list                     # every job the box still lists
truenasctl jobs list --state RUNNING
truenasctl jobs wait 1234                # follow a job and print its result
truenasctl jobs abort 1234
truenasctl jobs logs 1234                # the job's log excerpt
```

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Usage or configuration: bad arguments, missing or refused credentials, parameters the API document rejects, an unknown method |
| 2 | The box answered the call with an error (`EINVAL`, `ENOENT`, ...); the message is on stderr |
| 3 | The job ended failed or aborted, vanished from the box, or did not finish |
| 4 | The API key's roles do not allow the call |
| 5 | The box is unreachable, closed the connection, dropped the client (key refused on reconnect), or does not serve API v25.10.5 |

Every error is one line on stderr starting with `truenasctl:`; `--output` never changes
stderr. Set `RUST_LOG=debug` for the client's own log (connection events, retries); the API key
never appears in it.
