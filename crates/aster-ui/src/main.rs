//! `aster-shell`: GTK4 layer-shell shell process.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aster_compositor::{connect_kind, detect_kind, CompositorSession};
use aster_config::ConfigPaths;
use aster_config::ConfigStore;
use aster_core::ipc::PROTOCOL_VERSION;
use aster_core::{CancelToken, CompositorKind, DomainState, Health, now_ms};
use aster_services::{DesktopIndex, spawn_pulse_audio};
use aster_ui::controller::{Controller, ControllerDeps};
use aster_ui::fonts;
use aster_ui::ipc_server::start_ipc_server;
use aster_ui::surfaces::Ui;
use aster_ui::theme::SchemeState;
use aster_ui::view::ShellView;
use clap::{Parser, ValueEnum};
use tracing_subscriber::EnvFilter;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CompositorArg {
    Auto,
    Hyprland,
    Niri,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum LogFormat {
    Json,
    Pretty,
}

#[derive(Parser, Debug)]
#[command(
    name = "aster-shell",
    version,
    about = "Aster shell (Rust/GTK4 vertical slice)"
)]
struct Args {
    /// Override the IPC socket path (default: $XDG_RUNTIME_DIR/aster/shell.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Override the config directory (default: $XDG_CONFIG_HOME/aster)
    #[arg(long)]
    config_dir: Option<PathBuf>,
    /// Compositor adapter (default: auto-detect from environment)
    #[arg(long, value_enum, default_value = "auto")]
    compositor: CompositorArg,
    /// Log output format (JSON is the default for journald)
    #[arg(long, value_enum, default_value = "json")]
    log_format: LogFormat,
    /// Log filter, e.g. info or aster_ui=debug (env: ASTER_LOG)
    #[arg(long)]
    log_level: Option<String>,
}

fn init_logging(args: &Args) {
    let level = args
        .log_level
        .clone()
        .or_else(|| std::env::var("ASTER_LOG").ok())
        .unwrap_or_else(|| "info".to_string());
    let filter = EnvFilter::try_new(&level).unwrap_or_else(|_| EnvFilter::new("info"));
    match args.log_format {
        LogFormat::Json => {
            let _ = tracing_subscriber::fmt()
                .json()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .try_init();
        }
        LogFormat::Pretty => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .try_init();
        }
    }
}

fn main() {
    let args = Args::parse();
    init_logging(&args);
    match run(args) {
        Ok(()) => {}
        Err(code) => std::process::exit(code),
    }
}

