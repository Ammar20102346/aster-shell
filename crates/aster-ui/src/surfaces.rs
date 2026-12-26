//! GTK4 layer-shell surface management.
//!
//! Two topologies driven by compositor capabilities:
//! * `FullscreenOverlay` (Hyprland): one full-screen `aster-drawers` layer
//!   surface per output; input region masks click-through; launcher, OSD and
//!   border frame are drawn inside it.
//! * `SizedRegions` (Niri): separate tight layer windows for the bar
//!   (`aster-bar`), launcher (`aster-launcher`) and OSD
//!   (`aster-osd`) so Niri's whole-surface layer blur only affects those
//!   regions. Panel/OSD windows are created on open and destroyed on close.
//!
//! Reconcile runs from the GTK main thread whenever the view or monitor model
//! changes. Outputs are bound to GDK monitors by connector, then geometry,
//! then a single-output fallback (connectors can arrive late on hotplug).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cairo::{RectangleInt, Region};
use aster_compositor::SurfaceTopology;
use aster_core::{OutputId, Panel};
use gdk4 as gdk;
use gdk4::prelude::*;
use glib::ControlFlow;
use gtk4 as gtk;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use tokio::sync::mpsc;

use crate::controller::UiIntent;
use crate::layout::{
    OsdLayout, RectF, bar_layout, bar_should_show, bar_width, border_thickness, launcher_layout,
    osd_layout,
};
use crate::render::{
    DrawContext, IconCache, SceneProgress, draw_overlay_scene, draw_sized_bar_scene,
    draw_sized_osd_scene, draw_sized_panel_scene, hit_bar_workspace, hit_launcher_row,
    launcher_text_x,
};
use crate::theme::Theme;
use crate::view::ShellView;

const ANIM_ENTRY_FOCUS_DELAY_MS: u64 = 50;

// ---------------------------------------------------------------------------
// Shared window state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowKind {
    Overlay,
    SizedBar,
    SizedPanel,
    SizedOsd,
}

struct WindowShared {
    output_id: OutputId,
    kind: WindowKind,
    view: RefCell<Arc<ShellView>>,
    intents: mpsc::Sender<UiIntent>,
    scheduler: Rc<dyn Fn()>,
    /// Output logical size `(width, height)`.
    size: Cell<(f64, f64)>,
    /// Output-space origin of this surface (non-zero for sized panel/OSD).
    local_origin: Cell<(f64, f64)>,
    /// Last pointer position in output coordinates.
    pointer: Cell<Option<(f64, f64)>>,
    pointer_down: Cell<bool>,
    bar_hovered: Cell<bool>,
}

impl WindowShared {
    fn new(
        output_id: OutputId,
        kind: WindowKind,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
        scheduler: Rc<dyn Fn()>,
        size: (f64, f64),
    ) -> Rc<Self> {
        Rc::new(Self {
            output_id,
            kind,
            view: RefCell::new(view),
            intents,
            scheduler,
            size: Cell::new(size),
            local_origin: Cell::new((0.0, 0.0)),
            pointer: Cell::new(None),
            pointer_down: Cell::new(false),
            bar_hovered: Cell::new(false),
        })
    }

    fn view(&self) -> Arc<ShellView> {
        self.view.borrow().clone()
    }

    fn send(&self, intent: UiIntent) {
        if self.intents.try_send(intent).is_err() {
            tracing::warn!(target: "shell.ui", output = %self.output_id, "UI intent queue is full; dropping input event");
        }
    }

    fn output_point(&self, local_x: f64, local_y: f64) -> (f64, f64) {
        let (ox, oy) = self.local_origin.get();
        (local_x + ox, local_y + oy)
    }
}

#[derive(Default)]
struct InputState {
    applied: bool,
    rects: Vec<(i32, i32, i32, i32)>,
    exclusive: bool,
}

// ---------------------------------------------------------------------------
// Animation state
// ---------------------------------------------------------------------------

struct AnimState {
    panel_progress: f32,
    panel_target: f32,
    osd_progress: f32,
    osd_target: f32,
    panel_duration_ms: f64,
    osd_duration_ms: f64,
    last_tick: Option<Instant>,
    tick_scheduled: bool,
}

impl AnimState {
    fn new() -> Self {
        Self {
            panel_progress: 0.0,
            panel_target: 0.0,
            osd_progress: 0.0,
            osd_target: 0.0,
            panel_duration_ms: 400.0,
            osd_duration_ms: 150.0,
            last_tick: None,
            tick_scheduled: false,
        }
    }

    fn set_targets(&mut self, panel: f32, osd: f32, theme: &Theme) -> bool {
        let changed = (self.panel_target - panel).abs() > 0.001
            || (self.osd_target - osd).abs() > 0.001;
        self.panel_target = panel;
        self.osd_target = osd;
        self.panel_duration_ms = theme.tokens.motion.normal_ms.max(1.0);
        self.osd_duration_ms = theme.tokens.motion.expressive_fast_effects_ms.max(1.0);
        changed
    }

    fn advance(&mut self, dt_ms: f64) -> bool {
        let step = |progress: f32, target: f32, duration_ms: f64| -> f32 {
            if (progress - target).abs() <= 0.0005 {
                return target;
            }
            let delta = (dt_ms / duration_ms.max(1.0)).clamp(0.0, 1.0) as f32;
            if target > progress {
                (progress + delta).min(target)
            } else {
                (progress - delta).max(target)
            }
        };
        self.panel_progress = step(self.panel_progress, self.panel_target, self.panel_duration_ms);
        self.osd_progress = step(self.osd_progress, self.osd_target, self.osd_duration_ms);
        (self.panel_progress - self.panel_target).abs() <= 0.0005
            && (self.osd_progress - self.osd_target).abs() <= 0.0005
    }
}

fn ensure_tick(
    area: &gtk::DrawingArea,
    anim: Rc<RefCell<AnimState>>,
    entry: Option<gtk::Entry>,
) {
    if anim.borrow().tick_scheduled {
        return;
    }
    anim.borrow_mut().tick_scheduled = true;
    anim.borrow_mut().last_tick = Some(Instant::now());
    area.add_tick_callback(move |area, _clock| {
        let now = Instant::now();
        let (settled, panel_progress) = {
            let mut state = anim.borrow_mut();
            let dt = state
                .last_tick
                .map(|last| now.duration_since(last).as_secs_f64() * 1000.0)
                .unwrap_or(16.0)
                .clamp(0.0, 100.0);
            state.last_tick = Some(now);
            let settled = state.advance(dt);
            (settled, state.panel_progress)
        };
        if let Some(entry) = &entry {
            if gtk::prelude::WidgetExt::is_visible(entry) {
                entry.set_opacity(panel_progress.clamp(0.0, 1.0) as f64);
            }
        }
        area.queue_draw();
        if settled {
            let mut state = anim.borrow_mut();
            state.tick_scheduled = false;
            state.last_tick = None;
            ControlFlow::Break
        } else {
            ControlFlow::Continue
        }
    });
}

