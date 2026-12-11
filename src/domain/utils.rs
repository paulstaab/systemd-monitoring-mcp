//! Domain-specific shared validations and formatting utilities

use crate::{
    errors::AppError,
    systemd_client::{UnitScope, UnitStatus},
};
use chrono::{DateTime, Utc};

pub const MAX_LOG_LIMIT: usize = 1_000;
pub const DEFAULT_LOG_LIMIT: usize = 200;
pub const MAX_SERVICES_LIMIT: usize = 1_000;
pub const DEFAULT_SERVICES_LIMIT: usize = 200;
pub const MAX_TIMERS_LIMIT: usize = 1_000;
pub const DEFAULT_TIMERS_LIMIT: usize = 200;
pub const VALID_SERVICE_STATES: [&str; 6] = [
    "active",
    "inactive",
    "failed",
    "activating",
    "deactivating",
    "reloading",
];

/// Parses optional RFC3339 UTC timestamp input.
///
/// Requires explicit `Z` suffix and rejects non-UTC offsets.
pub fn parse_utc(value: &Option<String>) -> Result<Option<DateTime<Utc>>, AppError> {
    let Some(value) = value.as_deref() else {
        return Ok(None);
    };

    if !value.ends_with('Z') {
        return Err(AppError::bad_request(
            "invalid_utc_time",
            "timestamps must be RFC3339 UTC format ending with Z",
        ));
    }

    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        AppError::bad_request(
            "invalid_utc_time",
            "timestamps must be RFC3339 UTC format ending with Z",
        )
    })?;

    if parsed.offset().local_minus_utc() != 0 {
        return Err(AppError::bad_request(
            "invalid_utc_time",
            "timestamps must use UTC offset",
        ));
    }

    Ok(Some(parsed.with_timezone(&Utc)))
}

/// Normalizes journald priority filter values.
///
/// Accepts numeric `0..7` and common aliases, returning normalized numeric strings.
pub fn normalize_priority(priority: Option<String>) -> Result<Option<String>, AppError> {
    let Some(value) = priority else {
        return Ok(None);
    };

    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(AppError::bad_request(
            "invalid_priority",
            "priority must be one of 0-7 or: emerg, alert, crit, err, warning, notice, info, debug",
        ));
    }

    let mapped = match normalized.as_str() {
        "0" | "emerg" | "panic" => "0",
        "1" | "alert" => "1",
        "2" | "crit" | "critical" => "2",
        "3" | "err" | "error" => "3",
        "4" | "warning" | "warn" => "4",
        "5" | "notice" => "5",
        "6" | "info" | "informational" => "6",
        "7" | "debug" => "7",
        _ => {
            return Err(AppError::bad_request(
                "invalid_priority",
                "priority must be one of 0-7 or: emerg, alert, crit, err, warning, notice, info, debug",
            ));
        }
    };

    Ok(Some(mapped.to_string()))
}

/// Returns whether a unit name contains only allowed ASCII identifier characters.
fn is_valid_unit_name_chars(s: &str) -> bool {
    s.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || character == '-'
            || character == '_'
            || character == '@'
            || character == ':'
            || character == '.'
    })
}

/// Validates and normalizes an optional systemd unit identifier.
pub fn normalize_unit(unit: Option<String>) -> Result<Option<String>, AppError> {
    let Some(value) = unit else {
        return Ok(None);
    };

    let normalized = value.trim();
    if normalized.is_empty() || !is_valid_unit_name_chars(normalized) {
        return Err(AppError::bad_request(
            "invalid_unit",
            "unit must contain only alphanumeric characters, dashes, underscores, dots, @, and :",
        ));
    }

    Ok(Some(normalized.to_string()))
}

/// Normalizes unit-query scope across list tools.
///
/// Accepted values are `system`, `user`, and `all` (case-insensitive).
/// Missing values default to `system`.
pub fn normalize_scope(scope: Option<String>) -> Result<UnitScope, AppError> {
    match scope
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("system") => Ok(UnitScope::System),
        Some("user") => Ok(UnitScope::User),
        Some("all") => Ok(UnitScope::All),
        _ => Err(AppError::bad_request(
            "invalid_scope",
            "scope must be one of: system, user, all",
        )),
    }
}

/// Validates an exact hosting account name for both configuration and API scope selection.
pub(crate) fn is_hosting_account_name(name: &str) -> bool {
    let bare = name.strip_suffix('$').unwrap_or(name);
    !["system", "user", "all", "both"]
        .iter()
        .any(|keyword| name.eq_ignore_ascii_case(keyword))
        && !bare.is_empty()
        && !matches!(bare, "." | "..")
        && bare
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && bare.bytes().any(|byte| !byte.is_ascii_digit())
}

