//! Single-writer controller: receives compositor events, audio state, config
//! reloads, IPC commands and UI intents, applies pure domain reducers and
//! publishes immutable `ShellView` projections.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aster_compositor::{
    CompositorCapabilities, CompositorCommand, CompositorEvent, CompositorSession,
};
use aster_config::{ConfigSnapshot, ConfigStore, Diagnostic};
use aster_core::ipc::{ErrorCode, IpcError, PROTOCOL_VERSION};
use aster_core::{
    AudioState, DomainEvent, DomainState, Health, HealthState, LauncherItem, OutputId, Panel,
    WorkspaceId, now_ms,
};
use aster_services::audio::AudioControl;
use aster_services::desktop::{DesktopIndex, LauncherSearchSettings, launch_entry};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::theme::SchemeState;
use crate::view::ShellView;

#[derive(Debug)]
pub enum ControllerMsg {
    Ipc {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, IpcError>>,
    },
}

#[derive(Clone, Debug)]
pub struct BroadcastEvent {
    pub event: String,
    pub seq: u64,
    pub data: Value,
}

#[derive(Clone, Debug)]
pub enum UiIntent {
    PanelToggleLauncher {
        output: Option<OutputId>,
    },
    PanelClose,
    LauncherQueryChanged(String),
    LauncherMove(i32),
    LauncherActivate(usize),
    LauncherActivateCurrent,
    FocusWorkspace(WorkspaceId),
    FocusRelativeWorkspace(i32),
    AudioToggleMute,
    AudioStep(f64),
    AudioSet(f64),
}

pub struct ControllerDeps {
    pub session: Arc<dyn CompositorSession>,
    pub audio: Arc<dyn AudioControl>,
    pub config_store: Arc<ConfigStore>,
    pub config_snapshot: ConfigSnapshot,
    pub scheme: SchemeState,
    pub desktop: DesktopIndex,
    pub socket_path: PathBuf,
    pub view_tx: watch::Sender<Arc<ShellView>>,
    pub events_tx: broadcast::Sender<BroadcastEvent>,
}

pub struct Controller {
    session: Arc<dyn CompositorSession>,
    audio: Arc<dyn AudioControl>,
    config_store: Arc<ConfigStore>,
    config_snapshot: ConfigSnapshot,
    scheme: SchemeState,
    desktop: DesktopIndex,
    launcher_source: Health,
    socket_path: PathBuf,
    view_tx: watch::Sender<Arc<ShellView>>,
    events_tx: broadcast::Sender<BroadcastEvent>,
    domain: DomainState,
    capabilities: CompositorCapabilities,
    osd_deadline: Option<(u64, tokio::time::Instant)>,
    event_seq: u64,
    last_audio: Option<AudioState>,
    last_broadcast_config_revision: Option<u64>,
    last_broadcast_health: Option<Value>,
}

impl Controller {
    pub fn new(deps: ControllerDeps) -> Self {
        let ControllerDeps {
            session,
            audio,
            config_store,
            config_snapshot,
            scheme,
            desktop,
            socket_path,
            view_tx,
            events_tx,
        } = deps;
        let now = now_ms();
        let mut domain = DomainState::new(Some(session.kind()));
        domain.compositor_health = Health::starting(now);
        let capabilities = session.capabilities();
        let launcher_source = desktop_health(desktop.len(), now);
        let mut controller = Self {
            session,
            audio,
            config_store,
            config_snapshot,
            scheme,
            desktop,
            launcher_source,
            socket_path,
            view_tx,
            events_tx,
            domain,
            capabilities,
            osd_deadline: None,
            event_seq: 0,
            last_audio: None,
            last_broadcast_config_revision: None,
            last_broadcast_health: None,
        };
        controller.publish();
        controller
    }

    pub fn domain(&self) -> &DomainState {
        &self.domain
    }

    pub fn config_snapshot(&self) -> &ConfigSnapshot {
        &self.config_snapshot
    }