// ---------------------------------------------------------------------------
// Hit testing / input handlers (shared by all window kinds)
// ---------------------------------------------------------------------------

fn osd_volume_at(_view: &ShellView, _output: &OutputId, cfg: &aster_config::ShellConfig, layout: &OsdLayout, output_y: f64) -> Option<f64> {
    let track = layout.track;
    let handle_h = layout.handle.h;
    let span = (track.h - handle_h).max(1.0);
    let y = output_y.clamp(track.y, track.bottom());
    let fraction = (1.0 - (y - track.y - handle_h / 2.0) / span).clamp(0.0, 1.0);
    let max_volume = cfg.services.max_volume.clamp(0.01, 4.0);
    Some(fraction * max_volume)
}

fn handle_press(shared: &Rc<WindowShared>, local_x: f64, local_y: f64) {
    let view = shared.view();
    let output = shared.output_id.clone();
    let cfg = view.config_for(&output);
    let (w, h) = shared.size.get();
    let (ox, oy) = shared.output_point(local_x, local_y);
    shared.pointer.set(Some((ox, oy)));
    let launcher_open = view.domain.panel == Panel::Launcher
        && view.domain.panel_output.as_ref() == Some(&output)
        && cfg.enabled
        && cfg.launcher.enabled;

    if launcher_open {
        let layout = launcher_layout(&view, &output, w, h, false);
        if layout.panel.contains(ox, oy) {
            if let Some(index) = hit_launcher_row(&layout, ox, oy) {
                shared.send(UiIntent::LauncherActivate(index));
            }
        } else if shared.kind == WindowKind::Overlay {
            shared.send(UiIntent::PanelClose);
        }
        return;
    }

    // Volume OSD click/drag
    if view.domain.osd.visible
        && view.domain.osd.output.as_ref() == Some(&output)
        && cfg.enabled
        && cfg.osd.enabled
    {
        let layout = osd_layout(&view, &output, w, h, false);
        if layout.osd.contains(ox, oy) {
            if let Some(volume) = osd_volume_at(&view, &output, cfg, &layout, oy) {
                shared.pointer_down.set(true);
                shared.send(UiIntent::AudioSet(volume));
            }
            return;
        }
    }

    // Bar hit areas
    let fullscreen = view.domain.output_has_fullscreen(&output);
    let bar_visible = bar_should_show(cfg, &output, fullscreen, shared.bar_hovered.get());
    if !bar_visible {
        return;
    }
    let layout = bar_layout(&view, &output, w, h);
    if let Some(logo) = layout.logo {
        if logo.contains(ox, oy) {
            shared.send(UiIntent::PanelToggleLauncher {
                output: Some(output.clone()),
            });
            return;
        }
    }
    if let Some(index) = hit_bar_workspace(&layout, ox, oy) {
        if let Some(slot) = layout.workspaces.as_ref().and_then(|w| w.slots.get(index)) {
            if slot.clickable {
                shared.send(UiIntent::FocusWorkspace(slot.workspace_id.clone()));
            }
        }
        return;
    }
    if let Some(status) = &layout.status_icons {
        if status.audio.map(|r| r.contains(ox, oy)).unwrap_or(false) {
            shared.send(UiIntent::AudioToggleMute);
        }
    }
}

fn handle_release(shared: &Rc<WindowShared>) {
    shared.pointer_down.set(false);
}

fn handle_motion(shared: &Rc<WindowShared>, local_x: f64, local_y: f64) {
    let view = shared.view();
    let output = shared.output_id.clone();
    let cfg = view.config_for(&output);
    let (w, h) = shared.size.get();
    let (ox, oy) = shared.output_point(local_x, local_y);
    shared.pointer.set(Some((ox, oy)));

    // OSD drag while pressed
    if shared.pointer_down.get()
        && view.domain.osd.visible
        && view.domain.osd.output.as_ref() == Some(&output)
        && cfg.enabled
        && cfg.osd.enabled
    {
        let layout = osd_layout(&view, &output, w, h, false);
        if layout.osd.contains(ox, oy) {
            if let Some(volume) = osd_volume_at(&view, &output, cfg, &layout, oy) {
                shared.send(UiIntent::AudioSet(volume));
            }
        }
    }

    // Hover reveal for non-persistent bar
    if !cfg.bar.persistent
        && cfg.bar.show_on_hover
        && cfg.enabled
        && !shared.bar_hovered.get()
        && !view.domain.output_has_fullscreen(&output)
    {
        let fullscreen = false;
        if bar_should_show(cfg, &output, fullscreen, true) {
            shared.bar_hovered.set(true);
            (shared.scheduler)();
        }
    }
}

fn handle_leave(shared: &Rc<WindowShared>) {
    shared.pointer_down.set(false);
    shared.pointer.set(None);
    if shared.bar_hovered.get() {
        let view = shared.view();
        let cfg = view.config_for(&shared.output_id);
        if !cfg.bar.persistent {
            shared.bar_hovered.set(false);
            (shared.scheduler)();
        }
    }
}

fn handle_scroll(shared: &Rc<WindowShared>, delta_y: f64) {
    if delta_y == 0.0 {
        return;
    }
    let Some((px, py)) = shared.pointer.get() else {
        return;
    };
    let up = delta_y < 0.0;
    let view = shared.view();
    let output = shared.output_id.clone();
    let cfg = view.config_for(&output);
    let (w, h) = shared.size.get();

    if view.domain.osd.visible
        && view.domain.osd.output.as_ref() == Some(&output)
        && cfg.enabled
        && cfg.osd.enabled
    {
        let layout = osd_layout(&view, &output, w, h, false);
        if layout.osd.contains(px, py) {
            let step = cfg.services.audio_increment;
            shared.send(UiIntent::AudioStep(if up { step } else { -step }));
            return;
        }
    }
    let launcher_open = view.domain.panel == Panel::Launcher
        && view.domain.panel_output.as_ref() == Some(&output);
    if launcher_open {
        return;
    }
    let fullscreen = view.domain.output_has_fullscreen(&output);
    let bar_visible = bar_should_show(cfg, &output, fullscreen, shared.bar_hovered.get());
    if !bar_visible {
        return;
    }
    if px > bar_width(cfg) + 0.5 {
        return;
    }
    let layout = bar_layout(&view, &output, w, h);
    if let Some(ws) = &layout.workspaces {
        if ws.rect.contains(px, py) {
            if cfg.bar.scroll_actions.workspaces {
                shared.send(UiIntent::FocusRelativeWorkspace(if up { -1 } else { 1 }));
            }
            return;
        }
    }
    if cfg.bar.scroll_actions.volume && py < h / 2.0 {
        let step = cfg.services.audio_increment;
        shared.send(UiIntent::AudioStep(if up { step } else { -step }));
    }
    // Brightness scroll is intentionally not implemented in this slice.
}

