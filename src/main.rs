mod body;
mod catalog;
mod config;
mod ddns;
mod error;
mod http;
mod instance;
mod json_stream;
mod logger;
mod lora;
mod management;
mod manager;
mod model_presets;
mod runtime;
mod shutdown;
mod splash_output;
mod stats;
mod transform;
mod tunnel;
mod wireguard_admin;
mod wireguard_helper;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use config::{Config, LOCAL_LISTEN_HOST, resolve_config_path};
use logger::Logger;
use manager::Manager;
use serde_json::json;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::watch;

#[derive(Parser, Debug)]
#[command(
    name = "freeside",
    version,
    about = "OpenAI-compatible model router for Splash"
)]
struct Cli {
    /// Path to the configuration file
    #[arg(long, global = true, value_name = "PFAD")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Proxy starten
    Serve,
    /// Validate or reload the configuration file
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Check configuration and environment
    Doctor {
        /// Output format (human text for terminals, JSON for machines)
        #[arg(long, value_enum, default_value_t = DoctorFormat::Human)]
        format: DoctorFormat,
    },
    /// Manage dynamic DNS updates
    Ddns {
        #[command(subcommand)]
        action: DdnsCommand,
    },
    /// Manage the model catalog (models.json)
    Models {
        #[command(subcommand)]
        action: ModelsCliCommand,
    },
    /// Inspect and manage runtime dependencies (Splash, models)
    Deps {
        #[command(subcommand)]
        action: DepsCommand,
    },
    /// Manage WireGuard-compatible tunnel peers and status
    Wireguard {
        #[command(subcommand)]
        action: WireguardCommand,
    },
    /// Manage the LaunchAgent (macOS)
    Service {
        #[command(subcommand)]
        action: ServiceCommand,
    },
    /// Privileged WireGuard tunnel helper (internal)
    #[command(hide = true)]
    WireguardHelper {
        #[command(subcommand)]
        action: WireguardHelperCommand,
    },
}

#[derive(Subcommand, Debug)]
enum WireguardHelperCommand {
    Install {
        #[arg(long)]
        client_uid: Option<u32>,
        #[arg(long)]
        elevated: bool,
    },
    Uninstall {
        #[arg(long)]
        elevated: bool,
    },
    Run {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        allowed_uid: u32,
        #[arg(long)]
        tools_dir: PathBuf,
    },
    /// Read the helper's current tunnel status as JSON (internal)
    Status,
    /// Stop only the server tunnel (internal)
    StopServer,
    /// Apply a client tunnel request from JSON on stdin (internal)
    ClientApply,
    /// Stop a client tunnel (internal)
    ClientStop {
        #[arg(long)]
        id: String,
    },
    /// Show a client tunnel's status as JSON (internal)
    ClientStatus {
        #[arg(long)]
        id: String,
    },
}

