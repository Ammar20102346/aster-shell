//! Pure geometry for bar entries, launcher panel, OSD and hit testing.
//! All coordinates are logical pixels relative to the output / surface.

use aster_config::schema::{BarWorkspaceDisplay, ShellConfig};
use aster_core::{OutputId, WindowId, WorkspaceId};
use regex::Regex;

use crate::theme::Theme;
use crate::view::ShellView;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn inset(&self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }
}

pub fn scaled_token(base: f64, scale: f64) -> f64 {
    (base * if scale.is_finite() { scale.max(0.0) } else { 1.0 }).trunc()
}

/// Inner bar entry width (upstream `sizes.bar.innerWidth`).
pub const BAR_INNER_WIDTH: f64 = 40.0;
pub const LAUNCHER_ITEM_WIDTH: f64 = 600.0;
pub const LAUNCHER_ITEM_HEIGHT: f64 = 57.0;
const OSD_TRACK_WIDTH: f64 = 30.0;
const OSD_TRACK_HEIGHT: f64 = 150.0;

/// Outer bar width: `innerWidth + 2 * max(padding.small, border.thickness)`.
pub fn bar_width(cfg: &ShellConfig) -> f64 {
    let padding_small = scaled_token(8.0, cfg.appearance.padding.scale);
    let pad = padding_small.max(cfg.border.clamped_thickness() as f64);
    BAR_INNER_WIDTH + 2.0 * pad
}

pub fn border_thickness(cfg: &ShellConfig) -> f64 {
    cfg.border.clamped_thickness() as f64
}

pub fn bar_excluded(cfg: &ShellConfig, output: &OutputId) -> bool {
    cfg.bar.excluded_screens.iter().any(|pattern| match Regex::new(pattern) {
        Ok(re) => re.is_match(output.as_str()),
        Err(_) => false,
    })
}

/// Whether the bar should be shown on an output given hover/fullscreen state.
pub fn bar_should_show(cfg: &ShellConfig, output: &OutputId, fullscreen: bool, hovered: bool) -> bool {
    if fullscreen || bar_excluded(cfg, output) {
        return false;
    }
    cfg.bar.persistent || (cfg.bar.show_on_hover && hovered)
}

pub fn text_line_height(px: f64) -> f64 {
    (px * 1.3).max(1.0)
}

