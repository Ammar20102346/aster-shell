//! Niri adapter: `niri msg --json event-stream` for live events, JSON queries
//! for snapshots and `niri msg action ...` for compositor commands.

use crate::types::*;
use aster_core::{
    CancelToken, CompositorKind, CompositorSnapshot, Health, LogicalRect, Output, OutputId,
    Transform, Window, WindowId, Workspace, WorkspaceId, now_ms,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

const REQUEST_TIMEOUT: Duration = Duration::from_millis(2000);
const EVENT_COALESCE: Duration = Duration::from_millis(15);
const BACKOFF_START: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

pub fn niri_capabilities(version: &str) -> CompositorCapabilities {
    CompositorCapabilities {
        kind: CompositorKind::Niri,
        version: version.to_string(),
        workspace_model: WorkspaceModel::ScrollableColumns,
        surface_topology: SurfaceTopology::SizedRegions,
        special_workspaces: Capability::unsupported(
            "Niri has no special-workspace type; hide special workspace controls",
        ),
        window_groups: Capability::unsupported(
            "Niri columns/tabs are not Aster window groups; controls are hidden",
        ),
        window_rules: Capability::partial("Niri window rules are KDL config, not runtime IPC"),
        layer_blur: LayerBlurPolicy::WholeSurface,
        modal_focus: ModalFocusSupport::ExclusiveLayer,
        keyboard_layout_switch: Capability::native(),
        global_shortcuts: GlobalShortcutSupport::CompositorBindings,
        window_preview: Capability::unsupported("Niri window preview capture is not implemented"),
        screen_capture: ScreenCaptureSupport::Portal { verified: false },
        idle_notify: Capability::partial("logind/idle integration arrives in a later slice"),
        session_lock_restore: Capability::unsupported("Niri has no session-lock restore option"),
        cursor_position: Capability::unsupported("Niri IPC does not expose cursor position"),
        config_language: "kdl".into(),
    }
}

pub struct NiriSession {
    bin: String,
    socket: Option<OsString>,
    capabilities: CompositorCapabilities,
    resync: Arc<ResyncTrigger>,
    started: AtomicBool,
    latest: Arc<Mutex<Option<CompositorSnapshot>>>,
}

impl NiriSession {
    pub fn new() -> Result<Self, CompositorError> {
        let socket = std::env::var_os("NIRI_SOCKET")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| CompositorError::NotDetected("NIRI_SOCKET is not set".into()))?;
        let bin = std::env::var("ASTER_NIRI_BIN").unwrap_or_else(|_| "niri".to_string());
        let version = probe_version(&bin)?;
        let capabilities = niri_capabilities(&version);
        Ok(Self {
            bin,
            socket: Some(socket),
            capabilities,
            resync: shared_resync(),
            started: AtomicBool::new(false),
            latest: Arc::new(Mutex::new(None)),
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args);
        if let Some(socket) = &self.socket {
            cmd.env("NIRI_SOCKET", socket);
        }
        cmd.stdin(Stdio::null());
        cmd.kill_on_drop(true);
        cmd
    }

    async fn msg_action(&self, args: &[&str]) -> Result<(), CompositorError> {
        let output = tokio::time::timeout(REQUEST_TIMEOUT, self.command(args).output())
            .await
            .map_err(|_| CompositorError::Timeout(format!("niri msg {args:?} timed out")))?;
        let output = match output {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(CompositorError::NotRunning(format!(
                    "niri binary `{}` not found: {e}",
                    self.bin
                )));
            }
            Err(e) => return Err(CompositorError::Transport(format!("spawn niri: {e}"))),
        };
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            Err(CompositorError::CommandRejected(format!(
                "niri msg {args:?} failed ({}): {detail}",
                output.status
            )))
        }
    }

}

