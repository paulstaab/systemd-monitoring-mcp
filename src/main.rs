use std::sync::Arc;

use systemd_monitoring_mcp::{
    AppState, build_app,
    config::Config,
    logging,
    policy::Policy,
    systemd_client::{DbusSystemdClient, ensure_systemd_available},
};
use tracing::info;

#[tokio::main]
/// Process entrypoint: validates configuration and systemd, builds shared state,
/// and starts the rate-limited Axum server.
///
/// Installs the account allowlist and the process-wide rate limit.
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    logging::init_logging();

    let policy = load_policy_argument()?;
    let config = Config::from_env()?;
    ensure_systemd_available().await?;

    let bind_socket = config.bind_socket()?;
    let rate_limit_policy = config.rate_limit_policy();
    let state = AppState::new_with_rate_limit(
        config.api_token,
        Arc::new(DbusSystemdClient::with_user_accounts(config.user_accounts).with_policy(policy)),
        rate_limit_policy,
    );
    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(bind_socket).await?;

    info!(
        bind_addr = %config.bind_addr,
        bind_port = config.bind_port,
        rate_limit_requests_per_second = config.rate_limit_requests_per_second,
        rate_limit_burst = config.rate_limit_burst,
        "server starting"
    );

    axum::serve(listener, app.into_make_service()).await?;
    Ok(())
}

/// Loads an optional startup policy. Explicit paths and malformed arguments fail closed.
fn load_policy_argument() -> Result<Option<Policy>, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => Ok(None),
        (Some(flag), Some(path), None) if flag == "--policy-file" => {
            Policy::load(std::path::Path::new(&path)).map(Some)
        }
        _ => Err("usage: systemd-monitoring-mcp [--policy-file PATH]".into()),
    }
}
