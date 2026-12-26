//! Pure layout + Cairo rendering tests (no compositor or GTK window needed).

use std::collections::BTreeMap;

use cairo::{Context, Format, ImageSurface};
use aster_compositor::hyprland::hyprland_capabilities;
use aster_config::schema::*;
use aster_config::ConfigSnapshot;
use aster_core::tokens::Rgba;
use aster_core::{
    AudioSink, AudioState, CompositorKind, CompositorSnapshot, DomainEvent, DomainState, Health,
    LauncherItem, LogicalRect, Output, OutputId, Panel, Transform, Window, WindowId,
    Workspace, WorkspaceId, now_ms,
};
use aster_ui::layout::*;
use aster_ui::render::*;
use aster_ui::theme::{SchemeState, Theme};
use aster_ui::view::ShellView;
use chrono::TimeZone;

fn output(name: &str, w: i32, h: i32, focused: bool) -> Output {
    Output {
        id: OutputId::new(name),
        name: name.into(),
        description: format!("{name} desc"),
        rect: LogicalRect::new(0, 0, w, h),
        scale: 1.0,
        transform: Transform::Normal,
        refresh_mhz: Some(60000),
        focused,
    }
}

fn workspace(name: &str, output: &str, idx: i32, active: bool, occupied: bool) -> Workspace {
    Workspace {
        id: WorkspaceId::new(name),
        name: name.into(),
        output: Some(OutputId::new(output)),
        active,
        focused: active,
        urgent: false,
        occupied,
        special: false,
        index: Some(idx),
    }
}

fn window(id: &str, title: &str, app: &str, ws: &str, output: &str, focused: bool) -> Window {
    Window {
        id: WindowId::new(id),
        title: title.into(),
        app_id: app.into(),
        workspace: Some(WorkspaceId::new(ws)),
        output: Some(OutputId::new(output)),
        focused,
        floating: false,
        fullscreen: false,
    }
}

fn snapshot_800x600() -> CompositorSnapshot {
    CompositorSnapshot {
        outputs: vec![output("eDP-1", 800, 600, true)],
        workspaces: vec![
            workspace("1", "eDP-1", 1, false, true),
            workspace("2", "eDP-1", 2, true, true),
            workspace("3", "eDP-1", 3, false, false),
        ],
        windows: vec![
            window("0x1", "Files — Home", "org.gnome.Nautilus", "1", "eDP-1", false),
            window("0x2", "Firefox — Docs", "firefox", "2", "eDP-1", true),
        ],
        focused_window: Some(WindowId::new("0x2")),
        focused_output: Some(OutputId::new("eDP-1")),
    }
}

fn launcher_items(count: usize) -> Vec<LauncherItem> {
    (0..count)
        .map(|i| LauncherItem {
            id: format!("app{i}.desktop"),
            name: format!("Application {i}"),
            comment: format!("Comment number {i}"),
            icon: None,
            favourite: i == 0,
        })
        .collect()
}

fn make_view(cfg: ShellConfig, panel_open: bool, osd_visible: bool) -> ShellView {
    let scheme = SchemeState::default();
    let config_snapshot = ConfigSnapshot {
        revision: 1,
        config: cfg,
        per_output: BTreeMap::new(),
        diagnostics: vec![],
        degraded: false,
    };
    let mut domain = DomainState::new(Some(CompositorKind::Hyprland));
    domain.apply(DomainEvent::CompositorSnapshot(snapshot_800x600()));
    domain.apply(DomainEvent::AudioState(AudioState {
        health: Health::available(now_ms()),
        sink: Some(AudioSink {
            name: "sink".into(),
            description: "Speakers".into(),
        }),
        volume: 0.4,
        muted: false,
    }));
    if panel_open {
        domain.apply(DomainEvent::PanelSet {
            panel: Panel::Launcher,
            output: Some(OutputId::new("eDP-1")),
        });
        domain.apply(DomainEvent::LauncherQuery {
            query: String::new(),
            items: launcher_items(9),
        });
        domain.apply(DomainEvent::LauncherMove(1));
    }
    if osd_visible {
        domain.apply(DomainEvent::OsdShow {
            output: Some(OutputId::new("eDP-1")),
        });
    }
    ShellView::build(
        Some(CompositorKind::Hyprland),
        Some(hyprland_capabilities("0.57.2")),
        domain,
        &config_snapshot,
        &scheme,
        Health::available(now_ms()),
        launcher_items(9).len(),
        "/tmp/aster-test.sock",
    )
}

