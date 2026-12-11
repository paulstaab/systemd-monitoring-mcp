use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::systemd_client::{
    JournalLogEntry, LogOrder, LogQuery, LogQueryResult, TimerStatus, UnitProvider, UnitScope,
    UnitStatus,
};

use super::*;

struct MockProvider;

struct DegradedProvider;

struct SelectedAccountProvider;

fn system_services() -> Vec<UnitStatus> {
    vec![
        UnitStatus {
            account: None,
            scope: "system".to_string(),
            unit: "z.service".to_string(),
            description: "".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "running".to_string(),
            unit_file_state: Some("enabled".to_string()),
            since_utc: Some("2026-02-27T00:00:00.000Z".to_string()),
            main_pid: Some(3001),
            exec_main_status: Some(0),
            result: Some("success".to_string()),
        },
        UnitStatus {
            account: None,
            scope: "system".to_string(),
            unit: "a.service".to_string(),
            description: "A service".to_string(),
            load_state: "loaded".to_string(),
            active_state: "inactive".to_string(),
            sub_state: "dead".to_string(),
            unit_file_state: Some("disabled".to_string()),
            since_utc: None,
            main_pid: None,
            exec_main_status: None,
            result: None,
        },
        UnitStatus {
            account: None,
            scope: "system".to_string(),
            unit: "b.service".to_string(),
            description: "B service".to_string(),
            load_state: "loaded".to_string(),
            active_state: "failed".to_string(),
            sub_state: "failed".to_string(),
            unit_file_state: Some("enabled".to_string()),
            since_utc: Some("2026-02-28T00:00:00.000Z".to_string()),
            main_pid: Some(4001),
            exec_main_status: Some(1),
            result: Some("exit-code".to_string()),
        },
    ]
}

fn user_services() -> Vec<UnitStatus> {
    vec![UnitStatus {
        account: None,
        scope: "user".to_string(),
        unit: "user-agent.service".to_string(),
        description: "User agent".to_string(),
        load_state: "loaded".to_string(),
        active_state: "active".to_string(),
        sub_state: "running".to_string(),
        unit_file_state: Some("enabled".to_string()),
        since_utc: Some("2026-02-27T00:10:00.000Z".to_string()),
        main_pid: Some(5001),
        exec_main_status: Some(0),
        result: Some("success".to_string()),
    }]
}

fn system_timers() -> Vec<TimerStatus> {
    vec![
        TimerStatus {
            account: None,
            scope: "system".to_string(),
            unit: "backup.timer".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "waiting".to_string(),
            unit_file_state: Some("enabled".to_string()),
            next_run_utc: Some("2099-01-01T00:00:00.000Z".to_string()),
            last_run_utc: Some("2020-01-01T00:00:00.000Z".to_string()),
            trigger_unit: Some("backup.service".to_string()),
            persistent: Some(true),
            result: Some("success".to_string()),
        },
        TimerStatus {
            account: None,
            scope: "system".to_string(),
            unit: "stale.timer".to_string(),
            load_state: "loaded".to_string(),
            active_state: "inactive".to_string(),
            sub_state: "dead".to_string(),
            unit_file_state: Some("disabled".to_string()),
            next_run_utc: None,
            last_run_utc: Some("2019-01-01T00:00:00.000Z".to_string()),
            trigger_unit: Some("stale.service".to_string()),
            persistent: None,
            result: None,
        },
        TimerStatus {
            account: None,
            scope: "system".to_string(),
            unit: "overdue.timer".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "waiting".to_string(),
            unit_file_state: Some("enabled".to_string()),
            next_run_utc: Some("2020-01-01T00:00:00.000Z".to_string()),
            last_run_utc: Some("2019-12-31T23:00:00.000Z".to_string()),
            trigger_unit: Some("overdue.service".to_string()),
            persistent: Some(true),
            result: Some("success".to_string()),
        },
    ]
}

fn user_timers() -> Vec<TimerStatus> {
    vec![TimerStatus {
        account: None,
        scope: "user".to_string(),
        unit: "user-sync.timer".to_string(),
        load_state: "loaded".to_string(),
        active_state: "active".to_string(),
        sub_state: "waiting".to_string(),
        unit_file_state: Some("enabled".to_string()),
        next_run_utc: Some("2099-01-02T00:00:00.000Z".to_string()),
        last_run_utc: Some("2026-02-27T00:00:00.000Z".to_string()),
        trigger_unit: Some("user-sync.service".to_string()),
        persistent: Some(false),
        result: Some("success".to_string()),
    }]
}

fn system_logs() -> Vec<JournalLogEntry> {
    vec![
        JournalLogEntry {
            timestamp_utc: "2026-02-27T00:00:00.000Z".to_string(),
            unit: Some("ssh.service".to_string()),
            priority: Some("6".to_string()),
            hostname: Some("test-host".to_string()),
            pid: Some(2222),
            message: Some("Started OpenSSH server".to_string()),
            cursor: Some("s=cursor;i=12".to_string()),
        },
        JournalLogEntry {
            timestamp_utc: "2026-02-27T00:30:00.000Z".to_string(),
            unit: Some("cron.service".to_string()),
            priority: Some("5".to_string()),
            hostname: Some("test-host".to_string()),
            pid: Some(3333),
            message: Some("Cron wake-up".to_string()),
            cursor: Some("s=cursor;i=13".to_string()),
        },
        JournalLogEntry {
            timestamp_utc: "2026-02-27T00:45:00.000Z".to_string(),
            unit: Some("app.service".to_string()),
            priority: Some("4".to_string()),
            hostname: Some("test-host".to_string()),
            pid: Some(4444),
            message: Some("Application warning".to_string()),
            cursor: Some("s=cursor;i=14".to_string()),
        },
    ]
}

fn user_logs() -> Vec<JournalLogEntry> {
    vec![JournalLogEntry {
        timestamp_utc: "2026-02-27T00:20:00.000Z".to_string(),
        unit: Some("user-agent.service".to_string()),
        priority: Some("6".to_string()),
        hostname: Some("test-host".to_string()),
        pid: Some(5555),
        message: Some("User agent heartbeat".to_string()),
        cursor: Some("s=cursor;i=21".to_string()),
    }]
}

