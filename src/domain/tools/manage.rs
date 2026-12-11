//! MCP handler for policy-controlled transient systemd jobs.

use rust_mcp_sdk::macros;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    domain::{
        responses::tool_success_response,
        utils::{monitoring_scope, normalize_unit},
    },
    errors::AppError,
    mcp::rpc::{app_error_to_json_rpc, json_rpc_invalid_params},
    systemd_client::UnitAction,
};

#[macros::mcp_tool(
    name = "manage_unit",
    description = "Queue a start, stop, or restart for one canonical systemd unit. Requires an explicit manage grant. A queued job is not confirmation of completion."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManageUnitTool {
    pub scope: String,
    pub unit: String,
    pub action: String,
}

/// Validates the exact target and operation and returns the queued job identifier.
pub async fn handle(
    state: &AppState,
    id: Option<Value>,
    arguments: Option<serde_json::Map<String, Value>>,
) -> Value {
    if id.is_none() {
        return json_rpc_invalid_params(id);
    }
    let Ok(params) = serde_json::from_value::<ManageUnitTool>(json!(arguments.unwrap_or_default()))
    else {
        return json_rpc_invalid_params(id);
    };
    let (scope, account) = match monitoring_scope(Some(params.scope)) {
        Ok(scope) => scope,
        Err(error) => return app_error_to_json_rpc(id, error),
    };
    let unit = match normalize_unit(Some(params.unit)) {
        Ok(Some(unit)) => unit,
        Ok(None) => return json_rpc_invalid_params(id),
        Err(error) => return app_error_to_json_rpc(id, error),
    };
    let action = match params.action.as_str() {
        "start" => UnitAction::Start,
        "stop" => UnitAction::Stop,
        "restart" => UnitAction::Restart,
        _ => {
            return app_error_to_json_rpc(
                id,
                AppError::bad_request("invalid_action", "action must be start, stop, or restart"),
            );
        }
    };
    match state
        .unit_provider
        .manage_unit(&unit, scope, account.as_deref(), action)
        .await
    {
        Ok(job) => tool_success_response(
            id,
            "Queued systemd unit job".into(),
            serde_json::Map::from_iter([
                (
                    "scope".into(),
                    json!(account.as_deref().unwrap_or(scope.as_str())),
                ),
                ("unit".into(), json!(unit)),
                ("action".into(), json!(action)),
                ("job".into(), json!(job)),
            ]),
        ),
        Err(error) => app_error_to_json_rpc(id, error),
    }
}