/// Resolves built-in scopes case-insensitively and accepts only exact, valid account names.
pub fn monitoring_scope(scope: Option<String>) -> Result<(UnitScope, Option<String>), AppError> {
    let name = scope.as_deref().unwrap_or_default();
    let keyword = name.trim();
    if keyword.eq_ignore_ascii_case("system") {
        Ok((UnitScope::System, None))
    } else if keyword.eq_ignore_ascii_case("user") {
        Ok((UnitScope::User, None))
    } else if is_hosting_account_name(name) {
        Ok((UnitScope::User, scope))
    } else {
        Err(AppError::bad_request(
            "invalid_scope",
            "scope must be system, user, or a hosting account name",
        ))
    }
}

/// Trims and normalizes optional substring filters.
///
/// Empty values are converted to `None`.
pub fn normalize_name_contains(value: Option<String>) -> Option<String> {
    let value = value?;

    let normalized = value.trim();
    if normalized.is_empty() {
        return None;
    }

    Some(normalized.to_string())
}

/// Normalizes and validates service state filters against supported states.
pub fn normalize_service_state(state: Option<String>) -> Result<Option<String>, AppError> {
    let Some(value) = state else {
        return Ok(None);
    };

    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(AppError::bad_request(
            "invalid_state",
            "state must be one of: active, inactive, failed, activating, deactivating, reloading",
        ));
    }

    if !VALID_SERVICE_STATES.contains(&normalized.as_str()) {
        return Err(AppError::bad_request(
            "invalid_state",
            "state must be one of: active, inactive, failed, activating, deactivating, reloading",
        ));
    }

    Ok(Some(normalized))
}

/// Normalizes service-list limits with default and hard cap enforcement.
pub fn normalize_services_limit(limit: Option<u32>) -> Result<usize, AppError> {
    let limit = limit.unwrap_or(DEFAULT_SERVICES_LIMIT as u32);
    if limit == 0 || limit > MAX_SERVICES_LIMIT as u32 {
        return Err(AppError::bad_request(
            "invalid_limit",
            "limit must be between 1 and 1000",
        ));
    }

    Ok(limit as usize)
}

/// Normalizes timer `limit` with default and hard cap enforcement.
///
/// Behavior:
/// - Default: `DEFAULT_TIMERS_LIMIT` when omitted.
/// - Valid range: `1..=1000`.
/// - Error code: `invalid_limit` on violation.
///
/// Future maintainers:
/// - Keep this in sync with requirements and tool schema declarations.
/// - Keep the error code/message stable to avoid breaking automation clients.
pub fn normalize_timers_limit(limit: Option<u32>) -> Result<usize, AppError> {
    let limit = limit.unwrap_or(DEFAULT_TIMERS_LIMIT as u32);
    if limit == 0 || limit > MAX_TIMERS_LIMIT as u32 {
        return Err(AppError::bad_request(
            "invalid_limit",
            "limit must be between 1 and 1000",
        ));
    }

    Ok(limit as usize)
}

/// Normalizes timer state filter as a non-empty, case-insensitive free-form value.
///
/// Unlike service-state normalization, this intentionally does not whitelist
/// state values, per requirements.
///
/// Future maintainers:
/// - If state whitelisting is introduced later, implement it here and update
///   requirements + test cases together.
pub fn normalize_timer_state(state: Option<String>) -> Result<Option<String>, AppError> {
    let Some(value) = state else {
        return Ok(None);
    };

    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(AppError::bad_request(
            "invalid_state",
            "state must be a non-empty string",
        ));
    }

    Ok(Some(normalized))
}

/// Normalizes timer sort key and applies default value.
///
/// Accepted values: `next`, `last`, `name`, `state`.
/// Default: `name`.
///
/// Future maintainers:
/// - Add new sort keys here before wiring runtime sorting to keep validation strict.
pub fn normalize_timers_sort(sort: Option<String>) -> Result<String, AppError> {
    match sort
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("name") => Ok("name".to_string()),
        Some("next") => Ok("next".to_string()),
        Some("last") => Ok("last".to_string()),
        Some("state") => Ok("state".to_string()),
        _ => Err(AppError::bad_request(
            "invalid_sort",
            "sort must be one of: next, last, name, state",
        )),
    }
}

/// Normalizes timer sort order and applies default value.
///
/// Accepted values: `asc`, `desc`.
/// Default: `asc`.
pub fn normalize_timers_order(order: Option<String>) -> Result<String, AppError> {
    match order
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("asc") => Ok("asc".to_string()),
        Some("desc") => Ok("desc".to_string()),
        _ => Err(AppError::bad_request(
            "invalid_order",
            "order must be one of: asc, desc",
        )),
    }
}

/// Filters service rows by active state using case-insensitive matching.
pub fn filter_services_by_state(services: Vec<UnitStatus>, state: Option<&str>) -> Vec<UnitStatus> {
    let Some(state) = state else {
        return services;
    };

    services
        .into_iter()
        .filter(|service| service.active_state.eq_ignore_ascii_case(state))
        .collect()
}

/// Filters service rows by unit-name substring.
pub fn filter_services_by_name_contains(
    services: Vec<UnitStatus>,
    name_contains: Option<&str>,
) -> Vec<UnitStatus> {
    let Some(name_contains) = name_contains else {
        return services;
    };

    services
        .into_iter()
        .filter(|service| service.unit.contains(name_contains))
        .collect()
}

