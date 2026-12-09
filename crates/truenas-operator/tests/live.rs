//! The live suite: every implemented kind exercised against a real TrueNAS through `External`
//! with the real client. Nothing here runs unless the box is named in the environment, so
//! `cargo test` stays green offline; each test says why it skipped.
//!
//! Set in the shell before running (the key never comes from a flag):
//!   TRUENAS_URL           https://nas.example.test
//!   TRUENAS_USER          the user the API key belongs to
//!   TRUENAS_API_KEY_FILE  path to the key (or TRUENAS_API_KEY in the environment)
//!   TRUENAS_SMOKE_POOL    the pool for the dataset-backed kinds; without it those tests skip
//!   TRUENAS_INSECURE=true optional, for a factory self-signed certificate
//!
//! Objects are named `tnop-<kind>-<pid>` and datasets live under `<pool>/k8s-test`; every test
//! deletes what it created. A failed test can leave its object behind: remove it by hand.

use serde_json::{Value, json};
use truenas_api::{Client, Credentials, Endpoint, secret::Secret};
use truenas_operator::{
    compare::{Rules, diff},
    crd::Managed,
    external::{Deletion, External, ExternalContext, NoBracket},
    kind::Kind,
    kinds::{
        AclTemplate, AcmeDnsAuthenticator, AlertClassesSettings, AlertService, ApiKey, App,
        AppRegistry, AuditSettings, CatalogSettings, Certificate, CloudBackup, CloudCredential,
        CloudSyncTask, CronTask, Dataset, Disk, DockerSettings, FtpSettings, Group,
        InitShutdownScript, Interface, IscsiAuth, IscsiExtent, IscsiGlobalSettings, IscsiInitiator,
        IscsiPortal, IscsiTarget, IscsiTargetExtent, KerberosRealm, KerberosSettings,
        KeychainCredential, MailSettings, NetworkSettings, NfsSettings, NfsShare, NtpServer,
        NvmetGlobalSettings, NvmetHost, NvmetHostSubsystem, NvmetNamespace, NvmetPort,
        NvmetPortSubsystem, NvmetSubsystem, Privilege, ReplicationSettings, ReplicationTask,
        ReportingExporter, ReportingSettings, ResilverSettings, RsyncTask, ScrubTask, SmbSettings,
        SmbShare, Snapshot, SnapshotTask, SnmpSettings, SshSettings, StaticRoute, SupportSettings,
        SystemAdvancedSettings, SystemDatasetSettings, SystemGeneralSettings,
        SystemSecuritySettings, SystemService, TrueNasConnectSettings, Tunable, TwoFactorSettings,
        UpdateSettings, UpsSettings, User, VirtualMachine, VmDevice,
    },
    reconcile::at_provider,
};

struct Live {
    cx: ExternalContext,
    pool: Option<String>,
    pid: u32,
    /// The box's address, from `TRUENAS_URL`: the one IP a listener can be bound to.
    host: String,
    user: String,
}

impl Live {
    fn pool(&self, what: &str) -> Option<&str> {
        if self.pool.is_none() {
            eprintln!("TRUENAS_SMOKE_POOL not set; skipping {what}");
        }
        self.pool.as_deref()
    }

    fn name(&self, kind: &str) -> String {
        format!("tnop-{kind}-{}", self.pid)
    }

    /// `<pool>/k8s-test`, created if absent: the parent of everything the suite makes.
    async fn test_dataset(&self, pool: &str) -> String {
        let name = format!("{pool}/k8s-test");
        if Dataset::observe(&self.cx, &name)
            .await
            .expect("query k8s-test")
            .is_none()
        {
            Dataset::create(
                &self.cx,
                json!({"name": name, "type": "FILESYSTEM", "create_ancestors": true}),
                &mut NoBracket,
            )
            .await
            .expect("create k8s-test");
        }
        name
    }
}

async fn live() -> Option<Live> {
    let url = std::env::var("TRUENAS_URL").ok()?;
    let username = std::env::var("TRUENAS_USER").ok()?;
    let key = match std::env::var("TRUENAS_API_KEY") {
        Ok(k) => k,
        Err(_) => {
            let path = std::env::var("TRUENAS_API_KEY_FILE").ok()?;
            std::fs::read_to_string(path).expect("read TRUENAS_API_KEY_FILE")
        }
    };
    let insecure = std::env::var("TRUENAS_INSECURE").is_ok_and(|v| v == "1" || v == "true");
    let endpoint = Endpoint::parse(&url).expect("TRUENAS_URL");
    // `scheme://host[:port][/…]` → host.
    let host = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(&url)
        .split(['/', ':'])
        .next()
        .filter(|h| !h.is_empty())
        .expect("TRUENAS_URL has a host")
        .to_owned();
    // Every test logs in once; the box rate-limits logins per minute, so wait that out.
    let mut attempts = 0;
    let client = loop {
        let result = Client::builder(
            endpoint.clone(),
            Credentials {
                username: username.clone(),
                api_key: Secret::new(key.trim()),
            },
        )
        .insecure_skip_verify(insecure)
        .connect()
        .await;
        match result {
            Ok(c) => break c,
            Err(e) if e.to_string().contains("Rate Limit") && attempts < 8 => {
                attempts += 1;
                eprintln!("login rate-limited; retrying in 15 s ({attempts})");
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            }
            Err(e) => panic!("connect to the box: {e}"),
        }
    };
    Some(Live {
        cx: ExternalContext::new(client),
        pool: std::env::var("TRUENAS_SMOKE_POOL").ok(),
        pid: std::process::id(),
        host,
        user: username,
    })
}

macro_rules! live_or_skip {
    () => {
        match live().await {
            Some(live) => live,
            None => {
                eprintln!("TRUENAS_URL/TRUENAS_USER/TRUENAS_API_KEY(_FILE) not set; skipping");
                return;
            }
        }
    };
}

/// The lifecycle every collection kind goes through: create, observe (and agree with what was
/// asked), update one field, observe the change, delete, observe it gone.
async fn lifecycle<K: External>(
    cx: &ExternalContext,
    body: Value,
    update: Value,
    changed: impl Fn(&Value) -> bool,
    delete_options: Option<Value>,
) {
    let created = K::create(cx, body.clone(), &mut NoBracket)
        .await
        .expect("create");
    let id = K::external_name_of(&created).expect("created object has an id");
    let observed = K::observe(cx, &id)
        .await
        .expect("observe")
        .expect("exists after create");
    let drift = diff(&body, &observed, &Rules::for_kind::<K>());
    assert!(
        drift.is_empty(),
        "{} differs from its create body at {drift:?}",
        K::SERVICE
    );
    let sent = full_or_partial::<K>(&body, update);
    let updated = K::update(cx, &id, sent).await.expect("update");
    assert!(changed(&updated), "update not reflected in {updated}");
    let observed = K::observe(cx, &id)
        .await
        .expect("observe")
        .expect("exists after update");
    assert!(
        changed(&observed),
        "update not reflected on re-observe: {observed}"
    );
    assert_eq!(
        K::delete(cx, &id, delete_options).await.expect("delete"),
        Deletion::Deleted
    );
    assert!(
        K::observe(cx, &id).await.expect("observe").is_none(),
        "{id} still exists after delete"
    );
}

