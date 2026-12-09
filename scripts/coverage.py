#!/usr/bin/env python3
"""Validate kinds.toml against the API dump and write docs/coverage.md, the project's work list.

Usage: coverage.py SPEC KINDS [--output PATH] [--check]

Every kind's methods must exist in the dump, its entry model must be what the service's query
(or config) returns, its identity field must be on that model (an identity of `custom` is
hand-written and skips that check), and every field the implementation vocabulary names
(`refs`, `secrets`, `ignore`, `unordered`, `compare`, `match_by`, `delete_options`) must exist
on the body or entry it applies to; a violation is written to stderr and exits 1. The table has one section per API group (service, shape, kind, whether its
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
IDENTITIES = ("name", "integer", "singleton", "custom")
COMPARE_MODES = ("plain", "zfs-property", "id-of", "normalized:path", "normalized:casefold", "normalized:size", "normalized:san", "normalized:datetime", "custom")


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


def resolved_properties(schema: dict, defs: dict, depth: int = 0) -> dict:
    """The properties a schema can carry: its own plus those of every `$ref` and union member."""
    if depth > 16:
        return {}
    if "$ref" in schema:
        return resolved_properties(defs.get(schema["$ref"].rpartition("/")[2], {}), defs, depth + 1)
    out: dict = {}
    for key in ("anyOf", "oneOf", "allOf"):
        for member in schema.get(key, []):
            out.update(resolved_properties(member, defs, depth + 1))
    out.update(schema.get("properties") or {})
    return out


def param(method: dict, index: int):
    """The schema and `$defs` of the method's `index`-th positional parameter, or None."""
    accepts = method["schemas"].get("accepts") or {}
    props = list((accepts.get("properties") or {}).values())
    if index >= len(props):
        return None
    return props[index], accepts.get("$defs") or {}


def body_properties(kind: dict, methods: dict) -> dict:
    """The fields of `forProvider`: the create body's (the update's for a singleton), plus the
    update body's."""
    out: dict = {}
    for key in ("create", "update"):
        name = kind.get(key)
        if name is None:
            continue
        accepts = methods[name]["schemas"].get("accepts") or {}
        count = len(accepts.get("properties") or {})
        found = param(methods[name], count - 1) if count else None
        if found:
            schema, defs = found
            # The create body's shape wins; the update adds only the fields it alone has.
            for k, v in resolved_properties(schema, defs).items():
                out.setdefault(k, (v, defs))
    return out


def has_dotted(field: str, body: dict) -> bool:
    head, _, rest = field.partition(".")
    if head not in body:
        return False
    if not rest:
        return True
    schema, defs = body[head]
    nested = {k: (v, defs) for k, v in resolved_properties(schema, defs).items()}
    return has_dotted(rest, nested)


def validate_overlay(k: dict, kinds_by_name: dict, methods: dict, entry: dict) -> list[str]:
    """The implementation vocabulary: every field it names must exist, every kind it names must
    be in the overlay, and the delete options must be what the dump's delete takes."""
    label = k["kind"]
    errors = []
    body = body_properties(k, methods)
    for key in ("ignore", "unordered", "secrets"):
        for field in k.get(key, []):
            if not has_dotted(field, body):
                errors.append(f"{label}: {key} names {field}, which is not a body field")
    for hook in k.get("after_update", []):
        name, _, service = hook.partition(":")
        if not (hook == "ui-restart" or (name == "service-reload" and service)):
            errors.append(f"{label}: after_update names {hook}; the hooks are ui-restart and service-reload:<service>")
    if "observe_only" in k and not isinstance(k["observe_only"], str):
        errors.append(f"{label}: observe_only is the reason, a string")
    for field, mode in (k.get("compare") or {}).items():
        if field not in body:
            errors.append(f"{label}: compare names {field}, which is not a body field")
        if mode not in COMPARE_MODES:
            errors.append(f"{label}: compare mode {mode} for {field} is not one of {', '.join(COMPARE_MODES)}")
    for field, ref in (k.get("refs") or {}).items():
        target = ref if isinstance(ref, str) else ref.get("kind")
        if target not in kinds_by_name:
            errors.append(f"{label}: refs.{field} names {target}, which is not a kind in the overlay")
        if field == "parent" and "parent" not in body:
            if "name" not in body:
                errors.append(f"{label}: a parent ref needs a `name` body field")
        elif field not in body:
            errors.append(f"{label}: refs names {field}, which is not a body field")
    for field in k.get("match_by", []):
        if field not in (entry.get("properties") or {}):
            errors.append(f"{label}: match_by names {field}, which is not on {k['entry']}")
    if "delete" in k:
        found = param(methods[k["delete"]], 1)
        model = found[0].get("$ref", "").rpartition("/")[2] if found else None
        pinned = k.get("delete_options")
        if pinned is not None and pinned != model:
            errors.append(f"{label}: delete_options is {pinned} but {k['delete']} takes {model or 'none'}")
    elif k.get("delete_options") is not None:
        errors.append(f"{label}: delete_options without a delete method")
    return errors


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
        identity = k["identity"].get("kind")
        if identity not in IDENTITIES:
            errors.append(f"{label}: identity kind {identity} is not one of {', '.join(IDENTITIES)}")
            continue
        singleton = identity == "singleton"
        custom = identity == "custom"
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
            continue
        if not singleton and not custom and k["identity"].get("field") not in (entry.get("properties") or {}):
            errors.append(f"{label}: identity field {k['identity'].get('field')} is not on {k['entry']}")
        if not custom:
            errors.extend(validate_overlay(k, {x["kind"]: x for x in kinds}, methods, entry))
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
            status = k["status"]
            if k.get("observe_only"):
                status += f" (observe-only: {k['observe_only']})"
            lines.append(f"| `{k['service']}` | {shape} | `{k['kind']}` | {'job' if job else 'call'} | {data} | {status} |")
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
