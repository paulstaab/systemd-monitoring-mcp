//! Model Context Protocol static resource providers
//!
//! Exposes host system snapshots as file-like resources under `resource://` URIs.

use chrono::{Duration, Utc};
use rust_mcp_sdk::schema::Resource;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::domain::responses::json_text_resource_response;
use crate::domain::utils::{DEFAULT_LOG_LIMIT, filter_services_by_state};
use crate::mcp::rpc::{
    app_error_to_json_rpc, json_rpc_invalid_params, json_rpc_method_not_found_with_data,
};
use crate::{
    AppState,
    systemd_client::{LogQuery, UnitScope},
};

pub const SERVICES_RESOURCE_URI: &str = "resource://services/snapshot";
pub const FAILED_SERVICES_RESOURCE_URI: &str = "resource://services/failed";
pub const LOGS_RESOURCE_URI: &str = "resource://logs/recent";

#[derive(Debug, Deserialize)]
struct ResourceReadParams {
    uri: String,
}

/// Builds the MCP resource catalog exposed by `resources/list`.
///
/// Each reader applies policy to the data behind its fixed URI.
pub fn build_resources_list() -> Vec<Resource> {
    vec![
        Resource {
            annotations: None,
            description: Some("Current systemd service statuses".to_string()),
            icons: vec![],
            meta: None,
            mime_type: Some("application/json".to_string()),
            name: "Service Snapshot".to_string(),
            size: None,
            title: None,
            uri: SERVICES_RESOURCE_URI.to_string(),
        },
        Resource {
            annotations: None,
            description: Some("Current failed systemd service statuses".to_string()),
            icons: vec![],
            meta: None,
            mime_type: Some("application/json".to_string()),
            name: "Failed Service Snapshot".to_string(),
            size: None,
            title: None,
            uri: FAILED_SERVICES_RESOURCE_URI.to_string(),
        },
        Resource {
            annotations: None,
            description: Some("Recent journald logs for the last hour".to_string()),
            icons: vec![],
            meta: None,
            mime_type: Some("application/json".to_string()),
            name: "Recent Logs Snapshot".to_string(),
            size: None,
            title: None,
            uri: LOGS_RESOURCE_URI.to_string(),
        },
    ]
}

/// Handles MCP `resources/read` requests for fixed snapshot resources.
///
/// Unknown URIs return JSON-RPC method-not-found with structured `resource_not_found`
/// data. Successful responses use MCP `contents` shape only.
pub async fn handle_resources_read(
    state: &AppState,
    id: Option<Value>,
    params: Option<Value>,
) -> Value {
    let Some(raw_params) = params else {
        return json_rpc_invalid_params(id);
    };

    let resource_read: ResourceReadParams = match serde_json::from_value(raw_params) {
        Ok(value) => value,
        Err(_) => return json_rpc_invalid_params(id),
    };

    match resource_read.uri.as_str() {
        SERVICES_RESOURCE_URI => match state
            .unit_provider
            .list_service_units(UnitScope::System)
            .await
        {
            Ok(services) => {
                let structured_content = json!({ "services": services });
                json_text_resource_response(id, SERVICES_RESOURCE_URI, structured_content)
            }
            Err(err) => app_error_to_json_rpc(id, err),
        },
        FAILED_SERVICES_RESOURCE_URI => match state
            .unit_provider
            .list_service_units(UnitScope::System)
            .await
        {
            Ok(services) => {
                let services = filter_services_by_state(services, Some("failed"));
                let structured_content = json!({ "services": services });
                json_text_resource_response(id, FAILED_SERVICES_RESOURCE_URI, structured_content)
            }
            Err(err) => app_error_to_json_rpc(id, err),
        },
        LOGS_RESOURCE_URI => {
            let end_utc = Utc::now();
            let start_utc = end_utc - Duration::hours(1);
            let query = LogQuery {
                scope: UnitScope::System,
                account: None,
                priority: None,
                unit: None,
                exclude_units: vec![],
                grep: None,
                order: crate::systemd_client::LogOrder::Desc,
                start_utc: Some(start_utc),
                end_utc: Some(end_utc),
                limit: DEFAULT_LOG_LIMIT,
                cursor: None,
            };

            match state.unit_provider.recent_journal_logs(&query).await {
                Ok(log_result) => {
                    let structured_content = json!({ "logs": log_result.entries });
                    json_text_resource_response(id, LOGS_RESOURCE_URI, structured_content)
                }
                Err(err) => app_error_to_json_rpc(id, err),
            }
        }
        _ => json_rpc_method_not_found_with_data(
            id,
            json!({
                "code": "resource_not_found",
                "message": "unknown resource uri",
                "details": {
                    "uri": resource_read.uri,
                },
            }),
        ),
    }
}