/// Sorts service rows for default and failed-first modes.
///
/// In failed-first mode, failed services are prioritized and then ordered by unit.
pub fn sort_services(services: &mut [UnitStatus], failed_first: bool) {
    if failed_first {
        services.sort_by(|left, right| {
            let left_failed = left.active_state.eq_ignore_ascii_case("failed");
            let right_failed = right.active_state.eq_ignore_ascii_case("failed");

            right_failed
                .cmp(&left_failed)
                .then_with(|| left.unit.cmp(&right.unit))
        });
        return;
    }

    services.sort_by(|left, right| left.unit.cmp(&right.unit));
}

#[cfg(test)]
mod tests {
    use super::{
        filter_services_by_name_contains, filter_services_by_state, normalize_name_contains,
        normalize_scope, normalize_service_state, normalize_services_limit, normalize_timer_state,
        normalize_timers_limit, normalize_timers_order, normalize_timers_sort, sort_services,
    };
    use crate::systemd_client::{UnitScope, UnitStatus};

    #[test]
    fn normalizes_service_state_test() {
        let state = normalize_service_state(Some(" FaILeD ".to_string())).expect("valid state");
        assert_eq!(state.as_deref(), Some("failed"));
    }

    #[test]
    fn normalizes_scope_and_defaults_to_system() {
        assert_eq!(
            normalize_scope(None).expect("default scope"),
            UnitScope::System
        );
        assert_eq!(
            normalize_scope(Some(" UsEr ".to_string())).expect("user scope"),
            UnitScope::User
        );
        assert_eq!(
            normalize_scope(Some(" AlL ".to_string())).expect("aggregate scope"),
            UnitScope::All
        );
    }

    #[test]
    fn rejects_invalid_scope_value() {
        let error = normalize_scope(Some("global".to_string())).expect_err("invalid scope");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_invalid_service_state() {
        let state = normalize_service_state(Some("running".to_string()));
        let error = state.expect_err("expected invalid state");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn filters_services_by_state_case_insensitive() {
        let services = vec![
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "a.service".to_string(),
                description: "A".to_string(),
                load_state: "loaded".to_string(),
                active_state: "active".to_string(),
                sub_state: "running".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "b.service".to_string(),
                description: "B".to_string(),
                load_state: "loaded".to_string(),
                active_state: "failed".to_string(),
                sub_state: "failed".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
        ];

        let filtered = filter_services_by_state(services, Some("FaIlEd"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].unit, "b.service");
    }

    #[test]
    fn normalizes_name_contains() {
        let filter = normalize_name_contains(Some("  sshd@prod ".to_string()));
        assert_eq!(filter.as_deref(), Some("sshd@prod"));
    }

    #[test]
    fn empty_name_contains_treated_as_none() {
        let filter = normalize_name_contains(Some("   ".to_string()));
        assert_eq!(filter, None);
    }

    #[test]
    fn rejects_invalid_services_limit() {
        let error = normalize_services_limit(Some(1_001)).expect_err("invalid limit");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn rejects_invalid_timers_limit() {
        let error = normalize_timers_limit(Some(1_001)).expect_err("invalid limit");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn normalizes_freeform_timer_state() {
        let state = normalize_timer_state(Some(" AcTiVe ".to_string())).expect("valid state");
        assert_eq!(state.as_deref(), Some("active"));
    }

    #[test]
    fn rejects_empty_timer_state() {
        let error = normalize_timer_state(Some("   ".to_string())).expect_err("invalid state");
        assert!(error.to_string().contains("bad request"));
    }

    #[test]
    fn normalizes_timer_sort_and_order() {
        assert_eq!(
            normalize_timers_sort(Some("NeXt".to_string())).expect("sort"),
            "next"
        );
        assert_eq!(
            normalize_timers_order(Some("DeSc".to_string())).expect("order"),
            "desc"
        );
    }

    #[test]
    fn filters_services_by_name_contains() {
        let services = vec![
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "a.service".to_string(),
                description: "A".to_string(),
                load_state: "loaded".to_string(),
                active_state: "active".to_string(),
                sub_state: "running".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "b.service".to_string(),
                description: "B".to_string(),
                load_state: "loaded".to_string(),
                active_state: "failed".to_string(),
                sub_state: "failed".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
        ];

        let filtered = filter_services_by_name_contains(services, Some("b."));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].unit, "b.service");
    }

    #[test]
    fn sorts_failed_first_then_unit() {
        let mut services = vec![
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "z.service".to_string(),
                description: "Z".to_string(),
                load_state: "loaded".to_string(),
                active_state: "active".to_string(),
                sub_state: "running".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
            UnitStatus {
                account: None,
                scope: "system".to_string(),
                unit: "a.service".to_string(),
                description: "A".to_string(),
                load_state: "loaded".to_string(),
                active_state: "failed".to_string(),
                sub_state: "failed".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            },
        ];

        sort_services(&mut services, true);
        assert_eq!(services[0].unit, "a.service");
    }
}