/// What the reconciler sends: the partial `update`, or `desired` with `update` laid over it for
/// a kind whose update method validates the whole body.
fn full_or_partial<K: Kind>(desired: &Value, update: Value) -> Value {
    if !K::UPDATE_FULL {
        return update;
    }
    let mut full = desired.clone();
    if let (Some(f), Some(u)) = (full.as_object_mut(), update.as_object()) {
        for (k, v) in u {
            f.insert(k.clone(), v.clone());
        }
    }
    full
}

/// The observed singleton reduced to its body fields (what a user would write in `forProvider`).
fn body_of<K: Managed>(observed: &Value) -> Value {
    let crd = serde_json::to_value(K::crd()).unwrap();
    let props = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]["properties"]
        ["forProvider"]["properties"];
    let keep: Vec<&str> = props
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    Value::Object(
        observed
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| keep.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

/// A singleton: observe, send one current value back as a no-op update, observe unchanged.
async fn no_op_update<K: External>(cx: &ExternalContext, field: &str) {
    let before = K::observe(cx, K::SERVICE)
        .await
        .expect("config")
        .expect("singleton exists");
    let value = before
        .get(field)
        .cloned()
        .unwrap_or_else(|| panic!("{} has no {field}", K::SERVICE));
    let body = full_or_partial::<K>(&body_of::<K>(&before), json!({ field: value }));
    let after = K::update(cx, K::SERVICE, body).await.expect("update");
    assert_eq!(after.get(field), before.get(field));
    assert!(
        diff(
            &json!({ field: before[field] }),
            &after,
            &Rules::for_kind::<K>()
        )
        .is_empty()
    );
}

fn schedule() -> Value {
    json!({"minute": "0", "hour": "0", "dom": "*", "month": "*", "dow": "*"})
}

#[tokio::test]
async fn dataset() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("Dataset") else {
        return;
    };
    let parent = live.test_dataset(pool).await;
    let name = format!("{parent}/{}", live.name("dataset"));
    lifecycle::<Dataset>(
        &live.cx,
        json!({"name": name, "type": "FILESYSTEM", "comments": "tnop"}),
        json!({"comments": "tnop updated"}),
        |v| {
            // The box reports `comments` under `user_properties` (see compare::user_property).
            let p = if v["comments"].is_null() {
                &v["user_properties"]["comments"]
            } else {
                &v["comments"]
            };
            p["value"] == "tnop updated" || p["parsed"] == "tnop updated"
        },
        Some(json!({"recursive": true})),
    )
    .await;
}

#[tokio::test]
async fn snapshot_task() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("SnapshotTask") else {
        return;
    };
    let parent = live.test_dataset(pool).await;
    lifecycle::<SnapshotTask>(
        &live.cx,
        json!({"dataset": parent, "naming_schema": "tnop-%Y%m%d-%H%M", "lifetime_value": 2,
               "lifetime_unit": "WEEK", "enabled": false, "recursive": false, "schedule": schedule()}),
        json!({"lifetime_value": 3}),
        |v| v["lifetime_value"] == 3,
        None,
    )
    .await;
}

#[tokio::test]
async fn replication_task() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("ReplicationTask") else {
        return;
    };
    let parent = live.test_dataset(pool).await;
    lifecycle::<ReplicationTask>(
        &live.cx,
        json!({"name": live.name("repl"), "direction": "PUSH", "transport": "LOCAL",
               "source_datasets": [parent], "target_dataset": format!("{parent}/{}", live.name("repl-target")),
               "recursive": false, "auto": false, "retention_policy": "NONE", "enabled": false,
               "also_include_naming_schema": ["tnop-%Y%m%d-%H%M"]}),
        json!({"retries": 3}),
        |v| v["retries"] == 3,
        None,
    )
    .await;
}

#[tokio::test]
async fn smb_share() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("SmbShare") else {
        return;
    };
    let parent = live.test_dataset(pool).await;
    lifecycle::<SmbShare>(
        &live.cx,
        json!({"name": live.name("smb"), "path": format!("/mnt/{parent}"), "enabled": false}),
        json!({"comment": "tnop"}),
        |v| v["comment"] == "tnop",
        None,
    )
    .await;
}

#[tokio::test]
async fn nfs_share() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("NfsShare") else {
        return;
    };
    let parent = live.test_dataset(pool).await;
    lifecycle::<NfsShare>(
        &live.cx,
        json!({"path": format!("/mnt/{parent}"), "comment": live.name("nfs"), "enabled": false}),
        json!({"comment": "tnop updated"}),
        |v| v["comment"] == "tnop updated",
        None,
    )
    .await;
}

#[tokio::test]
async fn user() {
    let live = live_or_skip!();
    let name = format!("tnop{}", live.pid);
    lifecycle::<User>(
        &live.cx,
        json!({"username": name, "full_name": "tnop", "group_create": true, "password_disabled": true, "smb": false}),
        json!({"full_name": "tnop updated"}),
        |v| v["full_name"] == "tnop updated",
        Some(json!({"delete_group": true})),
    )
    .await;
}

#[tokio::test]
async fn group() {
    let live = live_or_skip!();
    lifecycle::<Group>(
        &live.cx,
        json!({"name": format!("tnopg{}", live.pid), "smb": true}),
        json!({"smb": false}),
        |v| v["smb"] == false,
        Some(json!({"delete_users": false})),
    )
    .await;
}

#[tokio::test]
async fn cron_task() {
    let live = live_or_skip!();
    lifecycle::<CronTask>(
        &live.cx,
        json!({"command": "true", "user": "root", "description": live.name("cron"), "enabled": false,
               "schedule": schedule()}),
        json!({"description": "tnop updated"}),
        |v| v["description"] == "tnop updated",
        None,
    )
    .await;
}

async fn virtualization_supported(cx: &ExternalContext) -> bool {
    let details = cx
        .client
        .call_raw("vm.virtualization_details", vec![])
        .await
        .expect("vm.virtualization_details");
    let supported = details["supported"].as_bool().unwrap_or(false);
    if !supported {
        eprintln!(
            "the box reports no virtualization support ({}); skipping",
            details["error"]
        );
    }
    supported
}