#[async_trait::async_trait]
impl UnitProvider for MockProvider {
    async fn system_state(&self, scope: UnitScope) -> Result<String, crate::errors::AppError> {
        match scope {
            UnitScope::System | UnitScope::User => Ok("running".to_string()),
            UnitScope::All => Err(crate::errors::AppError::internal(
                "system_state requires a concrete scope",
            )),
        }
    }

    async fn list_service_units(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<UnitStatus>, crate::errors::AppError> {
        Ok(match scope {
            UnitScope::System => system_services(),
            UnitScope::User => user_services(),
            UnitScope::All => {
                let mut rows = system_services();
                rows.extend(user_services());
                rows
            }
        })
    }

    async fn list_journal_logs(
        &self,
        query: &LogQuery,
    ) -> Result<LogQueryResult, crate::errors::AppError> {
        let mut entries = match query.scope {
            UnitScope::System => system_logs(),
            UnitScope::User => user_logs(),
            UnitScope::All => {
                let mut rows = system_logs();
                rows.extend(user_logs());
                rows
            }
        };

        let scanned = entries.len();

        if let Some(unit_filter) = query.unit.as_deref() {
            entries.retain(|entry| entry.unit.as_deref() == Some(unit_filter));
        }

        if !query.exclude_units.is_empty() {
            entries.retain(|entry| {
                let Some(unit) = entry.unit.as_deref() else {
                    return true;
                };
                !query
                    .exclude_units
                    .iter()
                    .any(|excluded| excluded.eq_ignore_ascii_case(unit))
            });
        }

        entries.sort_by(|left, right| left.timestamp_utc.cmp(&right.timestamp_utc));
        if query.order == LogOrder::Desc {
            entries.reverse();
        }

        let has_more = entries.len() > query.limit;
        entries.truncate(query.limit);

        Ok(LogQueryResult {
            entries,
            total_scanned: Some(scanned),
            has_more,
        })
    }

    async fn list_timer_units(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<TimerStatus>, crate::errors::AppError> {
        Ok(match scope {
            UnitScope::System => system_timers(),
            UnitScope::User => user_timers(),
            UnitScope::All => {
                let mut rows = system_timers();
                rows.extend(user_timers());
                rows
            }
        })
    }
}

#[async_trait::async_trait]
impl UnitProvider for DegradedProvider {
    async fn system_state(&self, scope: UnitScope) -> Result<String, crate::errors::AppError> {
        match scope {
            UnitScope::System | UnitScope::User => Ok("degraded".to_string()),
            UnitScope::All => Err(crate::errors::AppError::internal(
                "system_state requires a concrete scope",
            )),
        }
    }

    async fn list_service_units(
        &self,
        _scope: UnitScope,
    ) -> Result<Vec<UnitStatus>, crate::errors::AppError> {
        Ok(Vec::new())
    }

    async fn list_journal_logs(
        &self,
        _query: &LogQuery,
    ) -> Result<LogQueryResult, crate::errors::AppError> {
        Ok(LogQueryResult {
            entries: Vec::new(),
            total_scanned: Some(0),
            has_more: false,
        })
    }

    async fn list_timer_units(
        &self,
        _scope: UnitScope,
    ) -> Result<Vec<TimerStatus>, crate::errors::AppError> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl UnitProvider for SelectedAccountProvider {
    /// Returns a mock observed manager state only for the configured fixture account.
    async fn account_system_state(&self, account: &str) -> Result<String, crate::errors::AppError> {
        match account {
            "apps" => Ok("running".into()),
            "degraded" => Ok("degraded".into()),
            _ => Err(crate::errors::AppError::internal("mock query unavailable")),
        }
    }

    async fn system_state(&self, scope: UnitScope) -> Result<String, crate::errors::AppError> {
        match scope {
            UnitScope::System | UnitScope::User => Ok("running".to_string()),
            UnitScope::All => Err(crate::errors::AppError::internal(
                "system_state requires a concrete scope",
            )),
        }
    }

    async fn list_service_units(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<UnitStatus>, crate::errors::AppError> {
        let row = |scope: &str| UnitStatus {
            account: None,
            scope: scope.to_string(),
            unit: "shared.service".to_string(),
            description: format!("{scope} shared service"),
            load_state: "loaded".to_string(),
            active_state: "failed".to_string(),
            sub_state: "running".to_string(),
            unit_file_state: None,
            since_utc: None,
            main_pid: None,
            exec_main_status: None,
            result: None,
        };

        Ok(match scope {
            UnitScope::System => vec![row("system")],
            UnitScope::User => vec![row("user")],
            UnitScope::All => vec![row("system"), row("user")],
        })
    }

    async fn list_journal_logs(
        &self,
        _query: &LogQuery,
    ) -> Result<LogQueryResult, crate::errors::AppError> {
        Ok(LogQueryResult {
            entries: Vec::new(),
            total_scanned: Some(0),
            has_more: false,
        })
    }

    async fn list_timer_units(
        &self,
        scope: UnitScope,
    ) -> Result<Vec<TimerStatus>, crate::errors::AppError> {
        let row = |scope: &str| TimerStatus {
            account: None,
            scope: scope.to_string(),
            unit: "shared.timer".to_string(),
            load_state: "loaded".to_string(),
            active_state: "active".to_string(),
            sub_state: "waiting".to_string(),
            unit_file_state: None,
            next_run_utc: None,
            last_run_utc: None,
            trigger_unit: None,
            persistent: None,
            result: None,
        };

        Ok(match scope {
            UnitScope::System => vec![row("system")],
            UnitScope::User => vec![row("user")],
            UnitScope::All => vec![row("system"), row("user")],
        })
    }

    /// Labels a shared fixture with the exact selected account and returns its requested page.
    async fn list_service_units_for_account(
        &self,
        query: &crate::domain::tools::ServiceListQuery,
    ) -> Result<crate::domain::responses::Pagination<UnitStatus>, crate::errors::AppError> {
        let mut rows = self.list_service_units(query.scope).await?;
        rows[0].account = query.account.clone();
        Ok(query.select_page(rows))
    }

    /// Labels a shared timer fixture with the exact selected account and returns its requested page.
    async fn list_timer_units_for_account(
        &self,
        query: &crate::domain::tools::TimerListQuery,
    ) -> Result<
        crate::domain::responses::Pagination<crate::domain::tools::TimerItem>,
        crate::errors::AppError,
    > {
        let mut rows = self.list_timer_units(query.scope).await?;
        rows[0].account = query.account.clone();
        rows[0].result = Some("failed".to_owned());
        Ok(query.select_page(rows, chrono::Utc::now()))
    }

    /// Uses the legacy status fixture and labels it only on an explicit selection.
    async fn get_unit_status_for_account(
        &self,
        unit: &str,
        scope: UnitScope,
        limit: usize,
        account: Option<&str>,
    ) -> Result<serde_json::Value, crate::errors::AppError> {
        let mut status = self.get_unit_status(unit, scope, limit).await?;
        if let Some(account) = account {
            status["account"] = serde_json::json!(account);
        }
        Ok(status)
    }
}

fn app() -> Router {
    app_with_provider(Arc::new(MockProvider))
}

fn app_with_provider(unit_provider: Arc<dyn UnitProvider>) -> Router {
    let state = AppState::new("token-1234567890ab".to_string(), unit_provider);
    build_app(state)
}

#[tokio::test]
async fn health_is_public() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/health")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    assert_eq!(body, "{\"status\":\"ok\"}");
}

#[tokio::test]
async fn systemd_system_status_requires_token() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/systemd/system/status")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["code"], "missing_token");
}

#[tokio::test]
async fn systemd_system_status_running_is_successful_with_token() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/systemd/system/status")
                .method("GET")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["scope"], "system");
    assert_eq!(body_json["status"], "running");
}