#[derive(Subcommand, Debug)]
enum WireguardCommand {
    /// Show interface, peers, handshakes and traffic (read-only)
    Status {
        /// Print the status as JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage tunnel peers
    Peer {
        #[command(subcommand)]
        action: WireguardPeerCommand,
    },
    /// Print the server's wg setconf configuration (contains the server key)
    ServerConfig {
        /// Write the configuration to a 0600 file instead of stdout
        #[arg(long, value_name = "PFAD")]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum WireguardPeerCommand {
    /// List configured peers (never shows private or preshared keys)
    List,
    /// Create a peer and print its WireGuard client configuration
    Add {
        /// Peer name (letters, digits, '-', '_', '.')
        name: String,
        /// Optional note (e.g. whose device this is)
        #[arg(long)]
        note: Option<String>,
        /// Force a preshared key for this peer
        #[arg(long, conflicts_with = "no_psk")]
        psk: bool,
        /// Do not use a preshared key for this peer
        #[arg(long)]
        no_psk: bool,
    },
    /// Rotate a peer's keys and print its new configuration
    Rotate { name: String },
    /// Remove a peer
    Remove { name: String },
    /// Show a peer's `.conf` (contains the private key)
    Conf { name: String },
    /// Show a peer's canonical `freeside-tunnel` JSON profile (contains the private key)
    Profile { name: String },
    /// Show a peer's profile as a QR code (PNG with --output, terminal otherwise)
    Qr {
        name: String,
        /// Write a PNG QR code (mode 0600)
        #[arg(long, value_name = "PFAD")]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum DdnsCommand {
    /// Show the current public IP without sending an update
    Check,
    /// Check the IP and update the DDNS record when it changed
    Update {
        /// Send the update even when the IP is unchanged
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigCommand {
    /// Validate config.json together with the managed peer data
    Validate,
    /// Validate, then send SIGHUP to the running server to reload hot settings
    Reload,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DoctorFormat {
    Human,
    Json,
}

#[derive(Subcommand, Debug)]
enum ModelsCliCommand {
    /// List configured models with their stable keys
    List,
    /// List curated model presets
    Presets,
    /// Add a curated model preset to models.json
    AddPreset {
        /// Preset ID
        preset: String,
        /// Override the preset display name
        #[arg(long)]
        name: Option<String>,
        /// Override the preset aliases
        #[arg(long = "alias")]
        aliases: Vec<String>,
        /// Make this the default model
        #[arg(long)]
        default: bool,
    },
    /// Add a model to models.json
    Add {
        /// Hugging Face model id (as used by Splash, e.g. unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL)
        id: String,
        /// Display name (defaults to the model id)
        #[arg(long)]
        name: Option<String>,
        /// Additional client alias (repeatable)
        #[arg(long = "alias")]
        aliases: Vec<String>,
        /// Extra argument passed to Splash (repeatable)
        #[arg(long = "arg")]
        args: Vec<String>,
        /// Extra environment variable KEY=VALUE (repeatable, legacy only)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Generation default temperature (0–2)
        #[arg(long)]
        temperature: Option<f64>,
        /// Generation default top-p (0–1)
        #[arg(long = "top-p")]
        top_p: Option<f64>,
        /// Generation default top-k
        #[arg(long = "top-k")]
        top_k: Option<u64>,
        /// LoRA repository ID
        #[arg(long = "lora-id")]
        lora_id: Option<String>,
        /// LoRA revision
        #[arg(long = "lora-revision")]
        lora_revision: Option<String>,
        /// LoRA local path
        #[arg(long = "lora-path")]
        lora_path: Option<PathBuf>,
        /// Make this the default model
        #[arg(long)]
        default: bool,
    },
    /// Rename a model or replace its aliases
    Rename {
        /// Model key, name or alias
        model: String,
        #[arg(long)]
        name: Option<String>,
        /// Replace aliases (repeatable; pass --clear-aliases to remove all)
        #[arg(long = "alias")]
        aliases: Vec<String>,
        #[arg(long)]
        clear_aliases: bool,
    },
    /// Set the default model
    Default {
        /// Model key, name or alias
        model: String,
    },
    /// Remove a model from the catalog (keeps its weights)
    Remove {
        /// Model key, name or alias
        model: String,
        /// Default model when removing the current default
        #[arg(long)]
        new_default: Option<String>,
    },
    /// Delete the weights of a previously removed model (asks for confirmation)
    DeleteWeights {
        /// Model key of the removed catalog entry
        key: String,
        /// Skip the interactive confirmation (for scripts)
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum DepsCommand {
    /// List runtime dependencies and the local models
    List,
    /// Check runtime dependencies and report problems
    Doctor,
    /// Show the directory the bundled Splash payloads are installed into
    SplashDir,
    /// Show the local models and their sizes
    Models {
        #[command(subcommand)]
        action: Option<ModelsCommand>,
    },
    /// Install a bundled Splash payload from a .tar.gz archive
    Install {
        /// Path to the payload archive (defaults to the bundled splash-payload.tar.gz)
        archive: Option<PathBuf>,
    },
    /// Update to a new Splash payload and remove the superseded versions
    Update {
        /// Path to the payload archive (defaults to the bundled splash-payload.tar.gz)
        archive: Option<PathBuf>,
    },
    /// Remove an installed Splash payload
    Remove {
        /// The payload version to remove
        version: String,
    },
}

#[derive(Subcommand, Debug)]
enum ModelsCommand {
    /// Remove a model from the Splash model store and its unpinned cache blobs
    Remove {
        /// The model id as shown by `freeside deps models`
        id: String,
        /// Skip the interactive confirmation (for scripts)
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// Generate the LaunchAgent plist (does not install it automatically)
    Install {
        /// Overwrite an existing plist
        #[arg(long)]
        force: bool,
    },
    /// Start the LaunchAgent (bootstrap if not loaded)
    Start,
    /// Stop the LaunchAgent (bootout if loaded)
    Stop,
    /// Restart the LaunchAgent
    Restart,
    /// Show whether the LaunchAgent is loaded
    Status,
    /// Remove the LaunchAgent (keeps configuration and state)
    Uninstall,
}

fn main() {
    let cli = Cli::parse();
    let config_path = resolve_config_path(cli.config.as_deref());
    let result = match cli.command {
        Command::Serve => tokio::runtime::Runtime::new()
            .context("Tokio-Runtime starten")
            .and_then(|rt| rt.block_on(serve(config_path))),
        Command::Config { action } => config_command(config_path, action),
        Command::Ddns { action } => tokio::runtime::Runtime::new()
            .context("Tokio-Runtime starten")
            .and_then(|rt| rt.block_on(ddns_command(config_path, action))),
        Command::Models { action } => tokio::runtime::Runtime::new()
            .context("Tokio-Runtime starten")
            .and_then(|rt| rt.block_on(models_command(config_path, action))),
        Command::Deps { action } => deps(config_path, action),
        Command::Wireguard { action } => tokio::runtime::Runtime::new()
            .context("Tokio-Runtime starten")
            .and_then(|rt| rt.block_on(wireguard_command(config_path, action))),
        Command::Doctor { format } => doctor(config_path, format),
        Command::Service { action } => service(config_path, action),
        Command::WireguardHelper { action } => match action {
            WireguardHelperCommand::Install {
                client_uid,
                elevated,
            } => wireguard_helper::install_helper(client_uid, elevated),
            WireguardHelperCommand::Uninstall { elevated } => {
                wireguard_helper::uninstall_helper(elevated)
            }
            WireguardHelperCommand::Run {
                socket,
                allowed_uid,
                tools_dir,
            } => wireguard_helper::run_helper(socket, allowed_uid, tools_dir),
            WireguardHelperCommand::Status => (|| -> Result<()> {
                let value = wireguard_helper::helper_overall_status()?;
                println!("{}", serde_json::to_string(&value)?);
                Ok(())
            })(),
            WireguardHelperCommand::StopServer => (|| -> Result<()> {
                let value = wireguard_helper::stop_tunnel()?;
                println!("{}", serde_json::to_string(&value)?);
                Ok(())
            })(),
            WireguardHelperCommand::ClientApply => (|| -> Result<()> {
                let mut input = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
                let request: wireguard_helper::ClientTunnelRequest =
                    serde_json::from_str(&input).context("invalid client tunnel JSON")?;
                let value = wireguard_helper::client_apply(&request)?;
                println!("{}", serde_json::to_string(&value)?);
                Ok(())
            })(),
            WireguardHelperCommand::ClientStop { id } => (|| -> Result<()> {
                let value = wireguard_helper::client_stop(&id)?;
                println!("{}", serde_json::to_string(&value)?);
                Ok(())
            })(),
            WireguardHelperCommand::ClientStatus { id } => (|| -> Result<()> {
                let value = wireguard_helper::client_status(&id)?;
                println!("{}", serde_json::to_string(&value)?);
                Ok(())
            })(),
        },
    };
    if let Err(err) = result {
        eprintln!("Error: {err:#}");
        std::process::exit(1);
    }
}

async fn serve(config_path: PathBuf) -> Result<()> {
    let cfg = Arc::new(Config::load(&config_path)?);
    if cfg.catalog.ensure_persisted()? {
        let log = Logger::new(cfg.splash.log_file.clone());
        log.info(
            "model.catalog.migrated",
            &format!(
                "Migrated legacy models[] from config.json to {}",
                cfg.catalog.path().display()
            ),
        );
    }
    let state_dir = cfg
        .splash
        .state_file
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let instance_lock = instance::InstanceLock::acquire(state_dir)?;
    let management_auth = Arc::new(management::ManagementAuth::load_for_config(cfg.as_ref())?);
    let logger = Logger::new(cfg.splash.log_file.clone());
    logger.event(
        "info",
        "proxy.start",
        &format!("Freeside {} startet", env!("CARGO_PKG_VERSION")),
        Logger::with_fields(vec![
            ("configPath", json!(cfg.config_path)),
            ("instanceLock", json!(instance_lock.path())),
            ("models", json!(cfg.models().len())),
            (
                "listen",
                json!(format!("{LOCAL_LISTEN_HOST}:{}", cfg.listen.port)),
            ),
        ]),
    );

    let manager = Manager::new(cfg.clone(), logger.clone()).await;
    let ddns_cfg = cfg.ddns.clone();
    let ddns_logger = logger.clone();
    let ddns = tokio::task::spawn_blocking(move || ddns::DdnsService::new(ddns_cfg, ddns_logger))
        .await
        .map_err(|err| anyhow::anyhow!("DDNS initialization task failed: {err}"))?;
    ddns.spawn(manager.subscribe_shutdown());
    let wg_cfg = cfg.clone();
    let wg_logger = logger.clone();
    let wireguard_service = tokio::task::spawn_blocking(move || {
        tunnel::WireguardService::from_config(&wg_cfg, wg_logger)
    })
    .await
    .map_err(|err| anyhow::anyhow!("WireGuard initialization task failed: {err}"))??;
    spawn_config_reloader(
        config_path.clone(),
        ddns.clone(),
        wireguard_service.clone(),
        logger.clone(),
        manager.subscribe_shutdown(),
    );
    if let Err(err) = wireguard_service.sync_helper().await {
        logger.warn(
            "wireguard.helper_sync",
            &format!("Tunnel helper not applied: {err}"),
            serde_json::Map::new(),
        );
    }

    let local_addr = format!("{LOCAL_LISTEN_HOST}:{}", cfg.listen.port);
    let local_listener = TcpListener::bind(&local_addr)
        .await
        .with_context(|| format!("Could not bind local listener {local_addr}"))?;
    logger.info(
        "proxy.listen",
        &format!("Listening locally on {local_addr}"),
    );

    let mut wg_listener = None;
    if cfg.wireguard.enabled {
        let wg_addr = format!("{}:{}", cfg.wireguard.bind, cfg.wireguard.port);
        let listener = TcpListener::bind(&wg_addr)
            .await
            .with_context(|| format!("Could not bind WireGuard listener {wg_addr}"))?;
        logger.info(
            "proxy.listen",
            &format!(
                "Listening for WireGuard on {wg_addr} (allowlist: {} CIDRs)",
                cfg.wireguard.allowed.len()
            ),
        );
        wg_listener = Some(listener);
    }

    // A separate listener is used for explicit local-network access. It is
    // management-only, so enabling LAN management cannot expose inference or
    // the other proxy control routes on that address.
    let mut management_listener = None;
    if let Some(bind) = cfg.management.bind.as_deref() {
        let management_addr = format!("{bind}:{}", cfg.management.port);
        let listener = TcpListener::bind(&management_addr)
            .await
            .with_context(|| format!("Could not bind management listener {management_addr}"))?;
        logger.info(
            "proxy.listen",
            &format!("Listening for management API only on {management_addr}"),
        );
        management_listener = Some(listener);
    }

    let local_state = Arc::new(http::AppState {
        manager: manager.clone(),
        ddns: ddns.clone(),
        wireguard: wireguard_service.clone(),
        management_auth: management_auth.clone(),
        require_allowlist: false,
        allow_control: true,
        management_only: false,
    });
    let local_router = http::build_router(local_state);
    let wg_router = if wg_listener.is_some() {
        let wg_state = Arc::new(http::AppState {
            manager: manager.clone(),
            ddns: ddns.clone(),
            wireguard: wireguard_service.clone(),
            management_auth: management_auth.clone(),
            require_allowlist: true,
            allow_control: true,
            management_only: false,
        });
        Some(http::build_router(wg_state))
    } else {
        None
    };
    let management_router = if management_listener.is_some() {
        let management_state = Arc::new(http::AppState {
            manager: manager.clone(),
            ddns: ddns.clone(),
            wireguard: wireguard_service.clone(),
            management_auth: management_auth.clone(),
            require_allowlist: false,
            allow_control: true,
            management_only: true,
        });
        Some(http::build_router(management_state))
    } else {
        None
    };

    let (tx, rx) = watch::channel(false);
    let local_task = tokio::spawn(serve_listener(local_listener, local_router, rx.clone()));
    let wg_task = match (wg_listener, wg_router) {
        (Some(listener), Some(router)) => {
            let rx2 = rx.clone();
            Some(tokio::spawn(serve_listener(listener, router, rx2)))
        }
        _ => None,
    };
    let management_task = match (management_listener, management_router) {
        (Some(listener), Some(router)) => {
            let rx2 = rx.clone();
            Some(tokio::spawn(serve_listener(listener, router, rx2)))
        }
        _ => None,
    };

    wait_for_shutdown().await;
    logger.info("proxy.stop", "Shutdown-Signal empfangen");
    let shutdown_started = Instant::now();
    let total_budget = Duration::from_millis(
        cfg.shutdown
            .grace_ms
            .saturating_add(cfg.splash.shutdown_timeout_ms),
    ) + Duration::from_secs(5);

    // Immediately stop accepting work and reject queued requests, then ask
    // the listeners to drain in-flight requests within the grace period.
    manager.begin_shutdown().await;
    let _ = tx.send(true);

    let grace = Duration::from_millis(cfg.shutdown.grace_ms);
    let local_abort = local_task.abort_handle();
    let wg_abort = wg_task.as_ref().map(|task| task.abort_handle());
    let management_abort = management_task.as_ref().map(|task| task.abort_handle());
    let mut join_fut = Box::pin(async move {
        let local_result = local_task.await;
        let wg_result = match wg_task {
            Some(task) => Some(task.await),
            None => None,
        };
        let management_result = match management_task {
            Some(task) => Some(task.await),
            None => None,
        };
        (local_result, wg_result, management_result)
    });

    let mut listener_timeout = false;
    let joined = match tokio::time::timeout(grace, &mut join_fut).await {
        Ok(result) => Some(result),
        Err(_) => {
            logger.warn(
                "proxy.shutdown.forced",
                &format!(
                    "Grace period of {} ms expired; cancelling remaining requests and streams",
                    cfg.shutdown.grace_ms
                ),
                serde_json::Map::new(),
            );
            manager.force_shutdown().await;
            match tokio::time::timeout(Duration::from_secs(2), &mut join_fut).await {
                Ok(result) => Some(result),
                Err(_) => {
                    local_abort.abort();
                    if let Some(abort) = wg_abort {
                        abort.abort();
                    }
                    if let Some(abort) = management_abort {
                        abort.abort();
                    }
                    listener_timeout = true;
                    logger.error(
                        "proxy.shutdown.listeners_timeout",
                        "Listener tasks did not stop after forced shutdown; aborted",
                        serde_json::Map::new(),
                    );
                    None
                }
            }
        }
    };

    let remaining = total_budget.saturating_sub(shutdown_started.elapsed());
    let cleanup = if remaining.is_zero() {
        Err(())
    } else {
        tokio::time::timeout(remaining, manager.finish_shutdown())
            .await
            .map_err(|_| ())
    };
    let mut cleanup_timed_out = false;
    if cleanup.is_err() {
        cleanup_timed_out = true;
        manager.emergency_cleanup();
        logger.error(
            "proxy.shutdown.timeout",
            "Overall shutdown deadline expired; performed emergency cleanup",
            serde_json::Map::new(),
        );
    }

    if let Some((local_result, wg_result, management_result)) = joined {
        let local = local_result.context("Lokaler Listener-Task fehlgeschlagen")?;
        let _ = wg_result;
        let _ = management_result;
        local?;
    }
    if cleanup_timed_out {
        bail!(
            "shutdown exceeded its overall deadline of {} ms",
            total_budget.as_millis()
        );
    }
    if listener_timeout {
        bail!("listener tasks did not stop within the shutdown deadline");
    }
    Ok(())
}

async fn serve_listener(
    listener: TcpListener,
    router: axum::Router,
    mut rx: watch::Receiver<bool>,
) -> Result<()> {
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        if !*rx.borrow() {
            let _ = rx.changed().await;
        }
    })
    .await
    .context("Listener terminated")
}

async fn wait_for_shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn notify_running_server(cfg: &Config) -> Result<Option<u32>> {
    let state_dir = cfg
        .splash
        .state_file
        .parent()
        .unwrap_or_else(|| Path::new("."));
    let Some(pid) = instance::running_pid(state_dir)? else {
        return Ok(None);
    };
    let rc = unsafe { libc::kill(pid as i32, libc::SIGHUP) };
    if rc == 0 {
        return Ok(Some(pid));
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        return Ok(None);
    }
    Err(err).with_context(|| format!("send SIGHUP to Freeside pid {pid}"))
}

fn config_command(config_path: PathBuf, action: ConfigCommand) -> Result<()> {
    let cfg = Config::load(&config_path)?;
    tunnel::validate_managed_peers(&cfg.wireguard)?;
    match action {
        ConfigCommand::Validate => {
            println!("Configuration is valid: {}", config_path.display());
            Ok(())
        }
        ConfigCommand::Reload => match notify_running_server(&cfg)? {
            Some(pid) => {
                println!("Reload signal sent to Freeside (pid {pid}).");
                Ok(())
            }
            None => {
                println!("Freeside is not running; configuration will be read on next start.");
                Ok(())
            }
        },
    }
}

fn spawn_config_reloader(
    config_path: PathBuf,
    ddns: Arc<ddns::DdnsService>,
    wireguard: Arc<tunnel::WireguardService>,
    logger: Logger,
    mut shutdown: watch::Receiver<shutdown::ShutdownPhase>,
) {
    tokio::spawn(async move {
        let mut sighup = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        {
            Ok(signal) => signal,
            Err(err) => {
                logger.warn(
                    "config.reload_unavailable",
                    &format!("Could not register SIGHUP handler: {err}"),
                    serde_json::Map::new(),
                );
                return;
            }
        };
        loop {
            tokio::select! {
                _ = sighup.recv() => {
                    let path = config_path.clone();
                    let loaded = tokio::task::spawn_blocking(move || -> Result<Config> {
                        let cfg = Config::load(&path)?;
                        tunnel::validate_managed_peers(&cfg.wireguard)?;
                        Ok(cfg)
                    })
                    .await;
                    match loaded {
                        Ok(Ok(cfg)) => {
                            if let Err(err) = wireguard.reload_from_config(&cfg.wireguard).await {
                                logger.warn(
                                    "wireguard.reload_failed",
                                    &format!("WireGuard configuration reload failed: {err}"),
                                    serde_json::Map::new(),
                                );
                            } else if let Err(err) = wireguard.sync_helper().await {
                                logger.warn(
                                    "wireguard.helper_sync",
                                    &format!("Tunnel helper not applied after reload: {err}"),
                                    serde_json::Map::new(),
                                );
                            }
                            ddns.reload_config(cfg.ddns).await;
                            logger.info(
                                "config.reloaded",
                                "Configuration reloaded from config.json (DDNS and tunnel state applied; listener and startup settings require a restart)",
                            );
                        }
                        Ok(Err(err)) => {
                            logger.warn(
                                "config.reload_failed",
                                &format!("Configuration reload failed: {err:#}"),
                                serde_json::Map::new(),
                            );
                        }
                        Err(err) => {
                            logger.warn(
                                "config.reload_failed",
                                &format!("Configuration reload task failed: {err}"),
                                serde_json::Map::new(),
                            );
                        }
                    }
                }
                _ = crate::shutdown::wait_for_shutdown(&mut shutdown) => return,
            }
        }
    });
}

async fn ddns_command(config_path: PathBuf, action: DdnsCommand) -> Result<()> {
    let cfg = Config::load(&config_path)?;
    let logger = Logger::new(cfg.splash.log_file.clone());
    let service = ddns::DdnsService::new(cfg.ddns.clone(), logger);
    match action {
        DdnsCommand::Check => {
            let ip = service
                .check_only()
                .await
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            println!("Current IP: {ip}");
            Ok(())
        }
        DdnsCommand::Update { force } => {
            let outcome = service
                .run_once(force)
                .await
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            if outcome.updated {
                println!(
                    "DDNS updated {} -> {} (HTTP {})",
                    cfg.ddns.domain,
                    outcome.current_ip,
                    outcome
                        .http_status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "?".into())
                );
            } else {
                println!("DDNS unchanged ({})", outcome.current_ip);
            }
            Ok(())
        }
    }
}

async fn wireguard_command(config_path: PathBuf, action: WireguardCommand) -> Result<()> {
    let cfg = Config::load(&config_path)?;
    let logger = Logger::new(None);
    let service = tunnel::WireguardService::from_config(&cfg, logger)?;
    let peer_err = |err: tunnel::PeerError| anyhow::anyhow!("{err}");
    match action {
        WireguardCommand::Status { json } => {
            let status = wireguard_admin::status_json(
                &cfg.wireguard_admin,
                &cfg.wireguard,
                service.peers_json(),
            )
            .await;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_wireguard_status(&status);
            }
            Ok(())
        }
        WireguardCommand::ServerConfig { output } => {
            let conf = service.server_config().await.map_err(peer_err)?;
            if let Some(path) = output {
                let path = config::expand_home(&path.to_string_lossy());
                tunnel::write_private_file(&path, conf.as_bytes())?;
                println!(
                    "Server configuration written (mode 0600): {}",
                    path.display()
                );
            } else {
                print!("{conf}");
            }
            Ok(())
        }
        WireguardCommand::Peer { action } => match action {
            WireguardPeerCommand::List => {
                let value = service.peers_json();
                let peers = value["peers"].as_array().cloned().unwrap_or_default();
                if peers.is_empty() {
                    println!("No WireGuard peers configured.");
                } else {
                    for peer in peers {
                        let allowed = peer["allowedIps"]
                            .as_array()
                            .map(|ips| {
                                ips.iter()
                                    .filter_map(|v| v.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        let note = peer["note"].as_str().unwrap_or("");
                        let created = peer["createdAt"].as_str().unwrap_or("");
                        let psk = if peer["presharedKeySet"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        };
                        println!(
                            "{}\t{}\tpsk={}\t{}{}",
                            peer["name"].as_str().unwrap_or(""),
                            allowed,
                            psk,
                            created,
                            if note.is_empty() {
                                String::new()
                            } else {
                                format!("\t{note}")
                            }
                        );
                    }
                }
                Ok(())
            }
            WireguardPeerCommand::Add {
                name,
                note,
                psk,
                no_psk,
            } => {
                let psk_override = if psk {
                    Some(true)
                } else if no_psk {
                    Some(false)
                } else {
                    None
                };
                let enrollment = service
                    .create_peer(&name, note.as_deref(), psk_override)
                    .await
                    .map_err(peer_err)?;
                let sync_result = service.sync_helper().await;
                let _ = notify_running_server(&cfg);
                sync_result.map_err(|err| anyhow::anyhow!(err))?;
                eprintln!(
                    "Peer '{}' created ({}). Save this configuration now; the private key is shown once:",
                    enrollment.peer.name,
                    enrollment.peer.allowed_ips.join(", ")
                );
                print!("{}", enrollment.conf);
                Ok(())
            }
            WireguardPeerCommand::Rotate { name } => {
                let enrollment = service.rotate_peer(&name).await.map_err(peer_err)?;
                let sync_result = service.sync_helper().await;
                let _ = notify_running_server(&cfg);
                sync_result.map_err(|err| anyhow::anyhow!(err))?;
                eprintln!(
                    "Peer '{}' rotated ({}). Import the new configuration; the old one is no longer valid:",
                    enrollment.peer.name,
                    enrollment.peer.allowed_ips.join(", ")
                );
                print!("{}", enrollment.conf);
                Ok(())
            }
            WireguardPeerCommand::Remove { name } => {
                service.remove_peer(&name).await.map_err(peer_err)?;
                let sync_result = service.sync_helper().await;
                let _ = notify_running_server(&cfg);
                sync_result.map_err(|err| anyhow::anyhow!(err))?;
                println!("Peer '{name}' removed.");
                Ok(())
            }
            WireguardPeerCommand::Conf { name } => {
                let conf = service.peer_conf(&name).await.map_err(peer_err)?;
                print!("{conf}");
                Ok(())
            }
            WireguardPeerCommand::Profile { name } => {
                let profile = service.peer_profile(&name).await.map_err(peer_err)?;
                println!("{}", serde_json::to_string_pretty(&profile)?);
                Ok(())
            }
            WireguardPeerCommand::Qr { name, output } => {
                if let Some(path) = output {
                    let png = service.peer_qr_png(&name).await.map_err(peer_err)?;
                    let path = config::expand_home(&path.to_string_lossy());
                    tunnel::write_private_file(&path, &png)?;
                    println!("QR code written (mode 0600): {}", path.display());
                } else {
                    let conf = service.peer_conf(&name).await.map_err(peer_err)?;
                    print!("{}", tunnel::qr_terminal(&conf)?);
                }
                Ok(())
            }
        },
    }
}

fn print_wireguard_status(status: &serde_json::Value) {
    println!("Status:     {}", status["status"].as_str().unwrap_or("?"));
    println!(
        "Interface:  {} (running: {})",
        status["interface"].as_str().unwrap_or("?"),
        status["running"].as_bool().unwrap_or(false)
    );
    println!(
        "Address:    {}  ListenPort: {}  Endpoint: {}",
        status["serverAddress"].as_str().unwrap_or("–"),
        status["listenPort"],
        status["endpoint"].as_str().unwrap_or("–")
    );
    if let Some(error) = status["error"].as_str() {
        println!("Error:      {error}");
    }
    if let Some(peers) = status["peers"].as_array() {
        println!("Peers:      {}", peers.len());
        for peer in peers {
            let name = peer["name"].as_str().unwrap_or("?");
            let allowed = peer["allowedIps"]
                .as_array()
                .map(|ips| {
                    ips.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            match peer.get("runtime").filter(|value| !value.is_null()) {
                Some(runtime) => println!(
                    "  - {} {}{} handshake={} rx={} tx={}",
                    name,
                    allowed,
                    runtime["endpoint"]
                        .as_str()
                        .map(|endpoint| format!(" endpoint={endpoint}"))
                        .unwrap_or_default(),
                    runtime["latestHandshakeAt"].as_str().unwrap_or("never"),
                    runtime["transferRx"],
                    runtime["transferTx"]
                ),
                None => println!("  - {} {} (no live peer)", name, allowed),
            }
        }
    }
}

/// Directories searched for a system-wide Splash installation.
fn splash_search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            paths.push(dir);
        }
    }
    // LaunchAgents and GUI apps start with a minimal PATH that omits
    // Homebrew and per-user bin directories.
    for dir in [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        config::expand_home("~/.local/bin"),
    ] {
        if !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    paths
}

/// The dependency report for the given configuration.
///
/// The configuration is optional: `deps` must work before a config
/// exists, so a missing config falls back to the defaults.
fn dependency_report(config_path: &Path) -> runtime::DependencyReport {
    let cfg = Config::load(config_path).ok();
    let base = cfg
        .as_ref()
        .map(|c| c.dependencies.splash_dir.clone())
        .unwrap_or_else(runtime::default_base);
    let configured = cfg.as_ref().map(|c| c.splash.command.as_str());
    runtime::report(&base, configured, &splash_search_paths())
}

fn catalog_path_for_config(config_path: &Path) -> PathBuf {
    let state_file = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| {
            v.pointer("/splash/stateFile")
                .and_then(|x| x.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "~/Library/Application Support/Freeside/state.json".into());
    let state_file = config::expand_home(&state_file);
    state_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(catalog::CATALOG_FILE)
}

fn confirm_weight_deletion(what: &str) -> Result<()> {
    eprint!("Delete the weights of {what} permanently? [y/N] ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("read confirmation")?;
    let answer = answer.trim().to_lowercase();
    if answer != "y" && answer != "yes" {
        bail!("aborted; no weights were deleted");
    }
    Ok(())
}

async fn running_server_port(cfg: &Config) -> Option<u16> {
    let port = cfg.listen.port;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
        .ok()?;
    let res = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .ok()?;
    res.status().is_success().then_some(port)
}

async fn server_model_request(
    cfg: &Config,
    port: u16,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let auth = management::ManagementAuth::load_for_config(cfg)?;
    let client = reqwest::Client::new();
    let mut req = client
        .request(method, format!("http://127.0.0.1:{port}{path}"))
        .bearer_auth(auth.token());
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await.context("talk to running server")?;
    let status = res.status();
    let value: serde_json::Value = res.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        let message = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .or_else(|| value.get("message").and_then(|m| m.as_str()))
            .unwrap_or("request failed");
        bail!("{message}");
    }
    Ok(value)
}

fn parse_env_pairs(values: &[String]) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    for item in values {
        let Some((key, value)) = item.split_once('=') else {
            bail!("--env expects KEY=VALUE, got '{item}'");
        };
        if key.trim().is_empty() {
            bail!("--env expects a non-empty KEY");
        }
        out.insert(key.to_string(), value.to_string());
    }
    Ok(out)
}

fn print_model_catalog(catalog: &serde_json::Value) {
    if let Some(models) = catalog.get("models").and_then(|v| v.as_array()) {
        for m in models {
            let key = m.get("key").and_then(|v| v.as_str()).unwrap_or("?");
            let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("?");
            let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            let default = m.get("default").and_then(|v| v.as_bool()).unwrap_or(false);
            println!(
                "{key}  {name}  {id}{}",
                if default { "  (default)" } else { "" }
            );
        }
    }
    if let Some(removed) = catalog.get("removed").and_then(|v| v.as_array())
        && !removed.is_empty()
    {
        println!(
            "Removed entries (weights can be deleted with `freeside models delete-weights <key>`):"
        );
        for m in removed {
            println!(
                "  {}  {}  {}  deletedAt={}",
                m.get("key").and_then(|v| v.as_str()).unwrap_or("?"),
                m.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                m.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
                m.get("deletedAt").and_then(|v| v.as_str()).unwrap_or("?")
            );
        }
    }
}

fn cli_model_slot(cfg: &Config, value: &str) -> Result<usize> {
    cfg.resolve_checked(value)?
        .ok_or_else(|| anyhow!("model '{value}' not found"))
}

fn cli_model_key(cfg: &Config, slot: usize) -> Result<String> {
    cfg.model(slot)
        .map(|model| model.key.clone())
        .ok_or_else(|| anyhow!("model slot {slot} is no longer active"))
}

async fn models_command(config_path: PathBuf, action: ModelsCliCommand) -> Result<()> {
    let action = match action {
        ModelsCliCommand::AddPreset {
            preset,
            name,
            aliases,
            default,
        } => {
            let preset = crate::model_presets::preset_by_id(&preset)
                .ok_or_else(|| anyhow!("unknown model preset '{preset}'"))?;
            ModelsCliCommand::Add {
                id: preset.id,
                name: name.or(Some(preset.name)),
                aliases: if aliases.is_empty() {
                    preset.aliases
                } else {
                    aliases
                },
                args: Vec::new(),
                env: Vec::new(),
                temperature: None,
                top_p: None,
                top_k: None,
                lora_id: None,
                lora_revision: None,
                lora_path: None,
                default,
            }
        }
        other => other,
    };
    match action {
        ModelsCliCommand::AddPreset { .. } => {
            unreachable!("add-preset is normalized before command execution")
        }
        ModelsCliCommand::Presets => {
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::model_presets::curated_models())?
            );
            Ok(())
        }
        ModelsCliCommand::List => {
            let cfg = Config::load(&config_path);
            if let Ok(cfg) = &cfg
                && let Some(port) = running_server_port(cfg).await
            {
                let catalog =
                    server_model_request(cfg, port, reqwest::Method::GET, "/v1/admin/models", None)
                        .await?;
                print_model_catalog(&catalog);
                return Ok(());
            }
            let cfg = cfg?;
            cfg.catalog.ensure_persisted()?;
            let models: Vec<serde_json::Value> = cfg
                .models()
                .iter()
                .map(|m| {
                    json!({
                        "key": m.key,
                        "id": m.id,
                        "name": m.name,
                        "default": m.slot == cfg.default_model(),
                    })
                })
                .collect();
            print_model_catalog(&json!({"models": models, "removed": cfg.catalog.tombstones()}));
            Ok(())
        }
        ModelsCliCommand::Add {
            id,
            name,
            aliases,
            args,
            env,
            temperature,
            top_p,
            top_k,
            lora_id,
            lora_revision,
            lora_path,
            default,
        } => {
            let generation_defaults = if temperature.is_some() || top_p.is_some() || top_k.is_some()
            {
                Some(config::GenerationDefaults {
                    temperature,
                    top_p,
                    top_k,
                })
            } else {
                None
            };
            let lora = if lora_id.is_some() || lora_path.is_some() {
                Some(config::Lora {
                    id: lora_id.ok_or_else(|| anyhow!("--lora-path requires --lora-id"))?,
                    revision: lora_revision,
                    path: lora_path,
                })
            } else {
                None
            };
            let input = catalog::NewModel {
                id,
                name,
                aliases,
                args,
                env: parse_env_pairs(&env)?,
                generation_defaults,
                lora,
                created: None,
            };
            let loaded = match Config::load(&config_path) {
                Ok(cfg) => Ok(cfg),
                Err(err) => {
                    let path = catalog_path_for_config(&config_path);
                    if format!("{err:#}").contains("No models configured") && !path.is_file() {
                        let cat = catalog::Catalog::create_with_model(path, input.clone())?;
                        let model = cat.models().into_iter().next().unwrap();
                        println!("Added model {} ({})", model.name, model.key);
                        return Ok(());
                    }
                    Err(err)
                }
            };
            let cfg = loaded?;
            if let Some(port) = running_server_port(&cfg).await {
                let mut body = json!({
                    "id": input.id,
                    "name": input.name,
                    "aliases": input.aliases,
                    "args": input.args,
                    "env": input.env,
                    "default": default,
                });
                if body.get("name").is_some_and(|v| v.is_null()) {
                    body.as_object_mut().unwrap().remove("name");
                }
                let model = server_model_request(
                    &cfg,
                    port,
                    reqwest::Method::POST,
                    "/v1/admin/models",
                    Some(body),
                )
                .await?;
                println!(
                    "Added model {} ({})",
                    model.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    model.get("key").and_then(|v| v.as_str()).unwrap_or("?")
                );
                return Ok(());
            }
            let model = cfg.add_model_with_default(input, default)?;
            println!("Added model {} ({})", model.name, model.key);
            Ok(())
        }
        ModelsCliCommand::Rename {
            model,
            name,
            aliases,
            clear_aliases,
        } => {
            if clear_aliases && !aliases.is_empty() {
                bail!("--alias and --clear-aliases cannot be combined");
            }
            let cfg = Config::load(&config_path)?;
            let slot = cli_model_slot(&cfg, &model)?;
            let key = cli_model_key(&cfg, slot)?;
            let new_aliases = if clear_aliases {
                Some(Vec::new())
            } else if aliases.is_empty() {
                None
            } else {
                Some(aliases)
            };
            if let Some(port) = running_server_port(&cfg).await {
                let mut body = json!({});
                if let Some(name) = &name {
                    body["name"] = json!(name);
                }
                if let Some(alias_list) = &new_aliases {
                    body["aliases"] = json!(alias_list);
                }
                let updated = server_model_request(
                    &cfg,
                    port,
                    reqwest::Method::PATCH,
                    &format!("/v1/admin/models/{key}"),
                    Some(body),
                )
                .await?;
                println!(
                    "Renamed model {} (key {})",
                    updated.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    key
                );
            } else {
                let updated = cfg.rename_model(slot, name, new_aliases)?;
                println!("Renamed model {} (key {})", updated.name, updated.key);
            }
            Ok(())
        }
        ModelsCliCommand::Default { model } => {
            let cfg = Config::load(&config_path)?;
            let slot = cli_model_slot(&cfg, &model)?;
            let key = cli_model_key(&cfg, slot)?;
            if let Some(port) = running_server_port(&cfg).await {
                let updated = server_model_request(
                    &cfg,
                    port,
                    reqwest::Method::PUT,
                    &format!("/v1/admin/models/{key}/default"),
                    None,
                )
                .await?;
                println!(
                    "Default model: {} ({})",
                    updated.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    key
                );
            } else {
                let updated = cfg.set_default_model(slot)?;
                println!("Default model: {} ({})", updated.name, updated.key);
            }
            Ok(())
        }
        ModelsCliCommand::Remove { model, new_default } => {
            let cfg = Config::load(&config_path)?;
            let slot = cli_model_slot(&cfg, &model)?;
            let key = cli_model_key(&cfg, slot)?;
            let new_default_slot = match new_default {
                Some(name) => Some(cli_model_slot(&cfg, &name)?),
                None => None,
            };
            if let Some(port) = running_server_port(&cfg).await {
                let body = match new_default_slot {
                    Some(slot) => Some(json!({"newDefault": cli_model_key(&cfg, slot)?})),
                    None => None,
                };
                let removed = server_model_request(
                    &cfg,
                    port,
                    reqwest::Method::DELETE,
                    &format!("/v1/admin/models/{key}"),
                    body,
                )
                .await?;
                println!(
                    "Removed model {} ({}) from the catalog; weights were kept",
                    removed.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    key
                );
            } else {
                let removed = cfg.remove_model(slot, new_default_slot)?;
                println!(
                    "Removed model {} ({}) from the catalog; weights were kept",
                    removed.name, removed.key
                );
            }
            Ok(())
        }
        ModelsCliCommand::DeleteWeights { key, yes } => {
            let cfg = Config::load(&config_path)?;
            let slot = cfg
                .catalog
                .slot_for_key(&key)
                .ok_or_else(|| anyhow!("unknown model key '{key}'"))?;
            let Some((_, name, id)) = cfg.catalog.removed_info(slot) else {
                bail!(
                    "Model {key} is still in the catalog; remove it first with `freeside models remove`"
                );
            };
            let shared = cfg.catalog.active_with_id(&id);
            if !shared.is_empty() {
                let names: Vec<String> = shared.iter().map(|m| m.name.clone()).collect();
                bail!(
                    "Weights of {id} are still used by: {}. Refusing to delete shared weights",
                    names.join(", ")
                );
            }
            if !yes {
                confirm_weight_deletion(&format!("{name} ({id}, key {key})"))?;
            }
            if let Some(port) = running_server_port(&cfg).await {
                let result = server_model_request(
                    &cfg,
                    port,
                    reqwest::Method::DELETE,
                    &format!("/v1/admin/models/{key}/weights"),
                    Some(json!({"confirm": key})),
                )
                .await?;
                println!(
                    "Deleted weights of {name} ({id}): {} freed",
                    format_bytes(
                        result
                            .get("bytesFreed")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0)
                    )
                );
            } else {
                let removal = runtime::remove_model(&id)?;
                println!(
                    "Deleted weights of {name} ({id}): {} freed ({} pin owner(s), {} pin(s), {} snapshot(s), {} blob(s)){}",
                    format_bytes(removal.bytes_freed),
                    removal.pin_owners_removed,
                    removal.pins_removed,
                    removal.snapshots_removed,
                    removal.blobs_removed,
                    if removal.resolved_removed {
                        ""
                    } else {
                        "; resolved assembly still used by another selection"
                    }
                );
            }
            Ok(())
        }
    }
}

fn deps(config_path: PathBuf, action: DepsCommand) -> Result<()> {
    let report = dependency_report(&config_path);
    match action {
        DepsCommand::List => {
            print_dependency_list(&report);
            Ok(())
        }
        DepsCommand::Doctor => {
            print_dependency_doctor(&report);
            if report.splash.version.is_none() {
                bail!("Splash not found");
            }
            if !report.splash.supported {
                bail!(
                    "Splash version is not supported by the output adapter (requires Splash {} or newer)",
                    runtime::MIN_SUPPORTED_VERSION
                );
            }
            Ok(())
        }
        DepsCommand::SplashDir => {
            let base = Config::load(&config_path)
                .map(|c| c.dependencies.splash_dir)
                .unwrap_or_else(|_| runtime::default_base());
            println!("{}", base.display());
            let versions = runtime::list_installed(&base);
            if versions.is_empty() {
                println!("(no payloads installed)");
            } else {
                for version in versions {
                    let complete = runtime::payload_is_complete(&base.join(&version));
                    println!("  {version}{}", if complete { "" } else { " (incomplete)" });
                }
            }
            Ok(())
        }
        DepsCommand::Models { action } => match action {
            Some(ModelsCommand::Remove { id, yes }) => {
                if !yes {
                    confirm_weight_deletion(&format!("model store entry '{id}'"))?;
                }
                let removal = runtime::remove_model(&id)?;
                println!(
                    "Model {id} removed ({} pin owner(s), {} pin(s), {} snapshot(s), {} blob(s), {} freed){}",
                    removal.pin_owners_removed,
                    removal.pins_removed,
                    removal.snapshots_removed,
                    removal.blobs_removed,
                    format_bytes(removal.bytes_freed),
                    if removal.resolved_removed {
                        ""
                    } else {
                        "; resolved assembly still used by another selection"
                    }
                );
                Ok(())
            }
            None => {
                print_model_inventory(&report);
                Ok(())
            }
        },
        DepsCommand::Install { archive } => {
            let base = Config::load(&config_path)
                .map(|c| c.dependencies.splash_dir)
                .unwrap_or_else(|_| runtime::default_base());
            let archive = resolve_payload_archive(archive)?;
            let payload = runtime::install_payload(&base, &archive)?;
            let version = payload.version.clone();
            let root = payload.root.clone().unwrap_or_default();
            println!("Splash {version} installed at {root}");
            if !payload.is_supported() {
                println!(
                    "Warning: {}",
                    runtime::unsupported_version_message(&version)
                );
            }
            Ok(())
        }
        DepsCommand::Update { archive } => {
            let base = Config::load(&config_path)
                .map(|c| c.dependencies.splash_dir)
                .unwrap_or_else(|_| runtime::default_base());
            let archive = resolve_payload_archive(archive)?;
            let update = runtime::update_payload(&base, &archive)?;
            let version = update.payload.version.clone();
            let root = update.payload.root.clone().unwrap_or_default();
            println!("Splash {version} installed at {root}");
            for removed in &update.removed {
                println!("Splash {removed} removed from {}", base.display());
            }
            if !update.payload.is_supported() {
                println!(
                    "Warning: {}",
                    runtime::unsupported_version_message(&version)
                );
            }
            Ok(())
        }
        DepsCommand::Remove { version } => {
            let base = Config::load(&config_path)
                .map(|c| c.dependencies.splash_dir)
                .unwrap_or_else(|_| runtime::default_base());
            runtime::remove_payload(&base, &version)?;
            println!("Splash {version} removed from {}", base.display());
            Ok(())
        }
    }
}

/// Resolves the payload archive for `deps install`/`deps update`.
///
/// An explicit path wins; without one the payload shipped next to the
/// binary or inside the macOS app bundle is used.
fn resolve_payload_archive(archive: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(archive) = archive {
        if !archive.is_file() {
            bail!("payload archive not found: {}", archive.display());
        }
        return Ok(archive);
    }
    runtime::bundled_payload_archive().ok_or_else(|| {
        anyhow::anyhow!(
            "no payload archive given and no bundled {} found next to the executable or in the app bundle (or set FREESIDE_SPLASH_PAYLOAD)",
            runtime::PAYLOAD_ARCHIVE_NAME
        )
    })
}

fn print_dependency_list(report: &runtime::DependencyReport) {
    let splash = &report.splash;
    match &splash.version {
        Some(version) => println!(
            "Splash {version} ({}, {})",
            splash.source.as_str(),
            if splash.supported {
                "supported"
            } else {
                "NOT supported by the output adapter"
            }
        ),
        None => println!("Splash not found"),
    }
    if let Some(root) = &splash.root {
        println!("  path: {root}");
    }
    if let Some(warning) = &splash.warning {
        println!("  warning: {warning}");
    }
    if report.models.is_empty() {
        println!("Models: none found in the model store");
    } else {
        let total: u64 = report.models.iter().filter_map(|m| m.size_bytes).sum();
        println!("Models: {}", report.models.len());
        for model in &report.models {
            println!(
                "  - {}{} ({})",
                model.id,
                match model.size_bytes {
                    Some(size) => format!(" – {}", format_bytes(size)),
                    None => String::new(),
                },
                if model.available {
                    "available"
                } else {
                    "not downloaded"
                }
            );
        }
        if total > 0 {
            println!("  total: {}", format_bytes(total));
        }
    }
}

fn print_dependency_doctor(report: &runtime::DependencyReport) {
    print_dependency_list(report);
}

/// Formats a byte count for humans.
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn print_model_inventory(report: &runtime::DependencyReport) {
    if report.models.is_empty() {
        println!("No models found in the model store.");
        println!(
            "Model store: {}",
            runtime::ModelStore::default_store()
                .map(|s| s.root.display().to_string())
                .unwrap_or_else(|| "not present".to_string())
        );
        println!(
            "Weights cache: {}",
            runtime::ModelStore::cache_dir().display()
        );
        return;
    }
    for model in &report.models {
        println!(
            "{}\t{}\t{}",
            model.id,
            model.size_bytes.map(format_bytes).unwrap_or_default(),
            if model.available {
                "available"
            } else {
                "not downloaded"
            }
        );
    }
}

/// One doctor check. `detail` is the human-readable success line, or the
/// problem description when `ok` is false.
struct DoctorCheck {
    name: &'static str,
    ok: bool,
    detail: String,
}

struct DoctorReport {
    cfg: Config,
    checks: Vec<DoctorCheck>,
    problems: Vec<String>,
}

/// Returns the version when `addr` answers `/health` as a Freeside
/// instance, so `doctor` can tell its own running server apart from a
/// foreign process holding the port.
fn probe_freeside_health(addr: SocketAddr) -> Option<String> {
    use std::io::{Read, Write};
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).ok()?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .ok()?;
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(1)))
        .ok()?;
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let body = text.split("\r\n\r\n").nth(1)?;
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    if json.get("proxy").and_then(|v| v.as_str()) == Some("freeside") {
        Some(
            json.get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string(),
        )
    } else {
        None
    }
}

fn doctor(config_path: PathBuf, format: DoctorFormat) -> Result<()> {
    let report = run_doctor_checks(config_path)?;
    match format {
        DoctorFormat::Human => print_doctor_human(&report),
        DoctorFormat::Json => println!("{}", serde_json::to_string_pretty(&doctor_json(&report))?),
    }
    if report.problems.is_empty() {
        Ok(())
    } else {
        for p in &report.problems {
            eprintln!("Problem: {p}");
        }
        bail!("{} problem(s) found", report.problems.len())
    }
}

fn run_doctor_checks(config_path: PathBuf) -> Result<DoctorReport> {
    let cfg = Config::load(&config_path)?;
    let mut checks: Vec<DoctorCheck> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    let mut record = |name: &'static str, ok: bool, detail: String| {
        if !ok {
            problems.push(detail.clone());
        }
        checks.push(DoctorCheck { name, ok, detail });
    };

    // Resolve the command the same way the supervisor does, so a bundled
    // payload is reported as the program that will actually be started.
    match runtime::resolve_splash_command(
        &cfg.dependencies.splash_dir,
        &cfg.splash.command,
        &splash_search_paths(),
    ) {
        Some(command) => record(
            "splash-binary",
            true,
            format!(
                "Splash-Binary: {}{}",
                command.program.display(),
                if command.prefix_args.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", command.prefix_args.join(" "))
                }
            ),
        ),
        None => record(
            "splash-binary",
            false,
            format!(
                "Splash program '{}' not found or not executable",
                cfg.splash.command
            ),
        ),
    }