#[tokio::test]
async fn virtual_machine() {
    let live = live_or_skip!();
    if !virtualization_supported(&live.cx).await {
        return;
    }
    lifecycle::<VirtualMachine>(
        &live.cx,
        json!({"name": format!("tnopvm{}", live.pid), "memory": 256, "vcpus": 1, "cores": 1, "threads": 1, "autostart": false}),
        json!({"description": "tnop"}),
        |v| v["description"] == "tnop",
        Some(json!({"zvols": false, "force": false})),
    )
    .await;
}

#[tokio::test]
async fn vm_device() {
    let live = live_or_skip!();
    if !virtualization_supported(&live.cx).await {
        return;
    }
    let vm = VirtualMachine::create(
        &live.cx,
        json!({"name": format!("tnopvmdev{}", live.pid), "memory": 256, "vcpus": 1, "cores": 1, "threads": 1, "autostart": false}),
        &mut NoBracket,
    )
    .await
    .expect("create vm");
    let vm_id = vm["id"].clone();
    // The VM goes whatever the device lifecycle does, so a failure leaves nothing behind.
    let cx = live.cx.clone();
    let outcome = tokio::spawn(async move {
        lifecycle::<VmDevice>(
            &cx,
            json!({"vm": vm_id, "order": 1002,
                   "attributes": {"dtype": "DISPLAY", "bind": "127.0.0.1", "web": false, "password": "tnop-display"}}),
            json!({"order": 1005}),
            |v| v["order"] == 1005,
            None,
        )
        .await;
    })
    .await;
    let id = VirtualMachine::external_name_of(&vm).expect("vm id");
    VirtualMachine::delete(&live.cx, &id, Some(json!({"zvols": false, "force": false})))
        .await
        .expect("delete vm");
    outcome.expect("device lifecycle");
}

#[tokio::test]
async fn smb_settings() {
    let live = live_or_skip!();
    no_op_update::<SmbSettings>(&live.cx, "description").await;
}

#[tokio::test]
async fn nfs_settings() {
    let live = live_or_skip!();
    no_op_update::<NfsSettings>(&live.cx, "allow_nonroot").await;
}

#[tokio::test]
async fn ssh_settings() {
    let live = live_or_skip!();
    no_op_update::<SshSettings>(&live.cx, "tcpport").await;
}

#[tokio::test]
async fn system_service() {
    let live = live_or_skip!();
    let before = SystemService::observe(&live.cx, "ssh")
        .await
        .expect("query")
        .expect("ssh service");
    let running = before["state"] == "RUNNING";
    let after = SystemService::update(
        &live.cx,
        "ssh",
        json!({"service": "ssh", "enable": before["enable"], "running": running}),
    )
    .await
    .expect("no-op update");
    assert_eq!(after["enable"], before["enable"]);
    assert_eq!(after["state"] == "RUNNING", running);
}

// ---- milestone 4 -----------------------------------------------------------------------------

/// A singleton field set to `temp`, seen, then put back.
async fn restored_update<K: External>(cx: &ExternalContext, field: &str, temp: Value) {
    let before = K::observe(cx, K::SERVICE)
        .await
        .expect("config")
        .expect("singleton exists");
    let original = before
        .get(field)
        .cloned()
        .unwrap_or_else(|| panic!("{} has no {field}", K::SERVICE));
    assert_ne!(original, temp, "pick a temp value that differs");
    let desired = body_of::<K>(&before);
    let changed = K::update(
        cx,
        K::SERVICE,
        full_or_partial::<K>(&desired, json!({ field: temp.clone() })),
    )
    .await
    .expect("update");
    assert_eq!(changed[field], temp, "{}: {field} not changed", K::SERVICE);
    let restored = K::update(
        cx,
        K::SERVICE,
        full_or_partial::<K>(&desired, json!({ field: original.clone() })),
    )
    .await
    .expect("restore");
    assert_eq!(
        restored[field],
        original,
        "{}: {field} not restored",
        K::SERVICE
    );
}

/// Create, observe, agree, update, delete: the lifecycle with the steps exposed, for kinds whose
/// objects other kinds depend on (the iSCSI and NVMe-oF chains).
async fn created<K: External>(cx: &ExternalContext, body: Value) -> (String, Value) {
    let obj = K::create(cx, body.clone(), &mut NoBracket)
        .await
        .unwrap_or_else(|e| panic!("{}: create: {e}", K::SERVICE));
    let id = K::external_name_of(&obj).expect("created object has an id");
    let observed = K::observe(cx, &id)
        .await
        .expect("observe")
        .expect("exists after create");
    let drift = diff(&body, &observed, &Rules::for_kind::<K>());
    assert!(
        drift.is_empty(),
        "{} differs from its create body at {drift:?}: {observed}",
        K::SERVICE
    );
    (id, observed)
}

async fn updated<K: External>(cx: &ExternalContext, id: &str, update: Value) -> Value {
    let after = K::update(cx, id, update.clone())
        .await
        .unwrap_or_else(|e| panic!("{}: update: {e}", K::SERVICE));
    let drift = diff(&update, &after, &Rules::for_kind::<K>());
    assert!(
        drift.is_empty(),
        "{} update not reflected at {drift:?}: {after}",
        K::SERVICE
    );
    after
}

async fn deleted<K: External>(cx: &ExternalContext, id: &str, options: Option<Value>) {
    assert_eq!(
        K::delete(cx, id, options)
            .await
            .unwrap_or_else(|e| panic!("{}: delete: {e}", K::SERVICE)),
        Deletion::Deleted
    );
    assert!(
        K::observe(cx, id).await.expect("observe").is_none(),
        "{}: {id} still exists after delete",
        K::SERVICE
    );
}

/// A box-side validation failure that says the box cannot do this offline (no provider to reach,
/// no image to pull), as opposed to a bug: the test says so and stops.
fn offline_refusal(e: &truenas_operator::Error) -> bool {
    let s = e.to_string();
    [
        "connect",
        "resolve",
        "Name or service",
        "timed out",
        "Temporary failure",
        "network",
        "pull",
        // `cloud_backup` (restic) supports a few providers; FTP is not one of them.
        "NotImplemented",
        // `app.registry.create` logs in to the registry; a fake one cannot answer.
        "credentials for registry",
    ]
    .iter()
    .any(|w| s.contains(w))
}

/// Delete what an earlier, failed run left behind: entries whose `field` starts with `prefix`
/// (or, for a snapshot, whose name holds `@prefix`). Objects are named after the pid, so only
/// the sweep finds them again.
async fn sweep<K: External>(
    cx: &ExternalContext,
    field: &str,
    prefix: &str,
    options: Option<Value>,
) {
    let all: Value = cx
        .client
        .call_raw(K::METHODS.read.name, vec![json!([]), K::query_options()])
        .await
        .unwrap_or_else(|e| panic!("{}: {e}", K::METHODS.read.name));
    for entry in all.as_array().into_iter().flatten() {
        let hit = entry[field]
            .as_str()
            .is_some_and(|v| v.starts_with(prefix) || v.contains(&format!("@{prefix}")));
        if hit && let Some(id) = K::external_name_of(entry) {
            eprintln!("sweeping leftover {} {id}", K::SERVICE);
            let _ = K::delete(cx, &id, options.clone()).await;
        }
    }
}

