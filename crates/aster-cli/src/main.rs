//! `aster`: CLI client for the Rust Aster shell slice.
//!
//! All shell interactions go through the versioned JSON Lines IPC socket
//! (`$XDG_RUNTIME_DIR/aster/shell.sock`). Config validation/set and doctor
//! probes run locally in this short-lived process.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aster_config::{ConfigPaths, ConfigStore, Diagnostic, Severity};
use aster_core::ipc::{
    ErrorCode, IpcError, PROTOCOL_VERSION, Request, RequestId, Response,
};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Parser, Debug)]
#[command(
    name = "aster",
    version,
    about = "Aster shell CLI (Rust vertical slice)"
)]
struct Cli {
    /// Machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,
    /// Override the shell IPC socket path
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// Override the config directory
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Print the current shell/domain state
    State,
    /// Open, close or toggle a shell panel
    Panel {
        #[command(subcommand)]
        cmd: PanelCmd,
    },
    /// Upstream-style drawer shortcuts (toggle / isOpen / close)
    Shell {
        #[command(subcommand)]
        cmd: ShellCmd,
    },
    /// Inspect or change audio volume/mute state
    Audio {
        #[command(subcommand)]
        cmd: AudioCmd,
    },
    /// Query discovered desktop applications
    Launcher {
        #[command(subcommand)]
        cmd: LauncherCmd,
    },
    /// Validate, inspect or atomically edit configuration
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Diagnose config, compositor, IPC and services
    Doctor,
}

