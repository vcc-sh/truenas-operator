//! `SystemService`: whether a box service starts on boot and whether it runs now. Hand-written:
//! the API has no create or delete, the identity is the service name, and "running" is a pair
//! of start/stop calls rather than a field.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Error,
    compare::{self, Rules},
    crd::managed::managed_kind,
    external::{Deletion, External, ExternalContext, JobBracket, call, read},
    kind::{Hook, Identity, Kind, Method, Methods, Mode, Ref, Roles},
    kinds::RefKind,
};

/// The services `service.query` lists on a 25.10 box.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ServiceName {
    /// SMB, which the API still calls `cifs`.
    Cifs,
    Ftp,
    Iscsitarget,
    Nfs,
    Snmp,
    Ssh,
    Ups,
    Nvmet,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemServiceForProvider {
    pub service: ServiceName,
    /// Start on boot.
    pub enable: bool,
    /// Be running now.
    pub running: bool,
}

managed_kind! {
    /// A system service (`service`): enabled at boot and running, or not.
    group: "system.truenas.vcc.sh",
    kind: SystemService = "SystemService",
    plural: "systemservices",
    shortname: "tnsvc",
    spec: SystemServiceSpec,
    status: SystemServiceStatus = "SystemServiceStatus",
    for_provider: SystemServiceForProvider,
}

const QUERY: Method = Method {
    name: "service.query",
    job: false,
};
const UPDATE: Method = Method {
    name: "service.update",
    job: false,
};
const START: Method = Method {
    name: "service.start",
    job: false,
};
const STOP: Method = Method {
    name: "service.stop",
    job: false,
};

impl Kind for SystemService {
    const SERVICE: &'static str = "service";
    const IDENTITY: Identity = Identity::Name { field: "service" };
    const METHODS: Methods = Methods {
        read: QUERY,
        create: None,
        update: Some(UPDATE),
        delete: None,
    };
    const MATCH_BY: &'static [&'static str] = &["service"];
    const IGNORE: &'static [&'static str] = &[];
    const UNORDERED: &'static [&'static str] = &[];
    const COMPARE: &'static [(&'static str, Mode)] = &[("/running", Mode::Custom)];
    const SECRET_BODY: &'static [&'static str] = &[];
    const SECRET_ENTRY: &'static [&'static str] = &[];
    const CREATE_ONLY: &'static [&'static str] = &[];
    const OBSERVE_ONLY: bool = false;
    const AFTER_UPDATE: &'static [Hook] = &[];
    const UPDATE_FULL: bool = false;
    const REFS: &'static [Ref] = &[];
    const PARENT: Option<RefKind> = None;
    const DATA_BEARING: bool = false;
    const ROLES: Roles = Roles {
        read: &["SERVICE_READ"],
        create: &[],
        update: &["SERVICE_WRITE"],
        delete: &[],
    };
}

fn is_running(entry: &Value) -> bool {
    entry["state"].as_str() == Some("RUNNING")
}

impl External for SystemService {
    async fn observe(cx: &ExternalContext, external: &str) -> Result<Option<Value>, Error> {
        let result = read(
            cx,
            &QUERY,
            vec![json!([["service", "=", external]]), json!({})],
        )
        .await?;
        Ok(result.as_array().and_then(|a| a.first().cloned()))
    }

    async fn list(cx: &ExternalContext) -> Result<Vec<Value>, Error> {
        let result = read(cx, &QUERY, vec![json!([]), json!({})]).await?;
        Ok(result.as_array().cloned().unwrap_or_default())
    }

    async fn find(cx: &ExternalContext, desired: &Value) -> Result<Option<Value>, Error> {
        match desired["service"].as_str() {
            Some(name) => Self::observe(cx, name).await,
            None => Ok(None),
        }
    }

    /// `running` is the entry's `state`; `service` and `enable` are the entry's own.
    fn import_body(entry: &Value) -> Option<Result<Value, String>> {
        let service = entry["service"].as_str()?;
        Some(Ok(json!({
            "service": service,
            "enable": entry["enable"].as_bool().unwrap_or(false),
            "running": is_running(entry),
        })))
    }

    async fn create(
        _: &ExternalContext,
        _: Value,
        _: &mut impl JobBracket,
    ) -> Result<Value, Error> {
        Err(Error::Invalid("system services cannot be created".into()))
    }

    async fn update(cx: &ExternalContext, external: &str, body: Value) -> Result<Value, Error> {
        let mut bracket = crate::external::NoBracket;
        if let Some(enable) = body.get("enable").and_then(Value::as_bool) {
            call(
                cx,
                &UPDATE,
                vec![json!(external), json!({"enable": enable})],
                &mut bracket,
            )
            .await?;
        }
        if let Some(wanted) = body.get("running").and_then(Value::as_bool) {
            let current = Self::observe(cx, external)
                .await?
                .ok_or_else(|| Error::Invalid(format!("service {external} vanished")))?;
            if wanted != is_running(&current) {
                let method = if wanted { &START } else { &STOP };
                let ok = call(
                    cx,
                    method,
                    vec![json!(external), json!({"silent": false})],
                    &mut bracket,
                )
                .await?;
                if ok == Value::Bool(false) {
                    return Err(Error::Provider(format!(
                        "{}: the box reported failure for {external}",
                        method.name
                    )));
                }
            }
        }
        Self::observe(cx, external)
            .await?
            .ok_or_else(|| Error::Invalid(format!("service {external} vanished")))
    }

    async fn delete(_: &ExternalContext, _: &str, _: Option<Value>) -> Result<Deletion, Error> {
        Err(Error::Invalid("system services cannot be deleted".into()))
    }

    fn external_name_of(observed: &Value) -> Option<String> {
        observed["service"].as_str().map(str::to_owned)
    }

    fn drift(desired: &Value, observed: &Value) -> Vec<String> {
        let mut out = compare::diff(desired, observed, &Rules::for_kind::<Self>());
        if let Some(wanted) = desired["running"].as_bool()
            && wanted != is_running(observed)
        {
            out.push("/running".into());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_is_derived_from_the_state() {
        let desired = json!({"service": "ssh", "enable": true, "running": true});
        let stopped =
            json!({"id": 11, "service": "ssh", "enable": true, "state": "STOPPED", "pids": []});
        assert_eq!(SystemService::drift(&desired, &stopped), ["/running"]);
        let running =
            json!({"id": 11, "service": "ssh", "enable": false, "state": "RUNNING", "pids": [1]});
        assert_eq!(SystemService::drift(&desired, &running), ["/enable"]);
        assert_eq!(
            SystemService::external_name_of(&running).as_deref(),
            Some("ssh")
        );
    }

    #[test]
    fn service_names_use_the_api_spelling() {
        assert_eq!(serde_json::to_value(ServiceName::Cifs).unwrap(), "cifs");
        assert_eq!(
            "iscsitarget".parse::<ServiceName>(),
            Ok(ServiceName::Iscsitarget)
        );
        // In the CRD the variant docs collapse into one string enum.
        let crd = serde_json::to_value(<SystemService as kube::CustomResourceExt>::crd()).unwrap();
        let service = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
            ["properties"]["forProvider"]["properties"]["service"];
        assert_eq!(service["type"], "string", "{service}");
        assert_eq!(
            service["enum"].as_array().map(Vec::len),
            Some(8),
            "{service}"
        );
    }
}