    // The Splash version is reported separately from its location: the
    // output adapter parses Splash's output and is version-dependent, so
    // an unsupported version must be visible even when the binary is
    // found.
    let deps = runtime::report(
        &cfg.dependencies.splash_dir,
        Some(cfg.splash.command.as_str()),
        &splash_search_paths(),
    );
    match (&deps.splash.version, deps.splash.supported) {
        (Some(version), true) => record(
            "splash-version",
            true,
            format!("Splash {version} ({})", deps.splash.source.as_str()),
        ),
        (Some(version), false) => record(
            "splash-version",
            false,
            format!(
                "{} ({})",
                runtime::unsupported_version_message(version),
                deps.splash.source.as_str()
            ),
        ),
        (None, _) => record(
            "splash-version",
            false,
            "No Splash installation found (install the bundled payload with `freeside deps install`)".to_string(),
        ),
    }

    // A bundled payload must be complete: a partially copied payload
    // would only fail at the first model load.
    if deps.splash.source == runtime::SplashSource::Bundled
        && let Some(version) = runtime::installed_version(&cfg.dependencies.splash_dir)
    {
        let payload_root = cfg.dependencies.splash_dir.join(&version);
        let complete = runtime::payload_is_complete(&payload_root);
        record(
            "splash-payload",
            complete,
            if complete {
                format!("Splash payload complete: {}", payload_root.display())
            } else {
                format!(
                    "Splash payload in {} is incomplete (missing launcher or engine); reinstall it",
                    payload_root.display()
                )
            },
        );
    }

