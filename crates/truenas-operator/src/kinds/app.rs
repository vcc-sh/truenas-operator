//! `App`: a custom (compose-defined) application. Hand-written: the API's create body is a
//! discriminated bag of catalog and custom fields, the configuration comes back through a query
//! option rather than the entry, and "running" is a pair of start/stop jobs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Error,
    compare::{self, Rules},
    crd::managed::managed_kind,
    external::{
        Deletion, External, ExternalContext, JobBracket, NoBracket, call, deletion_after_error,
        read,
    },
    kind::{Hook, Identity, Kind, Method, Methods, Mode, Ref, Roles},
    kinds::RefKind,
};

/// Whether the app should run.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display,
)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum AppState {
    #[default]
    Running,
    Stopped,
}

impl AppState {
    /// Whether the box's reported state satisfies this one (`DEPLOYING` is on its way to
    /// running, `STOPPING` to stopped; `CRASHED` satisfies neither).
    fn is_met_by(self, reported: &str) -> bool {
        match self {
            Self::Running => matches!(reported, "RUNNING" | "DEPLOYING"),
            Self::Stopped => matches!(reported, "STOPPED" | "STOPPING"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppForProvider {
    /// The app's name on the box; its external name.
    pub name: String,
    /// The compose file, as YAML. Compared parsed, so formatting does not count as drift.
    pub compose: String,
    #[serde(default)]
    pub state: AppState,
}

/// `app.delete` options (`AppDelete`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AppDeleteOptions {
    /// Remove the Docker images the app used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_images: Option<bool>,
    /// Remove the TrueNAS-managed volumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_ix_volumes: Option<bool>,
    /// Remove the TrueNAS-managed volumes even when they hold data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_remove_ix_volumes: Option<bool>,
    /// Remove a custom app even when the box thinks it holds important data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_remove_custom_app: Option<bool>,
}

managed_kind! {
    /// A custom application (`app`): a compose file and whether it runs.
    group: "apps.truenas.vcc.sh",
    kind: App = "App",
    plural: "apps",
    shortname: "tnapp",
    spec: AppSpec,
    status: AppStatus = "AppStatus",
    for_provider: AppForProvider,
    delete_options: AppDeleteOptions,
}

const QUERY: Method = Method {
    name: "app.query",
    job: false,
};
const CREATE: Method = Method {
    name: "app.create",
    job: true,
};
const UPDATE: Method = Method {
    name: "app.update",
    job: true,
};
const DELETE: Method = Method {
    name: "app.delete",
    job: true,
};
const START: Method = Method {
    name: "app.start",
    job: true,
};
const STOP: Method = Method {
    name: "app.stop",
    job: true,
};

/// Entry fields `status.atProvider` keeps: the summary, not the compose (which may carry
/// secrets in environment variables) nor the catalog metadata.
const AT_PROVIDER: &[&str] = &[
    "name",
    "id",
    "state",
    "version",
    "human_version",
    "upgrade_available",
    "image_updates_available",
    "active_workloads",
    "portals",
];

impl Kind for App {
    const SERVICE: &'static str = "app";
    const IDENTITY: Identity = Identity::Name { field: "name" };
    const METHODS: Methods = Methods {
        read: QUERY,
        create: Some(CREATE),
        update: Some(UPDATE),
        delete: Some(DELETE),
    };
    const MATCH_BY: &'static [&'static str] = &["name"];
    const IGNORE: &'static [&'static str] = &[];
    const UNORDERED: &'static [&'static str] = &[];
    const COMPARE: &'static [(&'static str, Mode)] =
        &[("/compose", Mode::Custom), ("/state", Mode::Custom)];
    const SECRET_BODY: &'static [&'static str] = &[];
    const SECRET_ENTRY: &'static [&'static str] = &[];
    const CREATE_ONLY: &'static [&'static str] = &["/name"];
    const OBSERVE_ONLY: bool = false;
    const AFTER_UPDATE: &'static [Hook] = &[];
    const UPDATE_FULL: bool = false;
    const REFS: &'static [Ref] = &[];
    const PARENT: Option<RefKind> = None;
    const DATA_BEARING: bool = true;
    const ROLES: Roles = Roles {
        read: &["APPS_READ"],
        create: &["APPS_WRITE"],
        update: &["APPS_WRITE"],
        delete: &["APPS_WRITE"],
    };
}

