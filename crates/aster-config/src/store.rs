//! Configuration loading, validation, atomic updates and live reload.
//!
//! * Unversioned `shell.json` is read as v0 (defaults for missing fields).
//! * Invalid JSON/types/values never replace a valid snapshot: the previous
//!   snapshot is kept and marked `degraded`, diagnostics explain every issue.
//! * Writes go through a lock file, temp file, fsync, atomic rename and
//!   directory fsync, and preserve unknown keys in the raw document.

use crate::diagnostics::{has_errors, Diagnostic, Severity};
use crate::paths::ConfigPaths;
use crate::schema::ShellConfig;
use notify::Watcher;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Paths whose values are global-only in Aster. Per-monitor files that
/// contain them are ignored with a diagnostic (upstream reads globals from the
/// global layer only).
const GLOBAL_ONLY_PATHS: &[&[&str]] = &[
    &["general", "apps"],
    &["general", "language"],
    &["general", "logo"],
    &["general", "idle"],
    &["general", "battery"],
    &["appearance", "transparency"],
    &["services"],
    &["launcher", "actions"],
    &["launcher", "favouriteApps"],
    &["launcher", "hiddenApps"],
    &["launcher", "actionPrefix"],
    &["launcher", "specialPrefix"],
    &["launcher", "enableDangerousActions"],
    &["launcher", "vimKeybinds"],
    &["launcher", "useFuzzy"],
    &["bar", "workspaces", "workspaceIcons"],
    &["bar", "workspaces", "specialWorkspaceIcons"],
    &["bar", "workspaces", "windowIcons"],
    &["bar", "workspaces", "ignoredTags"],
    &["bar", "tray"],
];

/// Root config sections that exist upstream but are outside this slice. They
/// are accepted without unknown-key warnings until their vertical slice lands.
const KNOWN_UNIMPLEMENTED_ROOTS: &[&str] = &[
    "background",
    "desktopClock",
    "visualiser",
    "dashboard",
    "lock",
    "nexus",
    "notifs",
    "session",
    "sidebar",
    "utilities",
    "tray",
    "paths",
    "running",
    "drawers",
];

const KNOWN_UNIMPLEMENTED_DOTTED: &[&str] = &[
    "general.idle",
    "general.battery",
    "bar.tray",
    "bar.workspaces.workspaceIcons",
    "bar.workspaces.specialWorkspaceIcons",
    "bar.workspaces.windowIcons",
    "services.weatherLocation",
    "services.weatherUnits",
    "services.sensorUnits",
    "services.dataUnits",
    "services.clockFormat",
    "services.gpuType",
    "services.smartScheme",
    "services.defaultPlayer",
    "services.playerAliases",
    "services.lyricsBackend",
    "services.useFahrenheit",
    "services.useTwelveHourClock",
];

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigSnapshot {
    /// Bumped whenever the valid effective configuration or diagnostics change.
    pub revision: u64,
    pub config: ShellConfig,
    /// Effective merged configs for outputs that have a valid override file.
    pub per_output: BTreeMap<String, ShellConfig>,
    pub diagnostics: Vec<Diagnostic>,
    /// True when the global file was invalid/unreadable and a previous valid
    /// snapshot (or defaults) is being served instead.
    pub degraded: bool,
}

impl ConfigSnapshot {
    pub fn effective_for(&self, output: &str) -> &ShellConfig {
        self.per_output.get(output).unwrap_or(&self.config)
    }

    pub fn has_errors(&self) -> bool {
        has_errors(&self.diagnostics)
    }

    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }
}

