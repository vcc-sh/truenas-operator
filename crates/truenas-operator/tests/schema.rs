//! The CRDs the build generates from `kinds.toml` and the API dump.

use serde_json::{Value, json};
use truenas_operator::{
    crd::Managed,
    kind::{Hook, Identity, Kind, Mode},
    kinds::{
        ApiKey, Dataset, Group, IpmiLan, RefKind, SshSettings, StaticRoute, SystemGeneralSettings,
        User, VirtualMachine, VmDevice, crds,
    },
};

/// The CRD as the operator serves it (`crds()`), not the raw derive: observe-only kinds have
/// their policies narrowed there.
fn crd<K: Managed>() -> Value {
    let name = K::crd().metadata.name.unwrap();
    let served = crds()
        .into_iter()
        .find(|c| c.metadata.name.as_deref() == Some(name.as_str()))
        .unwrap();
    serde_json::to_value(served).unwrap()
}

fn spec_schema<K: Managed>() -> Value {
    crd::<K>()["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"].clone()
}

fn for_provider_schema<K: Managed>() -> Value {
    spec_schema::<K>()["properties"]["forProvider"].clone()
}

#[test]
fn secret_fields_are_unwritable_inline() {
    let fp = for_provider_schema::<User>();
    assert_eq!(fp["properties"]["password"]["maxLength"], 0, "{fp}");
    assert_eq!(fp["properties"]["password"]["type"], "string");
    let required = fp["properties"]["passwordSecretRef"]["required"]
        .as_array()
        .unwrap();
    assert!(
        required.contains(&json!("name")) && required.contains(&json!("key")),
        "{required:?}"
    );
    assert!(
        fp["required"]
            .as_array()
            .is_none_or(|r| !r.contains(&json!("password")))
    );
    let ds = for_provider_schema::<Dataset>();
    let enc = &ds["properties"]["encryption_options"]["properties"];
    assert_eq!(enc["passphrase"]["maxLength"], 0);
    assert_eq!(enc["passphraseSecretRef"]["type"], "object");
    assert_eq!(enc["keySecretRef"]["type"], "object");
}

#[test]
fn refs_get_siblings_and_lists_singularise() {
    let fp = for_provider_schema::<User>();
    assert_eq!(fp["properties"]["groupRef"]["required"], json!(["name"]));
    assert_eq!(fp["properties"]["groupRefs"]["type"], "array");
    assert_eq!(
        fp["properties"]["groupRefs"]["items"]["required"],
        json!(["name"])
    );
    assert_eq!(
        for_provider_schema::<Dataset>()["properties"]["parentRef"]["type"],
        "object"
    );
    // `name` is still a property but no longer required: the parent may supply its prefix.
    assert!(
        for_provider_schema::<Dataset>()["required"]
            .as_array()
            .is_none_or(|r| !r.contains(&json!("name")))
    );
    assert_eq!(
        for_provider_schema::<VmDevice>()["properties"]["vmRef"]["type"],
        "object"
    );
}

#[test]
fn delete_options_come_from_the_delete_method() {
    let spec = spec_schema::<Dataset>();
    assert_eq!(
        spec["properties"]["deleteOptions"]["properties"]["recursive"]["type"],
        "boolean"
    );
    assert_eq!(
        spec["properties"]["deleteOptions"]["properties"]["force"]["type"],
        "boolean"
    );
    assert!(
        spec_schema::<SshSettings>()["properties"]
            .get("deleteOptions")
            .is_none()
    );
    assert_eq!(
        spec_schema::<Group>()["properties"]["deleteOptions"]["properties"]["delete_users"]["type"],
        "boolean"
    );
}

fn walk(node: &Value, path: &str, problems: &mut Vec<String>) {
    let Value::Object(map) = node else {
        return;
    };
    for forbidden in [
        "$ref",
        "oneOf",
        "anyOf",
        "allOf",
        "additionalProperties",
        "$defs",
        "const",
        "discriminator",
    ] {
        if map.contains_key(forbidden) {
            problems.push(format!("{path}: has {forbidden}"));
        }
    }
    let typed = map.contains_key("type")
        || map.get("x-kubernetes-preserve-unknown-fields") == Some(&json!(true))
        || map.get("x-kubernetes-int-or-string") == Some(&json!(true));
    let is_schema = map.contains_key("properties")
        || map.contains_key("items")
        || map.contains_key("description")
        || map.contains_key("type");
    if is_schema && !typed && !path.ends_with("/metadata") {
        problems.push(format!("{path}: no type"));
    }
    if let Some(Value::Object(props)) = map.get("properties") {
        for (k, v) in props {
            walk(v, &format!("{path}/{k}"), problems);
        }
    }
    if let Some(items) = map.get("items") {
        walk(items, &format!("{path}[]"), problems);
    }
}

