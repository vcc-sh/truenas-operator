"""Run as `python3 -I scripts/tests/lint_secrets_test.py` from the repository root."""

import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
LINT = os.path.join(HERE, "..", "lint-secrets.py")

DUMP = {
    "version": "v0",
    "methods": [
        {
            "name": "thing.create",
            "schemas": {
                "accepts": {
                    "type": "object",
                    "properties": {"data": {"$ref": "#/$defs/ThingCreate"}, "token": {"type": "string"}},
                    "$defs": {
                        "ThingCreate": {
                            "type": "object",
                            "properties": {"name": {"type": "string"}, "password": {"type": "string"}},
                        }
                    },
                },
                "returns": {"type": "object", "properties": {"result": {"type": "null"}}},
            },
        }
    ],
}


def run(secrets_toml: str):
    with tempfile.TemporaryDirectory() as d:
        spec = os.path.join(d, "spec.json")
        toml = os.path.join(d, "secrets.toml")
        with open(spec, "w") as f:
            json.dump(DUMP, f)
        with open(toml, "w") as f:
            f.write(secrets_toml)
        return subprocess.run(
            [sys.executable, "-I", LINT, spec, toml], capture_output=True, text=True, check=False
        )


class LintSecretsTest(unittest.TestCase):
    def test_unlisted_secret_field_fails_naming_it(self):
        r = run('[[secret]]\nmethod = "thing.create"\nparam = "token"\n')
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("ThingCreate.password", r.stdout)
        self.assertNotIn("thing.create(token)", r.stdout)

    def test_every_match_listed_passes(self):
        r = run(
            'not_secret = ["thing.create(token)"]\n'
            '[[secret]]\nmodel = "ThingCreate"\nfield = "password"\n'
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_pattern_catches_common_spellings(self):
        import importlib.util

        spec = importlib.util.spec_from_file_location("lint_secrets", LINT)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        for name in ("api_key", "passwd", "sed_passwd", "dhchap_key", "encryption_key", "host_rsa_key",
                     "service_key", "encryption_salt", "service_account_credentials", "webhook_url"):
            self.assertIsNotNone(mod.PATTERN.search(name), name)

    def test_stale_entry_fails(self):
        r = run(
            'not_secret = ["thing.create(token)"]\n'
            '[[secret]]\nmodel = "ThingCreate"\nfield = "password"\n'
            '[[secret]]\nmodel = "Gone"\nfield = "password"\n'
        )
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("Gone.password", r.stdout)


if __name__ == "__main__":
    unittest.main()