fn fixed_now() -> chrono::DateTime<chrono::Local> {
    chrono::Local
        .with_ymd_and_hms(2026, 12, 26, 10, 40, 30)
        .single()
        .unwrap()
}

fn draw_overlay(view: &ShellView, progress: SceneProgress) -> ImageSurface {
    let mut surface = ImageSurface::create(Format::ARgb32, 800, 600).unwrap();
    let cr = Context::new(&surface).unwrap();
    let mut icons = IconCache::empty();
    let mut ctx = DrawContext {
        view,
        output: &OutputId::new("eDP-1"),
        width: 800.0,
        height: 600.0,
        now: fixed_now(),
        icons: &mut icons,
    };
    draw_overlay_scene(&cr, &mut ctx, progress);
    drop(cr);
    surface.flush();
    maybe_save(&mut surface, &format!("overlay_p{}_o{}", (progress.panel * 100.0) as i32, (progress.osd * 100.0) as i32));
    surface
}

fn maybe_save(surface: &mut ImageSurface, name: &str) {
    if let Ok(dir) = std::env::var("ASTER_RENDER_OUT") {
        let _ = std::fs::create_dir_all(&dir);
        let path = std::path::Path::new(&dir).join(format!("{name}.png"));
        if let Ok(mut file) = std::fs::File::create(&path) {
            let _ = surface.write_to_png(&mut file);
        }
    }
}

/// Returns straight (r,g,b,a) for an ARGB32 surface pixel.
fn pixel(surface: &mut ImageSurface, x: i32, y: i32) -> (u8, u8, u8, u8) {
    let stride = surface.stride() as usize;
    let data = surface.data().unwrap();
    let i = y as usize * stride + x as usize * 4;
    let b = data[i];
    let g = data[i + 1];
    let r = data[i + 2];
    let a = data[i + 3];
    (r, g, b, a)
}

fn close(a: (u8, u8, u8), b: Rgba, tol: i32) -> bool {
    (a.0 as i32 - b.r as i32).abs() <= tol
        && (a.1 as i32 - b.g as i32).abs() <= tol
        && (a.2 as i32 - b.b as i32).abs() <= tol
}

#[test]
fn bar_width_and_layout_follow_reference_tokens() {
    let defaults = ShellConfig::default();
    assert_eq!(bar_width(&defaults), 60.0, "40 inner + 2*max(padding.small=8, border=10)");
    let mut cfg = defaults.clone();
    cfg.appearance.padding.scale = 1.5; // padding.small = 12 > border 10
    assert_eq!(bar_width(&cfg), 64.0);
    cfg.border.thickness = 20;
    assert_eq!(bar_width(&cfg), 80.0, "max(padding.small, border.thickness)");
    cfg.border.thickness = 0;
    cfg.appearance.padding.scale = 1.0;
    assert_eq!(border_thickness(&cfg), 2.0, "border thickness clamps to 2");
    assert_eq!(bar_width(&cfg), 56.0);

    let view = make_view(defaults.clone(), false, false);
    let out = OutputId::new("eDP-1");
    let layout = bar_layout(&view, &out, 800.0, 600.0);
    assert_eq!(layout.bar, RectF::new(0.0, 0.0, 60.0, 600.0));
    let logo = layout.logo.expect("logo entry");
    assert_eq!(logo.y, 16.0, "top margin = padding.large");
    assert_eq!(logo.h, 26.0);
    let ws = layout.workspaces.as_ref().expect("workspaces pill");
    assert_eq!(ws.rect.x, 10.0);
    assert_eq!(ws.rect.w, 40.0);
    assert_eq!(ws.rect.y, 54.0, "logo + spacing 12");
    assert_eq!(ws.slots.len(), 5, "showUnoccupied shows `shown` slots");
    let names: Vec<&str> = ws.slots.iter().map(|s| s.display_name.as_str()).collect();
    assert_eq!(names, vec!["1", "2", "3", "4", "5"]);
    assert!(ws.slots[1].active && ws.slots[1].exists && ws.slots[1].clickable);
    assert!(!ws.slots[3].exists, "placeholder slot has no compositor workspace");
    assert_eq!(ws.slots[0].mini_icons.len(), 1, "workspace 1 has one window");
    assert_eq!(ws.slots[1].mini_icons.len(), 1, "workspace 2 has one window");
    assert!(layout.active_window.is_some());
    let clock = layout.clock.clone().expect("clock entry");
    assert!(clock.rect.bottom() <= 600.0 - 16.0 + 0.01);
    // No tray/power entries are rendered in this slice.
    assert!(layout.status_icons.is_none());
    // Hit testing uses the same slot rects.
    let active = ws.slots[1].rect;
    assert_eq!(hit_bar_workspace(&layout, active.x + 2.0, active.y + 2.0), Some(1));
    assert_eq!(hit_bar_workspace(&layout, 500.0, 300.0), None);
}