#[test]
fn the_schema_is_structural() {
    let mut problems = Vec::new();
    for crd in crds() {
        let v = serde_json::to_value(&crd).unwrap();
        let name = v["spec"]["names"]["kind"].as_str().unwrap().to_owned();
        walk(
            &v["spec"]["versions"][0]["schema"]["openAPIV3Schema"],
            &name,
            &mut problems,
        );
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(crds().len() >= 14, "{}", crds().len());
}

#[test]
fn zfs_properties_are_inferred() {
    assert!(
        Dataset::COMPARE.contains(&("/compression", Mode::ZfsProperty)),
        "{:?}",
        Dataset::COMPARE
    );
    assert!(Dataset::COMPARE.contains(&("/volsize", Mode::ZfsProperty)));
    assert!(!Dataset::COMPARE.iter().any(|(p, _)| *p == "/name"));
    assert!(User::COMPARE.contains(&("/group", Mode::IdOf)));
    // The one `format: date-time` body field: the box reports it as `{"$date": ms}`.
    assert!(
        ApiKey::COMPARE.contains(&(
            "/expires_at",
            Mode::Normalized(truenas_operator::kind::Normalizer::DateTime)
        )),
        "{:?}",
        ApiKey::COMPARE
    );
}

#[test]
fn unobservable_fields_are_ignored() {
    for p in [
        "/create_ancestors",
        "/inherit_encryption",
        "/encryption_options",
        "/share_type",
    ] {
        assert!(Dataset::IGNORE.contains(&p), "{p} in {:?}", Dataset::IGNORE);
    }
    assert!(User::IGNORE.contains(&"/group_create"));
    assert!(!User::IGNORE.contains(&"/username"));
}

#[test]
fn secret_pointers_are_nested() {
    assert_eq!(
        Dataset::SECRET_BODY,
        ["/encryption_options/key", "/encryption_options/passphrase"]
    );
    assert_eq!(User::SECRET_BODY, ["/password"]);
    assert!(SshSettings::SECRET_ENTRY.contains(&"/privatekey"));
    assert!(SshSettings::SECRET_ENTRY.contains(&"/host_rsa_key"));
    assert!(!SshSettings::SECRET_ENTRY.contains(&"/host_rsa_key_pub"));
    // The display device's password sits inside the `attributes` union.
    assert_eq!(VmDevice::SECRET_BODY, ["/attributes/password"]);
    assert_eq!(VmDevice::SECRET_ENTRY, ["/attributes/password"]);
    // The entry carries the password hashes the box keeps for the user.
    assert!(
        User::SECRET_ENTRY.contains(&"/unixhash"),
        "{:?}",
        User::SECRET_ENTRY
    );
    assert!(
        User::SECRET_ENTRY.contains(&"/smbhash"),
        "{:?}",
        User::SECRET_ENTRY
    );
    // A VM entry lists its devices, display passwords included.
    assert_eq!(
        VirtualMachine::SECRET_ENTRY,
        ["/devices/*/attributes/password"]
    );
    // `pool.dataset.update` takes no encryption options: they are set at create only.
    assert!(
        Dataset::CREATE_ONLY.contains(&"/encryption_options"),
        "{:?}",
        Dataset::CREATE_ONLY
    );
    assert!(
        !User::CREATE_ONLY.contains(&"/password"),
        "{:?}",
        User::CREATE_ONLY
    );
    let attrs = &for_provider_schema::<VmDevice>()["properties"]["attributes"]["properties"];
    assert_eq!(attrs["password"]["maxLength"], 0);
    assert_eq!(attrs["passwordSecretRef"]["type"], "object");
}

#[test]
fn a_vm_device_schema_merges_the_attribute_variants() {
    let a = &for_provider_schema::<VmDevice>()["properties"]["attributes"];
    assert_eq!(a["type"], "object", "{a}");
    assert!(
        a["properties"]["dtype"]["enum"].as_array().unwrap().len() >= 7,
        "{}",
        a["properties"]["dtype"]
    );
    assert_eq!(a["properties"]["path"]["type"], "string");
}

#[test]
fn identities_and_methods_follow_the_overlay() {
    assert_eq!(Dataset::IDENTITY, Identity::Name { field: "id" });
    assert_eq!(User::IDENTITY, Identity::Integer { field: "id" });
    assert_eq!(SshSettings::IDENTITY, Identity::Singleton);
    assert_eq!(Dataset::METHODS.read.name, "pool.dataset.query");
    assert_eq!(SshSettings::METHODS.read.name, "ssh.config");
    assert!(SshSettings::METHODS.create.is_none() && SshSettings::METHODS.delete.is_none());
    assert_eq!(
        Dataset::METHODS.delete.map(|m| m.name),
        Some("pool.dataset.delete")
    );
    assert_eq!((Dataset::DATA_BEARING, User::DATA_BEARING), (true, false));
    assert_eq!(RefKind::Group.identity(), Identity::Integer { field: "id" });
    assert_eq!(RefKind::Dataset.identity(), Identity::Name { field: "id" });
    assert_eq!(Dataset::PARENT, Some(RefKind::Dataset));
    assert_eq!(
        User::REFS.iter().map(|r| r.sibling).collect::<Vec<_>>(),
        ["groupRef", "groupRefs"]
    );
    assert_eq!(User::MATCH_BY, ["username"]);
    assert_eq!(Dataset::ROLES.create, ["DATASET_WRITE"]);
    assert!(Dataset::UNORDERED.is_empty() && User::UNORDERED == ["/groups"]);
}

#[test]
fn a_query_that_takes_one_object_is_called_that_way() {
    // ipmi.lan.query takes `{query-filters, query-options}`; every other query takes the pair.
    const { assert!(IpmiLan::QUERY_OBJECT && !Dataset::QUERY_OBJECT) };
    assert_eq!(
        IpmiLan::query_params(json!([["id", "=", 1]]), IpmiLan::query_options()),
        vec![json!({"query-filters": [["id", "=", 1]], "query-options": {}})]
    );
    assert_eq!(
        Dataset::query_params(json!([]), Dataset::query_options()),
        vec![json!([]), json!({"extra": {"retrieve_children": false}})]
    );
    // One dataset is read without its subtree; a listing wants every dataset, flat.
    assert_eq!(Dataset::list_options(), json!({"extra": {"flat": true}}));
    assert_eq!(User::list_options(), User::query_options());
}

#[test]
fn observe_only_schema_admits_observe_alone() {
    // A kind whose correct hook is not implemented admits `Observe` and nothing else, in the
    // schema the API server enforces and in the constant the reconciler checks.
    const { assert!(StaticRoute::OBSERVE_ONLY) };
    let policies = &spec_schema::<StaticRoute>()["properties"]["managementPolicies"];
    let items = &policies["items"];
    assert_eq!(items["enum"], json!(["Observe"]), "{items}");
    // The API server validates a schema default against the schema: `["*"]` would make the CRD
    // itself invalid, and an omitted field would default to a policy the kind refuses.
    assert_eq!(policies["default"], json!(["Observe"]), "{policies}");
    const { assert!(!Dataset::OBSERVE_ONLY) };
    let items = &spec_schema::<Dataset>()["properties"]["managementPolicies"]["items"];
    assert!(items["enum"].as_array().unwrap().len() > 1, "{items}");
}

#[test]
fn after_update_hooks_come_from_the_overlay() {
    assert_eq!(SystemGeneralSettings::AFTER_UPDATE, [Hook::UiRestart]);
    assert!(Dataset::AFTER_UPDATE.is_empty());
}

#[test]
fn milestone_4_storage_and_sharing_kinds_generate() {
    use truenas_operator::kinds::{
        CloudBackup, CloudCredential, CloudSyncTask, Disk, FcHost, FcPort, IscsiAuth, IscsiExtent,
        IscsiGlobalSettings, IscsiInitiator, IscsiPortal, IscsiTarget, IscsiTargetExtent,
        KeychainCredential, NvmetGlobalSettings, NvmetHost, NvmetHostSubsystem, NvmetNamespace,
        NvmetPort, NvmetPortSubsystem, NvmetSubsystem, ReplicationSettings, RsyncTask, ScrubTask,
        Snapshot,
    };
    let names: Vec<String> = crds().into_iter().filter_map(|c| c.metadata.name).collect();
    for expected in [
        "snapshots.storage.truenas.vcc.sh",
        "scrubtasks.storage.truenas.vcc.sh",
        "rsynctasks.storage.truenas.vcc.sh",
        "cloudcredentials.storage.truenas.vcc.sh",
        "cloudsynctasks.storage.truenas.vcc.sh",
        "cloudbackups.storage.truenas.vcc.sh",
        "keychaincredentials.storage.truenas.vcc.sh",
        "replicationsettings.storage.truenas.vcc.sh",
        "disks.storage.truenas.vcc.sh",
        "iscsiportals.sharing.truenas.vcc.sh",
        "iscsiinitiators.sharing.truenas.vcc.sh",
        "iscsiauths.sharing.truenas.vcc.sh",
        "iscsitargets.sharing.truenas.vcc.sh",
        "iscsiextents.sharing.truenas.vcc.sh",
        "iscsitargetextents.sharing.truenas.vcc.sh",
        "iscsiglobalsettings.sharing.truenas.vcc.sh",
        "nvmetsubsystems.sharing.truenas.vcc.sh",
        "nvmetports.sharing.truenas.vcc.sh",
        "nvmethosts.sharing.truenas.vcc.sh",
        "nvmetnamespaces.sharing.truenas.vcc.sh",
        "nvmethostsubsystems.sharing.truenas.vcc.sh",
        "nvmetportsubsystems.sharing.truenas.vcc.sh",
        "nvmetglobalsettings.sharing.truenas.vcc.sh",
        "fcports.sharing.truenas.vcc.sh",
        "fchosts.sharing.truenas.vcc.sh",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} missing from {names:?}"
        );
    }
    const { assert!(IscsiExtent::DATA_BEARING) };
    const { assert!(Snapshot::DATA_BEARING) };
    const { assert!(NvmetNamespace::DATA_BEARING) };
    assert_eq!(
        IscsiTargetExtent::REFS
            .iter()
            .map(|r| r.sibling)
            .collect::<Vec<_>>(),
        ["extentRef", "targetRef"]
    );
    assert_eq!(NvmetHost::SECRET_BODY, ["/dhchap_ctrl_key", "/dhchap_key"]);
    assert_eq!(KeychainCredential::SECRET_BODY, ["/attributes/private_key"]);
    assert!(Disk::METHODS.create.is_none() && Disk::METHODS.delete.is_none());
    assert!(ReplicationSettings::METHODS.create.is_none());
    // Boolean delete options are a `deleteOptions: true|false` schema, still gated when data-bearing.
    assert_eq!(
        spec_schema::<IscsiExtent>()["properties"]["deleteOptions"]["type"],
        "boolean"
    );
    assert!(
        spec_schema::<IscsiGlobalSettings>()["properties"]
            .get("deleteOptions")
            .is_none()
    );
    let _ = (
        CloudBackup::SERVICE,
        CloudCredential::SERVICE,
        CloudSyncTask::SERVICE,
        FcHost::SERVICE,
        FcPort::SERVICE,
        IscsiAuth::SERVICE,
        IscsiInitiator::SERVICE,
        IscsiPortal::SERVICE,
        IscsiTarget::SERVICE,
        NvmetGlobalSettings::SERVICE,
        NvmetHostSubsystem::SERVICE,
        NvmetPort::SERVICE,
        NvmetPortSubsystem::SERVICE,
        NvmetSubsystem::SERVICE,
        RsyncTask::SERVICE,
        ScrubTask::SERVICE,
    );
}

