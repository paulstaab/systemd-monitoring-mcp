//! Systemd D-Bus and Journald host integrations
//!
//! Provides the raw connection primitives into the host OS Systemd bindings over dbus.
//! Includes systemd unit representations, log querying semantics, and mocked providers.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::future::join_all;
use regex::Regex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use systemd::{daemon, journal};
use thiserror::Error;
use tracing::warn;
use zbus::{Connection, OwnedObjectPath, Proxy};

use crate::domain::{
    responses::Pagination,
    tools::{ServiceListQuery, TimerItem, TimerListQuery},
};
use crate::errors::AppError;
use crate::policy::{ManagerPolicy, Permission, Policy};

mod user_manager;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitStatus {
    pub unit: String,
    pub scope: String,
    pub account: Option<String>,
    pub description: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub unit_file_state: Option<String>,
    pub since_utc: Option<String>,
    pub main_pid: Option<u32>,
    pub exec_main_status: Option<i32>,
    pub result: Option<String>,
}

impl Serialize for UnitStatus {
    /// Serializes service fields, with the hosting account included for explicit selections.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(13 + usize::from(self.account.is_some())))?;
        map.serialize_entry("unit", &self.unit)?;
        map.serialize_entry("scope", &self.scope)?;
        if let Some(account) = &self.account {
            map.serialize_entry("account", account)?;
        }
        map.serialize_entry("description", &self.description)?;
        map.serialize_entry("load_state", &self.load_state)?;
        map.serialize_entry("active_state", &self.active_state)?;
        map.serialize_entry("sub_state", &self.sub_state)?;
        map.serialize_entry("unit_file_state", &self.unit_file_state)?;
        map.serialize_entry("since_utc", &self.since_utc)?;
        map.serialize_entry("main_pid", &self.main_pid)?;
        map.serialize_entry("exec_main_status", &self.exec_main_status)?;
        map.serialize_entry("result", &self.result)?;
        map.serialize_entry("restart_count", &Option::<u32>::None)?;
        map.serialize_entry(
            "timestamps",
            &serde_json::json!({
                "state_change": null, "active_enter": self.since_utc,
                "active_exit": null, "inactive_enter": null, "inactive_exit": null,
                "main_process_start": null, "main_process_exit": null
            }),
        )?;
        map.end()
    }
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TimerStatus {
    pub unit: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub unit_file_state: Option<String>,
    pub next_run_utc: Option<String>,
    pub last_run_utc: Option<String>,
    pub trigger_unit: Option<String>,
    pub persistent: Option<bool>,
    pub result: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct FailedDependency {
    unit: String,
    relationship: String,
    load_state: String,
    active_state: String,
    sub_state: String,
    result: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct UnitTransition {
    timestamp_utc: String,
    kind: String,
    message: Option<String>,
    cursor: Option<String>,
}

const MAX_TRANSITION_SCAN: usize = 10_000;
const UNIT_TRANSITION_MESSAGE_IDS: [(&str, &str); 7] = [
    ("7d4958e842da4a758f6c1cdc7b36dcc5", "starting"),
    ("39f53479d3a045ac8e11786248231fbf", "started"),
    ("de5b426a63be47a7b6ac3eaac82e2f6f", "stopping"),
    ("9d1aaa27d60140bd96365438aad20286", "stopped"),
    ("be02cf6855d2428ba40df7e9d022f03d", "failed"),
    ("d34d037fff1847e6ae669a370e694725", "reloading"),
    ("7b05ebc668384222baa8881179cfda54", "reloaded"),
];
#[derive(Debug, Clone)]
pub struct LogQuery {
    pub scope: UnitScope,
    pub account: Option<String>,
    pub priority: Option<String>,
    pub unit: Option<String>,
    pub exclude_units: Vec<String>,
    pub grep: Option<String>,
    pub order: LogOrder,
    pub start_utc: Option<DateTime<Utc>>,
    pub end_utc: Option<DateTime<Utc>>,
    pub limit: usize,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogOrder {
    Asc,
    Desc,
}

/// The supported transient unit control operations.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UnitAction {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitScope {
    System,
    User,
    All,
}

impl UnitScope {
    /// Returns the stable lowercase scope name used by external API contracts.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogQueryResult {
    pub entries: Vec<JournalLogEntry>,
    pub total_scanned: Option<usize>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct JournalLogEntry {
    pub timestamp_utc: String,
    pub unit: Option<String>,
    pub priority: Option<String>,
    pub hostname: Option<String>,
    pub pid: Option<i32>,
    pub message: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone)]
struct RawUnit {
    name: String,
    description: String,
    load_state: String,
    active_state: String,
    sub_state: String,
    unit_path: OwnedObjectPath,
}

impl RawUnit {
    /// Converts the manager's ListUnits fields to a service row before property enrichment.
    fn into_service_status(self, scope: UnitScope) -> UnitStatus {
        UnitStatus {
            account: None,
            unit: self.name,
            scope: scope.as_str().to_string(),
            description: self.description,
            load_state: self.load_state,
            active_state: self.active_state,
            sub_state: self.sub_state,
            unit_file_state: None,
            since_utc: None,
            main_pid: None,
            exec_main_status: None,
            result: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ServiceDetails {
    unit_file_state: Option<String>,
    since_utc: Option<String>,
    main_pid: Option<u32>,
    exec_main_status: Option<i32>,
    result: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct TimerDetails {
    unit_file_state: Option<String>,
    next_run_utc: Option<String>,
    last_run_utc: Option<String>,
    trigger_unit: Option<String>,
    persistent: Option<bool>,
    result: Option<String>,
}

type ListUnitRecord = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

#[derive(Debug, Error)]
pub enum SystemdAvailabilityError {
    #[error("systemd is not running (systemd daemon::booted returned false)")]
    NotBooted,
    #[error("failed to detect systemd boot state: {0}")]
    BootState(String),
    #[error("failed to connect to system dbus: {0}")]
    DbusConnect(String),
    #[error("failed to create systemd dbus proxy: {0}")]
    ProxyCreate(String),
    #[error("failed to query systemd manager: {0}")]
    ManagerQuery(String),
}

/// Verifies that systemd is reachable in the current runtime environment.
///
/// This performs boot-state validation, D-Bus connectivity checks, and a
/// minimal manager call to confirm systemd manager responsiveness.
pub async fn ensure_systemd_available() -> Result<(), SystemdAvailabilityError> {
    let is_booted =
        daemon::booted().map_err(|err| SystemdAvailabilityError::BootState(err.to_string()))?;
    if !is_booted {
        return Err(SystemdAvailabilityError::NotBooted);
    }

    let connection = Connection::system()
        .await
        .map_err(|err| SystemdAvailabilityError::DbusConnect(err.to_string()))?;

    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
    .map_err(|err| SystemdAvailabilityError::ProxyCreate(err.to_string()))?;

    let _: Vec<ListUnitRecord> = proxy
        .call("ListUnits", &())
        .await
        .map_err(|err| SystemdAvailabilityError::ManagerQuery(err.to_string()))?;

    Ok(())
}

#[async_trait]
pub trait UnitProvider: Send + Sync {
    /// Reads the current systemd manager state for one concrete scope.
    ///
    /// Implementations must return the manager `SystemState` value, such as
    /// `running` or `degraded`, for `system` or `user` scopes. The aggregate scope is not a
    /// valid status-check scope because the uptime endpoints report each manager
    /// independently.
    async fn system_state(&self, scope: UnitScope) -> Result<String, AppError>;
    /// Reads the manager state for an explicitly allowed account.
    /// Providers without named buses report that the query is unavailable.
    async fn account_system_state(&self, _account: &str) -> Result<String, AppError> {
        Err(user_manager::unavailable())
    }

    /// Reads the recent-log resource. The default retains the legacy scope.
    async fn recent_journal_logs(&self, query: &LogQuery) -> Result<LogQueryResult, AppError> {
        self.list_journal_logs(query).await
    }

    /// Enqueues an explicitly granted unit control action. Providers deny by default.
    async fn manage_unit(
        &self,
        _unit: &str,
        _scope: UnitScope,
        _account: Option<&str>,
        _action: UnitAction,
    ) -> Result<String, AppError> {
        Err(manage_denied())
    }

    /// Lists systemd `*.service` units for the requested manager scope.
    async fn list_service_units(&self, scope: UnitScope) -> Result<Vec<UnitStatus>, AppError>;
    /// Inspects one service; adapters may override to add dependency and transition detail.
    async fn get_unit_status(
        &self,
        unit: &str,
        scope: UnitScope,
        _transition_limit: usize,
    ) -> Result<serde_json::Value, AppError> {
        let row = self
            .list_service_units(scope)
            .await?
            .into_iter()
            .find(|row| row.unit == unit)
            .ok_or_else(|| {
                AppError::bad_request("unit_not_found", "systemd service unit was not found")
            })?;
        let mut value = serde_json::to_value(row).expect("unit status serialization");
        if let Some(object) = value.as_object_mut() {
            object.insert("failed_dependencies".to_string(), serde_json::json!([]));
            object.insert("recent_transitions".to_string(), serde_json::json!([]));
        }
        Ok(value)
    }
    /// Lists systemd timer units with scheduling/trigger metadata when available.
    ///
    /// Implementations should prefer returning partial records with nullable fields
    /// over failing the full request when enrichment data is unavailable.
    async fn list_timer_units(&self, scope: UnitScope) -> Result<Vec<TimerStatus>, AppError>;
    /// Returns the filtered service page for the requested manager.
    /// The default implementation supports the system and process session buses.
    async fn list_service_units_for_account(
        &self,
        query: &ServiceListQuery,
    ) -> Result<Pagination<UnitStatus>, AppError> {
        if query.account.is_some() {
            return Err(user_manager::unavailable());
        }
        Ok(query.select_page(self.list_service_units(query.scope).await?))
    }

    /// Returns the filtered timer page using a single reference time for timer calculations.
    /// The default implementation supports the system and process session buses.
    async fn list_timer_units_for_account(
        &self,
        query: &TimerListQuery,
    ) -> Result<Pagination<TimerItem>, AppError> {
        if query.account.is_some() {
            return Err(user_manager::unavailable());
        }
        let timers = self.list_timer_units(query.scope).await?;
        Ok(query.select_page(timers, Utc::now()))
    }

    /// Inspects a service in the requested account, or preserves legacy status when omitted.
    async fn get_unit_status_for_account(
        &self,
        unit: &str,
        scope: UnitScope,
        transition_limit: usize,
        account: Option<&str>,
    ) -> Result<serde_json::Value, AppError> {
        if account.is_some() {
            return Err(user_manager::unavailable());
        }
        self.get_unit_status(unit, scope, transition_limit).await
    }

    /// Lists journald log entries that satisfy the provided query constraints.
    async fn list_journal_logs(&self, query: &LogQuery) -> Result<LogQueryResult, AppError>;
    /// Resolves the log window start. Named scopes require an authorized unit and a provider
    /// that can query its manager. Legacy providers use their existing start lookup.
    async fn log_unit_main_start(
        &self,
        unit: &str,
        scope: UnitScope,
        account: Option<&str>,
    ) -> Result<Option<DateTime<Utc>>, AppError> {
        if account.is_some() {
            return Err(unit_access_denied());
        }
        self.unit_main_start(unit, scope).await
    }

    /// Returns the most recent main-process start for a service when available.
    async fn unit_main_start(
        &self,
        unit: &str,
        scope: UnitScope,
    ) -> Result<Option<DateTime<Utc>>, AppError> {
        let rows = self.list_service_units(scope).await?;
        Ok(rows
            .into_iter()
            .find(|row| row.unit == unit)
            .and_then(|row| row.since_utc)
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc)))
    }
}

#[derive(Debug, Default)]
pub struct DbusSystemdClient {
    policy: Option<Policy>,
}

impl DbusSystemdClient {
    /// Creates an adapter with system and process-user monitoring and no control grants.
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs optional grants. Policy user keys are the only source of named accounts.
    pub fn with_policy(mut self, policy: Option<Policy>) -> Self {
        self.policy = policy;
        self
    }

    /// Checks policy membership before looking up a named account or contacting its bus.
    fn has_account(&self, account: &str) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|policy| policy.users.contains_key(account))
    }

    /// Selects the policy manager for an explicit name or for the system scope.
    /// The implicit process user and aggregate scopes have no single policy manager.
    fn manager_policy(&self, scope: UnitScope, account: Option<&str>) -> Option<&ManagerPolicy> {
        let policy = self.policy.as_ref()?;
        match (scope, account) {
            (UnitScope::User, Some(account)) => policy.users.get(account),
            (UnitScope::System, None) => Some(&policy.system),
            _ => None,
        }
    }

    /// Evaluates a unit grant. Legacy monitoring is allowed without granting control.
    fn allows_unit(
        &self,
        scope: UnitScope,
        account: Option<&str>,
        unit: &str,
        permission: Permission,
    ) -> bool {
        if self.policy.is_none() {
            return permission != Permission::Manage;
        }
        self.manager_policy(scope, account)
            .is_some_and(|manager| manager.allows(unit, permission))
    }

    /// Authorizes exact journal requests and resolves only accounts selected by scope.
    /// Without a policy, only system and process-user scopes are available. An empty
    /// target filter is an authorized broad query with no visible records.
    async fn journal_targets(&self, query: &LogQuery) -> Result<Option<JournalTargets>, AppError> {
        let Some(policy) = &self.policy else {
            if query.account.is_some() || query.scope == UnitScope::All {
                return Err(AppError::bad_request(
                    "invalid_scope",
                    "Without a policy, log scope must be system or user",
                ));
            }
            return Ok(None);
        };
        let mut targets = JournalTargets::new();
        if query.account.is_none() && matches!(query.scope, UnitScope::System | UnitScope::All) {
            let mut units = journal_units(&policy.system, query.unit.as_deref());
            units.retain(|unit| !user_manager_wrapper(unit));
            if !units.is_empty() {
                targets.insert(None, units);
            }
        }
        if query.scope == UnitScope::User && query.account.is_none() {
            return Err(unit_access_denied());
        }
        if let Some(account) = &query.account {
            let manager = policy.users.get(account).ok_or_else(unit_access_denied)?;
            let units = journal_units(manager, query.unit.as_deref());
            if !units.is_empty() {
                targets.insert(Some(resolve_journal_uid(account).await?), units);
            }
        } else if query.scope == UnitScope::All {
            for (account, manager) in &policy.users {
                let units = journal_units(manager, query.unit.as_deref());
                if !units.is_empty()
                    && let Ok(uid) = resolve_journal_uid(account).await
                {
                    targets.entry(Some(uid)).or_default().extend(units);
                }
            }
        }
        if targets.is_empty() && query.unit.is_some() {
            return Err(unit_access_denied());
        }
        Ok(Some(targets))
    }

    /// Lists service units for a single concrete scope over a single D-Bus connection.
    async fn list_service_units_for_single_scope(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<UnitStatus>, AppError> {
        if self.policy.is_some()
            && self
                .manager_policy(scope, None)
                .is_none_or(|manager| manager.units_with(Permission::Read).next().is_none())
        {
            return Ok(Vec::new());
        }
        let connection = dbus_connection_for_scope(scope).await?;
        let rows = list_units_rows(&connection, scope).await?;

        let raw_units: Vec<RawUnit> = rows
            .into_iter()
            .filter(|row| self.allows_unit(scope, None, &row.0, Permission::Read))
            .map(
                |(
                    name,
                    description,
                    load_state,
                    active_state,
                    sub_state,
                    _following,
                    unit_path,
                    _job_id,
                    _job_type,
                    _job_path,
                )| {
                    RawUnit {
                        name,
                        description,
                        load_state,
                        active_state,
                        sub_state,
                        unit_path,
                    }
                },
            )
            .collect();

        let mut units = map_and_sort_service_units(raw_units.clone(), scope);
        let unit_paths: HashMap<String, OwnedObjectPath> = raw_units
            .into_iter()
            .filter(|unit| unit.name.ends_with(".service"))
            .map(|unit| (unit.name, unit.unit_path))
            .collect();

        let enrichment_tasks = units
            .iter()
            .filter_map(|unit| {
                let unit_path = unit_paths.get(&unit.unit)?.clone();
                let unit_name = unit.unit.clone();
                let connection = connection.clone();
                Some(async move {
                    let details = fetch_service_details(&connection, &unit_path).await;
                    (unit_name, unit_path, details)
                })
            })
            .collect::<Vec<_>>();

        let enrichment_results = join_all(enrichment_tasks).await;
        let mut details_by_unit = HashMap::new();
        for (unit_name, unit_path, details) in enrichment_results {
            match details {
                Ok(details) => {
                    details_by_unit.insert(unit_name, details);
                }
                Err(err) => {
                    warn!(
                        unit = %unit_name,
                        unit_path = %unit_path.as_str(),
                        scope = %scope.as_str(),
                        error = %err,
                        "failed to enrich service details from systemd"
                    );
                }
            }
        }

        for unit in &mut units {
            if let Some(details) = details_by_unit.remove(&unit.unit) {
                unit.unit_file_state = details.unit_file_state;
                unit.since_utc = details.since_utc;
                unit.main_pid = details.main_pid;
                unit.exec_main_status = details.exec_main_status;
                unit.result = details.result;
            }
        }

        Ok(units)
    }

    /// Lists timer units for a single concrete scope over a single D-Bus connection.
    async fn list_timer_units_for_single_scope(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<TimerStatus>, AppError> {
        if self.policy.is_some()
            && self
                .manager_policy(scope, None)
                .is_none_or(|manager| manager.units_with(Permission::Read).next().is_none())
        {
            return Ok(Vec::new());
        }
        let connection = dbus_connection_for_scope(scope).await?;
        let rows = list_units_rows(&connection, scope).await?;

        let raw_units: Vec<RawUnit> = rows
            .into_iter()
            .filter(|row| self.allows_unit(scope, None, &row.0, Permission::Read))
            .map(
                |(
                    name,
                    description,
                    load_state,
                    active_state,
                    sub_state,
                    _following,
                    unit_path,
                    _job_id,
                    _job_type,
                    _job_path,
                )| {
                    RawUnit {
                        name,
                        description,
                        load_state,
                        active_state,
                        sub_state,
                        unit_path,
                    }
                },
            )
            .collect();

        let mut timers = map_and_sort_timer_units(raw_units.clone(), scope);

        let unit_paths: HashMap<String, OwnedObjectPath> = raw_units
            .iter()
            .filter(|unit| unit.name.ends_with(".timer"))
            .map(|unit| (unit.name.clone(), unit.unit_path.clone()))
            .collect();

        let path_to_name: HashMap<String, String> = raw_units
            .into_iter()
            .map(|unit| (unit.unit_path.as_str().to_string(), unit.name))
            .collect();

        let enrichment_tasks = timers
            .iter()
            .filter_map(|timer| {
                let unit_path = unit_paths.get(&timer.unit)?.clone();
                let unit_name = timer.unit.clone();
                let connection = connection.clone();
                let path_to_name = path_to_name.clone();
                Some(async move {
                    let details = fetch_timer_details(&connection, &unit_path, &path_to_name).await;
                    (unit_name, details)
                })
            })
            .collect::<Vec<_>>();

        let mut details_by_unit = HashMap::new();
        for (unit_name, details) in join_all(enrichment_tasks).await {
            details_by_unit.insert(unit_name, details);
        }

        for timer in &mut timers {
            if let Some(details) = details_by_unit.remove(&timer.unit) {
                timer.unit_file_state = details.unit_file_state;
                timer.next_run_utc = details.next_run_utc;
                timer.last_run_utc = details.last_run_utc;
                timer.trigger_unit = details.trigger_unit.or_else(|| {
                    timer
                        .unit
                        .strip_suffix(".timer")
                        .map(|name| format!("{name}.service"))
                });
                if let Some(trigger) = &timer.trigger_unit
                    && !self.allows_unit(scope, None, trigger, Permission::Read)
                {
                    timer.trigger_unit = None;
                }
                timer.persistent = details.persistent;
                timer.result = details.result;
            }
        }

        Ok(timers)
    }
}

/// Combines system-scope and user-scope unit rows for `scope=all` behavior.
///
/// This helper preserves partial-result semantics: if one scope fails and the
/// other succeeds, the successful scope rows are returned. Only when both scope
/// fetches fail does it return an internal error. Rows are intentionally not
/// deduplicated by unit name because system and user managers can expose
/// same-name units with different runtime state; callers rely on each row's
/// `scope` field to distinguish them.
fn combine_scope_rows_by_key<T, F>(
    system_result: Result<Vec<T>, AppError>,
    user_result: Result<Vec<T>, AppError>,
    unit_kind: &'static str,
    key: F,
) -> Result<Vec<T>, AppError>
where
    F: for<'a> Fn(&'a T) -> &'a str,
{
    let mut system_failed = false;
    let mut system = match system_result {
        Ok(rows) => rows,
        Err(err) => {
            system_failed = true;
            warn!(
                error = %err,
                "failed to list system {} while scope=all",
                unit_kind
            );
            Vec::new()
        }
    };

    let mut user_failed = false;
    let mut user = match user_result {
        Ok(rows) => rows,
        Err(err) => {
            user_failed = true;
            warn!(
                error = %err,
                "failed to list user {} while scope=all",
                unit_kind
            );
            Vec::new()
        }
    };

    if system_failed && user_failed {
        return Err(AppError::internal(format!(
            "failed to list {unit_kind} for both system and user scopes"
        )));
    }

    system.append(&mut user);
    system.sort_by(|left, right| key(left).cmp(key(right)));
    Ok(system)
}

#[async_trait]
impl UnitProvider for DbusSystemdClient {
    /// Queries only the selected account's uncached Manager.SystemState property.
    async fn account_system_state(&self, account: &str) -> Result<String, AppError> {
        if self.policy.is_some()
            && !self
                .manager_policy(UnitScope::User, Some(account))
                .is_some_and(ManagerPolicy::health_allowed)
        {
            return Err(health_denied());
        }
        user_manager::query(
            self.has_account(account),
            account,
            |connection| async move { user_manager::system_state(&connection).await },
        )
        .await
    }

    /// Reads the systemd manager `SystemState` property for status endpoints.
    ///
    /// The HTTP uptime checks rely on this exact value to distinguish `running`
    /// from degraded or transitional states. Only concrete `system` and `user`
    /// scopes are valid here; callers should expose separate checks rather than
    /// mixing both managers into one ambiguous status.
    async fn system_state(&self, scope: UnitScope) -> Result<String, AppError> {
        if self.policy.is_some()
            && !self
                .manager_policy(scope, None)
                .is_some_and(ManagerPolicy::health_allowed)
        {
            return Err(health_denied());
        }
        let connection = dbus_connection_for_scope(scope).await?;
        let proxy = Proxy::new(
            &connection,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .await
        .map_err(|err| {
            AppError::internal(format!(
                "failed to create {} systemd dbus proxy: {err}",
                scope.as_str()
            ))
        })?;

        proxy
            .get_property::<String>("SystemState")
            .await
            .map_err(|err| {
                AppError::internal(format!(
                    "failed to read {} systemd SystemState property: {err}",
                    scope.as_str()
                ))
            })
    }

    /// Lists and enriches service units from systemd over D-Bus.
    ///
    /// Detail enrichment is best-effort per unit; enrichment failures are logged
    /// and do not fail the whole list response.
    async fn list_service_units(&self, scope: UnitScope) -> Result<Vec<UnitStatus>, AppError> {
        match scope {
            UnitScope::System | UnitScope::User => {
                self.list_service_units_for_single_scope(scope).await
            }
            UnitScope::All => combine_scope_rows_by_key(
                self.list_service_units_for_single_scope(UnitScope::System)
                    .await,
                self.list_service_units_for_single_scope(UnitScope::User)
                    .await,
                "service units",
                |unit| unit.unit.as_str(),
            ),
        }
    }

    /// Inspects one service with direct dependency failures and bounded transition history.
    ///
    /// Base service properties remain independently best-effort through the list enrichment
    /// path. Dependency and transition failures are logged and degrade to empty collections
    /// without discarding the successfully resolved unit state.
    async fn get_unit_status(
        &self,
        unit: &str,
        scope: UnitScope,
        transition_limit: usize,
    ) -> Result<serde_json::Value, AppError> {
        if scope == UnitScope::All {
            return Err(AppError::bad_request(
                "invalid_scope",
                "unit inspection requires system or user scope",
            ));
        }
        if !self.allows_unit(scope, None, unit, Permission::Read) {
            return Err(unit_access_denied());
        }
        if self.policy.is_some() || !unit.ends_with(".service") {
            let connection = dbus_connection_for_scope(scope).await?;
            let mut value = user_manager::unit_status(
                &connection,
                None,
                unit,
                self.policy.is_some(),
                |dependency| self.allows_unit(scope, None, dependency, Permission::Read),
            )
            .await
            .map_err(|error| {
                warn!(%error, "systemd unit status request failed");
                user_manager::status_error(error)
            })?;
            value["scope"] = serde_json::json!(scope.as_str());
            return Ok(value);
        }
        let row = self
            .list_service_units_for_single_scope(scope)
            .await?
            .into_iter()
            .find(|row| row.unit == unit)
            .ok_or_else(|| {
                AppError::bad_request("unit_not_found", "systemd service unit was not found")
            })?;
        let connection = dbus_connection_for_scope(scope).await?;
        let manager = Proxy::new(
            &connection,
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
        )
        .await
        .map_err(|err| AppError::internal(format!("failed to create unit lookup proxy: {err}")))?;
        let unit_path: OwnedObjectPath = manager.call("GetUnit", &(unit,)).await.map_err(|_| {
            AppError::bad_request("unit_not_found", "systemd service unit was not found")
        })?;

        let failed_dependencies = match read_failed_dependencies(&connection, &unit_path, scope)
            .await
        {
            Ok(dependencies) => dependencies,
            Err(err) => {
                warn!(unit = %unit, scope = %scope.as_str(), error = %err, "failed to inspect direct unit dependencies");
                Vec::new()
            }
        };
        let transition_unit = unit.to_string();
        let recent_transitions = match tokio::task::spawn_blocking(move || {
            read_unit_transitions(&transition_unit, scope, transition_limit)
        })
        .await
        {
            Ok(Ok(transitions)) => transitions,
            Ok(Err(err)) => {
                warn!(unit = %unit, scope = %scope.as_str(), error = %err, "failed to inspect unit transitions");
                Vec::new()
            }
            Err(err) => {
                warn!(unit = %unit, scope = %scope.as_str(), error = %err, "transition reader task failed");
                Vec::new()
            }
        };

        let mut value = serde_json::to_value(row).expect("unit status serialization");
        let object = value
            .as_object_mut()
            .expect("unit status must serialize as an object");
        object.insert(
            "failed_dependencies".to_string(),
            serde_json::json!(failed_dependencies),
        );
        object.insert(
            "recent_transitions".to_string(),
            serde_json::json!(recent_transitions),
        );
        Ok(value)
    }
    /// Selects a service page before enrichment on an allowlisted account bus.
    async fn list_service_units_for_account(
        &self,
        query: &ServiceListQuery,
    ) -> Result<Pagination<UnitStatus>, AppError> {
        let Some(account) = query.account.as_deref() else {
            return Ok(query.select_page(self.list_service_units(query.scope).await?));
        };
        user_manager::query(
            self.has_account(account),
            account,
            |connection| async move {
                user_manager::list_services(&connection, account, query, |unit| {
                    self.allows_unit(query.scope, Some(account), unit, Permission::Read)
                })
                .await
            },
        )
        .await
    }

    /// Reads timer selection fields first, then enriches the selected page from the same bus.
    async fn list_timer_units_for_account(
        &self,
        query: &TimerListQuery,
    ) -> Result<Pagination<TimerItem>, AppError> {
        let Some(account) = query.account.as_deref() else {
            let timers = self.list_timer_units(query.scope).await?;
            return Ok(query.select_page(timers, Utc::now()));
        };
        user_manager::query(
            self.has_account(account),
            account,
            |connection| async move {
                user_manager::list_timers(&connection, account, query, |unit| {
                    self.allows_unit(query.scope, Some(account), unit, Permission::Read)
                })
                .await
            },
        )
        .await
    }

    /// Inspects an allowlisted account's live service state without accessing its journal.
    ///
    /// Named primary units require policy approval in restricted mode. Legacy scopes omit
    /// journal-derived transitions in that mode.
    async fn get_unit_status_for_account(
        &self,
        unit: &str,
        scope: UnitScope,
        transition_limit: usize,
        account: Option<&str>,
    ) -> Result<serde_json::Value, AppError> {
        let Some(account) = account else {
            return self.get_unit_status(unit, scope, transition_limit).await;
        };
        if !self.has_account(account) {
            return Err(user_manager::unavailable());
        }
        if !self.allows_unit(scope, Some(account), unit, Permission::Read) {
            return Err(unit_access_denied());
        }
        user_manager::query(
            self.has_account(account),
            account,
            |connection| async move {
                user_manager::unit_status(
                    &connection,
                    Some(account),
                    unit,
                    self.policy.is_some(),
                    |dependency| {
                        self.allows_unit(scope, Some(account), dependency, Permission::Read)
                    },
                )
                .await
            },
        )
        .await
    }

    /// Checks the log grant before looking up the exact unit's main-process start.
    async fn log_unit_main_start(
        &self,
        unit: &str,
        scope: UnitScope,
        account: Option<&str>,
    ) -> Result<Option<DateTime<Utc>>, AppError> {
        if !self.allows_unit(scope, account, unit, Permission::Logs) {
            return Err(unit_access_denied());
        }
        if let Some(account) = account {
            return user_manager::query(
                self.has_account(account),
                account,
                |connection| async move { user_manager::main_start(&connection, unit).await },
            )
            .await;
        }
        if self.policy.is_none() {
            return self.unit_main_start(unit, scope).await;
        }
        let connection = dbus_connection_for_scope(scope).await?;
        user_manager::main_start(&connection, unit)
            .await
            .map_err(|error| {
                AppError::internal(format!("failed to read approved unit start: {error}"))
            })
    }

    /// Reads the recent resource across every approved manager, preserving legacy defaults.
    async fn recent_journal_logs(&self, query: &LogQuery) -> Result<LogQueryResult, AppError> {
        let mut query = query.clone();
        if self.policy.is_some() {
            query.scope = UnitScope::All;
        }
        self.list_journal_logs(&query).await
    }

    /// Resolves policy targets and scans only authorized records in a blocking worker.
    async fn list_journal_logs(&self, query: &LogQuery) -> Result<LogQueryResult, AppError> {
        let targets = self.journal_targets(query).await?;
        if targets.as_ref().is_some_and(HashMap::is_empty) {
            if query.cursor.is_some() {
                return Err(invalid_cursor_error());
            }
            return Ok(LogQueryResult {
                entries: Vec::new(),
                total_scanned: Some(0),
                has_more: false,
            });
        }
        let query = query.clone();
        tokio::task::spawn_blocking(move || read_journal_logs(&query, targets.as_ref()))
            .await
            .map_err(|err| {
                AppError::internal(format!("failed to spawn journald reader task: {err}"))
            })?
    }

    /// Enqueues a transient action only after checking the exact explicit manage grant.
    async fn manage_unit(
        &self,
        unit: &str,
        scope: UnitScope,
        account: Option<&str>,
        action: UnitAction,
    ) -> Result<String, AppError> {
        if !self.allows_unit(scope, account, unit, Permission::Manage) {
            return Err(manage_denied());
        }
        let job = if let Some(account) = account {
            user_manager::query(self.has_account(account), account, |connection| async move {
                user_manager::control_unit(&connection, unit, action).await
            })
            .await?
        } else {
            let connection = dbus_connection_for_scope(scope).await?;
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                user_manager::control_unit(&connection, unit, action),
            )
            .await
            .map_err(|_| {
                AppError::bad_request(
                    "unit_control_unavailable",
                    "Unit control outcome is unavailable",
                )
            })?
            .map_err(|error| {
                warn!(%error, "system unit control request failed");
                user_manager::public_error(error)
            })?
        };
        Ok(job.to_string())
    }

    /// Collects `*.timer` units and enriches them with timer-specific D-Bus properties.
    ///
    /// This method intentionally degrades gracefully: enrichment failures are logged
    /// and represented as null fields in the resulting `TimerStatus` records.
    ///
    /// Future maintainers:
    /// - Keep this behavior aligned with requirements for partial result tolerance.
    /// - Avoid introducing hard failures for optional metadata lookups.
    async fn list_timer_units(&self, scope: UnitScope) -> Result<Vec<TimerStatus>, AppError> {
        match scope {
            UnitScope::System | UnitScope::User => {
                self.list_timer_units_for_single_scope(scope).await
            }
            UnitScope::All => combine_scope_rows_by_key(
                self.list_timer_units_for_single_scope(UnitScope::System)
                    .await,
                self.list_timer_units_for_single_scope(UnitScope::User)
                    .await,
                "timer units",
                |timer| timer.unit.as_str(),
            ),
        }
    }
}

/// Opens the D-Bus connection associated with one concrete systemd manager scope.
async fn dbus_connection_for_scope(scope: UnitScope) -> Result<Connection, AppError> {
    match scope {
        UnitScope::System => Connection::system()
            .await
            .map_err(|err| AppError::internal(format!("failed to connect to system dbus: {err}"))),
        UnitScope::User => Connection::session().await.map_err(|err| {
            AppError::internal(format!("failed to connect to user session dbus: {err}"))
        }),
        UnitScope::All => Err(AppError::internal(
            "dbus_connection_for_scope requires a concrete scope, got all",
        )),
    }
}

/// Calls `ListUnits` on the requested manager scope and returns raw D-Bus rows.
async fn list_units_rows(
    connection: &Connection,
    scope: UnitScope,
) -> Result<Vec<ListUnitRecord>, AppError> {
    let proxy = Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await
    .map_err(|err| {
        AppError::internal(format!(
            "failed to create {} systemd dbus proxy: {err}",
            scope.as_str()
        ))
    })?;

    proxy.call("ListUnits", &()).await.map_err(|err| {
        AppError::internal(format!(
            "failed to list {} scope units from systemd: {err}",
            scope.as_str()
        ))
    })
}

/// Maps raw D-Bus rows into service DTOs and sorts deterministically by unit name.
///
/// Non-service units are filtered out and every row is tagged with its source
/// manager scope so `scope=all` responses can preserve duplicate unit names.
fn map_and_sort_service_units(raw_units: Vec<RawUnit>, scope: UnitScope) -> Vec<UnitStatus> {
    let mut units: Vec<UnitStatus> = raw_units
        .into_iter()
        .filter(|unit| unit.name.ends_with(".service"))
        .map(|unit| unit.into_service_status(scope))
        .collect();

    units.sort_by(|left, right| left.unit.cmp(&right.unit));
    units
}

/// Maps raw unit rows to timer DTOs and applies deterministic unit-name sorting.
///
/// Only `*.timer` units are retained. Enrichment fields are initialized to `None`
/// and filled later by D-Bus detail lookups. Every row carries its source manager
/// scope so combined system/user output remains distinguishable.
fn map_and_sort_timer_units(raw_units: Vec<RawUnit>, scope: UnitScope) -> Vec<TimerStatus> {
    let mut timers: Vec<TimerStatus> = raw_units
        .into_iter()
        .filter(|unit| unit.name.ends_with(".timer"))
        .map(|unit| TimerStatus {
            account: None,
            unit: unit.name,
            scope: scope.as_str().to_string(),
            load_state: unit.load_state,
            active_state: unit.active_state,
            sub_state: unit.sub_state,
            unit_file_state: None,
            next_run_utc: None,
            last_run_utc: None,
            trigger_unit: None,
            persistent: None,
            result: None,
        })
        .collect();

    timers.sort_by(|left, right| left.unit.cmp(&right.unit));
    timers
}

/// Fetches service-specific D-Bus properties for a service unit path.
///
/// Returned values are used to enrich base service rows with operational metadata.
async fn fetch_service_details(
    connection: &Connection,
    unit_path: &OwnedObjectPath,
) -> Result<ServiceDetails, AppError> {
    let unit_proxy = Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        unit_path,
        "org.freedesktop.systemd1.Unit",
    )
    .await
    .map_err(|err| {
        AppError::internal(format!(
            "failed to create systemd unit proxy for {}: {err}",
            unit_path.as_str()
        ))
    })?;

    let unit_file_state = try_get_string_property(&unit_proxy, "UnitFileState").await?;
    let since_utc = try_get_u64_property(&unit_proxy, "ActiveEnterTimestamp")
        .await?
        .and_then(format_systemd_timestamp_usec);

    let service_proxy = Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        unit_path,
        "org.freedesktop.systemd1.Service",
    )
    .await
    .map_err(|err| {
        AppError::internal(format!(
            "failed to create systemd service proxy for {}: {err}",
            unit_path.as_str()
        ))
    })?;

    let main_pid = try_get_u32_property(&service_proxy, "MainPID")
        .await?
        .filter(|value| *value > 0);

    let exec_main_status = try_get_u32_property(&service_proxy, "ExecMainStatus")
        .await?
        .and_then(|value| i32::try_from(value).ok());

    let result = try_get_string_property(&service_proxy, "Result").await?;

    Ok(ServiceDetails {
        unit_file_state,
        since_utc,
        main_pid,
        exec_main_status,
        result,
    })
}

/// Best-effort timer-detail fetch from D-Bus `Unit` and `Timer` interfaces.
///
/// Returns defaults (`None`) for fields that cannot be resolved, while logging
/// failures for operators.
///
/// Future maintainers:
/// - Keep this function non-fatal to preserve partial-result semantics.
/// - If property names change, update integration tests and requirements together.
async fn fetch_timer_details(
    connection: &Connection,
    unit_path: &OwnedObjectPath,
    path_to_name: &HashMap<String, String>,
) -> TimerDetails {
    let unit_proxy = match Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        unit_path,
        "org.freedesktop.systemd1.Unit",
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                error = %err,
                "failed to create systemd unit proxy for timer"
            );
            return TimerDetails::default();
        }
    };

    let timer_proxy = match Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        unit_path,
        "org.freedesktop.systemd1.Timer",
    )
    .await
    {
        Ok(proxy) => Some(proxy),
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                error = %err,
                "failed to create systemd timer proxy"
            );
            None
        }
    };

    let unit_file_state = read_optional_string_property(
        &unit_proxy,
        "UnitFileState",
        "timer unit_file_state",
        unit_path,
    )
    .await;

    let trigger_unit = read_optional_object_path_list_property(
        &unit_proxy,
        "Triggers",
        "timer triggers",
        unit_path,
    )
    .await
    .and_then(|paths| {
        paths
            .iter()
            .find_map(|path| path_to_name.get(path.as_str()).cloned())
    });

    let next_run_utc = if let Some(timer_proxy) = timer_proxy.as_ref() {
        read_optional_u64_property(
            timer_proxy,
            "NextElapseUSecRealtime",
            "timer next run",
            unit_path,
        )
        .await
        .and_then(format_systemd_timestamp_usec)
    } else {
        None
    };

    let last_run_utc = if let Some(timer_proxy) = timer_proxy.as_ref() {
        read_optional_u64_property(timer_proxy, "LastTriggerUSec", "timer last run", unit_path)
            .await
            .and_then(format_systemd_timestamp_usec)
    } else {
        None
    };

    let persistent = if let Some(timer_proxy) = timer_proxy.as_ref() {
        read_optional_bool_property(timer_proxy, "Persistent", "timer persistence", unit_path).await
    } else {
        None
    };

    let result = if let Some(timer_proxy) = timer_proxy.as_ref() {
        read_optional_string_property(timer_proxy, "Result", "timer result", unit_path).await
    } else {
        None
    };

    TimerDetails {
        unit_file_state,
        next_run_utc,
        last_run_utc,
        trigger_unit,
        persistent,
        result,
    }
}

