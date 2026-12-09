//! Generate `types` and `op` from the vendored API dump.
//!
//! The dump (`specs/<version>.json`, from `scripts/dump-api.sh` + `scripts/slice-dump.py`) lists
//! every method with the JSON Schema of what it accepts and returns, each carrying its own `$defs`
//! table of named pydantic models. This script:
//!
//! 1. Merges every method's `$defs` into one table. Two definitions with the same name and the
//!    same shape (ignoring documentation text) are one type. The same name with a different
//!    shape keeps the name for the first shape seen and gets the first method's name and side
//!    appended for the others (`DefaultOpt` → `DefaultOptSharingSmbCreateReturns`); every such
//!    rename is listed in `GENERATED.md`.
//! 2. Hands the table to typify. A definition typify cannot handle becomes
//!    `pub type Name = serde_json::Value;` and is listed under "Fallback to Value" in
//!    `GENERATED.md`, so the build never fails on a schema shape and the gap is visible.
//! 3. Types every field `secrets.toml` lists as `crate::secret::Secret`: the property's string
//!    schema becomes a reference to a `__Secret` definition that typify is told is that type.
//! 4. Emits one module per service and one unit struct per method implementing
//!    `crate::operation::Operation`: the method name, whether it is a job, its roles, a `Params`
//!    struct whose fields are the method's positional parameters in order (optional ones as
//!    `Option`), and its `Result` type. Parameter and result types that are not a reference or
//!    a primitive are added to the table as named definitions (`PoolDatasetQueryResult`).
//!
//! `TRUENAS_API_SPEC` overrides the dump path; the tests build the crate against a small fixture
//! that way.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
};

use heck::{ToPascalCase, ToSnakeCase};
use serde_json::Value;
use typify::typespace::TypespaceTrait;

const DEFAULT_SPEC: &str = "specs/v25.10.5.json";
const SECRETS: &str = "secrets.toml";
/// The definition name standing for `crate::secret::Secret`; renders as `types::Secret`.
const SECRET_DEF: &str = "__Secret";
/// The definition every `format: date-time` string is replaced by, rendered as
/// `crate::datetime::DateTime`: the middleware writes `{"$date": ms}`, not an RFC 3339 string.
const DATETIME_DEF: &str = "__DateTime";

fn main() {
    println!("cargo:rerun-if-env-changed=TRUENAS_API_SPEC");
    println!("cargo:rerun-if-changed=build.rs");
    let spec = env::var("TRUENAS_API_SPEC").unwrap_or_else(|_| DEFAULT_SPEC.to_string());
    println!("cargo:rerun-if-changed={spec}");
    // Tests that name types from the small fixture compile only when the crate was built from
    // it; the ones for the vendored dump compile only otherwise.
    println!("cargo:rustc-check-cfg=cfg(truenas_api_fixture)");
    if spec != DEFAULT_SPEC {
        println!("cargo:rustc-cfg=truenas_api_fixture");
    }
    let text = fs::read_to_string(&spec).unwrap_or_else(|e| panic!("read {spec}: {e}"));
    // The version is the spec file's stem (`specs/v25.10.5.json` → `v25.10.5`); a fixture build
    // names itself so nothing mistakes it for a real pin.
    let api_version = if spec == DEFAULT_SPEC {
        Path::new(&spec)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_else(|| panic!("{spec}: file name is not a version"))
            .to_string()
    } else {
        "v0.0.0-fixture".to_string()
    };
    let doc: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {spec}: {e}"));
    let version = doc["version"].as_str().unwrap_or("unknown").to_string();
    let methods = doc["methods"]
        .as_array()
        .unwrap_or_else(|| panic!("{spec}: no methods array"));

    println!("cargo:rerun-if-changed={SECRETS}");
    let secrets = Secrets::load(SECRETS);
    let mut defs = Defs::default();
    let mut ops = Vec::new();
    for m in methods {
        ops.push(Op::from_dump(m, &mut defs, &secrets));
    }
    // A fixture build need not know the vendored dump's models.
    secrets.apply_to_models(&mut defs, spec == DEFAULT_SPEC);

    let (types_src, fallbacks) = generate_types(&defs);
    let op_src = render_ops(&ops);

    let out_dir = env::var("OUT_DIR").expect("OUT_DIR is set by cargo");
    let out = Path::new(&out_dir);
    write(&out.join("types.rs"), &types_src);
    write(&out.join("op.rs"), &op_src);
    // The `spec` feature parses the same file at runtime; hand it the absolute path so the
    // vendored and the fixture builds each describe themselves.
    let spec_abs = fs::canonicalize(&spec).unwrap_or_else(|e| panic!("canonicalize {spec}: {e}"));
    write(
        &out.join("spec.rs"),
        &format!(
            "/// The API dump this build was generated from, verbatim.\npub const DUMP_JSON: &str = include_str!({:?});\n",
            spec_abs.display().to_string()
        ),
    );
    write(
        &out.join("version.rs"),
        &format!(
            "/// The API version this crate was generated for, as the WebSocket path names it.\n\
             pub const API_VERSION: &str = {api_version:?};\n"
        ),
    );

    let report = report(&version, &ops, &defs, &fallbacks);
    write(&out.join("generated-report.md"), &report);
    // Also committed next to the source so a change in what the generator produces shows in
    // review. Only for the vendored dump (a fixture build must not overwrite it); read-only
    // checkouts (a registry build) just skip it.
    if spec == DEFAULT_SPEC && fs::write("GENERATED.md", &report).is_err() {
        println!("cargo:warning=could not write GENERATED.md (read-only source?)");
    }
}