#[test]
fn milestone_4_accounts_and_system_kinds_generate() {
    use truenas_operator::kinds::{
        AclTemplate, AcmeDnsAuthenticator, AlertClassesSettings, AlertService, ApiKey,
        AuditSettings, CatalogSettings, Certificate, DirectoryServicesSettings, FailoverSettings,
        InitShutdownScript, IpmiLan, Jbof, KerberosKeytab, KerberosRealm, KerberosSettings,
        KmipSettings, MailSettings, NtpServer, Privilege, ReportingExporter, ReportingSettings,
        ResilverSettings, SnmpSettings, SupportSettings, SystemAdvancedSettings,
        SystemDatasetSettings, SystemSecuritySettings, TrueCommandSettings, TrueNasConnectSettings,
        Tunable, TwoFactorSettings, UpdateSettings, UpsSettings,
    };
    let names: Vec<String> = crds().into_iter().filter_map(|c| c.metadata.name).collect();
    for expected in [
        "privileges.accounts.truenas.vcc.sh",
        "apikeys.accounts.truenas.vcc.sh",
        "twofactorsettings.accounts.truenas.vcc.sh",
        "acltemplates.accounts.truenas.vcc.sh",
        "initshutdownscripts.system.truenas.vcc.sh",
        "ntpservers.system.truenas.vcc.sh",
        "systemadvancedsettings.system.truenas.vcc.sh",
        "systemsecuritysettings.system.truenas.vcc.sh",
        "systemdatasetsettings.system.truenas.vcc.sh",
        "mailsettings.system.truenas.vcc.sh",
        "alertservices.system.truenas.vcc.sh",
        "alertclassessettings.system.truenas.vcc.sh",
        "snmpsettings.system.truenas.vcc.sh",
        "upssettings.system.truenas.vcc.sh",
        "supportsettings.system.truenas.vcc.sh",
        "updatesettings.system.truenas.vcc.sh",
        "auditsettings.system.truenas.vcc.sh",
        "reportingsettings.system.truenas.vcc.sh",
        "reportingexporters.system.truenas.vcc.sh",
        "truenasconnectsettings.system.truenas.vcc.sh",
        "truecommandsettings.system.truenas.vcc.sh",
        "failoversettings.system.truenas.vcc.sh",
        "kerberosrealms.system.truenas.vcc.sh",
        "kerberoskeytabs.system.truenas.vcc.sh",
        "kerberossettings.system.truenas.vcc.sh",
        "acmednsauthenticators.system.truenas.vcc.sh",
        "catalogsettings.system.truenas.vcc.sh",
        "resilversettings.system.truenas.vcc.sh",
        "tunables.system.truenas.vcc.sh",
        "certificates.system.truenas.vcc.sh",
        "directoryservicessettings.system.truenas.vcc.sh",
        "kmipsettings.system.truenas.vcc.sh",
        "jbofs.system.truenas.vcc.sh",
        "ipmilans.system.truenas.vcc.sh",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} missing from {names:?}"
        );
    }
    assert_eq!(SystemGeneralSettings::AFTER_UPDATE, [Hook::UiRestart]);
    assert!(Tunable::METHODS.create.unwrap().job);
    assert!(Certificate::METHODS.delete.unwrap().job);
    assert!(SystemSecuritySettings::METHODS.update.unwrap().job);
    assert_eq!(Certificate::SECRET_BODY, ["/passphrase", "/privatekey"]);
    assert_eq!(
        MailSettings::SECRET_BODY,
        ["/oauth/client_secret", "/oauth/refresh_token", "/pass"]
    );
    assert!(
        AlertService::SECRET_BODY.contains(&"/attributes/url"),
        "{:?}",
        AlertService::SECRET_BODY
    );
    assert!(ApiKey::SECRET_ENTRY.contains(&"/keyhash"));
    assert_eq!(KerberosKeytab::SECRET_BODY, ["/file"]);
    assert!(IpmiLan::METHODS.create.is_none());
    let _ = (
        AcmeDnsAuthenticator::SERVICE,
        AclTemplate::SERVICE,
        AlertClassesSettings::SERVICE,
        AuditSettings::SERVICE,
        CatalogSettings::SERVICE,
        DirectoryServicesSettings::SERVICE,
        FailoverSettings::SERVICE,
        InitShutdownScript::SERVICE,
        Jbof::SERVICE,
        KerberosRealm::SERVICE,
        KerberosSettings::SERVICE,
        KmipSettings::SERVICE,
        NtpServer::SERVICE,
        Privilege::SERVICE,
        ReportingExporter::SERVICE,
        ReportingSettings::SERVICE,
        ResilverSettings::SERVICE,
        SnmpSettings::SERVICE,
        SupportSettings::SERVICE,
        SystemAdvancedSettings::SERVICE,
        SystemDatasetSettings::SERVICE,
        TrueCommandSettings::SERVICE,
        TrueNasConnectSettings::SERVICE,
        TwoFactorSettings::SERVICE,
        UpdateSettings::SERVICE,
        UpsSettings::SERVICE,
    );
}