// ---------------------------------------------------------------------------
// Widgets
// ---------------------------------------------------------------------------

fn configure_layer_window(
    window: &gtk::Window,
    monitor: &gdk::Monitor,
    namespace: &str,
    layer: Layer,
) {
    window.set_decorated(false);
    window.set_resizable(false);
    window.set_title(Some("aster-shell"));
    window.add_css_class("aster-layer");
    window.init_layer_shell();
    window.set_namespace(Some(namespace));
    window.set_layer(layer);
    window.set_monitor(Some(monitor));
    window.connect_close_request(|_| glib::Propagation::Stop);
}

fn new_drawing_area() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_can_focus(false);
    area
}

fn attach_pointer_controllers(area: &gtk::DrawingArea, shared: &Rc<WindowShared>) {
    {
        let sh = Rc::clone(shared);
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(move |_, x, y| handle_motion(&sh, x, y));
        let sh = Rc::clone(shared);
        motion.connect_leave(move |_| handle_leave(&sh));
        area.add_controller(motion);
    }
    {
        let sh = Rc::clone(shared);
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.connect_pressed(move |_, _n, x, y| handle_press(&sh, x, y));
        let sh = Rc::clone(shared);
        click.connect_released(move |_, _n, _x, _y| handle_release(&sh));
        area.add_controller(click);
    }
    {
        let sh = Rc::clone(shared);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(move |_, _dx, dy| {
            handle_scroll(&sh, dy);
            glib::Propagation::Stop
        });
        area.add_controller(scroll);
    }
}

fn new_search_entry(shared: &Rc<WindowShared>) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.add_css_class("aster-search");
    entry.set_has_frame(false);
    entry.set_visible(false);
    entry.set_can_focus(true);
    entry.set_hexpand(false);
    entry.set_vexpand(false);
    {
        let sh = Rc::clone(shared);
        entry.connect_changed(move |e| {
            sh.send(UiIntent::LauncherQueryChanged(e.text().to_string()));
        });
    }
    {
        let sh = Rc::clone(shared);
        entry.connect_activate(move |_| {
            sh.send(UiIntent::LauncherActivateCurrent);
        });
    }
    {
        let sh = Rc::clone(shared);
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed(move |_, keyval, _keycode, state| {
            let vim = {
                let view = sh.view();
                let output = sh.output_id.clone();
                view.config_for(&output).launcher.vim_keybinds
            };
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            match keyval {
                gdk::Key::Escape => {
                    sh.send(UiIntent::PanelClose);
                    glib::Propagation::Stop
                }
                gdk::Key::Up => {
                    sh.send(UiIntent::LauncherMove(-1));
                    glib::Propagation::Stop
                }
                gdk::Key::Down => {
                    sh.send(UiIntent::LauncherMove(1));
                    glib::Propagation::Stop
                }
                gdk::Key::Tab if vim => {
                    sh.send(UiIntent::LauncherMove(1));
                    glib::Propagation::Stop
                }
                gdk::Key::ISO_Left_Tab if vim => {
                    sh.send(UiIntent::LauncherMove(-1));
                    glib::Propagation::Stop
                }
                other if vim && ctrl => match other.to_unicode() {
                    Some('j') | Some('n') => {
                        sh.send(UiIntent::LauncherMove(1));
                        glib::Propagation::Stop
                    }
                    Some('k') | Some('p') => {
                        sh.send(UiIntent::LauncherMove(-1));
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                },
                _ => glib::Propagation::Proceed,
            }
        });
        entry.add_controller(key);
    }
    entry
}

fn entry_height(theme: &Theme) -> f64 {
    (theme.tokens.typography.body.small.size_px as f64 * 1.55)
        .round()
        .max(18.0)
}

fn place_entry(
    fixed: &gtk::Fixed,
    entry: &gtk::Entry,
    search: RectF,
    theme: &Theme,
    origin: (f64, f64),
) {
    let text_x = launcher_text_x(theme, &search);
    let right = search.right() - theme.tokens.padding.large as f64;
    let width = (right - text_x).max(40.0);
    let height = entry_height(theme);
    let x = text_x - origin.0;
    let y = search.y + (search.h - height) / 2.0 - origin.1;
    fixed.move_(entry, x, y);
    entry.set_size_request(width.round() as i32, height.round() as i32);
}

fn schedule_entry_focus(entry: &gtk::Entry) {
    let entry = entry.clone();
    glib::timeout_add_local_once(Duration::from_millis(ANIM_ENTRY_FOCUS_DELAY_MS), move || {
        if gtk::prelude::WidgetExt::is_visible(&entry) && entry.is_mapped() {
            entry.grab_focus();
        }
    });
}

// ---------------------------------------------------------------------------
// Overlay window (Hyprland topology)
// ---------------------------------------------------------------------------

struct OverlayWindow {
    window: gtk::Window,
    fixed: gtk::Fixed,
    area: gtk::DrawingArea,
    entry: gtk::Entry,
    shared: Rc<WindowShared>,
    anim: Rc<RefCell<AnimState>>,
    input: RefCell<InputState>,
    entry_visible: Cell<bool>,
    last_size: Cell<(f64, f64)>,
}

impl OverlayWindow {
    fn new(
        monitor: &gdk::Monitor,
        output_id: OutputId,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
        icons: Rc<RefCell<IconCache>>,
        scheduler: Rc<dyn Fn()>,
        width: f64,
        height: f64,
    ) -> Self {
        let window = gtk::Window::new();
        configure_layer_window(&window, monitor, "aster-drawers", Layer::Top);
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            window.set_anchor(edge, true);
        }
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_margin(Edge::Top, 0);
        window.set_margin(Edge::Bottom, 0);
        window.set_margin(Edge::Left, 0);
        window.set_margin(Edge::Right, 0);

        let shared = WindowShared::new(
            output_id.clone(),
            WindowKind::Overlay,
            Arc::clone(&view),
            intents,
            scheduler,
            (width, height),
        );
        let fixed = gtk::Fixed::new();
        let area = new_drawing_area();
        area.set_size_request(width.round() as i32, height.round() as i32);
        let entry = new_search_entry(&shared);
        fixed.put(&area, 0.0, 0.0);
        fixed.put(&entry, 0.0, 0.0);
        window.set_child(Some(&fixed));
        window.set_default_size(width.round() as i32, height.round() as i32);

        attach_pointer_controllers(&area, &shared);

        let anim = Rc::new(RefCell::new(AnimState::new()));

