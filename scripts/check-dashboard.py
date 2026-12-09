#!/usr/bin/env python3
"""Check that the rendered chart's dashboard ConfigMap holds valid Grafana dashboard JSON.

Usage: check-dashboard.py <rendered manifests yaml>

Helm re-indents the JSON into the ConfigMap; this parses it back out and checks the keys a
Grafana sidecar needs, so a dashboard edit that breaks the rendering fails in CI rather than
in Grafana.
"""
import json
import sys

import yaml

KEY = "truenas-operator.json"


def check(docs):
    """The dashboard in `docs` (parsed manifests), or the reason there is none."""
    configmaps = [
        d for d in docs if d and d.get("kind") == "ConfigMap" and KEY in d.get("data", {})
    ]
    if len(configmaps) != 1:
        return None, f"expected one dashboard ConfigMap, found {len(configmaps)}"
    try:
        dashboard = json.loads(configmaps[0]["data"][KEY])
    except json.JSONDecodeError as e:
        return None, f"dashboard JSON does not parse: {e}"
    if not isinstance(dashboard, dict):
        return None, "dashboard JSON is not an object"
    for key in ("uid", "title", "panels"):
        if key not in dashboard:
            return None, f"dashboard JSON lacks {key!r}"
    return dashboard, None


def main():
    [path] = sys.argv[1:]
    with open(path) as f:
        docs = list(yaml.safe_load_all(f))
    dashboard, problem = check(docs)
    if problem:
        sys.exit(problem)
    print(f"dashboard ok: {dashboard['title']!r}, {len(dashboard['panels'])} panels")


if __name__ == "__main__":
    main()
