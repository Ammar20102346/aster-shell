//! Domain state shared by the controller, IPC and UI projection.
//!
//! Nothing in this module knows about GTK, sockets or a specific compositor.

use crate::ids::{OutputId, WindowId, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompositorKind {
    Hyprland,
    Niri,
}

impl CompositorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CompositorKind::Hyprland => "hyprland",
            CompositorKind::Niri => "niri",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl LogicalRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn right(&self) -> i32 {
        self.x + self.width
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }
    pub fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transform {
    #[default]
    Normal,
    Rot90,
    Rot180,
    Rot270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl Transform {
    /// Hyprland/DRM transform numbering.
    pub fn from_drm(value: i32) -> Self {
        match value {
            1 => Transform::Rot90,
            2 => Transform::Rot180,
            3 => Transform::Rot270,
            4 => Transform::Flipped,
            5 => Transform::Flipped90,
            6 => Transform::Flipped180,
            7 => Transform::Flipped270,
            _ => Transform::Normal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub id: OutputId,
    pub name: String,
    pub description: String,
    pub rect: LogicalRect,
    pub scale: f64,
    pub transform: Transform,
    pub refresh_mhz: Option<u32>,
    pub focused: bool,
}

impl Output {
    /// Geometry is usable for creating layer surfaces only when non-degenerate.
    pub fn is_valid(&self) -> bool {
        self.rect.is_valid()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    pub output: Option<OutputId>,
    /// Active on its output (normal or special workspace).
    pub active: bool,
    /// Keyboard-focused workspace.
    pub focused: bool,
    pub urgent: bool,
    pub occupied: bool,
    pub special: bool,
    pub index: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: WindowId,
    pub title: String,
    pub app_id: String,
    pub workspace: Option<WorkspaceId>,
    pub output: Option<OutputId>,
    pub focused: bool,
    pub floating: bool,
    pub fullscreen: bool,
}

/// Normalised compositor snapshot. Adapters emit a full snapshot after every
/// relevant compositor event (coalesced) and after reconnect.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompositorSnapshot {
    pub outputs: Vec<Output>,
    pub workspaces: Vec<Workspace>,
    pub windows: Vec<Window>,
    pub focused_window: Option<WindowId>,
    pub focused_output: Option<OutputId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Starting,
    Available,
    Degraded,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    pub state: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub since_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_ms: Option<u64>,
}

impl Health {
    pub fn starting(now: u64) -> Self {
        Self {
            state: HealthState::Starting,
            code: None,
            reason: Some("starting".into()),
            since_ms: now,
            retry_at_ms: None,
            last_success_ms: None,
        }
    }

    pub fn available(now: u64) -> Self {
        Self {
            state: HealthState::Available,
            code: None,
            reason: None,
            since_ms: now,
            retry_at_ms: None,
            last_success_ms: Some(now),
        }
    }

    pub fn degraded(code: impl Into<String>, reason: impl Into<String>, now: u64) -> Self {
        Self {
            state: HealthState::Degraded,
            code: Some(code.into()),
            reason: Some(reason.into()),
            since_ms: now,
            retry_at_ms: None,
            last_success_ms: None,
        }
    }

    pub fn unavailable(code: impl Into<String>, reason: impl Into<String>, now: u64) -> Self {
        Self {
            state: HealthState::Unavailable,
            code: Some(code.into()),
            reason: Some(reason.into()),
            since_ms: now,
            retry_at_ms: None,
            last_success_ms: None,
        }
    }

    pub fn with_retry_at(mut self, retry_at_ms: Option<u64>) -> Self {
        self.retry_at_ms = retry_at_ms;
        self
    }

    pub fn with_last_success(mut self, last_success_ms: Option<u64>) -> Self {
        self.last_success_ms = last_success_ms;
        self
    }

    pub fn is_healthy(&self) -> bool {
        matches!(self.state, HealthState::Available)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioSink {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioState {
    pub health: Health,
    pub sink: Option<AudioSink>,
    /// Linear sink volume, 1.0 = 100%.
    pub volume: f64,
    pub muted: bool,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            health: Health {
                state: HealthState::Starting,
                code: None,
                reason: Some("starting".into()),
                since_ms: 0,
                retry_at_ms: None,
                last_success_ms: None,
            },
            sink: None,
            volume: 0.0,
            muted: false,
        }
    }
}

impl AudioState {
    pub fn unavailable(code: impl Into<String>, reason: impl Into<String>, now: u64) -> Self {
        Self {
            health: Health::unavailable(code, reason, now),
            sink: None,
            volume: 0.0,
            muted: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Panel {
    #[default]
    None,
    Launcher,
}

impl Panel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Panel::None => "none",
            Panel::Launcher => "launcher",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Panel::None),
            "launcher" => Some(Panel::Launcher),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherItem {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub icon: Option<String>,
    pub favourite: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherState {
    pub query: String,
    pub items: Vec<LauncherItem>,
    pub selected: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OsdState {
    pub visible: bool,
    pub output: Option<OutputId>,
    pub volume: f64,
    pub muted: bool,
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DomainState {
    pub revision: u64,
    pub compositor: Option<CompositorKind>,
    pub outputs: BTreeMap<OutputId, Output>,
    pub workspaces: BTreeMap<WorkspaceId, Workspace>,
    pub windows: BTreeMap<WindowId, Window>,
    pub focused_window: Option<WindowId>,
    pub focused_output: Option<OutputId>,
    pub panel: Panel,
    pub panel_output: Option<OutputId>,
    pub launcher: LauncherState,
    pub audio: AudioState,
    pub osd: OsdState,
    pub compositor_health: Health,
}

impl Default for DomainState {
    fn default() -> Self {
        Self {
            revision: 0,
            compositor: None,
            outputs: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            windows: BTreeMap::new(),
            focused_window: None,
            focused_output: None,
            panel: Panel::None,
            panel_output: None,
            launcher: LauncherState::default(),
            audio: AudioState::default(),
            osd: OsdState::default(),
            compositor_health: Health::starting(0),
        }
    }
}

/// Domain-level events applied by the pure reducer. Controller-level
/// orchestration (searching apps, spawning processes, timers) happens before
/// an event is emitted.
#[derive(Clone, Debug, PartialEq)]
pub enum DomainEvent {
    CompositorSnapshot(CompositorSnapshot),
    CompositorHealth(Health),
    AudioState(AudioState),
    OsdShow { output: Option<OutputId> },
    OsdExpire { seq: u64 },
    PanelSet { panel: Panel, output: Option<OutputId> },
    PanelToggle { panel: Panel, output: Option<OutputId> },
    PanelClose,
    LauncherQuery { query: String, items: Vec<LauncherItem> },
    LauncherMove(i32),
    LauncherNotice(Option<String>),
}

impl DomainState {
    pub fn new(compositor: Option<CompositorKind>) -> Self {
        Self {
            compositor,
            ..Self::default()
        }
    }

    /// Pure reducer. Returns `true` if observable state changed.
    pub fn apply(&mut self, event: DomainEvent) -> bool {
        let changed = match event {
            DomainEvent::CompositorSnapshot(snapshot) => self.apply_snapshot(snapshot),
            DomainEvent::CompositorHealth(health) => {
                if self.compositor_health == health {
                    false
                } else {
                    self.compositor_health = health;
                    true
                }
            }
            DomainEvent::AudioState(audio) => {
                if self.audio == audio {
                    false
                } else {
                    self.audio = audio;
                    true
                }
            }
            DomainEvent::OsdShow { output } => {
                let target = output
                    .filter(|id| self.outputs.contains_key(id))
                    .or_else(|| self.focused_output.clone())
                    .or_else(|| self.outputs.keys().next().cloned());
                self.osd.seq = self.osd.seq.wrapping_add(1);
                self.osd.visible = true;
                self.osd.output = target;
                self.osd.volume = self.audio.volume;
                self.osd.muted = self.audio.muted;
                true
            }
            DomainEvent::OsdExpire { seq } => {
                if self.osd.visible && self.osd.seq == seq {
                    self.osd.visible = false;
                    true
                } else {
                    false
                }
            }
            DomainEvent::PanelSet { panel, output } => self.set_panel(panel, output),
            DomainEvent::PanelToggle { panel, output } => {
                let target = self.resolve_panel_output(output.as_ref());
                if panel != Panel::None
                    && self.panel == panel
                    && self.panel_output.is_some()
                    && self.panel_output == target
                {
                    self.set_panel(Panel::None, None)
                } else {
                    self.set_panel(panel, target)
                }
            }
            DomainEvent::PanelClose => self.set_panel(Panel::None, None),
            DomainEvent::LauncherQuery { query, items } => {
                self.launcher.query = query;
                self.launcher.items = items;
                self.launcher.selected = 0;
                self.launcher.notice = None;
                true
            }
            DomainEvent::LauncherMove(delta) => {
                let len = self.launcher.items.len();
                if len == 0 {
                    false
                } else {
                    let selected = self.launcher.selected as i64 + delta as i64;
                    self.launcher.selected = selected.rem_euclid(len as i64) as usize;
                    true
                }
            }
            DomainEvent::LauncherNotice(notice) => {
                if self.launcher.notice == notice {
                    false
                } else {
                    self.launcher.notice = notice;
                    true
                }
            }
        };
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    fn apply_snapshot(&mut self, snapshot: CompositorSnapshot) -> bool {
        let outputs: BTreeMap<OutputId, Output> = snapshot
            .outputs
            .into_iter()
            .map(|o| (o.id.clone(), o))
            .collect();
        let workspaces: BTreeMap<WorkspaceId, Workspace> = snapshot
            .workspaces
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();
        let windows: BTreeMap<WindowId, Window> = snapshot
            .windows
            .into_iter()
            .map(|w| (w.id.clone(), w))
            .collect();

        let focused_window = snapshot
            .focused_window
            .filter(|id| windows.contains_key(id))
            .or_else(|| windows.values().find(|w| w.focused).map(|w| w.id.clone()));

        let focused_output = snapshot
            .focused_output
            .filter(|id| outputs.contains_key(id))
            .or_else(|| {
                workspaces
                    .values()
                    .find(|w| w.focused)
                    .and_then(|w| w.output.clone())
                    .filter(|id| outputs.contains_key(id))
            })
            .or_else(|| snapshot_output_fallback(&outputs));

        let unchanged = self.outputs == outputs
            && self.workspaces == workspaces
            && self.windows == windows
            && self.focused_window == focused_window
            && self.focused_output == focused_output;
        if unchanged {
            return false;
        }

        self.outputs = outputs;
        self.workspaces = workspaces;
        self.windows = windows;
        self.focused_window = focused_window;
        self.focused_output = focused_output;

        // Never leave a modal panel attached to a removed or disabled output.
        if let Some(panel_output) = &self.panel_output {
            if !self.outputs.contains_key(panel_output) {
                self.panel = Panel::None;
                self.panel_output = None;
                self.launcher = LauncherState::default();
            }
        }
        if self.panel != Panel::None && self.panel_output.is_none() {
            self.panel = Panel::None;
            self.launcher = LauncherState::default();
        }
        if let Some(output) = &self.osd.output {
            if !self.outputs.contains_key(output) {
                self.osd.visible = false;
                self.osd.output = None;
            }
        }
        true
    }

    fn resolve_panel_output(&self, requested: Option<&OutputId>) -> Option<OutputId> {
        if let Some(id) = requested {
            if self.outputs.contains_key(id) {
                return Some(id.clone());
            }
        }
        self.focused_output
            .clone()
            .filter(|id| self.outputs.contains_key(id))
            .or_else(|| self.outputs.keys().next().cloned())
    }

    fn set_panel(&mut self, panel: Panel, output: Option<OutputId>) -> bool {
        match panel {
            Panel::None => {
                if self.panel == Panel::None && self.panel_output.is_none() && self.launcher == LauncherState::default() {
                    return false;
                }
                self.panel = Panel::None;
                self.panel_output = None;
                self.launcher = LauncherState::default();
                true
            }
            Panel::Launcher => {
                let Some(output) = self.resolve_panel_output(output.as_ref()) else {
                    return false;
                };
                if self.panel == Panel::Launcher && self.panel_output.as_ref() == Some(&output) {
                    return false;
                }
                self.panel = Panel::Launcher;
                self.panel_output = Some(output);
                self.launcher = LauncherState::default();
                true
            }
        }
    }

    pub fn focused_or_first_output(&self) -> Option<&Output> {
        self.focused_output
            .as_ref()
            .and_then(|id| self.outputs.get(id))
            .or_else(|| self.outputs.values().next())
    }

    /// Non-special workspaces on an output in stable display order.
    pub fn workspaces_for_output(&self, output: &OutputId) -> Vec<&Workspace> {
        let mut list: Vec<&Workspace> = self
            .workspaces
            .values()
            .filter(|w| !w.special && w.output.as_ref() == Some(output))
            .collect();
        list.sort_by(|a, b| {
            a.index
                .unwrap_or(i32::MAX)
                .cmp(&b.index.unwrap_or(i32::MAX))
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }

    pub fn active_workspace_for_output(&self, output: &OutputId) -> Option<&Workspace> {
        self.workspaces
            .values()
            .find(|w| !w.special && w.active && w.output.as_ref() == Some(output))
            .or_else(|| {
                self.workspaces
                    .values()
                    .find(|w| !w.special && w.focused && w.output.as_ref() == Some(output))
            })
    }

    pub fn focused_window(&self) -> Option<&Window> {
        self.focused_window.as_ref().and_then(|id| self.windows.get(id))
    }

    /// Whether the active workspace of an output contains a fullscreen window.
    pub fn output_has_fullscreen(&self, output: &OutputId) -> bool {
        if let Some(ws) = self.active_workspace_for_output(output) {
            return self
                .windows
                .values()
                .any(|w| w.fullscreen && w.workspace.as_ref() == Some(&ws.id));
        }
        self.windows
            .values()
            .any(|w| w.fullscreen && w.output.as_ref() == Some(output))
    }
}

fn snapshot_output_fallback(outputs: &BTreeMap<OutputId, Output>) -> Option<OutputId> {
    outputs
        .values()
        .find(|o| o.is_valid())
        .or_else(|| outputs.values().next())
        .map(|o| o.id.clone())
}