#[derive(Clone, Debug)]
pub struct ValidationReport {
    pub valid: bool,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("configuration I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("configuration is invalid: {}", summarize(.0))]
    Invalid(Vec<Diagnostic>),
    #[error("configuration failed validation: {}", summarize(.0))]
    Validation(Vec<Diagnostic>),
    #[error("configuration store is busy (lock timeout)")]
    Busy,
    #[error("invalid configuration key path: {0}")]
    InvalidKey(String),
    #[error("configuration watcher error: {0}")]
    Watcher(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

fn summarize(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .take(3)
        .map(|d| {
            format!(
                "{}{}: {}",
                d.path.as_deref().unwrap_or("/"),
                d.code,
                d.message
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

struct LoadResult {
    config: ShellConfig,
    per_output: BTreeMap<String, ShellConfig>,
    diagnostics: Vec<Diagnostic>,
    degraded: bool,
    raw_global: Value,
    global_valid: bool,
}

struct StoreState {
    snapshot: ConfigSnapshot,
    raw_global: Value,
    content_hash: u64,
    loaded_once: bool,
}

pub struct ConfigStore {
    paths: ConfigPaths,
    state: Mutex<StoreState>,
}

impl ConfigStore {
    pub fn new(paths: ConfigPaths) -> Self {
        let initial = load_from_disk(&paths, None, None);
        let snapshot = ConfigSnapshot {
            revision: 1,
            config: initial.config,
            per_output: initial.per_output,
            diagnostics: initial.diagnostics,
            degraded: initial.degraded,
        };
        let hash = compute_content_hash(&paths);
        Self {
            paths,
            state: Mutex::new(StoreState {
                snapshot,
                raw_global: initial.raw_global,
                content_hash: hash,
                loaded_once: true,
            }),
        }
    }

    pub fn paths(&self) -> &ConfigPaths {
        &self.paths
    }

    pub fn snapshot(&self) -> ConfigSnapshot {
        self.state
            .lock()
            .map(|s| s.snapshot.clone())
            .unwrap_or_else(|_| ConfigSnapshot {
                revision: 0,
                config: ShellConfig::default(),
                per_output: BTreeMap::new(),
                diagnostics: vec![Diagnostic::error(
                    "store_poisoned",
                    None,
                    "configuration store lock was poisoned; using defaults",
                )],
                degraded: true,
            })
    }

    /// Re-read files from disk. `changed` is false when the file contents are
    /// identical to the last processed load (prevents watcher reload loops).
    pub fn reload(&self) -> (ConfigSnapshot, bool) {
        let hash = compute_content_hash(&self.paths);
        let mut state = match self.state.lock() {
            Ok(s) => s,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.loaded_once && state.content_hash == hash {
            return (state.snapshot.clone(), false);
        }
        let previous = state.snapshot.clone();
        let loaded = load_from_disk(&self.paths, Some(&previous), Some(&state.raw_global));
        // The revision tracks the effective valid configuration. Degraded
        // diagnostics or a corrupt file do not advance it (last-known-good
        // stays in effect); the snapshot still carries updated diagnostics.
        let effective_changed = loaded.global_valid
            && (loaded.config != previous.config || loaded.per_output != previous.per_output);
        let revision = if effective_changed {
            previous.revision.wrapping_add(1).max(1)
        } else {
            previous.revision
        };
        let snapshot = ConfigSnapshot {
            revision,
            config: loaded.config,
            per_output: loaded.per_output,
            diagnostics: loaded.diagnostics,
            degraded: loaded.degraded,
        };
        // When the global file is invalid the last valid raw document is kept
        // for future diagnostics / partial preservation.
        if loaded.global_valid {
            state.raw_global = loaded.raw_global;
        }
        state.snapshot = snapshot.clone();
        state.content_hash = hash;
        state.loaded_once = true;
        (snapshot, true)
    }

    /// Atomically set a nested key in `shell.json`, validating the resulting
    /// document first. Unknown keys already present in the file are preserved.
    pub fn set_value(&self, key_path: &[String], value: Value) -> Result<ConfigSnapshot, ConfigError> {
        if key_path.is_empty() || key_path.iter().any(|s| s.is_empty()) {
            return Err(ConfigError::InvalidKey(
                "key path must contain non-empty segments".into(),
            ));
        }
        let lock_path = self.paths.config_dir.join(".shell.json.lock");
        let _lock = FileLock::acquire(&lock_path, Duration::from_millis(2000))?;

        let mut doc = match fs::read_to_string(&self.paths.shell_config) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map_err(|e| ConfigError::Invalid(vec![Diagnostic::error(
                    "json_syntax",
                    None,
                    format!("existing shell.json is not valid JSON: {e}"),
                )]))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(e) => return Err(ConfigError::Io(e)),
        };
        if !doc.is_object() {
            return Err(ConfigError::Invalid(vec![Diagnostic::error(
                "invalid_root",
                Some("/".into()),
                "root of shell.json must be a JSON object",
            )]));
        }
        {
            let mut cursor = &mut doc;
            for segment in &key_path[..key_path.len() - 1] {
                let Some(next) = cursor.as_object_mut() else {
                    return Err(ConfigError::InvalidKey(format!(
                        "cannot descend into non-object at `{}`",
                        segment
                    )));
                };
                cursor = next
                    .entry(segment.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
            }
            let Some(last) = cursor.as_object_mut() else {
                return Err(ConfigError::InvalidKey(
                    "parent of target key is not an object".into(),
                ));
            };
            last.insert(key_path[key_path.len() - 1].clone(), value);
        }

        let text = format!("{}\n", serde_json::to_string_pretty(&doc)?);
        let parsed = parse_document(&text, "shell.json".into());
        match parsed {
            Ok((_, _, diagnostics)) if !has_errors(&diagnostics) => {}
            Ok((_, _, diagnostics)) => {
                return Err(ConfigError::Validation(
                    diagnostics
                        .into_iter()
                        .filter(|d| d.severity == Severity::Error)
                        .collect(),
                ));
            }
            Err(diagnostics) => return Err(ConfigError::Validation(diagnostics)),
        }

        // Follow a symlinked shell.json (common with dotfiles managers) and
        // atomically replace the resolved target instead of the symlink.
        let write_path = resolve_write_target(&self.paths.shell_config)?;
        atomic_write(&write_path, text.as_bytes(), 0o644)?;
        let (snapshot, _) = self.reload();
        Ok(snapshot)
    }

    pub fn set_dotted(&self, key: &str, value: Value) -> Result<ConfigSnapshot, ConfigError> {
        let path: Vec<String> = key.split('.').map(|s| s.to_string()).collect();
        self.set_value(&path, value)
    }

    /// Validate files on disk without changing any state (used by CLI).
    pub fn validate(&self) -> ValidationReport {
        let loaded = load_from_disk(&self.paths, None, None);
        let valid = !loaded.degraded && !has_errors(&loaded.diagnostics);
        ValidationReport {
            valid,
            diagnostics: loaded.diagnostics,
        }
    }

    /// Watch the config directory and emit snapshots to `tx` after a 150 ms
    /// debounce whenever files change. No polling: inotify drives reloads.
    pub fn spawn_watcher(
        self: &Arc<Self>,
        tx: tokio::sync::mpsc::Sender<ConfigSnapshot>,
        cancel: aster_core::CancelToken,
    ) -> Result<ConfigWatcher, ConfigError> {
        fs::create_dir_all(&self.paths.config_dir)?;
        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<()>();
        let mut watcher = notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
            match res {
                Ok(_) => {
                    let _ = ev_tx.send(());
                }
                Err(err) => {
                    tracing::warn!(target: "config", error = %err, "config watcher error");
                }
            }
        })
        .map_err(|e| ConfigError::Watcher(e.to_string()))?;
        watcher
            .watch(&self.paths.config_dir, notify::RecursiveMode::Recursive)
            .map_err(|e| ConfigError::Watcher(e.to_string()))?;
        // If shell.json is a symlink into a dotfiles repository, watch the
        // resolved target's directory too so external edits trigger reloads.
        if let Ok(meta) = fs::symlink_metadata(&self.paths.shell_config) {
            if meta.file_type().is_symlink() {
                if let Ok(real) = fs::canonicalize(&self.paths.shell_config) {
                    if let Some(parent) = real.parent() {
                        if parent != self.paths.config_dir.as_path() {
                            let _ = watcher.watch(parent, notify::RecursiveMode::NonRecursive);
                        }
                    }
                }
            }
        }

        let store = Arc::clone(self);
        let thread_cancel = cancel.child();
        let join = std::thread::Builder::new()
            .name("aster-config-watch".into())
            .spawn(move || {
                // Keep the watcher alive for the lifetime of this thread.
                let _watcher = watcher;
                loop {
                    if thread_cancel.is_cancelled() {
                        break;
                    }
                    match ev_rx.recv_timeout(Duration::from_millis(120)) {
                        Ok(()) => {
                            // Debounce: wait until 150 ms of quiet.
                            loop {
                                if thread_cancel.is_cancelled() {
                                    return;
                                }
                                match ev_rx.recv_timeout(Duration::from_millis(150)) {
                                    Ok(()) => continue,
                                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                                }
                            }
                            let (snapshot, changed) = store.reload();
                            if changed && tx.blocking_send(snapshot).is_err() {
                                break;
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| ConfigError::Watcher(e.to_string()))?;
        Ok(ConfigWatcher {
            cancel,
            join: Some(join),
        })
    }
}

/// Owns the watcher thread. Dropping it cancels and joins the thread.
pub struct ConfigWatcher {
    cancel: aster_core::CancelToken,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ConfigWatcher {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn load_from_disk(
    paths: &ConfigPaths,
    previous: Option<&ConfigSnapshot>,
    raw_global_hint: Option<&Value>,
) -> LoadResult {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let fallback = previous
        .map(|p| p.config.clone())
        .unwrap_or_else(ShellConfig::default);

    let global_text = match fs::read_to_string(&paths.shell_config) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            diagnostics.push(Diagnostic::error(
                "config_unreadable",
                None,
                format!("cannot read shell.json: {e}"),
            ));
            return LoadResult {
                config: fallback,
                per_output: previous.map(|p| p.per_output.clone()).unwrap_or_default(),
                diagnostics,
                degraded: true,
                raw_global: Value::Null,
                global_valid: false,
            };
        }
    };

    let (global_cfg, raw_global, global_diags) = match global_text {
        None => (ShellConfig::default(), json!({}), Vec::new()),
        Some(text) => match parse_document(&text, "shell.json".into()) {
            Ok((cfg, raw, diags)) => {
                if has_errors(&diags) {
                    diagnostics.extend(diags);
                    return LoadResult {
                        config: fallback,
                        per_output: previous
                            .map(|p| p.per_output.clone())
                            .unwrap_or_default(),
                        diagnostics,
                        degraded: true,
                        raw_global: raw_global_hint.cloned().unwrap_or(Value::Null),
                        global_valid: false,
                    };
                }
                (cfg, raw, diags)
            }
            Err(diags) => {
                diagnostics.extend(diags);
                return LoadResult {
                    config: fallback,
                    per_output: previous
                        .map(|p| p.per_output.clone())
                        .unwrap_or_default(),
                    diagnostics,
                    degraded: true,
                    raw_global: raw_global_hint.cloned().unwrap_or(Value::Null),
                    global_valid: false,
                };
            }
        },
    };
    diagnostics.extend(global_diags);

    let mut per_output = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(&paths.monitors_dir) {
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let file = paths.monitor_config(&name);
            let label = format!("monitors/{name}/shell.json");
            let text = match fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    diagnostics.push(
                        Diagnostic::error(
                            "config_unreadable",
                            None,
                            format!("cannot read monitor config: {e}"),
                        )
                        .in_file(label),
                    );
                    continue;
                }
            };
            let overlay: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    diagnostics.push(
                        Diagnostic::error(
                            "json_syntax",
                            None,
                            format!("invalid JSON: {e}"),
                        )
                        .in_file(label),
                    );
                    continue;
                }
            };
            if !overlay.is_object() {
                diagnostics.push(
                    Diagnostic::error(
                        "invalid_root",
                        Some("/".into()),
                        "root of monitor config must be a JSON object",
                    )
                    .in_file(label),
                );
                continue;
            }
            let mut overlay = overlay;
            for path in GLOBAL_ONLY_PATHS {
                if remove_path(&mut overlay, path) {
                    diagnostics.push(
                        Diagnostic::warning(
                            "global_only_key_ignored",
                            Some(dotted_to_pointer(&path.join("."))),
                            format!(
                                "`{}` is global-only and ignored in per-monitor config",
                                path.join(".")
                            ),
                        )
                        .in_file(label.clone()),
                    );
                }
            }
            let merged = merge_json(&raw_global, &overlay);
            let merged_text = match serde_json::to_string(&merged) {
                Ok(t) => t,
                Err(e) => {
                    diagnostics.push(
                        Diagnostic::error("merge_failed", None, e.to_string()).in_file(label),
                    );
                    continue;
                }
            };
            match parse_document(&merged_text, label.clone()) {
                Ok((cfg, _, diags)) => {
                    let relevant: Vec<Diagnostic> = diags
                        .into_iter()
                        .filter(|d| {
                            if d.code == "global_only_key_ignored" {
                                return true;
                            }
                            match d.path.as_deref() {
                                Some(pointer) => path_exists_in_raw(&overlay, pointer),
                                None => true,
                            }
                        })
                        .map(|mut d| {
                            if d.file.is_none() {
                                d.file = Some(label.clone());
                            }
                            d
                        })
                        .collect();
                    let invalid = has_errors(&relevant);
                    diagnostics.extend(relevant);
                    if !invalid {
                        per_output.insert(name, cfg);
                    }
                }
                Err(mut diags) => {
                    for d in &mut diags {
                        if d.file.is_none() {
                            d.file = Some(label.clone());
                        }
                    }
                    diagnostics.extend(diags);
                }
            }
        }
    }

    LoadResult {
        config: global_cfg,
        per_output,
        diagnostics,
        degraded: false,
        raw_global,
        global_valid: true,
    }
}

fn is_known_unimplemented(path: &str) -> bool {
    let root = path.split('.').next().unwrap_or(path);
    if KNOWN_UNIMPLEMENTED_ROOTS.contains(&root) {
        return true;
    }
    KNOWN_UNIMPLEMENTED_DOTTED
        .iter()
        .any(|known| path == *known || path.starts_with(&format!("{known}.")))
}

fn parse_document(
    text: &str,
    _file: String,
) -> Result<(ShellConfig, Value, Vec<Diagnostic>), Vec<Diagnostic>> {
    let raw: Value = serde_json::from_str(text).map_err(|e| {
        vec![Diagnostic::error(
            "json_syntax",
            None,
            format!("invalid JSON: {e}"),
        )]
    })?;
    if !raw.is_object() {
        return Err(vec![Diagnostic::error(
            "invalid_root",
            Some("/".into()),
            "root must be a JSON object",
        )]);
    }

    let mut unused: Vec<String> = Vec::new();
    let mut de = serde_json::Deserializer::from_str(text);
    let config: ShellConfig = match serde_ignored::deserialize(&mut de, |path| {
        unused.push(path.to_string());
    }) {
        Ok(cfg) => cfg,
        Err(err) => {
            // Re-run with path tracking to report a JSON pointer.
            let mut de2 = serde_json::Deserializer::from_str(text);
            let path = match serde_path_to_error::deserialize::<_, ShellConfig>(&mut de2) {
                Err(track_err) => track_err.path().to_string(),
                Ok(_) => String::new(),
            };
            let path = path.trim_start_matches('.');
            let pointer = if path.is_empty() {
                None
            } else {
                Some(dotted_to_pointer(path))
            };
            return Err(vec![Diagnostic::error(
                "invalid_value",
                pointer,
                format!("invalid configuration value: {err}"),
            )]);
        }
    };

    let mut diagnostics = Vec::new();
    for path in unused {
        if is_known_unimplemented(&path) {
            continue;
        }
        diagnostics.push(Diagnostic::warning(
            "unknown_key",
            Some(dotted_to_pointer(&path)),
            format!("unknown configuration key `{path}` (ignored, preserved on write)"),
        ));
    }
    validate_semantics(&config, &mut diagnostics);
    Ok((config, raw, diagnostics))
}

fn validate_semantics(cfg: &ShellConfig, out: &mut Vec<Diagnostic>) {
    let mut scale = |name: &str, value: f64, min: f64, max: f64| {
        if !value.is_finite() || value < min || value > max {
            out.push(Diagnostic::error(
                "out_of_range",
                Some(dotted_to_pointer(name)),
                format!("`{name}` must be between {min} and {max} (got {value})"),
            ));
        }
    };
    scale("appearance.rounding.scale", cfg.appearance.rounding.scale, 0.0, 4.0);
    scale("appearance.spacing.scale", cfg.appearance.spacing.scale, 0.0, 4.0);
    scale("appearance.padding.scale", cfg.appearance.padding.scale, 0.0, 4.0);
    scale("appearance.anim.durations.scale", cfg.appearance.anim.durations.scale, 0.0, 4.0);
    scale("appearance.deformScale", cfg.appearance.deform_scale, 0.0, 4.0);
    scale("appearance.font.scale", cfg.appearance.font.scale, 0.25, 4.0);
    scale("appearance.transparency.base", cfg.appearance.transparency.base, 0.0, 1.0);
    scale("appearance.transparency.layers", cfg.appearance.transparency.layers, 0.0, 1.0);
    scale("services.maxVolume", cfg.services.max_volume, 0.01, 4.0);
    scale("services.audioIncrement", cfg.services.audio_increment, 0.001, 1.0);
    scale("services.brightnessIncrement", cfg.services.brightness_increment, 0.001, 1.0);

    let mut non_negative = |name: &str, value: i64| {
        if value < 0 {
            out.push(Diagnostic::error(
                "out_of_range",
                Some(dotted_to_pointer(name)),
                format!("`{name}` must be >= 0 (got {value})"),
            ));
        }
    };
    non_negative("border.thickness", cfg.border.thickness as i64);
    non_negative("border.rounding", cfg.border.rounding as i64);
    non_negative("border.smoothing", cfg.border.smoothing as i64);
    non_negative("border.screenRounding", cfg.border.screen_rounding as i64);
    non_negative("osd.hideDelay", cfg.osd.hide_delay as i64);
    non_negative("bar.workspaces.shown", cfg.bar.workspaces.shown as i64);
    non_negative("bar.workspaces.maxWindowIcons", cfg.bar.workspaces.max_window_icons as i64);
    non_negative("bar.dragThreshold", cfg.bar.drag_threshold as i64);

    if cfg.launcher.max_shown < 1 || cfg.launcher.max_shown > 50 {
        out.push(Diagnostic::error(
            "out_of_range",
            Some(dotted_to_pointer("launcher.maxShown")),
            format!("`launcher.maxShown` must be between 1 and 50 (got {})", cfg.launcher.max_shown),
        ));
    }
    if cfg.services.visualiser_bars < 1 || cfg.services.visualiser_bars > 512 {
        out.push(Diagnostic::error(
            "out_of_range",
            Some(dotted_to_pointer("services.visualiserBars")),
            format!(
                "`services.visualiserBars` must be between 1 and 512 (got {})",
                cfg.services.visualiser_bars
            ),
        ));
    }

    let mut check_font = |base: &str, family: &str, variant: &str, v: &crate::schema::FontVariantConfig| {
        let path = format!("{base}.{variant}");
        if v.size <= 0 || v.size > 512 {
            out.push(Diagnostic::error(
                "out_of_range",
                Some(dotted_to_pointer(&format!("{path}.size"))),
                format!("font size must be between 1 and 512 (got {})", v.size),
            ));
        }
        if v.weight < 1 || v.weight > 1000 {
            out.push(Diagnostic::error(
                "out_of_range",
                Some(dotted_to_pointer(&format!("{path}.weight"))),
                format!("font weight must be between 1 and 1000 (got {})", v.weight),
            ));
        }
        let _ = family;
    };
    let font = &cfg.appearance.font;
    for (name, style) in [
        ("headline", &font.headline),
        ("title", &font.title),
        ("body", &font.body),
        ("label", &font.label),
        ("mono", &font.mono),
    ] {
        let base = format!("appearance.font.{name}");
        check_font(&base, &style.family, "large", &style.large);
        check_font(&base, &style.family, "medium", &style.medium);
        check_font(&base, &style.family, "small", &style.small);
    }
    let base = "appearance.font.icon";
    check_font(base, &font.icon.family, "extraLarge", &font.icon.extra_large);
    check_font(base, &font.icon.family, "large", &font.icon.large);
    check_font(base, &font.icon.family, "medium", &font.icon.medium);
    check_font(base, &font.icon.family, "small", &font.icon.small);

    let mut check_regex_list = |name: &str, list: &[String]| {
        for (i, pattern) in list.iter().enumerate() {
            if let Err(err) = regex::Regex::new(pattern) {
                out.push(Diagnostic::warning(
                    "invalid_regex",
                    Some(dotted_to_pointer(&format!("{name}.{i}"))),
                    format!("invalid regex `{pattern}`: {err} (ignored)"),
                ));
            }
        }
    };
    check_regex_list("bar.excludedScreens", &cfg.bar.excluded_screens);
    check_regex_list("launcher.favouriteApps", &cfg.launcher.favourite_apps);
    check_regex_list("launcher.hiddenApps", &cfg.launcher.hidden_apps);
}

pub fn dotted_to_pointer(path: &str) -> String {
    let mut out = String::new();
    for segment in path.split('.') {
        out.push('/');
        out.push_str(&segment.replace('~', "~0").replace('/', "~1"));
    }
    if out.is_empty() {
        "/".into()
    } else {
        out
    }
}

fn pointer_segments(pointer: &str) -> Vec<String> {
    pointer
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect()
}

fn path_exists_in_raw(raw: &Value, pointer: &str) -> bool {
    let mut cur = raw;
    for segment in pointer_segments(pointer) {
        match cur {
            Value::Object(map) => match map.get(&segment) {
                Some(next) => cur = next,
                None => return false,
            },
            Value::Array(items) => match segment.parse::<usize>().ok().and_then(|i| items.get(i)) {
                Some(next) => cur = next,
                None => return false,
            },
            _ => return false,
        }
    }
    true
}

fn remove_path(value: &mut Value, path: &[&str]) -> bool {
    if path.is_empty() {
        return false;
    }
    let Some(map) = value.as_object_mut() else {
        return false;
    };
    if path.len() == 1 {
        return map.remove(path[0]).is_some();
    }
    match map.get_mut(path[0]) {
        Some(child) => remove_path(child, &path[1..]),
        None => false,
    }
}

fn merge_json(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                match out.get(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        let merged = merge_json(existing, v);
                        out.insert(k.clone(), merged);
                    }
                    _ => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(out)
        }
        _ => overlay.clone(),
    }
}

fn compute_content_hash(paths: &ConfigPaths) -> u64 {
    let mut entries: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    entries.push(("shell.json".into(), fs::read(&paths.shell_config).ok()));
    if let Ok(rd) = fs::read_dir(&paths.monitors_dir) {
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            entries.push((
                format!("monitors/{name}/shell.json"),
                fs::read(paths.monitor_config(&name)).ok(),
            ));
        }
    }
    let mut hasher = DefaultHasher::new();
    entries.hash(&mut hasher);
    hasher.finish()
}

fn resolve_write_target(path: &Path) -> Result<std::path::PathBuf, ConfigError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(path).map_err(|e| {
                ConfigError::Io(std::io::Error::new(
                    e.kind(),
                    format!("shell.json is a symlink that cannot be resolved ({}): {e}", path.display()),
                ))
            })
        }
        _ => Ok(path.to_path_buf()),
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write bytes atomically: temp file in the same directory, fsync the file,
/// rename over the target, then fsync the directory.
pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent directory")
    })?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid file name"))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

struct FileLock {
    file: File,
}

impl FileLock {
    fn acquire(path: &Path, timeout: Duration) -> Result<Self, ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;
        let start = Instant::now();
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { file });
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::WouldBlock && err.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(ConfigError::Io(err));
            }
            if start.elapsed() >= timeout {
                return Err(ConfigError::Busy);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
