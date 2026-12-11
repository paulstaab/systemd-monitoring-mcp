//! Interactive tools exposed via Model Context Protocol
//!
//! Provides MCP tool catalog and dispatch for service, timer, and log monitoring.

mod logs;
mod manage;
mod podman;
mod services;
mod timers;
mod unit_status;

use rust_mcp_sdk::{macros, schema::Tool};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::mcp::rpc::{json_rpc_invalid_params, json_rpc_method_not_found_with_data};

pub use logs::build_log_query;
pub use services::ServiceListQuery;
pub use timers::{TimerItem, TimerListQuery, parse_timers_query_params, sort_timer_items};

#[derive(Debug, Deserialize)]
struct ToolCallParams {
    name: String,
    arguments: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
pub struct ServicesQueryParams {
    pub scope: Option<String>,
    pub state: Option<String>,
    pub name_contains: Option<String>,
    pub limit: Option<u32>,
    pub summary: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct LogsQueryParams {
    pub scope: Option<String>,
    pub priority: Option<String>,
    pub unit: Option<String>,
    pub start_utc: Option<String>,
    pub end_utc: Option<String>,
    pub grep: Option<String>,
    pub exclude_units: Option<Vec<String>>,
    pub order: Option<String>,
    pub allow_large_window: Option<bool>,
    pub limit: Option<u32>,
    pub summary: Option<bool>,
    pub cursor: Option<String>,
    pub fields: Option<Vec<String>>,
    pub group_by: Option<String>,
    pub since_last_start: Option<bool>,
}

#[macros::mcp_tool(
    name = "get_unit_status",
    description = "Inspect one systemd unit. scope is required and accepts system, user, or a configured hosting account name."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct GetUnitStatusTool {
    pub unit: String,
    pub scope: String,
    pub transition_limit: Option<u32>,
}

#[macros::mcp_tool(
    name = "get_container_status",
    description = "Inspect one local Podman container using a read-only bounded CLI call. Commands and health checks are credential-redacted; raw create commands and host mount sources are omitted."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct GetContainerStatusTool {
    pub container: String,
}

#[macros::mcp_tool(
    name = "get_pod_status",
    description = "Inspect one local Podman pod using a read-only bounded CLI call."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct GetPodStatusTool {
    pub pod: String,
}

#[macros::mcp_tool(
    name = "list_services",
    description = "List systemd service units and current state. \
scope is required and accepts system, user, or a configured hosting account name. state accepts active, inactive, failed, \
activating, deactivating, or reloading. limit accepts 1-1000 and defaults \
to 200."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ListServicesTool {
    pub scope: String,
    pub state: Option<String>,
    pub name_contains: Option<String>,
    pub limit: Option<u32>,
    pub summary: Option<bool>,
}

#[macros::mcp_tool(
    name = "list_logs",
    description = "List journald logs with filters and bounds. \
Optional filters must be omitted when unset: do not send priority=\".*\" \
for all priorities, and do not send unit=\"\" for all units. \
priority accepts journald severity thresholds 0-7 and aliases: emerg, alert, \
crit, err, warning, notice, info, debug. Use grep for message substring or \
regex-lite matching. start_utc is required unless since_last_start=true; \
when since_last_start=true, omit start_utc and provide exactly one unit. \
Without a policy, scope accepts system or user. With a policy, scope accepts system, a configured account, or all, and results are scoped to units with logs permission."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ListLogsTool {
    pub scope: Option<String>,
    pub priority: Option<String>,
    pub unit: Option<String>,
    pub start_utc: Option<String>,
    pub end_utc: String,
    pub grep: Option<String>,
    pub exclude_units: Option<Vec<String>>,
    pub order: Option<String>,
    pub allow_large_window: Option<bool>,
    pub limit: Option<u32>,
    pub summary: Option<bool>,
    pub cursor: Option<String>,
    pub fields: Option<Vec<String>>,
    pub group_by: Option<String>,
    pub since_last_start: Option<bool>,
}

#[macros::mcp_tool(
    name = "list_timers",
    description = "List systemd timer units and scheduling/trigger state. \
scope is required and accepts system, user, or a configured hosting account name. state is a non-empty active-state filter. \
sort accepts next, last, name, or state and defaults to name; order accepts \
asc or desc and defaults to asc. limit accepts 1-1000 and defaults to 200."
)]
#[derive(Debug, Deserialize, Serialize, macros::JsonSchema)]
pub struct ListTimersTool {
    pub scope: String,
    pub limit: Option<u32>,
    pub name_contains: Option<String>,
    pub state: Option<String>,
    pub summary: Option<bool>,
    pub include_persistent: Option<bool>,
    pub overdue_only: Option<bool>,
    pub sort: Option<String>,
    pub order: Option<String>,
}

