mod access;
mod auth;
mod config;
mod paths;
mod storage;
mod throttle;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use config::{Config, Port, Security};
use libunftp::{
    ServerBuilder,
    options::{ActivePassiveMode, FtpsRequired, Shutdown, SiteMd5},
};
use std::{io::BufRead, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
    task::JoinSet,
};
use tracing::{Level, info, warn};
use tracing_subscriber::{EnvFilter, Layer, filter::filter_fn, prelude::*};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);

/// FTP and FTPS server that stores files in a local directory or S3-compatible storage.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Configuration file
    #[arg(short, long, default_value = "ftpserver.yaml", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server (the default)
    Run,
    /// Check the configuration, certificate and storage access, then exit
    Check,
    /// Read a password from standard input and print its hash
    HashPassword,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Some(Command::HashPassword)) {
        return print_password_hash();
    }

    // Without spans: libunftp's contain a dump of the whole session, storage settings included.
    // Without its warnings about refused logins either: `auth` logs those, and stops during a ban.
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_filter(filter_fn(|metadata| {
                    !metadata.is_span()
                        && !(*metadata.level() == Level::WARN
                            && metadata.target() == "libunftp::server::controlchan::commands::pass")
                })),
        )
        .init();
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .ok()
        .context("TLS provider already installed")?;

    opendal::install_default();

    let config = Config::load(&cli.config)?;
    // Two threads are plenty for a server that mostly waits, and keep memory use low.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(run(config, matches!(cli.command, Some(Command::Check))))
}

fn print_password_hash() -> Result<()> {
    let mut password = String::new();
    std::io::stdin().lock().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    ensure!(!password.is_empty(), "no password on standard input");
    println!("{}", auth::hash_password(password)?);
    Ok(())
}

async fn run(config: Config, check_only: bool) -> Result<()> {
    let accounts = Arc::new(auth::Accounts::new(&config)?);
    let op = storage::connect(&config.storage)?;
    op.check().await.context("cannot list the storage")?;

    let (stop, stopped) = watch::channel(false);
    let mut servers = Vec::new();
    for port in &config.ports {
        servers.push((
            port,
            build_server(&config, port, &accounts, &op, stopped.clone())
                .with_context(|| format!("port {}", port.port))?,
        ));
    }
    if check_only {
        println!("Configuration, certificate and storage are OK.");
        return Ok(());
    }

    storage::discard_partial_uploads(&config.storage)?;
    // Uploads still work without these, so read-only storage is not fatal.
    if let Err(err) = storage::create_account_dirs(&op, accounts.users()).await {
        warn!("could not create account directories: {err:#}");
    }

    let mut running = JoinSet::new();
    for (port, server) in servers {
        let address = port.socket_addr();
        let listener = TcpListener::bind(address)
            .await
            .with_context(|| format!("cannot listen on {address}"))?;
        info!(%address, security = ?port.security, "listening");
        running.spawn(server.listen_with_listener(listener));
    }

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
        Some(result) = running.join_next() => {
            result?.context("listener failed")?;
            anyhow::bail!("listener stopped unexpectedly");
        }
    }
    info!("shutting down");
    stop.send_replace(true);
    while let Some(result) = running.join_next().await {
        if let Err(err) = result? {
            warn!("transfers were interrupted by shutdown: {err}");
        }
    }
    Ok(())
}

fn build_server(
    config: &Config,
    port: &Port,
    accounts: &Arc<auth::Accounts>,
    op: &opendal::Operator,
    mut stopped: watch::Receiver<bool>,
) -> Result<libunftp::Server<storage::Bucket, auth::User>> {
    let op = op.clone();
    let transfer_timeout = Duration::from_secs(config.transfer_timeout_seconds);
    let mut builder = ServerBuilder::with_user_detail_provider(
        Box::new(move || storage::Bucket::new(op.clone(), transfer_timeout)),
        accounts.clone(),
    )
    .authenticator(accounts.clone())
    // The library wants a 'static string, and this runs once per port.
    .greeting(Box::leak(config.welcome_message.clone().into_boxed_str()))
    .idle_session_timeout(config.idle_timeout_seconds)
    .passive_ports(config.passive.port_range()?)
    .active_passive_mode(if config.active_mode {
        ActivePassiveMode::ActiveAndPassive
    } else {
        ActivePassiveMode::PassiveOnly
    })
    .sitemd5(SiteMd5::None)
    .shutdown_indicator(async move {
        let _ = stopped.wait_for(|stop| *stop).await;
        Shutdown::new().grace_period(SHUTDOWN_GRACE)
    });

    if let Some(host) = &config.passive.host {
        builder = builder.passive_host(host.as_str());
    }
    if port.security != Security::None
        && let Some(tls) = &config.tls
    {
        builder = builder
            .ftps(tls.certificate_file.clone(), tls.private_key_file.clone())
            .ftps_session_reuse(tls.require_session_reuse);
    }
    if port.security == Security::StarttlsRequired {
        builder = builder.ftps_required(FtpsRequired::All, FtpsRequired::All);
    }
    Ok(builder.build()?)
}