/// Reads an optional string property from a D-Bus proxy.
///
/// On read failure this logs and returns `None` rather than propagating an error.
async fn read_optional_string_property(
    proxy: &Proxy<'_>,
    property_name: &str,
    field_name: &str,
    unit_path: &OwnedObjectPath,
) -> Option<String> {
    match proxy.get_property::<String>(property_name).await {
        Ok(value) => {
            if value.trim().is_empty() {
                None
            } else {
                Some(value)
            }
        }
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                property = %property_name,
                field = %field_name,
                error = %err,
                "failed to read timer property"
            );
            None
        }
    }
}

/// Reads an optional `u64` property from a D-Bus proxy.
///
/// On read failure this logs and returns `None` rather than propagating an error.
async fn read_optional_u64_property(
    proxy: &Proxy<'_>,
    property_name: &str,
    field_name: &str,
    unit_path: &OwnedObjectPath,
) -> Option<u64> {
    match proxy.get_property::<u64>(property_name).await {
        Ok(value) => Some(value),
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                property = %property_name,
                field = %field_name,
                error = %err,
                "failed to read timer property"
            );
            None
        }
    }
}

/// Reads an optional boolean property from a D-Bus proxy.
///
/// On read failure this logs and returns `None` rather than propagating an error.
async fn read_optional_bool_property(
    proxy: &Proxy<'_>,
    property_name: &str,
    field_name: &str,
    unit_path: &OwnedObjectPath,
) -> Option<bool> {
    match proxy.get_property::<bool>(property_name).await {
        Ok(value) => Some(value),
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                property = %property_name,
                field = %field_name,
                error = %err,
                "failed to read timer property"
            );
            None
        }
    }
}

