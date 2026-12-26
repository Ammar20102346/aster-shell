//! Pure domain models, design tokens, cancellation and IPC protocol for the
//! Aster shell. This crate must stay free of GTK, filesystem, compositor
//! and runtime specifics so it can be unit tested deterministically.

pub mod cancel;
pub mod ids;
pub mod ipc;
pub mod model;
pub mod tokens;

pub use cancel::CancelToken;
pub use ids::{OutputId, WindowId, WorkspaceId};
pub use model::*;