        // Draw callback: no Ui borrows, only immutable view + icon cache.
        {
            let sh = Rc::clone(&shared);
            let anim_draw = Rc::clone(&anim);
            let icons_draw = Rc::clone(&icons);
            area.set_draw_func(move |_area, cr, _w, _h| {
                let view = sh.view();
                let (w, h) = sh.size.get();
                let (panel, osd) = {
                    let a = anim_draw.borrow();
                    (a.panel_progress, a.osd_progress)
                };
                let progress = SceneProgress {
                    panel,
                    osd,
                    bar_hovered: sh.bar_hovered.get(),
                };
                let mut cache = icons_draw.borrow_mut();
                let mut ctx = DrawContext {
                    view: &view,
                    output: &sh.output_id,
                    width: w,
                    height: h,
                    now: chrono::Local::now(),
                    icons: &mut cache,
                };
                draw_overlay_scene(cr, &mut ctx, progress);
            });
        }

        {
            let sched = shared.scheduler.clone();
            window.connect_map(move |_| sched());
        }

        window.present();

        let this = Self {
            window,
            fixed,
            area,
            entry,
            shared,
            anim,
            input: RefCell::new(InputState::default()),
            entry_visible: Cell::new(false),
            last_size: Cell::new((width, height)),
        };
        this.update(&view, width, height, 1.0);
        this
    }

    fn update(&self, view: &Arc<ShellView>, width: f64, height: f64, _scale: f64) {
        *self.shared.view.borrow_mut() = Arc::clone(view);
        self.shared.size.set((width, height));
        if self.last_size.get() != (width, height) {
            self.last_size.set((width, height));
            self.area.set_size_request(width.round() as i32, height.round() as i32);
            self.window.set_default_size(width.round() as i32, height.round() as i32);
            self.window.queue_resize();
        }
        let output = self.shared.output_id.clone();
        let cfg = view.config_for(&output);
        let theme = view.theme_for(&output);
        let fullscreen = view.domain.output_has_fullscreen(&output);
        let bar_visible = bar_should_show(cfg, &output, fullscreen, self.shared.bar_hovered.get());
        let launcher_open = view.domain.panel == Panel::Launcher
            && view.domain.panel_output.as_ref() == Some(&output)
            && cfg.enabled
            && cfg.launcher.enabled;
        let osd_open = view.domain.osd.visible
            && view.domain.osd.output.as_ref() == Some(&output)
            && cfg.enabled
            && cfg.osd.enabled;

        // Keyboard mode + entry visibility are applied immediately on state
        // changes; animation only controls painting/opacity.
        {
            let mut state = self.input.borrow_mut();
            state.exclusive = launcher_open;
        }
        self.apply_keyboard_and_entry(view, launcher_open, theme);

        let layout = launcher_layout(view, &output, width, height, false);
        place_entry(&self.fixed, &self.entry, layout.search, theme, (0.0, 0.0));
        self.shared.local_origin.set((0.0, 0.0));

        let targets_changed = {
            let mut anim = self.anim.borrow_mut();
            anim.set_targets(
                if launcher_open { 1.0 } else { 0.0 },
                if osd_open { 1.0 } else { 0.0 },
                theme,
            )
        };
        if targets_changed {
            ensure_tick(&self.area, Rc::clone(&self.anim), Some(self.entry.clone()));
        }
        self.apply_input_region(view, width, height, bar_visible, launcher_open, osd_open);
        self.area.queue_draw();
    }

    fn apply_keyboard_and_entry(&self, view: &Arc<ShellView>, launcher_open: bool, theme: &Theme) {
        let was_visible = self.entry_visible.get();
        if launcher_open && !was_visible {
            let output = self.shared.output_id.clone();
            let layout = launcher_layout(view, &output, self.shared.size.get().0, self.shared.size.get().1, false);
            place_entry(&self.fixed, &self.entry, layout.search, theme, (0.0, 0.0));
            self.entry.set_text("");
            self.entry.set_opacity(0.0);
            self.entry.set_visible(true);
            self.entry_visible.set(true);
            self.window.set_keyboard_mode(KeyboardMode::Exclusive);
            schedule_entry_focus(&self.entry);
        } else if !launcher_open && was_visible {
            self.entry.set_visible(false);
            self.entry.set_opacity(1.0);
            self.entry_visible.set(false);
            self.window.set_keyboard_mode(KeyboardMode::None);
        } else if launcher_open {
            self.window.set_keyboard_mode(KeyboardMode::Exclusive);
        }
    }

    fn apply_input_region(
        &self,
        view: &Arc<ShellView>,
        width: f64,
        height: f64,
        bar_visible: bool,
        launcher_open: bool,
        osd_open: bool,
    ) {
        let output = &self.shared.output_id;
        let cfg = view.config_for(output);
        let mut rects: Vec<(i32, i32, i32, i32)> = Vec::new();
        if launcher_open {
            rects.push((0, 0, width.round() as i32, height.round() as i32));
        } else {
            if bar_visible {
                let bw = bar_width(cfg).round() as i32;
                rects.push((0, 0, bw, height.round() as i32));
            } else if cfg.enabled
                && !cfg.bar.persistent
                && cfg.bar.show_on_hover
                && !crate::layout::bar_excluded(cfg, output)
                && !view.domain.output_has_fullscreen(output)
            {
                // Thin strip to detect hover and reveal a non-persistent bar.
                let strip = border_thickness(cfg).round().max(2.0) as i32;
                rects.push((0, 0, strip, height.round() as i32));
            }
            if osd_open {
                let osd = osd_layout(view, output, width, height, false);
                rects.push((
                    osd.osd.x.floor() as i32,
                    osd.osd.y.floor() as i32,
                    osd.osd.w.ceil() as i32,
                    osd.osd.h.ceil() as i32,
                ));
            }
        }
        let mut state = self.input.borrow_mut();
        if state.applied && state.rects == rects {
            return;
        }
        if let Some(surface) = self.window.surface() {
            let region = Region::create();
            for (x, y, w, h) in &rects {
                if *w > 0 && *h > 0 {
                    let _ = region.union_rectangle(&RectangleInt::new(*x, *y, *w, *h));
                }
            }
            surface.set_input_region(Some(&region));
            surface.queue_render();
            state.rects = rects;
            state.applied = true;
        }
    }

    fn destroy(&self) {
        self.window.destroy();
    }
}

// ---------------------------------------------------------------------------
// Sized bar window (Niri topology)
// ---------------------------------------------------------------------------

struct SizedBarWindow {
    window: gtk::Window,
    area: gtk::DrawingArea,
    shared: Rc<WindowShared>,
    size: Cell<(i32, i32)>,
}

impl SizedBarWindow {
    fn new(
        monitor: &gdk::Monitor,
        output_id: OutputId,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
        icons: Rc<RefCell<IconCache>>,
        scheduler: Rc<dyn Fn()>,
        width: f64,
        height: f64,
    ) -> Self {
        let cfg = view.config_for(&output_id);
        let bar_w = bar_width(cfg);
        let window = gtk::Window::new();
        configure_layer_window(&window, monitor, "aster-bar", Layer::Top);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Right, false);
        window.set_exclusive_zone(bar_w.round() as i32);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_default_size(bar_w.round() as i32, height.round() as i32);