/// Write a generated file, naming it in the failure (a full disk or a read-only `OUT_DIR`).
fn write(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

// --- definitions -------------------------------------------------------------------------

/// The merged `$defs` table: global name → schema, with `$ref`s rewritten to global names in
/// the `#/definitions/<name>` form schemars 0.8 (and so typify) resolves.
#[derive(Default)]
struct Defs {
    table: BTreeMap<String, Value>,
    /// Base name → (canonical shape, global name) for every shape seen under that name.
    shapes: BTreeMap<String, Vec<(String, String)>>,
    /// (base name, global name, "method/side" that introduced the second shape).
    renamed: Vec<(String, String, String)>,
    synthesized: BTreeSet<String>,
}

impl Defs {
    /// The global name for `base` with shape `key`, allocating one on a new shape.
    fn resolve(&mut self, base: &str, key: &str, origin: &str) -> String {
        let shapes = self.shapes.entry(base.to_string()).or_default();
        if let Some((_, global)) = shapes.iter().find(|(k, _)| k == key) {
            return global.clone();
        }
        let global = if shapes.is_empty() {
            base.to_string()
        } else {
            let global = format!("{base}{}", origin.to_pascal_case());
            self.renamed
                .push((base.to_string(), global.clone(), origin.to_string()));
            global
        };
        shapes.push((key.to_string(), global.clone()));
        global
    }

    /// Insert a definition under its global name, refusing two different bodies for one name
    /// (two definitions equal by shape before reference rewriting but referencing differently
    /// renamed types; not seen in any dump so far, and worth a loud failure if it appears).
    fn insert(&mut self, global: &str, schema: Value, origin: &str) {
        if let Some(existing) = self.table.get(global) {
            assert!(
                canonical(existing) == canonical(&schema),
                "definition {global} from {origin} differs from an earlier one with the same name"
            );
            return;
        }
        self.table.insert(global.to_string(), schema);
    }

    /// Register an inline schema as a named definition and return its global name.
    fn synthesize(&mut self, hint: &str, schema: Value, origin: &str) -> String {
        let key = canonical(&schema);
        let global = self.resolve(hint, &key, origin);
        self.insert(&global, schema, origin);
        self.synthesized.insert(global.clone());
        global
    }

    /// Merge one method side's `$defs` table; returns the local → global name map.
    fn merge_side(&mut self, side: &mut Value, origin: &str) -> BTreeMap<String, String> {
        let local = match side.as_object_mut().and_then(|o| o.remove("$defs")) {
            Some(Value::Object(m)) => m,
            _ => return BTreeMap::new(),
        };
        let mut map = BTreeMap::new();
        for (name, schema) in &local {
            map.insert(name.clone(), self.resolve(name, &canonical(schema), origin));
        }
        for (name, mut schema) in local {
            rewrite_refs(&mut schema, &map);
            let global = map[&name].clone();
            self.insert(&global, schema, origin);
        }
        self.table
            .entry(DATETIME_DEF.to_string())
            .or_insert(serde_json::json!({"type": "string"}));
        map
    }
}

/// The schema with documentation text and defaults removed (at schema nodes only; a property may
/// be *named* `title`) and keys sorted: equal strings mean equal shapes.
fn canonical(v: &Value) -> String {
    let mut stripped = v.clone();
    visit_schema(&mut stripped, &mut |m| {
        for key in ["description", "title", "examples", "default"] {
            m.remove(key);
        }
    });
    sorted(&stripped).to_string()
}

fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<(&String, &Value)> = m.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = serde_json::Map::new();
            for (k, v) in entries {
                out.insert(k.clone(), sorted(v));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// Call `f` on every schema node under `v`, descending only through the keywords whose values
/// are schemas (or maps and lists of schemas). Property names, enum values and the like are
/// never mistaken for keywords: a model may have a field called `title` or `default`.
fn visit_schema(v: &mut Value, f: &mut dyn FnMut(&mut serde_json::Map<String, Value>)) {
    const SCHEMA: &[&str] = &[
        "items",
        "additionalProperties",
        "not",
        "if",
        "then",
        "else",
        "propertyNames",
        "contains",
    ];
    const SCHEMA_MAP: &[&str] = &["properties", "patternProperties", "$defs", "definitions"];
    const SCHEMA_LIST: &[&str] = &["oneOf", "anyOf", "allOf", "prefixItems"];
    let Value::Object(m) = v else { return };
    f(m);
    for key in SCHEMA {
        if let Some(child @ Value::Object(_)) = m.get_mut(*key) {
            visit_schema(child, f);
        }
    }
    for key in SCHEMA_MAP {
        if let Some(Value::Object(map)) = m.get_mut(*key) {
            for child in map.values_mut() {
                visit_schema(child, f);
            }
        }
    }
    for key in SCHEMA_LIST {
        if let Some(Value::Array(list)) = m.get_mut(*key) {
            for child in list.iter_mut() {
                visit_schema(child, f);
            }
        }
    }
}

/// At every schema node: `#/$defs/<local>` → `#/definitions/<global>`, titles and defaults
/// dropped, and pydantic's `anyOf` → `oneOf`.
///
/// pydantic writes every union as `anyOf`, but its members are alternatives, and typify renders
/// `oneOf` as an enum where it renders `anyOf` as a struct of flattened optional members, which
/// fails for members that are not objects. typify checks every `default` against its schema and
/// pydantic's do not always fit (a union member's `null` default on a non-nullable field); the
/// generated types do not need them, an omitted parameter takes the server's default. pydantic
/// titles every property after its field name ("Type", "Key"); typify names inline types after
/// their title and merges same-named ones, so two models' `type` discriminators would share one
/// enum; without titles typify derives names from the owning model and property instead.
fn rewrite_refs(v: &mut Value, map: &BTreeMap<String, String>) {
    visit_schema(v, &mut |m| {
        if let Some(any_of) = m.remove("anyOf") {
            m.insert("oneOf".to_string(), any_of);
        }
        m.remove("title");
        m.remove("default");
        if m.get("format").and_then(Value::as_str) == Some("date-time")
            && m.get("type").and_then(Value::as_str) == Some("string")
        {
            m.clear();
            m.insert(
                "$ref".to_string(),
                Value::String(format!("#/definitions/{DATETIME_DEF}")),
            );
        }
        if let Some(Value::String(r)) = m.get_mut("$ref") {
            if let Some(local) = r.strip_prefix("#/$defs/") {
                let global = map
                    .get(local)
                    .unwrap_or_else(|| panic!("$ref to unknown definition {local}"));
                *r = format!("#/definitions/{global}");
            } else {
                assert!(
                    r.starts_with("#/definitions/"),
                    "unsupported $ref form: {r}"
                );
            }
        }
    });
}

fn global_of_ref(r: &str) -> &str {
    r.strip_prefix("#/definitions/")
        .unwrap_or_else(|| panic!("ref not rewritten: {r}"))
}

// --- secrets -----------------------------------------------------------------------------

/// `secrets.toml`: which model fields and method parameters are secret-valued.
#[derive(Default, serde::Deserialize)]
struct Secrets {
    #[serde(default)]
    secret: Vec<SecretEntry>,
    #[serde(default)]
    #[allow(dead_code)] // The lint's allowlist; the build has no use for it.
    not_secret: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SecretEntry {
    Model { model: String, field: String },
    Param { method: String, param: String },
}

impl Secrets {
    fn load(path: &str) -> Secrets {
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        toml::from_str(&text).unwrap_or_else(|e| panic!("parse {path}: {e}"))
    }

    fn is_param(&self, method: &str, param: &str) -> bool {
        self.secret
            .iter()
            .any(|e| matches!(e, SecretEntry::Param { method: m, param: p } if m == method && p == param))
    }

    /// Retype every listed model field. `strict` makes a listed field the dump does not have a
    /// build failure (the vendored dump moved on and the list must be revisited).
    fn apply_to_models(&self, defs: &mut Defs, strict: bool) {
        let mut used = false;
        for entry in &self.secret {
            let SecretEntry::Model { model, field } = entry else {
                continue;
            };
            let globals: Vec<String> = defs
                .shapes
                .get(model)
                .map(|shapes| shapes.iter().map(|(_, g)| g.clone()).collect())
                .unwrap_or_default();
            if globals.is_empty() {
                assert!(!strict, "secrets.toml: model {model} is not in the dump");
                continue;
            }
            for global in globals {
                let schema = defs
                    .table
                    .get_mut(&global)
                    .expect("shape names a definition");
                let prop = schema["properties"]
                    .get_mut(field)
                    .unwrap_or_else(|| panic!("secrets.toml: {model}.{field} is not a property"));
                secretize(prop, &format!("{model}.{field}"));
                used = true;
            }
        }
        if used {
            defs.table.insert(
                SECRET_DEF.to_string(),
                serde_json::json!({"type": "string"}),
            );
        }
    }
}

/// Replace the string schema in `schema` (itself, the items of an array, or the one non-null
/// member of a union, recursively) with a reference to [`SECRET_DEF`].
fn secretize(schema: &mut Value, what: &str) {
    let secret_ref = serde_json::json!({"$ref": format!("#/definitions/{SECRET_DEF}")});
    let string = Value::String("string".into());
    let null = Value::String("null".into());
    if schema.get("type") == Some(&string) && schema.get("enum").is_none() {
        *schema = secret_ref;
        return;
    }
    if schema.get("type") == Some(&Value::String("array".into())) {
        // The dump leaves hashed-password lists untyped (`items: {}`); they hold strings.
        let items = schema
            .as_object_mut()
            .expect("array schema is an object")
            .entry("items")
            .or_insert(Value::Null);
        if items.as_object().is_none_or(serde_json::Map::is_empty) {
            *items = serde_json::json!({"type": "string"});
        }
        secretize(items, what);
        return;
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(Value::Array(members)) = schema.get_mut(key) {
            let mut non_null: Vec<&mut Value> = members
                .iter_mut()
                .filter(|m| m.get("type") != Some(&null))
                .collect();
            if let [only] = non_null.as_mut_slice() {
                secretize(only, what);
                return;
            }
        }
    }
    panic!("secrets.toml: {what} is not a string, a list of strings, or nullable either: {schema}");
}

// --- operations --------------------------------------------------------------------------

struct Param {
    name: String,
    ident: String,
    ty: String,
    required: bool,
}

struct Op {
    method: String,
    service: String,
    ident: String,
    doc: String,
    job: bool,
    roles: Vec<String>,
    params: Vec<Param>,
    result: String,
}

impl Op {
    fn from_dump(m: &Value, defs: &mut Defs, secrets: &Secrets) -> Op {
        let method = m["name"]
            .as_str()
            .unwrap_or_else(|| panic!("dump: a method without a name: {m}"))
            .to_string();
        let (service, last) = method.rsplit_once('.').unwrap_or(("", &method));
        let pascal = method.to_pascal_case();
        let mut accepts = m["schemas"]["accepts"].clone();
        let mut returns = m["schemas"]["returns"].clone();
        let origin_a = format!("{method}/accepts");
        let origin_r = format!("{method}/returns");
        let map_a = defs.merge_side(&mut accepts, &origin_a);
        let map_r = defs.merge_side(&mut returns, &origin_r);
        rewrite_refs(&mut accepts, &map_a);
        rewrite_refs(&mut returns, &map_r);
        defs.table
            .entry(DATETIME_DEF.to_string())
            .or_insert(serde_json::json!({"type": "string"}));

        let required: BTreeSet<String> = accepts["required"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let props = accepts["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{method}: accepts has no properties object"));
        let mut params = Vec::new();
        for (name, schema) in props {
            let hint = format!("{pascal}{}", name.to_pascal_case());
            let required = required.contains(name);
            let mut schema = schema.clone();
            if secrets.is_param(&method, name) {
                secretize(&mut schema, &format!("{method}({name})"));
                defs.table
                    .entry(SECRET_DEF.to_string())
                    .or_insert(serde_json::json!({"type": "string"}));
            }
            let mut ty = type_expr(defs, &hint, &schema, &origin_a);
            if !required && !ty.starts_with("Option<") {
                ty = format!("Option<{ty}>");
            }
            params.push(Param {
                name: name.clone(),
                ident: ident(&name.to_snake_case()),
                ty,
                required,
            });
        }
        let result_schema = returns["properties"]
            .get("result")
            .unwrap_or_else(|| panic!("{method}: returns has no result property"));
        let result = type_expr(defs, &format!("{pascal}Result"), result_schema, &origin_r);

        Op {
            service: service.replace('.', "_").to_snake_case(),
            ident: last.to_pascal_case(),
            doc: m["doc"].as_str().unwrap_or("").to_string(),
            job: m["job"].as_bool().unwrap_or(false),
            roles: m["roles"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            params,
            result,
            method,
        }
    }
}

/// The Rust type for a schema, as an expression valid inside `op`: a reference or a primitive
/// directly, anything else as a synthesized named definition.
fn type_expr(defs: &mut Defs, hint: &str, s: &Value, origin: &str) -> String {
    if let Some(Value::String(r)) = s.get("$ref") {
        return format!("crate::types::{}", rust_name(global_of_ref(r)));
    }
    if s.get("enum").is_some() || s.get("const").is_some() || s.get("allOf").is_some() {
        return synth(defs, hint, s, origin);
    }
    if let Some(Value::Array(variants)) = s.get("oneOf").or_else(|| s.get("anyOf")) {
        let null = Value::String("null".into());
        let non_null: Vec<&Value> = variants
            .iter()
            .filter(|v| v.get("type") != Some(&null))
            .collect();
        if non_null.len() == 1 && variants.len() == 2 {
            return format!("Option<{}>", type_expr(defs, hint, non_null[0], origin));
        }
        return synth(defs, hint, s, origin);
    }
    let ty = match s.get("type") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(ts)) => {
            let non_null: Vec<&str> = ts
                .iter()
                .filter_map(|v| v.as_str())
                .filter(|t| *t != "null")
                .collect();
            if non_null.len() == 1 && ts.len() == 2 {
                let mut inner = s.clone();
                inner["type"] = Value::String(non_null[0].to_string());
                return format!("Option<{}>", type_expr(defs, hint, &inner, origin));
            }
            return synth(defs, hint, s, origin);
        }
        _ => return "::serde_json::Value".to_string(),
    };
    match ty.as_str() {
        "string" => "String".to_string(),
        "integer" => "i64".to_string(),
        "number" => "f64".to_string(),
        "boolean" => "bool".to_string(),
        "null" => "()".to_string(),
        "array" => match s.get("items") {
            Some(items) if items.as_object().is_some_and(|o| !o.is_empty()) => {
                format!(
                    "Vec<{}>",
                    type_expr(defs, &format!("{hint}Item"), items, origin)
                )
            }
            _ => "Vec<::serde_json::Value>".to_string(),
        },
        "object" => synth(defs, hint, s, origin),
        other => panic!("{origin}: unknown schema type {other}"),
    }
}

fn synth(defs: &mut Defs, hint: &str, s: &Value, origin: &str) -> String {
    format!(
        "crate::types::{}",
        rust_name(&defs.synthesize(hint, s.clone(), origin))
    )
}

/// The identifier typify gives a definition: its name in PascalCase, acronyms folded
/// (`ACMEDNSAuthenticatorSchema` → `AcmednsAuthenticatorSchema`).
fn rust_name(def: &str) -> String {
    def.to_pascal_case()
}

/// A Rust identifier for a name: keywords are raw (`r#type`) or, where raw is not allowed,
/// suffixed (`self_`).
fn ident(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "as", "break", "const", "continue", "else", "enum", "extern", "false", "fn", "for", "if",
        "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
        "static", "struct", "trait", "true", "type", "unsafe", "use", "where", "while", "async",
        "await", "dyn", "abstract", "become", "box", "do", "final", "macro", "override", "priv",
        "typeof", "unsized", "virtual", "yield", "try", "gen",
    ];
    let name = if name.is_empty() {
        "_".to_string()
    } else {
        name.to_string()
    };
    let name = if name.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{name}")
    } else {
        name
    };
    match name.as_str() {
        "crate" | "self" | "super" | "Self" => format!("{name}_"),
        n if KEYWORDS.contains(&n) => format!("r#{n}"),
        _ => name,
    }
}

