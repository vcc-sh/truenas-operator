//! `ProviderConfig` + Secret -> a connected API client for one box.

use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::StreamExt;
use k8s_openapi::api::core::v1::Secret as KubeSecret;
use kube::{
    Api, ResourceExt,
    runtime::{Controller, controller::Action, watcher},
};
use parking_lot::Mutex;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use truenas_api::{Client, Credentials, Endpoint, secret::Secret};

use crate::{
    Error,
    crd::{
        Condition, ConditionType, ProviderConfig, ProviderConfigStatus, Reason, merge_conditions,
    },
    external::ExternalContext,
    metrics::Metrics,
    reconcile::{Context, observe_stream_item, write_status},
};

/// Client cache keyed by ProviderConfig; an entry is rebuilt when the config or its Secret
/// changes. No expiry: the client reconnects by itself.
pub struct Providers {
    /// One slot per ProviderConfig. The outer mutex is never held across an await; the slot's
    /// async mutex is, so concurrent reconciles wait for one client to be built rather than
    /// each building their own.
    cache: Mutex<HashMap<(String, String), Slot>>,
    /// Every client records into these families.
    metrics: Arc<Metrics>,
}

type Slot = Arc<tokio::sync::Mutex<Option<Cached>>>;

struct Cached {
    version: (String, String),
    context: ExternalContext,
}

fn not_found(e: kube::Error, what: impl FnOnce() -> String) -> Error {
    match e {
        kube::Error::Api(ref r) if r.code == 404 => Error::Provider(what()),
        other => Error::Kube(other),
    }
}

impl Providers {
    pub fn new(metrics: Arc<Metrics>) -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            metrics,
        }
    }

    pub async fn context(
        &self,
        kube: &kube::Client,
        namespace: &str,
        name: &str,
    ) -> Result<ExternalContext, Error> {
        let configs: Api<ProviderConfig> = Api::namespaced(kube.clone(), namespace);
        let config = configs
            .get(name)
            .await
            .map_err(|e| not_found(e, || format!("ProviderConfig {namespace}/{name} not found")))?;
        let secrets: Api<KubeSecret> = Api::namespaced(kube.clone(), namespace);
        let secret_ref = &config.spec.api_key_secret_ref;
        let mut secret = secrets.get(&secret_ref.name).await.map_err(|e| {
            not_found(e, || {
                format!(
                    "Secret {namespace}/{} referenced by ProviderConfig {name} not found",
                    secret_ref.name
                )
            })
        })?;

        let version = (
            config.resource_version().unwrap_or_default(),
            secret.resource_version().unwrap_or_default(),
        );
        let key = (namespace.to_string(), name.to_string());
        let slot = self.cache.lock().entry(key).or_default().clone();
        let mut cached = slot.lock().await;
        if let Some(c) = cached.as_ref()
            && c.version == version
        {
            return Ok(c.context.clone());
        }

        let bytes = secret
            .data
            .take()
            .and_then(|mut d| d.remove(&secret_ref.key))
            .ok_or_else(|| {
                Error::Provider(format!(
                    "Secret {namespace}/{} has no key {:?}",
                    secret_ref.name, secret_ref.key
                ))
            })?;
        let api_key = String::from_utf8(bytes.0).map_err(|_| {
            Error::Provider(format!(
                "Secret {namespace}/{} key {:?} is not UTF-8",
                secret_ref.name, secret_ref.key
            ))
        })?;
        let api_key = Secret::new(api_key.trim());
        let url = if config.spec.url.contains("://") {
            config.spec.url.clone()
        } else {
            format!("https://{}", config.spec.url)
        };
        let endpoint = Endpoint::parse(&url)
            .map_err(|e| Error::Provider(format!("ProviderConfig {namespace}/{name}: {e}")))?;
        let mut builder = Client::builder(
            endpoint,
            Credentials {
                username: config.spec.username.clone(),
                api_key,
            },
        )
        .insecure_skip_verify(config.spec.insecure_skip_verify)
        .user_agent(concat!("truenas-operator/", env!("CARGO_PKG_VERSION")))
        .metrics(self.metrics.client.clone());
        if let Some(pem) = &config.spec.ca_bundle {
            builder = builder.ca_certificates_pem(pem.as_bytes().to_vec());
        }
        let client = builder.connect().await?;
        info!(provider = %name, namespace, "connected");
        let context = ExternalContext::new(client);
        if let Some(old) = cached.replace(Cached {
            version,
            context: context.clone(),
        }) {
            tokio::spawn(async move {
                let _ = old.context.client.close().await;
            });
        }
        Ok(context)
    }

    /// Drop the cached client; the next reconcile rebuilds it.
    pub fn forget(&self, namespace: &str, name: &str) {
        let slot = self
            .cache
            .lock()
            .remove(&(namespace.to_string(), name.to_string()));
        if let Some(slot) = slot {
            tokio::spawn(async move {
                if let Some(old) = slot.lock().await.take() {
                    let _ = old.context.client.close().await;
                }
            });
        }
    }
}