#[tokio::test]
async fn systemd_account_status_running_is_successful_with_token() {
    let response = app_with_provider(Arc::new(SelectedAccountProvider))
        .oneshot(
            Request::builder()
                .uri("/systemd/apps/status")
                .method("GET")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["scope"], "user");
    assert_eq!(body_json["status"], "running");
    assert_eq!(body_json["account"], "apps");
}

/// Distinguishes observed unhealthy state, lookup failure and the retired self-user route.
#[tokio::test]
async fn named_probe_distinguishes_manager_state_from_query_failure() {
    for (account, status, code) in [
        (
            "degraded",
            StatusCode::SERVICE_UNAVAILABLE,
            "systemd_not_running",
        ),
        (
            "unconfigured",
            StatusCode::SERVICE_UNAVAILABLE,
            "systemd_query_unavailable",
        ),
        ("user", StatusCode::NOT_FOUND, "systemd_probe_not_found"),
    ] {
        let response = app_with_provider(Arc::new(SelectedAccountProvider))
            .oneshot(
                Request::builder()
                    .uri(format!("/systemd/{account}/status"))
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["code"], code);
    }
}

#[tokio::test]
async fn systemd_status_degraded_returns_service_unavailable() {
    let response = app_with_provider(Arc::new(DegradedProvider))
        .oneshot(
            Request::builder()
                .uri("/systemd/system/status")
                .method("GET")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["code"], "systemd_not_running");
    assert_eq!(body_json["details"]["scope"], "system");
    assert_eq!(body_json["details"]["status"], "degraded");
}

#[tokio::test]
async fn services_route_is_not_found() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/services")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn logs_route_is_not_found() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/logs")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn discovery_is_public() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/.well-known/mcp")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["mcp_endpoint"], "/mcp");
}

#[tokio::test]
async fn root_get_is_not_found() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/")
                .method("GET")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_requires_token() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"unknown"}"#))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mcp_non_bearer_auth_is_invalid_token() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Basic dXNlcjpwYXNz")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"unknown"}"#))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["code"], "invalid_token");
}

#[tokio::test]
async fn mcp_unknown_method_returns_method_not_found() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"unknown"}"#))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    assert_eq!(
        body,
        "{\"error\":{\"code\":-32601,\"message\":\"Method not found\"},\"id\":1,\"jsonrpc\":\"2.0\"}"
    );
}

#[tokio::test]
async fn mcp_initialize_returns_result() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","clientInfo":{"name":"test-client","version":"1.0.0"},"capabilities":{}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 1);
    assert_eq!(body_json["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(
        body_json["result"]["serverInfo"]["name"],
        env!("CARGO_PKG_NAME")
    );
    assert_eq!(
        body_json["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert!(body_json["result"]["capabilities"]["tools"].is_object());
    assert!(body_json["result"]["capabilities"]["resources"].is_object());
    assert!(body_json["result"]["capabilities"]["prompts"].is_null());
    assert!(body_json["result"].get("resultType").is_none());
    assert!(body_json["result"].get("cacheScope").is_none());
    assert!(body_json["result"].get("ttlMs").is_none());
}

#[tokio::test]
async fn mcp_initialize_accepts_modern_protocol_version() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":11,"method":"initialize","params":{"protocolVersion":"2025-03-26","clientInfo":{"name":"test-client","version":"1.0.0"},"capabilities":{}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 11);
    assert_eq!(body_json["result"]["protocolVersion"], "2025-03-26");
}

#[tokio::test]
async fn root_post_does_not_provide_mcp() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_get_is_method_not_allowed() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("GET")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::empty())
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn mcp_tools_list_returns_required_tools() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 2);
    assert!(body_json["result"]["tools"].is_array());
    assert!(body_json["result"].get("resultType").is_none());
    assert!(body_json["result"].get("cacheScope").is_none());
    assert!(body_json["result"].get("ttlMs").is_none());
    assert_eq!(body_json["result"]["tools"][0]["name"], "list_services");
    assert_eq!(body_json["result"]["tools"][1]["name"], "list_timers");
    assert_eq!(body_json["result"]["tools"][2]["name"], "list_logs");
    for tool in body_json["result"]["tools"].as_array().unwrap() {
        if matches!(
            tool["name"].as_str(),
            Some("list_services" | "list_timers" | "get_unit_status")
        ) {
            assert!(
                tool["inputSchema"]["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|field| field == "scope")
            );
        }
    }
    let list_services_description = body_json["result"]["tools"][0]["description"]
        .as_str()
        .expect("list_services description");
    assert!(list_services_description.contains(
        "scope is required and accepts system, user, or a configured hosting account name"
    ));
    assert!(list_services_description.contains("state accepts active"));
    assert!(list_services_description.contains("limit accepts 1-1000"));
    let list_timers_description = body_json["result"]["tools"][1]["description"]
        .as_str()
        .expect("list_timers description");
    assert!(list_timers_description.contains("state is a non-empty active-state filter"));
    assert!(list_timers_description.contains("sort accepts next, last, name, or state"));
    assert!(list_timers_description.contains("order accepts asc or desc"));
    let list_logs_description = body_json["result"]["tools"][2]["description"]
        .as_str()
        .expect("list_logs description");
    assert!(list_logs_description.contains("omit"));
    assert!(list_logs_description.contains("priority=\".*\""));
    assert!(list_logs_description.contains("unit=\"\""));
    assert!(list_logs_description.contains("Use grep"));
    assert!(list_logs_description.contains("start_utc is required unless since_last_start=true"));
    let list_logs_required = body_json["result"]["tools"][2]["inputSchema"]["required"]
        .as_array()
        .expect("list_logs required fields");
    assert!(list_logs_required.iter().any(|field| field == "end_utc"));
    assert!(!list_logs_required.iter().any(|field| field == "start_utc"));
}