/// Reads an optional list of object-path properties from a D-Bus proxy.
///
/// On read failure this logs and returns `None` rather than propagating an error.
async fn read_optional_object_path_list_property(
    proxy: &Proxy<'_>,
    property_name: &str,
    field_name: &str,
    unit_path: &OwnedObjectPath,
) -> Option<Vec<OwnedObjectPath>> {
    match proxy
        .get_property::<Vec<OwnedObjectPath>>(property_name)
        .await
    {
        Ok(value) => Some(value),
        Err(err) => {
            warn!(
                unit_path = %unit_path.as_str(),
                property = %property_name,
                field = %field_name,
                error = %err,
                "failed to read timer property"
            );
            None
        }
    }
}

/// Reads a D-Bus string property and maps blank strings to `None`.
async fn try_get_string_property(
    proxy: &Proxy<'_>,
    property_name: &str,
) -> Result<Option<String>, AppError> {
    proxy
        .get_property::<String>(property_name)
        .await
        .map(|value| {
            if value.trim().is_empty() {
                None
            } else {
                Some(value)
            }
        })
        .map_err(|err| {
            AppError::internal(format!(
                "failed to read systemd property {property_name}: {err}"
            ))
        })
}

/// Reads a D-Bus `u64` property value.
async fn try_get_u64_property(
    proxy: &Proxy<'_>,
    property_name: &str,
) -> Result<Option<u64>, AppError> {
    proxy
        .get_property::<u64>(property_name)
        .await
        .map(Some)
        .map_err(|err| {
            AppError::internal(format!(
                "failed to read systemd property {property_name}: {err}"
            ))
        })
}

