#!/usr/bin/env python3
"""Turn the chart's CRDs into JSON schemas editors and validators can load.

Writes, under the output directory:

  crds.yaml                                   the CRDs, plain (no Helm directives)
  schemas/<group>/<kind>_<version>.json       one schema per kind, the layout kubeconform and
                                              kubectl-validate expect ({{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json)
  schemas/all.json                            one schema matching any of the kinds by apiVersion
                                              and kind, for editors that take one schema per file glob
  schemas/index.json                          the list of kinds and their schema paths

Usage: crd-schemas.py <crds.yaml> <output dir>
"""

import json
import pathlib
import sys

import yaml


def plain_yaml(text: str) -> str:
    return "\n".join(line for line in text.splitlines() if not line.startswith("{{"))


def close_objects(node) -> None:
    """Kubernetes rejects unknown fields itself, so CRD schemas leave objects open; editors need
    `additionalProperties: false` to flag a misspelt key. Objects that preserve unknown fields,
    or declare none, stay open."""
    if isinstance(node, dict):
        if (
            node.get("properties")
            and "additionalProperties" not in node
            and not node.get("x-kubernetes-preserve-unknown-fields")
        ):
            node["additionalProperties"] = False
        for v in node.values():
            close_objects(v)
    elif isinstance(node, list):
        for v in node:
            close_objects(v)


def to_json_schema(crd: dict, version: dict) -> dict:
    """The version's openAPIV3Schema with the envelope fields a manifest has."""
    schema = json.loads(json.dumps(version["schema"]["openAPIV3Schema"]))
    close_objects(schema)
    group = crd["spec"]["group"]
    kind = crd["spec"]["names"]["kind"]
    api_version = f"{group}/{version['name']}"
    props = schema.setdefault("properties", {})
    props["apiVersion"] = {"type": "string", "const": api_version}
    props["kind"] = {"type": "string", "const": kind}
    props.setdefault(
        "metadata",
        {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "namespace": {"type": "string"},
                "labels": {"type": "object", "additionalProperties": {"type": "string"}},
                "annotations": {"type": "object", "additionalProperties": {"type": "string"}},
            },
            "required": ["name"],
        },
    )
    required = set(schema.get("required", []))
    required.update(["apiVersion", "kind", "metadata"])
    schema["required"] = sorted(required)
    schema["$schema"] = "http://json-schema.org/draft-07/schema#"
    schema["$id"] = f"{group}/{kind.lower()}_{version['name']}.json"
    schema["title"] = kind
    return schema


def main() -> None:
    src, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    text = plain_yaml(src.read_text())
    crds = [d for d in yaml.safe_load_all(text) if d and d.get("kind") == "CustomResourceDefinition"]
    out.mkdir(parents=True, exist_ok=True)
    (out / "crds.yaml").write_text(text.strip() + "\n")
    index = []
    any_of = []
    for crd in crds:
        group = crd["spec"]["group"]
        kind = crd["spec"]["names"]["kind"]
        for version in crd["spec"]["versions"]:
            schema = to_json_schema(crd, version)
            rel = pathlib.Path("schemas") / group / f"{kind.lower()}_{version['name']}.json"
            (out / rel).parent.mkdir(parents=True, exist_ok=True)
            (out / rel).write_text(json.dumps(schema, indent=2, sort_keys=True) + "\n")
            index.append({"group": group, "kind": kind, "version": version["name"], "schema": str(rel)})
            any_of.append({"$ref": f"{group}/{kind.lower()}_{version['name']}.json"})
    (out / "schemas" / "all.json").write_text(
        json.dumps(
            {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "title": "Any truenas-operator resource",
                "oneOf": any_of,
            },
            indent=2,
        )
        + "\n"
    )
    (out / "schemas" / "index.json").write_text(json.dumps(index, indent=2) + "\n")
    print(f"{len(index)} schemas written to {out}")


if __name__ == "__main__":
    main()
