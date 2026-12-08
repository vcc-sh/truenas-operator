//! End to end against a real API server and a mock box.
//!
//! Needs a cluster: set `TRUENAS_OPERATOR_E2E_KUBECONFIG` to a kubeconfig (a throwaway k3s in
//! Docker works). Without it the test passes trivially so `cargo test` stays green offline.
//!
//! Flow: install the CRDs, create a ProviderConfig + Secret pointing at the mock, create a
//! Group with `managementPolicies: [Observe]` and no external name, reconcile, and check that
//! it adopted the box's group by name and reported drift without writing. Allow `Update`,
//! reconcile again, and check one `group.update` happened and drift cleared. Then a Dataset
//! with `deletionPolicy: Delete` and no `deleteOptions` is deleted: it stays Terminating with
//! `DeleteOptionsRequired` until the policy is switched to Orphan.

use std::{sync::Arc, time::Duration};

use k8s_openapi::{
    api::core::v1::{Namespace, Secret},
    apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition,
};
use kube::{
    Api, Client, CustomResourceExt, ResourceExt,
    api::{DeleteParams, Patch, PatchParams, PostParams},
    config::{KubeConfigOptions, Kubeconfig},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use truenas_mock::{MockBox, Reply, TEST_KEY};
use truenas_operator::{
    Error, annotations,
    crd::{ConditionType, ProviderConfig, Reason},
    kinds::{Dataset, Group},
    reconcile::{Context, Controlled, reconcile},
};

const NS: &str = "truenas-e2e";

async fn cluster() -> Option<Client> {
    let path = std::env::var("TRUENAS_OPERATOR_E2E_KUBECONFIG").ok()?;
    let kubeconfig = Kubeconfig::read_from(path).expect("read kubeconfig");
    let config = kube::Config::from_custom_kubeconfig(kubeconfig, &KubeConfigOptions::default())
        .await
        .expect("kube config");
    Some(Client::try_from(config).expect("kube client"))
}

/// The box: one group whose `smb` flag the test flips, one dataset.
struct Box_ {
    mock: MockBox,
    group: Arc<Mutex<Value>>,
}

async fn start_box() -> Box_ {
    let mock = MockBox::start().await;
    let group = Arc::new(Mutex::new(json!({
        "id": 1001, "gid": 1001, "name": "ops", "builtin": false, "smb": true,
        "sudo_commands": [], "sudo_commands_nopasswd": [], "users": [], "local": true
    })));
    let g = group.clone();
    mock.on("group.query", move |_| Reply::ok(json!([g.lock().clone()])));
    let g = group.clone();
    mock.on("group.update", move |params| {
        let mut current = g.lock();
        if let (Some(id), Some(Value::Object(changes))) = (params.first(), params.get(1))
            && *id == current["id"]
        {
            for (k, v) in changes {
                current[k] = v.clone();
            }
        }
        Reply::ok(current["id"].clone())
    });
    mock.on("pool.dataset.query", |_| {
        Reply::ok(json!([{
            "id": "tank/x", "name": "tank/x", "pool": "tank", "type": "FILESYSTEM",
            "mountpoint": "/mnt/tank/x", "children": []
        }]))
    });
    mock.on("pool.dataset.delete", |_| Reply::ok(Value::Null));
    Box_ { mock, group }
}

async fn install(client: &Client, crds: &[CustomResourceDefinition]) {
    let api: Api<CustomResourceDefinition> = Api::all(client.clone());
    for crd in crds {
        api.patch(
            &crd.name_any(),
            &PatchParams::apply("e2e").force(),
            &Patch::Apply(crd),
        )
        .await
        .expect("apply crd");
    }
    for crd in crds {
        for _ in 0..50 {
            let current = api.get(&crd.name_any()).await.expect("get crd");
            let established = current
                .status
                .and_then(|s| s.conditions)
                .unwrap_or_default()
                .iter()
                .any(|c| c.type_ == "Established" && c.status == "True");
            if established {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

async fn create_or_replace<K>(api: &Api<K>, obj: &K)
where
    K: kube::Resource<DynamicType = ()>
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + std::fmt::Debug,
{
    let name = obj.name_any();
    if api.get_opt(&name).await.expect("get").is_some() {
        // Leftovers of an earlier run carry the finalizer and no controller to remove it.
        api.patch(
            &name,
            &PatchParams::default(),
            &Patch::Merge(json!({"metadata": {"finalizers": null}})),
        )
        .await
        .expect("strip finalizers");
        let _ = api.delete(&name, &DeleteParams::default()).await;
        for _ in 0..50 {
            if api.get_opt(&name).await.expect("get").is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    api.create(&PostParams::default(), obj)
        .await
        .expect("create");
}

/// Reconcile `name` until it has been applied: the first pass on a new object only adds the
/// finalizer and returns, the second runs `apply`.
async fn settle<K: truenas_operator::external::External>(
    api: &Api<K>,
    name: &str,
    cc: Arc<Controlled<K>>,
) -> Result<(), Error> {
    let obj = api.get(name).await.expect("get");
    let had_finalizer = obj
        .finalizers()
        .iter()
        .any(|f| f == truenas_operator::FINALIZER);
    reconcile::<K>(Arc::new(obj), cc.clone()).await?;
    if !had_finalizer {
        let obj = api.get(name).await.expect("get");
        reconcile::<K>(Arc::new(obj), cc).await?;
    }
    Ok(())
}

fn condition(
    conditions: &[truenas_operator::crd::Condition],
    type_: ConditionType,
) -> &truenas_operator::crd::Condition {
    conditions
        .iter()
        .find(|c| c.type_ == type_)
        .unwrap_or_else(|| panic!("no {type_:?} condition in {conditions:?}"))
}

#[tokio::test]
async fn adopt_update_and_the_delete_gate() {
    let Some(client) = cluster().await else {
        eprintln!("TRUENAS_OPERATOR_E2E_KUBECONFIG not set; skipping");
        return;
    };
    let the_box = start_box().await;
    install(
        &client,
        &[ProviderConfig::crd(), Group::crd(), Dataset::crd()],
    )
    .await;

    let namespaces: Api<Namespace> = Api::all(client.clone());
    let ns: Namespace = serde_json::from_value(json!({"metadata": {"name": NS}})).unwrap();
    if namespaces.get_opt(NS).await.unwrap().is_none() {
        namespaces
            .create(&PostParams::default(), &ns)
            .await
            .unwrap();
    }
    let secrets: Api<Secret> = Api::namespaced(client.clone(), NS);
    let secret: Secret = serde_json::from_value(json!({
        "metadata": {"name": "box", "namespace": NS},
        "stringData": {"api-key": TEST_KEY}
    }))
    .unwrap();
    create_or_replace(&secrets, &secret).await;
    let providers: Api<ProviderConfig> = Api::namespaced(client.clone(), NS);
    let provider: ProviderConfig = serde_json::from_value(json!({
        "apiVersion": "truenas.vcc.sh/v1alpha1", "kind": "ProviderConfig",
        "metadata": {"name": "default", "namespace": NS},
        "spec": {"url": the_box.mock.url(), "username": "admin", "apiKeySecretRef": {"name": "box"}}
    }))
    .unwrap();
    create_or_replace(&providers, &provider).await;

    let ctx = Arc::new(Context::new(client.clone(), Duration::from_secs(300)));

    // Observe only: adopt the group by name, report the drift, write nothing.
    let groups: Api<Group> = Api::namespaced(client.clone(), NS);
    let group: Group = serde_json::from_value(json!({
        "apiVersion": "accounts.truenas.vcc.sh/v1alpha1", "kind": "Group",
        "metadata": {"name": "ops", "namespace": NS},
        "spec": {"forProvider": {"name": "ops", "smb": false}, "managementPolicies": ["Observe"]}
    }))
    .unwrap();
    create_or_replace(&groups, &group).await;
    let cc = Controlled::<Group>::detached(ctx.clone());
    settle(&groups, "ops", cc.clone())
        .await
        .expect("first reconcile");
    let obj = groups.get("ops").await.unwrap();
    assert_eq!(
        obj.annotations()
            .get(annotations::EXTERNAL_NAME)
            .map(String::as_str),
        Some("1001")
    );
    let status = obj.status.clone().expect("status written");
    assert_eq!(status.external_name.as_deref(), Some("1001"));
    let up_to_date = condition(&status.conditions, ConditionType::UpToDate);
    assert!(!up_to_date.is_true(), "{up_to_date:?}");
    assert_eq!(up_to_date.reason, Reason::UpdateNotAllowed);
    assert!(
        up_to_date.message.contains("/smb"),
        "{}",
        up_to_date.message
    );
    assert!(condition(&status.conditions, ConditionType::Ready).is_true());
    assert!(the_box.mock.received_for("group.update").is_empty());

    // Allow everything: one update, then in sync.
    groups
        .patch(
            "ops",
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"managementPolicies": ["*"]}})),
        )
        .await
        .unwrap();
    settle(&groups, "ops", cc.clone())
        .await
        .expect("second reconcile");
    let updates = the_box.mock.received_for("group.update");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].params, vec![json!(1001), json!({"smb": false})]);
    assert_eq!(the_box.group.lock()["smb"], false);
    let obj = groups.get("ops").await.unwrap();
    let status = obj.status.clone().unwrap();
    assert!(
        condition(&status.conditions, ConditionType::UpToDate).is_true(),
        "{:?}",
        status.conditions
    );
    assert_eq!(
        status.at_provider.as_ref().map(|p| p.0["smb"].clone()),
        Some(json!(false))
    );

    // The delete gate: Delete on a data-bearing kind without deleteOptions is refused.
    let datasets: Api<Dataset> = Api::namespaced(client.clone(), NS);
    let dataset: Dataset = serde_json::from_value(json!({
        "apiVersion": "storage.truenas.vcc.sh/v1alpha1", "kind": "Dataset",
        "metadata": {"name": "x", "namespace": NS, "annotations": {annotations::EXTERNAL_NAME: "tank/x"}},
        "spec": {"forProvider": {"name": "tank/x"}, "deletionPolicy": "Delete"}
    }))
    .unwrap();
    create_or_replace(&datasets, &dataset).await;
    let dc = Controlled::<Dataset>::detached(ctx.clone());
    settle(&datasets, "x", dc.clone())
        .await
        .expect("dataset reconcile");
    let obj = datasets.get("x").await.unwrap();
    assert!(
        obj.finalizers()
            .iter()
            .any(|f| f == truenas_operator::FINALIZER),
        "{:?}",
        obj.finalizers()
    );
    datasets
        .delete("x", &DeleteParams::default())
        .await
        .unwrap();
    let obj = datasets.get("x").await.unwrap();
    assert!(obj.metadata.deletion_timestamp.is_some());
    let err = reconcile::<Dataset>(Arc::new(obj), dc.clone())
        .await
        .expect_err("refused");
    assert!(matches!(err, Error::DeleteOptionsRequired), "{err}");
    let obj = datasets.get("x").await.expect("still there, terminating");
    let status = obj.status.clone().unwrap();
    let synced = condition(&status.conditions, ConditionType::Synced);
    assert_eq!(synced.reason, Reason::DeleteOptionsRequired);
    assert!(the_box.mock.received_for("pool.dataset.delete").is_empty());

    // Switching to Orphan lets it go without touching the box.
    datasets
        .patch(
            "x",
            &PatchParams::default(),
            &Patch::Merge(json!({"spec": {"deletionPolicy": "Orphan"}})),
        )
        .await
        .unwrap();
    let obj = datasets.get("x").await.unwrap();
    reconcile::<Dataset>(Arc::new(obj), dc)
        .await
        .expect("orphan cleanup");
    for _ in 0..50 {
        if datasets.get_opt("x").await.unwrap().is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        datasets.get_opt("x").await.unwrap().is_none(),
        "dataset resource gone"
    );
    assert!(the_box.mock.received_for("pool.dataset.delete").is_empty());
}
