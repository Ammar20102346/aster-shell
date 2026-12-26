//! Test doubles for the compositor adapter boundary. Enable the `test-double`
//! feature (or use from crate tests) to inject snapshots and inspect commands
//! without a running compositor.

use crate::hyprland::hyprland_capabilities;
use crate::niri::niri_capabilities;
use crate::types::*;
use aster_core::{CancelToken, CompositorKind, CompositorSnapshot, Health, WindowId, WorkspaceId};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

struct MockInner {
    capabilities: CompositorCapabilities,
    events: Mutex<Option<mpsc::Sender<CompositorEvent>>>,
    cancel: Mutex<Option<CancelToken>>,
    commands: Mutex<Vec<CompositorCommand>>,
    fail_dispatch: Mutex<Option<String>>,
    resync_calls: AtomicUsize,
    started: std::sync::atomic::AtomicBool,
}

pub struct MockCompositor {
    inner: Arc<MockInner>,
}

pub struct MockHandle {
    inner: Arc<MockInner>,
}

impl MockCompositor {
    pub fn new(capabilities: CompositorCapabilities) -> (Self, MockHandle) {
        let inner = Arc::new(MockInner {
            capabilities,
            events: Mutex::new(None),
            cancel: Mutex::new(None),
            commands: Mutex::new(Vec::new()),
            fail_dispatch: Mutex::new(None),
            resync_calls: AtomicUsize::new(0),
            started: std::sync::atomic::AtomicBool::new(false),
        });
        (
            Self {
                inner: Arc::clone(&inner),
            },
            MockHandle { inner },
        )
    }

    /// Hyprland-like capabilities (fullscreen overlay topology).
    pub fn hyprland_like() -> (Self, MockHandle) {
        Self::new(hyprland_capabilities("mock-0.57.2"))
    }

    /// Niri-like capabilities (sized-region topology, blur whole-surface).
    pub fn niri_like() -> (Self, MockHandle) {
        Self::new(niri_capabilities("mock-26.04"))
    }
}

impl MockHandle {
    pub fn send(&self, event: CompositorEvent) -> Result<(), String> {
        let guard = self.inner.events.lock().map_err(|_| "mock lock poisoned".to_string())?;
        let Some(tx) = guard.as_ref() else {
            return Err("mock compositor not started".into());
        };
        tx.try_send(event).map_err(|e| format!("mock send failed: {e}"))
    }

    pub fn send_state(&self, snapshot: CompositorSnapshot) -> Result<(), String> {
        self.send(CompositorEvent::State(snapshot))
    }

    pub fn send_resync(&self, snapshot: CompositorSnapshot) -> Result<(), String> {
        self.send(CompositorEvent::Resync(snapshot))
    }

    pub fn send_health(&self, health: Health) -> Result<(), String> {
        self.send(CompositorEvent::Health(health))
    }

    pub fn commands(&self) -> Vec<CompositorCommand> {
        self.inner
            .commands
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn set_fail_dispatch(&self, message: Option<String>) {
        if let Ok(mut guard) = self.inner.fail_dispatch.lock() {
            *guard = message;
        }
    }

    pub fn resync_calls(&self) -> usize {
        self.inner.resync_calls.load(Ordering::SeqCst)
    }

    pub fn is_started(&self) -> bool {
        self.inner.started.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        if let Ok(guard) = self.inner.cancel.lock() {
            if let Some(token) = guard.as_ref() {
                token.cancel();
            }
        }
    }
}

#[async_trait::async_trait]
impl CompositorSession for MockCompositor {
    fn kind(&self) -> CompositorKind {
        self.inner.capabilities.kind
    }

    fn capabilities(&self) -> CompositorCapabilities {
        self.inner.capabilities.clone()
    }

    fn start(
        &self,
        events: mpsc::Sender<CompositorEvent>,
        cancel: CancelToken,
    ) -> Result<(), CompositorError> {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return Err(CompositorError::AlreadyStarted);
        }
        *self.inner.events.lock().map_err(|_| CompositorError::Transport("poisoned".into()))? =
            Some(events);
        *self.inner.cancel.lock().map_err(|_| CompositorError::Transport("poisoned".into()))? =
            Some(cancel);
        Ok(())
    }

    async fn dispatch(&self, command: CompositorCommand) -> Result<(), CompositorError> {
        self.inner
            .commands
            .lock()
            .map_err(|_| CompositorError::Transport("poisoned".into()))?
            .push(command);
        let fail = self
            .inner
            .fail_dispatch
            .lock()
            .map_err(|_| CompositorError::Transport("poisoned".into()))?
            .clone();
        if let Some(message) = fail {
            return Err(CompositorError::CommandRejected(message));
        }
        Ok(())
    }

    async fn resync(&self) -> Result<(), CompositorError> {
        self.inner.resync_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Convenience helpers for building test snapshots.
pub mod snapshot {
    use super::*;
    use aster_core::{LogicalRect, Output, OutputId, Window, Workspace};

    pub fn output(name: &str, x: i32, y: i32, width: i32, height: i32, focused: bool) -> Output {
        Output {
            id: OutputId::new(name),
            name: name.into(),
            description: format!("{name} test output"),
            rect: LogicalRect::new(x, y, width, height),
            scale: 1.0,
            transform: aster_core::Transform::Normal,
            refresh_mhz: Some(60_000),
            focused,
        }
    }

    pub fn workspace(id: &str, name: &str, output: &str, index: i32, active: bool) -> Workspace {
        Workspace {
            id: WorkspaceId::new(id),
            name: name.into(),
            output: Some(OutputId::new(output)),
            active,
            focused: active,
            urgent: false,
            occupied: false,
            special: false,
            index: Some(index),
        }
    }

    pub fn window(id: &str, title: &str, app_id: &str, workspace: &str, output: &str, focused: bool) -> Window {
        Window {
            id: WindowId::new(id),
            title: title.into(),
            app_id: app_id.into(),
            workspace: Some(WorkspaceId::new(workspace)),
            output: Some(OutputId::new(output)),
            focused,
            floating: false,
            fullscreen: false,
        }
    }

    pub fn single_output() -> CompositorSnapshot {
        CompositorSnapshot {
            outputs: vec![output("eDP-1", 0, 0, 1920, 1080, true)],
            workspaces: vec![
                workspace("1", "1", "eDP-1", 1, true),
                workspace("2", "2", "eDP-1", 2, false),
            ],
            windows: vec![window("0x1", "Terminal — fish", "foot", "1", "eDP-1", true)],
            focused_window: Some(WindowId::new("0x1")),
            focused_output: Some(OutputId::new("eDP-1")),
        }
    }

    pub fn dual_output() -> CompositorSnapshot {
        CompositorSnapshot {
            outputs: vec![
                output("eDP-1", 0, 0, 1920, 1080, true),
                output("HDMI-A-1", 1920, 0, 2560, 1440, false),
            ],
            workspaces: vec![
                workspace("1", "1", "eDP-1", 1, false),
                workspace("2", "2", "eDP-1", 2, true),
                workspace("3", "3", "HDMI-A-1", 1, true),
            ],
            windows: vec![
                window("0x1", "Notes", "obsidian", "2", "eDP-1", false),
                window("0x2", "Docs", "zen", "3", "HDMI-A-1", true),
            ],
            focused_window: Some(WindowId::new("0x2")),
            focused_output: Some(OutputId::new("HDMI-A-1")),
        }
    }
}
