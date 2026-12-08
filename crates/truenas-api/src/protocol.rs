//! The JSON-RPC 2.0 frames on the wire, in the shape the official TrueNAS client uses: string
//! UUID request ids, `params` always an array, `collection_update` notifications for events.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The only protocol version the API speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JsonRpcVersion {
    #[serde(rename = "2.0")]
    V2,
}

/// A call from the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: JsonRpcVersion,
    /// A fresh UUID v4 per request; replies carry it back.
    pub id: String,
    pub method: String,
    pub params: Vec<Value>,
}

impl Request {
    /// A request for `method` with a fresh id.
    pub fn new(method: &str, params: Vec<Value>) -> Self {
        Self {
            jsonrpc: JsonRpcVersion::V2,
            id: uuid::Uuid::new_v4().to_string(),
            method: method.to_string(),
            params,
        }
    }
}

/// Anything the server sends: a reply to one of our requests or a notification.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Incoming {
    /// Boxed: a reply carries a whole result and an error frame, a notification one `Value`.
    Reply(Box<Reply>),
    Notification(Notification),
}

/// The answer to a request, matched by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: String,
    /// `None` both when absent and when the result is JSON `null`; [`Reply::into_result`]
    /// yields `Value::Null` for a successful reply without a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorFrame>,
}

impl Reply {
    /// The result, or the error the server returned instead (boxed: the error carries the
    /// server's `data` and is the rare path).
    pub fn into_result(self) -> Result<Value, Box<ErrorFrame>> {
        match self.error {
            Some(e) => Err(Box::new(e)),
            None => Ok(self.result.unwrap_or(Value::Null)),
        }
    }
}

/// A server-initiated message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub method: NotificationMethod,
    pub params: Value,
}

/// The notifications the middleware sends. A name this crate does not know is kept as text so a
/// newer server does not break the reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationMethod {
    #[serde(rename = "collection_update")]
    CollectionUpdate,
    #[serde(rename = "notify_unsubscribed")]
    NotifyUnsubscribed,
    #[serde(untagged)]
    Other(String),
}

/// The `params` of a `collection_update`: one change in a subscribed collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionUpdate {
    pub msg: UpdateKind,
    /// The event name subscribed to, `core.get_jobs`.
    pub collection: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Value>,
}

/// What happened to the entry a `collection_update` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum UpdateKind {
    Added,
    Changed,
    Removed,
}

/// The `params` of a `notify_unsubscribed`: the server ended a subscription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unsubscribed {
    pub collection: String,
    #[serde(default)]
    pub error: Option<ErrorData>,
}

/// The JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorFrame {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<ErrorData>,
}

/// What the middleware adds to an error: an errno, its name, the reason, validation details.
/// `trace` is kept as raw JSON and never shown by this crate: it carries server paths and
/// call arguments.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ErrorData {
    #[serde(default)]
    pub error: Option<i64>,
    #[serde(default)]
    pub errname: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub extra: Option<Value>,
    #[serde(default)]
    pub trace: Option<Value>,
}

/// The error code the middleware uses for a refused or failed call.
pub const CODE_CALL_ERROR: i64 = -32001;
/// The error code for more concurrent calls than the connection allows.
pub const CODE_TOO_MANY_CALLS: i64 = -32000;
