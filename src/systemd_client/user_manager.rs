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
    decode_property_reply(result)
}

/// Decodes a property response while accepting both structured and raw D-Bus absence errors.
fn decode_property_reply<T>(result: Result<OwnedVariant, Error>) -> Result<Option<T>, Error>
where
    T: TryFrom<OwnedVariant, Error = Error>,
{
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
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.UnknownProperty"
                    | "org.freedesktop.DBus.Error.UnknownObject"
                    | "org.freedesktop.systemd1.NoSuchUnit"
            ) =>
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

/// Enriches a selected service on the same connection that supplied its object path.
async fn enrich_service(
    connection: &Connection,
    account: &str,
    path: &OwnedObjectPath,
    status: &mut UnitStatus,
) -> Result<(), QueryError> {
    status.account = Some(account.to_owned());
    status.unit_file_state = property(connection, path, UNIT, "UnitFileState").await?;
    status.since_utc = read_timestamp(connection, path, UNIT, "ActiveEnterTimestamp").await?;
    status.main_pid = property(connection, path, SERVICE, "MainPID")
        .await?
        .filter(|pid| *pid != 0);
    status.exec_main_status = property(connection, path, SERVICE, "ExecMainStatus").await?;
    status.result = property(connection, path, SERVICE, "Result").await?;
    Ok(())
}

/// Reads a timestamp property and preserves null for unavailable or zero values.
async fn read_timestamp(
    connection: &Connection,
    path: &OwnedObjectPath,
    interface: &str,
    name: &str,
) -> Result<Option<String>, Error> {
    Ok(property(connection, path, interface, name)
        .await?
        .and_then(format_systemd_timestamp_usec))
}

/// Lists services using only ListUnits fields for selection, then enriches the returned page.
pub(super) async fn list_services(
    connection: &Connection,
    account: &str,
    query: &ServiceListQuery,
) -> Result<Pagination<UnitStatus>, QueryError> {
    let rows = list_rows(connection).await?;
    let paths = rows
        .iter()
        .filter(|row| row.name.ends_with(".service"))
        .map(|row| (row.name.clone(), row.unit_path.clone()))
        .collect::<HashMap<_, _>>();
    let mut page = query.select_page(map_and_sort_service_units(rows, UnitScope::User));
    let paths = &paths;
    page.rows = stream::iter(page.rows)
        .map(|mut row| async move {
            enrich_service(connection, account, &paths[&row.unit], &mut row).await?;
            Ok::<_, QueryError>(row)
        })
        .buffered(MAX_IN_FLIGHT_UNITS)
        .try_collect()
        .await?;
    Ok(page)
}

/// Reads timestamps needed to select timer candidates, then fills output properties for the page.
/// A missing timestamp fetched during selection stays missing for the rest of the request.
pub(super) async fn list_timers(
    connection: &Connection,
    account: &str,
    query: &TimerListQuery,
) -> Result<Pagination<TimerItem>, QueryError> {
    let mut rows = list_rows(connection).await?;
    rows.retain(|row| row.name.ends_with(".timer") && query.matches(&row.name, &row.active_state));
    let paths = rows
        .iter()
        .map(|row| (row.name.clone(), row.unit_path.clone()))
        .collect::<HashMap<_, _>>();
    let paths = &paths;
    let select_by_next = query.overdue_only || query.sort == "next";
    let select_by_last = query.sort == "last";
    let mut candidates = map_and_sort_timer_units(rows, UnitScope::User);
    if select_by_next || select_by_last {
        candidates = stream::iter(candidates)
            .map(|mut row| async move {
                let path = &paths[&row.unit];
                if select_by_next {
                    row.next_run_utc =
                        read_timestamp(connection, path, TIMER, "NextElapseUSecRealtime").await?;
                }
                if select_by_last {
                    row.last_run_utc =
                        read_timestamp(connection, path, TIMER, "LastTriggerUSec").await?;
                }
                Ok::<_, Error>(row)
            })
            .buffered(MAX_IN_FLIGHT_UNITS)
            .try_collect()
            .await?;
    }
    let now = Utc::now();
    let mut page = query.select_page(candidates, now);
    page.rows = stream::iter(page.rows)
        .map(|mut row| async move {
            let path = &paths[&row.unit];
            row.account = Some(account.to_owned());
            row.unit_file_state = property(connection, path, UNIT, "UnitFileState").await?;
            if !select_by_next {
                row.next_run_utc =
                    read_timestamp(connection, path, TIMER, "NextElapseUSecRealtime").await?;
            }
            if !select_by_last {
                row.last_run_utc =
                    read_timestamp(connection, path, TIMER, "LastTriggerUSec").await?;
            }
            row.trigger_unit = property::<String>(connection, path, TIMER, "Unit")
                .await?
                .filter(|name| !name.is_empty());
            if query.include_persistent {
                row.persistent = property(connection, path, TIMER, "Persistent").await?;
            }
            row.result = property(connection, path, TIMER, "Result").await?;
            row.update_schedule(now);
            Ok::<_, Error>(row)
        })
        .buffered(MAX_IN_FLIGHT_UNITS)
        .try_collect()
        .await?;
    Ok(page)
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
    let path = raw.unit_path.clone();
    let mut status = raw.into_service_status(UnitScope::User);
    enrich_service(connection, account, &path, &mut status).await?;
    let mut value = serde_json::to_value(status).expect("unit status serialization");
    value["failed_dependencies"] = serde_json::json!(dependencies);
    value["recent_transitions"] = serde_json::json!([]);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::rpc::app_error_to_json_rpc;

    /// Covers raw MethodError replies independently of zbus's FDO normalization.
    #[test]
    fn raw_property_errors_preserve_optional_metadata_only_for_absence() {
        let request = zbus::Message::method_call(MANAGER_PATH, "Get")
            .build(&())
            .unwrap();
        for (name, optional) in [
            ("org.freedesktop.DBus.Error.UnknownProperty", true),
            ("org.freedesktop.DBus.Error.UnknownObject", true),
            ("org.freedesktop.systemd1.NoSuchUnit", true),
            ("org.freedesktop.DBus.Error.AccessDenied", false),
        ] {
            let reply = zbus::Message::error(&request.header(), name)
                .build(&"fixture")
                .unwrap();
            let error = Error::MethodError(name.try_into().unwrap(), None, reply);
            let result = decode_property_reply::<String>(Err(error));
            if optional {
                assert_eq!(result.unwrap(), None, "{name}");
            } else {
                assert!(
                    matches!(result, Err(Error::MethodError(actual, _, _)) if actual.as_str() == name)
                );
            }
        }
    }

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

#[cfg(test)]
mod listing_tests;
