//! `call`: any method, checked against the API document first.

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;
use serde_json::{Value, json};
use truenas_api::{
    API_VERSION, Client,
    job::JobId,
    spec::{MethodSpec, Spec},
};

use crate::output::Output;

/// A role that grants every method.
const FULL_ADMIN: &str = "FULL_ADMIN";

#[derive(Args, Debug)]
pub struct CallArgs {
    /// The method, for example `pool.dataset.query`.
    pub method: String,
    /// The positional parameters as a JSON array, for example `'[{"name": "tank/x"}]'`.
    /// Omitted means no parameters.
    pub params: Option<String>,
    /// For a job method: wait for the job and print its result instead of the job id.
    #[arg(long)]
    pub wait: bool,
    /// Print the roles the method needs and whether this session has one; send nothing.
    #[arg(long)]
    pub roles: bool,
    /// Send the parameters without checking them against the API document, and allow a
    /// method the document does not list.
    #[arg(long)]
    pub no_validate: bool,
}

/// What `prepare` settled offline.
pub struct Prepared {
    params: Vec<Value>,
    job: bool,
    roles: Vec<String>,
}

/// Parse and check the parameters before any connection is opened.
pub fn prepare(args: &CallArgs) -> Result<Prepared> {
    let params = match args.params.as_deref().map(str::trim) {
        None | Some("") => Vec::new(),
        Some(text) => match serde_json::from_str::<Value>(text)
            .with_context(|| format!("parameters are not JSON: {text}"))?
        {
            Value::Array(items) => items,
            other => bail!(
                "parameters must be a JSON array of positional values, got {}",
                kind(&other)
            ),
        },
    };
    let spec = Spec::vendored()
        .map_err(|e| anyhow::anyhow!("the built-in API document does not parse: {e}"))?;
    let method = spec.method(&args.method);
    let Some(method) = method else {
        if args.no_validate {
            return Ok(Prepared {
                params,
                job: false,
                roles: Vec::new(),
            });
        }
        bail!(
            "unknown method {}: not in API {API_VERSION} (pass --no-validate to send it anyway)",
            args.method
        );
    };
    if !args.no_validate && !args.roles {
        validate(&method, &params)?;
    }
    Ok(Prepared {
        params,
        job: method.job,
        roles: method.roles.to_vec(),
    })
}

fn validate(method: &MethodSpec<'_>, params: &[Value]) -> Result<()> {
    if let Err(errors) = method.validate(params) {
        let list: Vec<String> = errors.iter().map(ToString::to_string).collect();
        bail!(
            "{} rejects these parameters: {}",
            method.name,
            list.join("; ")
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct Roles<'a> {
    method: &'a str,
    roles: &'a [String],
    session_roles: Vec<String>,
    granted: bool,
}

pub async fn run(
    client: &Client,
    args: &CallArgs,
    prepared: Prepared,
    output: Output,
) -> Result<()> {
    if args.roles {
        let session = client.session();
        let granted = prepared.roles.is_empty()
            || session.roles.iter().any(|r| r == FULL_ADMIN)
            || prepared.roles.iter().any(|r| session.roles.contains(r));
        return output.print(&Roles {
            method: &args.method,
            roles: &prepared.roles,
            session_roles: session.roles,
            granted,
        });
    }
    let reply = client.call_raw(&args.method, prepared.params).await?;
    if !prepared.job {
        return output.print(&reply);
    }
    let id: JobId = serde_json::from_value(reply.clone()).with_context(|| {
        format!(
            "{} is a job but returned {reply} instead of a job id",
            args.method
        )
    })?;
    if !args.wait {
        return output.print(&json!({ "job": id }));
    }
    let result: Value = client.wait_job(id, None).await?;
    output.print(&result)
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}