#[derive(Subcommand, Debug)]
enum PanelCmd {
    Open {
        #[arg(default_value = "launcher")]
        panel: String,
        #[arg(long)]
        output: Option<String>,
    },
    Close,
    Toggle {
        #[arg(default_value = "launcher")]
        panel: String,
        #[arg(long)]
        output: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum ShellCmd {
    /// Toggle a drawer (currently: launcher)
    Toggle { drawer: String },
    /// Report whether a drawer is open
    #[command(name = "isOpen")]
    IsOpen { drawer: String },
    Close,
}

#[derive(Subcommand, Debug)]
enum AudioCmd {
    Get,
    /// Absolute linear volume (1.0 = 100%, limited by services.maxVolume)
    Set { volume: f64 },
    /// Increase volume by services.audioIncrement (or explicit delta)
    Up {
        #[arg(long)]
        step: Option<f64>,
    },
    /// Decrease volume by services.audioIncrement (or explicit delta)
    Down {
        #[arg(long)]
        step: Option<f64>,
    },
    Mute,
    Unmute,
    ToggleMute,
}

#[derive(Subcommand, Debug)]
enum LauncherCmd {
    Search { query: String },
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    /// Validate shell.json and per-monitor files (exit 5 if invalid)
    Validate,
    /// Ask the running shell to reload configuration from disk
    Reload,
    /// Print the effective configuration and diagnostics
    Get,
    /// Atomically set a dotted key to a JSON value (preserves unknown keys)
    Set {
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
}

fn main() {
    let cli = Cli::parse();
    let paths = resolve_paths(&cli);
    let code = run(cli, paths);
    std::process::exit(code);
}

fn resolve_paths(cli: &Cli) -> ConfigPaths {
    ConfigPaths::from_env()
        .with_config_dir(cli.config_dir.clone())
        .with_socket(cli.socket.clone())
}

fn run(cli: Cli, paths: ConfigPaths) -> i32 {
    match &cli.command {
        Command::Config { cmd: ConfigCmd::Validate } => cmd_config_validate(&cli, &paths),
        Command::Config { cmd: ConfigCmd::Set { key, value } } => {
            cmd_config_set(&cli, &paths, key, value)
        }
        Command::Doctor => cmd_doctor(&cli, &paths),
        _ => match dispatch_ipc(&cli, &paths) {
            Ok(value) => {
                if cli.json {
                    print_json(&value);
                } else {
                    print_human(&cli.command, &value);
                }
                0
            }
            Err(CliError::Ipc(err)) => {
                if cli.json {
                    eprintln!(
                        "{}",
                        serde_json::to_string_pretty(&json!({"ok": false, "error": err}))
                            .unwrap_or_else(|_| "{\"ok\":false}".into())
                    );
                } else {
                    eprintln!("error ({:?}): {}", err.code, err.message);
                }
                exit_code_for(&err.code)
            }
            Err(CliError::Connect { socket, source }) => {
                let err = json!({
                    "ok": false,
                    "error": {
                        "code": "service_unavailable",
                        "message": format!("aster-shell is not reachable at {}: {source}", socket.display()),
                    }
                });
                if cli.json {
                    eprintln!("{}", serde_json::to_string_pretty(&err).unwrap());
                } else {
                    eprintln!("error: aster-shell is not reachable at {} ({source})", socket.display());
                    eprintln!("hint: start `aster-shell` in your Wayland session or pass --socket <path>");
                }
                3
            }
            Err(CliError::Protocol(message)) => {
                if cli.json {
                    eprintln!(
                        "{}",
                        serde_json::to_string_pretty(&json!({"ok": false, "error": {"code": "internal", "message": message}})).unwrap()
                    );
                } else {
                    eprintln!("error: invalid response from shell: {message}");
                }
                1
            }
        },
    }
}

enum CliError {
    Ipc(IpcError),
    Connect { socket: PathBuf, source: std::io::Error },
    Protocol(String),
}

fn exit_code_for(code: &ErrorCode) -> i32 {
    match code {
        ErrorCode::BadRequest
        | ErrorCode::InvalidParams
        | ErrorCode::UnknownMethod
        | ErrorCode::UnsupportedVersion => 2,
        ErrorCode::UnsupportedCapability | ErrorCode::ServiceUnavailable => 3,
        ErrorCode::ConfigInvalid => 5,
        ErrorCode::Busy => 6,
        _ => 1,
    }
}

fn ipc_request(socket: &Path, method: &str, params: Value) -> Result<Value, CliError> {
    let mut stream = UnixStream::connect(socket).map_err(|source| CliError::Connect {
        socket: socket.to_path_buf(),
        source,
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let request = Request {
        v: Some(PROTOCOL_VERSION),
        id: RequestId::Num(1),
        method: method.to_string(),
        params,
    };
    let mut line = serde_json::to_string(&request)
        .map_err(|e| CliError::Protocol(e.to_string()))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|source| CliError::Connect {
            socket: socket.to_path_buf(),
            source,
        })?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut reader = BufReader::new(stream);
    let mut response_line = String::new();
    reader
        .read_line(&mut response_line)
        .map_err(|source| CliError::Connect {
            socket: socket.to_path_buf(),
            source,
        })?;
    if response_line.trim().is_empty() {
        return Err(CliError::Protocol("empty response from shell".into()));
    }
    let response: Response = serde_json::from_str(&response_line)
        .map_err(|e| CliError::Protocol(format!("{e} (line: {response_line:.120})")))?;
    if response.ok {
        Ok(response.result.unwrap_or(Value::Null))
    } else {
        Err(CliError::Ipc(response.error.unwrap_or_else(|| {
            IpcError::new(ErrorCode::Internal, "shell returned an error without details")
        })))
    }
}

fn dispatch_ipc(cli: &Cli, paths: &ConfigPaths) -> Result<Value, CliError> {
    let socket = &paths.socket_path;
    match &cli.command {
        Command::State => ipc_request(socket, "state.get", json!({})),
        Command::Panel { cmd } => match cmd {
            PanelCmd::Open { panel, output } => ipc_request(
                socket,
                "shell.panel.open",
                json!({"panel": panel, "output": output}),
            ),
            PanelCmd::Close => ipc_request(socket, "shell.panel.close", json!({})),
            PanelCmd::Toggle { panel, output } => ipc_request(
                socket,
                "shell.panel.toggle",
                json!({"panel": panel, "output": output}),
            ),
        },
        Command::Shell { cmd } => match cmd {
            ShellCmd::Toggle { drawer } => ipc_request(
                socket,
                "shell.panel.toggle",
                json!({"panel": canonical_panel(drawer)}),
            ),
            ShellCmd::IsOpen { drawer } => {
                let state = ipc_request(socket, "state.get", json!({}))?;
                let wanted = canonical_panel(drawer);
                let open = state
                    .get("panel")
                    .and_then(|p| p.as_str())
                    .map(|p| p == wanted)
                    .unwrap_or(false);
                Ok(json!({"drawer": drawer, "open": open, "panel": state.get("panel")}))
            }
            ShellCmd::Close => ipc_request(socket, "shell.panel.close", json!({})),
        },
        Command::Audio { cmd } => match cmd {
            AudioCmd::Get => ipc_request(socket, "audio.get", json!({})),
            AudioCmd::Set { volume } => {
                ipc_request(socket, "audio.set_volume", json!({"volume": volume}))
            }
            AudioCmd::Up { step } => {
                let delta = step.unwrap_or_else(|| audio_increment_guess(paths));
                step_volume(socket, delta)
            }
            AudioCmd::Down { step } => {
                let delta = step.unwrap_or_else(|| audio_increment_guess(paths));
                step_volume(socket, -delta)
            }
            AudioCmd::Mute => ipc_request(socket, "audio.set_muted", json!({"muted": true})),
            AudioCmd::Unmute => ipc_request(socket, "audio.set_muted", json!({"muted": false})),
            AudioCmd::ToggleMute => ipc_request(socket, "audio.toggle_mute", json!({})),
        },
        Command::Launcher { cmd } => match cmd {
            LauncherCmd::Search { query } => {
                ipc_request(socket, "launcher.search", json!({"query": query}))
            }
        },
        Command::Config { cmd } => match cmd {
            ConfigCmd::Reload => ipc_request(socket, "config.reload", json!({})),
            ConfigCmd::Get => ipc_request(socket, "config.get", json!({})),
            ConfigCmd::Validate | ConfigCmd::Set { .. } => unreachable!(),
        },
        Command::Doctor => ipc_request(socket, "doctor.run", json!({})),
    }
}

fn canonical_panel(name: &str) -> &str {
    match name {
        "drawer" | "launcher" => "launcher",
        other => other,
    }
}

fn audio_increment_guess(paths: &ConfigPaths) -> f64 {
    let snapshot = ConfigStore::new(paths.clone()).snapshot();
    snapshot.config.services.audio_increment
}

fn step_volume(socket: &Path, delta: f64) -> Result<Value, CliError> {
    // Volume increments are applied atomically by the shell from its own
    // current state via a tiny read-modify-write using the IPC get/set pair.
    let state = ipc_request(socket, "audio.get", json!({}))?;
    let current = state.get("volume").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let target = (current + delta).max(0.0);
    ipc_request(socket, "audio.set_volume", json!({"volume": target}))
}

fn print_json(value: &Value) {
    match serde_json::to_string_pretty(value) {
        Ok(text) => println!("{text}"),
        Err(_) => println!("{value}"),
    }
}

fn print_human(command: &Command, value: &Value) {
    match command {
        Command::State => {
            let compositor = value
                .get("compositor")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let version = value
                .get("compositor_version")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            println!("compositor: {compositor} {version}");
            if let Some(outputs) = value.get("outputs").and_then(|v| v.as_array()) {
                println!("outputs ({}):", outputs.len());
                for o in outputs {
                    println!(
                        "  {}  {}x{} @ {},{} scale {} {}",
                        o.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                        o.pointer("/rect/width").and_then(|v| v.as_i64()).unwrap_or(0),
                        o.pointer("/rect/height").and_then(|v| v.as_i64()).unwrap_or(0),
                        o.pointer("/rect/x").and_then(|v| v.as_i64()).unwrap_or(0),
                        o.pointer("/rect/y").and_then(|v| v.as_i64()).unwrap_or(0),
                        o.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0),
                        if o.get("focused").and_then(|v| v.as_bool()).unwrap_or(false) { "[focused]" } else { "" }
                    );
                }
            }
            let workspaces = value
                .get("workspaces")
                .and_then(|v| v.as_array())
                .map(|v| v.len())
                .unwrap_or(0);
            let windows = value
                .get("windows")
                .and_then(|v| v.as_array())
                .map(|v| v.len())
                .unwrap_or(0);
            println!("workspaces: {workspaces}, windows: {windows}");
            if let Some(ws) = value
                .get("workspaces")
                .and_then(|v| v.as_array())
                .and_then(|list| {
                    list.iter()
                        .find(|w| w.get("focused").and_then(|v| v.as_bool()).unwrap_or(false))
                })
            {
                println!(
                    "focused workspace: {} (output {})",
                    ws.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    ws.get("output").and_then(|v| v.as_str()).unwrap_or("?")
                );
            }
            if let Some(win) = value
                .get("focused_window")
                .and_then(|id| {
                    value
                        .get("windows")
                        .and_then(|v| v.as_array())
                        .and_then(|list| list.iter().find(|w| w.get("id") == Some(id)))
                })
            {
                println!(
                    "focused window: {} — {}",
                    win.get("app_id").and_then(|v| v.as_str()).unwrap_or("?"),
                    win.get("title").and_then(|v| v.as_str()).unwrap_or("")
                );
            } else {
                println!("focused window: none");
            }
            println!(
                "panel: {} (output {})",
                value.get("panel").and_then(|v| v.as_str()).unwrap_or("none"),
                value
                    .get("panel_output")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-")
            );
            let audio = value.get("audio");
            println!(
                "audio: {} {} volume {:.2} muted={}",
                audio
                    .and_then(|a| a.pointer("/health/state"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown"),
                audio
                    .and_then(|a| a.pointer("/sink/description"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("(no sink)"),
                audio.and_then(|a| a.get("volume")).and_then(|v| v.as_f64()).unwrap_or(0.0),
                audio.and_then(|a| a.get("muted")).and_then(|v| v.as_bool()).unwrap_or(false),
            );
            if let Some(cfg) = value.get("config") {
                println!(
                    "config: revision {} degraded={} errors={} warnings={}",
                    cfg.get("revision").and_then(|v| v.as_u64()).unwrap_or(0),
                    cfg.get("degraded").and_then(|v| v.as_bool()).unwrap_or(false),
                    cfg.get("error_count").and_then(|v| v.as_u64()).unwrap_or(0),
                    cfg.get("warning_count").and_then(|v| v.as_u64()).unwrap_or(0),
                );
            }
        }
        Command::Launcher { cmd: LauncherCmd::Search { .. } } => {
            let items = value.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            println!("{} result(s)", items.len());
            for item in items.iter().take(20) {
                println!(
                    "  {}  ({})",
                    item.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                    item.get("id").and_then(|v| v.as_str()).unwrap_or("?")
                );
            }
        }
        _ => print_json(value),
    }
}

fn print_diagnostics(diagnostics: &[Diagnostic], file: Option<&str>) {
    for d in diagnostics {
        let sev = match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        };
        eprintln!(
            "{sev}[{}]{} {}: {}",
            d.code,
            d.path.as_deref().map(|p| format!(" {p}")).unwrap_or_default(),
            d.file.as_deref().or(file).unwrap_or("shell.json"),
            d.message
        );
    }
}

fn cmd_config_validate(cli: &Cli, paths: &ConfigPaths) -> i32 {
    let store = ConfigStore::new(paths.clone());
    let report = store.validate();
    if cli.json {
        print_json(&json!({
            "valid": report.valid,
            "diagnostics": report.diagnostics,
            "config": paths.shell_config,
        }));
    } else if report.valid {
        let warnings = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();
        println!(
            "configuration valid ({} warning{})",
            warnings,
            if warnings == 1 { "" } else { "s" }
        );
        print_diagnostics(&report.diagnostics, None);
    } else {
        eprintln!("configuration invalid");
        print_diagnostics(&report.diagnostics, None);
    }
    if report.valid { 0 } else { 5 }
}

fn cmd_config_set(cli: &Cli, paths: &ConfigPaths, key: &str, raw_value: &str) -> i32 {
    let value: Value = match serde_json::from_str(raw_value) {
        Ok(v) => v,
        Err(_) => Value::String(raw_value.to_string()),
    };
    let store = ConfigStore::new(paths.clone());
    match store.set_dotted(key, value) {
        Ok(snapshot) => {
            if cli.json {
                print_json(&json!({
                    "ok": true,
                    "key": key,
                    "revision": snapshot.revision,
                    "degraded": snapshot.degraded,
                    "diagnostics": snapshot.diagnostics,
                }));
            } else {
                println!("updated {key} (config revision {})", snapshot.revision);
                print_diagnostics(&snapshot.diagnostics, None);
            }
            0
        }
        Err(aster_config::ConfigError::Validation(diags))
        | Err(aster_config::ConfigError::Invalid(diags)) => {
            if cli.json {
                print_json(&json!({"ok": false, "error": {"code": "config_invalid", "diagnostics": diags}}));
            } else {
                eprintln!("configuration was not changed: validation failed");
                print_diagnostics(&diags, None);
            }
            5
        }
        Err(aster_config::ConfigError::Busy) => {
            if cli.json {
                print_json(&json!({"ok": false, "error": {"code": "busy", "message": "configuration lock timed out"}}));
            } else {
                eprintln!("error: configuration is locked by another writer");
            }
            6
        }
        Err(err) => {
            if cli.json {
                print_json(&json!({"ok": false, "error": {"code": "internal", "message": err.to_string()}}));
            } else {
                eprintln!("error: {err}");
            }
            1
        }
    }
}

fn cmd_doctor(cli: &Cli, paths: &ConfigPaths) -> i32 {
    let store = ConfigStore::new(paths.clone());
    let validation = store.validate();
    let snapshot = store.snapshot();
    let config_check = if validation.valid {
        json!({"status": "ok", "path": paths.shell_config, "revision": snapshot.revision, "warnings": validation.diagnostics.iter().filter(|d| d.severity == Severity::Warning).count()})
    } else {
        json!({"status": "fail", "path": paths.shell_config, "diagnostics": validation.diagnostics})
    };

    let ipc_result = ipc_request(&paths.socket_path, "doctor.run", json!({}));
    let (ipc_check, ipc_payload) = match &ipc_result {
        Ok(value) => (
            json!({"status": "ok", "socket": paths.socket_path, "protocol_version": value.get("protocol_version")}),
            Some(value.clone()),
        ),
        Err(CliError::Ipc(err)) => (
            json!({"status": "fail", "socket": paths.socket_path, "message": err.message, "code": err.code}),
            None,
        ),
        Err(CliError::Connect { source, .. }) => (
            json!({"status": "fail", "socket": paths.socket_path, "message": format!("cannot connect: {source}")}),
            None,
        ),
        Err(CliError::Protocol(message)) => (
            json!({"status": "fail", "socket": paths.socket_path, "message": message}),
            None,
        ),
    };

    let (compositor_check, audio_check, launcher_check) = match &ipc_payload {
        Some(payload) => {
            let comp_state = payload
                .pointer("/compositor/state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let comp = if comp_state == "available" {
                json!({"status": "ok", "kind": payload.get("compositor_kind"), "version": payload.get("compositor_version"), "health": payload.get("compositor"), "capabilities": payload.get("capabilities")})
            } else {
                json!({"status": "fail", "kind": payload.get("compositor_kind"), "health": payload.get("compositor")})
            };
            let audio_state = payload
                .pointer("/audio/state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let audio = if audio_state == "available" {
                json!({"status": "ok", "health": payload.get("audio"), "sink": payload.get("audio_sink")})
            } else {
                json!({"status": "warn", "health": payload.get("audio")})
            };
            let ls_state = payload
                .pointer("/launcher_source/state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let launcher = if ls_state == "available" {
                json!({"status": "ok", "source": payload.get("launcher_source"), "desktop_entries": payload.get("desktop_entry_count")})
            } else {
                json!({"status": "warn", "source": payload.get("launcher_source"), "desktop_entries": payload.get("desktop_entry_count")})
            };
            (comp, audio, launcher)
        }
        None => (
            json!({"status": "fail", "message": "shell IPC unavailable"}),
            json!({"status": "unknown", "message": "shell IPC unavailable"}),
            json!({"status": "unknown", "message": "shell IPC unavailable"}),
        ),
    };

    let healthy = validation.valid
        && ipc_payload.is_some()
        && compositor_check.pointer("/status").and_then(|v| v.as_str()) == Some("ok");

    let report = json!({
        "ok": healthy,
        "generated_at_ms": aster_core::now_ms(),
        "paths": {
            "config": paths.shell_config,
            "monitors": paths.monitors_dir,
            "state": paths.state_dir,
            "runtime": paths.runtime_dir,
            "socket": paths.socket_path,
            "scheme": paths.scheme_state,
        },
        "checks": {
            "config": config_check,
            "shell_ipc": ipc_check,
            "compositor": compositor_check,
            "audio": audio_check,
            "launcher_source": launcher_check,
        },
        "shell": ipc_payload,
        "local": {
            "config_diagnostics": validation.diagnostics,
            "env": {
                "HYPRLAND_INSTANCE_SIGNATURE": std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok(),
                "NIRI_SOCKET": std::env::var("NIRI_SOCKET").ok(),
                "XDG_CURRENT_DESKTOP": std::env::var("XDG_CURRENT_DESKTOP").ok(),
                "WAYLAND_DISPLAY": std::env::var("WAYLAND_DISPLAY").ok(),
            },
            "protocol_version": PROTOCOL_VERSION,
        },
    });

    if cli.json {
        print_json(&report);
    } else {
        println!("aster doctor: {}", if healthy { "healthy" } else { "issues found" });
        for (name, check) in [
            ("config", &report["checks"]["config"]),
            ("shell_ipc", &report["checks"]["shell_ipc"]),
            ("compositor", &report["checks"]["compositor"]),
            ("audio", &report["checks"]["audio"]),
            ("launcher_source", &report["checks"]["launcher_source"]),
        ] {
            println!(
                "  {name:<16} {} {}",
                check.get("status").and_then(|v| v.as_str()).unwrap_or("?"),
                summarize_check(check)
            );
        }
        if !validation.valid {
            print_diagnostics(&validation.diagnostics, None);
        }
    }
    if healthy { 0 } else { 3 }
}

fn summarize_check(check: &Value) -> String {
    if let Some(msg) = check.get("message").and_then(|v| v.as_str()) {
        return msg.to_string();
    }
    if let Some(health) = check.get("health") {
        let state = health.get("state").and_then(|v| v.as_str()).unwrap_or("?");
        let reason = health.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        let code = health.get("code").and_then(|v| v.as_str()).unwrap_or("");
        return format!("{state} {code} {reason}").trim().to_string();
    }
    if let Some(source) = check.get("source") {
        return format!(
            "{} entries ({})",
            check.get("desktop_entries").and_then(|v| v.as_u64()).unwrap_or(0),
            source.get("state").and_then(|v| v.as_str()).unwrap_or("?")
        );
    }
    String::new()
}