    fn build_view(&self) -> ShellView {
        ShellView::build(
            Some(self.session.kind()),
            Some(self.capabilities.clone()),
            self.domain.clone(),
            &self.config_snapshot,
            &self.scheme,
            self.launcher_source.clone(),
            self.desktop.len(),
            &self.socket_path.to_string_lossy(),
        )
    }

    fn state_summary(&self) -> Value {
        json!({
            "revision": self.domain.revision,
            "config_revision": self.config_snapshot.revision,
            "compositor": self.domain.compositor,
            "panel": self.domain.panel,
            "panel_output": self.domain.panel_output,
            "focused_output": self.domain.focused_output,
            "focused_window": self.domain.focused_window,
            "osd": self.domain.osd,
            "audio": {
                "health": self.domain.audio.health,
                "volume": self.domain.audio.volume,
                "muted": self.domain.audio.muted,
                "sink": self.domain.audio.sink,
            },
            "outputs": self.domain.outputs.len(),
            "workspaces": self.domain.workspaces.len(),
            "windows": self.domain.windows.len(),
            "launcher_items": self.domain.launcher.items.len(),
        })
    }

    fn health_summary(&self) -> Value {
        json!({
            "compositor": self.domain.compositor_health,
            "audio": self.domain.audio.health,
            "config": {
                "revision": self.config_snapshot.revision,
                "degraded": self.config_snapshot.degraded,
                "error_count": self.config_snapshot.error_count(),
            },
            "launcher_source": self.launcher_source,
        })
    }

    fn publish(&mut self) {
        let view = Arc::new(self.build_view());
        self.view_tx.send_replace(view);
        let summary = self.state_summary();
        self.send_event("state.changed", summary);
        if self.last_broadcast_config_revision != Some(self.config_snapshot.revision) {
            self.last_broadcast_config_revision = Some(self.config_snapshot.revision);
            let data = json!({
                "revision": self.config_snapshot.revision,
                "degraded": self.config_snapshot.degraded,
                "diagnostics": self.config_snapshot.diagnostics,
            });
            self.send_event("config.changed", data);
        }
        let health = self.health_summary();
        if self.last_broadcast_health.as_ref() != Some(&health) {
            self.last_broadcast_health = Some(health.clone());
            self.send_event("health", health);
        }
    }

    fn send_event(&mut self, event: &str, data: Value) {
        self.event_seq = self.event_seq.wrapping_add(1);
        let _ = self.events_tx.send(BroadcastEvent {
            event: event.to_string(),
            seq: self.event_seq,
            data,
        });
    }

    fn search(&self, query: &str) -> Vec<LauncherItem> {
        let settings = LauncherSearchSettings::from_config(&self.config_snapshot.config);
        self.desktop.search(query, &settings)
    }