/// Reads a D-Bus `u32` property value.
async fn try_get_u32_property(
    proxy: &Proxy<'_>,
    property_name: &str,
) -> Result<Option<u32>, AppError> {
    proxy
        .get_property::<u32>(property_name)
        .await
        .map(Some)
        .map_err(|err| {
            AppError::internal(format!(
                "failed to read systemd property {property_name}: {err}"
            ))
        })
}

/// Converts systemd microsecond timestamps to RFC3339 UTC strings.
///
/// Zero timestamps are treated as unknown and returned as `None`.
fn format_systemd_timestamp_usec(timestamp_usec: u64) -> Option<String> {
    if timestamp_usec == 0 {
        return None;
    }

    i64::try_from(timestamp_usec)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_micros)
        .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Millis, true))
}

#[derive(Debug)]
enum GrepMatcher {
    Substring(String),
    Regex(Regex),
}

/// Builds substring or regex matcher from optional grep expression.
fn build_grep_matcher(grep: Option<&str>) -> Result<Option<GrepMatcher>, AppError> {
    let Some(grep) = grep else {
        return Ok(None);
    };

    let trimmed = grep.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    if trimmed.len() >= 2 && trimmed.starts_with('/') && trimmed.ends_with('/') {
        let pattern = &trimmed[1..trimmed.len() - 1];
        let regex = Regex::new(pattern)
            .map_err(|_| AppError::bad_request("invalid_grep", "grep regex pattern is invalid"))?;
        return Ok(Some(GrepMatcher::Regex(regex)));
    }

    Ok(Some(GrepMatcher::Substring(trimmed.to_string())))
}