async fn pool_id(cx: &ExternalContext, pool: &str) -> i64 {
    let pools: Value = cx
        .client
        .call_raw("pool.query", vec![json!([["name", "=", pool]])])
        .await
        .expect("pool.query");
    pools[0]["id"].as_i64().expect("the smoke pool has an id")
}

#[tokio::test]
async fn snapshot() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("snapshot") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    sweep::<Snapshot>(&live.cx, "name", "tnop-", Some(json!({"defer": false}))).await;
    let name = live.name("snap");
    lifecycle::<Snapshot>(
        &live.cx,
        json!({"dataset": dataset, "name": name, "recursive": false}),
        json!({"user_properties_update": [{"key": "tnop:note", "value": "set"}]}),
        |o| o["properties"]["tnop:note"]["value"] == "set",
        Some(json!({"defer": false})),
    )
    .await;
}

#[tokio::test]
async fn scrub_task() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("scrub_task") else {
        return;
    };
    let id = pool_id(&live.cx, pool).await;
    // A pool gets a scrub task when it is created; a second one is refused, so the existing one
    // is adopted (found by `pool`) and updated in place.
    match ScrubTask::find(&live.cx, &json!({"pool": id}))
        .await
        .expect("find")
    {
        Some(existing) => {
            let ext = ScrubTask::external_name_of(&existing).unwrap();
            let before = existing["description"].clone();
            updated::<ScrubTask>(&live.cx, &ext, json!({"description": live.name("scrub")})).await;
            updated::<ScrubTask>(&live.cx, &ext, json!({"description": before})).await;
        }
        None => {
            lifecycle::<ScrubTask>(
                &live.cx,
                json!({"pool": id, "description": live.name("scrub"), "schedule": {"minute": "0", "hour": "3", "dom": "*", "month": "*", "dow": "7"}, "enabled": false}),
                json!({"enabled": true}),
                |o| o["enabled"] == true,
                None,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn rsync_task() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("rsync_task") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    lifecycle::<RsyncTask>(
        &live.cx,
        json!({
            "path": format!("/mnt/{dataset}"), "user": "root", "mode": "MODULE",
            "remotehost": "192.0.2.5", "remotemodule": "backup", "direction": "PUSH",
            "desc": live.name("rsync"), "schedule": schedule(), "enabled": false,
            "validate_rpath": false, "extra": ["--dry-run"]
        }),
        json!({"desc": "tnop rsync renamed"}),
        |o| o["desc"] == "tnop rsync renamed",
        None,
    )
    .await;
}

fn ftp_credential(name: &str) -> Value {
    json!({"name": name, "provider": {"type": "FTP", "host": "ftp.example.test", "port": 21, "user": "backup", "pass": "not-a-real-password"}})
}

#[tokio::test]
async fn cloud_credential() {
    let live = live_or_skip!();
    lifecycle::<CloudCredential>(
        &live.cx,
        ftp_credential(&live.name("cred")),
        json!({"name": "tnop cred renamed"}),
        |o| o["name"] == "tnop cred renamed",
        None,
    )
    .await;
}

#[tokio::test]
async fn cloud_sync_task() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("cloud_sync_task") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    sweep::<CloudSyncTask>(&live.cx, "description", "tnop-", None).await;
    sweep::<CloudCredential>(&live.cx, "name", "tnop-", None).await;
    let (cred, _) =
        created::<CloudCredential>(&live.cx, ftp_credential(&live.name("synccred"))).await;
    let body = json!({
        "description": live.name("sync"), "path": format!("/mnt/{dataset}"),
        "credentials": cred.parse::<i64>().unwrap(), "attributes": {"folder": "/"},
        "direction": "PUSH", "transfer_mode": "COPY", "schedule": schedule(), "enabled": false,
        "include": ["a", "b"]
    });
    match CloudSyncTask::create(&live.cx, body.clone(), &mut NoBracket).await {
        Err(e) if offline_refusal(&e) => {
            eprintln!("cloud sync task needs the provider: {e}; skipping")
        }
        Err(e) => panic!("cloudsync.create: {e}"),
        Ok(obj) => {
            let id = CloudSyncTask::external_name_of(&obj).unwrap();
            let observed = CloudSyncTask::observe(&live.cx, &id)
                .await
                .unwrap()
                .unwrap();
            let drift = diff(&body, &observed, &Rules::for_kind::<CloudSyncTask>());
            assert!(drift.is_empty(), "{drift:?}: {observed}");
            updated::<CloudSyncTask>(&live.cx, &id, json!({"description": "tnop sync renamed"}))
                .await;
            deleted::<CloudSyncTask>(&live.cx, &id, None).await;
        }
    }
    deleted::<CloudCredential>(&live.cx, &cred, None).await;
}

#[tokio::test]
async fn cloud_backup() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("cloud_backup") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    sweep::<CloudCredential>(&live.cx, "name", "tnop-", None).await;
    let (cred, _) =
        created::<CloudCredential>(&live.cx, ftp_credential(&live.name("bkcred"))).await;
    let body = json!({
        "description": live.name("backup"), "path": format!("/mnt/{dataset}"),
        "credentials": cred.parse::<i64>().unwrap(), "attributes": {"folder": "/"},
        "password": "not-a-real-password", "keep_last": 3, "schedule": schedule(), "enabled": false
    });
    match CloudBackup::create(&live.cx, body.clone(), &mut NoBracket).await {
        Err(e) if offline_refusal(&e) => {
            eprintln!("cloud backup needs the provider: {e}; skipping")
        }
        Err(e) => panic!("cloud_backup.create: {e}"),
        Ok(obj) => {
            let id = CloudBackup::external_name_of(&obj).unwrap();
            let observed = CloudBackup::observe(&live.cx, &id).await.unwrap().unwrap();
            let drift = diff(&body, &observed, &Rules::for_kind::<CloudBackup>());
            assert!(drift.is_empty(), "{drift:?}: {observed}");
            assert_ne!(
                at_provider::<CloudBackup>(observed)["password"],
                "not-a-real-password"
            );
            updated::<CloudBackup>(&live.cx, &id, json!({"keep_last": 4})).await;
            deleted::<CloudBackup>(&live.cx, &id, None).await;
        }
    }
    deleted::<CloudCredential>(&live.cx, &cred, None).await;
}

#[tokio::test]
async fn keychain_credential() {
    let live = live_or_skip!();
    let pair: Value = live
        .cx
        .client
        .call_raw("keychaincredential.generate_ssh_key_pair", vec![])
        .await
        .expect("generate_ssh_key_pair");
    lifecycle::<KeychainCredential>(
        &live.cx,
        json!({"name": live.name("key"), "type": "SSH_KEY_PAIR", "attributes": {"private_key": pair["private_key"], "public_key": pair["public_key"]}}),
        json!({"name": "tnop key renamed"}),
        |o| o["name"] == "tnop key renamed",
        Some(json!({"cascade": false})),
    )
    .await;
}