fn wanted_state(body: &Value) -> Result<Option<AppState>, Error> {
    match body.get("state") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|e| Error::Invalid(format!("app state: {e}"))),
    }
}

/// The compose parsed the way the box parses it. serde reads YAML 1.2, where `yes`, `on`,
/// `53:53` and `0755` are strings; the middleware stores PyYAML's YAML 1.1 reading of the same
/// text, where they are a boolean, a boolean, the sexagesimal 3233 and the octal 493, while a
/// quoted `"53:53"` is text on both sides. Comparing the 1.2 reading against the stored config
/// would report `/compose` drift on every poll and redeploy the app each time.
fn parsed_compose(compose: &str) -> Option<Value> {
    crate::yaml::read_yaml11(compose)
}

fn vanished(name: &str) -> Error {
    Error::Invalid(format!("app {name} vanished"))
}

impl External for App {
    async fn observe(cx: &ExternalContext, external: &str) -> Result<Option<Value>, Error> {
        let result = read(
            cx,
            &QUERY,
            vec![
                json!([["name", "=", external]]),
                json!({"extra": {"retrieve_config": true}}),
            ],
        )
        .await?;
        Ok(result.as_array().and_then(|a| a.first().cloned()))
    }

    /// Custom apps only: a catalog app is installed from a catalog with its own values, which
    /// this kind does not model.
    async fn list(cx: &ExternalContext) -> Result<Vec<Value>, Error> {
        let result = read(
            cx,
            &QUERY,
            vec![json!([]), json!({"extra": {"retrieve_config": true}})],
        )
        .await?;
        Ok(result
            .as_array()
            .map(|apps| {
                apps.iter()
                    .filter(|a| a["custom_app"] == true)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn find(cx: &ExternalContext, desired: &Value) -> Result<Option<Value>, Error> {
        match desired["name"].as_str() {
            Some(name) => Self::observe(cx, name).await,
            None => Ok(None),
        }
    }

    async fn create(
        cx: &ExternalContext,
        body: Value,
        bracket: &mut impl JobBracket,
    ) -> Result<Value, Error> {
        let name = body["name"]
            .as_str()
            .ok_or_else(|| Error::Invalid("app: name is required".into()))?;
        let compose = body["compose"]
            .as_str()
            .ok_or_else(|| Error::Invalid("app: compose is required".into()))?;
        call(
            cx,
            &CREATE,
            vec![json!({
                "custom_app": true,
                "app_name": name,
                "custom_compose_config_string": compose,
            })],
            bracket,
        )
        .await?;
        if wanted_state(&body)? == Some(AppState::Stopped) {
            call(cx, &STOP, vec![json!(name)], &mut NoBracket).await?;
        }
        Self::observe(cx, name).await?.ok_or_else(|| vanished(name))
    }

    async fn update(cx: &ExternalContext, external: &str, body: Value) -> Result<Value, Error> {
        if let Some(compose) = body.get("compose").and_then(Value::as_str) {
            call(
                cx,
                &UPDATE,
                vec![
                    json!(external),
                    json!({"custom_compose_config_string": compose}),
                ],
                &mut NoBracket,
            )
            .await?;
        }
        if let Some(wanted) = wanted_state(&body)? {
            let current = Self::observe(cx, external)
                .await?
                .ok_or_else(|| vanished(external))?;
            let reported = current["state"].as_str().unwrap_or_default();
            if !wanted.is_met_by(reported) {
                let method = match wanted {
                    AppState::Running => &START,
                    AppState::Stopped => &STOP,
                };
                call(cx, method, vec![json!(external)], &mut NoBracket).await?;
            }
        }
        Self::observe(cx, external)
            .await?
            .ok_or_else(|| vanished(external))
    }

    async fn delete(
        cx: &ExternalContext,
        external: &str,
        options: Option<Value>,
    ) -> Result<Deletion, Error> {
        let options = options.unwrap_or_else(|| json!({}));
        match call(cx, &DELETE, vec![json!(external), options], &mut NoBracket).await {
            Ok(_) => Ok(Deletion::Deleted),
            Err(e) => deletion_after_error::<Self>(cx, external, e).await,
        }
    }

    fn external_name_of(observed: &Value) -> Option<String> {
        observed["name"].as_str().map(str::to_owned)
    }

    fn drift(desired: &Value, observed: &Value) -> Vec<String> {
        let mut out = compare::diff(desired, observed, &Rules::for_kind::<Self>());
        // The box's config is the compose as a mapping; an unparsable desired compose is drift
        // (the update sends it and the box says what is wrong). A config the box did not
        // return cannot be compared, so it is not reported as drift.
        if let Some(compose) = desired["compose"].as_str()
            && !observed["config"].is_null()
            && parsed_compose(compose).as_ref() != Some(&observed["config"])
        {
            out.push("/compose".into());
        }
        let wanted = wanted_state(desired).ok().flatten().unwrap_or_default();
        if !wanted.is_met_by(observed["state"].as_str().unwrap_or_default()) {
            out.push("/state".into());
        }
        out
    }

    fn at_provider(observed: Value) -> Value {
        match observed {
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .filter(|(k, _)| AT_PROVIDER.contains(&k.as_str()))
                    .collect(),
            ),
            other => other,
        }
    }

    /// The exported `config` (the compose as the box stores it) written back as YAML, with the
    /// scalars a YAML 1.1 reader would mistake quoted; the reported state folded to the two the
    /// resource knows (a deploying or crashed app is wanted running, a stopping one stopped).
    fn import_body(entry: &Value) -> Option<Result<Value, String>> {
        let name = entry["name"].as_str()?;
        let Some(config) = entry.get("config").filter(|c| !c.is_null()) else {
            return Some(Err(
                "exported without its compose; re-export with --include-app-compose".into(),
            ));
        };
        let compose = match crate::yaml::to_string(config) {
            Ok(c) => c,
            Err(e) => return Some(Err(format!("config does not serialize: {e}"))),
        };
        let state = match entry["state"].as_str().unwrap_or("RUNNING") {
            "STOPPED" | "STOPPING" => AppState::Stopped,
            _ => AppState::Running,
        };
        Some(Ok(
            json!({ "name": name, "compose": compose, "state": state }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_is_compared_as_the_box_reads_it() {
        // Plain scalars PyYAML (YAML 1.1) resolves differently from serde (YAML 1.2).
        let compose = "services:\n  dns:\n    image: x\n    privileged: yes\n    ports:\n      - 53:53\n      - \"53:53/udp\"\n      - \"8080:80\"\n      - '5353:53'\n    mode: 0755\n    count: 1_000\n    name: on-call\n";
        let parsed = parsed_compose(compose).unwrap();
        let dns = &parsed["services"]["dns"];
        assert_eq!(dns["privileged"], true);
        assert_eq!(
            dns["ports"],
            json!([3233, "53:53/udp", "8080:80", "5353:53"]),
            "only the plain one is a number; quoted ports are text on the box too"
        );
        assert_eq!(dns["mode"], 493);
        assert_eq!(dns["count"], 1000);
        assert_eq!(
            dns["name"], "on-call",
            "a word with a colon-free hyphen stays text"
        );
    }

    #[test]
    fn states_use_the_api_spelling() {
        assert_eq!(serde_json::to_value(AppState::Running).unwrap(), "RUNNING");
        assert_eq!(
            serde_json::from_value::<AppState>(json!("STOPPED")).unwrap(),
            AppState::Stopped
        );
        assert!(AppState::Running.is_met_by("DEPLOYING"));
        assert!(AppState::Stopped.is_met_by("STOPPING"));
        assert!(!AppState::Running.is_met_by("CRASHED") && !AppState::Stopped.is_met_by("CRASHED"));
    }

    #[test]
    fn delete_options_serialize_only_what_is_set() {
        let opts = AppDeleteOptions {
            remove_ix_volumes: Some(true),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(opts).unwrap(),
            json!({"remove_ix_volumes": true})
        );
    }
}
