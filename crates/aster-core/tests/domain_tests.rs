use aster_core::ipc::{ErrorCode, IpcError, PROTOCOL_VERSION, Request, RequestId, Response};
use aster_core::tokens::{CubicBezier, Palette, Rgba, ScaleTokens, TypographyTokens, pt_to_px};
use aster_core::*;
use std::collections::BTreeMap;

fn output(name: &str, x: i32, w: i32, focused: bool) -> Output {
    Output {
        id: OutputId::new(name),
        name: name.into(),
        description: format!("{name} desc"),
        rect: LogicalRect::new(x, 0, w, 1080),
        scale: 1.0,
        transform: Transform::Normal,
        refresh_mhz: Some(60000),
        focused,
    }
}

fn ws(name: &str, output: &str, idx: i32, active: bool) -> Workspace {
    Workspace {
        id: WorkspaceId::new(name),
        name: name.into(),
        output: Some(OutputId::new(output)),
        active,
        focused: active,
        urgent: false,
        occupied: false,
        special: false,
        index: Some(idx),
    }
}

fn window(id: &str, ws: &str, output: &str, fullscreen: bool) -> Window {
    Window {
        id: WindowId::new(id),
        title: format!("Window {id}"),
        app_id: "app".into(),
        workspace: Some(WorkspaceId::new(ws)),
        output: Some(OutputId::new(output)),
        focused: false,
        floating: false,
        fullscreen,
    }
}

fn snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        outputs: vec![output("eDP-1", 0, 1920, true), output("HDMI-A-1", 1920, 2560, false)],
        workspaces: vec![
            ws("2", "eDP-1", 2, true),
            ws("1", "eDP-1", 1, false),
            ws("10", "HDMI-A-1", 10, true),
            ws("3", "HDMI-A-1", 3, false),
        ],
        windows: vec![
            window("0x1", "2", "eDP-1", false),
            window("0x2", "10", "HDMI-A-1", true),
        ],
        focused_window: Some(WindowId::new("0x2")),
        focused_output: Some(OutputId::new("HDMI-A-1")),
    }
}

#[test]
fn compositor_snapshot_replaces_domain_and_orders_workspaces() {
    let mut state = DomainState::new(Some(CompositorKind::Hyprland));
    assert!(state.apply(DomainEvent::CompositorSnapshot(snapshot())));
    let rev = state.revision;
    assert_eq!(rev, 1);
    // Same snapshot does not bump revision.
    assert!(!state.apply(DomainEvent::CompositorSnapshot(snapshot())));
    assert_eq!(state.revision, rev);
    assert_eq!(state.focused_output.as_deref(), Some("HDMI-A-1"));
    assert_eq!(state.focused_window.as_deref(), Some("0x2"));
    let edp: Vec<&str> = state
        .workspaces_for_output(&OutputId::new("eDP-1"))
        .iter()
        .map(|w| w.name.as_str())
        .collect();
    assert_eq!(edp, vec!["1", "2"]);
    let hdmi: Vec<&str> = state
        .workspaces_for_output(&OutputId::new("HDMI-A-1"))
        .iter()
        .map(|w| w.name.as_str())
        .collect();
    assert_eq!(hdmi, vec!["3", "10"]);
    assert!(state.output_has_fullscreen(&OutputId::new("HDMI-A-1")));
    assert!(!state.output_has_fullscreen(&OutputId::new("eDP-1")));
    assert_eq!(state.active_workspace_for_output(&OutputId::new("eDP-1")).unwrap().name, "2");
}

#[test]
fn focused_output_falls_back_when_missing_or_removed() {
    let mut state = DomainState::new(Some(CompositorKind::Niri));
    let mut snap = snapshot();
    snap.focused_output = Some(OutputId::new("does-not-exist"));
    snap.workspaces.iter_mut().for_each(|w| w.focused = false);
    assert!(state.apply(DomainEvent::CompositorSnapshot(snap)));
    // With no focused workspace either, the fallback is deterministic: first
    // valid output by OutputId order.
    assert_eq!(state.focused_output.as_deref(), Some("HDMI-A-1"));
}

