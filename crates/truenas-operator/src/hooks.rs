//! The calls an update needs after it: the closed set the overlay's `after_update` names.

use serde_json::json;

use crate::{Error, external::ExternalContext, kind::Hook};

/// Run one hook; the error names the hook so the condition says what was left undone.
pub async fn run(cx: &ExternalContext, hook: Hook) -> Result<(), Error> {
    let result = match hook {
        Hook::UiRestart => {
            cx.client
                // The API's default delay (3 s) lets this reply arrive before the UI that
                // proxies the WebSocket goes down; `delay: 0` raced it.
                .call_raw("system.general.ui_restart", vec![json!({})])
                .await
        }
        Hook::ServiceReload(service) => {
            cx.client
                .call_raw("service.reload", vec![json!(service), json!({})])
                .await
        }
    };
    result.map(|_| ()).map_err(|e| Error::Hook {
        hook: hook.to_string(),
        message: e.to_string(),
    })
}
