//! Compositor-neutral boundary types and the adapter trait.

use aster_core::{CancelToken, CompositorKind, CompositorSnapshot, Health, WindowId, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Native,
    Partial,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub support: Support,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Capability {
    pub fn native() -> Self {
        Self {
            support: Support::Native,
            note: None,
        }
    }
    pub fn partial(note: impl Into<String>) -> Self {
        Self {
            support: Support::Partial,
            note: Some(note.into()),
        }
    }
    pub fn unsupported(note: impl Into<String>) -> Self {
        Self {
            support: Support::Unsupported,
            note: Some(note.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceModel {
    PerOutput,
    ScrollableColumns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum LayerBlurPolicy {
    /// Hyprland layerrule: blur only where surface alpha exceeds threshold.
    AlphaCutoff,
    /// Niri layer-rule background-effect blurs the whole layer surface.
    WholeSurface,
    /// Optional shaped blur via ext-background-effect when supported.
    Shaped { supported: bool },
    None,
}

/// How the UI must create layer surfaces for a compositor. On Niri the blur
/// rule applies to the whole surface, so surfaces are sized to the regions
/// they paint instead of using one full-screen overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceTopology {
    FullscreenOverlay,
    SizedRegions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModalFocusSupport {
    FocusGrab,
    ExclusiveLayer,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum GlobalShortcutSupport {
    CompositorBindings,
    Portal { verified: bool },
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ScreenCaptureSupport {
    CompositorProtocol,
    Portal { verified: bool },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositorCapabilities {
    pub kind: CompositorKind,
    pub version: String,
    pub workspace_model: WorkspaceModel,
    pub surface_topology: SurfaceTopology,
    pub special_workspaces: Capability,
    pub window_groups: Capability,
    pub window_rules: Capability,
    pub layer_blur: LayerBlurPolicy,
    pub modal_focus: ModalFocusSupport,
    pub keyboard_layout_switch: Capability,
    pub global_shortcuts: GlobalShortcutSupport,
    pub window_preview: Capability,
    pub screen_capture: ScreenCaptureSupport,
    pub idle_notify: Capability,
    pub session_lock_restore: Capability,
    pub cursor_position: Capability,
    /// "lua" on Hyprland 0.57+, "kdl" on Niri.
    pub config_language: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompositorCommand {
    /// Focus a workspace by its normalised stable id.
    FocusWorkspace(WorkspaceId),
    /// Focus a window by its normalised stable id.
    FocusWindow(WindowId),
    /// Close a window by its normalised stable id.
    CloseWindow(WindowId),
}

#[derive(Clone, Debug)]
pub enum CompositorEvent {
    /// Full normalised snapshot; sent initially and after every coalesced
    /// compositor change.
    State(CompositorSnapshot),
    /// Snapshot after a reconnect (stream loss already reported via `Health`).
    Resync(CompositorSnapshot),
    Health(Health),
}

#[derive(Debug, thiserror::Error)]
pub enum CompositorError {
    #[error("no supported compositor detected: {0}")]
    NotDetected(String),
    #[error("compositor IPC is not available: {0}")]
    NotRunning(String),
    #[error("unsupported capability `{feature}`: {reason}")]
    UnsupportedCapability { feature: String, reason: String },
    #[error("compositor rejected command: {0}")]
    CommandRejected(String),
    #[error("protocol error: {0}")]
    ProtocolMismatch(String),
    #[error("compositor IPC timeout: {0}")]
    Timeout(String),
    #[error("compositor transport error: {0}")]
    Transport(String),
    #[error("adapter was started more than once")]
    AlreadyStarted,
}

#[async_trait::async_trait]
pub trait CompositorSession: Send + Sync {
    fn kind(&self) -> CompositorKind;
    fn capabilities(&self) -> CompositorCapabilities;

    /// Start the adapter's event-stream task. Emits `Health`, then a `State`
    /// snapshot, then deltas as full snapshots. Reconnects with capped
    /// exponential backoff and emits `Resync` after reconnecting.
    fn start(
        &self,
        events: mpsc::Sender<CompositorEvent>,
        cancel: CancelToken,
    ) -> Result<(), CompositorError>;

    /// Execute a compositor-neutral command. Returns once the compositor
    /// accepted it; resulting state arrives through `start`'s event stream.
    async fn dispatch(&self, command: CompositorCommand) -> Result<(), CompositorError>;

    /// Force a resync (e.g. after resume or a suspicious event gap).
    async fn resync(&self) -> Result<(), CompositorError>;
}

/// Shared trigger used by adapters to wake their event task for a resync.
#[derive(Default)]
pub(crate) struct ResyncTrigger {
    notify: tokio::sync::Notify,
}

impl ResyncTrigger {
    pub fn trigger(&self) {
        self.notify.notify_one();
    }

    pub async fn notified(&self) {
        self.notify.notified().await;
    }
}

pub(crate) fn shared_resync() -> Arc<ResyncTrigger> {
    Arc::new(ResyncTrigger::default())
}
