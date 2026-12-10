//! Live, uncached queries to an explicitly selected local user session bus.

use std::{future::Future, time::Duration};

use futures_util::{StreamExt, TryStreamExt, stream};
use thiserror::Error;
use zbus::{
    DynamicType, Error, OwnedVariant, Proxy, connection::Builder, proxy::MethodFlags,
    wire::DynamicDeserialize,
};

use super::*;

const DESTINATION: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const TIMER: &str = "org.freedesktop.systemd1.Timer";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IN_FLIGHT_UNITS: usize = 16;

#[derive(Debug, Error)]
pub(super) enum QueryError {
    #[error("local account lookup failed: {0}")]
    Lookup(#[from] std::io::Error),
    #[error("local account lookup task failed: {0}")]
    LookupTask(#[from] tokio::task::JoinError),
    #[error("selected-account D-Bus operation failed: {0}")]
    Dbus(#[from] Error),
    #[error("systemd service unit was not found")]
    UnitNotFound,
}

/// Returns the public error shared by all selected user-manager availability failures.
pub(super) fn unavailable() -> AppError {
    AppError::bad_request(
        "user_scope_unavailable",
        "Requested user scope is unavailable",
    )
}

/// Looks up an allowlisted local account and queries its session bus within one deadline.
pub(super) async fn query<T, F>(
    allowlist: &HashSet<String>,
    account: &str,
    run: impl FnOnce(Connection) -> F,
) -> Result<T, AppError>
where
    F: Future<Output = Result<T, QueryError>>,
{
    query_with(allowlist, account, lookup_local_uid, |address| async move {
        let connection = Builder::address(address.as_str()).build().await?;
        run(connection).await
    })
    .await
}

/// Runs lookup and bus work only for an allowlisted account, keeping diagnostics server-side.
async fn query_with<T, L, LF, R, RF>(
    allowlist: &HashSet<String>,
    account: &str,
    lookup: L,
    run: R,
) -> Result<T, AppError>
where
    L: FnOnce(String) -> LF,
    LF: Future<Output = Result<u32, QueryError>>,
    R: FnOnce(String) -> RF,
    RF: Future<Output = Result<T, QueryError>>,
{
    if !allowlist.contains(account) {
        warn!("user manager account is not allowlisted");
        return Err(unavailable());
    }

    match tokio::time::timeout(QUERY_TIMEOUT, async {
        let uid = lookup(account.to_owned()).await?;
        run(format!("unix:path=/run/user/{uid}/bus")).await
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(QueryError::UnitNotFound)) => Err(AppError::bad_request(
            "unit_not_found",
            "systemd service unit was not found",
        )),
        Ok(Err(error)) => {
            warn!(account, %error, "selected user manager query failed");
            Err(unavailable())
        }
        Err(error) => {
            warn!(account, %error, "selected user manager query timed out");
            Err(unavailable())
        }
    }
}

/// Resolves the exact account name in the local passwd file on a blocking worker.
/// A missing account or invalid UID fails lookup before a connection is attempted.
async fn lookup_local_uid(account: String) -> Result<u32, QueryError> {
    Ok(tokio::task::spawn_blocking(move || {
        let passwd = std::fs::read_to_string("/etc/passwd")?;
        passwd
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| *name == account)
            .ok_or_else(|| std::io::Error::other("account absent from /etc/passwd"))
            .and_then(|(_, fields)| {
                fields
                    .split(':')
                    .nth(1)
                    .and_then(|uid| uid.parse::<u32>().ok())
                    .ok_or_else(|| std::io::Error::other("invalid local account UID"))
            })
    })
    .await??)
}

/// Calls a read-only member with bus activation disabled.
async fn call<B, R>(
    connection: &Connection,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> Result<R, Error>
where
    B: serde::Serialize + DynamicType,
    R: for<'de> DynamicDeserialize<'de>,
{
    let proxy = zbus::proxy::Builder::<Proxy<'_>>::new(connection)
        .destination(DESTINATION)
        .path(path)
        .interface(interface)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    proxy
        .call_with_flags(method, MethodFlags::NO_AUTO_START, body)
        .await?
        .ok_or(Error::InvalidReply)
}

/// Reads a single live property, leaving unknown optional properties and unloaded objects empty.
/// Broker denials, disconnected buses and decoding errors propagate to the query boundary.
async fn property<T>(
    connection: &Connection,
    path: &OwnedObjectPath,
    interface: &str,
    name: &str,
) -> Result<Option<T>, Error>
where
    T: TryFrom<OwnedVariant, Error = Error>,
{
    let result: Result<OwnedVariant, _> = call(
        connection,
        path.as_str(),
        PROPERTIES,
        "Get",
        &(interface, name),
    )
    .await;
    match result {
        Ok(value) => T::try_from(value).map(Some),
        Err(Error::FDO(error))
            if matches!(
                *error,
                zbus::fdo::Error::UnknownProperty(_) | zbus::fdo::Error::UnknownObject(_)
            ) =>
        {
            Ok(None)
        }
        Err(Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Lists the loaded unit rows on this bus, preserving each manager-returned object path.
async fn list_rows(connection: &Connection) -> Result<Vec<RawUnit>, Error> {
    let records: Vec<ListUnitRecord> =
        call(connection, MANAGER_PATH, MANAGER, "ListUnits", &()).await?;
    Ok(records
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
        .collect())
}

/// Enriches a service row with independent optional unit and service properties.
async fn service_status(
    connection: &Connection,
    account: &str,
    raw: RawUnit,
) -> Result<UnitStatus, QueryError> {
    let path = &raw.unit_path;
    Ok(UnitStatus {
        unit_file_state: property(connection, path, UNIT, "UnitFileState").await?,
        since_utc: property(connection, path, UNIT, "ActiveEnterTimestamp")
            .await?
            .and_then(format_systemd_timestamp_usec),
        main_pid: property(connection, path, SERVICE, "MainPID")
            .await?
            .filter(|pid| *pid != 0),
        exec_main_status: property(connection, path, SERVICE, "ExecMainStatus").await?,
        result: property(connection, path, SERVICE, "Result").await?,
        unit: raw.name,
        scope: "user".to_owned(),
        account: Some(account.to_owned()),
        description: raw.description,
        load_state: raw.load_state,
        active_state: raw.active_state,
        sub_state: raw.sub_state,
    })
}

/// Lists live service rows, with bounded parallel enrichment and account identity on every row.
pub(super) async fn list_services(
    connection: &Connection,
    account: &str,
) -> Result<Vec<UnitStatus>, QueryError> {
    let rows = list_rows(connection).await?;
    stream::iter(
        rows.into_iter()
            .filter(|row| row.name.ends_with(".service")),
    )
    .map(|row| service_status(connection, account, row))
    .buffered(MAX_IN_FLIGHT_UNITS)
    .try_collect()
    .await
}

/// Lists live timer rows, including the actual configured trigger when available.
pub(super) async fn list_timers(
    connection: &Connection,
    account: &str,
) -> Result<Vec<TimerStatus>, QueryError> {
    let rows = list_rows(connection).await?;
    stream::iter(rows.into_iter().filter(|row| row.name.ends_with(".timer")))
        .map(|row| async move {
            let path = &row.unit_path;
            Ok(TimerStatus {
                unit_file_state: property(connection, path, UNIT, "UnitFileState").await?,
                next_run_utc: property(connection, path, TIMER, "NextElapseUSecRealtime")
                    .await?
                    .and_then(format_systemd_timestamp_usec),
                last_run_utc: property(connection, path, TIMER, "LastTriggerUSec")
                    .await?
                    .and_then(format_systemd_timestamp_usec),
                trigger_unit: property::<String>(connection, path, TIMER, "Unit")
                    .await?
                    .filter(|name| !name.is_empty()),
                persistent: property(connection, path, TIMER, "Persistent").await?,
                result: property(connection, path, TIMER, "Result").await?,
                unit: row.name,
                scope: "user".to_owned(),
                account: Some(account.to_owned()),
                load_state: row.load_state,
                active_state: row.active_state,
                sub_state: row.sub_state,
            })
        })
        .buffered(MAX_IN_FLIGHT_UNITS)
        .try_collect()
        .await
}

/// Resolves one loaded unit by name and reads its current state without listing the manager.
/// A unit that disappears between lookup and property access is treated as absent.
async fn read_unit(
    connection: &Connection,
    name: String,
    include_description: bool,
) -> Result<Option<RawUnit>, Error> {
    let path = match call(connection, MANAGER_PATH, MANAGER, "GetUnit", &(&name,)).await {
        Ok(path) => path,
        Err(Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.systemd1.NoSuchUnit" =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let (Some(load_state), Some(active_state), Some(sub_state)) = (
        property(connection, &path, UNIT, "LoadState").await?,
        property(connection, &path, UNIT, "ActiveState").await?,
        property(connection, &path, UNIT, "SubState").await?,
    ) else {
        return Ok(None);
    };
    let description = if include_description {
        property(connection, &path, UNIT, "Description")
            .await?
            .unwrap_or_default()
    } else {
        String::new()
    };
    Ok(Some(RawUnit {
        name,
        description,
        load_state,
        active_state,
        sub_state,
        unit_path: path,
    }))
}

/// Inspects one service and its direct dependencies via GetUnit and individual properties.
/// Journal history is unavailable for explicit account selections.
pub(super) async fn unit_status(
    connection: &Connection,
    account: &str,
    name: &str,
) -> Result<serde_json::Value, QueryError> {
    let raw = read_unit(connection, name.to_owned(), true)
        .await?
        .ok_or(QueryError::UnitNotFound)?;
    let path = &raw.unit_path;
    let requires: Vec<String> = property(connection, path, UNIT, "Requires")
        .await?
        .unwrap_or_default();
    let wants: Vec<String> = property(connection, path, UNIT, "Wants")
        .await?
        .unwrap_or_default();
    let names = requires
        .iter()
        .chain(&wants)
        .cloned()
        .collect::<HashSet<_>>();
    let rows: Vec<Option<RawUnit>> = stream::iter(names)
        .map(|name| read_unit(connection, name, false))
        .buffered(MAX_IN_FLIGHT_UNITS)
        .try_collect()
        .await?;
    let rows = rows.into_iter().flatten().collect::<Vec<_>>();
    let mut dependencies = classify_failed_dependencies(requires, wants, &rows);
    for dependency in &mut dependencies {
        if dependency.unit.ends_with(".service")
            && let Some(row) = rows.iter().find(|row| row.name == dependency.unit)
        {
            dependency.result = property(connection, &row.unit_path, SERVICE, "Result").await?;
        }
    }
    let status = service_status(connection, account, raw).await?;
    let mut value = serde_json::to_value(status).expect("unit status serialization");
    value["failed_dependencies"] = serde_json::json!(dependencies);
    value["recent_transitions"] = serde_json::json!([]);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::rpc::app_error_to_json_rpc;

    /// Compares the complete public responses for failures at each availability boundary.
    #[tokio::test]
    async fn availability_failures_are_indistinguishable() {
        let allowlist = HashSet::from(["apps".to_owned()]);
        let denied = query_with::<(), _, _, _, _>(
            &allowlist,
            "unix:path=/run/user/1234/bus",
            |_| async { panic!("deny before account lookup") },
            |_| async { panic!("deny before socket access") },
        )
        .await;
        let lookup = query_with::<(), _, _, _, _>(
            &allowlist,
            "apps",
            |_| async { Err(std::io::Error::other("invalid local account record").into()) },
            |_| async { panic!("failed lookup must prevent socket access") },
        )
        .await;
        let expected = app_error_to_json_rpc(None, unavailable());
        for result in [denied, lookup] {
            assert_eq!(app_error_to_json_rpc(None, result.unwrap_err()), expected);
        }
        let dbus_failures = [
            Error::InputOutput(std::io::Error::new(std::io::ErrorKind::NotFound, "socket").into()),
            Error::InputOutput(
                std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "socket").into(),
            ),
            Error::Handshake("authentication rejected".to_owned()),
            zbus::fdo::Error::AccessDenied("broker policy".to_owned()).into(),
        ];
        for error in dbus_failures {
            let result = query_with::<(), _, _, _, _>(
                &allowlist,
                "apps",
                |_| async { Ok(1234) },
                |address| async move {
                    assert_eq!(address, "unix:path=/run/user/1234/bus");
                    Err(error.into())
                },
            )
            .await;
            assert_eq!(app_error_to_json_rpc(None, result.unwrap_err()), expected);
        }
    }

    /// Routes each exact configured account to the socket derived from its looked-up UID.
    #[tokio::test]
    async fn account_selection_derives_the_address_from_the_local_uid() {
        let allowlist = HashSet::from(["apps".to_owned(), "media".to_owned()]);
        for (account, uid) in [("apps", 1234), ("media", 2345)] {
            let address = query_with(
                &allowlist,
                account,
                |name| async move {
                    assert_eq!(name, account);
                    Ok(uid)
                },
                |address| async { Ok(address) },
            )
            .await
            .unwrap();
            assert_eq!(address, format!("unix:path=/run/user/{uid}/bus"));
        }
    }
}