        let shared = WindowShared::new(
            output_id,
            WindowKind::SizedBar,
            Arc::clone(&view),
            intents,
            scheduler.clone(),
            (width, height),
        );
        let area = new_drawing_area();
        area.set_size_request(bar_w.round() as i32, height.round() as i32);
        window.set_child(Some(&area));
        attach_pointer_controllers(&area, &shared);
        {
            let sh = Rc::clone(&shared);
            let icons_draw = Rc::clone(&icons);
            area.set_draw_func(move |_area, cr, _w, _h| {
                let view = sh.view();
                let (w, h) = sh.size.get();
                let bar_w = bar_width(view.config_for(&sh.output_id));
                let progress = SceneProgress {
                    panel: 0.0,
                    osd: 0.0,
                    bar_hovered: sh.bar_hovered.get(),
                };
                let mut cache = icons_draw.borrow_mut();
                let mut ctx = DrawContext {
                    view: &view,
                    output: &sh.output_id,
                    width: bar_w,
                    height: h,
                    now: chrono::Local::now(),
                    icons: &mut cache,
                };
                let _ = w;
                draw_sized_bar_scene(cr, &mut ctx, progress);
            });
        }
        {
            let sched = scheduler.clone();
            window.connect_map(move |_| sched());
        }
        window.present();
        let this = Self {
            window,
            area,
            shared,
            size: Cell::new((bar_w.round() as i32, height.round() as i32)),
        };
        this.update(&view, width, height);
        this
    }

    fn update(&self, view: &Arc<ShellView>, width: f64, height: f64) {
        *self.shared.view.borrow_mut() = Arc::clone(view);
        self.shared.size.set((width, height));
        let cfg = view.config_for(&self.shared.output_id);
        let bar_w = bar_width(cfg).round() as i32;
        let new_size = (bar_w, height.round() as i32);
        if self.size.get() != new_size {
            self.size.set(new_size);
            self.window.set_default_size(new_size.0, new_size.1);
            self.area.set_size_request(new_size.0, new_size.1);
            self.window.set_exclusive_zone(new_size.0);
            self.window.queue_resize();
        }
        self.area.queue_draw();
    }

    fn destroy(&self) {
        self.window.destroy();
    }
}

// ---------------------------------------------------------------------------
// Sized launcher panel window (Niri topology)
// ---------------------------------------------------------------------------

struct SizedPanelWindow {
    window: gtk::Window,
    fixed: gtk::Fixed,
    area: gtk::DrawingArea,
    entry: gtk::Entry,
    shared: Rc<WindowShared>,
    anim: Rc<RefCell<AnimState>>,
    size: Cell<(i32, i32)>,
    margins: Cell<(i32, i32)>,
}

impl SizedPanelWindow {
    fn new(
        monitor: &gdk::Monitor,
        output_id: OutputId,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
        icons: Rc<RefCell<IconCache>>,
        scheduler: Rc<dyn Fn()>,
        width: f64,
        height: f64,
    ) -> Self {
        let layout = launcher_layout(&view, &output_id, width, height, false);
        let panel = layout.panel;
        let pw = panel.w.round() as i32;
        let ph = panel.h.round() as i32;
        let margin_left = panel.x.round() as i32;
        let margin_bottom = (height - panel.bottom()).round() as i32;

        let window = gtk::Window::new();
        configure_layer_window(&window, monitor, "aster-launcher", Layer::Top);
        window.set_anchor(Edge::Left, true);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Top, false);
        window.set_anchor(Edge::Right, false);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::Exclusive);
        window.set_margin(Edge::Left, margin_left);
        window.set_margin(Edge::Bottom, margin_bottom);
        window.set_default_size(pw, ph);

        let shared = WindowShared::new(
            output_id.clone(),
            WindowKind::SizedPanel,
            Arc::clone(&view),
            intents,
            scheduler.clone(),
            (width, height),
        );
        shared.local_origin.set((panel.x, panel.y));

        let fixed = gtk::Fixed::new();
        let area = new_drawing_area();
        area.set_size_request(pw, ph);
        let entry = new_search_entry(&shared);
        fixed.put(&area, 0.0, 0.0);
        fixed.put(&entry, 0.0, 0.0);
        window.set_child(Some(&fixed));
        attach_pointer_controllers(&area, &shared);
        let anim = Rc::new(RefCell::new(AnimState::new()));
        {
            let a = anim.borrow_mut();
            let _ = a;
        }
        // Start the fade-in animation.
        {
            let mut a = anim.borrow_mut();
            a.panel_progress = 0.0;
            a.panel_target = 1.0;
            a.panel_duration_ms = view
                .theme_for(&output_id)
                .tokens
                .motion
                .normal_ms
                .max(1.0);
        }
        {
            let sh = Rc::clone(&shared);
            let anim_draw = Rc::clone(&anim);
            let icons_draw = Rc::clone(&icons);
            area.set_draw_func(move |_area, cr, _w, _h| {
                let view = sh.view();
                let (w, h) = sh.size.get();
                let layout = launcher_layout(&view, &sh.output_id, w, h, false);
                let progress = anim_draw.borrow().panel_progress;
                let mut cache = icons_draw.borrow_mut();
                let mut ctx = DrawContext {
                    view: &view,
                    output: &sh.output_id,
                    width: w,
                    height: h,
                    now: chrono::Local::now(),
                    icons: &mut cache,
                };
                draw_sized_panel_scene(cr, &mut ctx, &layout, progress);
            });
        }
        {
            let sched = scheduler.clone();
            window.connect_map(move |_| sched());
        }
        window.present();

        let this = Self {
            window,
            fixed,
            area,
            entry,
            shared,
            anim,
            size: Cell::new((pw, ph)),
            margins: Cell::new((margin_left, margin_bottom)),
        };
        let theme = view.theme_for(&this.shared.output_id);
        place_entry(&this.fixed, &this.entry, layout.search, theme, (panel.x, panel.y));
        this.entry.set_text("");
        this.entry.set_visible(true);
        this.entry.set_opacity(0.0);
        schedule_entry_focus(&this.entry);
        ensure_tick(&this.area, Rc::clone(&this.anim), Some(this.entry.clone()));
        this
    }

    fn update(&self, view: &Arc<ShellView>, width: f64, height: f64) {
        *self.shared.view.borrow_mut() = Arc::clone(view);
        self.shared.size.set((width, height));
        let output = self.shared.output_id.clone();
        let layout = launcher_layout(view, &output, width, height, false);
        let panel = layout.panel;
        self.shared.local_origin.set((panel.x, panel.y));
        let pw = panel.w.round() as i32;
        let ph = panel.h.round() as i32;
        let margin_left = panel.x.round() as i32;
        let margin_bottom = (height - panel.bottom()).round() as i32;
        if self.size.get() != (pw, ph) {
            self.size.set((pw, ph));
            self.area.set_size_request(pw, ph);
            self.window.set_default_size(pw, ph);
            self.window.queue_resize();
        }
        if self.margins.get() != (margin_left, margin_bottom) {
            self.margins.set((margin_left, margin_bottom));
            self.window.set_margin(Edge::Left, margin_left);
            self.window.set_margin(Edge::Bottom, margin_bottom);
        }
        let theme = view.theme_for(&output);
        place_entry(&self.fixed, &self.entry, layout.search, theme, (panel.x, panel.y));
        if let Ok(mut anim) = self.anim.try_borrow_mut() {
            anim.panel_target = 1.0;
            anim.panel_duration_ms = theme.tokens.motion.normal_ms.max(1.0);
        }
        ensure_tick(&self.area, Rc::clone(&self.anim), Some(self.entry.clone()));
        self.area.queue_draw();
    }

    fn destroy(&self) {
        self.entry.set_visible(false);
        self.window.destroy();
    }
}

