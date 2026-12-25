//! `truenasctl diff` against the mock box, through the built binary.

use std::{
    fs,
    path::Path,
    process::{self, Output},
};

use assert_cmd::Command;
use serde_json::{Value, json};
use truenas_mock::{MockBox, Reply, TEST_KEY};
use truenas_operator::{for_each_kind, kind::Kind, kinds::*};

fn command(m: &MockBox, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("truenasctl").unwrap();
    cmd.env_clear()
        .env("TRUENAS_URL", m.url())
        .env("TRUENAS_USER", "admin")
        .env("TRUENAS_API_KEY", TEST_KEY)
        .env("RUST_LOG", "info")
        .args(args);
    cmd
}

fn run(m: &MockBox, args: &[&str]) -> Output {
    command(m, args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The `git` CLI in `repo`, isolated from the user's and the system's configuration.
fn git(repo: &Path, args: &[&str]) {
    let out = process::Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Every kind's read method answers with nothing.
fn empty_box(m: &MockBox) {
    macro_rules! register {
        ($k:ident) => {
            m.on(<$k as Kind>::METHODS.read.name, |_| Reply::ok(json!([])));
        };
    }
    for_each_kind!(register);
    m.on("system.version", |_| Reply::ok(json!("TrueNAS-25.10.5")));
    m.on("system.info", |_| {
        Reply::ok(json!({"hostname": "nas.example.test"}))
    });
}

/// A query method over `entries`: the entries matching every `[field, "=", value]` filter.
fn table(m: &MockBox, method: &str, entries: Value) {
    m.on(method, move |params| {
        let filters = params
            .first()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let rows: Vec<Value> = entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                filters
                    .iter()
                    .all(|f| f[1] == json!("=") && e.get(f[0].as_str().unwrap()) == Some(&f[2]))
            })
            .cloned()
            .collect();
        Reply::ok(Value::Array(rows))
    });
}

fn box_dataset(name: &str) -> Value {
    json!({"id": name, "name": name, "type": "FILESYSTEM", "user_properties": {},
           "compression": {"parsed": "LZ4", "value": "LZ4", "rawvalue": "lz4", "source": "LOCAL"}})
}

fn doc(kind: &str, group: &str, name: &str, spec: &str) -> String {
    format!(
        "---\napiVersion: {group}.truenas.vcc.sh/v1alpha1\nkind: {kind}\nmetadata:\n  name: {name}\nspec:\n  providerConfigRef:\n    name: nas\n{spec}"
    )
}

fn dataset(name: &str, for_provider: &str, extra: &str) -> String {
    doc(
        "Dataset",
        "storage",
        name,
        &format!("  forProvider:\n{for_provider}{extra}"),
    )
}

fn paused(text: &str) -> String {
    text.replace(
        "metadata:\n",
        "metadata:\n  annotations:\n    truenas.vcc.sh/paused: \"true\"\n",
    )
}

fn ssh() -> String {
    doc(
        "SshSettings",
        "system",
        "ssh",
        "  forProvider:\n    tcpport: 22\n",
    )
}

fn user(spec: &str, extra: &str) -> String {
    doc(
        "User",
        "accounts",
        "alice",
        &format!("  forProvider:\n    username: alice\n    full_name: Alice\n{spec}{extra}"),
    )
}

/// A box holding tank/media, tank/films, tank/photos, alice (with password hashes) and ssh.
fn stocked_box(m: &MockBox) {
    empty_box(m);
    table(
        m,
        "pool.dataset.query",
        json!([
            box_dataset("tank/media"),
            box_dataset("tank/films"),
            box_dataset("tank/photos")
        ]),
    );
    table(
        m,
        "user.query",
        json!([{"id": 3, "username": "alice", "full_name": "Alice", "shell": "/usr/bin/bash",
                "unixhash": "not-a-real-hash", "smbhash": "not-a-real-hash"}]),
    );
    m.on("ssh.config", |_| {
        Reply::ok(json!({"id": 1, "tcpport": 22, "passwordauth": false}))
    });
}

/// One resource per row kind against [`stocked_box`].
fn every_kind(dir: &Path) {
    write(dir, "system/ssh.yaml", &ssh());
    write(
        dir,
        "accounts/alice.yaml",
        &user(
            "    passwordSecretRef:\n      name: alice-pw\n      key: password\n",
            "",
        ),
    );
    write(
        dir,
        "storage/datasets.yaml",
        &[
            dataset("backups", "    name: tank/backups\n", ""),
            dataset("media", "    name: tank/media\n    compression: ZSTD\n", ""),
            dataset(
                "films",
                "    name: tank/films\n    compression: ZSTD\n",
                "  managementPolicies: [Observe]\n",
            ),
            dataset(
                "archive",
                "    name: tank/archive\n",
                "  managementPolicies: [Observe]\n",
            ),
            paused(&dataset("photos", "    name: tank/photos\n", "")),
        ]
        .concat(),
    );
    write(
        dir,
        "storage/snapshots.yaml",
        &doc(
            "SnapshotTask",
            "storage",
            "hourly",
            "  forProvider:\n    naming_schema: auto-%Y\n    datasetRef:\n      name: nowhere\n",
        ),
    );
}

/// The message of the row whose symbol, kind and name start `head`.
fn row<'a>(out: &'a str, head: &str) -> &'a str {
    out.lines()
        .find_map(|l| {
            l.strip_prefix(head)
                .filter(|rest| rest.starts_with("  "))
                .map(str::trim_start)
        })
        .unwrap_or_else(|| panic!("no row {head:?} in:\n{out}"))
}