#[tokio::test]
async fn mcp_tools_call_list_timers_returns_structured_content() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":318,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","include_persistent":true}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 318);
    assert!(body_json["result"]["structuredContent"]["timers"].is_array());
    assert!(body_json["result"]["structuredContent"]["total_scanned"].is_number());
    assert!(body_json["result"]["structuredContent"]["returned"].is_number());
    assert!(body_json["result"]["structuredContent"]["truncated"].is_boolean());
    assert!(body_json["result"]["structuredContent"]["generated_at_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["timers"][0]["unit"].is_string());
    assert!(body_json["result"]["structuredContent"]["timers"][0]["scope"].is_string());
    assert!(body_json["result"]["structuredContent"]["timers"][0]["active_state"].is_string());
    assert!(body_json["result"]["structuredContent"]["timers"][0]["overdue"].is_boolean());
    assert!(
        body_json["result"]["structuredContent"]["timers"][0]["time_until_next_sec"].is_number()
            || body_json["result"]["structuredContent"]["timers"][0]["time_until_next_sec"]
                .is_null()
    );
}

#[tokio::test]
async fn mcp_tools_call_list_timers_overdue_only_filters_rows() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":319,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","overdue_only":true}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 319);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(
        body_json["result"]["structuredContent"]["timers"][0]["unit"],
        "overdue.timer"
    );
    assert_eq!(
        body_json["result"]["structuredContent"]["timers"][0]["overdue"],
        true
    );
}

#[tokio::test]
async fn mcp_tools_call_list_timers_summary_with_overdue_only_returns_expected_counts() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":320,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","summary":true,"overdue_only":true}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 320);
    assert_eq!(
        body_json["result"]["structuredContent"]["summary"]["overdue_count"],
        1
    );
    assert_eq!(body_json["result"]["structuredContent"]["total_scanned"], 1);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(body_json["result"]["structuredContent"]["truncated"], false);
    assert!(
        body_json["result"]["structuredContent"]["summary"]["failed_or_problem_timers"]
            .as_array()
            .map(|rows| rows.iter().any(|row| row["unit"] == "overdue.timer"))
            .unwrap_or(false)
    );
}

/// Verifies timer summaries use the limited page and truthful pagination metadata.
#[tokio::test]
async fn mcp_tools_call_list_timers_summary_applies_limit() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":329,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","summary":true,"limit":1}}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["result"]["structuredContent"]["total_scanned"], 3);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(body_json["result"]["structuredContent"]["truncated"], true);
    assert_eq!(
        body_json["result"]["structuredContent"]["summary"]["counts_by_active_state"]
            .as_object()
            .map(|counts| counts
                .values()
                .filter_map(serde_json::Value::as_u64)
                .sum::<u64>()),
        Some(1),
    );
}

#[tokio::test]
async fn mcp_tools_call_list_services_returns_structured_content() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system"}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 3);
    assert!(body_json["result"]["structuredContent"]["services"].is_array());
    assert!(body_json["result"]["structuredContent"]["total"].is_number());
    assert!(body_json["result"]["structuredContent"]["returned"].is_number());
    assert!(body_json["result"]["structuredContent"]["truncated"].is_boolean());
    assert!(body_json["result"]["structuredContent"]["generated_at_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["services"][0]["unit"].is_string());
    assert!(body_json["result"]["structuredContent"]["services"][0]["scope"].is_string());
    assert!(body_json["result"]["structuredContent"]["services"][0]["active_state"].is_string());
    assert!(body_json["result"]["content"].is_array());
}

#[tokio::test]
async fn mcp_tools_call_list_services_filters_by_state() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":32,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"inactive"}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 32);
    assert_eq!(
        body_json["result"]["structuredContent"]["services"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        body_json["result"]["structuredContent"]["services"][0]["unit"],
        "a.service"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_services_filters_by_name_contains() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":34,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","name_contains":"b."}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 34);
    assert_eq!(
        body_json["result"]["structuredContent"]["services"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        body_json["result"]["structuredContent"]["services"][0]["unit"],
        "b.service"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_services_filters_by_state_and_name_contains() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":35,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"failed","name_contains":"b"}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 35);
    assert_eq!(
        body_json["result"]["structuredContent"]["services"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        body_json["result"]["structuredContent"]["services"][0]["unit"],
        "b.service"
    );
    assert_eq!(
        body_json["result"]["structuredContent"]["services"][0]["active_state"],
        "failed"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_services_rejects_invalid_state() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":33,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"running"}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 33);
    assert_eq!(body_json["error"]["code"], -32602);
    assert_eq!(body_json["error"]["data"]["code"], "invalid_state");
}

#[tokio::test]
async fn mcp_tools_call_list_services_rejects_invalid_limit() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":36,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","limit":1001}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 36);
    assert_eq!(body_json["error"]["code"], -32602);
    assert_eq!(body_json["error"]["data"]["code"], "invalid_limit");
}

#[tokio::test]
async fn mcp_tools_call_list_services_scope_user_returns_user_units() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":321,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"user"}}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 321);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(
        body_json["result"]["structuredContent"]["services"][0]["unit"],
        "user-agent.service"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_logs_scope_user_filters_source() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":323,"method":"tools/call","params":{"name":"list_logs","arguments":{"scope":"user","start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","limit":10}}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 323);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(
        body_json["result"]["structuredContent"]["logs"][0]["unit"],
        "user-agent.service"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_logs_returns_structured_content() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":31,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","limit":10}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 31);
    assert!(body_json["result"]["structuredContent"]["logs"].is_array());
    assert!(body_json["result"]["structuredContent"]["total_scanned"].is_number());
    assert!(body_json["result"]["structuredContent"]["returned"].is_number());
    assert!(body_json["result"]["structuredContent"]["truncated"].is_boolean());
    assert!(body_json["result"]["structuredContent"]["generated_at_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["window"]["start_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["window"]["end_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["logs"][0]["timestamp_utc"].is_string());
    assert!(body_json["result"]["structuredContent"]["logs"][0]["priority"].is_string());
    assert!(body_json["result"]["structuredContent"]["logs"][0]["hostname"].is_string());
    assert!(body_json["result"]["structuredContent"]["logs"][0]["pid"].is_number());
    assert!(body_json["result"]["structuredContent"]["logs"][0]["cursor"].is_string());
}

#[tokio::test]
async fn mcp_tools_call_list_logs_exact_limit_is_not_truncated() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":327,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","limit":3}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["result"]["structuredContent"]["returned"], 3);
    assert_eq!(body_json["result"]["structuredContent"]["truncated"], false);
}

