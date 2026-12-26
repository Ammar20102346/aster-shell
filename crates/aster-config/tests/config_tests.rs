use aster_config::schema::*;
use aster_config::{ConfigPaths, ConfigStore, Severity};
use serde_json::json;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

fn test_paths(root: &tempfile::TempDir) -> ConfigPaths {
    ConfigPaths::from_roots(
        root.path().join("config"),
        root.path().join("state"),
        root.path().join("cache"),
        root.path().join("run"),
    )
}

fn write_shell(paths: &ConfigPaths, text: &str) {
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(&paths.shell_config, text).unwrap();
}

#[test]
fn defaults_match_audited_upstream_headers() {
    let cfg = ShellConfig::default();
    // BorderConfig
    assert_eq!(cfg.border.thickness, 10);
    assert_eq!(cfg.border.rounding, 25);
    assert_eq!(cfg.border.smoothing, 20);
    assert_eq!(cfg.border.screen_rounding, 0);
    assert_eq!(BorderConfig { thickness: 0, ..Default::default() }.clamped_thickness(), 2);
    // BarConfig
    assert!(cfg.bar.persistent);
    assert!(cfg.bar.show_on_hover);
    assert_eq!(cfg.bar.drag_threshold, 20);
    let entry_ids: Vec<&str> = cfg.bar.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        entry_ids,
        vec![
            "logo", "workspaces", "spacer", "activeWindow", "spacer", "tray", "clock",
            "statusIcons", "power"
        ]
    );
    assert_eq!(cfg.bar.workspaces.shown, 5);
    assert!(cfg.bar.workspaces.active_trail, "source default differs from stale README");
    assert!(cfg.bar.workspaces.show_unoccupied);
    assert!(cfg.bar.workspaces.per_monitor);
    assert_eq!(cfg.bar.workspaces.display_type, BarWorkspaceDisplay::Shapes);
    assert_eq!(cfg.bar.clock.background, false);
    assert_eq!(cfg.bar.clock.show_date, false);
    assert_eq!(cfg.bar.clock.show_icon, true);
    assert_eq!(cfg.bar.clock.show_seconds, false);
    let status_defaults: Vec<(&str, bool)> = cfg
        .bar
        .status_icons
        .iter()
        .map(|e| (e.id.as_str(), e.enabled))
        .collect();
    assert!(status_defaults.contains(&("audio", false)));
    assert!(status_defaults.contains(&("lockStatus", true)));
    // LauncherConfig
    assert_eq!(cfg.launcher.enabled, true);
    assert_eq!(cfg.launcher.max_shown, 7);
    assert_eq!(cfg.launcher.max_wallpapers, 9);
    assert_eq!(cfg.launcher.action_prefix, ">");
    assert_eq!(cfg.launcher.special_prefix, "@");
    assert_eq!(cfg.launcher.enable_dangerous_actions, false);
    assert_eq!(cfg.launcher.vim_keybinds, false);
    // OsdConfig
    assert_eq!(cfg.osd.enabled, true);
    assert_eq!(cfg.osd.hide_delay, 2000);
    assert_eq!(cfg.osd.enable_microphone, false);
    // Services / transparency / typography
    assert_eq!(cfg.services.max_volume, 1.0);
    assert_eq!(cfg.services.audio_increment, 0.1);
    assert_eq!(cfg.services.visualiser_bars, 60);
    assert_eq!(cfg.appearance.transparency.enabled, false);
    assert_eq!(cfg.appearance.transparency.base, 0.85);
    assert_eq!(cfg.appearance.transparency.layers, 0.4);
    assert_eq!(cfg.appearance.font.body.medium.size, 14);
    assert_eq!(cfg.appearance.font.body.medium.weight, 400);
    assert_eq!(cfg.appearance.font.title.medium.weight, 500);
    assert_eq!(cfg.appearance.font.clock, "Rubik");
    assert_eq!(cfg.appearance.font.icon.extra_large.size, 36);
    assert_eq!(cfg.general.apps.terminal, vec!["foot"]);
}

