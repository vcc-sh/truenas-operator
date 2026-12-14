//! The generic `External` and `SystemService` against the mock box.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use truenas_api::{Client, Credentials, Endpoint, ReconnectConfig, job::JobId, secret::Secret};
use truenas_mock::{MockBox, Reply, TEST_KEY, job_item};
use truenas_operator::{
    Error,
    external::{Deletion, External, ExternalContext, JobBracket, NoBracket, call},
    kind::Method,
    kinds::{
        App, Dataset, Group, SnapshotTask, SshSettings, SystemGeneralSettings, SystemService,
        Tunable, User,
    },
    reconcile::update_with_hooks,
};

async fn context(m: &MockBox) -> ExternalContext {
    let client = Client::builder(
        Endpoint::parse(&m.url()).unwrap(),
        Credentials {
            username: "admin".into(),
            api_key: Secret::new(TEST_KEY),
        },
    )
    .call_timeout(Duration::from_millis(500))
    .reconnect(ReconnectConfig {
        initial: Duration::from_millis(50),
        max: Duration::from_millis(200),
        give_up_after: None,
    })
    .connect()
    .await
    .unwrap();
    ExternalContext {
        client,
        job_timeout: Duration::from_secs(2),
    }
}

fn params(m: &MockBox, method: &str) -> Vec<Vec<Value>> {
    m.received_for(method)
        .into_iter()
        .map(|r| r.params)
        .collect()
}

#[tokio::test]
async fn observe_queries_by_identity_and_returns_the_first_entry() {
    let m = MockBox::start().await;
    m.on("pool.dataset.query", |p| {
        if p[0] == json!([["id", "=", "tank/media"]]) {
            Reply::ok(json!([{"id": "tank/media", "name": "tank/media", "type": "FILESYSTEM"}]))
        } else {
            Reply::ok(json!([]))
        }
    });
    let cx = context(&m).await;
    let found = Dataset::observe(&cx, "tank/media").await.unwrap().unwrap();
    assert_eq!(found["type"], "FILESYSTEM");
    assert_eq!(
        Dataset::external_name_of(&found).as_deref(),
        Some("tank/media")
    );
    assert!(Dataset::observe(&cx, "tank/other").await.unwrap().is_none());
    assert_eq!(
        params(&m, "pool.dataset.query")[0],
        vec![
            json!([["id", "=", "tank/media"]]),
            json!({"extra": {"retrieve_children": false}})
        ],
        "a dataset is queried without its child tree, which would otherwise land in status"
    );
}

#[tokio::test]
async fn find_queries_a_dataset_without_its_children() {
    let m = MockBox::start().await;
    m.on("pool.dataset.query", |_| Reply::ok(json!([])));
    let cx = context(&m).await;
    assert!(
        Dataset::find(&cx, &json!({"name": "tank/media"}))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        params(&m, "pool.dataset.query")[0][1],
        json!({"extra": {"retrieve_children": false}})
    );
}

#[tokio::test]
async fn an_integer_identity_is_sent_as_a_number() {
    let m = MockBox::start().await;
    m.on("user.query", |_| {
        Reply::ok(json!([{"id": 41, "username": "s"}]))
    });
    let cx = context(&m).await;
    let found = User::observe(&cx, "41").await.unwrap().unwrap();
    assert_eq!(User::external_name_of(&found).as_deref(), Some("41"));
    assert_eq!(params(&m, "user.query")[0][0], json!([["id", "=", 41]]));
    let err = User::observe(&cx, "x").await.unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err}");
    assert_eq!(params(&m, "user.query").len(), 1);
}

#[tokio::test]
async fn create_returning_an_id_is_followed_by_an_observe() {
    let m = MockBox::start().await;
    m.on("group.create", |_| Reply::ok(json!(7)));
    m.on("group.query", |p| {
        assert_eq!(p[0], json!([["id", "=", 7]]));
        Reply::ok(json!([{"id": 7, "name": "media", "gid": 3000}]))
    });
    let cx = context(&m).await;
    let created = Group::create(&cx, json!({"name": "media"}), &mut NoBracket)
        .await
        .unwrap();
    assert_eq!(created["gid"], 3000);
    assert_eq!(
        params(&m, "group.create")[0],
        vec![json!({"name": "media"})]
    );
    assert_eq!(params(&m, "group.query").len(), 1);
}

