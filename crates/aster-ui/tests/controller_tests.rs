//! End-to-end controller tests using the real controller loop with test
//! doubles for compositor and audio, and real `.desktop` fixture files.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aster_compositor::testing::{MockCompositor, MockHandle, snapshot};
use aster_compositor::{CompositorEvent, CompositorSession};
use aster_config::{ConfigPaths, ConfigStore};
use aster_core::ipc::{ErrorCode, IpcError, PROTOCOL_VERSION};
use aster_core::{
    AudioSink, AudioState, CancelToken, DomainState, Health, HealthState, LauncherState, OutputId,
    Panel, now_ms,
};
use aster_services::desktop::DesktopIndex;
use aster_services::testing::MockAudioHandle;
use aster_ui::controller::{BroadcastEvent, Controller, ControllerDeps, ControllerMsg, UiIntent};
use aster_ui::theme::SchemeState;
use aster_ui::view::ShellView;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

struct Harness {
    tmp: tempfile::TempDir,
    paths: ConfigPaths,
    comp_tx: mpsc::Sender<CompositorEvent>,
    comp: MockHandle,
    audio_tx: mpsc::Sender<AudioState>,
    audio: MockAudioHandle,
    cmd_tx: mpsc::Sender<ControllerMsg>,
    intent_tx: mpsc::Sender<UiIntent>,
    view_rx: watch::Receiver<Arc<ShellView>>,
    events_rx: broadcast::Receiver<BroadcastEvent>,
    cancel: CancelToken,
    marker_path: PathBuf,
    _watcher: aster_config::ConfigWatcher,
}

impl Harness {
    async fn start(config_json: Option<&str>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let paths = ConfigPaths::from_roots(
            tmp.path().join("config"),
            tmp.path().join("state"),
            tmp.path().join("cache"),
            tmp.path().join("run"),
        );
        fs::create_dir_all(&paths.config_dir).unwrap();
        if let Some(cfg) = config_json {
            fs::write(&paths.shell_config, cfg).unwrap();
        }

        // Fixture desktop entries + executable script; discovery itself is the
        // production XDG parser.
        let data_home = tmp.path().join("data");
        let apps_dir = data_home.join("applications");
        fs::create_dir_all(&apps_dir).unwrap();
        let marker_path = tmp.path().join("launched.txt");
        let script = tmp.path().join("launch.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n",
                marker_path.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        for (id, name, comment, arg) in [
            ("files.desktop", "Files", "File manager", "files"),
            ("firefox.desktop", "Firefox", "Web Browser", "firefox"),
            ("foot.desktop", "Foot", "Terminal emulator", "foot"),
        ] {
            fs::write(
                apps_dir.join(id),
                format!(
                    "[Desktop Entry]\nType=Application\nName={name}\nComment={comment}\nExec={} {arg} %U\nIcon=application-x-executable\n",
                    script.display()
                ),
            )
            .unwrap();
        }
        let (desktop, warnings) = DesktopIndex::discover_in(Some(&data_home), &[], None);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(desktop.len(), 3);

        let store = Arc::new(ConfigStore::new(paths.clone()));
        let snapshot = store.snapshot();
        let scheme = SchemeState::default();

        let (comp_tx, comp_rx) = mpsc::channel(64);
        let (audio_tx, audio_rx) = mpsc::channel(64);
        let (config_tx, config_rx) = mpsc::channel(16);
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (intent_tx, intent_rx) = mpsc::channel(64);
        let cancel = CancelToken::new();

        let (mock, comp) = MockCompositor::hyprland_like();
        let mock: Arc<dyn CompositorSession> = Arc::new(mock);
        let (mock_audio, audio) = aster_services::testing::MockAudioControl::new(true);
        let mock_audio: Arc<dyn aster_services::AudioControl> = Arc::new(mock_audio);

        let initial_view = ShellView::build(
            Some(mock.kind()),
            Some(mock.capabilities()),
            DomainState::new(Some(mock.kind())),
            &snapshot,
            &scheme,
            Health::starting(0),
            desktop.len(),
            &paths.socket_path.to_string_lossy(),
        );
        let (view_tx, view_rx) = watch::channel(Arc::new(initial_view));
        let (events_tx, events_rx) = broadcast::channel(64);

        let controller = Controller::new(ControllerDeps {
            session: Arc::clone(&mock),
            audio: mock_audio,
            config_store: Arc::clone(&store),
            config_snapshot: snapshot,
            scheme,
            desktop,
            socket_path: paths.socket_path.clone(),
            view_tx,
            events_tx,
        });
        let watcher = store.spawn_watcher(config_tx, cancel.child()).unwrap();
        tokio::spawn(controller.run(
            comp_rx,
            audio_rx,
            config_rx,
            cmd_rx,
            intent_rx,
            cancel.child(),
        ));

        Self {
            tmp,
            paths,
            comp_tx,
            comp,
            audio_tx,
            audio,
            cmd_tx,
            intent_tx,
            view_rx,
            events_rx,
            cancel,
            marker_path,
            _watcher: watcher,
        }
    }

    async fn send_snapshot(&self, snapshot: aster_core::CompositorSnapshot) {
        self.comp_tx
            .send(CompositorEvent::State(snapshot))
            .await
            .unwrap();
    }

    async fn send_audio(&self, state: AudioState) {
        self.audio_tx.send(state).await.unwrap();
    }

    async fn ipc(&self, method: &str, params: Value) -> Result<Value, IpcError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ControllerMsg::Ipc {
                method: method.into(),
                params,
                reply: reply_tx,
            })
            .await
            .unwrap();
        reply_rx.await.unwrap()
    }

    async fn wait_view<F>(&mut self, desc: &str, pred: F) -> Arc<ShellView>
    where
        F: Fn(&ShellView) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            {
                let view = self.view_rx.borrow_and_update().clone();
                if pred(&view) {
                    return view;
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                panic!("timed out waiting for {desc}");
            }
            match tokio::time::timeout(remaining, self.view_rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => panic!("view channel closed while waiting for {desc}"),
                Err(_) => panic!("timed out waiting for {desc}"),
            }
        }
    }

}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn audio_state(healthy: bool, volume: f64, muted: bool) -> AudioState {
    let now = now_ms();
    AudioState {
        health: if healthy {
            Health::available(now)
        } else {
            Health::unavailable("mock_audio_unavailable", "mock audio unavailable", now)
        },
        sink: healthy.then(|| AudioSink {
            name: "mock_sink".into(),
            description: "Mock Speakers".into(),
        }),
        volume,
        muted,
    }
}