/// Evaluates whether a message matches the optional grep matcher.
fn matches_grep(matcher: &Option<GrepMatcher>, message: &str) -> bool {
    let Some(matcher) = matcher else {
        return true;
    };

    match matcher {
        GrepMatcher::Substring(value) => message.contains(value),
        GrepMatcher::Regex(regex) => regex.is_match(message),
    }
}

/// Sanitizes log message content for safe structured output.
///
/// Trims whitespace and replaces disallowed control characters with spaces.
fn sanitize_log_message(message: Option<String>) -> Option<String> {
    message.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return None;
        }

        let sanitized: String = trimmed
            .chars()
            .map(|character| {
                if character.is_control()
                    && character != '\n'
                    && character != '\r'
                    && character != '\t'
                {
                    ' '
                } else {
                    character
                }
            })
            .collect();

        let sanitized_trimmed = sanitized.trim();
        if sanitized_trimmed.is_empty() {
            None
        } else {
            Some(sanitized_trimmed.to_string())
        }
    })
}

/// Abstracts the three cursor operations needed for exact continuation validation.
///
/// The production implementation delegates to `systemd::Journal`; tests use a
/// deterministic fake because journal availability is host-dependent.
trait JournalCursorNavigation {
    /// Seeks to the position associated with an opaque journal cursor.
    fn seek_to_cursor(&mut self, cursor: &str) -> std::io::Result<()>;

    /// Selects the entry at or nearest after the seek position.
    fn select_sought_entry(&mut self) -> std::io::Result<u64>;

    /// Tests whether the selected entry is the exact requested cursor.
    fn selected_entry_matches(&self, cursor: &str) -> std::io::Result<bool>;
}

impl JournalCursorNavigation for systemd::Journal {
    /// Delegates cursor seeking to libsystemd.
    fn seek_to_cursor(&mut self, cursor: &str) -> std::io::Result<()> {
        Ok(self.seek_cursor(cursor)?)
    }

    /// Advances once so libsystemd selects the sought cursor entry.
    fn select_sought_entry(&mut self) -> std::io::Result<u64> {
        Ok(self.next()?)
    }

