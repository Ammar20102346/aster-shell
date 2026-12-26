//! Immutable projection of controller state consumed by the UI and by the pure
//! render functions. Rendering never reads config files, sockets or services.

use aster_compositor::CompositorCapabilities;
use aster_config::{ConfigSnapshot, Diagnostic, ShellConfig};
use aster_core::{CompositorKind, DomainState, Health, OutputId, now_ms};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::theme::{SchemeState, Theme};

#[derive(Clone)]
pub struct ShellView {
    pub domain_revision: u64,
    pub config_revision: u64,
    pub compositor: Option<CompositorKind>,
    pub capabilities: Option<CompositorCapabilities>,
    pub domain: DomainState,
    pub config: ShellConfig,
    pub per_output: BTreeMap<String, ShellConfig>,
    pub theme: Arc<Theme>,
    pub per_output_themes: BTreeMap<String, Arc<Theme>>,
    pub config_degraded: bool,
    pub config_diagnostics: Vec<Diagnostic>,
    pub launcher_source: Health,
    pub desktop_entry_count: usize,
    pub socket_path: String,
    pub built_at_ms: u64,
}

impl ShellView {
    pub fn config_for(&self, output: &OutputId) -> &ShellConfig {
        self.per_output
            .get(output.as_str())
            .unwrap_or(&self.config)
    }

    pub fn theme_for(&self, output: &OutputId) -> &Theme {
        self.per_output_themes
            .get(output.as_str())
            .map(|t| t.as_ref())
            .unwrap_or(self.theme.as_ref())
    }

    pub fn capabilities(&self) -> Option<&CompositorCapabilities> {
        self.capabilities.as_ref()
    }

    /// Build a fresh view projection from controller-owned state.
    pub fn build(
        compositor: Option<CompositorKind>,
        capabilities: Option<CompositorCapabilities>,
        domain: DomainState,
        config_snapshot: &ConfigSnapshot,
        scheme: &SchemeState,
        launcher_source: Health,
        desktop_entry_count: usize,
        socket_path: &str,
    ) -> Self {
        let theme = Arc::new(Theme::from_config(&config_snapshot.config, scheme));
        let per_output_themes = config_snapshot
            .per_output
            .iter()
            .map(|(name, cfg)| (name.clone(), Arc::new(Theme::from_config(cfg, scheme))))
            .collect();
        Self {
            domain_revision: domain.revision,
            config_revision: config_snapshot.revision,
            compositor,
            capabilities,
            domain,
            config: config_snapshot.config.clone(),
            per_output: config_snapshot.per_output.clone(),
            theme,
            per_output_themes,
            config_degraded: config_snapshot.degraded,
            config_diagnostics: config_snapshot.diagnostics.clone(),
            launcher_source,
            desktop_entry_count,
            socket_path: socket_path.to_string(),
            built_at_ms: now_ms(),
        }
    }
}
