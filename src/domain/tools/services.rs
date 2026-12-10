use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::AppState;
use crate::domain::responses::{
    Pagination, generated_at_utc_string, paginate_rows, tool_success_response,
};
use crate::domain::utils::{
    filter_services_by_name_contains, filter_services_by_state, monitoring_scope,
    normalize_name_contains, normalize_service_state, normalize_services_limit, sort_services,
};
use crate::errors::AppError;
use crate::mcp::rpc::{app_error_to_json_rpc, json_rpc_invalid_params};
use crate::systemd_client::{UnitScope, UnitStatus};

use super::ServicesQueryParams;

#[derive(Debug)]
pub struct ServiceListQuery {
    pub scope: UnitScope,
    pub account: Option<String>,
    pub(crate) state_filter: Option<String>,
    pub(crate) name_contains_filter: Option<String>,
    pub(crate) limit: usize,
    pub(crate) summary_enabled: bool,
}

impl ServiceListQuery {
    /// Selects the filtered, sorted page using fields available from ListUnits.
    pub fn select_page(&self, services: Vec<UnitStatus>) -> Pagination<UnitStatus> {
        let services = filter_services_by_state(services, self.state_filter.as_deref());
        let mut services =
            filter_services_by_name_contains(services, self.name_contains_filter.as_deref());
        sort_services(
            &mut services,
            self.state_filter.as_deref() == Some("failed"),
        );
        paginate_rows(services, self.limit)
    }
}

enum NormalizeServicesError {
    InvalidParams,
    Domain(AppError),
}

#[derive(Debug, Serialize)]
struct FailedUnitSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    unit: String,
    sub_state: String,
    result: Option<String>,
    since_utc: Option<String>,
}

#[derive(Debug, Serialize)]
struct ServiceSummary {
    counts_by_active_state: BTreeMap<String, usize>,
    failed_units: Vec<FailedUnitSummary>,
    degraded_hint: Option<String>,
}

/// Builds `list_services` summary payload for triage mode.
///
/// Includes state counts, a capped failed-unit list, and an optional degraded hint.
fn build_service_summary(services: &[crate::systemd_client::UnitStatus]) -> ServiceSummary {
    let mut counts_by_active_state = BTreeMap::new();
    for service in services {
        *counts_by_active_state
            .entry(service.active_state.clone())
            .or_insert(0) += 1;
    }

    let mut failed_units = services
        .iter()
        .filter(|service| service.active_state.eq_ignore_ascii_case("failed"))
        .map(|service| FailedUnitSummary {
            account: service.account.clone(),
            unit: service.unit.clone(),
            sub_state: service.sub_state.clone(),
            result: service.result.clone(),
            since_utc: service.since_utc.clone(),
        })
        .collect::<Vec<_>>();

    failed_units.sort_by(|left, right| left.unit.cmp(&right.unit));
    failed_units.truncate(10);

    let degraded_hint = if failed_units.is_empty() {
        None
    } else {
        Some(format!(
            "Detected {} failed service(s); review failed_units for triage",
            failed_units.len()
        ))
    };

    ServiceSummary {
        counts_by_active_state,
        failed_units,
        degraded_hint,
    }
}

/// Parses and normalizes `list_services` arguments into a typed execution query.
///
/// This consolidates schema parsing and domain validation so downstream handler
/// logic can execute against pre-validated values.
fn normalize_services_query(
    arguments: Option<serde_json::Map<String, Value>>,
) -> Result<ServiceListQuery, NormalizeServicesError> {
    let query_params: ServicesQueryParams =
        serde_json::from_value(json!(arguments.unwrap_or_default()))
            .map_err(|_| NormalizeServicesError::InvalidParams)?;

    let (scope, account) =
        monitoring_scope(query_params.scope).map_err(NormalizeServicesError::Domain)?;
    let state_filter =
        normalize_service_state(query_params.state).map_err(NormalizeServicesError::Domain)?;
    let name_contains_filter = normalize_name_contains(query_params.name_contains);
    let limit =
        normalize_services_limit(query_params.limit).map_err(NormalizeServicesError::Domain)?;
    let summary_enabled = query_params.summary.unwrap_or(false);

    Ok(ServiceListQuery {
        scope,
        account,
        state_filter,
        name_contains_filter,
        limit,
        summary_enabled,
    })
}

/// Handles `list_services` tool execution.
///
/// Parses tool arguments, validates filters/limits, and returns either detailed
/// service rows or summary triage output from the provider-selected page.
pub async fn handle_list_services(
    state: &AppState,
    id: Option<Value>,
    arguments: Option<serde_json::Map<String, Value>>,
) -> Value {
    let normalized = match normalize_services_query(arguments) {
        Ok(value) => value,
        Err(NormalizeServicesError::InvalidParams) => return json_rpc_invalid_params(id),
        Err(NormalizeServicesError::Domain(err)) => return app_error_to_json_rpc(id, err),
    };

    match state
        .unit_provider
        .list_service_units_for_account(&normalized)
        .await
    {
        Ok(page) => {
            let mut content = serde_json::Map::from_iter([
                ("total".to_string(), json!(page.total)),
                ("returned".to_string(), json!(page.returned)),
                ("truncated".to_string(), json!(page.truncated)),
                (
                    "generated_at_utc".to_string(),
                    json!(generated_at_utc_string()),
                ),
            ]);
            if let Some(account) = normalized.account {
                content.insert("account".to_string(), json!(account));
            }

            let message = if normalized.summary_enabled {
                content.insert(
                    "summary".to_string(),
                    json!(build_service_summary(&page.rows)),
                );
                "Returned service triage summary".to_string()
            } else {
                content.insert("services".to_string(), json!(page.rows));
                format!("Returned {} of {} services", page.returned, page.total)
            };
            tool_success_response(id, message, content)
        }
        Err(err) => app_error_to_json_rpc(id, err),
    }
}
