#!/usr/bin/env python3
"""Validate kinds.toml against the API dump and write docs/coverage.md, the project's work list.

Usage: coverage.py SPEC KINDS [--output PATH] [--check]

Every kind's methods must exist in the dump, its entry model must be what the service's query
(or config) returns, and its identity field must be on that model; a violation is written to
stderr and exits 1. The table has one section per API group (service, shape, kind, whether its
writes are jobs, whether it holds data, status) and a final section listing every service no
kind covers, so nothing is forgotten silently; `[[excluded]]` entries (service, why) name the
services left out on purpose. `--check` exits 1 when the file on disk differs from what would be
written.
"""

import argparse
import json
import os
import sys
import tomllib

GROUPS = ("storage", "sharing", "accounts", "system", "network", "virt", "apps")
WRITES = ("create", "update", "delete", "config")
REQUIRED = ("kind", "group", "plural", "short", "service", "identity", "entry", "status")
STATUSES = ("planned", "implemented", "verified")


def services_of(dump: dict) -> dict[str, dict[str, dict]]:
    out: dict[str, dict[str, dict]] = {}
    for method in dump["methods"]:
        service, _, last = method["name"].rpartition(".")
        out.setdefault(service, {})[last] = method
    return out


def shape_of(methods: dict[str, dict]) -> str:
    # A service with both (`app`: query/create/update plus a `config`) is a collection; a
    # singleton's `query` (`audit`) queries something other than its own settings.
    if "query" in methods and "create" in methods:
        return "collection"
    if "config" in methods and "update" in methods:
        return "singleton"
    if "query" in methods and "update" in methods:
        return "collection"
    return "actions only"


def returned_defs(method: dict) -> dict:
    return method["schemas"]["returns"].get("$defs") or {}


def validate(kinds: list[dict], excluded: list[dict], services: dict, methods: dict) -> list[str]:
    errors = []
    seen_kind: set[str] = set()
    seen_short: set[str] = set()
    left_out = {e.get("service") for e in excluded}
    for e in excluded:
        if "service" not in e or "why" not in e:
            errors.append(f"excluded entry {e}: needs `service` and `why`")
        elif e["service"] not in services:
            errors.append(f"excluded: unknown service {e['service']}")
    for k in kinds:
        if k.get("service") in left_out:
            errors.append(f"{k.get('kind', '?')}: {k['service']} is listed under [[excluded]]")
    for k in kinds:
        label = k.get("kind", "?")
        for key in REQUIRED:
            if key not in k:
                errors.append(f"{label}: missing `{key}`")
        if any(key not in k for key in REQUIRED):
            continue
        if k["kind"] in seen_kind:
            errors.append(f"{label}: duplicate kind name")
        if k["short"] in seen_short:
            errors.append(f"{label}: duplicate short name {k['short']}")
        seen_kind.add(k["kind"])
        seen_short.add(k["short"])
        if k["group"] not in GROUPS:
            errors.append(f"{label}: unknown group {k['group']}")
        if k["status"] not in STATUSES:
            errors.append(f"{label}: unknown status {k['status']}")
        if k["service"] not in services:
            errors.append(f"{label}: unknown service {k['service']}")
            continue
        for key in WRITES:
            if key in k and k[key] not in methods:
                errors.append(f"{label}: unknown method {k[key]}")
        singleton = k["identity"].get("kind") == "singleton"
        if singleton and ("create" in k or "delete" in k):
            errors.append(f"{label}: a singleton has no create or delete")
        if not singleton and "create" not in k and "update" not in k:
            errors.append(f"{label}: a collection kind needs create or update")
        reader = services[k["service"]].get("config" if singleton else "query")
        if reader is None:
            errors.append(f"{label}: {k['service']} has no {'config' if singleton else 'query'}")
            continue
        entry = returned_defs(reader).get(k["entry"])
        if entry is None:
            errors.append(f"{label}: entry model {k['entry']} is not returned by {reader['name']}")
        elif not singleton and k["identity"]["field"] not in (entry.get("properties") or {}):
            errors.append(f"{label}: identity field {k['identity']['field']} is not on {k['entry']}")
    return errors


