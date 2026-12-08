#!/usr/bin/env python3
"""Put a release's CHANGELOG.md section into the chart as artifacthub.io/changes.

Artifact Hub shows a chart version's changelog from the `artifacthub.io/changes` annotation,
not from CHANGELOG.md. The publish workflow runs this before `helm package` so the annotation
is generated from the changelog and never maintained by hand:

    scripts/chart-changes.py 0.2.0            # rewrite charts/truenas-operator/Chart.yaml
    scripts/chart-changes.py 0.2.0 --check    # only verify the section exists and parses

Keep a Changelog headings map onto Artifact Hub kinds: Added, Changed, Deprecated, Removed,
Fixed and Security. Each bullet becomes one entry; continuation lines are joined.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHANGELOG = ROOT / "CHANGELOG.md"
CHART = ROOT / "charts" / "truenas-operator" / "Chart.yaml"
KINDS = {"added", "changed", "deprecated", "removed", "fixed", "security"}


def section(version: str) -> str:
    text = CHANGELOG.read_text()
    # 0.0.0 is the pre-release workspace version: its changes are the Unreleased section.
    heading = "Unreleased" if version == "0.0.0" else version
    m = re.search(rf"^## \[{re.escape(heading)}\][^\n]*\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        sys.exit(f"CHANGELOG.md has no '## [{heading}]' section")
    return m.group(1)


def entries(body: str) -> list[dict]:
    out, kind, current = [], None, None

    def flush():
        if current is not None:
            out.append({"kind": kind, "description": " ".join(current.split())})

    for line in body.splitlines():
        if line.startswith("### "):
            flush(); current = None
            kind = line[4:].strip().lower()
            if kind not in KINDS:
                sys.exit(f"unknown changelog heading '{line[4:].strip()}'; expected one of {sorted(KINDS)}")
        elif line.startswith("- "):
            flush(); current = line[2:]
        elif line.startswith("  ") and current is not None:
            current += " " + line.strip()
        else:
            flush(); current = None
    flush()
    if not out:
        sys.exit("changelog section has no bullet entries")
    return out


def main() -> None:
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    version = sys.argv[1]
    changes = entries(section(version))
    if "--check" in sys.argv:
        print(f"{len(changes)} changelog entries for {version}")
        return
    import yaml  # only the write path needs PyYAML; --check runs on a bare runner

    chart = yaml.safe_load(CHART.read_text())
    if chart["version"] != version:
        sys.exit(f"Chart.yaml version is {chart['version']}, not {version}")
    chart.setdefault("annotations", {})["artifacthub.io/changes"] = yaml.safe_dump(
        changes, sort_keys=False, allow_unicode=True, width=1000
    )
    CHART.write_text(yaml.safe_dump(chart, sort_keys=False, allow_unicode=True, width=1000))
    print(f"wrote {len(changes)} entries to {CHART.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
