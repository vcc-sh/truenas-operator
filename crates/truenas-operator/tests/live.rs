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
    external::{Deletion, External, ExternalContext, NoBracket},
    kinds::{
        CronTask, Dataset, Group, NfsSettings, NfsShare, ReplicationTask, SmbSettings, SmbShare,
        SnapshotTask, SshSettings, SystemService, User, VirtualMachine, VmDevice,
    },
};

struct Live {
    cx: ExternalContext,
    pool: Option<String>,
    pid: u32,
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
    let client = Client::builder(
        Endpoint::parse(&url).expect("TRUENAS_URL"),
        Credentials {
            username,
            api_key: Secret::new(key.trim()),
        },
    )
    .insecure_skip_verify(insecure)
    .connect()
    .await
    .expect("connect to the box");
    Some(Live {
        cx: ExternalContext::new(client),
        pool: std::env::var("TRUENAS_SMOKE_POOL").ok(),
        pid: std::process::id(),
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
    let updated = K::update(cx, &id, update).await.expect("update");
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
    let after = K::update(cx, K::SERVICE, json!({ field: value }))
        .await
        .expect("update");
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
