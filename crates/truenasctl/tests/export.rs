//! `truenasctl export` against the mock box, through the built binary.

use std::{fs, process::Output};

use assert_cmd::Command;
use serde_json::json;
use truenas_mock::{MockBox, Reply, TEST_KEY};
use truenas_operator::{for_each_kind, kind::Kind, kinds::*};

fn run(m: &MockBox, args: &[&str]) -> Output {
    let mut cmd = Command::cargo_bin("truenasctl").unwrap();
    cmd.env_clear()
        .env("TRUENAS_URL", m.url())
        .env("TRUENAS_USER", "admin")
        .env("TRUENAS_API_KEY", TEST_KEY)
        .env("RUST_LOG", "info")
        .args(args);
    cmd.output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Every kind's read method answers with nothing, so an export walks the whole surface.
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

#[tokio::test(flavor = "multi_thread")]
async fn export_writes_one_file_per_object_and_prunes_stale_ones() {
    let m = MockBox::start().await;
    empty_box(&m);
    m.on("pool.dataset.query", |_| {
        Reply::ok(json!([
            {"id": "tank", "name": "tank", "type": "FILESYSTEM", "user_properties": {}},
            {"id": "tank/media", "name": "tank/media", "type": "FILESYSTEM", "user_properties": {},
             "encryption_options": {"passphrase": "not-a-real-passphrase"}},
            {"id": "tank/csi/v1", "name": "tank/csi/v1", "type": "FILESYSTEM",
             "user_properties": {"democratic-csi:csi_share_id": {"value": "pvc-1", "source": "LOCAL"}}}
        ]))
    });
    m.on("user.query", |_| {
        Reply::ok(json!([
            {"id": 1, "username": "root", "builtin": true, "unixhash": "not-a-real-hash"},
            {"id": 3, "username": "alice", "builtin": false, "unixhash": "not-a-real-hash", "smbhash": "not-a-real-hash"}
        ]))
    });
    m.on("ssh.config", |_| {
        Reply::ok(json!({"id": 1, "tcpport": 22, "passwordauth": false}))
    });
    // A previous export (it holds box.yaml) with a stale file and a file of the user's own.
    let out = tempfile::tempdir().unwrap();
    let dir = out.path();
    fs::create_dir_all(dir.join("datasets")).unwrap();
    fs::write(dir.join("box.yaml"), "version: TrueNAS-25.10.5\n").unwrap();
    fs::write(dir.join("datasets/gone.yaml"), "name: gone\n").unwrap();
    fs::write(dir.join("README"), "mine\n").unwrap();

    let result = run(&m, &["export", "--out", dir.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));

    let media = fs::read_to_string(dir.join("datasets/tank-media.yaml")).unwrap();
    assert!(media.contains("name: tank/media"), "{media}");
    assert!(
        !dir.join("datasets/tank.yaml").exists(),
        "pool roots are the system's"
    );
    assert!(
        !dir.join("datasets/tank-csi-v1.yaml").exists(),
        "CSI datasets are skipped"
    );
    assert!(
        !dir.join("datasets/gone.yaml").exists(),
        "stale files are pruned"
    );
    assert_eq!(fs::read_to_string(dir.join("README")).unwrap(), "mine\n");
    assert!(dir.join("users/alice.yaml").exists());
    assert!(
        !dir.join("users/root.yaml").exists(),
        "builtin users are skipped"
    );
    let ssh = fs::read_to_string(dir.join("sshsettings/sshsettings.yaml")).unwrap();
    assert!(ssh.contains("tcpport: 22"), "{ssh}");
    let about = fs::read_to_string(dir.join("box.yaml")).unwrap();
    assert!(
        about.contains("TrueNAS-25.10.5") && about.contains("nas.example.test"),
        "{about}"
    );
    assert!(
        dir.join("groups").is_dir(),
        "a kind directory exists even when empty"
    );

    // Nothing secret reaches disk.
    for entry in walkdir(dir) {
        let text = fs::read_to_string(&entry).unwrap();
        assert!(
            !text.contains("not-a-real"),
            "{} holds a secret: {text}",
            entry.display()
        );
    }
    let err = stderr(&result);
    assert!(err.contains("skipped"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_that_is_neither_empty_nor_an_export_is_refused() {
    let m = MockBox::start().await;
    empty_box(&m);
    let out = tempfile::tempdir().unwrap();
    fs::create_dir_all(out.path().join("apps")).unwrap();
    fs::write(out.path().join("apps/mine.yaml"), "kind: Deployment\n").unwrap();
    let result = run(&m, &["export", "--out", out.path().to_str().unwrap()]);
    assert_ne!(result.status.code(), Some(0));
    assert!(stderr(&result).contains("box.yaml"), "{}", stderr(&result));
    assert!(
        out.path().join("apps/mine.yaml").exists(),
        "nothing was pruned"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_compose_is_written_only_with_its_flag() {
    let m = MockBox::start().await;
    empty_box(&m);
    m.on("app.query", |_| {
        Reply::ok(json!([{
            "id": "whoami", "name": "whoami", "state": "RUNNING", "custom_app": true,
            "config": {"services": {"w": {"environment": {"TOKEN": "not-a-real-token"}}}}
        }]))
    });
    let out = tempfile::tempdir().unwrap();
    let result = run(&m, &["export", "--out", out.path().to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    let app = fs::read_to_string(out.path().join("apps/whoami.yaml")).unwrap();
    assert!(
        !app.contains("not-a-real") && !app.contains("config"),
        "{app}"
    );
    let result = run(
        &m,
        &[
            "export",
            "--out",
            out.path().to_str().unwrap(),
            "--include-app-compose",
        ],
    );
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    let app = fs::read_to_string(out.path().join("apps/whoami.yaml")).unwrap();
    assert!(app.contains("TOKEN"), "{app}");
}

#[tokio::test(flavor = "multi_thread")]
async fn include_flags_lift_the_skip_rules() {
    let m = MockBox::start().await;
    empty_box(&m);
    m.on("pool.dataset.query", |_| {
        Reply::ok(json!([
            {"id": "tank", "name": "tank", "user_properties": {}},
            {"id": "tank/csi/v1", "name": "tank/csi/v1",
             "user_properties": {"democratic-csi:csi_share_id": {"value": "pvc-1", "source": "LOCAL"}}}
        ]))
    });
    let out = tempfile::tempdir().unwrap();
    let dir = out.path();
    let result = run(
        &m,
        &[
            "export",
            "--out",
            dir.to_str().unwrap(),
            "--include-system",
            "--include-csi",
        ],
    );
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert!(dir.join("datasets/tank.yaml").exists());
    assert!(dir.join("datasets/tank-csi-v1.yaml").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kind_the_key_cannot_read_is_reported_and_skipped() {
    let m = MockBox::start().await;
    empty_box(&m);
    m.on("user.query", |_| Reply::errname("EPERM", "Not authorized"));
    let out = tempfile::tempdir().unwrap();
    let result = run(&m, &["export", "--out", out.path().to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert!(
        stderr(&result).contains("not exported"),
        "{}",
        stderr(&result)
    );
    assert!(
        !out.path().join("users").exists()
            || fs::read_dir(out.path().join("users"))
                .unwrap()
                .next()
                .is_none()
    );
}

fn walkdir(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else {
            out.push(path);
        }
    }
    out
}