#[tokio::test]
async fn multi_output_snapshot_and_panel_toggle_via_ipc() {
    let mut h = Harness::start(None).await;
    h.send_snapshot(snapshot::dual_output()).await;
    let view = h
        .wait_view("dual output snapshot", |v| v.domain.outputs.len() == 2)
        .await;
    assert_eq!(view.domain.focused_output.as_deref(), Some("HDMI-A-1"));
    assert_eq!(view.domain.focused_window.as_deref(), Some("0x2"));
    assert_eq!(view.domain.workspaces.len(), 3);
    assert_eq!(view.domain.windows.len(), 2);
    // Workspaces are normalised per output.
    let edp: Vec<String> = view
        .domain
        .workspaces_for_output(&OutputId::new("eDP-1"))
        .iter()
        .map(|w| w.name.clone())
        .collect();
    assert_eq!(edp, vec!["1", "2"]);

    // Open on focused output via IPC.
    let result = h
        .ipc("shell.panel.toggle", json!({"panel": "launcher"}))
        .await
        .unwrap();
    assert_eq!(result["panel"], "launcher");
    assert_eq!(result["output"], "HDMI-A-1");
    let view = h
        .wait_view("panel open", |v| v.domain.panel == Panel::Launcher)
        .await;
    assert_eq!(view.domain.panel_output.as_deref(), Some("HDMI-A-1"));
    assert_eq!(view.domain.launcher.query, "");
    let names: Vec<&str> = view.domain.launcher.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["Files", "Firefox", "Foot"]);
    assert_eq!(view.domain.launcher.selected, 0);

    let state = h.ipc("state.get", json!({})).await.unwrap();
    assert_eq!(state["panel"], "launcher");
    assert_eq!(state["panel_output"], "HDMI-A-1");
    assert_eq!(state["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(state["launcher"]["query"], "");
    assert_eq!(state["launcher"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(state["compositor"], "hyprland");

    // Toggle again closes and resets launcher state.
    let result = h
        .ipc("shell.panel.toggle", json!({"panel": "launcher"}))
        .await
        .unwrap();
    assert_eq!(result["panel"], "none");
    let view = h
        .wait_view("panel closed", |v| v.domain.panel == Panel::None)
        .await;
    assert_eq!(view.domain.panel_output, None);
    assert_eq!(view.domain.launcher, LauncherState::default());

    // Explicit output routing
    let result = h
        .ipc(
            "shell.panel.open",
            json!({"panel": "launcher", "output": "eDP-1"}),
        )
        .await
        .unwrap();
    assert_eq!(result["output"], "eDP-1");
    h.ipc("shell.panel.close", json!({})).await.unwrap();
    h.wait_view("panel closed", |v| v.domain.panel == Panel::None).await;

    // Typed errors
    let err = h
        .ipc("shell.panel.open", json!({"panel": "launcher", "output": "NOPE-1"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    let err = h
        .ipc("shell.panel.toggle", json!({"panel": "dashboard"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedCapability);
    let err = h.ipc("no.such.method", json!({})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::UnknownMethod);
    let err = h.ipc("config.reload", json!({"extra": 1})).await;
    assert!(err.is_ok(), "config.reload ignores unknown params");
}

#[tokio::test]
async fn launcher_keyboard_query_moves_and_activation() {
    let mut h = Harness::start(None).await;
    h.send_snapshot(snapshot::single_output()).await;
    h.wait_view("snapshot", |v| v.domain.outputs.len() == 1).await;
    h.ipc("shell.panel.open", json!({"panel": "launcher"}))
        .await
        .unwrap();
    h.wait_view("launcher open", |v| v.domain.panel == Panel::Launcher && v.domain.launcher.items.len() == 3)
        .await;

    // Query change comes from the GtkEntry change handler in production.
    h.intent_tx
        .send(UiIntent::LauncherQueryChanged("fi".into()))
        .await
        .unwrap();
    let view = h
        .wait_view("filtered", |v| v.domain.launcher.query == "fi")
        .await;
    let names: Vec<&str> = view.domain.launcher.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["Files", "Firefox"]);
    assert_eq!(view.domain.launcher.selected, 0);

    // Down selects Firefox, Up wraps back.
    h.intent_tx.send(UiIntent::LauncherMove(1)).await.unwrap();
    h.wait_view("selected 1", |v| v.domain.launcher.selected == 1).await;
    h.intent_tx.send(UiIntent::LauncherMove(-1)).await.unwrap();
    h.wait_view("selected 0", |v| v.domain.launcher.selected == 0).await;
    h.intent_tx.send(UiIntent::LauncherMove(-1)).await.unwrap();
    h.wait_view("wrapped", |v| v.domain.launcher.selected == 1).await;
    h.intent_tx.send(UiIntent::LauncherMove(1)).await.unwrap();
    h.wait_view("wrapped back", |v| v.domain.launcher.selected == 0).await;
    // Enter activates the current selection: launch Script "files".
    h.intent_tx.send(UiIntent::LauncherActivateCurrent).await.unwrap();
    h.wait_view("panel closed after launch", |v| v.domain.panel == Panel::None)
        .await;
    wait_for_file(&h.marker_path, "files").await;

    // Reopen, type a query matching Firefox only, activate by click index.
    h.ipc("shell.panel.toggle", json!({"panel": "launcher"}))
        .await
        .unwrap();
    h.wait_view("launcher reopen", |v| v.domain.panel == Panel::Launcher).await;
    h.intent_tx
        .send(UiIntent::LauncherQueryChanged("fire".into()))
        .await
        .unwrap();
    let view = h
        .wait_view("fire query", |v| v.domain.launcher.query == "fire" && v.domain.launcher.items.len() == 1)
        .await;
    assert_eq!(view.domain.launcher.items[0].name, "Firefox");
    h.intent_tx.send(UiIntent::LauncherActivate(0)).await.unwrap();
    h.wait_view("closed after firefox", |v| v.domain.panel == Panel::None).await;
    wait_for_file(&h.marker_path, "firefox").await;

    // Escape/close intent resets launcher.
    h.intent_tx
        .send(UiIntent::PanelToggleLauncher { output: Some(OutputId::new("eDP-1")) })
        .await
        .unwrap();
    h.wait_view("launcher open via ui", |v| v.domain.panel == Panel::Launcher).await;
    h.intent_tx.send(UiIntent::LauncherQueryChanged("zzz".into())).await.unwrap();
    let view = h
        .wait_view("no results", |v| v.domain.launcher.query == "zzz" && v.domain.launcher.items.is_empty())
        .await;
    assert_eq!(view.domain.launcher.items.len(), 0);
    h.intent_tx.send(UiIntent::PanelClose).await.unwrap();
    let view = h.wait_view("closed by escape", |v| v.domain.panel == Panel::None).await;
    assert_eq!(view.domain.launcher.query, "");
}

async fn wait_for_file(path: &Path, expected: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if text == expected {
                return;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {expected} in {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn repeated_launcher_toggles_are_clean_and_broadcast_events() {
    let mut h = Harness::start(None).await;
    let mut events = h.events_rx.resubscribe();
    h.send_snapshot(snapshot::single_output()).await;
    h.wait_view("snapshot", |v| v.domain.outputs.len() == 1).await;
    let mut last_rev = h.view_rx.borrow().domain_revision;
    for i in 0..20 {
        let result = h
            .ipc("shell.panel.toggle", json!({"panel": "launcher"}))
            .await
            .unwrap();
        let expected = if i % 2 == 0 { "launcher" } else { "none" };
        assert_eq!(result["panel"], expected, "iteration {i}");
        let view = h
            .wait_view("toggle state", |v| v.domain.panel.as_str() == expected)
            .await;
        assert!(view.domain_revision > last_rev, "revision must advance");
        last_rev = view.domain_revision;
        if expected == "launcher" {
            assert_eq!(view.domain.launcher.items.len(), 3);
        } else {
            assert_eq!(view.domain.launcher.items.len(), 0);
            assert_eq!(view.domain.panel_output, None);
        }
    }
    // Event subscription stream saw state.changed messages.
    let mut saw_state = false;
    while let Ok(ev) = events.try_recv() {
        if ev.event == "state.changed" {
            saw_state = true;
        }
    }
    assert!(saw_state, "expected at least one state.changed broadcast");
    // Helpers report open state without mutating.
    let open = h.ipc("shell.panel.toggle", json!({"panel": "launcher"})).await.unwrap();
    assert_eq!(open["panel"], "launcher");
    let state = h.ipc("state.get", json!({})).await.unwrap();
    assert_eq!(state["panel"], "launcher");
    assert_eq!(state["launcher"]["items"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn audio_state_events_drive_osd_and_volume_controls() {
    let mut h = Harness::start(Some(r#"{"osd": {"hideDelay": 120}}"#)).await;
    h.send_snapshot(snapshot::single_output()).await;
    h.wait_view("outputs", |v| v.domain.outputs.len() == 1).await;

    // First healthy state must NOT show the OSD.
    h.send_audio(audio_state(true, 0.5, false)).await;
    let view = h
        .wait_view("audio available", |v| v.domain.audio.health.state == HealthState::Available)
        .await;
    assert!(!view.domain.osd.visible, "startup snapshot must not show OSD");

    // A real volume change shows the OSD on the focused output.
    h.send_audio(audio_state(true, 0.7, false)).await;
    let view = h.wait_view("osd shown", |v| v.domain.osd.visible).await;
    assert_eq!(view.domain.osd.output.as_deref(), Some("eDP-1"));
    assert_eq!(view.domain.osd.volume, 0.7);
    let seq = view.domain.osd.seq;
    assert!(seq >= 1);
    // Expires after hideDelay.
    let view = h
        .wait_view("osd hidden by deadline", |v| !v.domain.osd.visible)
        .await;
    assert_eq!(view.domain.osd.seq, seq);

    // Mute change also shows OSD.
    h.send_audio(audio_state(true, 0.7, true)).await;
    let view = h.wait_view("osd muted", |v| v.domain.osd.visible && v.domain.osd.muted).await;
    assert!(view.domain.osd.seq > seq);
    h.wait_view("osd hidden again", |v| !v.domain.osd.visible).await;

    // Service becomes unavailable: explicit health, OSD hidden, controls error.
    h.send_audio(audio_state(false, 0.7, true)).await;
    let view = h
        .wait_view("audio unavailable", |v| v.domain.audio.health.state == HealthState::Unavailable)
        .await;
    assert!(!view.domain.osd.visible);
    let err = h.ipc("audio.set_volume", json!({"volume": 0.3})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ServiceUnavailable);
    let err = h.ipc("audio.toggle_mute", json!({})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ServiceUnavailable);

    // Recovery without a value change must stay quiet (no fake OSD).
    h.send_audio(audio_state(true, 0.7, true)).await;
    let view = h
        .wait_view("audio recovered", |v| v.domain.audio.health.state == HealthState::Available)
        .await;
    assert!(!view.domain.osd.visible);

    // Tone control through real controller path -> mock backend commands.
    let result = h.ipc("audio.set_volume", json!({"volume": 0.42})).await.unwrap();
    assert_eq!(result["accepted"], true);
    assert_eq!(h.audio.calls(), vec![aster_services::testing::MockAudioCall::SetVolume(0.42)]);
    let err = h.ipc("audio.set_volume", json!({"volume": 99.0})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    let err = h.ipc("audio.set_volume", json!({"volume": "loud"})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    h.ipc("audio.toggle_mute", json!({})).await.unwrap();
    assert_eq!(
        h.audio.calls().last(),
        Some(&aster_services::testing::MockAudioCall::SetMuted(false))
    );
    h.ipc("audio.set_muted", json!({"muted": true})).await.unwrap();
    assert_eq!(
        h.audio.calls().last(),
        Some(&aster_services::testing::MockAudioCall::SetMuted(true))
    );
}

#[tokio::test]
async fn compositor_health_resync_and_output_removal_close_panel() {
    let mut h = Harness::start(None).await;
    h.send_snapshot(snapshot::dual_output()).await;
    h.wait_view("dual outputs", |v| v.domain.outputs.len() == 2).await;

    // Open launcher on the secondary output.
    h.ipc("shell.panel.open", json!({"panel": "launcher", "output": "HDMI-A-1"}))
        .await
        .unwrap();
    h.wait_view("open on secondary", |v| {
        v.domain.panel == Panel::Launcher && v.domain.panel_output.as_deref() == Some("HDMI-A-1")
    })
    .await;

    // Stream loss keeps last snapshot but reports Degraded.
    let degraded = Health::degraded("compositor_stream_disconnected", "event stream closed", now_ms())
        .with_retry_at(Some(now_ms() + 250));
    h.comp_tx.send(CompositorEvent::Health(degraded)).await.unwrap();
    let view = h
        .wait_view("compositor degraded", |v| v.domain.compositor_health.state == HealthState::Degraded)
        .await;
    assert_eq!(view.domain.outputs.len(), 2, "cached snapshot stays visible while degraded");
    assert_eq!(view.domain.panel, Panel::Launcher);

    // Resync after reconnect: adapters report Available then Resync.
    h.comp_tx
        .send(CompositorEvent::Health(Health::available(now_ms())))
        .await
        .unwrap();
    let mut smaller = snapshot::single_output();
    smaller.focused_output = Some(OutputId::new("eDP-1"));
    h.comp_tx.send(CompositorEvent::Resync(smaller)).await.unwrap();
    let view = h
        .wait_view("resynced", |v| v.domain.outputs.len() == 1 && v.domain.compositor_health.state == HealthState::Available)
        .await;
    assert_eq!(view.domain.panel, Panel::None);
    assert_eq!(view.domain.panel_output, None);
    assert_eq!(view.domain.focused_output.as_deref(), Some("eDP-1"));

    // Capabilities available and stable.
    let caps = h.ipc("compositor.capabilities", json!({})).await.unwrap();
    assert_eq!(caps["kind"], "hyprland");
    assert_eq!(caps["surface_topology"], "fullscreen_overlay");
    assert_eq!(caps["layer_blur"]["type"], "alpha_cutoff");
    assert_eq!(caps["special_workspaces"]["support"], "native");
}

#[tokio::test]
async fn live_config_reload_updates_behaviour_and_keeps_last_known_good() {
    let mut h = Harness::start(Some(r#"{"osd": {"hideDelay": 100}}"#)).await;
    h.send_snapshot(snapshot::single_output()).await;
    h.wait_view("snapshot", |v| v.domain.outputs.len() == 1).await;
    let initial_revision = h.view_rx.borrow().config_revision;

    // Watcher-driven reload: disable the launcher and shorten OSD.
    fs::write(
        &h.paths.shell_config,
        r#"{"osd": {"hideDelay": 60}, "launcher": {"enabled": false}}"#,
    )
    .unwrap();
    let view = h
        .wait_view("config reloaded", |v| {
            v.config_revision > initial_revision && !v.config.launcher.enabled
        })
        .await;
    assert!(!view.config_degraded);
    // Disabled launcher reports a typed capability error.
    let err = h
        .ipc("shell.panel.toggle", json!({"panel": "launcher"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedCapability);
    assert!(err.message.contains("disabled"));
    assert!(h.view_rx.borrow().domain.panel == Panel::None);

    // Corrupt file: degraded=true and last-known-good still served.
    let good_revision = h.view_rx.borrow().config_revision;
    fs::write(&h.paths.shell_config, r#"{"launcher": {"enabled": "#).unwrap();
    let view = h
        .wait_view("config degraded", |v| v.config_degraded)
        .await;
    assert_eq!(view.config_revision, good_revision, "revision unchanged on invalid files");
    assert!(!view.config.launcher.enabled, "last-known-good snapshot retained");
    assert!(view.config_diagnostics.iter().any(|d| d.code == "json_syntax"));

    // Fix with a valid config that re-enables the launcher.
    fs::write(
        &h.paths.shell_config,
        r#"{"osd": {"hideDelay": 60}, "launcher": {"enabled": true, "maxShown": 2}}"#,
    )
    .unwrap();
    let view = h
        .wait_view("config recovered", |v| {
            !v.config_degraded && v.config.launcher.enabled && v.config.launcher.max_shown == 2
        })
        .await;
    assert!(view.config_revision > good_revision);
    h.ipc("shell.panel.toggle", json!({"panel": "launcher"}))
        .await
        .unwrap();
    let view = h
        .wait_view("launcher reopened", |v| v.domain.panel == Panel::Launcher)
        .await;
    assert_eq!(view.config.launcher.max_shown, 2);

    // Explicit reload is also supported (idempotent when files unchanged).
    let before = h.view_rx.borrow().config_revision;
    let result = h.ipc("config.reload", json!({})).await.unwrap();
    assert_eq!(result["revision"], before);
    assert_eq!(result["changed"], false);
}

#[tokio::test]
async fn config_disable_output_and_osd_while_open() {
    let mut h = Harness::start(Some(r#"{"osd": {"hideDelay": 500}}"#)).await;
    h.send_snapshot(snapshot::single_output()).await;
    h.wait_view("snapshot", |v| v.domain.outputs.len() == 1).await;
    h.ipc("shell.panel.open", json!({"panel": "launcher"})).await.unwrap();
    h.wait_view("launcher open", |v| v.domain.panel == Panel::Launcher).await;
    h.send_audio(audio_state(true, 0.3, false)).await;
    h.wait_view("audio", |v| v.domain.audio.health.state == HealthState::Available).await;
    h.send_audio(audio_state(true, 0.6, false)).await;
    h.wait_view("osd visible", |v| v.domain.osd.visible).await;

    // Per-monitor config disables the output; watcher reload closes the panel
    // and hides the OSD.
    let monitor_dir = h.paths.monitors_dir.join("eDP-1");
    fs::create_dir_all(&monitor_dir).unwrap();
    fs::write(monitor_dir.join("shell.json"), r#"{"enabled": false}"#).unwrap();
    let view = h
        .wait_view("output disabled", |v| {
            !v.domain.panel.eq(&Panel::Launcher) && !v.domain.osd.visible && v.config_revision > 1
        })
        .await;
    assert_eq!(view.domain.panel, Panel::None);
    assert!(!view.per_output.get("eDP-1").map(|c| c.enabled).unwrap_or(true));
    let err = h.ipc("shell.panel.open", json!({"panel": "launcher"})).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedCapability);
    // state.get still reports effective health/config for diagnostics.
    let cfg = h.ipc("config.get", json!({})).await.unwrap();
    assert_eq!(cfg["effective"]["eDP-1"]["enabled"], false);
    assert_eq!(cfg["effective"]["eDP-1"]["osd"]["hideDelay"], 500);
    let health = h.ipc("doctor.run", json!({})).await.unwrap();
    assert_eq!(health["protocol_version"], PROTOCOL_VERSION);
    assert_eq!(health["compositor_kind"], "hyprland");
    assert_eq!(health["desktop_entry_count"], 3);
    assert_eq!(health["launcher_source"]["state"], "available");
    let _ = h.comp.is_started();
    let _ = &h.tmp;
}