fn probe_version(bin: &str) -> Result<String, CompositorError> {
    let output = std::process::Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| CompositorError::NotRunning(format!("cannot run `{bin} --version`: {e}")))?;
    if !output.status.success() {
        return Err(CompositorError::NotRunning(format!(
            "`{bin} --version` exited with {}",
            output.status
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    // "niri 26.04 (v26.04-modified)"
    let mut parts = line.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some("niri"), Some(ver)) => Ok(ver.to_string()),
        _ => Ok(line.to_string()),
    }
}

#[async_trait::async_trait]
impl CompositorSession for NiriSession {
    fn kind(&self) -> CompositorKind {
        CompositorKind::Niri
    }

    fn capabilities(&self) -> CompositorCapabilities {
        self.capabilities.clone()
    }

    fn start(
        &self,
        events: mpsc::Sender<CompositorEvent>,
        cancel: CancelToken,
    ) -> Result<(), CompositorError> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(CompositorError::AlreadyStarted);
        }
        let bin = self.bin.clone();
        let socket = self.socket.clone();
        let resync = Arc::clone(&self.resync);
        let latest = Arc::clone(&self.latest);
        tokio::spawn(async move {
            run_niri(Runtime { bin, socket, latest }, events, cancel, resync).await;
        });
        Ok(())
    }

    async fn dispatch(&self, command: CompositorCommand) -> Result<(), CompositorError> {
        match command {
            CompositorCommand::FocusWorkspace(id) => {
                let reference = {
                    let guard = self.latest.lock().map_err(|_| {
                        CompositorError::Transport("workspace cache lock poisoned".into())
                    })?;
                    guard.as_ref().and_then(|snap| {
                        snap.workspaces
                            .iter()
                            .find(|w| w.id == id)
                            .map(|w| w.name.clone())
                    })
                };
                let Some(reference) = reference else {
                    return Err(CompositorError::CommandRejected(format!(
                        "workspace `{id}` is not present in the current Niri snapshot"
                    )));
                };
                self.msg_action(&["msg", "action", "focus-workspace", &reference])
                    .await
            }
            CompositorCommand::FocusWindow(id) => {
                if id.as_str().parse::<u64>().is_err() {
                    return Err(CompositorError::ProtocolMismatch(format!(
                        "invalid Niri window id `{id}`"
                    )));
                }
                self.msg_action(&["msg", "action", "focus-window", "--id", id.as_str()])
                    .await
            }
            CompositorCommand::CloseWindow(id) => {
                if id.as_str().parse::<u64>().is_err() {
                    return Err(CompositorError::ProtocolMismatch(format!(
                        "invalid Niri window id `{id}`"
                    )));
                }
                self.msg_action(&["msg", "action", "close-window", "--id", id.as_str()])
                    .await
            }
        }
    }

    async fn resync(&self) -> Result<(), CompositorError> {
        if !self.started.load(Ordering::SeqCst) {
            return Err(CompositorError::NotRunning("adapter is not started".into()));
        }
        self.resync.trigger();
        Ok(())
    }
}

struct Runtime {
    bin: String,
    socket: Option<OsString>,
    latest: Arc<Mutex<Option<CompositorSnapshot>>>,
}

impl Runtime {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args);
        if let Some(socket) = &self.socket {
            cmd.env("NIRI_SOCKET", socket);
        }
        cmd.stdin(Stdio::null());
        cmd.kill_on_drop(true);
        cmd
    }

    async fn msg_json(&self, args: &[&str]) -> Result<Value, CompositorError> {
        let output = tokio::time::timeout(REQUEST_TIMEOUT, self.command(args).output())
            .await
            .map_err(|_| CompositorError::Timeout(format!("niri msg {args:?} timed out")))?;
        let output = output.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CompositorError::NotRunning(format!("niri binary `{}` not found: {e}", self.bin))
            } else {
                CompositorError::Transport(format!("spawn niri: {e}"))
            }
        })?;
        if !output.status.success() {
            return Err(CompositorError::CommandRejected(format!(
                "niri msg {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        serde_json::from_slice(&output.stdout).map_err(|e| {
            CompositorError::ProtocolMismatch(format!("invalid JSON from niri msg: {e}"))
        })
    }

    async fn fetch_snapshot(&self) -> Result<CompositorSnapshot, CompositorError> {
        let (outputs, workspaces, windows) = tokio::try_join!(
            self.msg_json(&["msg", "-j", "outputs"]),
            self.msg_json(&["msg", "-j", "workspaces"]),
            self.msg_json(&["msg", "-j", "windows"]),
        )?;
        let focused_output = self
            .msg_json(&["msg", "-j", "focused-output"])
            .await
            .unwrap_or(Value::Null);
        let snapshot = parse_snapshot(&outputs, &workspaces, &windows, &focused_output)?;
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(snapshot.clone());
        }
        Ok(snapshot)
    }
}

