#!/usr/bin/env python3
"""Extract one API version from a middleware API dump.

    scripts/slice-dump.py DUMP VERSION OUT

The dump (from scripts/dump-api.sh) holds every API version the middleware serves; the crate
vendors exactly one. The slice is that version's element of the dump's `versions` list,
unmodified, re-serialized with a stable layout so the vendored file diffs line by line.
"""
import json
import sys


def slice_dump(dump: dict, version: str) -> dict:
    """Return the entry of `dump["versions"]` whose version is `version`.

    Raises KeyError listing the available versions when it is absent.
    """
    versions = {v["version"]: v for v in dump["versions"]}
    if version not in versions:
        raise KeyError(f"{version} is not in the dump; available: {', '.join(versions)}")
    return versions[version]


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    dump_path, version, out_path = argv[1:]
    with open(dump_path) as f:
        dump = json.load(f)
    try:
        chosen = slice_dump(dump, version)
    except KeyError as e:
        print(e.args[0], file=sys.stderr)
        return 1
    with open(out_path, "w") as f:
        json.dump(chosen, f, indent=1, sort_keys=False)
        f.write("\n")
    print(f"{version}: {len(chosen['methods'])} methods, {len(chosen['events'])} events -> {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
