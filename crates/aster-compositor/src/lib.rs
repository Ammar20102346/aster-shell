//! Compositor adapter boundary and real Hyprland / Niri implementations.

pub mod hyprland;
pub mod niri;
pub mod types;

#[cfg(any(test, feature = "test-double"))]
pub mod testing;

pub use types::*;

use aster_core::CompositorKind;
use std::sync::Arc;

use crate::hyprland::HyprlandSession;
use crate::niri::NiriSession;

/// Detect the active compositor from the environment. `ASTER_COMPOSITOR`
/// (`hyprland` or `niri`) overrides detection for tests and unusual sessions.
pub fn detect_kind() -> Option<CompositorKind> {
    if let Ok(forced) = std::env::var("ASTER_COMPOSITOR") {
        match forced.to_ascii_lowercase().as_str() {
            "hyprland" => return Some(CompositorKind::Hyprland),
            "niri" => return Some(CompositorKind::Niri),
            _ => {}
        }
    }
    let niri = std::env::var_os("NIRI_SOCKET").is_some_and(|v| !v.is_empty());
    let hypr = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if niri && (desktop.contains("niri") || !hypr) {
        Some(CompositorKind::Niri)
    } else if hypr {
        Some(CompositorKind::Hyprland)
    } else if niri {
        Some(CompositorKind::Niri)
    } else {
        None
    }
}

pub fn connect_kind(kind: CompositorKind) -> Result<Arc<dyn CompositorSession>, CompositorError> {
    match kind {
        CompositorKind::Hyprland => Ok(Arc::new(HyprlandSession::new()?)),
        CompositorKind::Niri => Ok(Arc::new(NiriSession::new()?)),
    }
}

/// Detect and connect to the active compositor. Returns a typed error with an
/// actionable message when none is available.
pub fn connect() -> Result<(CompositorKind, Arc<dyn CompositorSession>), CompositorError> {
    let kind = detect_kind().ok_or_else(|| {
        CompositorError::NotDetected(
            "neither HYPRLAND_INSTANCE_SIGNATURE nor NIRI_SOCKET is set; run inside a Hyprland or Niri session or pass --compositor".into(),
        )
    })?;
    let session = connect_kind(kind)?;
    Ok((kind, session))
}