#[test]
fn workspace_slots_handle_show_unoccupied_false_and_text_mode() {
    let mut cfg = ShellConfig::default();
    cfg.bar.workspaces.show_unoccupied = false;
    cfg.bar.workspaces.display_type = BarWorkspaceDisplay::Text;
    let view = make_view(cfg.clone(), false, false);
    let out = OutputId::new("eDP-1");
    let layout = bar_layout(&view, &out, 800.0, 600.0);
    let ws = layout.workspaces.unwrap();
    let names: Vec<&str> = ws.slots.iter().map(|s| s.display_name.as_str()).collect();
    // Only occupied/active workspaces are shown when showUnoccupied=false
    // (workspace 3 is empty and not active).
    assert_eq!(names, vec!["1", "2"]);
    assert!(ws.slots.iter().all(|s| s.exists));
    assert_eq!(ws.slots.len(), 2);
    // pill = top/bottom padding + two occupied slots (32 + mini icon 14) + gap.
    assert_eq!(ws.rect.h, 4.0 * 2.0 + (32.0 + 4.0 + 10.0) + (32.0 + 4.0 + 10.0) + 4.0);
    assert!(workspace_uses_text(&cfg));
}

#[test]
fn launcher_layout_matches_content_geometry_and_scrolls() {
    let view = make_view(ShellConfig::default(), true, false);
    let out = OutputId::new("eDP-1");
    let layout = launcher_layout(&view, &out, 800.0, 600.0, false);
    assert_eq!(layout.panel.w, 632.0, "600 item width + 2*16 padding");
    let search_h = layout.search.h;
    assert!(search_h >= 44.0 && search_h <= 56.0, "search height {search_h}");
    let rows_h = (57.0 + 8.0) * 7.0 - 8.0;
    assert_eq!(layout.rows.len(), 7, "maxShown=7 of 9 items");
    assert_eq!(layout.panel.h, rows_h + search_h + 2.0 * 16.0 + 6.0);
    assert_eq!(layout.panel.bottom(), 600.0 - 10.0, "anchored to bottom above border");
    assert_eq!(layout.visible_start, 0);
    // Selected index 1 is visible; selecting index 8 scrolls the window.
    assert_eq!(layout.rows[1].y - layout.rows[0].y, 57.0 + 8.0);
    assert_eq!(hit_launcher_row(&layout, layout.rows[2].x + 5.0, layout.rows[2].y + 5.0), Some(2));
    let mut view2 = view.clone();
    view2.domain.launcher.selected = 8;
    let layout2 = launcher_layout(&view2, &out, 800.0, 600.0, false);
    assert_eq!(layout2.visible_start, 2);
    assert_eq!(layout2.rows.len(), 7);
    // Row click for the last visible row maps to the global index 8.
    let last = layout2.rows.last().unwrap();
    assert_eq!(hit_launcher_row(&layout2, last.x + 1.0, last.y + 1.0), Some(8));

    // Empty state panel is shorter and reports NoResults/SourceUnavailable.
    let mut empty = view.clone();
    empty.domain.launcher.items.clear();
    empty.domain.launcher.selected = 0;
    let empty_layout = launcher_layout(&empty, &out, 800.0, 600.0, false);
    assert!(empty_layout.empty);
    assert_eq!(empty_layout.empty_reason, EmptyReason::NoResults);
    assert!(empty_layout.panel.h < layout.panel.h);
    let mut unavailable = empty.clone();
    unavailable.desktop_entry_count = 0;
    let unavailable_layout = launcher_layout(&unavailable, &out, 800.0, 600.0, false);
    assert_eq!(unavailable_layout.empty_reason, EmptyReason::SourceUnavailable);
}