#[test]
fn panel_toggle_open_close_and_output_routing() {
    let mut state = DomainState::new(Some(CompositorKind::Hyprland));
    state.apply(DomainEvent::CompositorSnapshot(snapshot()));
    // Open on the focused output.
    assert!(state.apply(DomainEvent::PanelToggle {
        panel: Panel::Launcher,
        output: None,
    }));
    assert_eq!(state.panel, Panel::Launcher);
    assert_eq!(state.panel_output.as_deref(), Some("HDMI-A-1"));
    // Populate launcher then toggle again on same output -> close + reset.
    state.apply(DomainEvent::LauncherQuery {
        query: "fi".into(),
        items: vec![LauncherItem {
            id: "firefox.desktop".into(),
            name: "Firefox".into(),
            comment: "Web".into(),
            icon: None,
            favourite: false,
        }],
    });
    assert!(state.apply(DomainEvent::PanelToggle {
        panel: Panel::Launcher,
        output: Some(OutputId::new("HDMI-A-1")),
    }));
    assert_eq!(state.panel, Panel::None);
    assert_eq!(state.panel_output, None);
    assert!(state.launcher.items.is_empty());
    // Open on an explicit other output, then toggle targeting another output
    // switches the panel instead of closing it.
    assert!(state.apply(DomainEvent::PanelSet {
        panel: Panel::Launcher,
        output: Some(OutputId::new("eDP-1")),
    }));
    assert_eq!(state.panel_output.as_deref(), Some("eDP-1"));
    assert!(state.apply(DomainEvent::PanelToggle {
        panel: Panel::Launcher,
        output: Some(OutputId::new("HDMI-A-1")),
    }));
    assert_eq!(state.panel, Panel::Launcher);
    assert_eq!(state.panel_output.as_deref(), Some("HDMI-A-1"));
}

#[test]
fn removing_panel_output_closes_panel_without_leaving_state() {
    let mut state = DomainState::new(Some(CompositorKind::Hyprland));
    state.apply(DomainEvent::CompositorSnapshot(snapshot()));
    state.apply(DomainEvent::PanelSet {
        panel: Panel::Launcher,
        output: Some(OutputId::new("HDMI-A-1")),
    });
    state.apply(DomainEvent::LauncherQuery {
        query: "steam".into(),
        items: vec![],
    });
    // Hot-unplug HDMI-A-1: only eDP-1 remains.
    let mut smaller = snapshot();
    smaller.outputs.retain(|o| o.name == "eDP-1");
    smaller.workspaces.retain(|w| w.output.as_deref() == Some("eDP-1"));
    smaller.windows.retain(|w| w.output.as_deref() == Some("eDP-1"));
    smaller.focused_output = Some(OutputId::new("eDP-1"));
    smaller.focused_window = None;
    state.apply(DomainEvent::CompositorSnapshot(smaller));
    assert_eq!(state.panel, Panel::None);
    assert_eq!(state.panel_output, None);
    assert_eq!(state.launcher, LauncherState::default());
    assert_eq!(state.focused_output.as_deref(), Some("eDP-1"));
    // Opening when no outputs exist is rejected without state change.
    let mut empty = DomainState::new(Some(CompositorKind::Hyprland));
    assert!(!empty.apply(DomainEvent::PanelSet {
        panel: Panel::Launcher,
        output: None,
    }));
    assert_eq!(empty.panel, Panel::None);
    assert!(!empty.apply(DomainEvent::PanelToggle {
        panel: Panel::Launcher,
        output: None,
    }));
}

