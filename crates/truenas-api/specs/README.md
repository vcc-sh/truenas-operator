# Vendored API dump

`v25.10.5.json` is the TrueNAS middleware's own description of API version **v25.10.5**: every
method with the JSON Schema of what it accepts and returns (named models kept under `$defs`),
the roles it requires, whether it runs as a job, and its documentation. `build.rs` generates the
crate's `types` and `op` modules from it. The file is committed exactly as sliced; any
adjustment happens in `build.rs`, in memory, so the diff against upstream is always visible.

## Provenance

| | |
|---|---|
| Produced | 2026-12-08 |
| Image | `ghcr.io/truenas/middleware@sha256:68ef2b69f365fe4d92352603c40942f0746a30c7b62aa2d157950202e247b40e` (tag `master` at the time) |
| middlewared package | `20261208005922~truenas+1` |
| Versions in the full dump | v25.10.0–v25.10.5, v27.0.0, v27.1.0, v28.0.0 (current) |
| This slice | v25.10.5: 748 methods, 87 events |

## Reproducing

```sh
scripts/dump-api.sh /tmp/api-dump.json                      # ~1 min, needs Docker and the image
scripts/slice-dump.py /tmp/api-dump.json v25.10.5 crates/truenas-api/specs/v25.10.5.json
```

A versioned API is frozen once released, so re-running against a newer image yields the same
v25.10.5 slice unless the middleware fixes a schema bug in it; the diff shows exactly what
changed. To move the crate to another version, slice that version, point `build.rs` at it, and
review `GENERATED.md` for new conflicts or fallbacks.