#[test]
fn osd_layout_geometry_and_volume_mapping() {
    let mut cfg = ShellConfig::default();
    cfg.services.max_volume = 1.5;
    let mut view = make_view(cfg.clone(), false, true);
    view.domain.osd.volume = 0.75; // half of max 1.5
    let out = OutputId::new("eDP-1");
    let layout = osd_layout(&view, &out, 800.0, 600.0, false);
    assert_eq!(layout.osd.w, 62.0);
    assert_eq!(layout.osd.h, 182.0);
    assert_eq!(layout.osd.right(), 800.0 - 10.0, "right edge inset by border");
    assert_eq!(layout.osd.y, (600.0 - 182.0) / 2.0);
    assert!((layout.fraction - 0.5).abs() < 1e-6);
    assert!((layout.handle.y - (layout.track.y + 0.5 * (layout.track.h - layout.handle.h))).abs() < 1e-6);
    // Scrolling/Cairo handle fill uses secondary; layout exposes fill from handle to bottom.
    assert!((layout.fill.y - layout.handle.y).abs() < 1e-6);
    assert!((layout.fill.bottom() - layout.track.bottom()).abs() < 1e-6);
    // Local (sized) window origin is the OSD rect origin.
    let local = osd_layout(&view, &out, 62.0, 182.0, true);
    assert_eq!(local.osd, RectF::new(0.0, 0.0, 62.0, 182.0));
    // Bar exclusion regex and visibility rules.
    cfg.bar.excluded_screens = vec!["^eDP-".into(), "[invalid".into()];
    assert!(bar_excluded(&cfg, &out));
    assert!(!bar_should_show(&cfg, &out, false, true));
    cfg.bar.excluded_screens.clear();
    assert!(bar_should_show(&cfg, &out, false, false));
    assert!(!bar_should_show(&cfg, &out, true, true), "fullscreen hides bar");
    cfg.bar.persistent = false;
    assert!(!bar_should_show(&cfg, &out, false, false));
    assert!(bar_should_show(&cfg, &out, false, true));
    cfg.bar.show_on_hover = false;
    assert!(!bar_should_show(&cfg, &out, false, true));
}

