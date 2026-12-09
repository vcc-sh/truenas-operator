#!/usr/bin/env python3
"""scripts/crd-schemas.py: one schema per kind, objects closed, the index complete."""
import importlib.util
import json
import pathlib
import sys
import tempfile
import unittest

import yaml

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
SPEC = importlib.util.spec_from_file_location("crd_schemas", ROOT / "scripts" / "crd-schemas.py")
crd_schemas = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(crd_schemas)

CRDS = ROOT / "charts" / "truenas-operator" / "templates" / "crds.yaml"


def kinds_in_chart() -> set[str]:
    text = crd_schemas.plain_yaml(CRDS.read_text())
    return {
        d["spec"]["names"]["kind"]
        for d in yaml.safe_load_all(text)
        if d and d.get("kind") == "CustomResourceDefinition"
    }


class CrdSchemas(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.out = pathlib.Path(tempfile.mkdtemp())
        sys.argv = ["crd-schemas.py", str(CRDS), str(cls.out)]
        crd_schemas.main()
        cls.index = json.loads((cls.out / "schemas" / "index.json").read_text())

    def test_one_schema_per_kind(self):
        kinds = kinds_in_chart()
        self.assertGreater(len(kinds), 80, "the chart carries every kind plus ProviderConfig")
        self.assertEqual({e["kind"] for e in self.index}, kinds)
        for entry in self.index:
            path = self.out / entry["schema"]
            self.assertTrue(path.is_file(), entry)
            self.assertEqual(entry["schema"], f"schemas/{entry['group']}/{entry['kind'].lower()}_{entry['version']}.json")

    def test_closed_objects_and_envelope(self):
        dataset = next(e for e in self.index if e["kind"] == "Dataset")
        schema = json.loads((self.out / dataset["schema"]).read_text())
        self.assertEqual(schema["properties"]["apiVersion"]["const"], "storage.truenas.vcc.sh/v1alpha1")
        self.assertEqual(schema["properties"]["kind"]["const"], "Dataset")
        self.assertIn("metadata", schema["required"])
        spec = schema["properties"]["spec"]
        self.assertIs(spec["additionalProperties"], False, "a misspelt spec key is flagged")
        self.assertIs(spec["properties"]["forProvider"]["additionalProperties"], False)
        self.assertNotIn("additionalProperties", spec["properties"]["deleteOptions"].get("properties", {}).get("missing", {}))

    def test_preserve_unknown_fields_stay_open(self):
        for entry in self.index:
            schema = json.loads((self.out / entry["schema"]).read_text())
            at_provider = schema["properties"].get("status", {}).get("properties", {}).get("atProvider")
            if at_provider and at_provider.get("x-kubernetes-preserve-unknown-fields"):
                self.assertNotIn("additionalProperties", at_provider, entry["kind"])

    def test_all_json_and_plain_crds(self):
        every = json.loads((self.out / "schemas" / "all.json").read_text())
        self.assertEqual(len(every["oneOf"]), len(self.index))
        plain = (self.out / "crds.yaml").read_text()
        self.assertNotIn("{{", plain)
        self.assertEqual(len(list(yaml.safe_load_all(plain))), len(self.index))


if __name__ == "__main__":
    unittest.main()