// ---------------------------------------------------------------------------
// Sized OSD window (Niri topology)
// ---------------------------------------------------------------------------

struct SizedOsdWindow {
    window: gtk::Window,
    area: gtk::DrawingArea,
    shared: Rc<WindowShared>,
    anim: Rc<RefCell<AnimState>>,
    size: Cell<(i32, i32)>,
    margins: Cell<(i32, i32)>,
}

impl SizedOsdWindow {
    fn new(
        monitor: &gdk::Monitor,
        output_id: OutputId,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
        icons: Rc<RefCell<IconCache>>,
        scheduler: Rc<dyn Fn()>,
        width: f64,
        height: f64,
    ) -> Self {
        let layout = osd_layout(&view, &output_id, width, height, false);
        let ow = layout.osd.w.round() as i32;
        let oh = layout.osd.h.round() as i32;
        let margin_right = (width - layout.osd.right()).round() as i32;
        let margin_top = layout.osd.y.round() as i32;
        let window = gtk::Window::new();
        configure_layer_window(&window, monitor, "aster-osd", Layer::Top);
        window.set_anchor(Edge::Right, true);
        window.set_anchor(Edge::Top, true);
        window.set_anchor(Edge::Left, false);
        window.set_anchor(Edge::Bottom, false);
        window.set_exclusive_zone(-1);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_margin(Edge::Right, margin_right);
        window.set_margin(Edge::Top, margin_top);
        window.set_default_size(ow, oh);

        let shared = WindowShared::new(
            output_id.clone(),
            WindowKind::SizedOsd,
            Arc::clone(&view),
            intents,
            scheduler,
            (width, height),
        );
        shared.local_origin.set((layout.osd.x, layout.osd.y));
        let area = new_drawing_area();
        area.set_size_request(ow, oh);
        window.set_child(Some(&area));
        attach_pointer_controllers(&area, &shared);
        let anim = Rc::new(RefCell::new(AnimState::new()));
        {
            let mut a = anim.borrow_mut();
            a.osd_progress = 0.0;
            a.osd_target = 1.0;
            a.osd_duration_ms = view
                .theme_for(&output_id)
                .tokens
                .motion
                .expressive_fast_effects_ms
                .max(1.0);
        }
        {
            let sh = Rc::clone(&shared);
            let anim_draw = Rc::clone(&anim);
            let icons_draw = Rc::clone(&icons);
            area.set_draw_func(move |_area, cr, _w, _h| {
                let view = sh.view();
                let (w, h) = sh.size.get();
                let layout = osd_layout(&view, &sh.output_id, w, h, false);
                let progress = anim_draw.borrow().osd_progress;
                let mut cache = icons_draw.borrow_mut();
                let mut ctx = DrawContext {
                    view: &view,
                    output: &sh.output_id,
                    width: w,
                    height: h,
                    now: chrono::Local::now(),
                    icons: &mut cache,
                };
                draw_sized_osd_scene(cr, &mut ctx, &layout, progress);
            });
        }
        window.present();
        let this = Self {
            window,
            area,
            shared,
            anim,
            size: Cell::new((ow, oh)),
            margins: Cell::new((margin_right, margin_top)),
        };
        ensure_tick(&this.area, Rc::clone(&this.anim), None);
        this
    }

    fn update(&self, view: &Arc<ShellView>, width: f64, height: f64) {
        *self.shared.view.borrow_mut() = Arc::clone(view);
        self.shared.size.set((width, height));
        let output = self.shared.output_id.clone();
        let layout = osd_layout(view, &output, width, height, false);
        self.shared.local_origin.set((layout.osd.x, layout.osd.y));
        let ow = layout.osd.w.round() as i32;
        let oh = layout.osd.h.round() as i32;
        let margin_right = (width - layout.osd.right()).round() as i32;
        let margin_top = layout.osd.y.round() as i32;
        if self.size.get() != (ow, oh) {
            self.size.set((ow, oh));
            self.area.set_size_request(ow, oh);
            self.window.set_default_size(ow, oh);
            self.window.queue_resize();
        }
        if self.margins.get() != (margin_right, margin_top) {
            self.margins.set((margin_right, margin_top));
            self.window.set_margin(Edge::Right, margin_right);
            self.window.set_margin(Edge::Top, margin_top);
        }
        self.area.queue_draw();
    }

    fn destroy(&self) {
        self.window.destroy();
    }
}

// ---------------------------------------------------------------------------
// Output bookkeeping + Ui coordinator
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MonitorInfo {
    monitor: gdk::Monitor,
    connector: Option<String>,
    width: i32,
    height: i32,
    scale: i32,
}

struct OutputEntry {
    monitor: gdk::Monitor,
    topology: SurfaceTopology,
    overlay: Option<Rc<OverlayWindow>>,
    sized_bar: Option<Rc<SizedBarWindow>>,
    sized_panel: Option<Rc<SizedPanelWindow>>,
    sized_osd: Option<Rc<SizedOsdWindow>>,
}

impl OutputEntry {
    fn destroy_all(&mut self) {
        if let Some(p) = self.sized_panel.take() {
            p.destroy();
        }
        if let Some(o) = self.sized_osd.take() {
            o.destroy();
        }
        if let Some(b) = self.sized_bar.take() {
            b.destroy();
        }
        if let Some(o) = self.overlay.take() {
            o.destroy();
        }
    }
}

pub struct Ui {
    main_loop: glib::MainLoop,
    display: gdk::Display,
    css: gtk::CssProvider,
    view: RefCell<Arc<ShellView>>,
    intents: mpsc::Sender<UiIntent>,
    icons: Rc<RefCell<IconCache>>,
    outputs: RefCell<HashMap<OutputId, OutputEntry>>,
    scheduler: Rc<dyn Fn()>,
    css_text: RefCell<String>,
}