/// Run the ProviderConfig controller until `shutdown` is cancelled or its watch stream ends.
pub async fn run_provider_controller(ctx: Arc<Context>, shutdown: CancellationToken) {
    info!(kind = "ProviderConfig", "watching");
    let metrics = ctx.metrics.clone();
    let providers = ctx.clone();
    Controller::new(
        Api::<ProviderConfig>::all(ctx.kube.clone()),
        watcher::Config::default(),
    )
    .graceful_shutdown_on(shutdown.cancelled_owned())
    .run(
        reconcile_provider_config,
        |_, e, _| {
            warn!(error = %e, "provider config reconcile failed");
            Action::requeue(Duration::from_secs(30))
        },
        ctx,
    )
    .for_each(|outcome| {
        let metrics = metrics.clone();
        let providers = providers.clone();
        async move {
            observe_stream_item(&metrics, "ProviderConfig", &outcome, |gone| {
                let namespace = gone.namespace.as_deref().unwrap_or_default();
                metrics.provider_gone(namespace, &gone.name);
                providers.providers.forget(namespace, &gone.name);
            });
        }
    })
    .await;
}

/// What a reachable box reports about itself.
struct BoxInfo {
    version: String,
    hostname: Option<String>,
}

async fn describe(cx: &ExternalContext) -> Result<BoxInfo, Error> {
    let version = match cx.client.call_raw("system.version", vec![]).await? {
        Value::String(s) => s,
        other => other.to_string(),
    };
    // `system.info` needs READONLY_ADMIN; a key without it still gets a working provider.
    let hostname = match cx.client.call_raw("system.info", vec![]).await {
        Ok(info) => info
            .get("hostname")
            .and_then(Value::as_str)
            .map(str::to_owned),
        Err(truenas_api::Error::RoleDenied { .. }) => None,
        Err(e) => return Err(e.into()),
    };
    Ok(BoxInfo { version, hostname })
}

/// Keeps `ProviderConfig.status` current: version, hostname, reachability.
pub async fn reconcile_provider_config(
    config: Arc<ProviderConfig>,
    ctx: Arc<Context>,
) -> Result<Action, Error> {
    let namespace = config.namespace().unwrap_or_default();
    let name = config.name_any();
    ctx.providers.forget(&namespace, &name);
    let api: Api<ProviderConfig> = Api::namespaced(ctx.kube.clone(), &namespace);
    let existing = config
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default();
    let generation = config.metadata.generation;

    let outcome: Result<BoxInfo, Error> = async {
        let cx = ctx.providers.context(&ctx.kube, &namespace, &name).await?;
        describe(&cx).await
    }
    .await;

    ctx.metrics.provider(
        &namespace,
        &name,
        outcome.is_ok(),
        outcome.as_ref().ok().map(|i| i.version.as_str()),
    );
    let (status, requeue) = match &outcome {
        Ok(info) => (
            ProviderConfigStatus {
                version: Some(info.version.clone()),
                hostname: info.hostname.clone(),
                conditions: merge_conditions(
                    existing,
                    vec![Condition::new(
                        ConditionType::Ready,
                        true,
                        Reason::Available,
                        match &info.hostname {
                            Some(h) => format!("{} on {h}", info.version),
                            None => info.version.clone(),
                        },
                    )],
                    generation,
                ),
            },
            Duration::from_secs(600),
        ),
        Err(e) => {
            warn!(provider = %name, namespace, error = %e, "provider unavailable");
            let (reason, requeue) = match e {
                Error::Api(truenas_api::Error::ApiVersionUnsupported { .. }) => {
                    (Reason::ApiVersionUnsupported, Duration::from_secs(300))
                }
                _ => (Reason::Unavailable, Duration::from_secs(60)),
            };
            (
                ProviderConfigStatus {
                    conditions: merge_conditions(
                        existing,
                        vec![Condition::new(
                            ConditionType::Ready,
                            false,
                            reason,
                            e.to_string(),
                        )],
                        generation,
                    ),
                    ..config.status.clone().unwrap_or_default()
                },
                requeue,
            )
        }
    };
    write_status(&api, &name, serde_json::to_value(status)?).await?;
    Ok(Action::requeue(requeue))
}