// --- typify ------------------------------------------------------------------------------

/// Run typify over the table, falling back to `serde_json::Value` for any definition it
/// rejects. Returns the rendered source and the fallbacks with typify's reason.
fn generate_types(defs: &Defs) -> (String, BTreeMap<String, String>) {
    let mut fallbacks: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut settings = typify::TypeSpaceSettings::default();
        // `PartialEq` on every generated type: the operator compares desired and observed
        // objects, and the `Params` structs derive it too.
        settings.map_typespace_settings(|s| s.with_required_trait(TypespaceTrait::PartialEq));
        // typify keys replacements by the sanitized PascalCase name, not the definition name.
        settings.with_replacement(
            rust_name(SECRET_DEF),
            "crate::secret::Secret",
            std::iter::empty(),
        );
        settings.with_replacement(
            rust_name(DATETIME_DEF),
            "crate::datetime::DateTime",
            std::iter::empty(),
        );
        for name in fallbacks.keys() {
            settings.with_replacement(rust_name(name), "::serde_json::Value", std::iter::empty());
        }
        let mut space = typify::TypeSpace::new(&settings);
        let items: Vec<(String, schemars08::schema::Schema)> = defs
            .table
            .iter()
            .map(|(name, schema)| {
                let parsed = serde_json::from_value(schema.clone()).unwrap_or_else(|e| {
                    panic!("definition {name} is not a schema schemars 0.8 reads: {e}")
                });
                (name.clone(), parsed)
            })
            .collect();
        let outcome = space.add_ref_types(items).and_then(|()| space.to_stream());
        match outcome {
            Ok(stream) => {
                let file: syn::File = syn::parse2(stream).expect("typify output is a Rust file");
                let mut src = prettyplease::unparse(&file);
                if defs.table.contains_key(SECRET_DEF) {
                    src.push_str("pub use crate::secret::Secret;\n");
                }
                if defs.table.contains_key(DATETIME_DEF) {
                    src.push_str("pub use crate::datetime::DateTime;\n");
                }
                for name in fallbacks.keys() {
                    src.push_str(&format!(
                        "/// Not generated: see GENERATED.md.\npub type {} = ::serde_json::Value;\n",
                        rust_name(name)
                    ));
                }
                return (src, fallbacks);
            }
            Err(e) => {
                if let Some(name) = named_type(&e, defs, &fallbacks) {
                    fallbacks.insert(name, e.to_string());
                    continue;
                }
                let isolated = failing_in_isolation(defs, &fallbacks);
                assert!(
                    !isolated.is_empty(),
                    "typify failed without naming a type: {e}"
                );
                fallbacks.extend(isolated);
            }
        }
    }
}