    /// Uses libsystemd cursor comparison because cursor strings are opaque.
    fn selected_entry_matches(&self, cursor: &str) -> std::io::Result<bool> {
        Ok(self.test_cursor(cursor)?)
    }
}

/// Returns one denial for missing or unauthorized account/unit pairs.
fn unit_access_denied() -> AppError {
    AppError::forbidden(
        "unit_access_denied",
        "The requested unit permission is required",
    )
}

/// Denies manager health when the manager-level read grant is missing.
fn health_denied() -> AppError {
    AppError::forbidden(
        "manager_access_denied",
        "Manager read permission is required",
    )
}

/// Denies unit control unless the policy explicitly grants it.
fn manage_denied() -> AppError {
    AppError::forbidden("unit_manage_denied", "An explicit manage grant is required")
}

/// Creates the stable validation error for unusable journal cursors.
fn invalid_cursor_error() -> AppError {
    AppError::bad_request("invalid_cursor", "journal cursor is invalid or expired")
}

/// Selects and verifies the exact cursor entry before exclusive continuation.
///
/// `seek_cursor` may succeed by choosing a nearby entry when its target has
/// expired. Advancing once and testing the opaque cursor rejects that fallback.
/// The caller then performs its normal next/previous iteration, which excludes
/// the verified cursor entry from the returned page.
fn position_at_exact_cursor<J: JournalCursorNavigation>(
    reader: &mut J,
    cursor: &str,
) -> Result<(), AppError> {
    reader
        .seek_to_cursor(cursor)
        .map_err(|_| invalid_cursor_error())?;
    let advanced = reader
        .select_sought_entry()
        .map_err(|_| invalid_cursor_error())?;
    if advanced == 0 {
        return Err(invalid_cursor_error());
    }

    let exact = reader
        .selected_entry_matches(cursor)
        .map_err(|_| invalid_cursor_error())?;
    if !exact {
        return Err(invalid_cursor_error());
    }

    Ok(())
}

// A missing owner denotes a system unit. User unit identities are keyed by trusted owner UID.
type JournalTargets = HashMap<Option<String>, HashSet<String>>;

/// Resolves the local owner UID for journal matching without contacting the account bus.
async fn resolve_journal_uid(account: &str) -> Result<String, AppError> {
    user_manager::lookup_local_uid(account.to_owned())
        .await
        .map(|uid| uid.to_string())
        .map_err(|error| {
            warn!(account, %error, "journal owner lookup failed");
            user_manager::unavailable()
        })
}

/// Selects exact log grants for this manager and an optional requested unit.
fn journal_units(manager: &ManagerPolicy, unit: Option<&str>) -> HashSet<String> {
    manager
        .units_with(Permission::Logs)
        .filter(|name| unit.is_none_or(|unit| *name == unit))
        .map(str::to_owned)
        .collect()
}

/// Keeps low-level match failures out of client responses.
fn journal_filter_error(error: systemd::Error) -> AppError {
    AppError::internal(format!("failed to install journal policy filter: {error}"))
}

/// Excludes system units that enclose entire user managers. Origin fields can
/// be missing on individual records, so these wrapper units cannot grant log access.
fn user_manager_wrapper(unit: &str) -> bool {
    unit.starts_with("user@") && unit.ends_with(".service")
}

/// Resolves an authorized journal unit using trusted origin fields.
fn authorized_journal_unit(
    targets: &JournalTargets,
    owner: Option<String>,
    user_unit: Option<String>,
    system_unit: Option<String>,
) -> Option<String> {
    let candidate = match (&owner, user_unit) {
        (Some(_), Some(unit)) => unit,
        (None, None) => system_unit.filter(|unit| !user_manager_wrapper(unit))?,
        _ => return None,
    };
    targets
        .get(&owner)
        .is_some_and(|units| units.contains(&candidate))
        .then_some(candidate)
}

/// Reads the trusted origin fields used by the policy, including for cursor validation.
fn current_authorized_journal_unit(
    reader: &mut systemd::Journal,
    targets: &JournalTargets,
) -> Result<Option<String>, AppError> {
    Ok(authorized_journal_unit(
        targets,
        read_journal_field(reader, "_SYSTEMD_OWNER_UID")?,
        read_journal_field(reader, "_SYSTEMD_USER_UNIT")?,
        read_journal_field(reader, "_SYSTEMD_UNIT")?,
    ))
}

/// Reads entries and scan counts. In policy mode only authorized journal records contribute.
fn read_journal_logs(
    query: &LogQuery,
    targets: Option<&JournalTargets>,
) -> Result<LogQueryResult, AppError> {
    let mut open_options = journal::OpenOptions::default();
    match (targets, query.scope) {
        (Some(_), _) => {
            open_options.local_only(true);
        }
        (None, UnitScope::System) => {
            open_options.system(true);
        }
        (None, UnitScope::User) => {
            open_options.current_user(true);
        }
        (None, UnitScope::All) => {}
    }
    let mut reader = open_options
        .open()
        .map_err(|err| AppError::internal(format!("failed to open journald reader: {err}")))?;

    if let Some(targets) = targets {
        // libsystemd ORs repeated values of the same field and ANDs different
        // fields. Each group matches one owner and any of its permitted units.
        for (index, (owner, units)) in targets.iter().enumerate() {
            if index > 0 {
                reader.match_or().map_err(journal_filter_error)?;
            }
            let unit_field = if let Some(owner) = owner {
                reader
                    .match_add("_SYSTEMD_OWNER_UID", owner.as_str())
                    .map_err(journal_filter_error)?;
                "_SYSTEMD_USER_UNIT"
            } else {
                "_SYSTEMD_UNIT"
            };
            for unit in units {
                reader
                    .match_add(unit_field, unit.as_str())
                    .map_err(journal_filter_error)?;
            }
        }
    }

    let grep_matcher = build_grep_matcher(query.grep.as_deref())?;

    let Some(start_utc) = query.start_utc else {
        return Err(AppError::bad_request(
            "missing_time_range",
            "start_utc and end_utc are required",
        ));
    };
    let Some(end_utc) = query.end_utc else {
        return Err(AppError::bad_request(
            "missing_time_range",
            "start_utc and end_utc are required",
        ));
    };

    if let Some(cursor) = query.cursor.as_deref() {
        position_at_exact_cursor(&mut reader, cursor)?;
        if let Some(targets) = targets
            && current_authorized_journal_unit(&mut reader, targets)?.is_none()
        {
            return Err(invalid_cursor_error());
        }
    } else {
        match query.order {
            LogOrder::Desc => {
                let end_unix_usec = end_utc.timestamp_micros();
                if let Ok(end_unix_usec) = u64::try_from(end_unix_usec) {
                    reader.seek_realtime_usec(end_unix_usec).map_err(|err| {
                        AppError::internal(format!("failed to seek journald end timestamp: {err}"))
                    })?;
                } else {
                    reader.seek_tail().map_err(|err| {
                        AppError::internal(format!("failed to seek journald tail: {err}"))
                    })?;
                }
            }
            LogOrder::Asc => {
                let start_unix_usec = start_utc.timestamp_micros();
                if let Ok(start_unix_usec) = u64::try_from(start_unix_usec) {
                    reader.seek_realtime_usec(start_unix_usec).map_err(|err| {
                        AppError::internal(format!(
                            "failed to seek journald start timestamp: {err}"
                        ))
                    })?;
                } else {
                    reader.seek_head().map_err(|err| {
                        AppError::internal(format!("failed to seek journald head: {err}"))
                    })?;
                }
            }
        }
    }

    let threshold = query
        .priority
        .as_deref()
        .and_then(|value| value.parse::<u8>().ok());
    let start_unix_usec = start_utc.timestamp_micros();
    let end_unix_usec = end_utc.timestamp_micros();

    let mut entries = Vec::new();
    let mut total_scanned = 0usize;

    loop {
        if entries.len() > query.limit {
            break;
        }

        let advanced = match query.order {
            LogOrder::Desc => reader.previous(),
            LogOrder::Asc => reader.next(),
        }
        .map_err(|err| AppError::internal(format!("failed to read journald entry: {err}")))?;

        if advanced == 0 {
            break;
        }
        if targets.is_none() {
            total_scanned += 1;
        }

        let timestamp_unix_usec_u64 = reader.timestamp_usec().map_err(|err| {
            AppError::internal(format!("failed to read journald timestamp: {err}"))
        })?;
        let Ok(timestamp_unix_usec) = i64::try_from(timestamp_unix_usec_u64) else {
            continue;
        };

        if timestamp_unix_usec < start_unix_usec {
            if query.order == LogOrder::Desc {
                break;
            }
            continue;
        }

        if timestamp_unix_usec > end_unix_usec {
            if query.order == LogOrder::Asc {
                break;
            }
            continue;
        }

        let unit = if let Some(targets) = targets {
            let Some(unit) = current_authorized_journal_unit(&mut reader, targets)? else {
                continue;
            };
            total_scanned += 1;
            Some(unit)
        } else {
            let system_unit = read_journal_field(&mut reader, "_SYSTEMD_UNIT")?;
            let user_unit = read_journal_field(&mut reader, "_SYSTEMD_USER_UNIT")?;
            select_unit_for_scope(query.scope, system_unit, user_unit)
        };

        if let Some(unit_filter) = query.unit.as_deref()
            && unit
                .as_deref()
                .map(|entry_unit| !entry_unit.eq_ignore_ascii_case(unit_filter))
                .unwrap_or(true)
        {
            continue;
        }

        if let Some(unit) = unit.as_deref()
            && query
                .exclude_units
                .iter()
                .any(|excluded| excluded.eq_ignore_ascii_case(unit))
        {
            continue;
        }

        let Some(timestamp) = DateTime::<Utc>::from_timestamp_micros(timestamp_unix_usec) else {
            continue;
        };

        let priority =
            read_journal_field(&mut reader, "PRIORITY")?.and_then(|value| value.parse::<u8>().ok());

        if let Some(max_priority) = threshold {
            match priority {
                Some(entry_priority) if entry_priority <= max_priority => {}
                _ => continue,
            }
        }

        let timestamp_utc = timestamp.to_rfc3339_opts(SecondsFormat::Millis, true);
        let hostname = read_journal_field(&mut reader, "_HOSTNAME")?;
        let pid =
            read_journal_field(&mut reader, "_PID")?.and_then(|value| value.parse::<i32>().ok());
        let message = sanitize_log_message(read_journal_field(&mut reader, "MESSAGE")?);
        if let Some(message) = message.as_deref() {
            if !matches_grep(&grep_matcher, message) {
                continue;
            }
        } else if query.grep.is_some() {
            continue;
        }
        let cursor = reader.cursor().ok();

        entries.push(JournalLogEntry {
            timestamp_utc,
            unit,
            priority: priority.map(|value| value.to_string()),
            hostname,
            pid,
            message,
            cursor,
        });
    }

    let has_more = entries.len() > query.limit;
    entries.truncate(query.limit);

    Ok(LogQueryResult {
        entries,
        total_scanned: Some(total_scanned),
        has_more,
    })
}