    for (name, label, path) in [
        (
            "state-directory",
            "State directory",
            cfg.splash.state_file.parent(),
        ),
        (
            "log-directory",
            "Log directory",
            cfg.splash.log_file.as_deref().and_then(Path::parent),
        ),
    ] {
        if let Some(dir) = path {
            match std::fs::create_dir_all(dir) {
                Ok(()) => record(name, true, format!("{label}: {}", dir.display())),
                Err(e) => record(
                    name,
                    false,
                    format!("Cannot create {label} {}: {e}", dir.display()),
                ),
            }
        }
    }

    let local_addr: SocketAddr = SocketAddr::from(([127, 0, 0, 1], cfg.listen.port));
    match std::net::TcpListener::bind(local_addr) {
        Ok(_) => record(
            "local-port",
            true,
            format!("Port {}: free", cfg.listen.port),
        ),
        Err(e) => match probe_freeside_health(local_addr) {
            Some(version) => record(
                "local-port",
                true,
                format!(
                    "Port {}: in use by running Freeside v{version}",
                    cfg.listen.port
                ),
            ),
            None => record(
                "local-port",
                false,
                format!(
                    "Local port {} is in use or cannot be bound: {e}",
                    cfg.listen.port
                ),
            ),
        },
    }
    if cfg.wireguard.enabled {
        let wg_addr: SocketAddr = format!("{}:{}", cfg.wireguard.bind, cfg.wireguard.port)
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], cfg.wireguard.port)));
        match std::net::TcpListener::bind(wg_addr) {
            Ok(_) => record(
                "wireguard-port",
                true,
                format!("WireGuard port {}: free", cfg.wireguard.port),
            ),
            Err(e) => {
                // Only a loopback bind can be probed via /health: the
                // allowlist rejects other sources on the WG listener.
                let probe = if wg_addr.ip().is_loopback() {
                    probe_freeside_health(wg_addr)
                } else {
                    None
                };
                match probe {
                    Some(version) => record(
                        "wireguard-port",
                        true,
                        format!(
                            "WireGuard port {}: in use by running Freeside v{version}",
                            cfg.wireguard.port
                        ),
                    ),
                    None => record(
                        "wireguard-port",
                        false,
                        format!(
                            "WireGuard port {} is in use or cannot be bound: {e}",
                            cfg.wireguard.port
                        ),
                    ),
                }
            }
        }
    }

    let ddns_detail = if cfg.ddns.enabled {
        format!(
            "DDNS: enabled for {} every {} s (token source: {})",
            cfg.ddns.domain,
            cfg.ddns.interval_seconds,
            cfg.ddns.token_source.as_str()
        )
    } else {
        "DDNS: disabled".to_string()
    };
    record("ddns", true, ddns_detail);

    if cfg.wireguard_admin.enabled {
        match wireguard_admin::probe_wg() {
            Ok(detail) => record("wireguard-wg", true, detail),
            Err(err) => record("wireguard-wg", false, err),
        }
        match wireguard_admin::resolve_wireguard_go() {
            Some(path) => record(
                "wireguard-go",
                true,
                format!("wireguard-go: {}", path.display()),
            ),
            None => record(
                "wireguard-go",
                false,
                "wireguard-go not found; install it (MIT) for the server tunnel and restart it from the documented setup".to_string(),
            ),
        }
    } else {
        record(
            "wireguard-wg",
            true,
            "WireGuard admin: disabled (wireguardAdmin.enabled)".to_string(),
        );
    }

    let helper = wireguard_helper::helper_health();
    let helper_required = cfg.wireguard.enabled;
    if !helper.installed() {
        record(
            "wireguard-helper",
            !helper_required,
            if helper_required {
                "WireGuard helper is not installed; enable Remote-Zugang in the app or run `freeside wireguard-helper install`"
                    .to_string()
            } else {
                "WireGuard helper: not installed (optional while wireguard.enabled is false)"
                    .to_string()
            },
        );
    } else if !helper.complete() {
        record(
            "wireguard-helper",
            false,
            format!(
                "WireGuard helper is installed but root tools are missing: {} (reinstall the helper)",
                helper.missing_tools.join(", ")
            ),
        );
    } else if !helper.loaded {
        record(
            "wireguard-helper",
            !helper_required,
            if helper_required {
                "WireGuard helper is installed but not loaded; reinstall or restart it with `freeside wireguard-helper install`"
                    .to_string()
            } else {
                "WireGuard helper: installed but not loaded (optional while wireguard.enabled is false)"
                    .to_string()
            },
        );
    } else {
        record(
            "wireguard-helper",
            true,
            format!(
                "WireGuard helper: installed and loaded ({})",
                wireguard_helper::HELPER_BIN
            ),
        );
    }

    Ok(DoctorReport {
        cfg,
        checks,
        problems,
    })
}