#[test]
fn launcher_selection_wraps_and_resets() {
    let items: Vec<LauncherItem> = ["a", "b", "c"]
        .iter()
        .map(|id| LauncherItem {
            id: id.to_string(),
            name: id.to_uppercase(),
            comment: String::new(),
            icon: None,
            favourite: false,
        })
        .collect();
    let mut state = DomainState::new(None);
    state.apply(DomainEvent::LauncherQuery {
        query: "x".into(),
        items: items.clone(),
    });
    assert_eq!(state.launcher.selected, 0);
    state.apply(DomainEvent::LauncherMove(1));
    assert_eq!(state.launcher.selected, 1);
    state.apply(DomainEvent::LauncherMove(-2));
    assert_eq!(state.launcher.selected, 2, "negative movement wraps");
    state.apply(DomainEvent::LauncherMove(1));
    assert_eq!(state.launcher.selected, 0, "forward movement wraps");
    state.apply(DomainEvent::LauncherNotice(Some("boom".into())));
    assert_eq!(state.launcher.notice.as_deref(), Some("boom"));
    state.apply(DomainEvent::LauncherQuery {
        query: String::new(),
        items: vec![],
    });
    assert_eq!(state.launcher.notice, None);
    assert_eq!(state.launcher.selected, 0);
    assert!(!state.apply(DomainEvent::LauncherMove(1)), "empty list does not change selection");
}

#[test]
fn osd_visibility_uses_generation_seq_and_audio_snapshot() {
    let mut state = DomainState::new(Some(CompositorKind::Hyprland));
    state.apply(DomainEvent::CompositorSnapshot(snapshot()));
    state.apply(DomainEvent::AudioState(AudioState {
        health: Health::available(1),
        sink: Some(AudioSink {
            name: "sink".into(),
            description: "Speakers".into(),
        }),
        volume: 0.35,
        muted: false,
    }));
    assert!(state.apply(DomainEvent::OsdShow { output: None }));
    assert!(state.osd.visible);
    assert_eq!(state.osd.seq, 1);
    assert_eq!(state.osd.volume, 0.35);
    assert_eq!(state.osd.output.as_deref(), Some("HDMI-A-1"));
    // Stale expiry ignored.
    assert!(!state.apply(DomainEvent::OsdExpire { seq: 0 }));
    assert!(state.osd.visible);
    // New volume event bumps seq and copies fresh values.
    state.apply(DomainEvent::AudioState(AudioState {
        health: Health::available(2),
        sink: None,
        volume: 0.8,
        muted: true,
    }));
    state.apply(DomainEvent::OsdShow { output: Some(OutputId::new("eDP-1")) });
    assert_eq!(state.osd.seq, 2);
    assert_eq!(state.osd.output.as_deref(), Some("eDP-1"));
    assert!(state.osd.muted);
    assert!(!state.apply(DomainEvent::OsdExpire { seq: 1 }));
    assert!(state.apply(DomainEvent::OsdExpire { seq: 2 }));
    assert!(!state.osd.visible);
    // Removing the OSD's output hides it.
    state.apply(DomainEvent::OsdShow { output: Some(OutputId::new("HDMI-A-1")) });
    let mut smaller = snapshot();
    smaller.outputs.retain(|o| o.name == "eDP-1");
    smaller.focused_output = Some(OutputId::new("eDP-1"));
    state.apply(DomainEvent::CompositorSnapshot(smaller));
    assert!(!state.osd.visible);
}

#[test]
fn incompatible_health_and_audio_states_are_explicit() {
    let health = Health::unavailable("pulse_unavailable", "no server", 42);
    assert_eq!(health.state, HealthState::Unavailable);
    let degraded = Health::degraded("stream_lost", "socket closed", 43).with_retry_at(Some(500));
    assert_eq!(degraded.state, HealthState::Degraded);
    assert_eq!(degraded.retry_at_ms, Some(500));
    let audio = AudioState::unavailable("pulse_unavailable", "no server", 44);
    assert_eq!(audio.health.state, HealthState::Unavailable);
    assert!(audio.sink.is_none());
    assert!(!audio.health.is_healthy());
}

