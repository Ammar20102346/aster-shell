//! Hyprland adapter: native IPC request/event sockets, Lua dispatchers and
//! version-aware capability reporting.

use crate::types::*;
use aster_core::{
    CancelToken, CompositorKind, CompositorSnapshot, Health, Output, OutputId, Transform, Window,
    WindowId, Workspace, WorkspaceId, now_ms,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

const REQUEST_TIMEOUT: Duration = Duration::from_millis(2000);
const EVENT_COALESCE: Duration = Duration::from_millis(15);
const BACKOFF_START: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

pub fn hyprland_capabilities(version: &str) -> CompositorCapabilities {
    CompositorCapabilities {
        kind: CompositorKind::Hyprland,
        version: version.to_string(),
        workspace_model: WorkspaceModel::PerOutput,
        surface_topology: SurfaceTopology::FullscreenOverlay,
        special_workspaces: Capability::native(),
        window_groups: Capability::native(),
        window_rules: Capability::native(),
        layer_blur: LayerBlurPolicy::AlphaCutoff,
        modal_focus: ModalFocusSupport::ExclusiveLayer,
        keyboard_layout_switch: Capability::native(),
        global_shortcuts: GlobalShortcutSupport::CompositorBindings,
        window_preview: Capability::partial(
            "toplevel preview export not implemented in this slice; bar shows icon/title",
        ),
        screen_capture: ScreenCaptureSupport::CompositorProtocol,
        idle_notify: Capability::partial("logind/idle daemon integration arrives in a later slice"),
        session_lock_restore: Capability::native(),
        cursor_position: Capability::native(),
        config_language: "lua".into(),
    }
}

pub struct HyprlandSession {
    socket_dir: PathBuf,
    capabilities: CompositorCapabilities,
    resync: Arc<ResyncTrigger>,
    started: AtomicBool,
    version: String,
}

impl HyprlandSession {
    pub fn new() -> Result<Self, CompositorError> {
        let socket_dir = find_socket_dir()?;
        let version = probe_version_blocking(&socket_dir).unwrap_or_else(|_| "unknown".into());
        let capabilities = hyprland_capabilities(&version);
        Ok(Self {
            socket_dir,
            capabilities,
            resync: shared_resync(),
            started: AtomicBool::new(false),
            version,
        })
    }

    pub fn socket_dir(&self) -> &Path {
        &self.socket_dir
    }
}

pub fn find_socket_dir() -> Result<PathBuf, CompositorError> {
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CompositorError::NotDetected("HYPRLAND_INSTANCE_SIGNATURE is not set".into()))?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(runtime).join("hypr").join(&signature));
    }
    candidates.push(PathBuf::from("/tmp/hypr").join(&signature));
    for dir in &candidates {
        if dir.join(".socket.sock").exists() && dir.join(".socket2.sock").exists() {
            return Ok(dir.clone());
        }
    }
    Err(CompositorError::NotRunning(format!(
        "Hyprland IPC sockets not found for signature `{signature}` (checked {})",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

fn probe_version_blocking(socket_dir: &Path) -> Result<String, CompositorError> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream as StdUnixStream;
    let mut stream = StdUnixStream::connect(socket_dir.join(".socket.sock"))
        .map_err(|e| CompositorError::NotRunning(e.to_string()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));
    stream
        .write_all(b"version")
        .map_err(|e| CompositorError::Transport(e.to_string()))?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(|e| CompositorError::Transport(e.to_string()))?;
    let mut out = String::new();
    stream
        .read_to_string(&mut out)
        .map_err(|e| CompositorError::Transport(e.to_string()))?;
    // First line: "Hyprland 0.57.2 built from branch ..."
    let first = out.lines().next().unwrap_or("").trim();
    let mut parts = first.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some("Hyprland"), Some(ver)) => Ok(ver.to_string()),
        _ => Ok("unknown".into()),
    }
}

#[derive(Debug)]
enum StreamEnd {
    Cancelled,
    Closed(CompositorError),
}