fn print_doctor_human(report: &DoctorReport) {
    let cfg = &report.cfg;
    println!("Configuration: {}", cfg.config_path.display());
    println!("Version:       {}", env!("CARGO_PKG_VERSION"));
    println!("Local listen:  {LOCAL_LISTEN_HOST}:{}", cfg.listen.port);
    if cfg.wireguard.enabled {
        let cidrs: Vec<String> = cfg
            .wireguard
            .allowed
            .iter()
            .map(|c| {
                let ip = std::net::Ipv4Addr::from(c.network);
                format!("{ip}/{}", c.prefix)
            })
            .collect();
        println!(
            "WireGuard:     {}:{} (allowlist: {})",
            cfg.wireguard.bind,
            cfg.wireguard.port,
            cidrs.join(", ")
        );
    } else {
        println!("WireGuard:     disabled");
    }
    println!("Splash port:   127.0.0.1:{}", cfg.splash.port);
    if cfg.ddns.enabled {
        println!(
            "DDNS:          {} every {} s",
            cfg.ddns.domain, cfg.ddns.interval_seconds
        );
    } else {
        println!("DDNS:          disabled");
    }
    println!("Models:        {}", cfg.models().len());
    for m in cfg.models() {
        println!(
            "  - {} -> {}{}",
            m.name,
            m.id,
            if m.slot == cfg.default_model() {
                " (default)"
            } else {
                ""
            }
        );
    }
    for check in &report.checks {
        if check.ok {
            println!("{}", check.detail);
        }
    }
    if report.problems.is_empty() {
        println!("Status: OK");
    }
}