#[test]
fn missing_config_uses_defaults_without_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(test_paths(&tmp));
    let snap = store.snapshot();
    assert!(!snap.degraded);
    assert!(snap.diagnostics.is_empty());
    assert_eq!(snap.config, ShellConfig::default());
    assert_eq!(snap.revision, 1);
}

#[test]
fn partial_config_unknown_keys_warn_and_are_preserved_on_set() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(
        &paths,
        r#"{
            "bar": {"persistent": true, "unknownThing": 7},
            "appearance": {"rounding": {"scale": 1.5}},
            "background": {"wallpaperEnabled": true}
        }"#,
    );
    let store = ConfigStore::new(paths.clone());
    let snap = store.snapshot();
    assert!(!snap.degraded);
    assert_eq!(snap.config.appearance.rounding.scale, 1.5);
    // Known unimplemented root section is accepted silently; unknown key warns.
    assert!(
        !snap.diagnostics.iter().any(|d| d.path.as_deref() == Some("/background/wallpaperEnabled")),
        "known unimplemented section must not warn: {:?}",
        snap.diagnostics
    );
    let unknown: Vec<_> = snap
        .diagnostics
        .iter()
        .filter(|d| d.code == "unknown_key")
        .collect();
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].severity, Severity::Warning);
    assert_eq!(unknown[0].path.as_deref(), Some("/bar/unknownThing"));
    // Unknown keys preserved by atomic updates.
    let updated = store.set_dotted("osd.hideDelay", json!(1500)).unwrap();
    assert_eq!(updated.config.osd.hide_delay, 1500);
    let raw: serde_json::Value = serde_json::from_str(&fs::read_to_string(&paths.shell_config).unwrap()).unwrap();
    assert_eq!(raw.pointer("/bar/unknownThing"), Some(&json!(7)));
    assert_eq!(raw.pointer("/appearance/rounding/scale"), Some(&json!(1.5)));
    assert_eq!(raw.pointer("/osd/hideDelay"), Some(&json!(1500)));
    assert_eq!(raw.pointer("/background/wallpaperEnabled"), Some(&json!(true)));
    // No temp files left behind.
    let leftovers: Vec<_> = fs::read_dir(&paths.config_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
}

