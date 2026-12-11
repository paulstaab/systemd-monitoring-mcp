//! Axum HTTP handlers for the web server
//!
//! Provides the primary Model Context Protocol endpoint, and general metadata endpoints.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::errors::ErrorResponse;
use crate::mcp::rpc::{json_rpc_invalid_request, json_rpc_parse_error};
use crate::mcp::server::handle_json_rpc_value;
use crate::systemd_client::UnitScope;

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DiscoveryResponse {
    pub name: &'static str,
    pub version: &'static str,
    pub mcp_endpoint: &'static str,
}

#[derive(Debug, Serialize)]
pub struct SystemdStatusResponse {
    pub scope: &'static str,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Lightweight health handler for infrastructure liveness checks.
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

/// Public MCP discovery metadata handler.
///
/// Exposes only package identity and MCP endpoint path.
pub async fn discovery() -> Json<DiscoveryResponse> {
    Json(DiscoveryResponse {
        name: env!("CARGO_PKG_NAME"),
        version: env!("CARGO_PKG_VERSION"),
        mcp_endpoint: "/mcp",
    })
}

/// Reports the system systemd manager state for uptime-style checks.
///
/// Returns `200 OK` only when the manager reports `running`; `degraded` and any
/// other non-running state return `503` with structured HTTP error details so
/// monitors can fail closed while still showing the observed manager state.
pub async fn systemd_system_status(State(state): State<AppState>) -> Response {
    match state.unit_provider.system_state(UnitScope::System).await {
        Ok(status) => systemd_status("system", None, status),
        Err(err) => err.into_response(),
    }
}

/// Probes an explicitly selected user manager through the allowlisted session bus.
/// Query failures have a distinct code from observed unhealthy manager states.
pub async fn systemd_account_status(
    State(state): State<AppState>,
    Path(account): Path<String>,
) -> Response {
    if !crate::domain::utils::is_hosting_account_name(&account) {
        return (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                code: "systemd_probe_not_found".into(),
                message: "No named manager probe for this path".into(),
                details: json!({}),
            }),
        )
            .into_response();
    }
    match state.unit_provider.account_system_state(&account).await {
        Ok(status) => systemd_status("user", Some(account), status),
        Err(err @ crate::errors::AppError::Forbidden { .. }) => err.into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse {
                code: "systemd_query_unavailable".into(),
                message: "systemd manager state could not be queried".into(),
                details: json!({}),
            }),
        )
            .into_response(),
    }
}

/// Formats an observed manager state. Only `running` yields HTTP 200.
fn systemd_status(scope_name: &'static str, account: Option<String>, status: String) -> Response {
    if status == "running" {
        return (
            StatusCode::OK,
            Json(SystemdStatusResponse {
                scope: scope_name,
                status,
                account,
            }),
        )
            .into_response();
    }

    let mut details = json!({"scope": scope_name, "status": status});
    if let Some(account) = account {
        details["account"] = json!(account);
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse {
            code: "systemd_not_running".to_string(),
            message: "systemd manager is not running".to_string(),
            details,
        }),
    )
        .into_response()
}

/// Main MCP transport endpoint handling single and batch JSON-RPC payloads.
///
/// Returns JSON-RPC parse errors for invalid JSON, no-content for notification-only
/// requests, and HTTP 200 for valid JSON-RPC responses.
pub async fn mcp_endpoint(State(state): State<AppState>, body: Bytes) -> Response {
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return (StatusCode::OK, Json(json_rpc_parse_error(None))).into_response(),
    };

    if let Some(batch) = payload.as_array() {
        if batch.is_empty() {
            return (StatusCode::OK, Json(vec![json_rpc_invalid_request(None)])).into_response();
        }

        let mut responses = Vec::new();
        for item in batch {
            if let Some(response) = handle_json_rpc_value(&state, item.clone()).await {
                responses.push(response);
            }
        }

        if responses.is_empty() {
            return StatusCode::NO_CONTENT.into_response();
        }

        return (StatusCode::OK, Json(Value::Array(responses))).into_response();
    }

    match handle_json_rpc_value(&state, payload).await {
        Some(response) => (StatusCode::OK, Json(response)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}