    pub async fn run(
        mut self,
        mut comp_rx: mpsc::Receiver<CompositorEvent>,
        mut audio_rx: mpsc::Receiver<AudioState>,
        mut config_rx: mpsc::Receiver<ConfigSnapshot>,
        mut cmd_rx: mpsc::Receiver<ControllerMsg>,
        mut ui_rx: mpsc::Receiver<UiIntent>,
        cancel: aster_core::CancelToken,
    ) {
        self.publish();
        loop {
            let deadline = self.osd_deadline;
            let sleep_fut = async move {
                match deadline {
                    Some((_, at)) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = sleep_fut => {
                    if let Some((seq, _)) = self.osd_deadline {
                        self.osd_deadline = None;
                        if self.domain.osd.visible && self.domain.osd.seq == seq {
                            self.domain.apply(DomainEvent::OsdExpire { seq });
                            self.publish();
                        }
                    }
                }
                maybe = comp_rx.recv() => match maybe {
                    Some(ev) => self.on_compositor_event(ev),
                    None => break,
                },
                maybe = audio_rx.recv() => match maybe {
                    Some(state) => self.on_audio_state(state),
                    None => {
                        let unavailable = AudioState::unavailable(
                            "audio_service_stopped",
                            "audio service task stopped unexpectedly",
                            now_ms(),
                        );
                        self.on_audio_state(unavailable);
                    }
                },
                maybe = config_rx.recv() => match maybe {
                    Some(snapshot) => self.apply_config(snapshot),
                    None => break,
                },
                maybe = cmd_rx.recv() => match maybe {
                    Some(ControllerMsg::Ipc { method, params, reply }) => {
                        let result = self.handle_ipc(&method, params);
                        let _ = reply.send(result);
                    }
                    None => break,
                },
                maybe = ui_rx.recv() => match maybe {
                    Some(intent) => self.handle_ui_intent(intent),
                    None => break,
                },
            }
        }
    }

    fn on_compositor_event(&mut self, event: CompositorEvent) {
        match event {
            CompositorEvent::Health(health) => {
                let previous = self.domain.compositor_health.state;
                if self.domain.apply(DomainEvent::CompositorHealth(health.clone())) {
                    if previous != health.state {
                        tracing::info!(
                            target: "controller",
                            state = ?health.state,
                            "compositor health changed"
                        );
                    }
                    self.publish();
                }
            }
            CompositorEvent::State(snapshot) => {
                self.apply_compositor_snapshot(snapshot);
            }
            CompositorEvent::Resync(snapshot) => {
                tracing::info!(target: "controller", "compositor snapshot resynchronised after reconnect");
                self.apply_compositor_snapshot(snapshot);
            }
        }
    }

    fn apply_compositor_snapshot(&mut self, snapshot: aster_core::CompositorSnapshot) {
        let changed = self.domain.apply(DomainEvent::CompositorSnapshot(snapshot));
        if !changed {
            return;
        }
        // Fullscreen on the panel's output closes Aster's modal drawers.
        if self.domain.panel != Panel::None {
            if let Some(output) = &self.domain.panel_output {
                if self.domain.output_has_fullscreen(output) {
                    self.domain.apply(DomainEvent::PanelClose);
                }
            }
        }
        self.publish();
    }

    fn on_audio_state(&mut self, state: AudioState) {
        let healthy = state.health.state == HealthState::Available;
        let changed_values = self.last_audio.as_ref().is_some_and(|prev| {
            prev.health.state == HealthState::Available
                && healthy
                && ((prev.volume - state.volume).abs() > 1e-4 || prev.muted != state.muted)
        });
        let sink_changed = self
            .last_audio
            .as_ref()
            .map(|p| p.sink != state.sink)
            .unwrap_or(true);
        self.last_audio = Some(state.clone());
        self.domain.apply(DomainEvent::AudioState(state));
        if healthy && changed_values && self.config_snapshot.config.osd.enabled {
            let output = self.domain.focused_output.clone();
            self.domain.apply(DomainEvent::OsdShow { output });
            let delay = self.config_snapshot.config.osd.hide_delay.max(0) as u64;
            self.osd_deadline = Some((
                self.domain.osd.seq,
                tokio::time::Instant::now() + Duration::from_millis(delay),
            ));
        } else if !healthy {
            if self.domain.osd.visible {
                let seq = self.domain.osd.seq;
                self.domain.apply(DomainEvent::OsdExpire { seq });
            }
            self.osd_deadline = None;
        } else if sink_changed && !self.domain.audio.health.is_healthy() {
            self.osd_deadline = None;
        }
        self.publish();
    }

    fn apply_config(&mut self, snapshot: ConfigSnapshot) {
        let previous_revision = self.config_snapshot.revision;
        let was_degraded = self.config_snapshot.degraded;
        let changed = snapshot.revision != previous_revision
            || snapshot.degraded != was_degraded
            || snapshot.diagnostics != self.config_snapshot.diagnostics;
        if snapshot.degraded && (!was_degraded || snapshot.revision != previous_revision) {
            tracing::warn!(
                target: "controller",
                diagnostics = ?snapshot.diagnostics.iter().filter(|d| d.severity == aster_config::Severity::Error).take(3).collect::<Vec<_>>(),
                "configuration is invalid; continuing with last-known-good settings"
            );
        } else if snapshot.revision != previous_revision {
            tracing::info!(
                target: "controller",
                revision = snapshot.revision,
                warnings = snapshot.warning_count(),
                "configuration reloaded"
            );
        }
        self.config_snapshot = snapshot;

        // Re-evaluate panels/OSD against the new effective configuration.
        if self.domain.panel == Panel::Launcher {
            let keep_open = self.domain.panel_output.as_ref().is_some_and(|output| {
                let effective = self.config_snapshot.effective_for(output.as_str());
                effective.enabled && effective.launcher.enabled
            });
            if !keep_open {
                self.domain.apply(DomainEvent::PanelClose);
            } else {
                let query = self.domain.launcher.query.clone();
                let items = self.search(&query);
                self.domain.apply(DomainEvent::LauncherQuery { query, items });
            }
        }
        if self.domain.osd.visible {
            let keep = self.config_snapshot.config.osd.enabled
                && self
                    .domain
                    .osd
                    .output
                    .as_ref()
                    .map(|o| self.config_snapshot.effective_for(o.as_str()).osd.enabled)
                    .unwrap_or(true);
            if !keep {
                let seq = self.domain.osd.seq;
                self.domain.apply(DomainEvent::OsdExpire { seq });
                self.osd_deadline = None;
            }
        }
        let _ = changed;
        self.publish();
    }

    fn handle_ui_intent(&mut self, intent: UiIntent) {
        match intent {
            UiIntent::PanelToggleLauncher { output } => {
                if let Err(err) = self.toggle_launcher(output) {
                    tracing::warn!(target: "controller", code = ?err.code, message = %err.message, "launcher toggle rejected");
                }
            }
            UiIntent::PanelClose => {
                if self.domain.panel != Panel::None {
                    self.domain.apply(DomainEvent::PanelClose);
                    self.publish();
                }
            }
            UiIntent::LauncherQueryChanged(text) => {
                if self.domain.panel == Panel::Launcher {
                    let items = self.search(&text);
                    self.domain.apply(DomainEvent::LauncherQuery { query: text, items });
                    self.publish();
                }
            }
            UiIntent::LauncherMove(delta) => {
                if self.domain.panel == Panel::Launcher
                    && self.domain.apply(DomainEvent::LauncherMove(delta))
                {
                    self.publish();
                }
            }
            UiIntent::LauncherActivate(index) => self.activate_launcher(index),
            UiIntent::LauncherActivateCurrent => {
                let index = self.domain.launcher.selected;
                self.activate_launcher(index);
            }
            UiIntent::FocusWorkspace(id) => {
                let workspace = self
                    .domain
                    .workspaces
                    .get(&id)
                    .filter(|w| w.output.is_some())
                    .map(|w| w.id.clone());
                if let Some(workspace) = workspace {
                    self.dispatch_compositor(CompositorCommand::FocusWorkspace(workspace));
                }
            }
            UiIntent::FocusRelativeWorkspace(delta) => self.focus_relative_workspace(delta),
            UiIntent::AudioToggleMute => {
                let target = !self.domain.audio.muted;
                if let Err(err) = self.audio.set_muted(target) {
                    tracing::warn!(target: "controller", error = %err, "audio mute toggle failed");
                }
            }
            UiIntent::AudioStep(delta) => {
                if let Err(err) = self.step_volume(delta) {
                    tracing::warn!(target: "controller", error = %err, "audio volume change failed");
                }
            }
            UiIntent::AudioSet(volume) => {
                if let Err(err) = self.set_volume(volume) {
                    tracing::warn!(target: "controller", error = %err, "audio volume set failed");
                }
            }
        }
    }

    fn dispatch_compositor(&self, command: CompositorCommand) {
        let session = Arc::clone(&self.session);
        tokio::spawn(async move {
            if let Err(err) = session.dispatch(command).await {
                tracing::warn!(target: "controller", error = %err, "compositor command failed");
            }
        });
    }

    fn focus_relative_workspace(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(output) = self.domain.focused_output.clone() else {
            return;
        };
        let list: Vec<WorkspaceId> = self
            .domain
            .workspaces_for_output(&output)
            .into_iter()
            .map(|w| w.id.clone())
            .collect();
        if list.is_empty() {
            return;
        }
        let active_pos = self
            .domain
            .active_workspace_for_output(&output)
            .and_then(|active| list.iter().position(|id| id == &active.id))
            .unwrap_or(0);
        let next = (active_pos as i32 + delta).rem_euclid(list.len() as i32) as usize;
        if let Some(id) = list.get(next) {
            self.dispatch_compositor(CompositorCommand::FocusWorkspace(id.clone()));
        }
    }

    fn toggle_launcher(&mut self, output: Option<OutputId>) -> Result<(), IpcError> {
        let target = output
            .or_else(|| self.domain.focused_output.clone())
            .or_else(|| self.domain.outputs.keys().next().cloned())
            .ok_or_else(|| IpcError::service_unavailable("no outputs are available"))?;
        if !self.domain.outputs.contains_key(&target) {
            return Err(IpcError::not_found(format!("unknown output `{target}`")));
        }
        if self.domain.panel == Panel::Launcher && self.domain.panel_output.as_ref() == Some(&target) {
            self.domain.apply(DomainEvent::PanelClose);
            self.publish();
            return Ok(());
        }
        self.open_launcher(target)
    }

    fn open_launcher(&mut self, target: OutputId) -> Result<(), IpcError> {
        let effective = self.config_snapshot.effective_for(target.as_str());
        if !effective.enabled {
            return Err(IpcError::new(
                ErrorCode::UnsupportedCapability,
                format!("output `{target}` is disabled in configuration"),
            ));
        }
        if !effective.launcher.enabled {
            return Err(IpcError::new(
                ErrorCode::UnsupportedCapability,
                "the launcher is disabled in configuration (launcher.enabled=false)",
            ));
        }
        let changed = self.domain.apply(DomainEvent::PanelSet {
            panel: Panel::Launcher,
            output: Some(target.clone()),
        });
        if changed || self.domain.launcher.items.is_empty() {
            let items = self.search("");
            self.domain.apply(DomainEvent::LauncherQuery {
                query: String::new(),
                items,
            });
        }
        self.publish();
        Ok(())
    }

    fn activate_launcher(&mut self, index: usize) {
        if self.domain.panel != Panel::Launcher {
            return;
        }
        let Some(item) = self.domain.launcher.items.get(index).cloned() else {
            return;
        };
        let Some(entry) = self.desktop.get(&item.id).cloned() else {
            let notice = format!("Application `{}` is no longer available", item.name);
            tracing::warn!(target: "controller", id = %item.id, "launcher activation failed: entry disappeared");
            self.domain.apply(DomainEvent::LauncherNotice(Some(notice)));
            self.publish();
            return;
        };
        let terminal = self.config_snapshot.config.general.apps.terminal.clone();
        match launch_entry(&entry, &terminal) {
            Ok(()) => {
                tracing::info!(target: "controller", id = %entry.id, name = %entry.name, "launched application");
                self.domain.apply(DomainEvent::PanelClose);
                self.publish();
            }
            Err(err) => {
                tracing::warn!(target: "controller", id = %entry.id, error = %err, "failed to launch application");
                self.domain
                    .apply(DomainEvent::LauncherNotice(Some(format!("Failed to launch {}: {err}", item.name))));
                self.publish();
            }
        }
    }

    fn max_volume(&self) -> f64 {
        self.config_snapshot.config.services.max_volume.clamp(0.01, 4.0)
    }

    fn set_volume(&self, volume: f64) -> Result<(), IpcError> {
        if !self.domain.audio.health.is_healthy() {
            return Err(IpcError::new(
                ErrorCode::ServiceUnavailable,
                format!(
                    "audio service is unavailable: {}",
                    self.domain
                        .audio
                        .health
                        .reason
                        .clone()
                        .unwrap_or_else(|| "not connected".into())
                ),
            ));
        }
        let max = self.max_volume();
        if !volume.is_finite() || volume < 0.0 || volume > max + 1e-9 {
            return Err(IpcError::invalid_params(format!(
                "volume must be between 0.0 and {max} (got {volume})"
            )));
        }
        self.audio.set_volume(volume).map_err(|err| {
            IpcError::new(ErrorCode::ServiceUnavailable, err.to_string()).with_details(json!({
                "service": "audio",
                "compositor": self.domain.compositor,
            }))
        })
    }

    fn step_volume(&self, delta: f64) -> Result<(), IpcError> {
        if !delta.is_finite() {
            return Err(IpcError::invalid_params("volume delta must be finite"));
        }
        let current = self.domain.audio.volume;
        let max = self.max_volume();
        let target = (current + delta).clamp(0.0, max);
        self.set_volume(target)
    }

    fn toggle_mute(&self) -> Result<bool, IpcError> {
        let target = !self.domain.audio.muted;
        self.set_muted(target)?;
        Ok(target)
    }

    fn set_muted(&self, muted: bool) -> Result<(), IpcError> {
        if !self.domain.audio.health.is_healthy() {
            return Err(IpcError::new(
                ErrorCode::ServiceUnavailable,
                format!(
                    "audio service is unavailable: {}",
                    self.domain
                        .audio
                        .health
                        .reason
                        .clone()
                        .unwrap_or_else(|| "not connected".into())
                ),
            ));
        }
        self.audio.set_muted(muted).map_err(|err| {
            IpcError::new(ErrorCode::ServiceUnavailable, err.to_string()).with_details(json!({
                "service": "audio",
                "compositor": self.domain.compositor,
            }))
        })
    }

    /// Handle a JSON-RPC-style IPC method. Public for controller tests.
    pub fn handle_ipc(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        match method {
            "state.get" => Ok(self.state_json()),
            "system.health" | "doctor.run" => Ok(self.health_json()),
            "compositor.capabilities" => Ok(serde_json::to_value(&self.capabilities)
                .map_err(|e| IpcError::internal(e.to_string()))?),
            "shell.panel.open" => {
                let panel = self.parse_panel(&params)?;
                let target = self.target_output(&params)?;
                let target = target
                    .or_else(|| self.domain.focused_output.clone())
                    .or_else(|| self.domain.outputs.keys().next().cloned())
                    .ok_or_else(|| IpcError::service_unavailable("no outputs are available"))?;
                if !self.domain.outputs.contains_key(&target) {
                    return Err(IpcError::not_found(format!("unknown output `{target}`")));
                }
                let effective = self.config_snapshot.effective_for(target.as_str());
                if !effective.enabled {
                    return Err(IpcError::new(
                        ErrorCode::UnsupportedCapability,
                        format!("output `{target}` is disabled in configuration"),
                    ));
                }
                if !effective.launcher.enabled {
                    return Err(IpcError::new(
                        ErrorCode::UnsupportedCapability,
                        "the launcher is disabled in configuration (launcher.enabled=false)",
                    ));
                }
                let changed = self.domain.apply(DomainEvent::PanelSet {
                    panel,
                    output: Some(target),
                });
                if changed || self.domain.launcher.items.is_empty() {
                    let items = self.search("");
                    self.domain.apply(DomainEvent::LauncherQuery {
                        query: String::new(),
                        items,
                    });
                }
                self.publish();
                Ok(self.panel_result_json())
            }
            "shell.panel.close" => {
                if self.domain.panel != Panel::None {
                    self.domain.apply(DomainEvent::PanelClose);
                    self.publish();
                }
                Ok(self.panel_result_json())
            }
            "shell.panel.toggle" => {
                let panel = self.parse_panel(&params)?;
                let output = self.target_output(&params)?;
                if panel == Panel::Launcher {
                    match self.toggle_launcher(output) {
                        Ok(()) => Ok(self.panel_result_json()),
                        Err(err) => Err(err),
                    }
                } else {
                    Err(IpcError::new(
                        ErrorCode::UnsupportedCapability,
                        format!("panel `{}` is not implemented in this slice", panel.as_str()),
                    ))
                }
            }
            "launcher.search" => {
                let query = params.get("query").and_then(|q| q.as_str()).unwrap_or("");
                let items = self.search(query);
                Ok(json!({
                    "query": query,
                    "count": items.len(),
                    "items": items,
                    "source": self.launcher_source,
                }))
            }
            "audio.get" => Ok(json!(self.domain.audio)),
            "audio.set_volume" => {
                let volume = params
                    .get("volume")
                    .and_then(|v| v.as_f64())
                    .ok_or_else(|| IpcError::invalid_params("`volume` must be a number"))?;
                self.set_volume(volume)?;
                Ok(json!({
                    "requested": volume,
                    "max_volume": self.max_volume(),
                    "accepted": true,
                }))
            }
            "audio.set_muted" => {
                let muted = params
                    .get("muted")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| IpcError::invalid_params("`muted` must be a boolean"))?;
                self.set_muted(muted)?;
                Ok(json!({ "requested_muted": muted, "accepted": true }))
            }
            "audio.toggle_mute" => {
                let muted = self.toggle_mute()?;
                Ok(json!({ "requested_muted": muted, "accepted": true }))
            }
            "config.get" => Ok(self.config_json()),
            "config.reload" => {
                let (snapshot, changed) = self.config_store.reload();
                let revision = snapshot.revision;
                let degraded = snapshot.degraded;
                let diagnostics: Vec<Diagnostic> = snapshot.diagnostics.clone();
                let error_count = snapshot.error_count();
                let warning_count = snapshot.warning_count();
                self.apply_config(snapshot);
                Ok(json!({
                    "changed": changed,
                    "revision": revision,
                    "degraded": degraded,
                    "diagnostics": diagnostics,
                    "error_count": error_count,
                    "warning_count": warning_count,
                }))
            }
            other => Err(IpcError::unknown_method(other)),
        }
    }