fn doctor_json(report: &DoctorReport) -> serde_json::Value {
    let cfg = &report.cfg;
    let wireguard = if cfg.wireguard.enabled {
        let cidrs: Vec<String> = cfg
            .wireguard
            .allowed
            .iter()
            .map(|c| {
                let ip = std::net::Ipv4Addr::from(c.network);
                format!("{ip}/{}", c.prefix)
            })
            .collect();
        Some(json!({
            "enabled": true,
            "bind": cfg.wireguard.bind,
            "port": cfg.wireguard.port,
            "allowedCidrs": cidrs,
            "interface": cfg.wireguard.interface,
            "listenPort": cfg.wireguard.listen_port,
            "serverAddress": cfg.wireguard.server_address,
            "endpoint": cfg.wireguard.endpoint,
            "peers": tunnel::peer_count(&cfg.wireguard),
        }))
    } else {
        Some(json!({
            "enabled": false,
            "interface": cfg.wireguard.interface,
            "listenPort": cfg.wireguard.listen_port,
            "serverAddress": cfg.wireguard.server_address,
            "endpoint": cfg.wireguard.endpoint,
            "peers": tunnel::peer_count(&cfg.wireguard),
        }))
    };
    json!({
        "status": if report.problems.is_empty() { "ok" } else { "problems" },
        "version": env!("CARGO_PKG_VERSION"),
        "configPath": cfg.config_path,
        "listen": { "host": LOCAL_LISTEN_HOST, "port": cfg.listen.port },
        "wireguard": wireguard,
        "wireguardAdmin": {
            "enabled": cfg.wireguard_admin.enabled,
            "wgBinary": wireguard_admin::resolve_wg()
                .map(|path| path.display().to_string()),
        },
        "splash": {
            "command": cfg.splash.command,
            "port": cfg.splash.port,
        },
        "dependencies": runtime::report_json(&runtime::report(
            &cfg.dependencies.splash_dir,
            Some(cfg.splash.command.as_str()),
            &splash_search_paths(),
        )),
        "ddns": {
            "enabled": cfg.ddns.enabled,
            "domain": cfg.ddns.domain,
            "intervalSeconds": cfg.ddns.interval_seconds,
            "tokenSet": cfg.ddns.token.is_some(),
            "tokenSource": cfg.ddns.token_source.as_str(),
            "stateFile": cfg.ddns.state_file,
        },
        "models": cfg.models().iter().map(|m| json!({
            "name": m.name,
            "id": m.id,
            "default": m.slot == cfg.default_model(),
        })).collect::<Vec<_>>(),
        "checks": report.checks.iter().map(|c| json!({
            "name": c.name,
            "ok": c.ok,
            "detail": c.detail,
        })).collect::<Vec<_>>(),
        "problems": report.problems,
    })
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const LAUNCH_AGENT_LABEL: &str = "dev.freeside";

fn launch_agent_plist_path() -> PathBuf {
    config::expand_home("~/Library/LaunchAgents").join(format!("{LAUNCH_AGENT_LABEL}.plist"))
}

fn launch_domain() -> Result<String> {
    let out = std::process::Command::new("id")
        .arg("-u")
        .output()
        .context("determine current uid via `id -u`")?;
    if !out.status.success() {
        bail!("`id -u` failed");
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uid.is_empty() {
        bail!("`id -u` returned no uid");
    }
    Ok(format!("gui/{uid}"))
}

fn run_launchctl(args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new("launchctl")
        .args(args)
        .output()
        .with_context(|| format!("run `launchctl {}`", args.join(" ")))
}

fn require_launchctl_success(out: &std::process::Output, what: &str) -> Result<()> {
    if out.status.success() {
        Ok(())
    } else {
        bail!(
            "`launchctl {what}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

/// PID of the loaded agent, or `None` when it is not loaded.
fn loaded_pid() -> Result<Option<i32>> {
    let out = run_launchctl(&["list"])?;
    require_launchctl_success(&out, "list")?;
    Ok(parse_launchctl_list(
        &String::from_utf8_lossy(&out.stdout),
        LAUNCH_AGENT_LABEL,
    ))
}

fn parse_launchctl_list(output: &str, label: &str) -> Option<i32> {
    output.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let pid = parts.next()?;
        let _status = parts.next()?;
        let entry_label = parts.next()?;
        if entry_label == label {
            pid.parse::<i32>().ok()
        } else {
            None
        }
    })
}

fn ensure_plist() -> Result<PathBuf> {
    let plist_path = launch_agent_plist_path();
    if !plist_path.exists() {
        bail!(
            "LaunchAgent plist not found at {} – run `freeside service install` first",
            plist_path.display()
        );
    }
    Ok(plist_path)
}

fn bootstrap_agent(domain: &str, plist_path: &Path) -> Result<()> {
    let out = run_launchctl(&["bootstrap", domain, &plist_path.to_string_lossy()])?;
    require_launchctl_success(&out, "bootstrap")?;
    Ok(())
}

/// Neither the `bootstrap` exit code nor a single `launchctl list`
/// sighting proves the service is up: `bootstrap` reports an error
/// when the process exits transiently during startup (even though
/// `KeepAlive` then respawns it), and a crash-looping service shows a
/// pid briefly between retries. Wait for the same pid to stay alive
/// for two seconds instead.
fn wait_for_stable_pid(timeout: std::time::Duration) -> Option<i32> {
    let deadline = std::time::Instant::now() + timeout;
    let mut stable_since: Option<(i32, std::time::Instant)> = None;
    while std::time::Instant::now() < deadline {
        match loaded_pid().ok().flatten() {
            Some(pid) => match stable_since {
                Some((same, since)) if same == pid => {
                    if since.elapsed() >= std::time::Duration::from_secs(2) {
                        return Some(pid);
                    }
                }
                _ => stable_since = Some((pid, std::time::Instant::now())),
            },
            None => stable_since = None,
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    None
}

fn bootstrap_or_wait(domain: &str, plist_path: &Path) -> Result<()> {
    let bootstrap_result = bootstrap_agent(domain, plist_path);
    if let Some(pid) = wait_for_stable_pid(std::time::Duration::from_secs(6)) {
        println!("Freeside service started ({LAUNCH_AGENT_LABEL}) (pid {pid})");
        Ok(())
    } else if let Err(err) = bootstrap_result {
        Err(err)
    } else {
        bail!("Freeside service did not stay running; check ~/Library/Logs/Freeside/stderr.log")
    }
}

fn validate_service_config(config_path: &Path) -> Result<()> {
    Config::load(config_path).map(|_| ())
}

fn service_start(config_path: &Path) -> Result<()> {
    validate_service_config(config_path)?;
    let domain = launch_domain()?;
    if let Some(pid) = loaded_pid()? {
        println!("Freeside service already loaded (pid {pid})");
        return Ok(());
    }
    let plist_path = ensure_plist()?;
    if let Err(first) = bootstrap_or_wait(&domain, &plist_path) {
        // A failed/crash-looping job can stay registered in launchd after the
        // binary was replaced. Re-register it once before reporting failure.
        let _ = run_launchctl(&["bootout", &format!("{domain}/{LAUNCH_AGENT_LABEL}")]);
        bootstrap_or_wait(&domain, &plist_path).map_err(|_| first)
    } else {
        Ok(())
    }
}

fn service_stop() -> Result<()> {
    let domain = launch_domain()?;
    if loaded_pid()?.is_none() {
        println!("Freeside service is not loaded");
        return Ok(());
    }
    let out = run_launchctl(&["bootout", &format!("{domain}/{LAUNCH_AGENT_LABEL}")])?;
    require_launchctl_success(&out, "bootout")?;
    println!("Freeside service stopped ({LAUNCH_AGENT_LABEL})");
    Ok(())
}

fn service_restart(config_path: &Path) -> Result<()> {
    validate_service_config(config_path)?;
    let domain = launch_domain()?;
    let plist_path = ensure_plist()?;
    if loaded_pid()?.is_some()
        && let Ok(out) =
            run_launchctl(&["kickstart", "-k", &format!("{domain}/{LAUNCH_AGENT_LABEL}")])
        && out.status.success()
        && wait_for_stable_pid(std::time::Duration::from_secs(6)).is_some()
    {
        println!("Freeside service restarted ({LAUNCH_AGENT_LABEL})");
        return Ok(());
    }
    // Replacing the unsigned server binary invalidates launchd's cached
    // LWCR/code requirement. A bootout + bootstrap re-registers the job.
    let _ = run_launchctl(&["bootout", &format!("{domain}/{LAUNCH_AGENT_LABEL}")]);
    bootstrap_or_wait(&domain, &plist_path)?;
    println!("Freeside service restarted ({LAUNCH_AGENT_LABEL})");
    Ok(())
}

fn service_status(config_path: &Path) -> Result<()> {
    let plist_path = launch_agent_plist_path();
    println!("Configuration: {}", config_path.display());
    println!("Plist:         {}", plist_path.display());
    println!(
        "Plist exists:  {}",
        if plist_path.exists() { "yes" } else { "no" }
    );
    match loaded_pid()? {
        Some(pid) => {
            println!("Loaded:        yes (pid {pid})");
            println!("Status:        running");
        }
        None => {
            println!("Loaded:        no");
            println!("Status:        not running");
        }
    }
    Ok(())
}

fn service_uninstall() -> Result<()> {
    let domain = launch_domain()?;
    if loaded_pid()?.is_some() {
        let out = run_launchctl(&["bootout", &format!("{domain}/{LAUNCH_AGENT_LABEL}")])?;
        require_launchctl_success(&out, "bootout")?;
    }
    let plist_path = launch_agent_plist_path();
    if plist_path.exists() {
        std::fs::remove_file(&plist_path)
            .with_context(|| format!("remove {}", plist_path.display()))?;
        println!("Removed LaunchAgent plist: {}", plist_path.display());
    } else {
        println!(
            "No LaunchAgent plist at {} – nothing to remove",
            plist_path.display()
        );
    }
    println!("Configuration and state files were kept.");
    Ok(())
}

fn service(config_path: PathBuf, action: ServiceCommand) -> Result<()> {
    match action {
        ServiceCommand::Start => service_start(&config_path),
        ServiceCommand::Stop => service_stop(),
        ServiceCommand::Restart => service_restart(&config_path),
        ServiceCommand::Status => service_status(&config_path),
        ServiceCommand::Uninstall => service_uninstall(),
        ServiceCommand::Install { force } => {
            // Installing must work before any config exists (first run);
            // only the config path is needed, validation happens in
            // `serve`/`doctor`.
            let cfg_abs = std::fs::canonicalize(&config_path)
                .unwrap_or_else(|_| config::expand_home(&config_path.to_string_lossy()));
            let exe = std::env::current_exe().context("determine own binary path")?;
            let plist_dir = config::expand_home("~/Library/LaunchAgents");
            let plist_path = launch_agent_plist_path();
            if plist_path.exists() && !force {
                bail!(
                    "{} already exists (use --force to overwrite)",
                    plist_path.display()
                );
            }
            std::fs::create_dir_all(&plist_dir)?;
            let log_dir = config::expand_home("~/Library/Logs/Freeside");
            std::fs::create_dir_all(&log_dir)?;
            let stdout = log_dir.join("stdout.log");
            let stderr = log_dir.join("stderr.log");
            // All runtime tools are bundled. Keep a minimal system PATH
            // only for macOS utilities; there is no Homebrew or user PATH
            // lookup fallback.
            let path_env = "/usr/bin:/bin:/usr/sbin:/sbin".to_string();
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.freeside</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>--config</string>
    <string>{cfg}</string>
    <string>serve</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>{path}</string>
  </dict>
  <key>StandardOutPath</key><string>{out}</string>
  <key>StandardErrorPath</key><string>{err}</string>
</dict>
</plist>
"#,
                exe = xml_escape(&exe.to_string_lossy()),
                cfg = xml_escape(&cfg_abs.to_string_lossy()),
                path = xml_escape(&path_env),
                out = xml_escape(&stdout.to_string_lossy()),
                err = xml_escape(&stderr.to_string_lossy()),
            );
            std::fs::write(&plist_path, plist)?;
            println!("LaunchAgent written: {}", plist_path.display());
            println!("Enable with:");
            println!(
                "  launchctl bootstrap gui/$(id -u) {}",
                plist_path.display()
            );
            println!("Stop with:");
            println!("  launchctl bootout gui/$(id -u)/dev.freeside");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loaded_pid_from_launchctl_list() {
        let output = "PID\tStatus\tLabel\n-\t0\tcom.apple.example\n1234\t0\tdev.freeside\n-\t1\tother.service\n";
        assert_eq!(parse_launchctl_list(output, LAUNCH_AGENT_LABEL), Some(1234));
    }

    #[test]
    fn launchctl_list_without_agent_returns_none() {
        assert_eq!(
            parse_launchctl_list("PID\tStatus\tLabel\n-\t0\tother\n", LAUNCH_AGENT_LABEL),
            None
        );
        assert_eq!(parse_launchctl_list("", LAUNCH_AGENT_LABEL), None);
    }

    #[test]
    fn launchctl_list_with_unparseable_pid_returns_none() {
        assert_eq!(
            parse_launchctl_list(
                "PID\tStatus\tLabel\nPID\t0\tdev.freeside\n",
                LAUNCH_AGENT_LABEL
            ),
            None
        );
    }

    #[test]
    fn service_start_validates_config_before_launching() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"splash":{"port":9001},"listen":{"host":"127.0.0.1","port":9000},"models":[{"name":"A","id":"owner/A"}]}"#,
        )
        .unwrap();
        let err = validate_service_config(&path).unwrap_err().to_string();
        assert!(
            err.contains("unknown field") && err.contains("host"),
            "{err}"
        );

        std::fs::write(
            &path,
            r#"{"splash":{"port":9001},"listen":{"port":9000},"models":[{"name":"A","id":"owner/A"}]}"#,
        )
        .unwrap();
        validate_service_config(&path).unwrap();
    }

    #[test]
    fn plist_path_uses_agent_label() {
        assert_eq!(
            launch_agent_plist_path()
                .file_name()
                .and_then(|n| n.to_str()),
            Some("dev.freeside.plist")
        );
    }
}