#[tokio::test]
async fn replication_settings() {
    let live = live_or_skip!();
    no_op_update::<ReplicationSettings>(&live.cx, "max_parallel_replication_tasks").await;
}

#[tokio::test]
async fn disk() {
    let live = live_or_skip!();
    let disks: Value = live
        .cx
        .client
        .call_raw("disk.query", vec![])
        .await
        .expect("disk.query");
    let first = &disks[0];
    let id = Disk::external_name_of(first).expect("a disk has an identifier");
    let observed = Disk::observe(&live.cx, &id)
        .await
        .unwrap()
        .expect("the disk");
    assert_eq!(observed["name"], first["name"]);
    let after = Disk::update(
        &live.cx,
        &id,
        json!({"description": observed["description"]}),
    )
    .await
    .expect("no-op disk.update");
    assert_eq!(after["description"], observed["description"]);
    assert!(Disk::METHODS.create.is_none());
}

#[tokio::test]
async fn iscsi_chain() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("iscsi_chain") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    no_op_update::<IscsiGlobalSettings>(&live.cx, "basename").await;
    sweep::<IscsiTarget>(&live.cx, "name", "tnoptgt", None).await;
    sweep::<IscsiExtent>(&live.cx, "name", "tnop-", Some(json!(true))).await;
    sweep::<IscsiAuth>(&live.cx, "user", "tnopuser", None).await;
    sweep::<IscsiInitiator>(&live.cx, "comment", "tnop-", None).await;
    sweep::<IscsiPortal>(&live.cx, "comment", "tnop-", None).await;
    let (portal, _) = created::<IscsiPortal>(
        &live.cx,
        json!({"listen": [{"ip": "0.0.0.0"}], "comment": live.name("portal")}),
    )
    .await;
    let (initiator, _) = created::<IscsiInitiator>(
        &live.cx,
        json!({"initiators": ["iqn.2026-12.test.example:a", "iqn.2026-12.test.example:b"], "comment": live.name("init")}),
    )
    .await;
    let (auth, observed_auth) = created::<IscsiAuth>(
        &live.cx,
        json!({"tag": 4242, "user": "tnopuser", "secret": "not-a-real-1234", "peeruser": "", "peersecret": "", "discovery_auth": "NONE"}),
    )
    .await;
    assert_ne!(
        at_provider::<IscsiAuth>(observed_auth)["secret"],
        "not-a-real-1234"
    );
    let (target, _) = created::<IscsiTarget>(
        &live.cx,
        json!({"name": format!("tnoptgt{}", live.pid), "mode": "ISCSI", "groups": [{"portal": portal.parse::<i64>().unwrap(), "initiator": initiator.parse::<i64>().unwrap(), "authmethod": "NONE", "auth": null}], "auth_networks": ["192.0.2.0/24", "198.51.100.0/24"]}),
    )
    .await;
    let (extent, _) = created::<IscsiExtent>(
        &live.cx,
        json!({"name": live.name("ext"), "type": "FILE", "path": format!("/mnt/{dataset}/{}.img", live.name("ext")), "filesize": 10485760, "blocksize": 512, "enabled": false}),
    )
    .await;
    let (te, _) = created::<IscsiTargetExtent>(
        &live.cx,
        json!({"target": target.parse::<i64>().unwrap(), "extent": extent.parse::<i64>().unwrap(), "lunid": 0}),
    )
    .await;
    updated::<IscsiPortal>(&live.cx, &portal, json!({"comment": "tnop portal renamed"})).await;
    updated::<IscsiInitiator>(
        &live.cx,
        &initiator,
        json!({"comment": "tnop init renamed"}),
    )
    .await;
    updated::<IscsiAuth>(&live.cx, &auth, json!({"user": "tnopuser2"})).await;
    updated::<IscsiTarget>(&live.cx, &target, json!({"alias": "tnop"})).await;
    updated::<IscsiExtent>(&live.cx, &extent, json!({"comment": "tnop extent"})).await;
    updated::<IscsiTargetExtent>(&live.cx, &te, json!({"lunid": 1})).await;
    deleted::<IscsiTargetExtent>(&live.cx, &te, None).await;
    // The extent's boolean option: remove the backing file too.
    deleted::<IscsiExtent>(&live.cx, &extent, Some(json!(true))).await;
    deleted::<IscsiTarget>(&live.cx, &target, None).await;
    deleted::<IscsiAuth>(&live.cx, &auth, None).await;
    deleted::<IscsiInitiator>(&live.cx, &initiator, None).await;
    deleted::<IscsiPortal>(&live.cx, &portal, None).await;
}

#[tokio::test]
async fn nvmet_chain() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("nvmet_chain") else {
        return;
    };
    let global = NvmetGlobalSettings::observe(&live.cx, "nvmet.global")
        .await
        .expect("nvmet.global.config")
        .expect("singleton");
    if global["kernel"] != true {
        eprintln!("the box has no kernel NVMe-oF target; skipping");
        return;
    }
    no_op_update::<NvmetGlobalSettings>(&live.cx, "xport_referral").await;
    let dataset = live.test_dataset(pool).await;
    let (subsys, _) = created::<NvmetSubsystem>(
        &live.cx,
        json!({"name": live.name("subsys"), "allow_any_host": false}),
    )
    .await;
    let (port, _) = created::<NvmetPort>(
        &live.cx,
        json!({"addr_trtype": "TCP", "addr_traddr": live.host, "addr_trsvcid": 4421, "enabled": false}),
    )
    .await;
    let (host, _) = created::<NvmetHost>(
        &live.cx,
        json!({"hostnqn": format!("nqn.2026-12.test.example:tnop-{}", live.pid)}),
    )
    .await;
    let (ns, _) = created::<NvmetNamespace>(
        &live.cx,
        json!({"device_type": "FILE", "device_path": format!("/mnt/{dataset}/{}.img", live.name("ns")), "filesize": 10485760, "subsys_id": subsys.parse::<i64>().unwrap(), "enabled": false}),
    )
    .await;
    let (hs, _) = created::<NvmetHostSubsystem>(
        &live.cx,
        json!({"host_id": host.parse::<i64>().unwrap(), "subsys_id": subsys.parse::<i64>().unwrap()}),
    )
    .await;
    let (ps, _) = created::<NvmetPortSubsystem>(
        &live.cx,
        json!({"port_id": port.parse::<i64>().unwrap(), "subsys_id": subsys.parse::<i64>().unwrap()}),
    )
    .await;
    updated::<NvmetSubsystem>(&live.cx, &subsys, json!({"allow_any_host": true})).await;
    updated::<NvmetPort>(&live.cx, &port, json!({"max_queue_size": 64})).await;
    updated::<NvmetHost>(&live.cx, &host, json!({"dhchap_hash": "SHA-384"})).await;
    deleted::<NvmetPortSubsystem>(&live.cx, &ps, None).await;
    deleted::<NvmetHostSubsystem>(&live.cx, &hs, None).await;
    deleted::<NvmetNamespace>(&live.cx, &ns, Some(json!({"remove": true}))).await;
    deleted::<NvmetHost>(&live.cx, &host, Some(json!({"force": false}))).await;
    deleted::<NvmetPort>(&live.cx, &port, Some(json!({"force": false}))).await;
    deleted::<NvmetSubsystem>(&live.cx, &subsys, Some(json!({"force": false}))).await;
}