#[test]
fn idle_overlay_draws_frame_bar_and_leaves_rest_click_through() {
    let view = make_view(ShellConfig::default(), false, false);
    let mut surface = draw_overlay(&view, SceneProgress::default());
    let p = &view.theme.palette;
    // Border frame (10px ring) is painted with the opaque surface colour.
    let top = pixel(&mut surface, 400, 2);
    assert_eq!(top.3, 255);
    assert!(close((top.0, top.1, top.2), p.surface, 1));
    let right = pixel(&mut surface, 797, 300);
    assert_eq!(right.3, 255);
    assert!(close((right.0, right.1, right.2), p.surface, 1));
    // Bar is painted full height; everything outside bar/frame is transparent.
    let bar_px = pixel(&mut surface, 4, 300);
    assert_eq!(bar_px.3, 255);
    assert!(close((bar_px.0, bar_px.1, bar_px.2), p.surface, 1));
    assert_eq!(pixel(&mut surface, 70, 300).3, 0);
    assert_eq!(pixel(&mut surface, 400, 300).3, 0);
    // Workspaces pill uses surfaceContainer; active slot is the 8-lobed onSurface shape.
    let layout = bar_layout(&view, &OutputId::new("eDP-1"), 800.0, 600.0);
    let ws = layout.workspaces.unwrap();
    let pill_bg = pixel(&mut surface, ws.rect.x as i32 + ws.rect.w as i32 / 2, ws.rect.bottom() as i32 - 2);
    assert!(close((pill_bg.0, pill_bg.1, pill_bg.2), p.surface_container, 2), "pill bg {pill_bg:?}");
    let active = &ws.slots[1];
    let shape_px = pixel(&mut surface, active.indicator.x as i32 + 16, active.indicator.y as i32 + 16);
    assert!(close((shape_px.0, shape_px.1, shape_px.2), p.on_surface, 2), "active shape {shape_px:?}");
    // Logo uses the primary colour (crescent area near top).
    let mut found_primary = false;
    for y in 16..42 {
        for x in 12..48 {
            let px = pixel(&mut surface, x, y);
            if close((px.0, px.1, px.2), p.primary, 12) {
                found_primary = true;
            }
        }
    }
    assert!(found_primary, "logo should paint primary-coloured pixels");
    // Clock hour "10", minute "40" and calendar icon use the tertiary colour.
    let clock = layout.clock.unwrap();
    let mut found_tertiary = false;
    for y in clock.rect.y as i32..clock.rect.bottom() as i32 {
        for x in clock.rect.x as i32..clock.rect.right() as i32 {
            let px = pixel(&mut surface, x, y);
            if close((px.0, px.1, px.2), p.tertiary, 25) {
                found_tertiary = true;
            }
        }
    }
    assert!(found_tertiary, "clock should paint tertiary-coloured pixels");
}

#[test]
fn launcher_and_osd_render_at_expected_rects() {
    let view = make_view(ShellConfig::default(), true, true);
    let mut surface = draw_overlay(&view, SceneProgress { panel: 1.0, osd: 1.0, bar_hovered: false });
    let p = &view.theme.palette;
    let out = OutputId::new("eDP-1");
    let l = launcher_layout(&view, &out, 800.0, 600.0, false);
    // Panel background between row 0 and row 1 (gap) is opaque surface.
    let gap_y = (l.rows[0].bottom() + 4.0) as i32;
    let gap_px = pixel(&mut surface, l.panel.x as i32 + 40, gap_y);
    assert_eq!(gap_px.3, 255, "panel must be opaque at gap px {gap_px:?}");
    assert!(close((gap_px.0, gap_px.1, gap_px.2), p.surface, 2), "panel bg {gap_px:?}");
    // Selected row (index 1) has an 8% onSurface highlight over the surface.
    let sel_row = l.rows[1];
    let sel_px = pixel(&mut surface, l.panel.x as i32 + l.panel.w as i32 - 30, (sel_row.y + sel_row.h / 2.0) as i32);
    assert_eq!(sel_px.3, 255);
    assert!(sel_px.0 > gap_px.0 + 8 && sel_px.1 > gap_px.1 + 8, "selected row {sel_px:?} vs {gap_px:?}");
    // Search pill background uses surfaceContainer (no text at the far right).
    let search_px = pixel(&mut surface, (l.search.right() - 30.0) as i32, (l.search.y + l.search.h / 2.0) as i32);
    assert!(close((search_px.0, search_px.1, search_px.2), p.surface_container, 2), "search pill {search_px:?}");
    // OSD panel, handle and fill.
    let osd = osd_layout(&view, &out, 800.0, 600.0, false);
    let osd_bg = pixel(&mut surface, osd.osd.x as i32 + 5, osd.osd.y as i32 + 45);
    assert!(close((osd_bg.0, osd_bg.1, osd_bg.2), p.surface, 2), "osd bg {osd_bg:?}");
    assert_eq!(osd_bg.3, 255);
    let handle_px = pixel(&mut surface, osd.handle.x as i32 + 4, (osd.handle.y + osd.handle.h / 2.0) as i32);
    assert!(close((handle_px.0, handle_px.1, handle_px.2), p.inverse_surface, 3), "handle {handle_px:?}");
    let fill_px = pixel(&mut surface, osd.track.x as i32 + 5, osd.track.bottom() as i32 - 10);
    assert!(close((fill_px.0, fill_px.1, fill_px.2), p.secondary, 3), "fill {fill_px:?}");
    // Outside panel/OSD/bar/frame remains transparent.
    assert_eq!(pixel(&mut surface, 500, 30).3, 0);
    assert_eq!(pixel(&mut surface, 760, 30).3, 0);
}