/// The definition typify names in its error, when it names one.
fn named_type(
    e: &typify::Error,
    defs: &Defs,
    already: &BTreeMap<String, String>,
) -> Option<String> {
    if let typify::Error::InvalidSchema {
        type_name: Some(name),
        ..
    } = e
    {
        // A name already replaced by `Value` and still failing would loop forever; let the
        // isolation pass (and its assertion) take over instead.
        return (!already.contains_key(name)).then(|| name.clone());
    }
    // Other variants carry the name only in their message; take the longest definition name
    // that appears in it and is not already a fallback.
    let msg = e.to_string();
    defs.table
        .keys()
        .filter(|n| !already.contains_key(*n) && msg.contains(n.as_str()))
        .max_by_key(|n| n.len())
        .cloned()
}

/// For an error that names nothing: every definition that fails on its own, with every other
/// definition it references stubbed as `Value`.
fn failing_in_isolation(
    defs: &Defs,
    already: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, schema) in &defs.table {
        if already.contains_key(name) || name == SECRET_DEF || name == DATETIME_DEF {
            continue;
        }
        let mut settings = typify::TypeSpaceSettings::default();
        // typify keys replacements by the sanitized PascalCase name, not the definition name.
        settings.with_replacement(
            rust_name(SECRET_DEF),
            "crate::secret::Secret",
            std::iter::empty(),
        );
        settings.with_replacement(
            rust_name(DATETIME_DEF),
            "crate::datetime::DateTime",
            std::iter::empty(),
        );
        for other in defs
            .table
            .keys()
            .filter(|o| *o != name && *o != SECRET_DEF && *o != DATETIME_DEF)
        {
            settings.with_replacement(rust_name(other), "::serde_json::Value", std::iter::empty());
        }
        let mut space = typify::TypeSpace::new(&settings);
        let parsed: schemars08::schema::Schema = serde_json::from_value(schema.clone())
            .unwrap_or_else(|e| {
                panic!("definition {name} is not a schema schemars 0.8 reads: {e}")
            });
        if let Err(e) = space
            .add_ref_types([(name.clone(), parsed)])
            .and_then(|()| space.to_stream())
        {
            out.insert(name.clone(), e.to_string());
        }
    }
    out
}