#[tokio::test]
async fn privilege() {
    let live = live_or_skip!();
    lifecycle::<Privilege>(
        &live.cx,
        json!({"name": live.name("priv"), "web_shell": false, "roles": ["READONLY_ADMIN", "SHARING_READ"], "local_groups": [], "ds_groups": []}),
        json!({"web_shell": true}),
        |o| o["web_shell"] == true,
        None,
    )
    .await;
}

#[tokio::test]
async fn api_key() {
    let live = live_or_skip!();
    let body = json!({"name": live.name("key"), "username": live.user});
    let created = ApiKey::create(&live.cx, body.clone(), &mut NoBracket)
        .await
        .expect("api_key.create");
    let id = ApiKey::external_name_of(&created).unwrap();
    // The plaintext key the box hands out once never reaches status.
    let plaintext = created["key"]
        .as_str()
        .expect("the create result carries the key")
        .to_owned();
    let at = at_provider::<ApiKey>(created.clone());
    assert_ne!(at["key"], plaintext.as_str());
    assert_ne!(at["keyhash"], created["keyhash"]);
    let observed = ApiKey::observe(&live.cx, &id).await.unwrap().unwrap();
    assert!(diff(&body, &observed, &Rules::for_kind::<ApiKey>()).is_empty());
    updated::<ApiKey>(&live.cx, &id, json!({"name": "tnop key renamed"})).await;
    deleted::<ApiKey>(&live.cx, &id, None).await;
}

#[tokio::test]
async fn two_factor_settings() {
    let live = live_or_skip!();
    no_op_update::<TwoFactorSettings>(&live.cx, "window").await;
}

#[tokio::test]
async fn acl_template() {
    let live = live_or_skip!();
    lifecycle::<AclTemplate>(
        &live.cx,
        json!({"name": live.name("acl"), "acltype": "NFS4", "comment": "tnop", "acl": [
            {"tag": "owner@", "type": "ALLOW", "perms": {"BASIC": "FULL_CONTROL"}, "flags": {"BASIC": "INHERIT"}},
            {"tag": "group@", "type": "ALLOW", "perms": {"BASIC": "MODIFY"}, "flags": {"BASIC": "INHERIT"}},
            {"tag": "everyone@", "type": "ALLOW", "perms": {"BASIC": "READ"}, "flags": {"BASIC": "NOINHERIT"}}
        ]}),
        json!({"comment": "tnop renamed"}),
        |o| o["comment"] == "tnop renamed",
        None,
    )
    .await;
}

#[tokio::test]
async fn init_shutdown_script() {
    let live = live_or_skip!();
    lifecycle::<InitShutdownScript>(
        &live.cx,
        json!({"type": "COMMAND", "command": "true", "when": "POSTINIT", "enabled": false, "timeout": 10, "comment": live.name("script")}),
        json!({"comment": "tnop script renamed"}),
        |o| o["comment"] == "tnop script renamed",
        None,
    )
    .await;
}

#[tokio::test]
async fn ntp_server() {
    let live = live_or_skip!();
    lifecycle::<NtpServer>(
        &live.cx,
        json!({"address": format!("tnop-{}.ntp.example.test", live.pid), "iburst": true, "prefer": false, "force": true}),
        json!({"prefer": true, "force": true}),
        |o| o["prefer"] == true,
        None,
    )
    .await;
}

#[tokio::test]
async fn system_general_settings() {
    let live = live_or_skip!();
    let before = SystemGeneralSettings::observe(&live.cx, "system.general")
        .await
        .unwrap()
        .unwrap();
    let flipped = !before["usage_collection"].as_bool().unwrap();
    restored_update::<SystemGeneralSettings>(&live.cx, "usage_collection", json!(flipped)).await;
}

#[tokio::test]
async fn system_advanced_settings() {
    let live = live_or_skip!();
    let before = SystemAdvancedSettings::observe(&live.cx, "system.advanced")
        .await
        .unwrap()
        .unwrap();
    let flipped = !before["consolemsg"].as_bool().unwrap();
    restored_update::<SystemAdvancedSettings>(&live.cx, "consolemsg", json!(flipped)).await;
}

#[tokio::test]
async fn system_security_settings() {
    let live = live_or_skip!();
    no_op_update::<SystemSecuritySettings>(&live.cx, "min_password_length").await;
}

#[tokio::test]
async fn system_dataset_settings() {
    let live = live_or_skip!();
    no_op_update::<SystemDatasetSettings>(&live.cx, "pool").await;
}

#[tokio::test]
async fn mail_settings() {
    let live = live_or_skip!();
    let before = MailSettings::observe(&live.cx, "mail")
        .await
        .unwrap()
        .unwrap();
    if before["fromemail"].as_str().unwrap_or_default().is_empty() {
        // `mail.update` refuses an empty from address, so a box fresh from install gets one
        // (and keeps it: the restore would be refused the same way).
        let mut desired = body_of::<MailSettings>(&before);
        desired["fromemail"] = json!("truenas@example.com");
        let after = MailSettings::update(&live.cx, "mail", desired)
            .await
            .expect("mail.update");
        assert_eq!(after["fromemail"], "truenas@example.com", "{after}");
    }
    restored_update::<MailSettings>(&live.cx, "fromname", json!("tnop")).await;
}

#[tokio::test]
async fn alert_service() {
    let live = live_or_skip!();
    sweep::<AlertService>(&live.cx, "name", "tnop-", None).await;
    lifecycle::<AlertService>(
        &live.cx,
        json!({"name": live.name("alert"), "attributes": {"type": "Mail", "email": "ops@example.test"}, "level": "WARNING", "enabled": false}),
        json!({"level": "ERROR"}),
        |o| o["level"] == "ERROR",
        None,
    )
    .await;
}

#[tokio::test]
async fn alert_classes_settings() {
    let live = live_or_skip!();
    no_op_update::<AlertClassesSettings>(&live.cx, "classes").await;
}