#[tokio::test]
async fn an_entry_result_is_not_reobserved() {
    let m = MockBox::start().await;
    m.on("pool.dataset.create", |_| {
        Reply::ok(json!({"id": "tank/x", "name": "tank/x"}))
    });
    m.on("pool.dataset.update", |p| {
        Reply::ok(json!({"id": p[0], "comments": p[1]["comments"]}))
    });
    let cx = context(&m).await;
    let created = Dataset::create(&cx, json!({"name": "tank/x"}), &mut NoBracket)
        .await
        .unwrap();
    assert_eq!(created["id"], "tank/x");
    let updated = Dataset::update(&cx, "tank/x", json!({"comments": "hi"}))
        .await
        .unwrap();
    assert_eq!(updated["comments"], "hi");
    assert_eq!(
        params(&m, "pool.dataset.update")[0],
        vec![json!("tank/x"), json!({"comments": "hi"})]
    );
    assert!(params(&m, "pool.dataset.query").is_empty());
}

#[tokio::test]
async fn a_singleton_observes_with_config_and_updates_without_an_id() {
    let m = MockBox::start().await;
    m.on("ssh.config", |_| Reply::ok(json!({"id": 1, "tcpport": 22})));
    m.on("ssh.update", |p| {
        Reply::ok(json!({"id": 1, "tcpport": p[0]["tcpport"]}))
    });
    let cx = context(&m).await;
    let got = SshSettings::observe(&cx, "ssh").await.unwrap().unwrap();
    assert_eq!(got["tcpport"], 22);
    assert_eq!(params(&m, "ssh.config")[0], Vec::<Value>::new());
    let updated = SshSettings::update(&cx, "ssh", json!({"tcpport": 2222}))
        .await
        .unwrap();
    assert_eq!(updated["tcpport"], 2222);
    assert_eq!(params(&m, "ssh.update")[0], vec![json!({"tcpport": 2222})]);
    assert!(SshSettings::external_name_of(&got).is_none());
}

struct Recorder(Arc<Mutex<Vec<(JobId, bool)>>>);

impl JobBracket for Recorder {
    async fn record(&mut self, id: JobId) -> Result<(), Error> {
        self.0.lock().unwrap().push((id, true));
        Ok(())
    }
}