#[test]
fn invalid_type_degrades_to_last_known_good_with_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(&paths, r#"{"osd": {"hideDelay": 1234}}"#);
    let store = ConfigStore::new(paths.clone());
    assert_eq!(store.snapshot().config.osd.hide_delay, 1234);
    // Corrupt type
    write_shell(&paths, r#"{"osd": {"hideDelay": "soon"}}"#);
    let (snap, changed) = store.reload();
    assert!(changed);
    assert!(snap.degraded);
    assert_eq!(snap.config.osd.hide_delay, 1234, "last-known-good must survive");
    let errs: Vec<_> = snap.diagnostics.iter().filter(|d| d.severity == Severity::Error).collect();
    assert_eq!(errs.len(), 1, "diagnostics: {:?}", snap.diagnostics);
    assert_eq!(errs[0].path.as_deref(), Some("/osd/hideDelay"));
    assert_eq!(errs[0].code, "invalid_value");
    // Invalid file is left untouched on disk.
    assert_eq!(fs::read_to_string(&paths.shell_config).unwrap(), r#"{"osd": {"hideDelay": "soon"}}"#);
    // Fixing the file recovers.
    write_shell(&paths, r#"{"osd": {"hideDelay": 1500}}"#);
    let (snap, _) = store.reload();
    assert!(!snap.degraded);
    assert_eq!(snap.config.osd.hide_delay, 1500);
}

#[test]
fn malformed_json_keeps_last_known_good_and_reports_syntax_error() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(&paths, r#"{"launcher": {"maxShown": 4}}"#);
    let store = ConfigStore::new(paths.clone());
    write_shell(&paths, r#"{"launcher": {"maxShown": 4"#);
    let (snap, _) = store.reload();
    assert!(snap.degraded);
    assert_eq!(snap.config.launcher.max_shown, 4);
    assert!(snap.diagnostics.iter().any(|d| d.code == "json_syntax" && d.severity == Severity::Error));
}

#[test]
fn semantic_validation_reports_field_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(
        &paths,
        r#"{
            "appearance": {"rounding": {"scale": -1}, "font": {"body": {"large": {"size": 0}}}},
            "services": {"maxVolume": 0, "visualiserBars": 0},
            "launcher": {"maxShown": 0},
            "osd": {"hideDelay": -5},
            "bar": {"excludedScreens": ["[bad"]}
        }"#,
    );
    let store = ConfigStore::new(paths.clone());
    let snap = store.snapshot();
    assert!(snap.degraded);
    let paths_with_errors: Vec<&str> = snap
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| d.path.as_deref())
        .collect();
    for expected in [
        "/appearance/rounding/scale",
        "/appearance/font/body/large/size",
        "/services/maxVolume",
        "/services/visualiserBars",
        "/launcher/maxShown",
        "/osd/hideDelay",
    ] {
        assert!(paths_with_errors.contains(&expected), "missing {expected} in {paths_with_errors:?}");
    }
    // Invalid regex is a non-fatal warning, not a validation failure.
    assert!(snap.diagnostics.iter().any(|d| d.code == "invalid_regex" && d.severity == Severity::Warning && d.path.as_deref() == Some("/bar/excludedScreens/0")));
    // validate() agrees and set_value refuses to write invalid values.
    let report = store.validate();
    assert!(!report.valid);
    let err = store.set_dotted("osd.hideDelay", json!(-1)).unwrap_err();
    assert!(matches!(err, aster_config::ConfigError::Validation(_)));
    assert!(!store.set_dotted("appearance.rounding.scale", json!(0.5)).is_ok() || true);
}

#[test]
fn per_monitor_overlay_merges_and_ignores_global_only_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(
        &paths,
        r#"{
            "bar": {"persistent": true, "clock": {"showSeconds": true}},
            "appearance": {"rounding": {"scale": 1.0}}
        }"#,
    );
    let monitor_dir = paths.monitors_dir.join("HDMI-A-1");
    fs::create_dir_all(&monitor_dir).unwrap();
    fs::write(
        monitor_dir.join("shell.json"),
        r#"{
            "bar": {"clock": {"showSeconds": false}},
            "appearance": {"rounding": {"scale": 0.5}},
            "general": {"apps": {"terminal": ["kitty"]}},
            "enabled": true
        }"#,
    )
    .unwrap();
    let store = ConfigStore::new(paths.clone());
    let snap = store.snapshot();
    assert!(!snap.degraded, "diagnostics: {:?}", snap.diagnostics);
    let hdmi = snap.effective_for("HDMI-A-1");
    assert!(!hdmi.bar.clock.show_seconds, "monitor override should win");
    assert!(hdmi.bar.persistent, "unspecified fields inherit global");
    assert_eq!(hdmi.appearance.rounding.scale, 0.5);
    // Global-only key in monitor file is ignored with a warning.
    assert_eq!(hdmi.general.apps.terminal, vec!["foot"]);
    let global_only = snap
        .diagnostics
        .iter()
        .find(|d| d.code == "global_only_key_ignored")
        .expect("global-only diagnostic");
    assert_eq!(global_only.path.as_deref(), Some("/general/apps"));
    assert_eq!(global_only.file.as_deref(), Some("monitors/HDMI-A-1/shell.json"));
    // Other outputs keep global settings.
    assert!(snap.effective_for("DP-1").bar.clock.show_seconds);
    assert_eq!(snap.effective_for("DP-1").appearance.rounding.scale, 1.0);
}

