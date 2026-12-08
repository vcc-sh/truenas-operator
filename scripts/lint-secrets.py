#!/usr/bin/env python3
"""Every secret-looking field in an API dump must be a decision in secrets.toml.

Usage: lint-secrets.py SPEC SECRETS_TOML

Walks every model property (`Model.field`) and every method parameter (`method(param)`) in the
dump whose name matches the secret pattern (passwords, keys, tokens, salts, credentials), and exits 1 listing those in neither the `[[secret]]`
entries nor the `not_secret` allowlist, plus any entry in either list that the dump no longer has. A `[[secret]]` entry may name a field
the pattern does not match (a webhook URL carrying a token); it only has to exist in the dump.
"""

import json
import re
import sys
import tomllib

PATTERN = re.compile(
    r"(?i)(password|passwd|passphrase|pwd|secret|private_?key|token|bindpw|psk|salt|credentials|webhook|hash|(^|_)pass$"
    r"|(^|_)keys?$|_key_|^key$)"
)


def names(dump: dict) -> tuple[set[str], set[str]]:
    """Every model field and method parameter in the dump, and the subset that looks secret."""
    every: set[str] = set()
    for method in dump["methods"]:
        schemas = method["schemas"]
        for side in ("accepts", "returns"):
            for model, schema in (schemas[side].get("$defs") or {}).items():
                for field in schema.get("properties") or {}:
                    every.add(f"{model}.{field}")
        for param in schemas["accepts"].get("properties") or {}:
            every.add(f"{method['name']}({param})")
    return every, {n for n in every if PATTERN.search(n.rsplit(".", 1)[-1].split("(")[-1].rstrip(")"))}


def listed(secrets: dict) -> tuple[set[str], set[str]]:
    secret: set[str] = set()
    for entry in secrets.get("secret", []):
        if "model" in entry:
            secret.add(f"{entry['model']}.{entry['field']}")
        else:
            secret.add(f"{entry['method']}({entry['param']})")
    return secret, set(secrets.get("not_secret", []))


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    with open(argv[1]) as f:
        dump = json.load(f)
    with open(argv[2], "rb") as f:
        secrets = tomllib.load(f)

    every, found = names(dump)
    secret, not_secret = listed(secrets)
    problems = []
    for name in sorted(found - secret - not_secret):
        problems.append(f"undecided: {name}")
    # A secret the pattern cannot see by name (a webhook `url`) may be listed; it must exist.
    for name in sorted((secret | not_secret) - every):
        problems.append(f"not in the dump: {name}")
    for name in sorted(secret & not_secret):
        problems.append(f"in both lists: {name}")
    for line in problems:
        print(line)
    if problems:
        print(f"{len(problems)} problem(s); decide each in {argv[2]}")
        return 1
    print(f"{len(found)} secret-looking names, all decided")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