#[tokio::test]
async fn a_job_method_records_the_id_before_waiting() {
    let m = MockBox::start().await;
    m.on("fake.job", |_| Reply::ok(json!(99)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_by_jobs = seen.clone();
    m.on("core.get_jobs", move |_| {
        assert!(
            !seen_by_jobs.lock().unwrap().is_empty(),
            "the job id must be recorded before it is awaited"
        );
        Reply::ok(json!([job_item(
            99,
            "SUCCESS",
            json!({"id": "tank/x"}),
            None
        )]))
    });
    let cx = context(&m).await;
    let method = Method {
        name: "fake.job",
        job: true,
    };
    let mut bracket = Recorder(seen.clone());
    let result = call(&cx, &method, vec![json!({})], &mut bracket)
        .await
        .unwrap();
    assert_eq!(result, json!({"id": "tank/x"}));
    assert_eq!(seen.lock().unwrap().as_slice(), &[(JobId(99), true)]);
}

#[tokio::test]
async fn delete_passes_options_verbatim_and_maps_absence() {
    let m = MockBox::start().await;
    m.on("pool.dataset.delete", |p| {
        if p[0] == "tank/gone" {
            Reply::errname("ENOENT", "Dataset tank/gone does not exist")
        } else if p[0] == "tank/null" {
            Reply::ok(Value::Null)
        } else {
            Reply::ok(json!(true))
        }
    });
    // Absence is decided by a query, not by the delete's error text.
    m.on("pool.dataset.query", |p| {
        if p[0].to_string().contains("tank/gone") {
            Reply::ok(json!([]))
        } else {
            Reply::ok(json!([{"id": "tank/x", "name": "tank/x"}]))
        }
    });
    let cx = context(&m).await;
    assert_eq!(
        Dataset::delete(&cx, "tank/x", Some(json!({"recursive": true})))
            .await
            .unwrap(),
        Deletion::Deleted
    );
    assert_eq!(
        params(&m, "pool.dataset.delete")[0],
        vec![json!("tank/x"), json!({"recursive": true})]
    );
    assert_eq!(
        Dataset::delete(&cx, "tank/gone", None).await.unwrap(),
        Deletion::AlreadyGone
    );
    assert_eq!(
        params(&m, "pool.dataset.delete")[1],
        vec![json!("tank/gone")]
    );
    // `kerberos.realm.delete` and friends answer `null` on success; absence is an ENOENT error.
    assert_eq!(
        Dataset::delete(&cx, "tank/null", None).await.unwrap(),
        Deletion::Deleted
    );
}

/// A dataset delete removes the dataset's shares first; one removed moments earlier by its own
/// controller fails the whole delete with an ENOENT about the share, while the dataset is still
/// there. Only a query of the object itself may turn a delete error into absence.
#[tokio::test]
async fn a_delete_error_about_another_object_is_not_absence() {
    let m = MockBox::start().await;
    m.on("pool.dataset.delete", |_| {
        Reply::errname("ENOENT", "SharingSMB 33 does not exist")
    });
    m.on("pool.dataset.query", |_| {
        Reply::ok(json!([{"id": "tank/x", "name": "tank/x"}]))
    });
    let cx = context(&m).await;
    let err = Dataset::delete(&cx, "tank/x", Some(json!({"recursive": true})))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api(truenas_api::Error::Api(api)) if api.reason.as_deref() == Some("SharingSMB 33 does not exist")),
        "{err:?}"
    );
    assert_eq!(params(&m, "pool.dataset.query").len(), 1);
}

/// The same error with the object really gone (a dataset deleted by hand mid-reconcile) is
/// absence, and so is any other delete error once the query comes back empty.
#[tokio::test]
async fn a_delete_error_with_the_object_gone_is_absence() {
    let m = MockBox::start().await;
    m.on("pool.dataset.delete", |_| {
        Reply::errname("EBUSY", "dataset is busy")
    });
    m.on("pool.dataset.query", |_| Reply::ok(json!([])));
    let cx = context(&m).await;
    assert_eq!(
        Dataset::delete(&cx, "tank/x", Some(json!({"recursive": true})))
            .await
            .unwrap(),
        Deletion::AlreadyGone
    );
}

#[tokio::test]
async fn a_role_refusal_is_reported_as_such() {
    let m = MockBox::start().await;
    m.on("pool.dataset.delete", |_| {
        Reply::errname("EPERM", "not allowed")
    });
    let cx = context(&m).await;
    let err = Dataset::delete(&cx, "tank/x", None).await.unwrap_err();
    assert!(
        matches!(&err, Error::Role { method } if method == "pool.dataset.delete"),
        "{err}"
    );
}

#[tokio::test]
async fn system_service_starts_when_running_is_wanted() {
    let m = MockBox::start().await;
    let started = Arc::new(Mutex::new(false));
    let flag = started.clone();
    m.on("service.query", move |_| {
        let state = if *flag.lock().unwrap() {
            "RUNNING"
        } else {
            "STOPPED"
        };
        Reply::ok(json!([{"id": 11, "service": "ssh", "enable": true, "state": state, "pids": []}]))
    });
    let flag = started.clone();
    m.on("service.start", move |_| {
        *flag.lock().unwrap() = true;
        Reply::ok(json!(true))
    });
    let cx = context(&m).await;
    let observed = SystemService::observe(&cx, "ssh").await.unwrap().unwrap();
    let desired = json!({"service": "ssh", "enable": true, "running": true});
    let drift = SystemService::drift(&desired, &observed);
    assert_eq!(drift, ["/running"]);
    let body = truenas_operator::compare::update_body(&desired, &drift);
    let after = SystemService::update(&cx, "ssh", body).await.unwrap();
    assert_eq!(after["state"], "RUNNING");
    assert_eq!(
        params(&m, "service.start"),
        vec![vec![json!("ssh"), json!({"silent": false})]]
    );
    assert!(params(&m, "service.update").is_empty());
    assert!(params(&m, "service.stop").is_empty());
    assert!(SystemService::drift(&desired, &after).is_empty());
}

