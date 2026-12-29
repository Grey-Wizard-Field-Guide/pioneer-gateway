//! Local-only HTTP/JSON server binary for Pioneer Hub (`127.0.0.1:$PORT`, default 8450).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
#[cfg(feature = "hub_workflow_clarity")]
use std::sync::Arc;

use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[cfg(feature = "hub_workflow_clarity")]
use pioneer_hub_server::http::SystemClock;
use pioneer_hub_server::http::{HubState, router_on_port};
use pioneer_hub_server::live::LiveProbeConfig;
#[cfg(feature = "hub_workflow_clarity")]
use pioneer_hub_server::projection::PROJECTION_SCHEMA_VERSION;
use pioneer_hub_server::seed::seed_pioneer_0_1_0;

#[derive(Debug, Parser)]
#[command(name = "pioneer-hub-server", about = "Pioneer Hub local HTTP/JSON API server")]
struct Cli {
    /// Local host address to bind (local-only default: 127.0.0.1).
    #[arg(long, env = "PIONEER_HUB_HOST", default_value = "127.0.0.1")]
    host: IpAddr,

    /// Port to listen on (reads $PORT when set, defaults to 8450).
    #[arg(long, env = "PORT", default_value_t = 8450)]
    port: u16,

    /// Root data directory storing `projects/<slug>/events-*.jsonl` and `index.sqlite`.
    #[arg(long, env = "PIONEER_HUB_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Seed `<data-dir>/projects/pioneer/events-0001.jsonl` with the sample dataset.
    #[arg(long, default_value_t = false)]
    seed: bool,

    /// Optional override for `~/.local/share/pioneer-chat`.
    #[arg(long, env = "PIONEER_CHAT_DIR")]
    pioneer_chat_dir: Option<PathBuf>,

    /// Optional directory containing `to-*/` mailboxes to probe for open mail counts.
    #[arg(long, env = "PIONEER_MESSAGING_DIR")]
    messaging_dir: Option<PathBuf>,

    /// Optional directory serving the built Dioxus web bundle at `/` (with SPA fallback).
    #[arg(long, env = "PIONEER_HUB_STATIC_DIR")]
    static_dir: Option<PathBuf>,
}

fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local/share/pioneer-hub")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("pioneer_hub_server=info,tower_http=info")),
        )
        .init();

    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(default_data_dir);

    if cli.seed {
        let report = seed_pioneer_0_1_0(&data_dir)?;
        tracing::info!(
            project_dir = %report.project_dir.display(),
            already_seeded = report.already_seeded,
            events_written = report.events_written,
            last_seq = report.last_seq,
            "seed complete"
        );
    }

    let mut live_config = LiveProbeConfig::default();
    if let Some(dir) = cli.pioneer_chat_dir {
        live_config.pioneer_chat_dir = dir;
    }
    if let Some(dir) = cli.messaging_dir {
        live_config.messaging_dir = dir;
    }

    #[cfg(feature = "hub_workflow_clarity")]
    let workflow = std::env::var("HUB_WORKFLOW_CLARITY").as_deref() == Ok("1");
    #[cfg(feature = "hub_workflow_clarity")]
    let (mut state, reports) = {
        let exclusive = HubState::recover_workflow(&data_dir, workflow)?;
        HubState::open_with_lock(
            &data_dir,
            exclusive,
            PROJECTION_SCHEMA_VERSION,
            live_config,
            Arc::new(SystemClock),
        )?
    };
    #[cfg(not(feature = "hub_workflow_clarity"))]
    let (mut state, reports) = HubState::open(&data_dir, live_config)?;
    if let Some(path) = std::env::var_os("HUB_DEV_PROJECT_CREATION_KEY_FILE") {
        state.enable_project_creation(std::fs::read_to_string(path)?.trim().to_owned())?;
    }
    for (slug, report) in &reports {
        tracing::info!(
            project = %slug,
            rebuilt = report.rebuilt_from_scratch,
            events_applied = report.events_applied,
            last_seq = report.last_applied_seq,
            "projection synced"
        );
    }

    let host = if cli.host.is_unspecified() {
        tracing::warn!("refusing wildcard bind; pinning to 127.0.0.1");
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        cli.host
    };
    let addr = SocketAddr::new(host, cli.port);
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let _ = state.update_lock_owner(addr.port(), "standalone");
    tracing::info!(
        %addr,
        data_dir = %data_dir.display(),
        static_dir = ?cli.static_dir,
        "pioneer-hub-server listening"
    );

    #[cfg(feature="priority_ranking")]
    if std::env::var("HUB_PRIORITY_RANKING").as_deref()==Ok("1") {
        let config = std::env::var_os("HUB_PRIORITY_SCORING_KEYS_FILE").map(PathBuf::from);
        if config.is_none() {
            tracing::warn!("No scoring key file configured. Priorities are read only.");
        }
        if let Err(err) = state.enable_ranking(config) {
            tracing::error!(%err, "Priorities disabled. Check the private scoring configuration and rating logs. Hub will continue without ranking.");
        }
    }
    #[cfg(feature="hub_workflow_clarity")]
    if workflow {state.enable_workflow(std::env::var_os("HUB_WORKFLOW_OWNER_KEYS_FILE").map(PathBuf::from))?;}
    let app = router_on_port(state, cli.static_dir, addr.port());
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
