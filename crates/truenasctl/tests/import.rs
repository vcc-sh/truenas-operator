//! `truenasctl export` then `truenasctl import` against the mock box, through the built binary.

use std::{fs, path::Path, process::Output};

use assert_cmd::Command;
use serde_json::{Value, json};
use truenas_mock::{MockBox, Reply, TEST_KEY};
use truenas_operator::{for_each_kind, kind::Kind, kinds::*};

fn export(m: &MockBox, dir: &Path, extra: &[&str]) -> Output {
    let mut cmd = Command::cargo_bin("truenasctl").unwrap();
    cmd.env_clear()
        .env("TRUENAS_URL", m.url())
        .env("TRUENAS_USER", "admin")
        .env("TRUENAS_API_KEY", TEST_KEY)
        .args(["export", "--out", dir.to_str().unwrap()])
        .args(extra);
    cmd.output().unwrap()
}

fn import(export: &Path, out: &Path, extra: &[&str]) -> Output {
    let mut cmd = Command::cargo_bin("truenasctl").unwrap();
    cmd.env_clear()
        .env("RUST_LOG", "info")
        .args([
            "import",
            export.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .args(extra);
    cmd.output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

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

fn documents(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.split("\n---\n")
        .chain(text.strip_prefix("---\n").into_iter().take(0))
        .map(|d| d.trim_start_matches("---\n"))
        .filter(|d| !d.trim().is_empty())
        .map(|d| serde_yaml_ng::from_str(d).unwrap_or_else(|e| panic!("{d}: {e}")))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn export_then_import_round_trips_into_adopting_resources() {
    let m = MockBox::start().await;
    empty_box(&m);
    let ds = |name: &str| {
        json!({
            "id": name, "name": name, "type": "FILESYSTEM", "pool": "tank", "mountpoint": format!("/mnt/{name}"),
            "compression": {"parsed": "zstd", "rawvalue": "zstd", "value": "ZSTD", "source": "LOCAL"},
            "atime": {"parsed": true, "rawvalue": "on", "value": "ON", "source": "INHERITED"},
            "user_properties": {}
        })
    };
    m.on("pool.dataset.query", move |_| {
        Reply::ok(json!([
            {"id": "tank", "name": "tank", "type": "FILESYSTEM", "pool": "tank", "user_properties": {}},
            ds("tank/media"), ds("tank/a_b"), ds("tank/a-b"), ds("tank/csi/v1").as_object().map(|o| {
                let mut o = o.clone();
                o.insert("user_properties".into(), json!({"democratic-csi:csi_share_id": {"value": "pvc-1", "source": "LOCAL"}}));
                Value::Object(o)
            }).unwrap()
        ]))
    });
    m.on("pool.snapshottask.query", |_| {
        Reply::ok(json!([
            {"id": 4, "dataset": "tank/media", "recursive": false, "lifetime_value": 2, "lifetime_unit": "WEEK",
             "naming_schema": "auto-%Y-%m-%d", "schedule": {"minute": "0", "hour": "0", "dom": "*", "month": "*", "dow": "*"}, "enabled": true},
            {"id": 5, "dataset": "tank/csi/v1", "recursive": false, "lifetime_value": 2, "lifetime_unit": "WEEK",
             "naming_schema": "csi-%Y-%m-%d", "schedule": {"minute": "0", "hour": "0", "dom": "*", "month": "*", "dow": "*"}, "enabled": true}
        ]))
    });
    m.on("cloudsync.credentials.query", |_| {
        Reply::ok(json!([{"id": 2, "name": "b2", "provider": {"type": "B2", "account": "0001", "key": "not-a-real-key"}}]))
    });
    m.on("staticroute.query", |_| {
        Reply::ok(json!([{"id": 1, "destination": "10.0.0.0/8", "gateway": "192.0.2.1", "description": ""}]))
    });
    m.on("ssh.config", |_| {
        Reply::ok(json!({"id": 1, "tcpport": 22, "passwordauth": false, "bindiface": []}))
    });
    m.on("service.query", |_| {
        Reply::ok(
            json!([{"id": 11, "service": "ssh", "enable": true, "state": "RUNNING", "pids": [1]}]),
        )
    });
    m.on("app.query", |_| {
        Reply::ok(
            json!([{"id": "whoami", "name": "whoami", "state": "RUNNING", "custom_app": true,
                          "config": {"services": {"w": {"image": "x", "ports": ["53:53"]}}}}]),
        )
    });

    let tmp = tempfile::tempdir().unwrap();
    let export_dir = tmp.path().join("export");
    let out = export(&m, &export_dir, &["--include-app-compose"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let manifests = tmp.path().join("manifests");
    let out = import(
        &export_dir,
        &manifests,
        &[
            "--namespace",
            "truenas-system",
            "--management-policies",
            "*",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    // Datasets: two colliding slugs become two resources, each adopting its own object.
    let datasets = documents(&manifests.join("datasets.yaml"));
    let names: Vec<&str> = datasets
        .iter()
        .map(|d| d["metadata"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(datasets.len(), 3, "{names:?}");
    let by_ext = |ext: &str| {
        datasets
            .iter()
            .find(|d| d["metadata"]["annotations"]["truenas.vcc.sh/external-name"] == ext)
            .unwrap_or_else(|| panic!("no dataset adopting {ext}: {names:?}"))
    };
    assert_ne!(
        by_ext("tank/a_b")["metadata"]["name"],
        by_ext("tank/a-b")["metadata"]["name"]
    );
    let media = by_ext("tank/media");
    assert_eq!(media["spec"]["managementPolicies"], json!(["*"]));
    assert_eq!(media["metadata"]["namespace"], "truenas-system");
    assert_eq!(media["spec"]["forProvider"]["compression"], "ZSTD");

    // A reference to an exported object becomes a Ref; one to a skipped (CSI) dataset stays raw.
    let tasks = documents(&manifests.join("snapshottasks.yaml"));
    let media_task = tasks
        .iter()
        .find(|t| t["spec"]["forProvider"]["datasetRef"].is_object())
        .unwrap();
    assert_eq!(
        media_task["spec"]["forProvider"]["datasetRef"]["name"],
        media["metadata"]["name"]
    );
    let csi_task = tasks
        .iter()
        .find(|t| t["spec"]["forProvider"]["dataset"] == "tank/csi/v1")
        .unwrap();
    assert!(csi_task["spec"]["forProvider"].get("datasetRef").is_none());
    assert!(
        stderr(&out).contains("names no exported"),
        "{}",
        stderr(&out)
    );

    // Secrets: a ref and a stub key, never a value.
    let creds = documents(&manifests.join("cloudcredentials.yaml"));
    assert_eq!(
        creds[0]["spec"]["forProvider"]["provider"]["keySecretRef"]["name"],
        "truenas-secrets"
    );
    let secrets = documents(&manifests.join("secrets.yaml"));
    assert_eq!(secrets[0]["kind"], "Secret");
    assert_eq!(
        secrets[0]["stringData"]["cloudcredentials-b2-provider-key"],
        ""
    );
    let header = fs::read_to_string(manifests.join("secrets.yaml")).unwrap();
    assert!(header.starts_with("# Stub"), "{header}");

    // An observe-only kind stays Observe whatever was asked; a singleton is named after its kind.
    let routes = documents(&manifests.join("staticroutes.yaml"));
    assert_eq!(routes[0]["spec"]["managementPolicies"], json!(["Observe"]));
    let ssh = documents(&manifests.join("sshsettings.yaml"));
    assert_eq!(ssh[0]["metadata"]["name"], "sshsettings");
    assert!(ssh[0]["metadata"].get("annotations").is_none());

    // The hand-written kinds come out as their own forProvider shapes.
    let services = documents(&manifests.join("systemservices.yaml"));
    assert_eq!(
        services[0]["spec"]["forProvider"],
        json!({"service": "ssh", "enable": true, "running": true})
    );
    let apps = documents(&manifests.join("apps.yaml"));
    let compose = apps[0]["spec"]["forProvider"]["compose"].as_str().unwrap();
    assert!(
        compose.contains("\"53:53\""),
        "a YAML 1.1 scalar is quoted: {compose}"
    );
    assert_eq!(apps[0]["spec"]["forProvider"]["state"], "RUNNING");

    for entry in fs::read_dir(&manifests).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(
            !text.contains("not-a-real"),
            "a secret value reached a manifest: {text}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_the_operator_does_not_know_is_refused_by_the_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let out = import(
        tmp.path(),
        &tmp.path().join("m"),
        &["--management-policies", "Bogus"],
    );
    assert_ne!(out.status.code(), Some(0));
    assert!(stderr(&out).contains("Bogus"), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn import_refuses_a_directory_that_is_not_an_export() {
    let tmp = tempfile::tempdir().unwrap();
    let out = import(tmp.path(), &tmp.path().join("m"), &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("box.yaml"), "{}", stderr(&out));
}
