//! Configuration schema, validation, atomic updates and live reload.

pub mod diagnostics;
pub mod paths;
pub mod schema;
pub mod store;

pub use diagnostics::{Diagnostic, Severity, has_errors};
pub use paths::ConfigPaths;
pub use schema::*;
pub use store::{ConfigError, ConfigSnapshot, ConfigStore, ConfigWatcher, ValidationReport, atomic_write};
