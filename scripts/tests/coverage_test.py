"""Run as `python3 -I scripts/tests/coverage_test.py` from the repository root."""

import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
SCRIPT = os.path.join(HERE, "..", "coverage.py")
MINI = os.path.join(ROOT, "crates", "truenas-api", "tests", "fixtures", "mini-dump.json")

# The fixture: core.ping (actions only), svc.one.query (+ svc.one.create/update/delete below),
# svc.two.create (a job, no query). The tests extend it in place as they need.
ONE_KIND = """
[[kind]]
kind = "Thing"
group = "storage"
plural = "things"
short = "tnth"
service = "svc.one"
identity = { field = "id", kind = "integer" }
create = "svc.one.create"
update = "svc.one.update"
delete = "svc.one.delete"
entry = "Entry"
data_bearing = false
status = "planned"
"""


def run(kinds_toml: str, *flags: str, dump: str = MINI, out_dir: str | None = None):
    with tempfile.TemporaryDirectory() as d:
        kinds = os.path.join(d, "kinds.toml")
        with open(kinds, "w") as f:
            f.write(kinds_toml)
        out = os.path.join(out_dir or d, "coverage.md")
        r = subprocess.run(
            [sys.executable, "-I", SCRIPT, dump, kinds, "--output", out, *flags],
            capture_output=True,
            text=True,
            check=False,
        )
        text = open(out).read() if os.path.exists(out) else ""
        return r, text


# A create/update body with a nested object, as `pool.dataset.create` has.
BODY_ACCEPTS = {
    "type": "object",
    "properties": {"data": {"$ref": "#/$defs/Body"}},
    "required": ["data"],
    "$defs": {
        "Body": {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "group": {"type": "integer"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "enc": {"$ref": "#/$defs/Enc"},
            },
        },
        "Enc": {"type": "object", "properties": {"passphrase": {"type": "string"}}},
    },
}
DELETE_ACCEPTS = {
    "type": "object",
    "properties": {"id": {"type": "integer"}, "options": {"$ref": "#/$defs/DelOpts"}},
    "required": ["id"],
    "$defs": {"DelOpts": {"type": "object", "properties": {"force": {"type": "boolean"}}}},
}


def dump_with(*method_names: str, job: bool = False, bodies: bool = False) -> str:
    """The fixture plus empty methods of the given names, written to a temp file. With `bodies`,
    `svc.one.create` takes BODY_ACCEPTS and `svc.one.delete` DELETE_ACCEPTS."""
    import json

    with open(MINI) as f:
        d = json.load(f)
    for name in method_names:
        accepts = {"type": "object", "properties": {}, "required": []}
        if bodies and name == "svc.one.create":
            accepts = BODY_ACCEPTS
        if bodies and name == "svc.one.delete":
            accepts = DELETE_ACCEPTS
        d["methods"].append(
            {
                "name": name,
                "roles": [],
                "doc": "",
                "job": job,
                "schemas": {
                    "accepts": accepts,
                    "returns": {"type": "object", "properties": {"result": {"type": "null"}}},
                },
            }
        )
    fd, path = tempfile.mkstemp(suffix=".json")
    with os.fdopen(fd, "w") as f:
        json.dump(d, f)
    return path