fn run(args: Args) -> Result<(), i32> {
    let paths = ConfigPaths::from_env()
        .with_config_dir(args.config_dir.clone())
        .with_socket(args.socket.clone());
    let store = Arc::new(ConfigStore::new(paths.clone()));
    let config_snapshot = store.snapshot();
    for diag in config_snapshot.diagnostics.iter().take(12) {
        tracing::warn!(
            target: "config",
            severity = ?diag.severity,
            code = %diag.code,
            path = ?diag.path,
            file = ?diag.file,
            message = %diag.message,
            "configuration diagnostic"
        );
    }
    if config_snapshot.degraded {
        tracing::warn!(
            target: "config",
            path = %paths.shell_config.display(),
            "configuration is degraded; using last-known-good/default settings"
        );
    }
    let scheme = SchemeState::load_or_default(&paths.scheme_state);
    let (desktop, desktop_warnings) = DesktopIndex::discover();
    for warning in desktop_warnings.iter().take(10) {
        tracing::warn!(target: "shell.desktop", warning, "desktop entry warning");
    }

    // Register bundled fonts before GTK/Pango initialises its font maps.
    match fonts::register_bundled_fonts(&paths.cache_dir) {
        Ok(path) => tracing::info!(target: "shell.ui", font = %path.display(), "registered bundled Google Sans Flex"),
        Err(err) => tracing::warn!(target: "shell.ui", error = %err, "bundled font unavailable; Pango will use system fallback fonts"),
    }

    gtk4::init().map_err(|err| {
        tracing::error!(target: "shell.ui", error = %err, "failed to initialise GTK4 (is WAYLAND_DISPLAY set?)");
        3
    })?;
    if !gtk4_layer_shell::is_supported() {
        tracing::error!(target: "shell.ui", "wlr-layer-shell is not supported by the active Wayland compositor");
        return Err(3);
    }

    let kind: CompositorKind = match args.compositor {
        CompositorArg::Hyprland => CompositorKind::Hyprland,
        CompositorArg::Niri => CompositorKind::Niri,
        CompositorArg::Auto => detect_kind().ok_or_else(|| {
            tracing::error!(
                target: "shell.ui",
                "no supported compositor detected (set HYPRLAND_INSTANCE_SIGNATURE or NIRI_SOCKET, or pass --compositor)"
            );
            3
        })?,
    };
    let session: Arc<dyn CompositorSession> = connect_kind(kind).map_err(|err| {
        tracing::error!(target: "shell.ui", compositor = ?kind, error = %err, "compositor adapter unavailable");
        3
    })?;
    let capabilities = session.capabilities();
    tracing::info!(
        target: "shell.ui",
        compositor = ?kind,
        version = %capabilities.version,
        topology = ?capabilities.surface_topology,
        layer_blur = ?capabilities.layer_blur,
        config_language = %capabilities.config_language,
        "compositor adapter ready"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| {
            tracing::error!(target: "shell.ui", error = %err, "failed to create async runtime");
            1
        })?;
    let cancel = CancelToken::new();
    let _runtime_guard = runtime.enter();

    let (comp_tx, comp_rx) = tokio::sync::mpsc::channel(128);
    let (audio_tx, audio_rx) = tokio::sync::mpsc::channel(128);
    let (config_tx, config_rx) = tokio::sync::mpsc::channel(32);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(64);
    let (intent_tx, intent_rx) = tokio::sync::mpsc::channel(256);

    let launcher_health = if desktop.is_empty() {
        Health::unavailable(
            "launcher_source_empty",
            "no .desktop entries found in XDG application directories",
            now_ms(),
        )
    } else {
        Health::available(now_ms())
    };
    let initial_domain = {
        let mut d = DomainState::new(Some(kind));
        d.compositor_health = Health::starting(now_ms());
        d
    };
    let initial_view = ShellView::build(
        Some(kind),
        Some(capabilities.clone()),
        initial_domain,
        &config_snapshot,
        &scheme,
        launcher_health,
        desktop.len(),
        &paths.socket_path.to_string_lossy(),
    );
    let (view_tx, view_rx) = tokio::sync::watch::channel(Arc::new(initial_view));
    let (events_tx, _) = tokio::sync::broadcast::channel(256);

    let audio = spawn_pulse_audio(audio_tx, cancel.child());
    let config_watcher = store
        .spawn_watcher(config_tx, cancel.child())
        .map_err(|err| {
            tracing::warn!(target: "config", error = %err, "configuration watcher failed to start; manual reload still works");
            0
        })
        .ok();
    let _config_watcher = config_watcher;

    let controller = Controller::new(ControllerDeps {
        session: Arc::clone(&session),
        audio,
        config_store: Arc::clone(&store),
        config_snapshot,
        scheme,
        desktop,
        socket_path: paths.socket_path.clone(),
        view_tx: view_tx.clone(),
        events_tx: events_tx.clone(),
    });
    session.start(comp_tx, cancel.child()).map_err(|err| {
        tracing::error!(target: "shell.ui", error = %err, "failed to start compositor event stream");
        3
    })?;
    let ipc = start_ipc_server(
        paths.socket_path.clone(),
        cmd_tx.clone(),
        events_tx.clone(),
        cancel.child(),
    )
    .map_err(|err| {
        tracing::error!(target: "ipc", error = %err, "failed to bind shell IPC socket");
        match err {
            aster_ui::ipc_server::IpcServerError::AlreadyRunning(_) => 6,
            _ => 1,
        }
    })?;
    tracing::info!(
        target: "ipc",
        socket = %ipc.socket_path.display(),
        protocol = PROTOCOL_VERSION,
        "IPC server listening"
    );

    runtime.spawn(controller.run(comp_rx, audio_rx, config_rx, cmd_rx, intent_rx, cancel.child()));

    let main_loop = glib::MainLoop::new(None, false);
    let ui = Ui::new(main_loop.clone(), view_rx.borrow().clone(), intent_tx.clone());
    tracing::info!(target: "shell.ui", revision = view_rx.borrow().config_revision, "aster-shell ready");

    // Bridge tokio watch updates to the GTK main thread (coalesced latest view).
    {
        let mut rx = view_tx.subscribe();
        let ui_weak = std::rc::Rc::downgrade(&ui);
        glib::MainContext::default().spawn_local(async move {
            while rx.changed().await.is_ok() {
                let view = rx.borrow_and_update().clone();
                match ui_weak.upgrade() {
                    Some(ui) => ui.apply_view(view),
                    None => break,
                }
            }
        });
    }

    // Shutdown on SIGINT/SIGTERM: cancel tasks, quit GTK loop, clean socket.
    {
        let cancel = cancel.clone();
        let main_loop = main_loop.clone();
        runtime.spawn(async move {
            let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
            let term = async {
                match terminate.as_mut() {
                    Some(sig) => {
                        sig.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            let intr = async {
                match interrupt.as_mut() {
                    Some(sig) => {
                        sig.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = term => {}
                _ = intr => {}
                _ = cancel.cancelled() => {}
            }
            cancel.cancel();
            let main_loop_send = main_loop.clone();
            glib::MainContext::default().invoke(move || main_loop_send.quit());
        });
    }

    main_loop.run();
    cancel.cancel();
    ui.shutdown();
    let _ = runtime.block_on(async {
        let _ = tokio::time::timeout(Duration::from_millis(1200), ipc.wait()).await;
    });
    runtime.shutdown_timeout(Duration::from_millis(500));
    tracing::info!(target: "shell.ui", "aster-shell stopped");
    Ok(())
}