#[tokio::test]
async fn snmp_settings() {
    let live = live_or_skip!();
    restored_update::<SnmpSettings>(&live.cx, "location", json!("tnop rack")).await;
}

#[tokio::test]
async fn ups_settings() {
    let live = live_or_skip!();
    let config = UpsSettings::observe(&live.cx, "ups")
        .await
        .unwrap()
        .unwrap();
    if config["driver"].as_str().unwrap_or_default().is_empty() {
        eprintln!("no UPS driver configured: ups.update refuses every body; skipping");
        return;
    }
    no_op_update::<UpsSettings>(&live.cx, "identifier").await;
}

#[tokio::test]
async fn support_settings() {
    let live = live_or_skip!();
    no_op_update::<SupportSettings>(&live.cx, "name").await;
}

#[tokio::test]
async fn update_settings() {
    let live = live_or_skip!();
    let before = UpdateSettings::observe(&live.cx, "update")
        .await
        .unwrap()
        .unwrap();
    let flipped = !before["autocheck"].as_bool().unwrap();
    restored_update::<UpdateSettings>(&live.cx, "autocheck", json!(flipped)).await;
}

#[tokio::test]
async fn audit_settings() {
    let live = live_or_skip!();
    let before = AuditSettings::observe(&live.cx, "audit")
        .await
        .unwrap()
        .unwrap();
    let other = if before["retention"] == 8 { 9 } else { 8 };
    restored_update::<AuditSettings>(&live.cx, "retention", json!(other)).await;
}

#[tokio::test]
async fn reporting_settings() {
    let live = live_or_skip!();
    no_op_update::<ReportingSettings>(&live.cx, "tier0_days").await;
}

#[tokio::test]
async fn reporting_exporter() {
    let live = live_or_skip!();
    lifecycle::<ReportingExporter>(
        &live.cx,
        json!({"name": live.name("graphite"), "enabled": false, "attributes": {"exporter_type": "GRAPHITE", "destination_ip": "192.0.2.10", "destination_port": 2003, "namespace": "tnop"}}),
        json!({"attributes": {"exporter_type": "GRAPHITE", "destination_ip": "192.0.2.10", "destination_port": 2003, "namespace": "tnop", "update_every": 2}}),
        |o| o["attributes"]["update_every"] == 2,
        None,
    )
    .await;
}

#[tokio::test]
async fn truenas_connect_settings() {
    let live = live_or_skip!();
    let observed = TrueNasConnectSettings::observe(&live.cx, "tn_connect")
        .await
        .expect("tn_connect.config")
        .expect("singleton");
    assert!(observed.get("enabled").is_some(), "{observed}");
}

#[tokio::test]
async fn kerberos_realm() {
    let live = live_or_skip!();
    lifecycle::<KerberosRealm>(
        &live.cx,
        json!({"realm": format!("TNOP{}.EXAMPLE.TEST", live.pid), "kdc": ["kdc1.example.test", "kdc2.example.test"], "admin_server": [], "kpasswd_server": []}),
        json!({"kdc": ["kdc3.example.test"]}),
        |o| o["kdc"] == json!(["kdc3.example.test"]),
        None,
    )
    .await;
}

#[tokio::test]
async fn kerberos_settings() {
    let live = live_or_skip!();
    no_op_update::<KerberosSettings>(&live.cx, "appdefaults_aux").await;
}

#[tokio::test]
async fn acme_dns_authenticator() {
    let live = live_or_skip!();
    let body = json!({"name": live.name("dns"), "attributes": {"authenticator": "cloudflare", "cloudflare_email": "dns@example.test", "api_key": "not-a-real-key"}});
    let created = AcmeDnsAuthenticator::create(&live.cx, body.clone(), &mut NoBracket)
        .await
        .expect("acme.dns.authenticator.create");
    let id = AcmeDnsAuthenticator::external_name_of(&created).unwrap();
    let observed = AcmeDnsAuthenticator::observe(&live.cx, &id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        diff(&body, &observed, &Rules::for_kind::<AcmeDnsAuthenticator>()).is_empty(),
        "{observed}"
    );
    assert_ne!(
        at_provider::<AcmeDnsAuthenticator>(observed)["attributes"]["api_key"],
        "not-a-real-key"
    );
    updated::<AcmeDnsAuthenticator>(&live.cx, &id, json!({"name": "tnop dns renamed"})).await;
    deleted::<AcmeDnsAuthenticator>(&live.cx, &id, None).await;
}

#[tokio::test]
async fn catalog_settings() {
    let live = live_or_skip!();
    no_op_update::<CatalogSettings>(&live.cx, "preferred_trains").await;
}

#[tokio::test]
async fn resilver_settings() {
    let live = live_or_skip!();
    let before = ResilverSettings::observe(&live.cx, "pool.resilver")
        .await
        .unwrap()
        .unwrap();
    let flipped = !before["enabled"].as_bool().unwrap();
    restored_update::<ResilverSettings>(&live.cx, "enabled", json!(flipped)).await;
}

#[tokio::test]
async fn tunable() {
    let live = live_or_skip!();
    sweep::<Tunable>(&live.cx, "comment", "tnop-", None).await;
    lifecycle::<Tunable>(
        &live.cx,
        json!({"type": "SYSCTL", "var": "kernel.printk_ratelimit", "value": "5", "comment": live.name("tunable"), "enabled": true}),
        json!({"comment": "tnop tunable renamed"}),
        |o| o["comment"] == "tnop tunable renamed",
        None,
    )
    .await;
}

#[tokio::test]
async fn certificate() {
    let live = live_or_skip!();
    sweep::<Certificate>(&live.cx, "name", "tnop", None).await;
    lifecycle::<Certificate>(
        &live.cx,
        json!({
            "name": live.name("csr"), "create_type": "CERTIFICATE_CREATE_CSR", "key_type": "RSA",
            "key_length": 2048, "digest_algorithm": "SHA256", "common": "tnop.example.test",
            "country": "US", "state": "California", "city": "Test", "organization": "tnop",
            "san": ["tnop.example.test"]
        }),
        json!({"name": "tnop_csr_renamed"}),
        |o| o["name"] == "tnop_csr_renamed",
        None,
    )
    .await;
}

#[tokio::test]
async fn ftp_settings() {
    let live = live_or_skip!();
    restored_update::<FtpSettings>(&live.cx, "port", json!(2121)).await;
}

#[tokio::test]
async fn interface() {
    let live = live_or_skip!();
    let all: Value = live
        .cx
        .client
        .call_raw("interface.query", vec![])
        .await
        .expect("interface.query");
    let id = Interface::external_name_of(&all[0]).expect("an interface has an id");
    let observed = Interface::observe(&live.cx, &id)
        .await
        .unwrap()
        .expect("the interface");
    assert_eq!(observed["name"], all[0]["name"]);
    const { assert!(Interface::OBSERVE_ONLY) };
}