class CoverageTest(unittest.TestCase):
    def setUp(self):
        self.full = dump_with("svc.one.create", "svc.one.update", "svc.one.delete")

    def tearDown(self):
        os.unlink(self.full)

    def test_rejects_unknown_method(self):
        r, _ = run(ONE_KIND.replace("svc.one.delete", "svc.one.destroy"), dump=self.full)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("svc.one.destroy", r.stderr)

    def test_rejects_entry_model_missing(self):
        r, _ = run(ONE_KIND.replace('entry = "Entry"', 'entry = "Nope"'), dump=self.full)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("Nope", r.stderr)

    def test_coverage_marks_job_backed_kinds(self):
        path = dump_with("svc.one.create", "svc.one.update", "svc.one.delete", job=True)
        try:
            r, text = run(ONE_KIND, dump=path)
        finally:
            os.unlink(path)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        row = next(line for line in text.splitlines() if "`Thing`" in line)
        self.assertIn("job", row)
        r, text = run(ONE_KIND, dump=self.full)
        row = next(line for line in text.splitlines() if "`Thing`" in line)
        self.assertNotIn("job", row)

    def test_lists_uncovered_collections(self):
        # svc.one is a collection with no kind; core and svc.two are actions only.
        r, text = run("", dump=self.full)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertRegex(text, r"`svc\.one`.*uncovered collection")
        self.assertRegex(text, r"`core`.*actions only")
        self.assertRegex(text, r"`svc\.two`.*actions only")

    def test_collection_with_a_config_method_is_a_collection(self):
        # Like `app`: query + create + update + config. The kind has create, so the shape is collection.
        path = dump_with("svc.one.create", "svc.one.update", "svc.one.delete", "svc.one.config")
        try:
            r, text = run(ONE_KIND, dump=path)
        finally:
            os.unlink(path)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        row = next(line for line in text.splitlines() if "`Thing`" in line)
        self.assertIn("| collection |", row)

    def test_singleton_with_a_query_method_is_a_singleton(self):
        # Like `audit`: config + update + a query over something else; no create.
        path = dump_with("svc.one.update", "svc.one.config")
        singleton = (
            ONE_KIND.replace('identity = { field = "id", kind = "integer" }', 'identity = { kind = "singleton" }')
            .replace('create = "svc.one.create"\n', "")
            .replace('delete = "svc.one.delete"\n', 'config = "svc.one.config"\n')
        )
        try:
            r, text = run(singleton, dump=path)
        finally:
            os.unlink(path)
        self.assertEqual(r.returncode, 1, "fixture config returns no Entry model, so validation must fail: " + r.stdout)
        self.assertIn("Entry", r.stderr)

    def test_excluded_services_are_listed_with_their_reason(self):
        r, text = run('[[excluded]]\nservice = "svc.one"\nwhy = "left out on purpose"\n', dump=self.full)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertRegex(text, r"`svc\.one`.*left out on purpose")
        self.assertNotRegex(text, r"`svc\.one`.*uncovered")

    def test_kind_on_an_excluded_service_is_rejected(self):
        r, _ = run(ONE_KIND + '[[excluded]]\nservice = "svc.one"\nwhy = "no"\n', dump=self.full)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("svc.one", r.stderr)

    def test_custom_identity_skips_the_field_check(self):
        custom = ONE_KIND.replace('identity = { field = "id", kind = "integer" }', 'identity = { kind = "custom" }')
        r, text = run(custom, dump=self.full)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("`Thing`", text)
        r, _ = run(ONE_KIND.replace('kind = "integer"', 'kind = "uuid"'), dump=self.full)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("uuid", r.stderr)

    def test_overlay_vocabulary_is_checked_against_the_bodies(self):
        path = dump_with("svc.one.create", "svc.one.update", "svc.one.delete", bodies=True)
        try:
            good = ONE_KIND + (
                'refs = { group = "Thing", parent = "Thing" }\n'
                'secrets = ["enc.passphrase"]\nunordered = ["tags"]\nignore = ["group"]\n'
                'compare = { group = "id-of" }\nmatch_by = ["name"]\ndelete_options = "DelOpts"\n'
            )
            r, _ = run(good, dump=path)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            for bad, needle in [
                ('secrets = ["enc.key"]\n', "enc.key"),
                ('ignore = ["nope"]\n', "nope"),
                ('unordered = ["name.x"]\n', "name.x"),
                ('compare = { group = "fuzzy" }\n', "fuzzy"),
                ('compare = { gruop = "id-of" }\n', "gruop"),
                ('refs = { group = "Other" }\n', "Other"),
                ('refs = { grp = "Thing" }\n', "grp"),
                ('match_by = ["label"]\n', "label"),
                ('delete_options = "Wrong"\n', "Wrong"),
            ]:
                r, _ = run(ONE_KIND + bad, dump=path)
                self.assertEqual(r.returncode, 1, bad + r.stdout + r.stderr)
                self.assertIn(needle, r.stderr, bad)
        finally:
            os.unlink(path)

    def test_delete_options_need_a_delete_method(self):
        r, _ = run(ONE_KIND.replace('delete = "svc.one.delete"\n', "") + 'delete_options = "DelOpts"\n', dump=self.full)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("delete_options", r.stderr)

    def test_check_mode_detects_stale_file(self):
        with tempfile.TemporaryDirectory() as d:
            r, _ = run(ONE_KIND, dump=self.full, out_dir=d)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            r, _ = run(ONE_KIND, "--check", dump=self.full, out_dir=d)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            with open(os.path.join(d, "coverage.md"), "a") as f:
                f.write("stale\n")
            r, _ = run(ONE_KIND, "--check", dump=self.full, out_dir=d)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)


    def test_observe_only_and_hooks_are_validated_and_printed(self):
        kind = ONE_KIND.replace('status = "planned"', 'status = "implemented"\nobserve_only = "commit/checkin needs a design"\nafter_update = ["ui-restart", "service-reload:ssh"]')
        r, text = run(kind, dump=self.full)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("observe-only: commit/checkin needs a design", text)
        bad = ONE_KIND.replace('status = "planned"', 'status = "implemented"\nafter_update = ["reboot"]')
        r, _ = run(bad, dump=self.full)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("after_update", r.stderr)


if __name__ == "__main__":
    unittest.main()