/// The box was never contacted: no login, no call (`connections` alone counts only open
/// ones, and the process has exited).
fn refused_before_connecting(m: &MockBox) {
    assert_eq!(m.connections(), 0, "refused before connecting");
    assert!(
        m.received().is_empty(),
        "refused before connecting: {:?}",
        m.received()
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>()
    );
}

fn no_writes(m: &MockBox) {
    for r in m.received() {
        let method = r.method.as_str();
        assert!(
            !(method.ends_with(".create")
                || method.ends_with(".update")
                || method.ends_with(".delete")),
            "diff wrote: {method}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_of_every_kind_and_the_summary() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    every_kind(dir.path());

    let out = run(&m, &["diff", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);

    assert_eq!(row(&text, "+ Dataset backups"), "create");
    assert_eq!(row(&text, "~ Dataset media"), "update: /compression");
    assert_eq!(
        row(&text, "~ Dataset films"),
        "drift at /compression; policy forbids update"
    );
    assert!(!row(&text, "! Dataset archive").is_empty());
    assert_eq!(row(&text, ". Dataset photos"), "paused; in sync");
    assert_eq!(row(&text, "= SshSettings ssh"), "in sync");
    assert_eq!(row(&text, "= User alice"), "in sync");
    assert!(
        text.contains("= User alice") && text.contains("\n  · not compared: password (Secret)\n"),
        "{text}"
    );
    assert_eq!(
        row(&text, "? SnapshotTask hourly"),
        "waits on Dataset nowhere (not in DIR)"
    );
    assert!(
        text.ends_with(
            "\nPlan: 1 to create, 1 to update, 1 drift not corrected, 1 missing, 1 waiting, \
             0 undecidable, 1 paused, 0 removed (0 destroy, 0 blocked, 0 refused), 2 in sync, 0 failed\n"
        ),
        "{text}"
    );
    assert!(!text.contains("not-a-real-hash"), "{text}");
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_code_flag() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    every_kind(dir.path());
    let out = run(&m, &["diff", dir.path().to_str().unwrap(), "--exit-code"]);
    assert_eq!(out.status.code(), Some(6), "{}", stderr(&out));

    let clean = tempfile::tempdir().unwrap();
    write(clean.path(), "ssh.yaml", &ssh());
    write(
        clean.path(),
        "photos.yaml",
        &paused(&dataset(
            "photos",
            "    name: tank/photos\n    compression: ZSTD\n",
            "",
        )),
    );
    let out = run(&m, &["diff", clean.path().to_str().unwrap(), "--exit-code"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        row(&stdout(&out), ". Dataset photos"),
        "paused; the box differs at /compression"
    );
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn json_shape() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    every_kind(dir.path());

    let out = run(
        &m,
        &[
            "diff",
            dir.path().to_str().unwrap(),
            "--format",
            "json",
            "--verbose",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(!text.contains("unixhash"), "{text}");
    assert!(!text.contains("not-a-real-hash"), "{text}");
    let plan: Value = serde_json::from_str(&text).unwrap();

    let mut actions: Vec<&str> = plan["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["action"].as_str().unwrap())
        .collect();
    actions.sort_unstable();
    assert_eq!(
        actions,
        [
            "create", "drift", "in_sync", "in_sync", "missing", "paused", "update", "waiting"
        ]
    );
    let media = plan["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "media")
        .unwrap();
    assert_eq!(media["fields"], json!(["/compression"]));
    assert_eq!(media["values"][0]["pointer"], "/compression");
    let alice = plan["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "alice")
        .unwrap();
    assert_eq!(alice["not_compared"], json!(["/password"]));
    let mut keys: Vec<&str> = plan["summary"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "blocked",
            "create",
            "destroy",
            "drift",
            "errors",
            "in_sync",
            "missing",
            "paused",
            "refused",
            "removed",
            "undecidable",
            "update",
            "waiting"
        ]
    );
    assert_eq!(plan["summary"]["in_sync"], 2);

    let out = run(
        &m,
        &["diff", dir.path().to_str().unwrap(), "--format", "yaml"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let plan: Value = serde_yaml_ng::from_str(&stdout(&out)).unwrap();
    assert_eq!(plan["summary"]["create"], 1);
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn verbose_never_prints_a_hash() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "alice.yaml",
        &user(
            "    shell: /usr/bin/zsh\n",
            "  managementPolicies: [Observe]\n",
        ),
    );

    let out = run(&m, &["diff", dir.path().to_str().unwrap(), "--verbose"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(
        row(&text, "~ User alice"),
        "drift at /shell; policy forbids update"
    );
    assert!(
        text.contains("\n    /shell: \"/usr/bin/bash\" → \"/usr/bin/zsh\"\n"),
        "{text}"
    );
    for format in ["text", "json", "yaml"] {
        let out = run(
            &m,
            &[
                "diff",
                dir.path().to_str().unwrap(),
                "--verbose",
                "--format",
                format,
            ],
        );
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        for output in [stdout(&out), stderr(&out)] {
            assert!(!output.contains("unixhash"), "{format}: {output}");
            assert!(!output.contains("smbhash"), "{format}: {output}");
            assert!(!output.contains("not-a-real-hash"), "{format}: {output}");
        }
    }
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn several_provider_configs_are_refused_without_the_flag() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "a.yaml",
        &dataset("one", "    name: tank/one\n", "").replace("name: nas", "name: first"),
    );
    write(
        dir.path(),
        "b.yaml",
        &dataset("two", "    name: tank/two\n", "").replace("name: nas", "name: second"),
    );

    let out = run(&m, &["diff", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("first") && err.contains("second"), "{err}");
    assert!(err.contains("--provider-config"), "{err}");
    refused_before_connecting(&m);

    let out = run(
        &m,
        &[
            "diff",
            dir.path().to_str().unwrap(),
            "--provider-config",
            "first",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(row(&text, "+ Dataset one"), "create");
    assert!(!text.contains("Dataset two"), "{text}");

    // A name no resource uses is an error, not an empty plan.
    let out = run(
        &m,
        &[
            "diff",
            dir.path().to_str().unwrap(),
            "--provider-config",
            "frist",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("frist") && err.contains("first") && err.contains("second"),
        "{err}"
    );
    assert!(stdout(&out).is_empty(), "{}", stdout(&out));
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_misspelled_provider_config_stops_before_connecting() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ssh.yaml", &ssh());

    let out = run(
        &m,
        &[
            "diff",
            dir.path().to_str().unwrap(),
            "--provider-config",
            "nsa",
        ],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("nsa"), "{}", stderr(&out));
    refused_before_connecting(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reference_cycle_stops_before_connecting() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "cycle.yaml",
        &[
            dataset("a", "    name: a\n    parentRef:\n      name: b\n", ""),
            dataset("b", "    name: b\n    parentRef:\n      name: a\n", ""),
        ]
        .concat(),
    );

    let out = run(&m, &["diff", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("cycle"), "{}", stderr(&out));
    refused_before_connecting(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn stdin_stream() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let text = [ssh(), dataset("backups", "    name: tank/backups\n", "")].concat();

    let out = command(&m, &["diff", "-"])
        .write_stdin(text.clone())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let rows = stdout(&out);
    assert_eq!(row(&rows, "+ Dataset backups"), "create");
    assert_eq!(row(&rows, "= SshSettings ssh"), "in sync");

    let before = m.received().len();
    let out = command(&m, &["diff", "-", "--base"])
        .write_stdin(text)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("--base needs a directory"),
        "{}",
        stderr(&out)
    );
    assert_eq!(m.received().len(), before, "refused before connecting");
}

#[tokio::test(flavor = "multi_thread")]
async fn base_reports_removals() {
    let m = MockBox::start().await;
    empty_box(&m);
    table(
        &m,
        "pool.dataset.query",
        json!([
            box_dataset("tank/kept"),
            box_dataset("tank/scratch"),
            box_dataset("tank/old")
        ]),
    );
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    write(
        root,
        "truenas/kept.yaml",
        &dataset("kept", "    name: tank/kept\n", ""),
    );
    write(
        root,
        "truenas/scratch.yaml",
        &dataset(
            "scratch",
            "    name: tank/scratch\n",
            "  deletionPolicy: Orphan\n",
        ),
    );
    write(
        root,
        "truenas/old.yaml",
        &dataset(
            "old",
            "    name: tank/old\n",
            "  deletionPolicy: Delete\n  deleteOptions:\n    recursive: true\n",
        ),
    );
    write(
        root,
        "truenas/archive.yaml",
        &dataset("archive", "    name: tank/archive\n", ""),
    );
    // Outside DIR: never part of either side.
    write(
        root,
        "elsewhere/other.yaml",
        &dataset("other", "    name: tank/other\n", ""),
    );
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "resources"]);
    // Uncommitted: two files deleted and one resource renamed.
    fs::remove_file(root.join("truenas/scratch.yaml")).unwrap();
    fs::remove_file(root.join("truenas/old.yaml")).unwrap();
    write(
        root,
        "truenas/archive.yaml",
        &dataset("archive2", "    name: tank/archive\n", ""),
    );

    let out = command(&m, &["diff", "truenas", "--base"])
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(row(&text, "= Dataset kept"), "in sync");
    assert_eq!(row(&text, "+ Dataset archive2"), "create");
    assert_eq!(
        row(&text, "- Dataset archive"),
        "removed: nothing on the box"
    );
    assert_eq!(
        row(&text, "- Dataset scratch"),
        "removed: orphan, box keeps tank/scratch"
    );
    assert_eq!(
        row(&text, "- Dataset old"),
        "removed: destroy tank/old on the box, recursive, data-bearing"
    );
    assert!(!text.contains("other"), "{text}");
    assert!(
        text.ends_with(
            "\nPlan: 1 to create, 0 to update, 0 drift not corrected, 0 missing, 0 waiting, \
             0 undecidable, 0 paused, 3 removed (1 destroy, 0 blocked, 0 refused), 1 in sync, 0 failed\n"
        ),
        "{text}"
    );

    // An explicit ref, and --base=REF form.
    let out = command(&m, &["diff", "truenas", "--base=main", "--exit-code"])
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(6), "{}", stderr(&out));
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn base_outside_a_repository_is_a_usage_error() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ssh.yaml", &ssh());

    let out = run(&m, &["diff", dir.path().to_str().unwrap(), "--base"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("--base"), "{}", stderr(&out));
    refused_before_connecting(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn role_errors_exit_four() {
    let m = MockBox::start().await;
    empty_box(&m);
    for method in ["ssh.config", "pool.dataset.query"] {
        m.on(method, |_| Reply::errname("EACCES", "Not authorized"));
    }
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ssh.yaml", &ssh());
    write(
        dir.path(),
        "backups.yaml",
        &dataset("backups", "    name: tank/backups\n", ""),
    );
    // Waits on the denied dataset: never reaches the box, so it does not mask the exit code.
    write(
        dir.path(),
        "hourly.yaml",
        &doc(
            "SnapshotTask",
            "storage",
            "hourly",
            "  forProvider:\n    naming_schema: auto-%Y\n    datasetRef:\n      name: backups\n",
        ),
    );

    for extra in [&[][..], &["--exit-code"][..]] {
        let mut args = vec!["diff", dir.path().to_str().unwrap()];
        args.extend_from_slice(extra);
        let out = run(&m, &args);
        assert_eq!(out.status.code(), Some(4), "{extra:?}: {}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("! SshSettings ssh"), "{text}");
        assert!(text.contains("! Dataset backups"), "{text}");
        assert!(text.contains("? SnapshotTask hourly"), "{text}");
        assert!(text.ends_with("0 in sync, 2 failed\n"), "{extra:?}: {text}");
    }
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_without_match_fields_needs_the_annotation() {
    let m = MockBox::start().await;
    empty_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "snap.yaml",
        &doc(
            "Snapshot",
            "storage",
            "s1",
            "  forProvider:\n    dataset: tank/a\n    name: s1\n",
        ),
    );

    let out = run(&m, &["diff", dir.path().to_str().unwrap(), "--exit-code"]);
    assert_eq!(out.status.code(), Some(6), "{}", stderr(&out));
    assert_eq!(
        row(&stdout(&out), "? Snapshot s1"),
        "no external-name annotation in git and the kind has no match fields"
    );
    assert!(m.received_for("pool.snapshot.query").is_empty());
    no_writes(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_for_dir_is_a_usage_error() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ssh.yaml", &ssh());
    let file = dir.path().join("ssh.yaml");

    let out = run(&m, &["diff", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert_eq!(
        err.lines()
            .filter(|l| l.starts_with("truenasctl:"))
            .collect::<Vec<_>>(),
        ["truenasctl: DIR is a file; pass the directory, or - for stdin"],
        "{err}"
    );
    refused_before_connecting(&m);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_document_stops_before_connecting() {
    let m = MockBox::start().await;
    stocked_box(&m);
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "bad.yaml",
        &doc("Bogus", "storage", "x", "  forProvider: {}\n"),
    );

    let out = run(&m, &["diff", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("bad.yaml") && err.contains("Bogus"), "{err}");
    refused_before_connecting(&m);
}