/// Builds the advertised MCP tool catalog returned by `tools/list`.
///
/// Tool descriptions intentionally carry strict filter and enum guidance so
/// discovery clients can form valid requests before calling `tools/call`.
pub fn build_tools_list() -> Vec<Tool> {
    vec![
        ListServicesTool::tool(),
        ListTimersTool::tool(),
        ListLogsTool::tool(),
        GetUnitStatusTool::tool(),
        manage::ManageUnitTool::tool(),
        GetContainerStatusTool::tool(),
        GetPodStatusTool::tool(),
    ]
}

/// Handles MCP `tools/call` requests and dispatches to supported tool handlers.
///
/// Returns JSON-RPC `-32602` for malformed params and `-32601` with structured
/// tool details for unknown tool names.
pub async fn handle_tools_call(
    state: &AppState,
    id: Option<Value>,
    params: Option<Value>,
) -> Value {
    let Some(raw_params) = params else {
        return json_rpc_invalid_params(id);
    };

    let tool_call: ToolCallParams = match serde_json::from_value(raw_params) {
        Ok(value) => value,
        Err(_) => return json_rpc_invalid_params(id),
    };

    match tool_call.name.as_str() {
        "list_services" => services::handle_list_services(state, id, tool_call.arguments).await,
        "manage_unit" => manage::handle(state, id, tool_call.arguments).await,
        "get_unit_status" => unit_status::handle(state, id, tool_call.arguments).await,
        "get_container_status" => podman::handle_container(state, id, tool_call.arguments).await,
        "get_pod_status" => podman::handle_pod(state, id, tool_call.arguments).await,
        "list_timers" => timers::handle_list_timers(state, id, tool_call.arguments).await,
        "list_logs" => logs::handle_list_logs(state, id, tool_call.arguments).await,
        _ => json_rpc_method_not_found_with_data(
            id,
            json!({
                "code": "tool_not_found",
                "message": "unknown tool name",
                "details": {
                    "name": tool_call.name,
                },
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LogsQueryParams, TimerItem, build_log_query, parse_timers_query_params, sort_timer_items,
    };
    use crate::domain::utils::MAX_LOG_LIMIT;
    use serde_json::json;

    #[test]
    fn rejects_limit_above_max() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: None,
            unit: None,
            start_utc: None,
            end_utc: None,
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some((MAX_LOG_LIMIT + 1) as u32),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        });

        let error = query.expect_err("expected invalid limit");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_non_utc_time() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: None,
            unit: None,
            start_utc: Some("2026-02-27T12:00:00+01:00".to_string()),
            end_utc: Some("2026-02-27T13:00:00Z".to_string()),
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some(10),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        });

        let error = query.expect_err("expected invalid utc time");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn normalizes_priority_alias() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: Some("error".to_string()),
            unit: Some("ssh_service-01@host:prod".to_string()),
            start_utc: Some("2026-02-27T00:00:00Z".to_string()),
            end_utc: Some("2026-02-27T01:00:00Z".to_string()),
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some(10),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        })
        .expect("query should build");

        assert_eq!(query.priority.as_deref(), Some("3"));
        assert_eq!(query.unit.as_deref(), Some("ssh_service-01@host:prod"));
    }

    #[test]
    fn rejects_unit_with_disallowed_characters() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: None,
            unit: Some("sshd/service".to_string()),
            start_utc: Some("2026-02-27T00:00:00Z".to_string()),
            end_utc: Some("2026-02-27T01:00:00Z".to_string()),
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some(10),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        });

        let error = query.expect_err("expected invalid unit");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_missing_time_range() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: None,
            unit: None,
            start_utc: None,
            end_utc: None,
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some(10),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        });

        let error = query.expect_err("expected missing time range");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_too_large_time_range_without_override() {
        let query = build_log_query(LogsQueryParams {
            scope: None,
            priority: None,
            unit: None,
            start_utc: Some("2026-02-01T00:00:00Z".to_string()),
            end_utc: Some("2026-02-10T00:00:00Z".to_string()),
            grep: None,
            exclude_units: None,
            order: None,
            allow_large_window: None,
            limit: Some(10),
            summary: None,
            cursor: None,
            fields: None,
            group_by: None,
            since_last_start: None,
        });

        let error = query.expect_err("expected too large range");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_invalid_list_timers_bool_type() {
        let parsed = parse_timers_query_params(
            json!({
                "summary": "yes"
            })
            .as_object()
            .cloned(),
        );

        let error = parsed.expect_err("expected invalid params type");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn sorts_next_none_last_for_asc() {
        let mut timers = vec![
            TimerItem {
                account: None,
                scope: "system".to_string(),
                unit: "unknown.timer".to_string(),
                active_state: "active".to_string(),
                sub_state: "waiting".to_string(),
                next_run_utc: None,
                last_run_utc: None,
                time_until_next_sec: None,
                time_since_last_sec: None,
                trigger_unit: None,
                persistent: None,
                result: None,
                load_state: Some("loaded".to_string()),
                unit_file_state: Some("enabled".to_string()),
                overdue: false,
                overdue_reason: Some("no_next_run_known".to_string()),
            },
            TimerItem {
                account: None,
                scope: "system".to_string(),
                unit: "soon.timer".to_string(),
                active_state: "active".to_string(),
                sub_state: "waiting".to_string(),
                next_run_utc: Some("2099-01-01T00:00:00.000Z".to_string()),
                last_run_utc: None,
                time_until_next_sec: Some(10),
                time_since_last_sec: None,
                trigger_unit: None,
                persistent: None,
                result: None,
                load_state: Some("loaded".to_string()),
                unit_file_state: Some("enabled".to_string()),
                overdue: false,
                overdue_reason: None,
            },
        ];

        sort_timer_items(&mut timers, "next", "asc");

        assert_eq!(timers[0].unit, "soon.timer");
        assert_eq!(timers[1].unit, "unknown.timer");
    }

    #[test]
    fn sorts_last_none_last_for_desc() {
        let mut timers = vec![
            TimerItem {
                account: None,
                scope: "system".to_string(),
                unit: "unknown.timer".to_string(),
                active_state: "active".to_string(),
                sub_state: "waiting".to_string(),
                next_run_utc: None,
                last_run_utc: None,
                time_until_next_sec: None,
                time_since_last_sec: None,
                trigger_unit: None,
                persistent: None,
                result: None,
                load_state: Some("loaded".to_string()),
                unit_file_state: Some("enabled".to_string()),
                overdue: false,
                overdue_reason: None,
            },
            TimerItem {
                account: None,
                scope: "system".to_string(),
                unit: "recent.timer".to_string(),
                active_state: "active".to_string(),
                sub_state: "waiting".to_string(),
                next_run_utc: None,
                last_run_utc: Some("2026-01-01T00:00:00.000Z".to_string()),
                time_until_next_sec: None,
                time_since_last_sec: Some(100),
                trigger_unit: None,
                persistent: None,
                result: None,
                load_state: Some("loaded".to_string()),
                unit_file_state: Some("enabled".to_string()),
                overdue: false,
                overdue_reason: None,
            },
            TimerItem {
                account: None,
                scope: "system".to_string(),
                unit: "older.timer".to_string(),
                active_state: "active".to_string(),
                sub_state: "waiting".to_string(),
                next_run_utc: None,
                last_run_utc: Some("2026-01-01T00:00:00.000Z".to_string()),
                time_until_next_sec: None,
                time_since_last_sec: Some(200),
                trigger_unit: None,
                persistent: None,
                result: None,
                load_state: Some("loaded".to_string()),
                unit_file_state: Some("enabled".to_string()),
                overdue: false,
                overdue_reason: None,
            },
        ];

        sort_timer_items(&mut timers, "last", "desc");

        assert_eq!(timers[0].unit, "older.timer");
        assert_eq!(timers[1].unit, "recent.timer");
        assert_eq!(timers[2].unit, "unknown.timer");
    }
}