fn relevant_event_line(line: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.keys().any(|key| {
        matches!(
            key.as_str(),
            "WorkspacesChanged"
                | "WorkspacesReordered"
                | "WorkspaceActivated"
                | "WorkspaceUrgencyChanged"
                | "WorkspaceActiveWindowChanged"
                | "WindowsChanged"
                | "WindowOpenedOrChanged"
                | "WindowClosed"
                | "WindowFocusChanged"
                | "WindowUrgencyChanged"
                | "WindowLayoutsChanged"
                | "OutputsChanged"
                | "OutputConnected"
                | "OutputDisconnected"
        )
    })
}

async fn terminate_child(child: &mut Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(600), child.wait()).await;
}

async fn run_niri(
    runtime: Runtime,
    events: mpsc::Sender<CompositorEvent>,
    cancel: CancelToken,
    resync: Arc<ResyncTrigger>,
) {
    let _ = events
        .send(CompositorEvent::Health(Health::starting(now_ms())))
        .await;
    let mut backoff = BACKOFF_START;
    let mut first_snapshot_sent = false;
    let mut last_success_ms: Option<u64> = None;

    loop {
        if cancel.is_cancelled() {
            break;
        }
        let mut child = match runtime
            .command(&["msg", "-j", "event-stream"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                let now = now_ms();
                let (code, health) = if e.kind() == std::io::ErrorKind::NotFound {
                    (
                        "niri_binary_missing",
                        Health::unavailable(
                            "niri_binary_missing",
                            format!("niri binary `{}` not found: {e}", runtime.bin),
                            now,
                        ),
                    )
                } else {
                    (
                        "niri_spawn_failed",
                        Health::degraded(
                            "niri_spawn_failed",
                            format!("cannot spawn niri event stream: {e}"),
                            now,
                        ),
                    )
                };
                tracing::warn!(target: "compositor.niri", code, error = %e, "failed to start niri event stream");
                let _ = events.send(CompositorEvent::Health(health)).await;
                if code == "niri_binary_missing" {
                    return;
                }
                if !wait_backoff(&cancel, &mut backoff).await {
                    break;
                }
                continue;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            let now = now_ms();
            let _ = events
                .send(CompositorEvent::Health(Health::degraded(
                    "niri_no_stdout",
                    "niri event stream has no stdout pipe",
                    now,
                )))
                .await;
            terminate_child(&mut child).await;
            return;
        };
        let mut reader = BufReader::new(stdout);

        // Snapshot after subscribing (Niri's event stream does not re-send outputs).
        let snapshot = match runtime.fetch_snapshot().await {
            Ok(s) => s,
            Err(err) => {
                terminate_child(&mut child).await;
                if !report_failure(&events, &err, &mut backoff, last_success_ms, &cancel).await {
                    break;
                }
                continue;
            }
        };
        let now = now_ms();
        last_success_ms = Some(now);
        backoff = BACKOFF_START;
        let was_first = !first_snapshot_sent;
        first_snapshot_sent = true;
        if events
            .send(CompositorEvent::Health(Health::available(now)))
            .await
            .is_err()
        {
            terminate_child(&mut child).await;
            return;
        }
        let initial = if was_first {
            CompositorEvent::State(snapshot)
        } else {
            CompositorEvent::Resync(snapshot)
        };
        if events.send(initial).await.is_err() {
            terminate_child(&mut child).await;
            return;
        }
        tracing::info!(
            target: "compositor.niri",
            reconnected = !was_first,
            "niri event stream connected"
        );

        let mut line = String::new();
        let mut failure: Option<CompositorError> = None;
        loop {
            line.clear();
            tokio::select! {
                _ = cancel.cancelled() => {
                    failure = None;
                    break;
                }
                _ = resync.notified() => {
                    match runtime.fetch_snapshot().await {
                        Ok(snapshot) => {
                            last_success_ms = Some(now_ms());
                            if events.send(CompositorEvent::State(snapshot)).await.is_err() {
                                failure = None;
                                break;
                            }
                        }
                        Err(e) => {
                            failure = Some(e);
                            break;
                        }
                    }
                }
                read = reader.read_line(&mut line) => {
                    match read {
                        Ok(0) => {
                            failure = Some(CompositorError::Transport("niri event stream exited".into()));
                            break;
                        }
                        Err(e) => {
                            failure = Some(CompositorError::Transport(format!("niri event read: {e}")));
                            break;
                        }
                        Ok(_) => {
                            if relevant_event_line(&line) {
                                // Coalesce bursts of related events.
                                loop {
                                    line.clear();
                                    match tokio::time::timeout(EVENT_COALESCE, reader.read_line(&mut line)).await {
                                        Err(_) => break,
                                        Ok(Ok(0)) => {
                                            failure = Some(CompositorError::Transport("niri event stream exited".into()));
                                            break;
                                        }
                                        Ok(Err(e)) => {
                                            failure = Some(CompositorError::Transport(format!("niri event read: {e}")));
                                            break;
                                        }
                                        Ok(Ok(_)) => continue,
                                    }
                                }
                                if failure.is_some() {
                                    break;
                                }
                                match runtime.fetch_snapshot().await {
                                    Ok(snapshot) => {
                                        last_success_ms = Some(now_ms());
                                        if events.send(CompositorEvent::State(snapshot)).await.is_err() {
                                            break;
                                        }
                                    }
                                    Err(e) => {
                                        failure = Some(e);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        terminate_child(&mut child).await;
        if cancel.is_cancelled() {
            break;
        }
        if let Some(err) = failure {
            if !report_failure(&events, &err, &mut backoff, last_success_ms, &cancel).await {
                break;
            }
        } else {
            break;
        }
    }
}

async fn report_failure(
    events: &mpsc::Sender<CompositorEvent>,
    err: &CompositorError,
    backoff: &mut Duration,
    last_success_ms: Option<u64>,
    cancel: &CancelToken,
) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    let now = now_ms();
    let jitter_ms = now % 100;
    *backoff = (*backoff).min(BACKOFF_MAX);
    let retry_at = now + backoff.as_millis() as u64 + jitter_ms;
    let health = Health::degraded(
        "compositor_stream_disconnected",
        format!("Niri event stream unavailable: {err}"),
        now,
    )
    .with_retry_at(Some(retry_at))
    .with_last_success(last_success_ms);
    tracing::warn!(
        target: "compositor.niri",
        error = %err,
        backoff_ms = backoff.as_millis() as u64,
        "niri event stream unavailable; retrying"
    );
    if events
        .send(CompositorEvent::Health(health))
        .await
        .is_err()
    {
        return false;
    }
    wait_backoff(cancel, backoff).await
}

async fn wait_backoff(cancel: &CancelToken, backoff: &mut Duration) -> bool {
    let jitter_ms = now_ms() % 100;
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(*backoff + Duration::from_millis(jitter_ms)) => {
            *backoff = (*backoff * 2).min(BACKOFF_MAX);
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshot parsing (pure, fixture-tested)
// ---------------------------------------------------------------------------

fn transform_from_niri(value: Option<&str>) -> Transform {
    let Some(raw) = value else { return Transform::Normal };
    let key: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    match key.as_str() {
        "rotate90" | "90" | "90deg" => Transform::Rot90,
        "rotate180" | "180" | "180deg" => Transform::Rot180,
        "rotate270" | "270" | "270deg" => Transform::Rot270,
        "flipped" => Transform::Flipped,
        "flipped90" | "flipped90deg" => Transform::Flipped90,
        "flipped180" | "flipped180deg" => Transform::Flipped180,
        "flipped270" | "flipped270deg" => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

pub fn parse_snapshot(
    outputs: &Value,
    workspaces: &Value,
    windows: &Value,
    focused_output: &Value,
) -> Result<CompositorSnapshot, CompositorError> {
    let outputs_map = outputs
        .as_object()
        .ok_or_else(|| CompositorError::ProtocolMismatch("niri outputs is not an object".into()))?;
    let workspaces_arr = workspaces
        .as_array()
        .ok_or_else(|| CompositorError::ProtocolMismatch("niri workspaces is not an array".into()))?;
    let windows_arr = windows
        .as_array()
        .ok_or_else(|| CompositorError::ProtocolMismatch("niri windows is not an array".into()))?;

    let focused_output_name = focused_output
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let mut out_list: Vec<Output> = Vec::new();
    let mut output_ids: HashSet<String> = HashSet::new();
    for (key, info) in outputs_map {
        let name = info
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| key.clone());
        output_ids.insert(name.clone());
        let logical = info.get("logical");
        let get_i = |field: &str| {
            logical
                .and_then(|l| l.get(field))
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
        };
        let rect = LogicalRect::new(
            get_i("x") as i32,
            get_i("y") as i32,
            get_i("width") as i32,
            get_i("height") as i32,
        );
        let scale = logical
            .and_then(|l| l.get("scale"))
            .and_then(|v| v.as_f64())
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);
        let transform = transform_from_niri(logical.and_then(|l| l.get("transform")).and_then(|v| v.as_str()));
        let refresh_mhz = info
            .get("modes")
            .and_then(|v| v.as_array())
            .and_then(|modes| {
                let current = info
                    .get("current_mode")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                modes.get(current).or_else(|| modes.first())
            })
            .and_then(|mode| mode.get("refresh_rate").and_then(|v| v.as_u64()))
            .map(|v| v as u32);
        let make = info.get("make").and_then(|v| v.as_str()).unwrap_or("");
        let model = info.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let description = format!("{make} {model}").trim().to_string();
        let description = if description.is_empty() {
            name.clone()
        } else {
            description
        };
        let focused = focused_output_name.as_deref() == Some(name.as_str());
        out_list.push(Output {
            id: OutputId::new(name.clone()),
            name,
            description,
            rect,
            scale,
            transform,
            refresh_mhz,
            focused,
        });
    }
    out_list.sort_by(|a, b| a.name.cmp(&b.name));

    let mut windows_vec: Vec<Window> = Vec::new();
    let mut workspace_output: HashMap<String, OutputId> = HashMap::new();
    let mut focused_window: Option<WindowId> = None;
    for win in windows_arr {
        let Some(id) = win.get("id").and_then(|v| v.as_i64()) else {
            continue;
        };
        let workspace_id = win.get("workspace_id").and_then(|v| v.as_i64());
        let window = Window {
            id: WindowId::new(id.to_string()),
            title: win.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            app_id: win.get("app_id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            workspace: workspace_id.map(|w| WorkspaceId::new(w.to_string())),
            output: None, // filled after workspaces are parsed
            focused: win.get("is_focused").and_then(|v| v.as_bool()).unwrap_or(false),
            floating: win.get("is_floating").and_then(|v| v.as_bool()).unwrap_or(false),
            fullscreen: win
                .get("is_fullscreen")
                .or_else(|| win.get("fullscreen"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        };
        if window.focused && focused_window.is_none() {
            focused_window = Some(window.id.clone());
        }
        windows_vec.push(window);
    }

    let mut workspaces_vec: Vec<Workspace> = Vec::new();
    for ws in workspaces_arr {
        let Some(id) = ws.get("id").and_then(|v| v.as_i64()) else {
            continue;
        };
        let idx = ws.get("idx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let custom_name = ws
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let display_name = custom_name.clone().unwrap_or_else(|| idx.to_string());
        let output_raw = ws
            .get("output")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let output = output_raw
            .clone()
            .filter(|name| output_ids.contains(name))
            .map(OutputId::new);
        if let Some(out) = &output {
            workspace_output.insert(id.to_string(), out.clone());
        }
        let occupied = ws.get("active_window_id").map(|v| !v.is_null()).unwrap_or(false)
            || windows_vec
                .iter()
                .any(|w| w.workspace.as_ref().map(|w| w.as_str()) == Some(id.to_string().as_str()));
        workspaces_vec.push(Workspace {
            id: WorkspaceId::new(id.to_string()),
            name: display_name,
            output,
            active: ws.get("is_active").and_then(|v| v.as_bool()).unwrap_or(false),
            focused: ws.get("is_focused").and_then(|v| v.as_bool()).unwrap_or(false),
            urgent: ws.get("is_urgent").and_then(|v| v.as_bool()).unwrap_or(false),
            occupied,
            special: false,
            index: Some(idx),
        });
    }
    for window in &mut windows_vec {
        if let Some(ws) = &window.workspace {
            window.output = workspace_output.get(ws.as_str()).cloned();
        }
    }
    windows_vec.sort_by(|a, b| a.id.cmp(&b.id));

    let mut focused_output = focused_output_name
        .filter(|name| output_ids.contains(name))
        .map(OutputId::new);
    if focused_output.is_none() {
        focused_output = workspaces_vec
            .iter()
            .find(|w| w.focused)
            .and_then(|w| w.output.clone());
    }
    if focused_output.is_none() {
        focused_output = out_list.iter().find(|o| o.is_valid()).map(|o| o.id.clone());
    }
    // Mark focused output flag consistently even if focused-output query failed.
    if let Some(id) = &focused_output {
        for out in &mut out_list {
            out.focused = &out.id == id;
        }
    }

    Ok(CompositorSnapshot {
        outputs: out_list,
        workspaces: workspaces_vec,
        windows: windows_vec,
        focused_window,
        focused_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_niri_shape() {
        let outputs = json!({
            "winit": {
                "name": "winit", "make": "Smithay", "model": "Winit", "serial": null,
                "physical_size": null,
                "modes": [{"width": 1233, "height": 701, "refresh_rate": 60000, "is_preferred": true}],
                "current_mode": 0, "is_custom_mode": true,
                "vrr_supported": false, "vrr_enabled": false,
                "logical": {"x": 0, "y": 0, "width": 1233, "height": 701, "scale": 1.0, "transform": "Flipped180"}
            }
        });
        let workspaces = json!([
            {"id": 1, "idx": 1, "name": null, "output": "winit", "is_urgent": false, "is_active": true, "is_focused": true, "active_window_id": null}
        ]);
        let windows = json!([]);
        let focused = json!({"name": "winit", "make": "Smithay", "model": "Winit"});
        let snap = parse_snapshot(&outputs, &workspaces, &windows, &focused).unwrap();
        assert_eq!(snap.outputs.len(), 1);
        assert_eq!(snap.outputs[0].rect, LogicalRect::new(0, 0, 1233, 701));
        assert_eq!(snap.outputs[0].refresh_mhz, Some(60000));
        assert_eq!(snap.outputs[0].transform, Transform::Flipped180);
        assert!(snap.outputs[0].focused);
        assert_eq!(snap.workspaces.len(), 1);
        assert_eq!(snap.workspaces[0].name, "1");
        assert!(snap.workspaces[0].active && snap.workspaces[0].focused);
        assert_eq!(snap.focused_output.as_deref(), Some("winit"));
    }

    #[test]
    fn parses_windows_and_occupancy() {
        let outputs = json!({"eDP-1": {"name": "eDP-1", "make": "BOE", "model": "0x095f", "logical": {"x":0,"y":0,"width":1920,"height":1200,"scale":1.5,"transform":"Normal"}, "modes":[{"width":2880,"height":1800,"refresh_rate":120000}], "current_mode":0}});
        let workspaces = json!([
            {"id": 5, "idx": 1, "name": "web", "output": "eDP-1", "is_active": true, "is_focused": true, "is_urgent": false, "active_window_id": 42},
            {"id": 6, "idx": 2, "name": null, "output": "eDP-1", "is_active": false, "is_focused": false, "is_urgent": true, "active_window_id": null}
        ]);
        let windows = json!([
            {"id": 42, "title": "Docs", "app_id": "zen", "pid": 100, "workspace_id": 5, "is_focused": true, "is_floating": false}
        ]);
        let focused = json!({"name": "eDP-1"});
        let snap = parse_snapshot(&outputs, &workspaces, &windows, &focused).unwrap();
        assert_eq!(snap.outputs[0].rect, LogicalRect::new(0, 0, 1920, 1200));
        assert_eq!(snap.outputs[0].scale, 1.5);
        assert_eq!(snap.workspaces[0].name, "web");
        assert!(snap.workspaces[0].occupied);
        assert!(snap.workspaces[1].urgent);
        assert_eq!(snap.windows[0].output.as_deref(), Some("eDP-1"));
        assert_eq!(snap.windows[0].workspace.as_deref(), Some("5"));
        assert_eq!(snap.focused_window.as_deref(), Some("42"));
    }

    #[test]
    fn event_line_filter() {
        assert!(relevant_event_line(r#"{"WorkspacesChanged":{"workspaces":[]}}"#));
        assert!(relevant_event_line(r#"{"WindowOpenedOrChanged":{"window":{}}}"#));
        assert!(!relevant_event_line(r#"{"KeyboardLayoutsChanged":{}}"#));
        assert!(!relevant_event_line("not json"));
    }
}