#[test]
fn milestone_4_network_virt_and_apps_kinds_generate() {
    use truenas_operator::kinds::{
        App, AppRegistry, DockerSettings, FtpSettings, Interface, NetworkSettings, VmwareSnapshot,
    };
    let names: Vec<String> = crds().into_iter().filter_map(|c| c.metadata.name).collect();
    for expected in [
        "interfaces.network.truenas.vcc.sh",
        "networksettings.network.truenas.vcc.sh",
        "ftpsettings.network.truenas.vcc.sh",
        "vmwaresnapshots.virt.truenas.vcc.sh",
        "appregistries.apps.truenas.vcc.sh",
        "dockersettings.apps.truenas.vcc.sh",
        "apps.apps.truenas.vcc.sh",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} missing from {names:?}"
        );
    }
    const { assert!(Interface::OBSERVE_ONLY && NetworkSettings::OBSERVE_ONLY) };
    const { assert!(!FtpSettings::OBSERVE_ONLY) };
    assert!(DockerSettings::METHODS.update.unwrap().job);
    assert_eq!(VmwareSnapshot::SECRET_BODY, ["/password"]);
    assert_eq!(AppRegistry::SECRET_BODY, ["/password"]);
    // The hand-written App: a compose string, a name and a wanted state; delete options from
    // `AppDelete`; data-bearing so cleanup waits for them.
    const { assert!(App::DATA_BEARING) };
    let fp = for_provider_schema::<App>();
    assert_eq!(fp["required"], json!(["compose", "name"]), "{fp}");
    assert_eq!(
        fp["properties"]["state"]["enum"],
        json!(["RUNNING", "STOPPED"]),
        "{fp}"
    );
    let del = &spec_schema::<App>()["properties"]["deleteOptions"]["properties"];
    assert!(del.get("remove_ix_volumes").is_some(), "{del}");
    assert!(App::METHODS.create.unwrap().job && App::METHODS.delete.unwrap().job);
}