/// Returns a stable transition kind for a canonical systemd journal message ID.
fn transition_kind(message_id: &str) -> Option<&'static str> {
    UNIT_TRANSITION_MESSAGE_IDS
        .iter()
        .find_map(|(candidate, kind)| (*candidate == message_id).then_some(*kind))
}

/// Classifies direct Requires/Wants rows that are failed, missing, or unloaded.
fn classify_failed_dependencies(
    requires: Vec<String>,
    wants: Vec<String>,
    rows: &[RawUnit],
) -> Vec<FailedDependency> {
    let by_name = rows
        .iter()
        .map(|row| (row.name.as_str(), row))
        .collect::<HashMap<_, _>>();
    let mut output = Vec::new();
    for (relationship, dependencies) in [("requires", requires), ("wants", wants)] {
        for name in dependencies {
            let dependency = by_name.get(name.as_str()).copied();
            let failed = dependency
                .map(|row| {
                    row.active_state.eq_ignore_ascii_case("failed")
                        || !row.load_state.eq_ignore_ascii_case("loaded")
                })
                .unwrap_or(true);
            if failed {
                output.push(FailedDependency {
                    unit: name,
                    relationship: relationship.to_string(),
                    load_state: dependency
                        .map(|row| row.load_state.clone())
                        .unwrap_or_else(|| "not-found".to_string()),
                    active_state: dependency
                        .map(|row| row.active_state.clone())
                        .unwrap_or_else(|| "inactive".to_string()),
                    sub_state: dependency
                        .map(|row| row.sub_state.clone())
                        .unwrap_or_else(|| "dead".to_string()),
                    result: None,
                });
            }
        }
    }
    output.sort_by(|left, right| {
        left.unit
            .cmp(&right.unit)
            .then_with(|| left.relationship.cmp(&right.relationship))
    });
    output
        .dedup_by(|left, right| left.unit == right.unit && left.relationship == right.relationship);
    output
}

/// Reads direct dependency properties and current rows for one concrete unit.
async fn read_failed_dependencies(
    connection: &Connection,
    unit_path: &OwnedObjectPath,
    scope: UnitScope,
) -> Result<Vec<FailedDependency>, AppError> {
    let proxy = Proxy::new(
        connection,
        "org.freedesktop.systemd1",
        unit_path,
        "org.freedesktop.systemd1.Unit",
    )
    .await
    .map_err(|err| AppError::internal(format!("failed to create unit dependency proxy: {err}")))?;
    let requires = proxy
        .get_property::<Vec<String>>("Requires")
        .await
        .unwrap_or_default();
    let wants = proxy
        .get_property::<Vec<String>>("Wants")
        .await
        .unwrap_or_default();
    let rows = list_units_rows(connection, scope)
        .await?
        .into_iter()
        .map(
            |(name, description, load_state, active_state, sub_state, _, unit_path, _, _, _)| {
                RawUnit {
                    name,
                    description,
                    load_state,
                    active_state,
                    sub_state,
                    unit_path,
                }
            },
        )
        .collect::<Vec<_>>();
    let mut dependencies = classify_failed_dependencies(requires, wants, &rows);
    for dependency in &mut dependencies {
        if dependency.unit.ends_with(".service")
            && let Some(row) = rows.iter().find(|row| row.name == dependency.unit)
        {
            dependency.result = fetch_service_details(connection, &row.unit_path)
                .await
                .ok()
                .and_then(|details| details.result);
        }
    }
    Ok(dependencies)
}

/// Reads canonical systemd transition entries newest-first with a hard scan bound.
fn read_unit_transitions(
    unit: &str,
    scope: UnitScope,
    limit: usize,
) -> Result<Vec<UnitTransition>, AppError> {
    let mut options = journal::OpenOptions::default();
    match scope {
        UnitScope::System => {
            options.system(true);
        }
        UnitScope::User => {
            options.current_user(true);
        }
        UnitScope::All => {
            return Err(AppError::bad_request(
                "invalid_scope",
                "transition lookup requires a concrete scope",
            ));
        }
    }
    let mut reader = options
        .open()
        .map_err(|err| AppError::internal(format!("failed to open transition journal: {err}")))?;
    reader.seek_tail().map_err(|err| {
        AppError::internal(format!("failed to seek transition journal tail: {err}"))
    })?;
    let mut transitions = Vec::new();
    for _ in 0..MAX_TRANSITION_SCAN {
        if transitions.len() >= limit {
            break;
        }
        if reader.previous().map_err(|err| {
            AppError::internal(format!("failed to read transition journal: {err}"))
        })? == 0
        {
            break;
        }
        let Some(message_id) = read_journal_field(&mut reader, "MESSAGE_ID")? else {
            continue;
        };
        let Some(kind) = transition_kind(&message_id) else {
            continue;
        };
        let entry_unit = read_journal_field(&mut reader, "UNIT")?
            .or(read_journal_field(&mut reader, "USER_UNIT")?);
        if entry_unit.as_deref() != Some(unit) {
            continue;
        }
        let timestamp_usec = reader.timestamp_usec().map_err(|err| {
            AppError::internal(format!("failed to read transition timestamp: {err}"))
        })?;
        let Some(timestamp) = i64::try_from(timestamp_usec)
            .ok()
            .and_then(DateTime::<Utc>::from_timestamp_micros)
        else {
            continue;
        };
        transitions.push(UnitTransition {
            timestamp_utc: timestamp.to_rfc3339_opts(SecondsFormat::Millis, true),
            kind: kind.to_string(),
            message: sanitize_log_message(read_journal_field(&mut reader, "MESSAGE")?),
            cursor: reader.cursor().ok(),
        });
    }
    Ok(transitions)
}
/// Selects the output unit field according to the requested journal scope.
fn select_unit_for_scope(
    scope: UnitScope,
    system_unit: Option<String>,
    user_unit: Option<String>,
) -> Option<String> {
    match scope {
        UnitScope::System => system_unit,
        UnitScope::User => user_unit,
        UnitScope::All => system_unit.or(user_unit),
    }
}

