//! `truenasctl` against the mock box, through the built binary.

use std::process::Output;

use assert_cmd::Command;
use serde_json::{Value, json};
use truenas_mock::{MockBox, Reply, TEST_KEY, job_item};

fn run(m: &MockBox, key: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::cargo_bin("truenasctl").unwrap();
    cmd.env_clear()
        .env("TRUENAS_URL", m.url())
        .env("TRUENAS_USER", "admin")
        .args(args);
    if let Some(k) = key {
        cmd.env("TRUENAS_API_KEY", k);
    }
    cmd.output().unwrap()
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn info_prints_version_hostname_api_and_roles() {
    let m = MockBox::start().await;
    m.on("system.info", |_| {
        Reply::ok(json!({ "hostname": "nas.example.test" }))
    });
    let out = run(&m, Some(TEST_KEY), &["info"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v = stdout_json(&out);
    assert_eq!(v["version"], "TrueNAS-25.10.5");
    assert_eq!(v["hostname"], "nas.example.test");
    assert_eq!(v["api"], "v25.10.5");
    assert_eq!(v["username"], "admin");
    assert_eq!(v["roles"], json!(["FULL_ADMIN"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn info_names_the_missing_role_when_system_info_is_denied() {
    let m = MockBox::start().await;
    m.on("system.info", |_| Reply::errname("EPERM", "Not authorized"));
    let out = run(&m, Some(TEST_KEY), &["info"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out)["hostname"], "<READONLY_ADMIN needed>");
}

#[tokio::test(flavor = "multi_thread")]
async fn yaml_output_is_available() {
    let m = MockBox::start().await;
    let out = run(
        &m,
        Some(TEST_KEY),
        &["--output", "yaml", "call", "system.version"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "TrueNAS-25.10.5"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn call_rejects_bad_params_offline() {
    let m = MockBox::start().await;
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "pool.dataset.create", r#"[{"name": 5}]"#],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("name"), "{}", stderr(&out));
    assert!(
        m.received().is_empty(),
        "nothing was sent: {:?}",
        m.received()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn call_with_no_validate_sends_anyway() {
    let m = MockBox::start().await;
    m.on("pool.dataset.create", |_| {
        Reply::ok(json!({ "id": "tank/x" }))
    });
    let out = run(
        &m,
        Some(TEST_KEY),
        &[
            "call",
            "--no-validate",
            "pool.dataset.create",
            r#"[{"name": 5}]"#,
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out)["id"], "tank/x");
}

#[tokio::test(flavor = "multi_thread")]
async fn call_job_without_wait_prints_job_id_and_with_wait_prints_result() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(
            42,
            "SUCCESS",
            json!({ "done": true }),
            None
        )]))
    });
    let out = run(&m, Some(TEST_KEY), &["call", "core.job_wait", "[7]"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out), json!({ "job": 42 }));
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "--wait", "core.job_wait", "[7]"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out), json!({ "done": true }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_job_exits_3() {
    let m = MockBox::start().await;
    m.on("core.job_wait", |_| Reply::ok(json!(42)));
    m.on("core.get_jobs", |_| {
        Reply::ok(json!([job_item(42, "FAILED", json!(null), Some("boom"))]))
    });
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "--wait", "core.job_wait", "[7]"],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("boom"), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn call_roles_sends_nothing() {
    let m = MockBox::start().await;
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "--roles", "pool.dataset.create"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let v = stdout_json(&out);
    assert_eq!(v["roles"], json!(["DATASET_WRITE"]));
    assert_eq!(v["granted"], true);
    assert_eq!(v["session_roles"], json!(["FULL_ADMIN"]));
    let methods: Vec<String> = m.received().iter().map(|r| r.method.clone()).collect();
    assert_eq!(
        methods,
        [
            "core.set_options",
            "auth.login_ex",
            "core.subscribe",
            "auth.logout"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn role_denied_exits_4_and_api_error_exits_2() {
    let m = MockBox::start().await;
    m.on("pool.dataset.create", |_| {
        Reply::errname("EPERM", "Not authorized")
    });
    m.on("pool.dataset.delete", |_| {
        Reply::errname("EINVAL", "does not exist")
    });
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "pool.dataset.create", r#"[{"name": "tank/x"}]"#],
    );
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    let out = run(
        &m,
        Some(TEST_KEY),
        &["call", "pool.dataset.delete", r#"["tank/x"]"#],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("does not exist"), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_method_is_a_usage_error() {
    let m = MockBox::start().await;
    let out = run(&m, Some(TEST_KEY), &["call", "no.such.method"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("no.such.method"), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_key_is_a_config_error() {
    let m = MockBox::start().await;
    let out = run(&m, None, &["info"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("API key missing: set TRUENAS_API_KEY or TRUENAS_API_KEY_FILE"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_key_is_reported_without_echoing_it() {
    let m = MockBox::start().await;
    let out = run(&m, Some("hunter2-key"), &["info"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!stderr(&out).contains("hunter2-key"), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("authentication failed"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_api_version_exits_5() {
    let m = MockBox::start().await;
    m.require_version("/api/v99.0.0");
    let out = run(&m, Some(TEST_KEY), &["info"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("v25.10.5"), "{}", stderr(&out));
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_list_wait_abort_and_logs() {
    let m = MockBox::start().await;
    m.on("core.get_jobs", |p| {
        let mut item = job_item(9, "SUCCESS", json!("ok"), None);
        item["logs_excerpt"] = json!("line one\nline two");
        if p[0] == json!([["state", "=", "RUNNING"]]) {
            Reply::ok(json!([]))
        } else {
            Reply::ok(json!([item]))
        }
    });
    m.on("core.job_abort", |_| Reply::ok(json!(null)));
    let out = run(&m, Some(TEST_KEY), &["jobs", "list"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out)[0]["id"], 9);
    let out = run(&m, Some(TEST_KEY), &["jobs", "list", "--state", "RUNNING"]);
    assert_eq!(stdout_json(&out), json!([]));
    let out = run(&m, Some(TEST_KEY), &["jobs", "wait", "9"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout_json(&out), json!("ok"));
    let out = run(&m, Some(TEST_KEY), &["jobs", "abort", "9"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(m.received_for("core.job_abort")[0].params, vec![json!(9)]);
    let out = run(&m, Some(TEST_KEY), &["jobs", "logs", "9"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "line one\nline two\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_list_rejects_an_unknown_state_offline() {
    let m = MockBox::start().await;
    let out = run(&m, Some(TEST_KEY), &["jobs", "list", "--state", "Succes"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("Succes"), "{}", stderr(&out));
    assert!(
        m.received().is_empty(),
        "nothing was sent: {:?}",
        m.received()
    );
}