#[test]
fn default_palette_and_scheme_override() {
    let palette = Palette::default();
    assert_eq!(palette.primary, Rgba::rgb(0xc2, 0xc1, 0xff));
    assert_eq!(palette.surface, Rgba::rgb(0x13, 0x13, 0x17));
    assert_eq!(palette.surface_container, Rgba::rgb(0x20, 0x1f, 0x23));
    assert_eq!(palette.tertiary, Rgba::rgb(0xf5, 0xb2, 0xe0));
    let mut overridden = palette.clone();
    let mut colours = BTreeMap::new();
    colours.insert("primary".to_string(), "cfc88b".to_string());
    colours.insert("surfaceContainer".to_string(), "#1b1a10".to_string());
    colours.insert("mauve".to_string(), "ffad7f".to_string());
    colours.insert("bad".to_string(), "zzzzzz".to_string());
    assert_eq!(overridden.apply_scheme_colours(&colours), 2);
    assert_eq!(overridden.primary, Rgba::rgb(0xcf, 0xc8, 0x8b));
    assert_eq!(overridden.surface_container, Rgba::rgb(0x1b, 0x1a, 0x10));
    assert_eq!(Rgba::from_hex("#010203"), Some(Rgba::rgb(1, 2, 3)));
    assert_eq!(Rgba::rgb(0x12, 0x34, 0x56).to_hex(), "123456");
}

#[test]
fn motion_curves_and_token_scaling() {
    let decel = CubicBezier::new(0.05, 0.7, 0.1, 1.0);
    assert_eq!(decel.eval(0.0), 0.0);
    assert_eq!(decel.eval(1.0), 1.0);
    let mid = decel.eval(0.5);
    assert!(mid > 0.7 && mid < 1.0, "emphasized decel midpoint was {mid}");
    assert!(decel.eval(0.6) >= mid);
    let standard = CubicBezier::new(0.2, 0.0, 0.0, 1.0);
    assert!(standard.eval(0.5) > 0.5);
    let scaled = ScaleTokens::BASE.scaled(0.5);
    assert_eq!(scaled.small, 4.0);
    assert_eq!(scaled.large, 8.0);
    let rounded = ScaleTokens::BASE.scaled(1.5);
    assert_eq!(rounded.medium, 18.0); // 12 * 1.5
    let ty = TypographyTokens::default();
    assert!((ty.body.medium.size_px - pt_to_px(14.0)).abs() < 0.01);
    assert!((pt_to_px(12.0) - 16.0).abs() < 0.01);
    assert_eq!(ty.body.medium.weight, 400);
    assert_eq!(ty.label.small.weight, 500);
    assert_eq!(ty.icon.extra_large_px, pt_to_px(48.0 / 1.33));
}

#[test]
fn cancel_token_propagates_to_children_only() {
    let parent = CancelToken::new();
    let child = parent.child();
    let sibling = parent.child();
    assert!(!parent.is_cancelled() && !child.is_cancelled());
    child.cancel();
    assert!(child.is_cancelled());
    assert!(!parent.is_cancelled());
    assert!(!sibling.is_cancelled());
    parent.cancel();
    assert!(sibling.is_cancelled());
}

#[test]
fn ipc_protocol_roundtrip_and_error_shape() {
    let req = Request {
        v: Some(PROTOCOL_VERSION),
        id: RequestId::Num(7),
        method: "shell.panel.toggle".into(),
        params: serde_json::json!({"panel": "launcher"}),
    };
    let line = serde_json::to_string(&req).unwrap();
    let parsed: Request = serde_json::from_str(&line).unwrap();
    assert_eq!(parsed.method, "shell.panel.toggle");
    assert_eq!(parsed.id, RequestId::Num(7));
    let ok = Response::ok(RequestId::Num(7), serde_json::json!({"panel": "launcher"}));
    let value = serde_json::to_value(&ok).unwrap();
    assert_eq!(value["v"], 1);
    assert_eq!(value["ok"], true);
    assert_eq!(value["result"]["panel"], "launcher");
    assert!(value.get("error").is_none());
    let err = Response::err(
        RequestId::Str("abc".into()),
        IpcError::new(ErrorCode::UnsupportedCapability, "nope"),
    );
    let value = serde_json::to_value(&err).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "unsupported_capability");
    assert!(value.get("result").is_none());
    let string_id: Request = serde_json::from_str(r#"{"v":1,"id":"abc","method":"state.get","params":{}}"#).unwrap();
    assert_eq!(string_id.id, RequestId::Str("abc".into()));
}