#[tokio::test]
async fn find_matches_every_match_by_field() {
    let m = MockBox::start().await;
    m.on("pool.snapshottask.query", |p| {
        assert_eq!(
            p[0],
            json!([
                ["dataset", "=", "tank/media"],
                ["naming_schema", "=", "auto-%Y%m%d"]
            ])
        );
        Reply::ok(json!([{"id": 3, "dataset": "tank/media", "naming_schema": "auto-%Y%m%d"}]))
    });
    let cx = context(&m).await;
    let found = SnapshotTask::find(
        &cx,
        &json!({"dataset": "tank/media", "naming_schema": "auto-%Y%m%d", "enabled": true}),
    )
    .await
    .unwrap();
    assert_eq!(
        SnapshotTask::external_name_of(&found.unwrap()).as_deref(),
        Some("3")
    );
    assert!(
        SnapshotTask::find(&cx, &json!({"dataset": "tank/media"}))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(params(&m, "pool.snapshottask.query").len(), 1);
}

#[tokio::test]
async fn ui_restart_follows_a_successful_update_only() {
    let m = MockBox::start().await;
    m.on("system.general.update", |p| {
        if p[0]["ui_port"] == 8080 {
            Reply::ok(json!({"id": 1, "ui_port": 8080}))
        } else {
            Reply::errname("EINVAL", "bad port")
        }
    });
    m.on("system.general.ui_restart", |_| Reply::ok(json!(null)));
    let cx = context(&m).await;
    let updated =
        update_with_hooks::<SystemGeneralSettings>(&cx, "system.general", json!({"ui_port": 8080}))
            .await
            .unwrap();
    assert_eq!(updated["ui_port"], 8080);
    assert_eq!(
        params(&m, "system.general.ui_restart"),
        vec![vec![json!({})]]
    );
    assert!(
        update_with_hooks::<SystemGeneralSettings>(&cx, "system.general", json!({"ui_port": 1}))
            .await
            .is_err()
    );
    assert_eq!(
        params(&m, "system.general.ui_restart").len(),
        1,
        "no restart after a failed update"
    );
}

#[tokio::test]
async fn a_failed_hook_is_reported_as_such() {
    let m = MockBox::start().await;
    m.on("system.general.update", |_| {
        Reply::ok(json!({"id": 1, "ui_port": 8080}))
    });
    m.on("system.general.ui_restart", |_| {
        Reply::errname("EFAULT", "ui is busy")
    });
    let cx = context(&m).await;
    let err =
        update_with_hooks::<SystemGeneralSettings>(&cx, "system.general", json!({"ui_port": 8080}))
            .await
            .unwrap_err();
    assert!(matches!(err, Error::Hook { .. }), "{err}");
    assert!(err.to_string().contains("ui-restart"), "{err}");
}

#[tokio::test]
async fn a_job_backed_create_is_resumed() {
    // A generated kind whose create is a job: the id is recorded before the wait, the result is
    // re-read by id, and a second reconcile with the recorded id checks the job, never
    // `tunable.create` again (the reconciler's bracket; here the client's `wait_job` on it).
    let m = MockBox::start().await;
    m.on("tunable.create", |_| Reply::ok(json!(41)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_by_jobs = seen.clone();
    m.on("core.get_jobs", move |_| {
        assert!(!seen_by_jobs.lock().unwrap().is_empty());
        Reply::ok(json!([job_item(
            41,
            "SUCCESS",
            json!({"id": 5, "var": "kernel.x", "value": "1"}),
            None
        )]))
    });
    m.on("tunable.query", |p| {
        if p[0] == json!([["id", "=", 5]]) {
            Reply::ok(json!([{"id": 5, "var": "kernel.x", "value": "1", "type": "SYSCTL"}]))
        } else {
            Reply::ok(json!([]))
        }
    });
    let cx = context(&m).await;
    let created = Tunable::create(
        &cx,
        json!({"type": "SYSCTL", "var": "kernel.x", "value": "1"}),
        &mut Recorder(seen.clone()),
    )
    .await
    .unwrap();
    assert_eq!(created["id"], 5);
    assert_eq!(seen.lock().unwrap().as_slice(), [(JobId(41), true)]);
    let resumed: Value = cx.client.wait_job(JobId(41), None).await.unwrap();
    assert_eq!(resumed["id"], 5);
    assert_eq!(params(&m, "tunable.create").len(), 1);
}

const COMPOSE: &str = "services:\n  web:\n    image: nginx:1.27\n    ports:\n      - 8080:80\n";

fn app_entry(state: &str, image: &str) -> Value {
    json!({
        "name": "web", "id": "web", "state": state, "custom_app": true,
        "version": "1.0.0", "human_version": "1.0.0", "upgrade_available": false,
        "image_updates_available": false, "migrated": false,
        "metadata": {"name": "custom-app", "huge": "..."},
        "active_workloads": {"containers": 1, "used_ports": [], "used_host_ips": [],
            "container_details": [], "volumes": [], "images": [], "networks": []},
        "notes": null, "portals": {},
        "version_details": {"big": "..."},
        "config": {"services": {"web": {"image": image, "ports": ["8080:80"]}}}
    })
}

/// A mock box with one custom app `web`, whose compose and state the handlers report.
fn app_box(m: &MockBox, state: &'static str, image: &'static str) {
    m.on("app.query", move |p| {
        assert_eq!(
            p[1],
            json!({"extra": {"retrieve_config": true}}),
            "config must be retrieved"
        );
        if p[0] == json!([["name", "=", "web"]]) {
            Reply::ok(json!([app_entry(state, image)]))
        } else {
            Reply::ok(json!([]))
        }
    });
    m.on("core.get_jobs", |p| {
        let id = p[0][0][2].as_i64().unwrap();
        Reply::ok(json!([job_item(id, "SUCCESS", json!(true), None)]))
    });
}

#[tokio::test]
async fn an_edited_compose_updates_once() {
    let m = MockBox::start().await;
    app_box(&m, "RUNNING", "nginx:1.26");
    m.on("app.update", |_| Reply::ok(json!(71)));
    let cx = context(&m).await;
    let desired = json!({"name": "web", "compose": COMPOSE, "state": "RUNNING"});
    let observed = App::observe(&cx, "web").await.unwrap().unwrap();
    // The image differs once the compose is parsed; the state matches.
    assert_eq!(App::drift(&desired, &observed), ["/compose"]);
    let body = truenas_operator::compare::update_body(&desired, &["/compose".to_string()]);
    App::update(&cx, "web", body).await.unwrap();
    assert_eq!(
        params(&m, "app.update"),
        [vec![
            json!("web"),
            json!({"custom_compose_config_string": COMPOSE})
        ]]
    );
    assert!(params(&m, "app.start").is_empty() && params(&m, "app.stop").is_empty());
    // The same compose, differently formatted, is no drift.
    let same = json!({"name": "web", "compose": "services: {web: {image: nginx:1.26, ports: ['8080:80']}}", "state": "RUNNING"});
    assert!(App::drift(&same, &observed).is_empty());
}

#[tokio::test]
async fn state_changes_start_or_stop() {
    let m = MockBox::start().await;
    app_box(&m, "RUNNING", "nginx:1.27");
    m.on("app.stop", |_| Reply::ok(json!(72)));
    m.on("app.start", |_| Reply::ok(json!(73)));
    let cx = context(&m).await;
    let desired = json!({"name": "web", "compose": COMPOSE, "state": "STOPPED"});
    let observed = App::observe(&cx, "web").await.unwrap().unwrap();
    assert_eq!(App::drift(&desired, &observed), ["/state"]);
    let body = truenas_operator::compare::update_body(&desired, &["/state".to_string()]);
    App::update(&cx, "web", body).await.unwrap();
    assert_eq!(params(&m, "app.stop"), [vec![json!("web")]]);
    assert!(params(&m, "app.update").is_empty());
    // A crashed app matches neither state, so a wanted RUNNING restarts it.
    let crashed = app_entry("CRASHED", "nginx:1.27");
    let running = json!({"name": "web", "compose": COMPOSE, "state": "RUNNING"});
    assert_eq!(App::drift(&running, &crashed), ["/state"]);
    // DEPLOYING counts as running; a default state is RUNNING.
    let deploying = app_entry("DEPLOYING", "nginx:1.27");
    assert!(App::drift(&json!({"name": "web", "compose": COMPOSE}), &deploying).is_empty());
    // Status keeps the summary, not the compose or the catalog metadata.
    let at = App::at_provider(crashed);
    assert_eq!(at["state"], "CRASHED");
    assert!(
        at.get("config").is_none() && at.get("metadata").is_none(),
        "{at}"
    );
    assert!(at.get("active_workloads").is_some() && at.get("portals").is_some());
}

#[tokio::test]
async fn a_custom_app_is_created_as_such() {
    let m = MockBox::start().await;
    app_box(&m, "RUNNING", "nginx:1.27");
    m.on("app.create", |_| Reply::ok(json!(74)));
    m.on("app.delete", |_| Reply::ok(json!(75)));
    let cx = context(&m).await;
    let created = App::create(
        &cx,
        json!({"name": "web", "compose": COMPOSE, "state": "RUNNING"}),
        &mut NoBracket,
    )
    .await
    .unwrap();
    assert_eq!(created["name"], "web");
    assert_eq!(
        params(&m, "app.create"),
        [vec![
            json!({"custom_app": true, "app_name": "web", "custom_compose_config_string": COMPOSE})
        ]]
    );
    assert_eq!(
        App::delete(&cx, "web", Some(json!({"remove_ix_volumes": true})))
            .await
            .unwrap(),
        Deletion::Deleted
    );
    assert_eq!(
        params(&m, "app.delete"),
        [vec![json!("web"), json!({"remove_ix_volumes": true})]]
    );
}

#[tokio::test]
async fn list_reads_every_entry_once() {
    let m = MockBox::start().await;
    m.on("pool.dataset.query", |p| {
        assert_eq!(p[0], json!([]), "a list sends no filters");
        Reply::ok(
            json!([{"id": "tank", "name": "tank"}, {"id": "tank/media", "name": "tank/media"}]),
        )
    });
    m.on("ssh.config", |_| Reply::ok(json!({"tcpport": 22})));
    m.on("service.query", |_| {
        Reply::ok(json!([{"id": 1, "service": "ssh", "enable": true, "state": "RUNNING"}]))
    });
    m.on("app.query", |_| {
        Reply::ok(json!([
            {"name": "plex", "custom_app": false, "state": "RUNNING"},
            {"name": "mine", "custom_app": true, "state": "RUNNING", "config": {"services": {}}}
        ]))
    });
    let cx = context(&m).await;
    let datasets = Dataset::list(&cx).await.unwrap();
    assert_eq!(datasets.len(), 2);
    assert_eq!(params(&m, "pool.dataset.query").len(), 1);
    assert_eq!(
        SshSettings::list(&cx).await.unwrap(),
        vec![json!({"tcpport": 22})]
    );
    assert_eq!(SystemService::list(&cx).await.unwrap().len(), 1);
    let apps = App::list(&cx).await.unwrap();
    assert_eq!(
        apps.len(),
        1,
        "catalog apps are not custom resources: {apps:?}"
    );
    assert_eq!(apps[0]["name"], "mine");
}