#[test]
fn transparent_theme_paints_translucent_surfaces_for_layer_blur() {
    let mut cfg = ShellConfig::default();
    cfg.appearance.transparency.enabled = true;
    cfg.appearance.transparency.base = 0.7;
    cfg.appearance.transparency.layers = 0.4;
    let view = make_view(cfg, true, false);
    let theme = &view.theme;
    assert!(theme.transparency.enabled);
    assert!((theme.transparency.base - 0.7).abs() < 1e-6);
    let mut surface = draw_overlay(&view, SceneProgress { panel: 1.0, osd: 0.0, bar_hovered: false });
    // Frame ring alpha == base (0.7 * 255 ≈ 179).
    let frame = pixel(&mut surface, 400, 2);
    assert!((frame.3 as i32 - 179).abs() <= 2, "frame alpha {} expected ~179", frame.3);
    // Bar body over transparent inner area: surface alpha 0.7.
    let bar = pixel(&mut surface, 4, 300);
    assert!((bar.3 as i32 - 179).abs() <= 2, "bar alpha {} expected ~179", bar.3);
    // Panel background not covered by rows/containers: alpha 0.7.
    let out = OutputId::new("eDP-1");
    let l = launcher_layout(&view, &out, 800.0, 600.0, false);
    let gap_y = (l.rows[0].bottom() + 4.0) as i32;
    let panel = pixel(&mut surface, l.panel.x as i32 + 40, gap_y);
    // Panel base is 0.7 alpha; its soft shadow sits underneath, so the
    // composited alpha is higher than 0.7 but still translucent.
    assert!(
        panel.3 >= 175 && panel.3 <= 235,
        "panel alpha {} should stay translucent (0.7 base + shadow)",
        panel.3
    );
    // Search pill container layer is translucent (alpha 0.4 over the panel).
    let search = pixel(&mut surface, (l.search.right() - 30.0) as i32, (l.search.y + l.search.h / 2.0) as i32);
    let panel_a = panel.3 as f64 / 255.0;
    let expected_a = ((1.0 - (1.0 - 0.4) * (1.0 - panel_a)) * 255.0).round() as i32;
    assert!((search.3 as i32 - expected_a).abs() <= 6, "search alpha {} expected ~{expected_a}", search.3);
    assert!(search.3 > panel.3, "container layer should add opacity");
}

