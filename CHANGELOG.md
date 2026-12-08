# Changelog

All notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The operator, `truenasctl` and the Helm chart share
one version.

## [Unreleased]

### Added

- Workspace, CI and the `truenas-api` crate skeleton.
- `truenas-api` types and operations generated at build time from the vendored TrueNAS API dump
  (v25.10.5: 748 methods, 98 of them jobs); `GENERATED.md` records what the generator produced.
- `Secret`, a zeroizing string with a redacted `Debug`, as the type of every secret-valued field
  and parameter listed in `secrets.toml`; `scripts/lint-secrets.py` fails CI when a new dump has
  a secret-looking name nobody has decided on.
- `kinds.toml`, the resource surface (82 kinds, all planned), and `docs/coverage.md`, the
  generated table of which API service each kind covers and how far along it is.