impl Ui {
    pub fn new(
        main_loop: glib::MainLoop,
        view: Arc<ShellView>,
        intents: mpsc::Sender<UiIntent>,
    ) -> Rc<Self> {
        let display = gdk::Display::default().expect("a GDK display is required");
        let css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let icons = Rc::new(RefCell::new(IconCache::new(gtk::IconTheme::for_display(
            &display,
        ))));
        let pending = Rc::new(Cell::new(false));
        let scheduler: Rc<dyn Fn()> = Rc::new({
            let pending = Rc::clone(&pending);
            move || {
                if pending.replace(true) {
                    return;
                }
                let pending = Rc::clone(&pending);
                glib::idle_add_local_once(move || {
                    pending.set(false);
                    let ui = UI_REGISTRY.with(|cell| cell.borrow().as_ref().and_then(|w| w.upgrade()));
                    if let Some(ui) = ui {
                        ui.reconcile();
                    }
                });
            }
        });

        let ui = Rc::new(Self {
            main_loop: main_loop.clone(),
            display: display.clone(),
            css,
            view: RefCell::new(view),
            intents,
            icons,
            outputs: RefCell::new(HashMap::new()),
            scheduler: Rc::clone(&scheduler),
            css_text: RefCell::new(String::new()),
        });
        UI_REGISTRY.with(|cell| *cell.borrow_mut() = Some(Rc::downgrade(&ui)));

        // Monitor hotplug / geometry / scale notifications schedule reconcile.
        {
            let sched = Rc::clone(&scheduler);
            display.monitors().connect_items_changed(move |_m, _pos, _removed, _added| {
                sched();
            });
        }
        {
            let main_loop = main_loop.clone();
            display.connect_closed(move |_, _| main_loop.quit());
        }

        ui.update_css();
        ui.reconcile();
        ui
    }

    pub fn main_loop(&self) -> &glib::MainLoop {
        &self.main_loop
    }

    /// Called on the GTK main thread with a fresh projection.
    pub fn apply_view(&self, view: Arc<ShellView>) {
        *self.view.borrow_mut() = view;
        self.update_css();
        self.reconcile();
    }

    pub fn request_reconcile(&self) {
        (self.scheduler)();
    }

    fn current_view(&self) -> Arc<ShellView> {
        self.view.borrow().clone()
    }

    fn update_css(&self) {
        let view = self.current_view();
        let theme = view
            .domain
            .panel_output
            .as_ref()
            .map(|o| view.theme_for(o))
            .or_else(|| view.domain.focused_or_first_output().map(|o| view.theme_for(&o.id)))
            .unwrap_or(view.theme.as_ref());
        let css = build_css(theme);
        let mut text = self.css_text.borrow_mut();
        if *text != css {
            self.css.load_from_data(&css);
            *text = css;
        }
    }

    fn collect_monitors(&self) -> Vec<MonitorInfo> {
        let model = self.display.monitors();
        let n = model.n_items();
        let mut out = Vec::new();
        for i in 0..n {
            let Some(obj) = model.item(i) else { continue };
            let Ok(monitor) = obj.downcast::<gdk::Monitor>() else {
                continue;
            };
            let geom = monitor.geometry();
            out.push(MonitorInfo {
                connector: monitor.connector().map(|c| c.to_string()),
                width: geom.width(),
                height: geom.height(),
                scale: monitor.scale_factor(),
                monitor,
            });
        }
        out
    }

    fn connect_monitor_signals(&self, monitor: &gdk::Monitor) {
        let sched = Rc::clone(&self.scheduler);
        monitor.connect_geometry_notify(move |_| sched());
        let sched = Rc::clone(&self.scheduler);
        monitor.connect_scale_factor_notify(move |_| sched());
        let sched = Rc::clone(&self.scheduler);
        monitor.connect_connector_notify(move |_| sched());
    }