#[tokio::test]
async fn mcp_tools_call_list_logs_more_than_limit_is_truncated() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":328,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","limit":2}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["result"]["structuredContent"]["returned"], 2);
    assert_eq!(body_json["result"]["structuredContent"]["truncated"], true);
}

#[tokio::test]
async fn mcp_tools_call_list_services_summary_returns_compact_block() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":313,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","summary":true,"limit":1}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 313);
    assert!(
        body_json["result"]["structuredContent"]["summary"]["counts_by_active_state"].is_object()
    );
    assert!(body_json["result"]["structuredContent"]["summary"]["failed_units"].is_array());
    assert!(body_json["result"]["structuredContent"]["summary"]["degraded_hint"].is_null());
    assert_eq!(
        body_json["result"]["structuredContent"]["summary"]["counts_by_active_state"]["inactive"],
        1
    );
    assert_eq!(body_json["result"]["structuredContent"]["total"], 3);
    assert_eq!(body_json["result"]["structuredContent"]["returned"], 1);
    assert_eq!(body_json["result"]["structuredContent"]["truncated"], true);
    assert!(
        body_json["result"]["structuredContent"]
            .get("services")
            .is_none()
    );
}

#[tokio::test]
async fn mcp_tools_call_list_logs_summary_returns_compact_block() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":314,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","summary":true,"limit":10}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 314);
    assert!(body_json["result"]["structuredContent"]["summary"]["counts_by_unit"].is_object());
    assert!(body_json["result"]["structuredContent"]["summary"]["counts_by_priority"].is_object());
    assert!(body_json["result"]["structuredContent"]["summary"]["top_messages"].is_array());
    assert!(body_json["result"]["structuredContent"]["summary"]["error_hotspots"].is_array());
    assert!(body_json["result"]["structuredContent"]["total_scanned"].is_number());
    assert!(body_json["result"]["structuredContent"]["returned"].is_number());
    assert!(body_json["result"]["structuredContent"]["truncated"].is_boolean());
    assert!(body_json["result"]["structuredContent"]["window"].is_object());
    assert!(
        body_json["result"]["structuredContent"]
            .get("logs")
            .is_none()
    );
}

#[tokio::test]
async fn mcp_tools_call_list_logs_honors_order_asc() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":311,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","order":"asc","limit":10}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 311);
    let logs = body_json["result"]["structuredContent"]["logs"]
        .as_array()
        .expect("logs array");
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0]["timestamp_utc"], "2026-02-27T00:00:00.000Z");
    assert_eq!(logs[1]["timestamp_utc"], "2026-02-27T00:30:00.000Z");
    assert_eq!(logs[2]["timestamp_utc"], "2026-02-27T00:45:00.000Z");
}

#[tokio::test]
async fn mcp_tools_call_list_logs_honors_exclude_units() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":312,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","exclude_units":["ssh.service","cron.service"],"limit":10}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 312);
    let logs = body_json["result"]["structuredContent"]["logs"]
        .as_array()
        .expect("logs array");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["unit"], "app.service");
}

#[tokio::test]
async fn mcp_resources_read_returns_contents_only() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"resource://services/snapshot"}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 4);
    assert!(body_json["result"]["contents"].is_array());
    assert!(body_json["result"].get("structuredContent").is_none());
    assert!(body_json["result"].get("resultType").is_none());
    assert!(body_json["result"].get("cacheScope").is_none());
    assert!(body_json["result"].get("ttlMs").is_none());
}

#[tokio::test]
async fn mcp_resources_read_failed_services_returns_failed_only() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":43,"method":"resources/read","params":{"uri":"resource://services/failed"}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 43);
    assert_eq!(
        body_json["result"]["contents"][0]["uri"],
        "resource://services/failed"
    );
    let content_text = body_json["result"]["contents"][0]["text"]
        .as_str()
        .expect("text content");
    let content_json: serde_json::Value =
        serde_json::from_str(content_text).expect("valid resource json");
    assert_eq!(content_json["services"].as_array().map(Vec::len), Some(1));
    assert_eq!(content_json["services"][0]["unit"], "b.service");
    assert_eq!(content_json["services"][0]["active_state"], "failed");
}

#[tokio::test]
async fn mcp_resources_list_includes_fixed_uris() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":41,"method":"resources/list","params":{}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 41);
    assert!(body_json["result"]["resources"].is_array());
    assert_eq!(
        body_json["result"]["resources"][0]["uri"],
        "resource://services/snapshot"
    );
    assert_eq!(
        body_json["result"]["resources"][1]["uri"],
        "resource://services/failed"
    );
    assert_eq!(
        body_json["result"]["resources"][2]["uri"],
        "resource://logs/recent"
    );
}