    fn parse_panel(&self, params: &Value) -> Result<Panel, IpcError> {
        let name = params
            .get("panel")
            .and_then(|p| p.as_str())
            .unwrap_or("launcher");
        match Panel::parse(name) {
            Some(Panel::None) => Err(IpcError::invalid_params("panel must not be `none`")),
            Some(panel) => Ok(panel),
            None => {
                // Panels that exist upstream but are not part of this slice
                // report a typed capability error with a stable reason.
                const KNOWN_UNIMPLEMENTED: &[&str] = &[
                    "dashboard",
                    "sidebar",
                    "session",
                    "utilities",
                    "launcher-picker",
                    "popouts",
                ];
                if KNOWN_UNIMPLEMENTED.contains(&name) {
                    Err(IpcError::new(
                        ErrorCode::UnsupportedCapability,
                        format!("panel `{name}` is not implemented in this slice"),
                    )
                    .with_details(json!({"panel": name, "implemented": ["launcher"]})))
                } else {
                    Err(IpcError::invalid_params(format!("unknown panel `{name}`")))
                }
            }
        }
    }

    fn target_output(&self, params: &Value) -> Result<Option<OutputId>, IpcError> {
        match params.get("output") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(name)) => {
                let id = OutputId::new(name.clone());
                if self.domain.outputs.contains_key(&id) {
                    Ok(Some(id))
                } else {
                    Err(IpcError::not_found(format!("unknown output `{name}`")))
                }
            }
            Some(_) => Err(IpcError::invalid_params("`output` must be a string")),
        }
    }

    fn panel_result_json(&self) -> Value {
        json!({
            "panel": self.domain.panel,
            "output": self.domain.panel_output,
            "launcher": {
                "query": self.domain.launcher.query,
                "selected": self.domain.launcher.selected,
                "count": self.domain.launcher.items.len(),
            },
        })
    }

    fn config_json(&self) -> Value {
        let mut effective = serde_json::Map::new();
        for output in self.domain.outputs.keys() {
            let cfg = self.config_snapshot.effective_for(output.as_str());
            if let Ok(value) = serde_json::to_value(cfg) {
                effective.insert(output.to_string(), value);
            }
        }
        json!({
            "revision": self.config_snapshot.revision,
            "degraded": self.config_snapshot.degraded,
            "config": self.config_snapshot.config,
            "per_output": self.config_snapshot.per_output.keys().collect::<Vec<_>>(),
            "effective": effective,
            "diagnostics": self.config_snapshot.diagnostics,
            "error_count": self.config_snapshot.error_count(),
            "warning_count": self.config_snapshot.warning_count(),
            "config_path": self.config_store.paths().shell_config,
        })
    }

    fn health_json(&self) -> Value {
        let now = now_ms();
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "socket": self.socket_path,
            "compositor_kind": self.session.kind(),
            "compositor_version": self.capabilities.version,
            "compositor": self.domain.compositor_health,
            "audio": self.domain.audio.health,
            "audio_sink": self.domain.audio.sink,
            "config": {
                "revision": self.config_snapshot.revision,
                "degraded": self.config_snapshot.degraded,
                "error_count": self.config_snapshot.error_count(),
                "warning_count": self.config_snapshot.warning_count(),
                "diagnostics": self.config_snapshot.diagnostics,
                "path": self.config_store.paths().shell_config,
            },
            "launcher_source": self.launcher_source,
            "desktop_entry_count": self.desktop.len(),
            "capabilities": self.capabilities,
            "health_checked_at_ms": now,
        })
    }

    fn state_json(&self) -> Value {
        let outputs: Vec<&aster_core::Output> = self.domain.outputs.values().collect();
        let workspaces: Vec<&aster_core::Workspace> = self.domain.workspaces.values().collect();
        let windows: Vec<&aster_core::Window> = self.domain.windows.values().collect();
        json!({
            "revision": self.domain.revision,
            "config_revision": self.config_snapshot.revision,
            "compositor": self.domain.compositor,
            "compositor_version": self.capabilities.version,
            "panel": self.domain.panel,
            "panel_output": self.domain.panel_output,
            "focused_output": self.domain.focused_output,
            "focused_window": self.domain.focused_window,
            "outputs": outputs,
            "workspaces": workspaces,
            "windows": windows,
            "audio": self.domain.audio,
            "osd": self.domain.osd,
            "launcher": {
                "query": self.domain.launcher.query,
                "selected": self.domain.launcher.selected,
                "items": self.domain.launcher.items,
                "notice": self.domain.launcher.notice,
                "source": self.launcher_source,
            },
            "compositor_health": self.domain.compositor_health,
            "compositor_capabilities": self.capabilities,
            "config": {
                "revision": self.config_snapshot.revision,
                "degraded": self.config_snapshot.degraded,
                "error_count": self.config_snapshot.error_count(),
                "warning_count": self.config_snapshot.warning_count(),
                "diagnostics": self.config_snapshot.diagnostics,
            },
            "desktop_entry_count": self.desktop.len(),
            "socket": self.socket_path,
        })
    }
}

fn desktop_health(count: usize, now: u64) -> Health {
    if count > 0 {
        Health::available(now)
    } else {
        Health::unavailable(
            "launcher_source_empty",
            "no .desktop entries found in XDG application directories",
            now,
        )
    }
}