#[test]
fn a_write_result_secret_is_redacted_from_status() {
    // `api_key.create` answers with the entry plus the plaintext `key`; the create result is what
    // the reconciler stores, so the result model's secrets are entry secrets too.
    use truenas_operator::kinds::ApiKey;
    assert!(
        ApiKey::SECRET_ENTRY.contains(&"/key"),
        "{:?}",
        ApiKey::SECRET_ENTRY
    );
    let at = truenas_operator::reconcile::at_provider::<ApiKey>(json!({
        "id": 3, "name": "k", "keyhash": "$pbkdf2…", "key": "3-plaintext"
    }));
    assert_ne!(at["key"], "3-plaintext", "{at}");
    assert_ne!(at["keyhash"], "$pbkdf2…", "{at}");
}

#[test]
fn full_update_kinds_and_milestone_4_compare_pins() {
    use truenas_operator::{
        kind::Mode,
        kinds::{AlertService, CloudBackup, CloudSyncTask, MailSettings, Snapshot, UpsSettings},
    };
    // `mail.update`, `ups.update` and `alertservice.update` validate the whole body, so the
    // whole desired body is sent, not the drifted fields.
    const { assert!(MailSettings::UPDATE_FULL && UpsSettings::UPDATE_FULL && AlertService::UPDATE_FULL) };
    const { assert!(!Dataset::UPDATE_FULL && !SshSettings::UPDATE_FULL) };
    // A snapshot's create `name` is the short name while the entry's is `dataset@name`.
    assert!(
        Snapshot::IGNORE.contains(&"/name"),
        "{:?}",
        Snapshot::IGNORE
    );
    // The entry nests the credential object where the body takes its id.
    assert!(CloudSyncTask::COMPARE.contains(&("/credentials", Mode::IdOf)));
    assert!(CloudBackup::COMPARE.contains(&("/credentials", Mode::IdOf)));
}