#[tokio::test]
async fn mcp_tools_call_list_logs_invalid_limit_returns_invalid_params() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"2026-02-27T00:00:00Z","end_utc":"2026-02-27T01:00:00Z","limit":1001}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 42);
    assert_eq!(body_json["error"]["code"], -32602);
    assert_eq!(body_json["error"]["data"]["code"], "invalid_limit");
}

#[tokio::test]
async fn mcp_notification_returns_no_content() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(r#"{"jsonrpc":"2.0","method":"ping"}"#))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    assert!(body.is_empty());
}

/// Rejects a malformed present ID before an untagged notification fallback can dispatch it.
#[tokio::test]
async fn mcp_malformed_id_returns_invalid_request_without_provider_work() {
    let system_state_calls = Arc::new(AtomicUsize::new(0));
    let service_list_calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(CountingProvider {
        system_state_calls,
        service_list_calls: Arc::clone(&service_list_calls),
    });
    let response = app_with_provider(provider)
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system"}}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json.get("id"), Some(&serde_json::Value::Null));
    assert_eq!(body_json["error"]["code"], -32600);
    assert_eq!(service_list_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_batch_notifications_return_no_content() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"[{"jsonrpc":"2.0","method":"ping"},{"jsonrpc":"2.0","method":"tools/list","params":{}}]"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    assert!(body.is_empty());
}

#[tokio::test]
async fn mcp_batch_mixed_requests_return_only_id_responses() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"[{"jsonrpc":"2.0","method":"ping"},{"jsonrpc":"2.0","id":100,"method":"ping"},{"jsonrpc":"2.0","id":200,"method":"tools/list","params":{}}]"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert!(body_json.is_array());
    let responses = body_json.as_array().expect("batch response array");
    assert_eq!(responses.len(), 2);
    let ids: Vec<i64> = responses
        .iter()
        .filter_map(|item| item["id"].as_i64())
        .collect();
    assert!(ids.contains(&100));
    assert!(ids.contains(&200));
}

#[tokio::test]
async fn mcp_resources_read_unknown_uri_returns_resource_not_found_data() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":501,"method":"resources/read","params":{"uri":"resource://unknown/item"}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 501);
    assert_eq!(body_json["error"]["code"], -32601);
    assert_eq!(body_json["error"]["data"]["code"], "resource_not_found");
}

#[tokio::test]
async fn mcp_tools_call_unknown_tool_returns_tool_not_found_data() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":503,"method":"tools/call","params":{"name":"unknown_tool","arguments":{}}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 503);
    assert_eq!(body_json["error"]["code"], -32601);
    assert_eq!(body_json["error"]["data"]["code"], "tool_not_found");
}

#[tokio::test]
async fn mcp_tools_call_malformed_params_returns_invalid_params() {
    let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":502,"method":"tools/call","params":{"name":"list_logs","arguments":"not-an-object"}}"#,
                    ))
                    .expect("request build"),
            )
            .await
            .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");

    assert_eq!(body_json["jsonrpc"], "2.0");
    assert_eq!(body_json["id"], 502);
    assert_eq!(body_json["error"]["code"], -32602);
}

#[tokio::test]
async fn mcp_parse_error_for_invalid_json() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from("{"))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json.get("id"), Some(&serde_json::Value::Null));
    assert_eq!(body_json["error"]["code"], -32700);
}

#[tokio::test]
async fn mcp_tools_call_list_logs_since_last_start_rejects_invalid_scope() {
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":399,"method":"tools/call","params":{"name":"list_logs","arguments":{"scope":"unix:path=/unexpected","unit":"a.service","since_last_start":true,"end_utc":"2026-02-27T01:00:00Z"}}}"#,
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let body_json: serde_json::Value = serde_json::from_slice(&body).expect("valid json response");
    assert_eq!(body_json["error"]["code"], -32602);
    assert_eq!(body_json["error"]["data"]["code"], "invalid_scope");
}

struct CountingProvider {
    system_state_calls: Arc<AtomicUsize>,
    service_list_calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl UnitProvider for CountingProvider {
    /// Counts status lookups so rejected requests can prove provider bypass.
    async fn system_state(&self, _scope: UnitScope) -> Result<String, crate::errors::AppError> {
        self.system_state_calls.fetch_add(1, Ordering::SeqCst);
        Ok("running".to_string())
    }

    /// Counts service-list calls so invalid envelopes can prove provider bypass.
    async fn list_service_units(
        &self,
        _scope: UnitScope,
    ) -> Result<Vec<UnitStatus>, crate::errors::AppError> {
        self.service_list_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    /// Returns no logs because rate-limit routing tests do not inspect them.
    async fn list_journal_logs(
        &self,
        _query: &LogQuery,
    ) -> Result<LogQueryResult, crate::errors::AppError> {
        Ok(LogQueryResult {
            entries: Vec::new(),
            total_scanned: Some(0),
            has_more: false,
        })
    }

    /// Returns no timers because rate-limit routing tests do not inspect them.
    async fn list_timer_units(
        &self,
        _scope: UnitScope,
    ) -> Result<Vec<TimerStatus>, crate::errors::AppError> {
        Ok(Vec::new())
    }
}

/// Builds a test router with an explicit limiter policy and provider.
fn app_with_rate_limit(
    requests_per_second: u32,
    burst: u32,
    unit_provider: Arc<dyn UnitProvider>,
) -> Router {
    let policy = crate::rate_limit::RateLimitPolicy::new(requests_per_second, burst)
        .expect("valid test rate-limit policy");
    let state =
        AppState::new_with_rate_limit("token-1234567890ab".to_string(), unit_provider, policy);
    build_app(state)
}

/// Builds a request for a route that requires no request body.
fn empty_request(path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .body(Body::empty())
        .expect("request build")
}

/// Verifies the default-sized burst admits exactly twenty immediate requests.
#[tokio::test]
async fn global_rate_limit_exhausts_burst_with_stable_http_error() {
    let app = app_with_rate_limit(1, 20, Arc::new(MockProvider));

    for _ in 0..20 {
        let response = app
            .clone()
            .oneshot(empty_request("/health"))
            .await
            .expect("request execution");
        assert_eq!(response.status(), StatusCode::OK);
    }

    let limited_mcp_request = Request::builder()
        .uri("/mcp")
        .method("POST")
        .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
        ))
        .expect("rate-limited MCP request build");
    let response = app
        .oneshot(limited_mcp_request)
        .await
        .expect("request execution");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    assert_eq!(
        body,
        r#"{"code":"rate_limit_exceeded","message":"rate limit exceeded","details":{}}"#
    );
}