#[tokio::test]
async fn static_route() {
    let live = live_or_skip!();
    assert!(
        StaticRoute::observe(&live.cx, "999999")
            .await
            .expect("staticroute.query")
            .is_none()
    );
    const { assert!(StaticRoute::OBSERVE_ONLY) };
}

#[tokio::test]
async fn network_settings() {
    let live = live_or_skip!();
    let observed = NetworkSettings::observe(&live.cx, "network.configuration")
        .await
        .unwrap()
        .unwrap();
    assert!(observed["hostname"].is_string(), "{observed}");
    const { assert!(NetworkSettings::OBSERVE_ONLY) };
}

/// Docker on the smoke pool, set once (a job) if it is not; the apps tests need it.
async fn docker_on(live: &Live, pool: &str) {
    let config = DockerSettings::observe(&live.cx, "docker")
        .await
        .unwrap()
        .unwrap();
    if config["pool"] != pool {
        let after = DockerSettings::update(&live.cx, "docker", json!({"pool": pool}))
            .await
            .expect("docker.update");
        assert_eq!(after["pool"], pool, "{after}");
    }
    // The job returns before the service is up; the registry and app calls need it running.
    for _ in 0..30 {
        let status: Value = live
            .cx
            .client
            .call_raw("docker.status", vec![])
            .await
            .expect("docker.status");
        if status["status"] == "RUNNING" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
    panic!("docker did not reach RUNNING within 90 s");
}

#[tokio::test]
async fn docker_settings() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("docker_settings") else {
        return;
    };
    docker_on(&live, pool).await;
    no_op_update::<DockerSettings>(&live.cx, "enable_image_updates").await;
}

#[tokio::test]
async fn app_registry() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("app_registry") else {
        return;
    };
    docker_on(&live, pool).await;
    let body = json!({"name": live.name("registry"), "username": "tnop", "password": "not-a-real-password", "uri": "https://registry.example.test/v1/", "description": "tnop"});
    match AppRegistry::create(&live.cx, body.clone(), &mut NoBracket).await {
        Err(e) if offline_refusal(&e) => {
            eprintln!("registry create needs the registry: {e}; skipping")
        }
        Err(e) => panic!("app.registry.create: {e}"),
        Ok(obj) => {
            let id = AppRegistry::external_name_of(&obj).unwrap();
            let observed = AppRegistry::observe(&live.cx, &id).await.unwrap().unwrap();
            assert!(
                diff(&body, &observed, &Rules::for_kind::<AppRegistry>()).is_empty(),
                "{observed}"
            );
            assert_ne!(
                at_provider::<AppRegistry>(observed)["password"],
                "not-a-real-password"
            );
            updated::<AppRegistry>(&live.cx, &id, json!({"description": "tnop renamed"})).await;
            deleted::<AppRegistry>(&live.cx, &id, None).await;
        }
    }
}

#[tokio::test]
async fn app() {
    let live = live_or_skip!();
    let Some(pool) = live.pool("app") else { return };
    docker_on(&live, pool).await;
    sweep::<App>(
        &live.cx,
        "name",
        "tnop",
        Some(json!({"remove_ix_volumes": true})),
    )
    .await;
    let name = format!("tnop{}", live.pid);
    let compose =
        "services:\n  sleeper:\n    image: alpine:3.20\n    command: [\"sleep\", \"infinity\"]\n";
    let desired = json!({"name": name, "compose": compose, "state": "RUNNING"});
    let created = match App::create(&live.cx, desired.clone(), &mut NoBracket).await {
        Err(e) if offline_refusal(&e) => {
            eprintln!("app create needs to pull an image: {e}; skipping");
            return;
        }
        other => other.expect("app.create"),
    };
    assert_eq!(
        App::external_name_of(&created).as_deref(),
        Some(name.as_str())
    );
    let observed = App::observe(&live.cx, &name)
        .await
        .unwrap()
        .expect("the app");
    assert!(
        observed["config"].is_object(),
        "retrieve_config must return the compose: {observed}"
    );
    assert_eq!(
        App::drift(&desired, &observed),
        Vec::<String>::new(),
        "{observed}"
    );
    let stopped = App::update(&live.cx, &name, json!({"state": "STOPPED"}))
        .await
        .expect("app.stop");
    assert!(
        matches!(stopped["state"].as_str(), Some("STOPPED" | "STOPPING")),
        "{stopped}"
    );
    let at = at_provider::<App>(stopped);
    assert!(
        at.get("config").is_none() && at.get("active_workloads").is_some(),
        "{at}"
    );
    deleted::<App>(
        &live.cx,
        &name,
        Some(json!({"remove_ix_volumes": true, "remove_images": false})),
    )
    .await;
}

#[tokio::test]
async fn vmware_snapshot() {
    eprintln!("VmwareSnapshot needs a vCenter to validate against; not exercised live");
}

/// Export the whole box, import it, and read the manifests back: everything parses into its
/// kind, the smoke dataset and the services are there, and no secret value reached disk.
#[cfg(feature = "import")]
#[tokio::test]
async fn export_and_import_round_trip() {
    use truenas_operator::{export, import};
    let live = live_or_skip!();
    let Some(pool) = live.pool("export round trip") else {
        return;
    };
    let dataset = live.test_dataset(pool).await;
    let tmp = tempfile::tempdir().unwrap();
    let export_dir = tmp.path().join("export");
    let report = export::run(&live.cx, &export_dir, &export::Options::default())
        .await
        .expect("export");
    assert!(report.written > 10, "{report:?}");
    assert!(
        report.denied.is_empty(),
        "the smoke key reads everything: {report:?}"
    );
    let stem = export::slug(&dataset);
    assert!(
        export_dir.join(format!("datasets/{stem}.yaml")).is_file(),
        "the test dataset is exported"
    );
    assert!(export_dir.join("systemservices").is_dir());

    let imported = import::import(&export_dir, &import::Options::default()).expect("import");
    let datasets = &imported.resources["datasets"];
    let ours = datasets
        .iter()
        .find(|d| d["metadata"]["annotations"]["truenas.vcc.sh/external-name"] == dataset)
        .expect("the test dataset imports");
    assert_eq!(ours["spec"]["managementPolicies"], json!(["Observe"]));
    assert_eq!(ours["spec"]["forProvider"]["name"], dataset);
    assert!(
        !imported.resources["systemservices"].is_empty(),
        "services import"
    );
    for w in &imported.warnings {
        eprintln!("import warning: {w}");
    }
    for entry in walk(&export_dir) {
        let text = std::fs::read_to_string(&entry).unwrap();
        assert!(
            !text.contains("not-a-real"),
            "{} holds a test secret",
            entry.display()
        );
        assert!(
            !text.contains("PRIVATE KEY"),
            "{} holds a private key",
            entry.display()
        );
    }
}

#[cfg(feature = "import")]
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}
