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
    external::{Deletion, External, ExternalContext, JobBracket, NoBracket, call, is_gone, read},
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
/// text, where they are a boolean, a boolean, the sexagesimal 3233 and the octal 493. Comparing
/// the 1.2 reading against the stored config would report `/compose` drift on every poll and
/// redeploy the app each time, so the plain scalars are resolved as YAML 1.1 does first.
fn parsed_compose(compose: &str) -> Option<Value> {
    serde_yaml_ng::from_str::<Value>(compose)
        .ok()
        .map(|v| resolve_yaml11(&v))
}

fn resolve_yaml11(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(resolve_yaml11).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), resolve_yaml11(v)))
                .collect(),
        ),
        Value::String(s) => yaml11_scalar(s).unwrap_or_else(|| value.clone()),
        other => other.clone(),
    }
}

/// What a YAML 1.1 reader makes of a plain scalar serde kept as a string, or `None` when it is
/// a string there too. Quoted scalars never reach here: serde already resolved them as strings
/// and the box's reader does the same, so `"53:53"` stays text on both sides.
fn yaml11_scalar(s: &str) -> Option<Value> {
    match s {
        "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => return Some(Value::Bool(true)),
        "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => return Some(Value::Bool(false)),
        "~" | "null" | "Null" | "NULL" | "" => return Some(Value::Null),
        _ => {}
    }
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let magnitude: i64 = if let Some(hex) = digits.strip_prefix("0x") {
        i64::from_str_radix(&hex.replace('_', ""), 16).ok()?
    } else if let Some(bin) = digits.strip_prefix("0b") {
        i64::from_str_radix(&bin.replace('_', ""), 2).ok()?
    } else if digits.contains(':') {
        // Sexagesimal: `53:53` is 53 * 60 + 53; each later part is 0..59.
        let mut parts = digits.split(':');
        let first = parts.next()?;
        if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
            return None;
        }
        let mut n: i64 = first.replace('_', "").parse().ok()?;
        for part in parts {
            let v: i64 = match part {
                "" => return None,
                _ if part.len() > 2 || !part.bytes().all(|b| b.is_ascii_digit()) => return None,
                _ => part.parse().ok()?,
            };
            if v > 59 {
                return None;
            }
            n = n.checked_mul(60)?.checked_add(v)?;
        }
        n
    } else if digits.len() > 1
        && digits.starts_with('0')
        && digits
            .bytes()
            .all(|b| (b'0'..=b'7').contains(&b) || b == b'_')
    {
        i64::from_str_radix(&digits.replace('_', ""), 8).ok()?
    } else if digits == "0"
        || (digits.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_'))
    {
        // serde already turned a plain decimal into a number; this is one with `_` separators.
        // `08` is neither octal nor decimal to YAML 1.1: text.
        digits.replace('_', "").parse().ok()?
    } else {
        return None;
    };
    Some(Value::from(if negative { -magnitude } else { magnitude }))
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
            Err(e) if is_gone(&e) => Ok(Deletion::AlreadyGone),
            Err(e) => Err(e),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_is_compared_as_the_box_reads_it() {
        // Plain scalars PyYAML (YAML 1.1) resolves differently from serde (YAML 1.2).
        let compose = "services:\n  dns:\n    image: x\n    privileged: yes\n    ports:\n      - 53:53\n      - \"8080:80\"\n    mode: 0755\n    count: 1_000\n    name: on-call\n";
        let parsed = parsed_compose(compose).unwrap();
        let dns = &parsed["services"]["dns"];
        assert_eq!(dns["privileged"], true);
        assert_eq!(dns["ports"], json!([3233, "8080:80"]));
        assert_eq!(dns["mode"], 493);
        assert_eq!(dns["count"], 1000);
        assert_eq!(
            dns["name"], "on-call",
            "a word with a colon-free hyphen stays text"
        );
        assert_eq!(yaml11_scalar("1:60"), None, "a sexagesimal part is 0..59");
        assert_eq!(yaml11_scalar("08"), None, "not octal, not decimal: text");
        assert_eq!(yaml11_scalar("-0x1f"), Some(json!(-31)));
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