/// Verifies every route class consumes one budget before downstream work.
#[tokio::test]
async fn all_route_and_authentication_classes_share_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let service_list_calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(CountingProvider {
        system_state_calls: Arc::clone(&calls),
        service_list_calls,
    });
    let app = app_with_rate_limit(1, 5, provider);

    let public = app
        .clone()
        .oneshot(empty_request("/health"))
        .await
        .expect("public request");
    assert_eq!(public.status(), StatusCode::OK);

    let unauthenticated = app
        .clone()
        .oneshot(empty_request("/systemd/system/status"))
        .await
        .expect("unauthenticated request");
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let invalid_request = Request::builder()
        .uri("/systemd/system/status")
        .header(header::AUTHORIZATION, "Bearer invalid-credential")
        .body(Body::empty())
        .expect("invalid-credential request build");
    let invalid = app
        .clone()
        .oneshot(invalid_request)
        .await
        .expect("invalid-credential request");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);

    let unmatched = app
        .clone()
        .oneshot(empty_request("/not-a-route"))
        .await
        .expect("unmatched request");
    assert_eq!(unmatched.status(), StatusCode::NOT_FOUND);

    let authenticated_request = Request::builder()
        .uri("/systemd/system/status")
        .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
        .body(Body::empty())
        .expect("authenticated request build");
    let authenticated = app
        .clone()
        .oneshot(authenticated_request)
        .await
        .expect("authenticated request");
    assert_eq!(authenticated.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let rejected_request = Request::builder()
        .uri("/systemd/system/status")
        .header(header::AUTHORIZATION, "Bearer invalid-after-exhaustion")
        .body(Body::empty())
        .expect("rejected request build");
    let rejected = app
        .oneshot(rejected_request)
        .await
        .expect("rejected request");
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Verifies separately constructed applications never share limiter state.
#[tokio::test]
async fn fresh_application_instances_have_independent_buckets() {
    let first = app_with_rate_limit(1, 1, Arc::new(MockProvider));
    let second = app_with_rate_limit(1, 1, Arc::new(MockProvider));

    assert_eq!(
        first
            .clone()
            .oneshot(empty_request("/health"))
            .await
            .expect("first app request")
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        first
            .oneshot(empty_request("/health"))
            .await
            .expect("first app rejection")
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        second
            .oneshot(empty_request("/health"))
            .await
            .expect("second app request")
            .status(),
        StatusCode::OK
    );
}

/// Calls one monitoring tool through the authenticated MCP endpoint and returns its envelope.
async fn call_monitoring_tool(
    app: &Router,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                .body(Body::from(
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": 321, "method": "tools/call",
                        "params": {"name": name, "arguments": arguments}
                    })
                    .to_string(),
                ))
                .expect("request build"),
        )
        .await
        .expect("request execution");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

/// Validates scope spellings and labels explicit user-manager results across the systemd tools.
#[tokio::test]
async fn systemd_tools_resolve_explicit_scopes() {
    use serde_json::json;

    for (name, rows) in [
        ("list_services", "services"),
        ("list_timers", "timers"),
        ("get_unit_status", "status"),
    ] {
        let app = app_with_provider(Arc::new(SelectedAccountProvider));
        for arguments in [
            json!({"unit": "shared.service"}),
            json!({"unit": "shared.service", "scope": "both"}),
            json!({"unit": "shared.service", "scope": "All"}),
            json!({"unit": "shared.service",  "scope": " all "}),
            json!({"unit": "shared.service", "scope": "apps "}),
            json!({"unit": "shared.service", "scope": "1000"}),
            json!({"unit": "shared.service", "scope": "unix:path=/run/user/1000/bus"}),
        ] {
            let response = call_monitoring_tool(&app, name, arguments).await;
            assert_eq!(response["error"]["data"]["code"], "invalid_scope");
        }
        for (requested, scope, account) in [
            ("system", "system", None),
            ("user", "user", None),
            (" SYSTEM ", "system", None),
            (" UsEr ", "user", None),
            ("apps", "user", Some("apps")),
            ("Apps", "user", Some("Apps")),
            ("media", "user", Some("media")),
        ] {
            let response = call_monitoring_tool(
                &app,
                name,
                json!({
                    "scope": requested, "unit": "shared.service"
                }),
            )
            .await;
            let content = &response["result"]["structuredContent"];
            let row = if rows == "status" {
                &content[rows]
            } else {
                &content[rows][0]
            };
            assert_eq!(row["scope"], scope);
            assert_eq!(
                row.get("account").and_then(serde_json::Value::as_str),
                account
            );
            if rows != "status" {
                assert_eq!(
                    content.get("account").and_then(serde_json::Value::as_str),
                    account
                );
            }
        }
    }
    let app = app_with_provider(Arc::new(SelectedAccountProvider));
    for (name, summary_rows) in [
        ("list_services", "failed_units"),
        ("list_timers", "failed_or_problem_timers"),
    ] {
        let response =
            call_monitoring_tool(&app, name, json!({"scope": "apps", "summary": true})).await;
        assert_eq!(response["result"]["structuredContent"]["account"], "apps");
        assert_eq!(
            response["result"]["structuredContent"]["summary"][summary_rows][0]["account"],
            "apps"
        );
    }
}

/// Rejects an unconfigured account uniformly across all three tool entry points.
#[tokio::test]
async fn explicit_user_scope_unavailable_has_one_public_error() {
    use serde_json::json;

    let app = app_with_provider(Arc::new(crate::systemd_client::DbusSystemdClient::new()));
    for name in ["list_services", "list_timers", "get_unit_status"] {
        let body = call_monitoring_tool(
            &app,
            name,
            json!({"scope": "apps", "unit": "shared.service"}),
        )
        .await;
        assert_eq!(
            body["error"],
            json!({
                "code": -32602,
                "message": "Invalid params",
                "data": {
                    "code": "user_scope_unavailable",
                    "message": "Requested user scope is unavailable",
                    "details": {}
                }
            })
        );
    }
}