pub fn active_window_title(view: &ShellView, cfg: &ShellConfig) -> String {
    let raw = view
        .domain
        .focused_window()
        .map(|w| w.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Desktop".into());
    if cfg.bar.active_window.compact {
        let separators = [" - ", " — ", " – "];
        let mut best: Option<(usize, usize)> = None;
        for sep in separators {
            if let Some(pos) = raw.rfind(sep) {
                let end = pos + sep.len();
                if best.map(|(p, _)| pos > p).unwrap_or(true) {
                    best = Some((pos, end));
                }
            }
        }
        if let Some((_, end)) = best {
            let suffix = raw[end..].trim();
            if !suffix.is_empty() {
                return suffix.to_string();
            }
        }
    }
    raw
}

#[derive(Clone, Debug)]
pub struct MiniIconLayout {
    pub rect: RectF,
    pub label: String,
    pub window: WindowId,
}

#[derive(Clone, Debug)]
pub struct WorkspaceSlotLayout {
    pub workspace_id: WorkspaceId,
    pub display_name: String,
    pub index: i32,
    pub active: bool,
    pub focused: bool,
    pub occupied: bool,
    /// False for a synthetic unoccupied slot that has no compositor workspace.
    pub exists: bool,
    /// Whether clicking this slot should dispatch a focus command.
    pub clickable: bool,
    pub rect: RectF,
    /// 32x32 indicator box inside the slot.
    pub indicator: RectF,
    pub mini_icons: Vec<MiniIconLayout>,
}

#[derive(Clone, Debug)]
pub struct WorkspacesLayout {
    pub rect: RectF,
    pub slots: Vec<WorkspaceSlotLayout>,
}

#[derive(Clone, Debug)]
pub struct ClockLayout {
    pub rect: RectF,
}

#[derive(Clone, Debug)]
pub struct StatusIconsLayout {
    pub rect: RectF,
    pub audio: Option<RectF>,
}

#[derive(Clone, Debug)]
pub struct BarLayout {
    pub bar: RectF,
    pub logo: Option<RectF>,
    pub workspaces: Option<WorkspacesLayout>,
    pub active_window: Option<RectF>,
    pub clock: Option<ClockLayout>,
    pub status_icons: Option<StatusIconsLayout>,
}

impl BarLayout {
    pub fn active_workspace_slot(&self) -> Option<&WorkspaceSlotLayout> {
        self.workspaces
            .as_ref()
            .and_then(|w| w.slots.iter().find(|s| s.active || s.focused))
    }
}

#[derive(Clone, Debug)]
pub struct LauncherLayout {
    /// Panel rectangle in output coordinates.
    pub panel: RectF,
    pub search: RectF,
    pub list: RectF,
    /// Visible row rectangles (global indices `visible_start + i`).
    pub rows: Vec<RectF>,
    pub visible_start: usize,
    pub empty: bool,
    pub empty_reason: EmptyReason,
    pub notice: Option<RectF>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyReason {
    None,
    NoResults,
    SourceUnavailable,
}

#[derive(Clone, Debug)]
pub struct OsdLayout {
    pub osd: RectF,
    pub track: RectF,
    pub handle: RectF,
    pub fill: RectF,
    pub fraction: f64,
}

pub fn launcher_padding(theme: &Theme) -> f64 {
    theme.tokens.padding.large as f64
}

pub fn launcher_search_height(theme: &Theme) -> f64 {
    let vpad = ((theme.tokens.padding.medium + theme.tokens.padding.large) / 2.0).round();
    (theme.tokens.typography.body.small.size_px as f64 * 1.35 + 2.0 * vpad as f64).round()
}

pub fn launcher_row_gap(theme: &Theme) -> f64 {
    theme.tokens.spacing.small as f64
}

/// Compute the launcher panel geometry for an output. `frame` is the output
/// rectangle in its own logical coordinates (`x=0,y=0` for a sized surface).
pub fn launcher_layout(
    view: &ShellView,
    output: &OutputId,
    frame_w: f64,
    frame_h: f64,
    frame_is_local: bool,
) -> LauncherLayout {
    let cfg = view.config_for(output);
    let theme = view.theme_for(output);
    let padding = launcher_padding(theme);
    let border = border_thickness(cfg);
    let bar_w = bar_width(cfg);
    let search_h = launcher_search_height(theme);
    let row_h = LAUNCHER_ITEM_HEIGHT;
    let row_gap = launcher_row_gap(theme);
    let bottom_gap = (padding - border).clamp(0.0, padding);

    let total_items = view.domain.launcher.items.len();
    let max_shown = cfg.launcher.max_shown.max(1) as usize;
    let selected = view.domain.launcher.selected.min(total_items.saturating_sub(1));

    let content_x0 = if frame_is_local { 0.0 } else { bar_w };
    let content_x1 = if frame_is_local { frame_w } else { frame_w - border };
    let content_w = (content_x1 - content_x0).max(0.0);
    let max_panel_w = (content_w - 2.0 * border).max(200.0);
    let panel_w = (LAUNCHER_ITEM_WIDTH + 2.0 * padding).min(max_panel_w);

    let max_panel_h = (frame_h - 2.0 * border).max(120.0);
    let available_list_h = (max_panel_h - search_h - 2.0 * padding - bottom_gap).max(0.0);
    let max_fit_rows = if available_list_h >= row_h {
        (((available_list_h + row_gap) / (row_h + row_gap)).floor() as usize).max(1)
    } else {
        0
    };
    let cap_rows = max_shown.min(max_fit_rows.max(1));
    let visible_count = total_items.min(cap_rows);
    let empty = visible_count == 0;

    let empty_h = 84.0_f64.min(available_list_h.max(40.0));
    let list_h = if empty {
        empty_h
    } else {
        (row_h + row_gap) * visible_count as f64 - row_gap
    };
    let panel_h = (list_h + search_h + 2.0 * padding + bottom_gap).min(max_panel_h);
    let panel_x = content_x0 + (content_w - panel_w) / 2.0;
    let panel_y = frame_h - border - panel_h;
    let panel = RectF::new(panel_x, panel_y, panel_w, panel_h);
    let search = RectF::new(
        panel_x + padding,
        panel_y + panel_h - bottom_gap - search_h,
        panel_w - 2.0 * padding,
        search_h,
    );
    let list = RectF::new(
        panel_x + padding,
        panel_y + padding,
        panel_w - 2.0 * padding,
        list_h,
    );

    let visible_start = if total_items <= cap_rows {
        0
    } else {
        configured_start(selected, total_items, cap_rows)
    };
    let mut rows = Vec::with_capacity(visible_count.max(1));
    for i in 0..visible_count {
        let y = list.y + i as f64 * (row_h + row_gap);
        rows.push(RectF::new(list.x, y, list.w, row_h));
    }
    let empty_reason = if !empty {
        EmptyReason::None
    } else if view.desktop_entry_count == 0 {
        EmptyReason::SourceUnavailable
    } else {
        EmptyReason::NoResults
    };
    let notice = view.domain.launcher.notice.as_ref().map(|_| {
        RectF::new(
            panel.x + padding,
            panel.y + panel.h - bottom_gap - search_h - padding + 2.0,
            panel.w - 2.0 * padding,
            text_line_height(theme.tokens.typography.body.small.size_px as f64),
        )
    });
    LauncherLayout {
        panel,
        search,
        list,
        rows,
        visible_start,
        empty,
        empty_reason,
        notice,
    }
}

fn configured_start(selected: usize, total: usize, cap: usize) -> usize {
    if total <= cap {
        return 0;
    }
    let start = selected.saturating_sub(cap.saturating_sub(1));
    start.min(total - cap)
}

pub fn osd_layout(view: &ShellView, output: &OutputId, frame_w: f64, frame_h: f64, local: bool) -> OsdLayout {
    let cfg = view.config_for(output);
    let theme = view.theme_for(output);
    let padding = theme.tokens.padding.large as f64;
    let border = border_thickness(cfg);
    let osd_w = OSD_TRACK_WIDTH + 2.0 * padding;
    let osd_h = OSD_TRACK_HEIGHT + 2.0 * padding;
    let (x, y) = if local {
        (0.0, 0.0)
    } else {
        (frame_w - border - osd_w, ((frame_h - osd_h) / 2.0).round())
    };
    let osd = RectF::new(x, y, osd_w, osd_h);
    let track = RectF::new(x + padding, y + padding, OSD_TRACK_WIDTH, OSD_TRACK_HEIGHT);
    let max_volume = cfg.services.max_volume.max(0.01);
    let fraction = (view.domain.osd.volume / max_volume).clamp(0.0, 1.0);
    let handle_h = OSD_TRACK_WIDTH;
    let handle_y = track.y + (1.0 - fraction) * (track.h - handle_h);
    let handle = RectF::new(track.x, handle_y, OSD_TRACK_WIDTH, handle_h);
    let fill = RectF::new(track.x, handle_y, OSD_TRACK_WIDTH, (track.bottom() - handle_y).max(0.0));
    OsdLayout {
        osd,
        track,
        handle,
        fill,
        fraction,
    }
}

pub fn osd_size(view: &ShellView, output: &OutputId) -> (f64, f64) {
    let theme = view.theme_for(output);
    let padding = theme.tokens.padding.large as f64;
    (OSD_TRACK_WIDTH + 2.0 * padding, OSD_TRACK_HEIGHT + 2.0 * padding)
}

pub fn bar_layout(view: &ShellView, output: &OutputId, _frame_w: f64, frame_h: f64) -> BarLayout {
    let cfg = view.config_for(output);
    let theme = view.theme_for(output);
    let tokens = &theme.tokens;
    let bar_w = bar_width(cfg);
    let bar = RectF::new(0.0, 0.0, bar_w, frame_h);
    let v_pad = tokens.padding.large as f64;
    let spacing = tokens.spacing.medium as f64;

    let enabled_ids: Vec<&str> = cfg
        .bar
        .entries
        .iter()
        .filter(|e| e.enabled)
        .map(|e| e.id.as_str())
        .filter(|id| {
            matches!(
                *id,
                "logo" | "workspaces" | "spacer" | "activeWindow" | "clock" | "statusIcons"
            )
        })
        .collect();
    if enabled_ids.is_empty() {
        return BarLayout {
            bar,
            logo: None,
            workspaces: None,
            active_window: None,
            clock: None,
            status_icons: None,
        };
    }
    let n = enabled_ids.len() as f64;

    let logo_size = (tokens.typography.body.large.size_px as f64 * 1.2).round().max(18.0);
    let clock_h = clock_height(cfg, theme);
    let audio_enabled = cfg
        .bar
        .status_icons
        .iter()
        .any(|e| e.enabled && e.id == "audio");
    let status_h = if audio_enabled {
        tokens.typography.icon.medium_px as f64 + 2.0 * tokens.padding.small as f64
    } else {
        0.0
    };
    let workspaces_placeholder = compute_workspaces_layout(
        view,
        output,
        cfg,
        theme,
        RectF::new((bar_w - BAR_INNER_WIDTH) / 2.0, 0.0, BAR_INNER_WIDTH, 0.0),
    );
    let workspaces_h = workspaces_placeholder.map(|w| w.rect.h).unwrap_or(0.0);
    // Recompute is cheap; keep only the height for sizing and compute final after y positions.
    let _ = workspaces_placeholder;

    let logo_h = logo_size;
    let spacer_count = enabled_ids.iter().filter(|id| **id == "spacer").count();

    // Heights of fixed non-active entries.
    let fixed_non_active: f64 = enabled_ids
        .iter()
        .filter_map(|id| match *id {
            "logo" => Some(logo_h),
            "workspaces" => Some(workspaces_h),
            "clock" => Some(clock_h),
            "statusIcons" if audio_enabled => Some(status_h),
            _ => None,
        })
        .sum();
    let has_active = enabled_ids.contains(&"activeWindow");
    let icon_h = tokens.typography.icon.medium_px as f64;
    let title_px = tokens.typography.body.small.size_px as f64;
    let gap_small = tokens.spacing.small as f64;
    let active_title = active_window_title(view, cfg);
    let desired_title_len = active_title.chars().count() as f64 * (title_px * 0.62 + 1.4);
    let base_used = 2.0 * v_pad + spacing * (n - 1.0) + fixed_non_active;
    let available_for_active = (frame_h - base_used).max(0.0);
    let active_h = if has_active {
        if available_for_active > icon_h + gap_small {
            let max_title = available_for_active - icon_h - gap_small;
            let title_len = desired_title_len.min(max_title);
            icon_h + gap_small + title_len
        } else {
            icon_h
        }
    } else {
        0.0
    };
    let leftover = (frame_h - base_used - active_h).max(0.0);
    let spacer_h = if spacer_count > 0 {
        leftover / spacer_count as f64
    } else {
        0.0
    };

    let mut y = v_pad;
    let mut logo = None;
    let mut workspaces = None;
    let mut active_window = None;
    let mut clock = None;
    let mut status_icons = None;

    for id in &enabled_ids {
        let h = match *id {
            "logo" => logo_h,
            "workspaces" => workspaces_h,
            "spacer" => spacer_h,
            "activeWindow" => active_h,
            "clock" => clock_h,
            "statusIcons" if audio_enabled => status_h,
            "statusIcons" => 0.0,
            _ => 0.0,
        };
        match *id {
            "logo" => {
                let x = (bar_w - logo_size) / 2.0;
                logo = Some(RectF::new(x, y, logo_size, logo_size));
            }
            "workspaces" => {
                let base = RectF::new((bar_w - BAR_INNER_WIDTH) / 2.0, y, BAR_INNER_WIDTH, h);
                workspaces = compute_workspaces_layout(view, output, cfg, theme, base);
            }
            "activeWindow" => {
                let w = BAR_INNER_WIDTH;
                active_window = Some(RectF::new((bar_w - w) / 2.0, y, w, h));
            }
            "clock" => {
                let w = BAR_INNER_WIDTH.max(clock_text_width(cfg, theme));
                clock = Some(ClockLayout {
                    rect: RectF::new((bar_w - w) / 2.0, y, w, h),
                });
            }
            "statusIcons" if audio_enabled => {
                let w = BAR_INNER_WIDTH;
                let r = RectF::new((bar_w - w) / 2.0, y, w, h);
                status_icons = Some(StatusIconsLayout {
                    rect: r,
                    audio: Some(r),
                });
            }
            _ => {}
        }
        y += h + spacing;
    }

    BarLayout {
        bar,
        logo,
        workspaces,
        active_window,
        clock,
        status_icons,
    }
}

fn clock_hour_px(theme: &Theme) -> f64 {
    theme.tokens.typography.body.small.size_px as f64 * 1.1
}

fn clock_content_width(cfg: &ShellConfig, theme: &Theme) -> f64 {
    let _ = cfg;
    let px = clock_hour_px(theme);
    // "00:00" width estimate used to keep the clock pill at least one inner width.
    px * 2.0 * 0.62 + 4.0
}

fn clock_text_width(cfg: &ShellConfig, theme: &Theme) -> f64 {
    let _ = cfg;
    clock_content_width(cfg, theme).max(BAR_INNER_WIDTH)
}

fn clock_height(cfg: &ShellConfig, theme: &Theme) -> f64 {
    let tokens = &theme.tokens;
    let bg_pad = if cfg.bar.clock.background {
        tokens.padding.medium as f64
    } else {
        tokens.padding.extra_small as f64
    };
    let px = clock_hour_px(theme);
    let line = text_line_height(px);
    let small = text_line_height(tokens.typography.body.small.size_px as f64 * 0.9);
    let gap = tokens.spacing.extra_small as f64;
    let mut content = 0.0;
    if cfg.bar.clock.show_icon {
        content += 18.0 + gap;
    }
    if cfg.bar.clock.show_date {
        content += small + line + 1.0 + gap * 2.0 + gap;
    }
    content += line + line; // hour + minute
    if cfg.bar.clock.show_seconds {
        content += line;
    }
    content.round() + 2.0 * bg_pad
}

fn compute_workspaces_layout(
    view: &ShellView,
    output: &OutputId,
    cfg: &ShellConfig,
    theme: &Theme,
    base: RectF,
) -> Option<WorkspacesLayout> {
    let ws_cfg = &cfg.bar.workspaces;
    let shown = ws_cfg.shown.max(1) as usize;
    let tokens = &theme.tokens;
    let pad_xs = tokens.padding.extra_small as f64;
    let gap_xs = tokens.spacing.extra_small as f64;
    let item_size = BAR_INNER_WIDTH - scaled_token(8.0, cfg.appearance.padding.scale);
    let item_size = item_size.max(16.0);
    let mini_size = 10.0;
    let mini_gap = 2.0;

    let actual: Vec<&aster_core::Workspace> = if ws_cfg.per_monitor {
        view.domain.workspaces_for_output(output)
    } else {
        let mut all: Vec<&aster_core::Workspace> = view
            .domain
            .workspaces
            .values()
            .filter(|w| !w.special)
            .collect();
        all.sort_by(|a, b| {
            a.index
                .unwrap_or(i32::MAX)
                .cmp(&b.index.unwrap_or(i32::MAX))
                .then_with(|| a.name.cmp(&b.name))
        });
        all
    };
    let active_ws = view
        .domain
        .active_workspace_for_output(output)
        .map(|w| w.id.clone());
    let active_index = active_ws
        .as_ref()
        .and_then(|id| view.domain.workspaces.get(id))
        .and_then(|w| w.index);
    let active_is_numeric = active_ws
        .as_ref()
        .and_then(|id| view.domain.workspaces.get(id))
        .map(|w| w.name.parse::<i32>().is_ok())
        .unwrap_or(true);

    struct SlotSource {
        id: WorkspaceId,
        display: String,
        index: i32,
        active: bool,
        focused: bool,
        occupied: bool,
        exists: bool,
        clickable: bool,
    }
    let mut sources: Vec<SlotSource> = Vec::new();
    if ws_cfg.show_unoccupied && active_is_numeric {
        let group_offset = if let Some(idx) = active_index.filter(|i| *i > 0) {
            (((idx - 1) as usize) / shown) * shown
        } else {
            0
        };
        for n in 0..shown {
            let number = (group_offset + n + 1) as i32;
            if let Some(ws) = actual
                .iter()
                .find(|w| w.index == Some(number) || w.name == number.to_string())
            {
                sources.push(SlotSource {
                    id: ws.id.clone(),
                    display: ws.name.clone(),
                    index: number,
                    active: ws.active,
                    focused: ws.focused,
                    occupied: ws.occupied,
                    exists: true,
                    clickable: true,
                });
            } else {
                let id = WorkspaceId::new(number.to_string());
                sources.push(SlotSource {
                    id,
                    display: number.to_string(),
                    index: number,
                    active: active_index == Some(number),
                    focused: active_index == Some(number),
                    occupied: false,
                    exists: false,
                    clickable: matches!(view.domain.compositor, Some(aster_core::CompositorKind::Hyprland)),
                });
            }
        }
    } else {
        // Real workspaces only (or named active workspace).
        let mut list: Vec<&aster_core::Workspace> = if ws_cfg.show_unoccupied {
            actual.clone()
        } else {
            actual
                .iter()
                .copied()
                .filter(|w| w.occupied || w.active || w.focused)
                .collect()
        };
        if list.is_empty() {
            list = actual.clone();
        }
        let mut selected_pos = list
            .iter()
            .position(|w| active_ws.as_ref() == Some(&w.id))
            .unwrap_or(0);
        if list.len() > shown {
            let start = selected_pos
                .saturating_sub(shown.saturating_sub(1))
                .min(list.len() - shown);
            list = list[start..start + shown].to_vec();
            selected_pos = selected_pos.saturating_sub(start);
        }
        let _ = selected_pos;
        for ws in list {
            sources.push(SlotSource {
                id: ws.id.clone(),
                display: ws.name.clone(),
                index: ws.index.unwrap_or(0),
                active: ws.active,
                focused: ws.focused,
                occupied: ws.occupied,
                exists: true,
                clickable: true,
            });
        }
    }

    let mut slots: Vec<WorkspaceSlotLayout> = Vec::with_capacity(sources.len());
    let mut total_h = 2.0 * pad_xs;
    if !sources.is_empty() {
        total_h += gap_xs * (sources.len() - 1) as f64;
    }
    let windows_by_ws = |ws_id: &WorkspaceId| -> Vec<&aster_core::Window> {
        view.domain
            .windows
            .values()
            .filter(|w| w.workspace.as_ref() == Some(ws_id))
            .collect()
    };
    // First pass: calculate heights.
    let mut heights = Vec::with_capacity(sources.len());
    for src in &sources {
        let windows = windows_by_ws(&src.id);
        let max_icons = ws_cfg.max_window_icons.max(0) as usize;
        let mini_count = if ws_cfg.show_windows {
            windows.len().min(max_icons)
        } else {
            0
        };
        let mini_h = if mini_count > 0 {
            gap_xs + mini_count as f64 * mini_size + (mini_count - 1) as f64 * mini_gap
        } else {
            0.0
        };
        heights.push(item_size + mini_h);
    }
    total_h += heights.iter().sum::<f64>();
    let pill_h = total_h.max(2.0 * pad_xs);
    let pill = RectF::new(base.x, base.y, BAR_INNER_WIDTH, pill_h);

    let mut y = pill.y + pad_xs;
    for (i, src) in sources.iter().enumerate() {
        let h = heights[i];
        let slot_x = pill.x + (BAR_INNER_WIDTH - item_size) / 2.0;
        let rect = RectF::new(slot_x, y, item_size, h);
        let indicator = RectF::new(slot_x, y, item_size, item_size);
        let windows = windows_by_ws(&src.id);
        let max_icons = ws_cfg.max_window_icons.max(0) as usize;
        let mut mini_icons = Vec::new();
        if ws_cfg.show_windows {
            for (j, win) in windows.iter().take(max_icons).enumerate() {
                let label = win
                    .app_id
                    .chars()
                    .find(|c| c.is_alphanumeric())
                    .map(|c| c.to_ascii_uppercase().to_string())
                    .unwrap_or_else(|| "•".into());
                let mx = slot_x + (item_size - mini_size) / 2.0;
                let my = y + item_size + gap_xs + j as f64 * (mini_size + mini_gap);
                mini_icons.push(MiniIconLayout {
                    rect: RectF::new(mx, my, mini_size, mini_size),
                    label,
                    window: win.id.clone(),
                });
            }
        }
        slots.push(WorkspaceSlotLayout {
            workspace_id: src.id.clone(),
            display_name: src.display.clone(),
            index: src.index,
            active: src.active,
            focused: src.focused,
            occupied: src.occupied,
            exists: src.exists,
            clickable: src.clickable,
            rect,
            indicator,
            mini_icons,
        });
        y += h + gap_xs;
    }

    Some(WorkspacesLayout { rect: pill, slots })
}

/// Whether workspace text display should use text instead of shapes (kept for
/// rendering decisions and tests).
pub fn workspace_uses_text(cfg: &ShellConfig) -> bool {
    matches!(cfg.bar.workspaces.display_type, BarWorkspaceDisplay::Text)
}
