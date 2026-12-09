#!/usr/bin/env python3
"""Tests for check-dashboard.py: run with `python3 -I scripts/tests/check_dashboard_test.py`."""
import importlib.util
import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("check_dashboard", HERE.parent / "check-dashboard.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


def configmap(data):
    return {"kind": "ConfigMap", "data": {mod.KEY: data}}


def test_a_rendered_dashboard_passes():
    dashboard, problem = mod.check([None, configmap(json.dumps({"uid": "x", "title": "T", "panels": []}))])
    assert problem is None, problem
    assert dashboard["title"] == "T"


def test_a_missing_configmap_is_named():
    _, problem = mod.check([{"kind": "Deployment"}])
    assert problem == "expected one dashboard ConfigMap, found 0"


def test_broken_json_is_named():
    _, problem = mod.check([configmap("{not json")])
    assert problem.startswith("dashboard JSON does not parse")


def test_a_dashboard_without_panels_is_refused():
    _, problem = mod.check([configmap(json.dumps({"uid": "x", "title": "T"}))])
    assert problem == "dashboard JSON lacks 'panels'"


def test_the_charts_own_dashboard_passes():
    path = HERE.parent.parent / "charts/truenas-operator/dashboards/truenas-operator.json"
    dashboard, problem = mod.check([configmap(path.read_text())])
    assert problem is None, problem
    assert dashboard["uid"] == "truenas-operator"
    exprs = [t["expr"] for p in dashboard["panels"] for t in p.get("targets", []) if "expr" in t]
    assert exprs, "no queries"
    assert all("truenas_" in e or "container_" in e or "kube_" in e for e in exprs), exprs


if __name__ == "__main__":
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
    for t in tests:
        t()
    print(f"{len(tests)} tests passed")
    sys.exit(0)