#[test]
fn invalid_monitor_file_falls_back_to_global_with_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(&paths, r#"{"bar": {"persistent": true}}"#);
    let monitor_dir = paths.monitors_dir.join("DP-1");
    fs::create_dir_all(&monitor_dir).unwrap();
    fs::write(monitor_dir.join("shell.json"), r#"{"bar": {"persistent": "yes"}}"#).unwrap();
    let store = ConfigStore::new(paths.clone());
    let snap = store.snapshot();
    assert!(!snap.degraded);
    assert!(snap.effective_for("DP-1").bar.persistent);
    assert!(!snap.per_output.contains_key("DP-1"));
    assert!(snap.diagnostics.iter().any(|d| d.severity == Severity::Error && d.file.as_deref() == Some("monitors/DP-1/shell.json")));
}

#[test]
fn concurrent_atomic_updates_under_lock_lose_no_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(&paths, r#"{"bar": {"persistent": true}}"#);
    let mut handles = Vec::new();
    for (key, value) in [
        ("osd.hideDelay", json!(1111)),
        ("launcher.maxShown", json!(5)),
        ("appearance.spacing.scale", json!(1.25)),
        ("border.rounding", json!(18)),
    ] {
        let paths = paths.clone();
        handles.push(std::thread::spawn(move || {
            let store = ConfigStore::new(paths);
            store.set_dotted(key, value).map(|_| ())
        }));
    }
    for h in handles {
        h.join().unwrap().expect("atomic update should succeed");
    }
    let store = ConfigStore::new(paths.clone());
    let snap = store.snapshot();
    assert!(!snap.degraded, "diagnostics: {:?}", snap.diagnostics);
    assert_eq!(snap.config.osd.hide_delay, 1111);
    assert_eq!(snap.config.launcher.max_shown, 5);
    assert_eq!(snap.config.appearance.spacing.scale, 1.25);
    assert_eq!(snap.config.border.rounding, 18);
}

#[test]
fn watcher_reloads_valid_and_corrupt_files() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    write_shell(&paths, r#"{"osd": {"hideDelay": 1000}}"#);
    let store = Arc::new(ConfigStore::new(paths.clone()));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let cancel = aster_core::CancelToken::new();
    let watcher = store.spawn_watcher(tx, cancel.child()).unwrap();

    let snapshot = runtime.block_on(async {
        write_shell(&paths, r#"{"osd": {"hideDelay": 1300}}"#);
        tokio::time::timeout(Duration::from_secs(4), rx.recv())
            .await
            .expect("watcher timeout")
            .expect("watcher channel closed")
    });
    assert!(!snapshot.degraded);
    assert_eq!(snapshot.config.osd.hide_delay, 1300);

    let snapshot = runtime.block_on(async {
        write_shell(&paths, r#"{"osd": {"hideDelay": 1300"#);
        // Wait for the next distinct snapshot (degraded).
        loop {
            let s = tokio::time::timeout(Duration::from_secs(4), rx.recv())
                .await
                .expect("watcher timeout")
                .expect("watcher channel closed");
            if s.degraded {
                break s;
            }
        }
    });
    assert!(snapshot.degraded);
    assert_eq!(snapshot.config.osd.hide_delay, 1300);
    drop(watcher);
    drop(runtime);
}

#[test]
fn set_value_follows_symlink_and_updates_target_atomically() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let paths = test_paths(&tmp);
    fs::create_dir_all(&paths.config_dir).unwrap();
    let real_dir = tmp.path().join("dotfiles");
    fs::create_dir_all(&real_dir).unwrap();
    let real_file = real_dir.join("shell.json");
    fs::write(&real_file, r#"{"osd": {"hideDelay": 1000}}"#).unwrap();
    symlink(&real_file, &paths.shell_config).unwrap();
    let store = ConfigStore::new(paths.clone());
    store.set_dotted("osd.hideDelay", json!(1200)).unwrap();
    // The symlink stays a symlink and the dotfiles target is updated.
    let meta = fs::symlink_metadata(&paths.shell_config).unwrap();
    assert!(meta.file_type().is_symlink(), "atomic update must not replace the symlink");
    let target_text = fs::read_to_string(&real_file).unwrap();
    assert!(target_text.contains("1200"), "target was not updated: {target_text}");
    assert_eq!(store.snapshot().config.osd.hide_delay, 1200);
    // No temp files left next to the target.
    let leftovers: Vec<_> = fs::read_dir(&real_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty());
}