// --- rendering ---------------------------------------------------------------------------

fn render_ops(ops: &[Op]) -> String {
    let mut by_service: BTreeMap<&str, Vec<&Op>> = BTreeMap::new();
    for op in ops {
        by_service.entry(&op.service).or_default().push(op);
    }
    let mut out = String::new();
    out.push_str(
        "/// Every method name in the dump, in dump order.\npub const ALL: &[&str] = &[\n",
    );
    for op in ops {
        out.push_str(&format!("    {:?},\n", op.method));
    }
    out.push_str("];\n\n");
    for (service, ops) in by_service {
        out.push_str(&format!("pub mod {} {{\n", ident(service)));
        for op in ops {
            let doc = op.doc.split("\n\n").next().unwrap_or("").trim();
            for line in doc.lines() {
                out.push_str(&format!("    /// {}\n", line.trim_end()));
            }
            if !doc.is_empty() {
                out.push_str("    ///\n");
            }
            let job = if op.job { " (job)" } else { "" };
            out.push_str(&format!("    /// `{}`{job}\n", op.method));
            out.push_str("    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]\n");
            out.push_str(&format!("    pub struct {};\n\n", op.ident));
            out.push_str(&format!(
                "    impl crate::operation::Operation for {} {{\n",
                op.ident
            ));
            out.push_str(&format!(
                "        const METHOD: &'static str = {:?};\n",
                op.method
            ));
            out.push_str(&format!("        const JOB: bool = {};\n", op.job));
            out.push_str(&format!(
                "        const ROLES: &'static [&'static str] = &{:?};\n",
                op.roles
            ));
            out.push_str(&format!("        type Params = {}Params;\n", op.ident));
            out.push_str(&format!("        type Result = {};\n", op.result));
            out.push_str("    }\n\n");
            out.push_str(&format!(
                "    /// Positional parameters of `{}`.\n",
                op.method
            ));
            if op.params.is_empty() {
                out.push_str("    #[derive(Debug, Clone, PartialEq, Default)]\n");
                out.push_str(&format!("    pub struct {}Params;\n\n", op.ident));
            } else {
                out.push_str("    #[derive(Debug, Clone, PartialEq)]\n");
                out.push_str(&format!("    pub struct {}Params {{\n", op.ident));
                for p in &op.params {
                    let opt = if p.required { "" } else { " (optional)" };
                    out.push_str(&format!("        /// `{}`{opt}\n", p.name));
                    out.push_str(&format!("        pub {}: {},\n", p.ident, p.ty));
                }
                out.push_str("    }\n\n");
            }
            out.push_str(&format!(
                "    impl crate::operation::Positional for {}Params {{\n",
                op.ident
            ));
            out.push_str("        fn positional(&self) -> Result<Vec<::serde_json::Value>, ::serde_json::Error> {\n");
            if op.params.is_empty() {
                out.push_str("            Ok(Vec::new())\n");
            } else {
                let required: Vec<&Param> = op.params.iter().filter(|p| p.required).collect();
                let optional: Vec<&Param> = op.params.iter().filter(|p| !p.required).collect();
                let mutability = if optional.is_empty() { "" } else { "mut " };
                out.push_str(&format!("            let {mutability}values = vec![\n"));
                for p in &required {
                    out.push_str(&format!(
                        "                crate::operation::to_value(&self.{})?,\n",
                        p.ident
                    ));
                }
                out.push_str("            ];\n");
                if !optional.is_empty() {
                    out.push_str(&format!(
                        "            let optional: [Option<::serde_json::Value>; {}] = [\n",
                        optional.len()
                    ));
                    for p in &optional {
                        out.push_str(&format!(
                            "                self.{}.as_ref().map(crate::operation::to_value).transpose()?,\n",
                            p.ident
                        ));
                    }
                    out.push_str("            ];\n");
                    out.push_str("            let keep = optional.iter().rposition(Option::is_some).map_or(0, |i| i + 1);\n");
                    out.push_str("            values.extend(optional.into_iter().take(keep).map(|v| v.unwrap_or(::serde_json::Value::Null)));\n");
                }
                out.push_str("            Ok(values)\n");
            }
            out.push_str("        }\n    }\n\n");
            out.push_str(&format!(
                "    impl ::serde::Serialize for {}Params {{\n",
                op.ident
            ));
            out.push_str("        fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {\n");
            out.push_str(
                "            crate::operation::Positional::positional(self).map_err(::serde::ser::Error::custom)?.serialize(serializer)\n",
            );
            out.push_str("        }\n    }\n\n");
        }
        out.push_str("}\n\n");
    }
    out
}