#[async_trait::async_trait]
impl CompositorSession for HyprlandSession {
    fn kind(&self) -> CompositorKind {
        CompositorKind::Hyprland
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
        let socket_dir = self.socket_dir.clone();
        let resync = Arc::clone(&self.resync);
        tokio::spawn(async move {
            run_hyprland(socket_dir, events, cancel, resync).await;
        });
        Ok(())
    }

    async fn dispatch(&self, command: CompositorCommand) -> Result<(), CompositorError> {
        let expression = match command {
            CompositorCommand::FocusWorkspace(id) => {
                format!("hl.dsp.focus({{ workspace = \"{}\" }})", lua_escape(id.as_str()))
            }
            CompositorCommand::FocusWindow(id) => {
                format!(
                    "hl.dsp.focus({{ window = \"address:{}\" }})",
                    lua_escape(id.as_str())
                )
            }
            CompositorCommand::CloseWindow(id) => {
                format!(
                    "hl.dsp.window.close({{ window = \"address:{}\" }})",
                    lua_escape(id.as_str())
                )
            }
        };
        let response = request_raw(
            &self.socket_dir,
            &format!("dispatch {expression}"),
            REQUEST_TIMEOUT,
        )
        .await?;
        let trimmed = response.trim();
        if trimmed == "ok" {
            Ok(())
        } else {
            Err(CompositorError::CommandRejected(trimmed.to_string()))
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

impl HyprlandSession {
    pub fn version(&self) -> &str {
        &self.version
    }
}

fn lua_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out
}

async fn request_raw(
    socket_dir: &Path,
    payload: &str,
    timeout: Duration,
) -> Result<String, CompositorError> {
    let path = socket_dir.join(".socket.sock");
    let fut = async {
        let mut stream = UnixStream::connect(&path).await.map_err(|e| {
            CompositorError::Transport(format!("connect {}: {e}", path.display()))
        })?;
        stream
            .write_all(payload.as_bytes())
            .await
            .map_err(|e| CompositorError::Transport(format!("write request `{payload}`: {e}")))?;
        stream
            .shutdown()
            .await
            .map_err(|e| CompositorError::Transport(format!("shutdown write: {e}")))?;
        let mut buf = Vec::new();
        stream
            .take(8 * 1024 * 1024)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| CompositorError::Transport(format!("read response: {e}")))?;
        String::from_utf8(buf).map_err(|e| CompositorError::ProtocolMismatch(e.to_string()))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| CompositorError::Timeout(format!("Hyprland request timed out: {payload}")))?
}

async fn request_json(socket_dir: &Path, payload: &str) -> Result<Value, CompositorError> {
    let raw = request_raw(socket_dir, payload, REQUEST_TIMEOUT).await?;
    serde_json::from_str(&raw).map_err(|e| {
        CompositorError::ProtocolMismatch(format!(
            "invalid JSON for `{payload}`: {e} (response: {})",
            raw.chars().take(120).collect::<String>()
        ))
    })
}

async fn fetch_snapshot(socket_dir: &Path) -> Result<CompositorSnapshot, CompositorError> {
    let (monitors, workspaces, clients, activewindow) = tokio::try_join!(
        request_json(socket_dir, "j/monitors"),
        request_json(socket_dir, "j/workspaces"),
        request_json(socket_dir, "j/clients"),
        request_json(socket_dir, "j/activewindow"),
    )?;
    parse_snapshot(&monitors, &workspaces, &clients, &activewindow)
}

fn relevant_event(line: &str) -> bool {
    let event = line.split(">>").next().unwrap_or("").trim();
    const PREFIXES: &[&str] = &[
        "workspace",
        "focusedmon",
        "activewindow",
        "openwindow",
        "closewindow",
        "movewindow",
        "windowtitle",
        "createworkspace",
        "destroyworkspace",
        "moveworkspace",
        "renameworkspace",
        "activespecial",
        "fullscreen",
        "monitoradded",
        "monitorremoved",
        "pin",
        "togglegroup",
        "urgent",
        "configreloaded",
    ];
    PREFIXES.iter().any(|p| event.starts_with(p))
}

async fn run_hyprland(
    socket_dir: PathBuf,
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
        let result = stream_hyprland(
            &socket_dir,
            &events,
            &cancel,
            &resync,
            &mut first_snapshot_sent,
            &mut last_success_ms,
            &mut backoff,
        )
        .await;
        let failure = match result {
            StreamEnd::Cancelled => break,
            StreamEnd::Closed(err) => err,
        };
        if cancel.is_cancelled() {
            break;
        }
        let now = now_ms();
        let jitter_ms = now % 100;
        let retry_at = now + backoff.as_millis() as u64 + jitter_ms;
        let health = Health::degraded(
            "compositor_stream_disconnected",
            format!("Hyprland event stream unavailable: {failure}"),
            now,
        )
        .with_retry_at(Some(retry_at))
        .with_last_success(last_success_ms);
        tracing::warn!(
            target: "compositor.hyprland",
            error = %failure,
            backoff_ms = backoff.as_millis() as u64,
            "compositor event stream disconnected; retrying"
        );
        if events
            .send(CompositorEvent::Health(health))
            .await
            .is_err()
        {
            break;
        }
        let sleep_for = backoff + Duration::from_millis(jitter_ms);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(sleep_for) => {}
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_hyprland(
    socket_dir: &Path,
    events: &mpsc::Sender<CompositorEvent>,
    cancel: &CancelToken,
    resync: &ResyncTrigger,
    first_snapshot_sent: &mut bool,
    last_success_ms: &mut Option<u64>,
    backoff: &mut Duration,
) -> StreamEnd {
    let event_path = socket_dir.join(".socket2.sock");
    let stream = match UnixStream::connect(&event_path).await {
        Ok(s) => s,
        Err(e) => {
            return StreamEnd::Closed(CompositorError::Transport(format!(
                "connect {}: {e}",
                event_path.display()
            )));
        }
    };
    let mut reader = BufReader::new(stream);

    let snapshot = match fetch_snapshot(socket_dir).await {
        Ok(s) => s,
        Err(e) => return StreamEnd::Closed(e),
    };
    let now = now_ms();
    *last_success_ms = Some(now);
    *backoff = BACKOFF_START;
    let was_first = !*first_snapshot_sent;
    *first_snapshot_sent = true;
    if events
        .send(CompositorEvent::Health(Health::available(now)))
        .await
        .is_err()
    {
        return StreamEnd::Cancelled;
    }
    let initial = if was_first {
        CompositorEvent::State(snapshot)
    } else {
        CompositorEvent::Resync(snapshot)
    };
    if events.send(initial).await.is_err() {
        return StreamEnd::Cancelled;
    }
    tracing::info!(
        target: "compositor.hyprland",
        reconnected = !was_first,
        "compositor event stream connected"
    );

    let mut line = String::new();
    loop {
        line.clear();
        tokio::select! {
            _ = cancel.cancelled() => return StreamEnd::Cancelled,
            _ = resync.notified() => {
                match fetch_snapshot(socket_dir).await {
                    Ok(snapshot) => {
                        *last_success_ms = Some(now_ms());
                        if events.send(CompositorEvent::State(snapshot)).await.is_err() {
                            return StreamEnd::Cancelled;
                        }
                    }
                    Err(e) => return StreamEnd::Closed(e),
                }
            }
            read = reader.read_line(&mut line) => {
                match read {
                    Ok(0) => return StreamEnd::Closed(CompositorError::Transport("event socket closed".into())),
                    Err(e) => return StreamEnd::Closed(CompositorError::Transport(format!("event read: {e}"))),
                    Ok(_) => {
                        if relevant_event(&line) {
                            // Coalesce event bursts (openwindow + activewindow + workspace).
                            loop {
                                line.clear();
                                match tokio::time::timeout(EVENT_COALESCE, reader.read_line(&mut line)).await {
                                    Err(_) => break,
                                    Ok(Ok(0)) => return StreamEnd::Closed(CompositorError::Transport("event socket closed".into())),
                                    Ok(Err(e)) => return StreamEnd::Closed(CompositorError::Transport(format!("event read: {e}"))),
                                    Ok(Ok(_)) => continue,
                                }
                            }
                            match fetch_snapshot(socket_dir).await {
                                Ok(snapshot) => {
                                    *last_success_ms = Some(now_ms());
                                    if events.send(CompositorEvent::State(snapshot)).await.is_err() {
                                        return StreamEnd::Cancelled;
                                    }
                                }
                                Err(e) => return StreamEnd::Closed(e),
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshot parsing (pure, fixture-tested)
// ---------------------------------------------------------------------------

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn i64_field(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

fn f64_field(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(|x| x.as_f64())
}

fn bool_or_num(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn nested_str(v: &Value, outer: &str, inner: &str) -> Option<String> {
    v.get(outer)
        .and_then(|o| o.get(inner))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

pub fn parse_snapshot(
    monitors: &Value,
    workspaces: &Value,
    clients: &Value,
    activewindow: &Value,
) -> Result<CompositorSnapshot, CompositorError> {
    let monitors_arr = monitors
        .as_array()
        .ok_or_else(|| CompositorError::ProtocolMismatch("j/monitors is not an array".into()))?;
    let workspaces_arr = workspaces
        .as_array()
        .ok_or_else(|| CompositorError::ProtocolMismatch("j/workspaces is not an array".into()))?;
    let clients_arr = clients
        .as_array()
        .ok_or_else(|| CompositorError::ProtocolMismatch("j/clients is not an array".into()))?;

    let mut outputs: Vec<Output> = Vec::new();
    let mut focused_output: Option<OutputId> = None;
    let mut active_normal_by_monitor: HashMap<String, String> = HashMap::new();
    let mut active_special_by_monitor: HashMap<String, String> = HashMap::new();

    for (idx, mon) in monitors_arr.iter().enumerate() {
        let name = str_field(mon, "name")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("monitor-{idx}"));
        let id = OutputId::new(name.clone());
        let focused = mon.get("focused").and_then(|v| v.as_bool()).unwrap_or(false);
        if focused {
            focused_output = Some(id.clone());
        }
        let refresh_hz = f64_field(mon, "refreshRate").unwrap_or(0.0);
        let refresh_mhz = if refresh_hz > 0.0 {
            Some((refresh_hz * 1000.0).round() as u32)
        } else {
            None
        };
        let description = str_field(mon, "description")
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let make = str_field(mon, "make").unwrap_or_default();
                let model = str_field(mon, "model").unwrap_or_default();
                let combined = format!("{make} {model}").trim().to_string();
                if combined.is_empty() { None } else { Some(combined) }
            })
            .unwrap_or_else(|| name.clone());
        let scale = f64_field(mon, "scale").filter(|s| *s > 0.0).unwrap_or(1.0);
        let rect = aster_core::LogicalRect::new(
            i64_field(mon, "x").unwrap_or(0) as i32,
            i64_field(mon, "y").unwrap_or(0) as i32,
            i64_field(mon, "width").unwrap_or(0) as i32,
            i64_field(mon, "height").unwrap_or(0) as i32,
        );
        let transform = Transform::from_drm(i64_field(mon, "transform").unwrap_or(0) as i32);
        if let Some(ws) = nested_str(mon, "activeWorkspace", "name")
            .or_else(|| nested_str(mon, "activeWorkspace", "address"))
            .filter(|s| !s.is_empty())
        {
            active_normal_by_monitor.insert(name.clone(), ws);
        }
        if let Some(ws) = nested_str(mon, "specialWorkspace", "name")
            .or_else(|| nested_str(mon, "specialWorkspace", "address"))
            .filter(|s| !s.is_empty())
        {
            active_special_by_monitor.insert(name.clone(), ws);
        }
        outputs.push(Output {
            id,
            name,
            description,
            rect,
            scale,
            transform,
            refresh_mhz,
            focused,
        });
    }
    outputs.sort_by(|a, b| a.name.cmp(&b.name));
    let output_ids: HashSet<String> = outputs.iter().map(|o| o.name.clone()).collect();
    let active_names: HashSet<String> = active_normal_by_monitor
        .values()
        .chain(active_special_by_monitor.values())
        .cloned()
        .collect();
    let focused_monitor = outputs
        .iter()
        .find(|o| o.focused)
        .map(|o| o.name.clone());
    let focused_normal_name = focused_monitor
        .as_ref()
        .and_then(|m| active_normal_by_monitor.get(m))
        .cloned();

    let mut ws_map: BTreeMap<String, Workspace> = BTreeMap::new();
    let mut ws_output: HashMap<String, OutputId> = HashMap::new();
    for ws in workspaces_arr {
        let name = str_field(ws, "name")
            .filter(|s| !s.is_empty())
            .or_else(|| str_field(ws, "address").filter(|s| !s.is_empty()))
            .or_else(|| i64_field(ws, "id").map(|i| i.to_string()));
        let Some(name) = name else { continue };
        let ws_type = str_field(ws, "type").unwrap_or_else(|| "normal".into());
        let special = ws_type == "special" || name.starts_with("special:");
        let monitor = str_field(ws, "monitor").filter(|s| !s.is_empty());
        let output = monitor
            .clone()
            .filter(|m| output_ids.contains(m))
            .map(OutputId::new);
        if let Some(out) = &output {
            ws_output.insert(name.clone(), out.clone());
        }
        let windows = i64_field(ws, "windows").unwrap_or(0);
        let index = if special {
            None
        } else {
            name.parse::<i32>().ok()
        };
        ws_map.insert(
            name.clone(),
            Workspace {
                id: WorkspaceId::new(name.clone()),
                name: name.clone(),
                output,
                active: active_names.contains(&name),
                focused: focused_normal_name.as_deref() == Some(name.as_str()),
                urgent: bool_or_num(ws, "urgent"),
                occupied: windows > 0,
                special,
                index,
            },
        );
    }
    // Make sure every active workspace reported by monitors exists.
    for (monitor, name) in active_normal_by_monitor.iter().chain(active_special_by_monitor.iter()) {
        if !ws_map.contains_key(name) {
            let special = active_special_by_monitor.get(monitor) == Some(name);
            let output = output_ids.contains(monitor).then(|| OutputId::new(monitor.clone()));
            if let Some(out) = &output {
                ws_output.insert(name.clone(), out.clone());
            }
            ws_map.insert(
                name.clone(),
                Workspace {
                    id: WorkspaceId::new(name.clone()),
                    name: name.clone(),
                    output,
                    active: true,
                    focused: focused_normal_name.as_deref() == Some(name.as_str()),
                    urgent: false,
                    occupied: false,
                    special,
                    index: if special { None } else { name.parse::<i32>().ok() },
                },
            );
        }
    }

    let active_address = str_field(activewindow, "address")
        .filter(|s| !s.is_empty())
        .unwrap_or_default();

    let mut windows: Vec<Window> = Vec::with_capacity(clients_arr.len());
    for client in clients_arr {
        let Some(address) = str_field(client, "address").filter(|s| !s.is_empty()) else {
            continue;
        };
        let workspace_name = nested_str(client, "workspace", "name")
            .filter(|s| !s.is_empty())
            .or_else(|| {
                client
                    .get("workspace")
                    .and_then(|w| w.get("id"))
                    .and_then(|i| i.as_i64())
                    .map(|i| i.to_string())
            });
        let workspace = workspace_name.clone().map(WorkspaceId::new);
        let output = workspace_name
            .as_ref()
            .and_then(|name| ws_output.get(name))
            .cloned();
        let app_id = str_field(client, "class")
            .or_else(|| str_field(client, "initialClass"))
            .unwrap_or_default();
        windows.push(Window {
            id: WindowId::new(address.clone()),
            title: str_field(client, "title").unwrap_or_default(),
            app_id,
            workspace,
            output,
            focused: !active_address.is_empty() && active_address == address,
            floating: bool_or_num(client, "floating"),
            fullscreen: bool_or_num(client, "fullscreen"),
        });
    }
    windows.sort_by(|a, b| a.id.cmp(&b.id));
    let focused_window = windows
        .iter()
        .find(|w| w.focused)
        .map(|w| w.id.clone());

    Ok(CompositorSnapshot {
        outputs,
        workspaces: ws_map.into_values().collect(),
        windows,
        focused_window,
        focused_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_nested_hyprland_shape() {
        let monitors = json!([{
            "id": 0, "name": "WAYLAND-1", "description": "", "width": 1233, "height": 1416,
            "refreshRate": 60.0, "x": 0, "y": 0, "scale": 2.0, "focused": true,
            "activeWorkspace": {"id": 2, "name": "2", "address": "2", "type": "normal"},
            "specialWorkspace": {"id": 0, "name": "", "address": "", "type": ""},
            "transform": 0
        }]);
        let workspaces = json!([
            {"id": 1, "name": "1", "type": "normal", "monitor": "WAYLAND-1", "windows": 1},
            {"id": 2, "name": "2", "type": "normal", "monitor": "WAYLAND-1", "windows": 2}
        ]);
        let clients = json!([
            {"address": "0xaaa", "class": "zen", "title": "Browser", "workspace": {"id": 2, "name": "2"}, "floating": false, "fullscreen": 0},
            {"address": "0xbbb", "class": "foot", "title": "Shell", "workspace": {"id": 1, "name": "1"}, "floating": false, "fullscreen": 55}
        ]);
        let active = json!({"address": "0xaaa", "class": "zen", "title": "Browser"});
        let snap = parse_snapshot(&monitors, &workspaces, &clients, &active).unwrap();
        assert_eq!(snap.outputs.len(), 1);
        assert_eq!(snap.outputs[0].id.as_str(), "WAYLAND-1");
        assert_eq!(snap.outputs[0].refresh_mhz, Some(60000));
        assert_eq!(snap.focused_output.as_deref(), Some("WAYLAND-1"));
        assert_eq!(snap.workspaces.len(), 2);
        let ws2 = snap.workspaces.iter().find(|w| w.name == "2").unwrap();
        assert!(ws2.active && ws2.focused && ws2.occupied && !ws2.special);
        assert_eq!(ws2.index, Some(2));
        assert_eq!(snap.windows.len(), 2);
        let active_win = snap.windows.iter().find(|w| w.id.as_str() == "0xaaa").unwrap();
        assert!(active_win.focused);
        assert_eq!(snap.focused_window.as_deref(), Some("0xaaa"));
        let fullscreen_win = snap.windows.iter().find(|w| w.id.as_str() == "0xbbb").unwrap();
        assert!(fullscreen_win.fullscreen);
        assert_eq!(fullscreen_win.output.as_deref(), Some("WAYLAND-1"));
        // Special workspace highlighted by monitor is included.
        assert_eq!(snap.outputs[0].rect, aster_core::LogicalRect::new(0, 0, 1233, 1416));
    }

    #[test]
    fn handles_empty_compositor() {
        let snap = parse_snapshot(
            &json!([{
                "name": "HDMI-A-1", "width": 2560, "height": 1440, "x": 0, "y": 0,
                "scale": 1.0, "focused": true, "transform": 0,
                "activeWorkspace": {"name": "1", "address": "1"},
                "specialWorkspace": {"name": "", "address": ""}
            }]),
            &json!([]),
            &json!([]),
            &json!({}),
        )
        .unwrap();
        assert_eq!(snap.workspaces.len(), 1);
        assert!(snap.workspaces[0].active);
        assert!(snap.focused_window.is_none());
    }

    #[test]
    fn lua_escape_quotes_and_backslashes() {
        assert_eq!(lua_escape("a\"b\\c"), "a\\\"b\\\\c");
    }
}