def render(dump: dict, kinds: list[dict], excluded: list[dict], services: dict, methods: dict) -> str:
    by_service = {k["service"]: k for k in kinds}
    left_out = {e["service"]: e["why"] for e in excluded}
    lines = [
        "# Coverage",
        "",
        f"Written by `scripts/coverage.py` from the API dump ({dump.get('version', '?')}) and",
        "`crates/truenas-operator/kinds.toml`; do not edit. Status is maintained in the overlay:",
        "`planned` (listed), `implemented` (reconciles), `verified` (exercised against a TrueNAS VM).",
        "",
        "| | |",
        "|---|---|",
        f"| Services in the dump | {len(services)} |",
        f"| Kinds | {len(kinds)} |",
    ]
    for status in STATUSES:
        lines.append(f"| {status} | {sum(1 for k in kinds if k['status'] == status)} |")
    lines.append("")
    for group in GROUPS:
        members = [k for k in kinds if k["group"] == group]
        if not members:
            continue
        lines += [f"## `{group}.truenas.vcc.sh`", "", "| Service | Shape | Kind | Writes | Data | Status |", "|---|---|---|---|---|---|"]
        for k in sorted(members, key=lambda k: k["service"]):
            shape = shape_of(services[k["service"]])
            job = any(methods[k[w]].get("job") for w in WRITES if w in k)
            data = "data-bearing" if k.get("data_bearing") else ""
            lines.append(f"| `{k['service']}` | {shape} | `{k['kind']}` | {'job' if job else 'call'} | {data} | {k['status']} |")
        lines.append("")
    lines += ["## Left out on purpose", "", "| Service | Shape | Why |", "|---|---|---|"]
    for service in sorted(left_out):
        lines.append(f"| `{service}` | {shape_of(services[service])} | {left_out[service]} |")
    lines += [
        "",
        "## Not covered by a kind",
        "",
        "Reachable through `truenasctl call` only. An `uncovered collection` or `uncovered singleton`",
        "row is a missing kind or a missing `[[excluded]]` entry.",
        "",
        "| Service | Shape |",
        "|---|---|",
    ]
    rows = []
    for service, ms in services.items():
        if service in by_service or service in left_out:
            continue
        shape = shape_of(ms)
        rows.append((0 if shape != "actions only" else 1, service, f"uncovered {shape}" if shape != "actions only" else shape))
    for _, service, shape in sorted(rows):
        lines.append(f"| `{service}` | {shape} |")
    lines.append("")
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("spec")
    parser.add_argument("kinds")
    parser.add_argument("--output", default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "docs", "coverage.md"))
    parser.add_argument("--check", action="store_true", help="fail if the output file is stale instead of writing it")
    args = parser.parse_args(argv[1:])

    with open(args.spec) as f:
        dump = json.load(f)
    with open(args.kinds, "rb") as f:
        overlay = tomllib.load(f)
    kinds = overlay.get("kind", [])
    excluded = overlay.get("excluded", [])
    methods = {m["name"]: m for m in dump["methods"]}
    services = services_of(dump)

    errors = validate(kinds, excluded, services, methods)
    if errors:
        for e in errors:
            print(e, file=sys.stderr)
        return 1

    text = render(dump, kinds, excluded, services, methods)
    if args.check:
        current = open(args.output).read() if os.path.exists(args.output) else None
        if current != text:
            print(f"{args.output} is stale; run scripts/coverage.py to regenerate it", file=sys.stderr)
            return 1
        print(f"{args.output} is current")
        return 0
    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "w") as f:
        f.write(text)
    covered = {k["service"] for k in kinds} | {e["service"] for e in excluded}
    uncovered = sum(1 for s, ms in services.items() if s not in covered and shape_of(ms) != "actions only")
    print(f"wrote {args.output}: {len(kinds)} kinds, {uncovered} uncovered collection(s)/singleton(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