/// Checks that real provider authorization runs before any journal or startup lookup.
#[tokio::test]
async fn restricted_journal_rejects_unapproved_queries_before_provider_io() {
    use crate::systemd_client::DbusSystemdClient;
    use serde_json::json;

    let policy = crate::policy::Policy::parse(br#"{"version":1,"users":{"apps":{"units":{"approved.service":["logs"],"readonly.service":["read"]}},"media":{}}}"#).unwrap();
    let provider = DbusSystemdClient::new().with_policy(Some(policy));
    let app = app_with_provider(Arc::new(provider));

    for (scope, unit) in [
        ("system", Some("approved.service")),
        ("user", Some("approved.service")),
        ("all", Some("unapproved.service")),
        ("apps", Some("readonly.service")),
        ("apps", Some("Approved.service")),
        ("apps", Some("dependency.service")),
        ("media", Some("approved.service")),
        ("other", Some("approved.service")),
    ] {
        let response = call_monitoring_tool(
            &app,
            "list_logs",
            json!({
                "scope": scope, "unit": unit, "start_utc": "2026-02-27T00:00:00Z",
                "end_utc": "2026-02-27T01:00:00Z", "summary": true, "cursor": "untrusted-cursor"
            }),
        )
        .await;
        assert_eq!(
            response["error"]["data"]["code"], "unit_access_denied",
            "{scope}/{unit:?}"
        );
    }
    let response = call_monitoring_tool(
        &app,
        "list_logs",
        json!({
            "scope": "apps", "unit": "dependency.service", "since_last_start": true,
            "end_utc": "2026-02-27T01:00:00Z"
        }),
    )
    .await;
    assert_eq!(response["error"]["data"]["code"], "unit_access_denied");
    let response = call_monitoring_tool(
        &app,
        "get_unit_status",
        json!({
            "scope": "apps", "unit": "dependency.service"
        }),
    )
    .await;
    assert_eq!(response["error"]["data"]["code"], "unit_access_denied");
}

/// Keeps the recent-log resource available with an empty result under a deny-all policy.
#[tokio::test]
async fn policy_without_log_grants_returns_empty_recent_resource() {
    use crate::systemd_client::DbusSystemdClient;
    use serde_json::json;

    let app = app_with_provider(Arc::new(DbusSystemdClient::new().with_policy(Some(
        crate::policy::Policy::parse(br#"{"version":1}"#).unwrap(),
    ))));
    for (method, params) in [
        ("resources/list", json!({})),
        ("resources/read", json!({"uri":"resource://logs/recent"})),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .method("POST")
                    .header(header::AUTHORIZATION, "Bearer token-1234567890ab")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if method == "resources/list" {
            let resources = reply["result"]["resources"].as_array().unwrap();
            assert!(
                resources
                    .iter()
                    .any(|resource| resource["uri"] == "resource://logs/recent")
            );
        } else {
            let content = reply["result"]["contents"][0]["text"].as_str().unwrap();
            let content: serde_json::Value = serde_json::from_str(content).unwrap();
            assert_eq!(content["logs"], json!([]));
        }
    }
}

/// Checks that real provider authorization rejects control without an exact explicit grant.
#[tokio::test]
async fn control_requires_an_explicit_manage_permission() {
    use crate::{policy::Policy, systemd_client::DbusSystemdClient};
    use serde_json::json;
    let policy = Policy::parse(br#"{"version":1,"system":{"units":{"read.service":["read","logs"]}},"users":{"apps":{"units":{"managed.service":["manage"]}}}}"#).unwrap();
    let legacy = app_with_provider(Arc::new(DbusSystemdClient::new()));
    let restricted =
        app_with_provider(Arc::new(DbusSystemdClient::new().with_policy(Some(policy))));
    for (app, scope, unit) in [
        (&legacy, "system", "read.service"),
        (&restricted, "system", "read.service"),
        (&restricted, "system", "managed.service"),
        (&restricted, "user", "managed.service"),
        (&restricted, "apps", "Managed.service"),
    ] {
        let reply = call_monitoring_tool(
            app,
            "manage_unit",
            json!({"scope": scope, "unit": unit, "action":"restart"}),
        )
        .await;
        assert_eq!(reply["error"]["data"]["code"], "unit_manage_denied");
    }
    let reply = call_monitoring_tool(
        &restricted,
        "manage_unit",
        json!({"scope":"apps","unit":"managed.service","action":"enable"}),
    )
    .await;
    assert_eq!(reply["error"]["data"]["code"], "invalid_action");
    let reply = call_monitoring_tool(
        &restricted,
        "get_unit_status",
        json!({"scope":"apps","unit":"managed.service"}),
    )
    .await;
    assert_eq!(reply["error"]["data"]["code"], "unit_access_denied");
}

/// Aggregate and named log scopes require a policy, and the old spelling is rejected.
#[tokio::test]
async fn log_scope_all_requires_policy_and_replaces_both() {
    use crate::{policy::Policy, systemd_client::DbusSystemdClient};
    use serde_json::json;
    let legacy = app_with_provider(Arc::new(DbusSystemdClient::new()));
    let policy = Policy::parse(br#"{"version":1,"users":{"apps":{}}}"#).unwrap();
    let configured =
        app_with_provider(Arc::new(DbusSystemdClient::new().with_policy(Some(policy))));
    for (app, scope, permitted) in [
        (&legacy, "all", false),
        (&legacy, "apps", false),
        (&configured, "both", false),
        (&configured, " AlL ", true),
        (&configured, "apps", true),
    ] {
        let reply = call_monitoring_tool(
            app,
            "list_logs",
            json!({
                "scope":scope, "start_utc":"2026-02-27T00:00:00Z", "end_utc":"2026-02-27T01:00:00Z"
            }),
        )
        .await;
        if permitted {
            assert_eq!(reply["result"]["structuredContent"]["logs"], json!([]));
        } else {
            assert_eq!(reply["error"]["data"]["code"], "invalid_scope");
        }
    }
}
