//! Exercises actual property requests against a synthetic manager over a D-Bus channel.

use std::sync::{Arc, Mutex};

use zbus::{Guid, Variant, connection::socket::Channel};

use super::*;

type PropertyReads = Arc<Mutex<Vec<(String, String)>>>;

/// Runs a manager fixture and records the exact unit paths and properties read by the client.
async fn fake_manager(
    units: &[(&str, &str, u64, u64)],
    property_errors: &'static [(&'static str, &'static str, &'static str)],
) -> (Connection, PropertyReads, tokio::task::JoinHandle<()>) {
    let (client_socket, server_socket) = Channel::pair();
    let guid = Guid::generate();
    let client = Builder::authenticated_socket(client_socket, guid.clone())
        .p2p()
        .build()
        .await
        .unwrap();
    let mut messages = Builder::authenticated_socket(server_socket, guid)
        .p2p()
        .build_message_stream()
        .await
        .unwrap();
    let server = Connection::from(&messages);

    let mut schedules = HashMap::new();
    let records = units
        .iter()
        .enumerate()
        .map(|(index, (unit, state, next, last))| {
            let path = OwnedObjectPath::try_from(format!("{MANAGER_PATH}/unit/{index}")).unwrap();
            schedules.insert(path.as_str().to_owned(), ((*unit).to_owned(), *next, *last));
            (
                (*unit).to_owned(),
                String::new(),
                "loaded".to_owned(),
                (*state).to_owned(),
                "running".to_owned(),
                String::new(),
                path,
                0,
                String::new(),
                OwnedObjectPath::try_from("/").unwrap(),
            )
        })
        .collect::<Vec<ListUnitRecord>>();

    let reads = PropertyReads::default();
    let recorded = reads.clone();
    let task = tokio::spawn(async move {
        while let Some(message) = messages.next().await {
            let message = message.unwrap();
            let header = message.header();
            match header.member().unwrap().as_str() {
                "ListUnits" => server.reply(&header, &records).await.unwrap(),
                "GetUnit" => {
                    let body = message.body();
                    let (requested,): (&str,) = body.deserialize().unwrap();
                    match requested {
                        "primary.service" => {
                            let path = OwnedObjectPath::try_from(format!("{MANAGER_PATH}/unit/0"))
                                .unwrap();
                            server.reply(&header, &path).await.unwrap();
                        }
                        "missing.service" => {
                            server
                                .reply_error(
                                    &header,
                                    "org.freedesktop.systemd1.NoSuchUnit",
                                    &"fixture",
                                )
                                .await
                                .unwrap();
                        }
                        other => panic!("unexpected dependency lookup for {other}"),
                    }
                }
                "LoadUnit" => {
                    assert_eq!(header.interface().unwrap().as_str(), MANAGER);
                    assert_eq!(header.path().unwrap().as_str(), MANAGER_PATH);
                    let body = message.body();
                    let (requested,): (&str,) = body.deserialize().unwrap();
                    assert!(matches!(requested, "approved.service" | "alias.service"));
                    let path = OwnedObjectPath::try_from(format!("{MANAGER_PATH}/unit/0")).unwrap();
                    server.reply(&header, &path).await.unwrap();
                }
                method @ ("Start" | "Stop" | "Restart") => {
                    assert_eq!(header.interface().unwrap().as_str(), UNIT);
                    let path = header.path().unwrap().as_str();
                    let (name, _, _) = &schedules[path];
                    let body = message.body();
                    let (mode,): (&str,) = body.deserialize().unwrap();
                    assert_eq!(mode, "fail");
                    recorded.lock().unwrap().push((name.clone(), method.into()));
                    let job = OwnedObjectPath::try_from(format!("{MANAGER_PATH}/job/42")).unwrap();
                    server.reply(&header, &job).await.unwrap();
                }
                "Get" => {
                    let path = header.path().unwrap().as_str();
                    let body = message.body();
                    let (interface, property): (&str, &str) = body.deserialize().unwrap();
                    assert_eq!(header.destination().unwrap().as_str(), DESTINATION);
                    assert_eq!(header.interface().unwrap().as_str(), PROPERTIES);
                    if path == MANAGER_PATH {
                        assert_eq!((interface, property), (MANAGER, "SystemState"));
                        recorded
                            .lock()
                            .unwrap()
                            .push((path.to_owned(), property.to_owned()));
                        server
                            .reply(&header, &Variant::new("degraded"))
                            .await
                            .unwrap();
                        continue;
                    }
                    let (unit, next, last) = &schedules[path];
                    recorded
                        .lock()
                        .unwrap()
                        .push((unit.clone(), property.to_owned()));
                    if let Some((_, _, error)) =
                        property_errors.iter().find(|(target, field, _)| {
                            *target == unit && (*field == property || field.is_empty())
                        })
                    {
                        server
                            .reply_error(&header, *error, &"fixture")
                            .await
                            .unwrap();
                        continue;
                    }
                    let value = match (interface, property) {
                        (UNIT, "Id") => Variant::new(unit.as_str()),
                        (UNIT, "LoadState") => Variant::new("loaded"),
                        (UNIT, "ActiveState") => Variant::new("active"),
                        (UNIT, "SubState") => Variant::new("running"),
                        (UNIT, "Description") => Variant::new("fixture"),
                        (UNIT, "Requires") => {
                            Variant::new(vec!["hidden-required.service", "missing.service"])
                        }
                        (UNIT, "Wants") => Variant::new(vec!["hidden-wanted.service"]),
                        (UNIT, "UnitFileState") => Variant::new("enabled"),
                        (UNIT, "ActiveEnterTimestamp") => Variant::new(1_000_000_u64),
                        (SERVICE, "MainPID") => Variant::new(100_u32),
                        (SERVICE, "ExecMainStatus") => Variant::new(0_i32),
                        (SERVICE | TIMER, "Result") => Variant::new("success"),
                        (TIMER, "NextElapseUSecRealtime") => Variant::new(*next),
                        (TIMER, "LastTriggerUSec") => Variant::new(*last),
                        (TIMER, "Unit") => Variant::new("target.service"),
                        (TIMER, "Persistent") => Variant::new(true),
                        other => panic!("unexpected property {other:?}"),
                    };
                    server.reply(&header, &value).await.unwrap();
                }
                other => panic!("unexpected D-Bus method {other}"),
            }
        }
    });
    (client, reads, task)
}

