//! `info`: the box and the session at a glance.

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use truenas_api::{API_VERSION, Client, Error};

use crate::output::Output;

#[derive(Serialize)]
struct Info {
    version: Value,
    hostname: Value,
    api: &'static str,
    username: String,
    roles: Vec<String>,
}

pub async fn run(client: &Client, output: Output) -> Result<()> {
    let version = client.call_raw("system.version", vec![]).await?;
    let hostname = match client.call_raw("system.info", vec![]).await {
        Ok(info) => info["hostname"].clone(),
        Err(Error::RoleDenied { .. }) => Value::from("<READONLY_ADMIN needed>"),
        Err(e) => return Err(e.into()),
    };
    let session = client.session();
    output.print(&Info {
        version,
        hostname,
        api: API_VERSION,
        username: session.username,
        roles: session.roles,
    })
}