fn report(version: &str, ops: &[Op], defs: &Defs, fallbacks: &BTreeMap<String, String>) -> String {
    let services: BTreeSet<&str> = ops.iter().map(|o| o.service.as_str()).collect();
    let jobs = ops.iter().filter(|o| o.job).count();
    let mut out = format!(
        "# Generated surface\n\nWritten by `build.rs` from the vendored API dump; do not edit.\n\n\
         | | |\n|---|---|\n| API version | {version} |\n| Methods | {} |\n| Jobs | {jobs} |\n\
         | Services (modules) | {} |\n| Definitions | {} |\n| Synthesized definitions | {} |\n\n",
        ops.len(),
        services.len(),
        defs.table.len(),
        defs.synthesized.len()
    );
    out.push_str("## Renamed on conflict\n\nSame model name, different shape; the first shape keeps the name.\n\n");
    if defs.renamed.is_empty() {
        out.push_str("None.\n\n");
    } else {
        out.push_str("| Name | Generated as | Introduced by |\n|---|---|---|\n");
        for (base, global, origin) in &defs.renamed {
            out.push_str(&format!("| `{base}` | `{global}` | `{origin}` |\n"));
        }
        out.push('\n');
    }
    out.push_str("## Fallback to Value\n\nDefinitions typify could not generate; each is `serde_json::Value` and a follow-up.\n\n");
    if fallbacks.is_empty() {
        out.push_str("None.\n");
    } else {
        out.push_str("| Name | Reason |\n|---|---|\n");
        for (name, reason) in fallbacks {
            let reason = reason.replace('|', "\\|").replace('\n', " ");
            out.push_str(&format!("| `{name}` | {reason} |\n"));
        }
    }
    out
}
