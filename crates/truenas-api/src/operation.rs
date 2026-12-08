//! What every generated operation knows about itself.

use serde::{Serialize, de::DeserializeOwned};

/// One JSON-RPC method of the TrueNAS API. The `op` module holds a unit struct implementing this
/// for every method in the vendored dump.
pub trait Operation {
    /// The method name as the API knows it, `pool.dataset.create`.
    const METHOD: &'static str;
    /// Whether the call returns a job id instead of its result; see the transport's job support.
    const JOB: bool;
    /// The roles an API key needs for this method, as the dump lists them (empty for methods
    /// the dump leaves unrestricted).
    const ROLES: &'static [&'static str];
    /// The positional parameters. Serializes as the JSON array the wire carries.
    type Params: Positional + Serialize;
    /// What the method returns (the JSON-RPC `result`).
    type Result: DeserializeOwned;
}

/// Parameters that serialize as the positional array JSON-RPC expects. Trailing optional
/// parameters that are `None` are omitted; a `None` before a later `Some` is sent as `null`.
pub trait Positional {
    /// The parameters in call order.
    ///
    /// # Errors
    /// When a parameter cannot be represented as JSON (a non-finite float, a map with a
    /// non-string key); the generated types make this unreachable in practice.
    fn positional(&self) -> Result<Vec<serde_json::Value>, serde_json::Error>;
}

/// `serde_json::to_value` taking a reference, for the generated `positional` bodies.
#[doc(hidden)]
pub fn to_value<T: Serialize + ?Sized>(value: &T) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::to_value(value)
}
