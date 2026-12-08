import json
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "slice-dump.py")

FIXTURE = {
    "versions": [
        {"version": "v1.0.0", "version_title": "v1.0.0", "methods": [{"name": "a.b"}], "events": []},
        {"version": "v2.0.0", "version_title": "v2.0.0 (current)", "methods": [{"name": "a.b"}, {"name": "a.c"}], "events": [{"name": "e"}]},
    ]
}


class SliceDump(unittest.TestCase):
    def run_script(self, version):
        with tempfile.TemporaryDirectory() as d:
            dump = os.path.join(d, "dump.json")
            out = os.path.join(d, "out.json")
            with open(dump, "w") as f:
                json.dump(FIXTURE, f)
            p = subprocess.run([sys.executable, "-I", SCRIPT, dump, version, out], capture_output=True, text=True)
            data = json.load(open(out)) if os.path.exists(out) else None
            return p, data

    def test_slice_contains_only_the_requested_version(self):
        p, data = self.run_script("v2.0.0")
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(data["version"], "v2.0.0")
        self.assertEqual([m["name"] for m in data["methods"]], ["a.b", "a.c"])
        self.assertNotIn("versions", data)

    def test_missing_version_exits_1_and_names_the_available_ones(self):
        p, data = self.run_script("v3.0.0")
        self.assertEqual(p.returncode, 1)
        self.assertIsNone(data)
        self.assertIn("v1.0.0", p.stderr)
        self.assertIn("v2.0.0", p.stderr)


if __name__ == "__main__":
    unittest.main()
