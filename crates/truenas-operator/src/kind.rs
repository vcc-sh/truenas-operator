//! What the build knows about a kind from `kinds.toml` and the API dump: the service, its
//! methods, how objects are identified, how fields compare, and where secrets live.

use crate::{crd::Managed, kinds::RefKind};

/// How the box identifies one object of a kind, and which entry field carries the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// A string id (a dataset path, a service name).
    Name { field: &'static str },
    /// An integer id, carried in the external name as decimal.
    Integer { field: &'static str },
    /// Exactly one object per box, read with `<service>.config`.
    Singleton,
}

/// One API method a kind calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Method {
    pub name: &'static str,
    /// The call returns a job id; the result arrives through `core.get_jobs`.
    pub job: bool,
}

/// The methods a kind calls: `read` is `<service>.query` or `<service>.config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Methods {
    pub read: Method,
    pub create: Option<Method>,
    pub update: Option<Method>,
    pub delete: Option<Method>,
}

/// The roles an API key needs, per operation, as the dump lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Roles {
    pub read: &'static [&'static str],
    pub create: &'static [&'static str],
    pub update: &'static [&'static str],
    pub delete: &'static [&'static str],
}

/// How a `forProvider` field is compared with the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The entry field equals the desired value.
    Plain,
    /// The entry holds `{value, rawvalue, parsed, source}`; the desired value is compared with
    /// `parsed`, and `INHERIT` is in sync when `source` is `INHERITED` or `DEFAULT`.
    ZfsProperty,
    /// The entry holds an object whose `id` is the desired id.
    IdOf,
    /// Both sides pass through the normalizer first.
    Normalized(Normalizer),
    /// A hand-written comparator in `kinds/compare/<kind>.rs`.
    Custom,
}

/// The named normalizers of [`Mode::Normalized`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Normalizer {
    /// Trailing slash and `//` removed.
    Path,
    /// Lower-cased.
    Casefold,
    /// Unit strings (`1G`, `512M`) and integers to bytes.
    Size,
    /// A subject alternative name without its `DNS:`/`IP:`/`email:`/`URI:` type prefix (the box
    /// returns `DNS:host` for a `san` written as `host`).
    San,
    /// An RFC 3339 string or the middleware's `{"$date": ms}` to milliseconds since the epoch
    /// (the box reports every timestamp in the second form). Inferred for `format: date-time`
    /// body fields.
    DateTime,
}

/// A `…Ref`/`…Refs` sibling of a `forProvider` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ref {
    /// JSON pointer of the API field the reference fills, `/group`.
    pub pointer: &'static str,
    /// The sibling's name, `groupRef` or `groupRefs`.
    pub sibling: &'static str,
    pub kind: RefKind,
    /// `{}` is replaced by the referenced object's external name; `None` writes the name as
    /// the identity's type.
    pub format: Option<&'static str>,
    /// The field is a list and the sibling a list of names.
    pub list: bool,
    /// A resource with this reference keeps the referenced one from being deleted on the box.
    pub holds: bool,
}

/// A call made after a successful update because the update alone does not take effect; the
/// overlay's `after_update` names them from this closed set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    /// `system.general.ui_restart`: UI address, port and protocol changes.
    UiRestart,
    /// `service.reload` of the named service.
    ServiceReload(&'static str),
}

impl std::fmt::Display for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UiRestart => f.write_str("ui-restart"),
            Self::ServiceReload(service) => write!(f, "service-reload:{service}"),
        }
    }
}

/// A kind the build generated from the overlay: its `forProvider` is JSON validated by the CRD
/// schema, and its box calls are the generic ones.
pub trait Kind: Managed {
    const SERVICE: &'static str;
    const IDENTITY: Identity;
    const METHODS: Methods;
    /// Entry fields that identify the object when adopting by name; all must match.
    const MATCH_BY: &'static [&'static str];
    /// Pointers under `forProvider` never compared: unobservable fields and those the overlay
    /// lists.
    const IGNORE: &'static [&'static str];
    /// Pointers of lists the box stores as sets.
    const UNORDERED: &'static [&'static str];
    /// Comparison modes other than [`Mode::Plain`].
    const COMPARE: &'static [(&'static str, Mode)];
    /// Pointers under `forProvider` whose values come from a `…SecretRef`.
    const SECRET_BODY: &'static [&'static str];
    /// Pointers in the entry to redact before it reaches `status.atProvider`.
    const SECRET_ENTRY: &'static [&'static str];
    /// Top-level pointers under `forProvider` the update method does not take; a changed
    /// Secret under one is reported, never sent.
    const CREATE_ONLY: &'static [&'static str];
    const REFS: &'static [Ref];
    /// The kind whose external name prefixes `name` through `parentRef`.
    const PARENT: Option<RefKind>;
    const DATA_BEARING: bool;
    const ROLES: Roles;
    /// The kind admits `managementPolicies: [Observe]` only: its correct after-update hook is
    /// not implemented, so a write could leave the box in a state the operator cannot finish.
    const OBSERVE_ONLY: bool;
    /// Calls made, in order, after a successful update.
    const AFTER_UPDATE: &'static [Hook];
    /// The update method validates the whole body (`mail.update` wants `fromemail` every time),
    /// so an update sends all of `forProvider`, not the drifted fields alone.
    const UPDATE_FULL: bool;
    /// The read method takes one object (`{"query-filters", "query-options"}`) instead of the
    /// usual two positional parameters (`ipmi.lan.query`). Set by the build from the API document.
    const QUERY_OBJECT: bool = false;
    /// Options sent as the second parameter of every query (`extra` is per-service: a dataset
    /// is read without its child tree).
    fn query_options() -> serde_json::Value {
        serde_json::Value::Object(serde_json::Map::new())
    }
    /// Options for listing every object of the kind, where a read of one does not suit (a
    /// dataset list wants the whole tree flat, a single dataset is read without its children).
    fn list_options() -> serde_json::Value {
        Self::query_options()
    }
    /// The read method's parameters for `filters` and `options`, in the shape the method takes.
    fn query_params(
        filters: serde_json::Value,
        options: serde_json::Value,
    ) -> Vec<serde_json::Value> {
        if Self::QUERY_OBJECT {
            vec![serde_json::json!({
                "query-filters": filters,
                "query-options": options,
            })]
        } else {
            vec![filters, options]
        }
    }
}

/// Marker the build puts on every generated kind; the generic box calls apply to these.
pub trait Overlay: Kind {}

/// A `forProvider` or `deleteOptions` type: JSON the CRD schema (generated by the build)
/// validates. The schema is the macro's second argument, a `schemars::json_schema!` literal.
macro_rules! schema_newtype {
    ($(#[doc = $doc:literal])* $name:ident, $schema:expr) => {
        $(#[doc = $doc])*
        #[derive(Clone, Debug, Default, PartialEq, ::serde::Deserialize, ::serde::Serialize)]
        #[serde(transparent)]
        pub struct $name(pub ::serde_json::Value);

        impl ::schemars::JsonSchema for $name {
            fn schema_name() -> ::std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }

            fn inline_schema() -> bool {
                true
            }

            fn json_schema(_: &mut ::schemars::SchemaGenerator) -> ::schemars::Schema {
                $schema
            }
        }
    };
}
pub(crate) use schema_newtype;