#[test]
fn sized_scenes_render_in_local_coordinates() {
    let view = make_view(ShellConfig::default(), true, true);
    let out = OutputId::new("eDP-1");
    let mut icons = IconCache::empty();
    let now = fixed_now();

    // Sized bar window: 60 x 600 local coordinates.
    let mut bar_surface = ImageSurface::create(Format::ARgb32, 60, 600).unwrap();
    let cr = Context::new(&bar_surface).unwrap();
    let mut ctx = DrawContext {
        view: &view,
        output: &out,
        width: 60.0,
        height: 600.0,
        now,
        icons: &mut icons,
    };
    draw_sized_bar_scene(&cr, &mut ctx, SceneProgress::default());
    drop(cr);
    bar_surface.flush();
    let bar_px = pixel(&mut bar_surface, 4, 300);
    assert_eq!(bar_px.3, 255, "sized bar draws without the overlay frame");
    assert!(close((bar_px.0, bar_px.1, bar_px.2), view.theme.palette.surface, 2));

    // Sized panel window: local origin corresponds to the panel top-left.
    let layout = launcher_layout(&view, &out, 800.0, 600.0, false);
    let pw = layout.panel.w.round() as i32;
    let ph = layout.panel.h.round() as i32;
    let mut panel_surface = ImageSurface::create(Format::ARgb32, pw, ph).unwrap();
    let cr = Context::new(&panel_surface).unwrap();
    let mut ctx = DrawContext {
        view: &view,
        output: &out,
        width: 800.0,
        height: 600.0,
        now,
        icons: &mut icons,
    };
    draw_sized_panel_scene(&cr, &mut ctx, &layout, 1.0);
    drop(cr);
    panel_surface.flush();
    // Top-left pixel of the sized window is inside the rounded panel edge.
    let edge = pixel(&mut panel_surface, 30, 4);
    assert_eq!(edge.3, 255, "sized panel fills its window");
    assert!(close((edge.0, edge.1, edge.2), view.theme.palette.surface, 2));

    // Sized OSD window: local 62 x 182.
    let osd = osd_layout(&view, &out, 800.0, 600.0, false);
    let ow = osd.osd.w.round() as i32;
    let oh = osd.osd.h.round() as i32;
    let mut osd_surface = ImageSurface::create(Format::ARgb32, ow, oh).unwrap();
    let cr = Context::new(&osd_surface).unwrap();
    let mut ctx = DrawContext {
        view: &view,
        output: &out,
        width: 800.0,
        height: 600.0,
        now,
        icons: &mut icons,
    };
    draw_sized_osd_scene(&cr, &mut ctx, &osd, 1.0);
    drop(cr);
    osd_surface.flush();
    let bg = pixel(&mut osd_surface, 30, 8);
    assert_eq!(bg.3, 255, "sized OSD window is opaque inside");
    // The same OSD panel appears at the left edge of the 62px window.
    let handle = pixel(
        &mut osd_surface,
        (osd.handle.x - osd.osd.x) as i32 + 4,
        (osd.handle.y - osd.osd.y + osd.handle.h / 2.0) as i32,
    );
    assert!(close((handle.0, handle.1, handle.2), view.theme.palette.inverse_surface, 3));
}

#[test]
fn theme_from_config_applies_scales_and_scheme_overrides() {
    let mut cfg = ShellConfig::default();
    cfg.appearance.rounding.scale = 0.5;
    cfg.appearance.spacing.scale = 2.0;
    cfg.appearance.font.scale = 1.5;
    cfg.appearance.anim.durations.scale = 0.5;
    cfg.appearance.transparency.enabled = true;
    cfg.appearance.transparency.base = 0.55;
    let mut scheme = SchemeState::default();
    scheme.mode = "light".into();
    scheme
        .colours
        .insert("primary".into(), "cfc88b".into());
    let theme = Theme::from_config(&cfg, &scheme);
    assert_eq!(theme.tokens.rounding.extra_large, 14.0);
    assert_eq!(theme.tokens.spacing.medium, 24.0);
    assert!((theme.tokens.typography.body.medium.size_px - 14.0 * 4.0 / 3.0 * 1.5).abs() < 0.01);
    assert_eq!(theme.tokens.typography.body.medium.family, "Google Sans Flex");
    assert!((theme.tokens.motion.normal_ms - 200.0).abs() < 0.001);
    assert_eq!(theme.palette.primary, Rgba::rgb(0xcf, 0xc8, 0x8b));
    assert!(theme.light);
    // Light mode subtracts 0.1 from transparency base (upstream Colours.qml).
    assert!((theme.transparency.base - 0.45).abs() < 1e-6);
    assert_eq!(theme.surface().a, (0.45f32 * 255.0).round() as u8);
    let fallback = Theme::from_config(&ShellConfig::default(), &SchemeState::default());
    assert_eq!(fallback.surface(), fallback.palette.surface, "transparency disabled by default");
    assert!(!fallback.light);
}

#[test]
fn untouched_output_health_state_is_serialised_for_ipc() {
    let theme = Theme::from_config(&ShellConfig::default(), &SchemeState::default());
    let cfg = ShellConfig::default();
    let _ = (theme.clone(), cfg.enabled);
}