/// The named probe uses one manager Properties.Get and preserves an observed non-running state.
#[tokio::test]
async fn manager_probe_uses_single_system_state_property_read() {
    let (connection, reads, task) = fake_manager(&[], &[]).await;
    let state = tokio::time::timeout(QUERY_TIMEOUT, system_state(&connection))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state, "degraded");
    assert_eq!(
        *reads.lock().unwrap(),
        [(MANAGER_PATH.to_string(), "SystemState".to_string())]
    );
    task.abort();
}

/// Verifies that matching and truncated services only trigger reads on the selected row.
#[tokio::test]
async fn service_enrichment_reads_only_the_selected_page() {
    let (connection, reads, task) = fake_manager(
        &[
            ("app-b.service", "active", 0, 0),
            ("app-a.service", "ACTIVE", 0, 0),
            ("app-c.service", "failed", 0, 0),
            ("other.service", "active", 0, 0),
        ],
        &[],
    )
    .await;
    let query = ServiceListQuery {
        scope: UnitScope::User,
        account: Some("apps".to_owned()),
        state_filter: Some("active".to_owned()),
        name_contains_filter: Some("app".to_owned()),
        limit: 1,
        summary_enabled: false,
    };
    let page = tokio::time::timeout(
        QUERY_TIMEOUT,
        list_services(&connection, "apps", &query, |_| true),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!((page.total, page.returned, page.truncated), (2, 1, true));
    assert_eq!(page.rows[0].unit, "app-a.service");
    assert_eq!(page.rows[0].main_pid, Some(100));
    let reads = reads.lock().unwrap();
    assert_eq!(reads.len(), 5);
    assert!(reads.iter().all(|(unit, _)| unit == "app-a.service"));
    task.abort();
}

/// Verifies timestamp-dependent timer selection and ensures other reads are limited to the page.
#[tokio::test]
async fn timer_enrichment_reads_only_selection_fields_before_pagination() {
    let (connection, reads, task) = fake_manager(
        &[
            ("app-a.timer", "active", 1_000_000, 3_000_000),
            ("app-b.timer", "active", 2_000_000, 2_000_000),
            ("app-c.timer", "active", 0, 0),
            ("app-d.timer", "inactive", 1_000_000, 1_000_000),
            ("other.timer", "active", 1_000_000, 1_000_000),
        ],
        &[],
    )
    .await;
    let cases = [
        (
            "next",
            false,
            None,
            "app-b.timer",
            4,
            Some("NextElapseUSecRealtime"),
        ),
        (
            "last",
            false,
            None,
            "app-a.timer",
            4,
            Some("LastTriggerUSec"),
        ),
        (
            "name",
            true,
            None,
            "app-b.timer",
            2,
            Some("NextElapseUSecRealtime"),
        ),
        ("state", false, Some("active"), "app-c.timer", 3, None),
    ];
    for (sort, overdue_only, state, first, total, prefetch) in cases {
        let query = TimerListQuery {
            scope: UnitScope::User,
            account: Some("apps".to_owned()),
            limit: 1,
            timer_state: state.map(str::to_owned),
            name_contains: Some("app".to_owned()),
            summary_enabled: false,
            include_persistent: sort == "last",
            overdue_only,
            sort: sort.to_owned(),
            order: if sort == "last" { "asc" } else { "desc" }.to_owned(),
        };
        let page = tokio::time::timeout(
            QUERY_TIMEOUT,
            list_timers(&connection, "apps", &query, |_| true),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (page.total, page.returned, page.truncated),
            (total, 1, true),
            "{sort}"
        );
        assert_eq!(page.rows[0].unit, first, "{sort}");
        assert_eq!(page.rows[0].persistent, (sort == "last").then_some(true));
        assert_eq!(page.rows[0].trigger_unit.as_deref(), Some("target.service"));

        let reads = std::mem::take(&mut *reads.lock().unwrap());
        for (unit, property) in &reads {
            assert!(unit.starts_with("app-"));
            if unit != first {
                assert_eq!(
                    prefetch,
                    Some(property.as_str()),
                    "{sort} read {unit} {property}"
                );
            }
        }
        let other_reads = reads.iter().filter(|(unit, _)| unit != first).count();
        let page_reads = reads.len() - other_reads;
        assert_eq!(
            other_reads,
            if prefetch.is_some() {
                if overdue_only { 2 } else { 3 }
            } else {
                0
            }
        );
        assert_eq!(page_reads, if sort == "last" { 6 } else { 5 });
    }
    task.abort();
}

/// Preserves live fields and listed rows on absent properties or objects, while propagating denials.
#[tokio::test]
async fn listing_preserves_rows_on_standard_missing_property_replies() {
    let (connection, _, task) = fake_manager(
        &[
            ("partial.service", "active", 0, 0),
            ("unloaded.service", "inactive", 0, 0),
            ("denied.service", "failed", 0, 0),
        ],
        &[
            (
                "partial.service",
                "UnitFileState",
                "org.freedesktop.DBus.Error.UnknownProperty",
            ),
            (
                "unloaded.service",
                "",
                "org.freedesktop.DBus.Error.UnknownObject",
            ),
            (
                "denied.service",
                "",
                "org.freedesktop.DBus.Error.AccessDenied",
            ),
        ],
    )
    .await;
    let mut query = ServiceListQuery {
        scope: UnitScope::User,
        account: Some("apps".to_owned()),
        state_filter: None,
        name_contains_filter: Some("partial".to_owned()),
        limit: 3,
        summary_enabled: false,
    };

    let page = tokio::time::timeout(QUERY_TIMEOUT, async {
        let partial = list_services(&connection, "apps", &query, |_| true)
            .await
            .unwrap();
        assert_eq!(partial.rows[0].unit_file_state, None);
        assert_eq!(partial.rows[0].main_pid, Some(100));

        query.name_contains_filter = Some("unloaded".to_owned());
        let unloaded = list_services(&connection, "apps", &query, |_| true)
            .await
            .unwrap();
        assert_eq!(unloaded.rows[0].unit, "unloaded.service");
        assert_eq!(unloaded.rows[0].active_state, "inactive");
        assert_eq!(unloaded.rows[0].unit_file_state, None);
        assert_eq!(unloaded.rows[0].main_pid, None);

        query.name_contains_filter = Some("denied".to_owned());
        query_with(
            true,
            "apps",
            |_| async { Ok(1234) },
            |_| async { list_services(&connection, "apps", &query, |_| true).await },
        )
        .await
    })
    .await
    .unwrap();
    let err = crate::mcp::rpc::app_error_to_json_rpc(None, page.unwrap_err());
    assert_eq!(err["error"]["data"]["code"], "user_scope_unavailable");
    task.abort();
}

/// Verifies the exact unit methods and prevents alias resolution from queuing a job.
#[tokio::test]
async fn control_uses_canonical_unit_object_and_fixed_job_mode() {
    let (connection, reads, task) =
        fake_manager(&[("approved.service", "active", 0, 0)], &[]).await;
    for action in [UnitAction::Start, UnitAction::Stop, UnitAction::Restart] {
        let job = tokio::time::timeout(
            QUERY_TIMEOUT,
            control_unit(&connection, "approved.service", action),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(job.as_str(), "/org/freedesktop/systemd1/job/42");
    }
    let error = tokio::time::timeout(
        QUERY_TIMEOUT,
        control_unit(&connection, "alias.service", UnitAction::Restart),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(error, QueryError::NonCanonicalUnit));
    let calls = reads.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|(_, method)| method.as_str())
            .collect::<Vec<_>>(),
        ["Id", "Start", "Id", "Stop", "Id", "Restart", "Id"]
    );
    task.abort();
}

/// Omits hidden relationships and retains genuinely missing readable dependencies.
#[tokio::test]
async fn status_classifies_only_readable_dependencies() {
    let (connection, _, task) = fake_manager(&[("primary.service", "active", 0, 0)], &[]).await;
    let status = tokio::time::timeout(
        QUERY_TIMEOUT,
        unit_status(
            &connection,
            Some("apps"),
            "primary.service",
            true,
            |dependency| dependency == "missing.service",
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let failures = status["failed_dependencies"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["unit"], "missing.service");
    assert_eq!(failures[0]["load_state"], "not-found");
    task.abort();
}