/// Reads and decodes a single journald field from the current reader cursor.
///
/// Uses lossy UTF-8 decoding so invalid sequences do not drop field availability.
fn read_journal_field(
    reader: &mut systemd::Journal,
    field: &str,
) -> Result<Option<String>, AppError> {
    let data = reader.get_data(field).map_err(|err| {
        AppError::internal(format!("failed to read journald field {field}: {err}"))
    })?;

    let Some(data) = data else {
        return Ok(None);
    };

    let Some(value) = data.value() else {
        return Ok(None);
    };

    // Use a lossy UTF-8 conversion so non-UTF8 bytes don't cause the field
    // to be dropped. This preserves the presence of the field while replacing
    // invalid sequences with the Unicode replacement character.
    Ok(Some(String::from_utf8_lossy(value).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::{
        JournalCursorNavigation, JournalLogEntry, RawUnit, UnitScope, UnitStatus,
        classify_failed_dependencies, combine_scope_rows_by_key, map_and_sort_service_units,
        map_and_sort_timer_units, position_at_exact_cursor, transition_kind,
    };
    use crate::errors::AppError;
    use zbus::OwnedObjectPath;

    struct MockCursorNavigation {
        selected: u64,
        exact: bool,
    }

    impl JournalCursorNavigation for MockCursorNavigation {
        /// Accepts every synthetic cursor seek.
        fn seek_to_cursor(&mut self, _cursor: &str) -> std::io::Result<()> {
            Ok(())
        }

        /// Returns the configured selection count.
        fn select_sought_entry(&mut self) -> std::io::Result<u64> {
            Ok(self.selected)
        }

        /// Returns whether the synthetic selected entry exactly matched.
        fn selected_entry_matches(&self, _cursor: &str) -> std::io::Result<bool> {
            Ok(self.exact)
        }
    }

    /// Accepts a cursor only after the selected entry compares exactly.
    #[test]
    fn exact_cursor_position_is_accepted() {
        let mut journal = MockCursorNavigation {
            selected: 1,
            exact: true,
        };

        position_at_exact_cursor(&mut journal, "s=exact;i=1")
            .expect("exact cursor should be accepted");
    }

    /// Rejects libsystemd nearest-entry fallback for an expired cursor.
    #[test]
    fn nearest_entry_cursor_position_is_rejected() {
        let mut journal = MockCursorNavigation {
            selected: 1,
            exact: false,
        };

        let error = position_at_exact_cursor(&mut journal, "s=expired;i=1")
            .expect_err("nearest entry must not satisfy an expired cursor");
        assert!(matches!(
            error,
            AppError::BadRequest {
                code: "invalid_cursor",
                ..
            }
        ));
    }

    #[test]
    fn filters_non_service_and_sorts() {
        let mapped = map_and_sort_service_units(
            vec![
                RawUnit {
                    name: "z.service".to_string(),
                    description: "".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "active".to_string(),
                    sub_state: "running".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/z_2eservice",
                    )
                    .expect("valid object path"),
                },
                RawUnit {
                    name: "a.socket".to_string(),
                    description: "Socket".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "active".to_string(),
                    sub_state: "running".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/a_2esocket",
                    )
                    .expect("valid object path"),
                },
                RawUnit {
                    name: "a.service".to_string(),
                    description: "Alpha".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "failed".to_string(),
                    sub_state: "failed".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/a_2eservice",
                    )
                    .expect("valid object path"),
                },
            ],
            UnitScope::System,
        );

        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].unit, "a.service");
        assert_eq!(mapped[0].scope, "system");
        assert_eq!(mapped[0].description, "Alpha");
        assert_eq!(mapped[0].load_state, "loaded");
        assert_eq!(mapped[0].active_state, "failed");
        assert_eq!(mapped[0].sub_state, "failed");
        assert_eq!(mapped[1].unit, "z.service");
        assert_eq!(mapped[1].description, "");
    }

    #[test]
    fn filters_non_timer_and_sorts() {
        let mapped = map_and_sort_timer_units(
            vec![
                RawUnit {
                    name: "z.timer".to_string(),
                    description: "".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "active".to_string(),
                    sub_state: "waiting".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/z_2etimer",
                    )
                    .expect("valid object path"),
                },
                RawUnit {
                    name: "a.service".to_string(),
                    description: "Service".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "active".to_string(),
                    sub_state: "running".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/a_2eservice",
                    )
                    .expect("valid object path"),
                },
                RawUnit {
                    name: "a.timer".to_string(),
                    description: "Alpha timer".to_string(),
                    load_state: "loaded".to_string(),
                    active_state: "failed".to_string(),
                    sub_state: "failed".to_string(),
                    unit_path: OwnedObjectPath::try_from(
                        "/org/freedesktop/systemd1/unit/a_2etimer",
                    )
                    .expect("valid object path"),
                },
            ],
            UnitScope::System,
        );

        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped[0].unit, "a.timer");
        assert_eq!(mapped[0].scope, "system");
        assert_eq!(mapped[1].unit, "z.timer");
    }

    #[test]
    fn journal_log_entry_keeps_expected_shape() {
        let sample = JournalLogEntry {
            timestamp_utc: "2025-01-01T00:00:00.000Z".to_string(),
            unit: Some("ssh.service".to_string()),
            priority: Some("6".to_string()),
            hostname: Some("host-a".to_string()),
            pid: Some(1234),
            message: Some("Started OpenSSH server".to_string()),
            cursor: Some("s=abc;i=12".to_string()),
        };

        assert_eq!(sample.unit.as_deref(), Some("ssh.service"));
        assert_eq!(sample.priority.as_deref(), Some("6"));
    }

    #[test]
    fn combine_scope_rows_both_empty_success_returns_empty() {
        let combined = combine_scope_rows_by_key(
            Ok(Vec::<UnitStatus>::new()),
            Ok(Vec::<UnitStatus>::new()),
            "service units",
            |unit| unit.unit.as_str(),
        )
        .expect("empty successful scopes should remain successful");

        assert!(combined.is_empty());
    }

    #[test]
    fn combine_scope_rows_both_fail_returns_error() {
        let combined = combine_scope_rows_by_key(
            Err(AppError::internal("system failed")),
            Err(AppError::internal("user failed")),
            "service units",
            |unit: &UnitStatus| unit.unit.as_str(),
        );

        assert!(matches!(combined, Err(AppError::Internal { .. })));
    }

    #[test]
    fn combine_scope_rows_partial_failure_returns_successful_side() {
        let combined = combine_scope_rows_by_key(
            Err(AppError::internal("system failed")),
            Ok(vec![UnitStatus {
                account: None,
                scope: "user".to_string(),
                unit: "user-a.service".to_string(),
                description: "".to_string(),
                load_state: "loaded".to_string(),
                active_state: "active".to_string(),
                sub_state: "running".to_string(),
                unit_file_state: None,
                since_utc: None,
                main_pid: None,
                exec_main_status: None,
                result: None,
            }]),
            "service units",
            |unit| unit.unit.as_str(),
        )
        .expect("partial failure should return successful side");

        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].unit, "user-a.service");
    }

    #[test]
    fn combine_scope_rows_preserves_same_unit_name_across_scopes() {
        let row = |scope: &str| UnitStatus {
            account: None,
            scope: scope.to_string(),
            unit: "shared.service".to_string(),
            description: "".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "running".to_string(),
            unit_file_state: None,
            since_utc: None,
            main_pid: None,
            exec_main_status: None,
            result: None,
        };

        let combined = combine_scope_rows_by_key(
            Ok(vec![row("system")]),
            Ok(vec![row("user")]),
            "service units",
            |unit| unit.unit.as_str(),
        )
        .expect("same-name units should be preserved");

        assert_eq!(combined.len(), 2);
        assert_eq!(combined[0].scope, "system");
        assert_eq!(combined[1].scope, "user");
    }

    #[test]
    fn maps_all_canonical_unit_transition_message_ids() {
        let expected = [
            ("7d4958e842da4a758f6c1cdc7b36dcc5", "starting"),
            ("39f53479d3a045ac8e11786248231fbf", "started"),
            ("de5b426a63be47a7b6ac3eaac82e2f6f", "stopping"),
            ("9d1aaa27d60140bd96365438aad20286", "stopped"),
            ("be02cf6855d2428ba40df7e9d022f03d", "failed"),
            ("d34d037fff1847e6ae669a370e694725", "reloading"),
            ("7b05ebc668384222baa8881179cfda54", "reloaded"),
        ];
        for (message_id, kind) in expected {
            assert_eq!(transition_kind(message_id), Some(kind));
        }
        assert_eq!(transition_kind("00000000000000000000000000000000"), None);
    }

    #[test]
    fn classifies_only_direct_failed_missing_and_unloaded_dependencies() {
        let row = |name: &str, load_state: &str, active_state: &str| RawUnit {
            name: name.to_string(),
            description: String::new(),
            load_state: load_state.to_string(),
            active_state: active_state.to_string(),
            sub_state: if active_state == "failed" {
                "failed"
            } else {
                "running"
            }
            .to_string(),
            unit_path: OwnedObjectPath::try_from(format!(
                "/org/freedesktop/systemd1/unit/{}",
                name.replace(['.', '-'], "_")
            ))
            .expect("valid test object path"),
        };
        let rows = vec![
            row("healthy.service", "loaded", "active"),
            row("failed.service", "loaded", "failed"),
            row("unloaded.target", "not-found", "inactive"),
        ];

        let dependencies = classify_failed_dependencies(
            vec![
                "healthy.service".to_string(),
                "failed.service".to_string(),
                "missing.service".to_string(),
            ],
            vec!["unloaded.target".to_string()],
            &rows,
        );

        assert_eq!(dependencies.len(), 3);
        assert!(
            dependencies
                .iter()
                .any(|item| item.unit == "failed.service" && item.relationship == "requires")
        );
        assert!(
            dependencies
                .iter()
                .any(|item| item.unit == "missing.service" && item.load_state == "not-found")
        );
        assert!(
            dependencies
                .iter()
                .any(|item| item.unit == "unloaded.target" && item.relationship == "wants")
        );
        assert!(
            !dependencies
                .iter()
                .any(|item| item.unit == "healthy.service")
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    /// Requires trusted origin and exact case for either kind of unit.
    #[test]
    fn journal_origin_does_not_inherit_wrapper_or_other_account_grants() {
        let targets = JournalTargets::from([
            (
                None,
                HashSet::from(["example.service".into(), "user@1001.service".into()]),
            ),
            (
                Some("1001".into()),
                HashSet::from(["example.service".into()]),
            ),
        ]);
        for (uid, user, system, expected) in [
            (None, None, "example.service", Some("example.service")),
            (None, None, "user@1001.service", None),
            (
                Some("1001"),
                Some("example.service"),
                "user@1001.service",
                Some("example.service"),
            ),
            (
                Some("1002"),
                Some("example.service"),
                "user@1002.service",
                None,
            ),
            (
                Some("1001"),
                Some("Example.service"),
                "user@1001.service",
                None,
            ),
            (None, Some("example.service"), "user@1001.service", None),
            (Some("1001"), None, "example.service", None),
        ] {
            let matched = authorized_journal_unit(
                &targets,
                uid.map(str::to_owned),
                user.map(str::to_owned),
                Some(system.into()),
            );
            assert_eq!(matched.as_deref(), expected);
        }
    }
}
