//! The API dump at runtime: look a method up by name and check parameters against its schema
//! before sending anything. Behind the `spec` feature; the dump is several megabytes.

use std::{collections::HashMap, fmt, sync::OnceLock};

use serde::Deserialize;
use serde_json::{Map, Value};

include!(concat!(env!("OUT_DIR"), "/spec.rs"));

/// The dump this crate was generated from, parsed once.
pub struct Spec {
    methods: Vec<RawMethod>,
    by_name: HashMap<String, usize>,
}

#[derive(Deserialize)]
struct Dump {
    methods: Vec<RawMethod>,
}

#[derive(Deserialize)]
struct RawMethod {
    name: String,
    job: bool,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    doc: Option<String>,
    schemas: Schemas,
}

#[derive(Deserialize)]
struct Schemas {
    accepts: Value,
    returns: Value,
}

/// One method as the dump describes it.
#[derive(Debug, Clone, Copy)]
pub struct MethodSpec<'a> {
    pub name: &'a str,
    /// Whether the call returns a job id rather than its result.
    pub job: bool,
    /// Roles that may call it; empty means any authenticated session.
    pub roles: &'a [String],
    pub doc: &'a str,
    /// A JSON Schema object whose properties are the positional parameters, in order.
    pub accepts: &'a Value,
    /// A JSON Schema object whose `result` property is the return type.
    pub returns: &'a Value,
}

/// One way the parameters fail the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// JSON pointer into the parameter object (`/data/name`); empty for the whole object.
    pub path: String,
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl Spec {
    /// The dump this crate was built from. Parsing a malformed dump is a build defect, not a
    /// runtime condition: `build.rs` already read the same bytes.
    pub fn vendored() -> &'static Spec {
        static SPEC: OnceLock<Spec> = OnceLock::new();
        SPEC.get_or_init(|| {
            let dump: Dump = serde_json::from_str(DUMP_JSON)
                .expect("the vendored dump parsed in build.rs and is included verbatim");
            Spec::from_dump(dump)
        })
    }

    /// Parse a dump from its JSON text.
    ///
    /// # Errors
    /// When the text is not a dump of the shape `build.rs` reads.
    pub fn parse(json: &str) -> Result<Spec, serde_json::Error> {
        serde_json::from_str(json).map(Spec::from_dump)
    }

    fn from_dump(dump: Dump) -> Spec {
        let by_name = dump
            .methods
            .iter()
            .enumerate()
            .map(|(i, m)| (m.name.clone(), i))
            .collect();
        Spec {
            methods: dump.methods,
            by_name,
        }
    }

    /// Every method name, in dump order.
    pub fn methods(&self) -> impl Iterator<Item = &str> {
        self.methods.iter().map(|m| m.name.as_str())
    }

    /// One method by its full name (`pool.dataset.create`).
    pub fn method(&self, name: &str) -> Option<MethodSpec<'_>> {
        let m = &self.methods[*self.by_name.get(name)?];
        Some(MethodSpec {
            name: &m.name,
            job: m.job,
            roles: &m.roles,
            doc: m.doc.as_deref().unwrap_or_default(),
            accepts: &m.schemas.accepts,
            returns: &m.schemas.returns,
        })
    }
}

impl MethodSpec<'_> {
    /// The parameter names, in positional order.
    pub fn param_names(&self) -> Vec<&str> {
        self.accepts["properties"]
            .as_object()
            .map(|props| props.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Check positional parameters against the method's `accepts` schema without sending them.
    ///
    /// # Errors
    /// Every schema violation found; too many parameters is one of them.
    pub fn validate(&self, params: &[Value]) -> Result<(), Vec<ValidationError>> {
        let names = self.param_names();
        if params.len() > names.len() {
            return Err(vec![ValidationError {
                path: String::new(),
                message: format!(
                    "{} takes at most {} parameter(s) ({}); {} given",
                    self.name,
                    names.len(),
                    names.join(", "),
                    params.len()
                ),
            }]);
        }
        let instance: Map<String, Value> = names
            .iter()
            .zip(params)
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect();
        let validator = jsonschema::validator_for(self.accepts).map_err(|e| {
            vec![ValidationError {
                path: String::new(),
                message: format!("the dump's schema for {} does not compile: {e}", self.name),
            }]
        })?;
        let instance = Value::Object(instance);
        let errors: Vec<ValidationError> = validator
            .iter_errors(&instance)
            .map(|e| ValidationError {
                path: e.instance_path().to_string(),
                message: e.to_string(),
            })
            .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}