    /// Reconcile layer surfaces against the current GDK monitor model and
    /// domain outputs. Safe to call repeatedly; creates/destroys exactly what
    /// changed.
    pub fn reconcile(&self) {
        let view = self.current_view();
        let Some(capabilities) = view.capabilities.clone() else {
            return;
        };
        let topology = capabilities.surface_topology;
        let monitors = self.collect_monitors();

        let mut used = vec![false; monitors.len()];
        let mut assignments: Vec<(OutputId, usize)> = Vec::new();

        // 1. Preserve existing bindings whose monitor and output still exist.
        {
            let outputs = self.outputs.borrow();
            for (out_id, entry) in outputs.iter() {
                if !view.domain.outputs.contains_key(out_id) || !view.config_for(out_id).enabled {
                    continue;
                }
                if let Some(pos) = monitors.iter().position(|m| m.monitor == entry.monitor) {
                    if monitors[pos].width > 0 && monitors[pos].height > 0 {
                        used[pos] = true;
                        assignments.push((out_id.clone(), pos));
                    }
                }
            }
        }

        // 2. Bind unbound outputs to unbound valid monitors.
        let domain_ids: Vec<OutputId> = view.domain.outputs.keys().cloned().collect();
        let valid_domain_count = domain_ids
            .iter()
            .filter(|id| {
                view.domain
                    .outputs
                    .get(*id)
                    .map(|o| o.is_valid())
                    .unwrap_or(false)
                    && view.config_for(id).enabled
            })
            .count();
        for out_id in &domain_ids {
            if assignments.iter().any(|(id, _)| id == out_id) {
                continue;
            }
            if !view.config_for(out_id).enabled {
                continue;
            }
            let Some(output) = view.domain.outputs.get(out_id) else {
                continue;
            };
            let mut chosen: Option<usize> = None;
            for (i, m) in monitors.iter().enumerate() {
                if used[i] || m.width <= 0 || m.height <= 0 {
                    continue;
                }
                if let Some(conn) = &m.connector {
                    if conn.as_str() == output.name || conn.as_str() == out_id.as_str() {
                        chosen = Some(i);
                        break;
                    }
                }
            }
            if chosen.is_none() {
                for (i, m) in monitors.iter().enumerate() {
                    if used[i] || m.width <= 0 || m.height <= 0 {
                        continue;
                    }
                    if m.width == output.rect.width && m.height == output.rect.height {
                        chosen = Some(i);
                        break;
                    }
                }
            }
            if chosen.is_none() {
                let unused: Vec<usize> = monitors
                    .iter()
                    .enumerate()
                    .filter(|(i, m)| !used[*i] && m.width > 0 && m.height > 0)
                    .map(|(i, _)| i)
                    .collect();
                if unused.len() == 1 && valid_domain_count <= 1 {
                    chosen = Some(unused[0]);
                }
            }
            if let Some(i) = chosen {
                used[i] = true;
                assignments.push((out_id.clone(), i));
            }
        }

        // 3. Destroy surfaces for outputs that are gone/disabled.
        let wanted: HashSet<OutputId> = assignments.iter().map(|(id, _)| id.clone()).collect();
        {
            let mut outputs = self.outputs.borrow_mut();
            let remove: Vec<OutputId> = outputs
                .keys()
                .filter(|id| !wanted.contains(*id))
                .cloned()
                .collect();
            for id in remove {
                if let Some(mut entry) = outputs.remove(&id) {
                    entry.destroy_all();
                    tracing::info!(target: "shell.ui", output = %id, "destroyed layer surfaces for removed output");
                }
            }
        }

        // 4. Create/update surfaces for desired outputs.
        for (out_id, mon_idx) in assignments {
            let mon = monitors[mon_idx].clone();
            let w = mon.width as f64;
            let h = mon.height as f64;
            let mut outputs = self.outputs.borrow_mut();
            let is_new = !outputs.contains_key(&out_id);
            if is_new {
                outputs.insert(
                    out_id.clone(),
                    OutputEntry {
                        monitor: mon.monitor.clone(),
                        topology,
                        overlay: None,
                        sized_bar: None,
                        sized_panel: None,
                        sized_osd: None,
                    },
                );
                self.connect_monitor_signals(&mon.monitor);
                tracing::info!(
                    target: "shell.ui",
                    output = %out_id,
                    width = mon.width,
                    height = mon.height,
                    scale = mon.scale,
                    connector = ?mon.connector,
                    topology = ?topology,
                    "bound output to layer surfaces"
                );
            }
            let monitor_changed = outputs
                .get(&out_id)
                .map(|e| e.monitor != mon.monitor || e.topology != topology)
                .unwrap_or(false);
            if monitor_changed {
                if let Some(entry) = outputs.get_mut(&out_id) {
                    entry.destroy_all();
                    entry.monitor = mon.monitor.clone();
                    entry.topology = topology;
                }
                self.connect_monitor_signals(&mon.monitor);
            }
            let Some(entry) = outputs.get_mut(&out_id) else {
                continue;
            };
            match topology {
                SurfaceTopology::FullscreenOverlay => {
                    if entry.overlay.is_none() {
                        entry.overlay = Some(Rc::new(OverlayWindow::new(
                            &mon.monitor,
                            out_id.clone(),
                            Arc::clone(&view),
                            self.intents.clone(),
                            Rc::clone(&self.icons),
                            Rc::clone(&self.scheduler),
                            w,
                            h,
                        )));
                    }
                    if let Some(overlay) = &entry.overlay {
                        overlay.update(&view, w, h, mon.scale as f64);
                    }
                }
                SurfaceTopology::SizedRegions => {
                    let cfg = view.config_for(&out_id);
                    let fullscreen = view.domain.output_has_fullscreen(&out_id);
                    let hovered = entry
                        .sized_bar
                        .as_ref()
                        .map(|b| b.shared.bar_hovered.get())
                        .unwrap_or(false);
                    let bar_visible = bar_should_show(cfg, &out_id, fullscreen, hovered);
                    if bar_visible {
                        if entry.sized_bar.is_none() {
                            entry.sized_bar = Some(Rc::new(SizedBarWindow::new(
                                &mon.monitor,
                                out_id.clone(),
                                Arc::clone(&view),
                                self.intents.clone(),
                                Rc::clone(&self.icons),
                                Rc::clone(&self.scheduler),
                                w,
                                h,
                            )));
                        }
                        if let Some(bar) = &entry.sized_bar {
                            bar.update(&view, w, h);
                        }
                    } else if let Some(bar) = entry.sized_bar.take() {
                        bar.destroy();
                    }

                    let launcher_open = view.domain.panel == Panel::Launcher
                        && view.domain.panel_output.as_ref() == Some(&out_id)
                        && cfg.enabled
                        && cfg.launcher.enabled;
                    if launcher_open {
                        if entry.sized_panel.is_none() {
                            entry.sized_panel = Some(Rc::new(SizedPanelWindow::new(
                                &mon.monitor,
                                out_id.clone(),
                                Arc::clone(&view),
                                self.intents.clone(),
                                Rc::clone(&self.icons),
                                Rc::clone(&self.scheduler),
                                w,
                                h,
                            )));
                        }
                        if let Some(panel) = &entry.sized_panel {
                            panel.update(&view, w, h);
                        }
                    } else if let Some(panel) = entry.sized_panel.take() {
                        panel.destroy();
                    }

                    let osd_open = view.domain.osd.visible
                        && view.domain.osd.output.as_ref() == Some(&out_id)
                        && cfg.enabled
                        && cfg.osd.enabled;
                    if osd_open {
                        if entry.sized_osd.is_none() {
                            entry.sized_osd = Some(Rc::new(SizedOsdWindow::new(
                                &mon.monitor,
                                out_id.clone(),
                                Arc::clone(&view),
                                self.intents.clone(),
                                Rc::clone(&self.icons),
                                Rc::clone(&self.scheduler),
                                w,
                                h,
                            )));
                        }
                        if let Some(osd) = &entry.sized_osd {
                            osd.update(&view, w, h);
                        }
                    } else if let Some(osd) = entry.sized_osd.take() {
                        osd.destroy();
                    }
                }
            }
        }
    }

    /// Destroy every surface (called on shutdown).
    pub fn shutdown(&self) {
        let mut outputs = self.outputs.borrow_mut();
        for (_, mut entry) in outputs.drain() {
            entry.destroy_all();
        }
    }
}

thread_local! {
    static UI_REGISTRY: RefCell<Option<std::rc::Weak<Ui>>> = const { RefCell::new(None) };
}

fn build_css(theme: &Theme) -> String {
    let p = &theme.palette;
    let body = &theme.tokens.typography.body.small;
    let family = body.family.replace('"', "");
    let sp = p.surface_container;
    let sel = p.primary;
    format!(
        r#"
window.aster-layer {{
    background-color: rgba(0, 0, 0, 0);
    box-shadow: none;
}}
entry.aster-search {{
    background: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    outline: none;
    margin: 0;
    padding: 0;
    min-height: 0;
    min-width: 0;
    color: #{on_surface};
    caret-color: #{primary};
    font-family: "{family}";
    font-size: {px:.1}px;
    font-weight: 400;
}}
entry.aster-search:focus {{
    outline: none;
    border: none;
    box-shadow: none;
    background: none;
}}
entry.aster-search selection {{
    background-color: rgba({sr}, {sg}, {sb}, 0.45);
    color: #{on_surface};
}}
"#,
        on_surface = p.on_surface.to_hex(),
        primary = p.primary.to_hex(),
        px = body.size_px,
        sr = sel.r,
        sg = sel.g,
        sb = sel.b,
    ) + &format!("/* surface container ref: {} */", sp.to_hex())
}
