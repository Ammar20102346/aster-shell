// Cairo drawing calls report status through the context; per-call Result
// values are intentionally ignored while drawing (errors stay sticky on the
// Cairo context).
#![allow(unused_must_use)]

//! Cairo/Pango rendering for the shell. Every function here is pure with
//! respect to widget state: it reads an immutable `ShellView` plus ephemeral
//! animation progress, so it can be snapshot-tested without a compositor.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::rc::Rc;

use cairo::{Context, FillRule, Format, ImageSurface, Operator};
use gtk4 as gtk;
use gtk::gio::prelude::FileExt;
use aster_core::tokens::{CubicBezier, Rgba};
use aster_core::{AudioState, HealthState, OutputId};

use crate::layout::{
    BarLayout, EmptyReason, LauncherLayout, OsdLayout, RectF, active_window_title, bar_layout,
    bar_should_show, bar_width, border_thickness, launcher_layout, osd_layout, text_line_height,
};
use crate::theme::Theme;
use crate::view::ShellView;

// ---------------------------------------------------------------------------
// Icon cache (real application icons via the GTK icon theme + gdk-pixbuf)
// ---------------------------------------------------------------------------

pub struct IconCache {
    theme: Option<gtk::IconTheme>,
    cache: HashMap<(String, i32), Option<Rc<ImageSurface>>>,
}

impl IconCache {
    pub fn new(theme: gtk::IconTheme) -> Self {
        Self {
            theme: Some(theme),
            cache: HashMap::new(),
        }
    }

    pub fn empty() -> Self {
        Self {
            theme: None,
            cache: HashMap::new(),
        }
    }

    /// Returns a Cairo surface for an icon name (or absolute file path).
    /// Missing icons return `None`; callers draw their explicit fallback tile.
    pub fn get(&mut self, name: &str, logical_size: i32) -> Option<Rc<ImageSurface>> {
        let name = name.trim();
        if name.is_empty() || logical_size <= 0 {
            return None;
        }
        let key = (name.to_string(), logical_size);
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }
        let loaded = self.load(name, logical_size);
        self.cache.insert(key, loaded.clone());
        loaded
    }

    fn load(&self, name: &str, logical_size: i32) -> Option<Rc<ImageSurface>> {
        // 2x asset for crisp fractional/HiDPI rendering.
        let pixel_size = (logical_size * 2).clamp(16, 256);
        let path: std::path::PathBuf = if name.starts_with('/') {
            std::path::PathBuf::from(name)
        } else {
            let theme = self.theme.as_ref()?;
            let paintable = theme.lookup_icon(
                name,
                &[],
                logical_size,
                2,
                gtk::TextDirection::Ltr,
                gtk::IconLookupFlags::empty(),
            );
            paintable.file()?.path()?
        };
        let pixbuf =
            gdk_pixbuf::Pixbuf::from_file_at_scale(&path, pixel_size, pixel_size, true).ok()?;
        pixbuf_to_image_surface(&pixbuf).map(Rc::new)
    }
}

fn pixbuf_to_image_surface(pixbuf: &gdk_pixbuf::Pixbuf) -> Option<ImageSurface> {
    let width = pixbuf.width();
    let height = pixbuf.height();
    let channels = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    if width <= 0 || height <= 0 || channels < 3 {
        return None;
    }
    let bytes = pixbuf.read_pixel_bytes();
    let data: &[u8] = bytes.as_ref();
    if data.len() < stride * height as usize {
        return None;
    }
    let mut surface = ImageSurface::create(Format::ARgb32, width, height).ok()?;
    let out_stride = surface.stride() as usize;
    {
        let mut out = surface.data().ok()?;
        let out_slice: &mut [u8] = &mut out;
        for y in 0..height as usize {
            let row = y * stride;
            let out_row = y * out_stride;
            for x in 0..width as usize {
                let i = row + x * channels;
                let (r, g, b, a) = if channels >= 4 {
                    (
                        data[i] as u32,
                        data[i + 1] as u32,
                        data[i + 2] as u32,
                        data[i + 3] as u32,
                    )
                } else {
                    (data[i] as u32, data[i + 1] as u32, data[i + 2] as u32, 255)
                };
                let pr = ((r * a + 127) / 255) as u8;
                let pg = ((g * a + 127) / 255) as u8;
                let pb = ((b * a + 127) / 255) as u8;
                let o = out_row + x * 4;
                // little-endian ARGB32: B, G, R, A (premultiplied)
                out_slice[o] = pb;
                out_slice[o + 1] = pg;
                out_slice[o + 2] = pr;
                out_slice[o + 3] = a as u8;
            }
        }
    }
    surface.mark_dirty();
    Some(surface)
}

// ---------------------------------------------------------------------------
// Basic helpers
// ---------------------------------------------------------------------------

pub fn set_source(cr: &Context, c: Rgba) {
    cr.set_source_rgba(
        c.r as f64 / 255.0,
        c.g as f64 / 255.0,
        c.b as f64 / 255.0,
        c.a as f64 / 255.0,
    );
}

pub fn rounded_rect_path(cr: &Context, x: f64, y: f64, w: f64, h: f64, tl: f64, tr: f64, br: f64, bl: f64) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let rmax = w.min(h) / 2.0;
    let tl = tl.clamp(0.0, rmax);
    let tr = tr.clamp(0.0, rmax);
    let br = br.clamp(0.0, rmax);
    let bl = bl.clamp(0.0, rmax);
    cr.new_sub_path();
    cr.arc(x + w - tr, y + tr, tr, -PI / 2.0, 0.0);
    cr.arc(x + w - br, y + h - br, br, 0.0, PI / 2.0);
    cr.arc(x + bl, y + h - bl, bl, PI / 2.0, PI);
    cr.arc(x + tl, y + tl, tl, PI, 1.5 * PI);
    cr.close_path();
}

fn fill_rounded(cr: &Context, r: RectF, radii: (f64, f64, f64, f64), color: Rgba) {
    if r.w <= 0.0 || r.h <= 0.0 || color.a == 0 {
        return;
    }
    cr.save();
    cr.new_path();
    rounded_rect_path(cr, r.x, r.y, r.w, r.h, radii.0, radii.1, radii.2, radii.3);
    set_source(cr, color);
    cr.fill();
    cr.restore();
}

fn fill_pill(cr: &Context, r: RectF, color: Rgba) {
    let radius = r.h.min(r.w) / 2.0;
    fill_rounded(cr, r, (radius, radius, radius, radius), color);
}

fn fill_circle(cr: &Context, cx: f64, cy: f64, radius: f64, color: Rgba) {
    cr.save();
    cr.new_path();
    cr.arc(cx, cy, radius.max(0.0), 0.0, 2.0 * PI);
    set_source(cr, color);
    cr.fill();
    cr.restore();
}

fn stroke_line(cr: &Context, x1: f64, y1: f64, x2: f64, y2: f64, width: f64, color: Rgba) {
    cr.save();
    cr.set_line_width(width);
    cr.set_line_cap(cairo::LineCap::Round);
    set_source(cr, color);
    cr.move_to(x1, y1);
    cr.line_to(x2, y2);
    cr.stroke();
    cr.restore();
}

/// Soft drop shadow approximating `MultiEffect` blur without a full-screen
/// shader. Seven low-alpha inflated rounded rectangles are cheap and blur-safe.
fn draw_shadow(cr: &Context, r: RectF, radius: f64, color: Rgba, spread: f64, offset_y: f64) {
    let steps = 7;
    for i in (1..=steps).rev() {
        let t = i as f64 / steps as f64;
        let grow = spread * t;
        let rect = RectF::new(r.x - grow, r.y - grow + offset_y, r.w + grow * 2.0, r.h + grow * 2.0);
        let rad = radius + grow;
        let alpha = color.alpha_f32() * (1.0 - t as f32) * 0.16;
        if alpha <= 0.001 {
            continue;
        }
        fill_rounded(cr, rect, (rad, rad, rad, rad), color.with_alpha(alpha));
    }
}

fn map_weight(weight: u16) -> pango::Weight {
    match weight {
        0..=149 => pango::Weight::Thin,
        150..=249 => pango::Weight::Ultralight,
        250..=349 => pango::Weight::Light,
        350..=449 => pango::Weight::Normal,
        450..=549 => pango::Weight::Medium,
        550..=649 => pango::Weight::Semibold,
        650..=749 => pango::Weight::Bold,
        750..=849 => pango::Weight::Ultrabold,
        850..=949 => pango::Weight::Heavy,
        _ => pango::Weight::Ultraheavy,
    }
}

pub struct TextSpec<'a> {
    pub family: &'a str,
    pub px: f64,
    pub weight: u16,
    pub italic: bool,
    pub letter_spacing: f64,
}

fn make_layout(
    cr: &Context,
    text: &str,
    spec: &TextSpec,
    max_width: Option<f64>,
    ellipsize: bool,
) -> pango::Layout {
    let layout = pangocairo::functions::create_layout(cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family(spec.family);
    desc.set_absolute_size(spec.px as f64 * pango::SCALE as f64);
    desc.set_weight(map_weight(spec.weight));
    desc.set_style(if spec.italic {
        pango::Style::Italic
    } else {
        pango::Style::Normal
    });
    layout.set_font_description(Some(&desc));
    if spec.letter_spacing.abs() > 0.001 {
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrInt::new_letter_spacing(
            (spec.letter_spacing * pango::SCALE as f64) as i32,
        ));
        layout.set_attributes(Some(&attrs));
    }
    layout.set_text(text);
    layout.set_single_paragraph_mode(true);
    if let Some(width) = max_width {
        layout.set_width((width.max(0.0) * pango::SCALE as f64) as i32);
        if ellipsize {
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_wrap(pango::WrapMode::Char);
        }
    }
    layout
}

pub fn measure_text(cr: &Context, text: &str, spec: &TextSpec) -> (f64, f64) {
    let layout = make_layout(cr, text, spec, None, false);
    let (_ink, logical) = layout.pixel_extents();
    (logical.width() as f64, logical.height() as f64)
}

/// Draw text with its layout box top-left at (x, y). Returns the logical size.
pub fn draw_text(
    cr: &Context,
    text: &str,
    x: f64,
    y: f64,
    spec: &TextSpec,
    color: Rgba,
    max_width: Option<f64>,
    ellipsize: bool,
    align: pango::Alignment,
) -> (f64, f64) {
    let layout = make_layout(cr, text, spec, max_width, ellipsize);
    if max_width.is_some() {
        layout.set_alignment(align);
    }
    let (_ink, logical) = layout.pixel_extents();
    cr.save();
    set_source(cr, color);
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, &layout);
    cr.restore();
    (logical.width() as f64, logical.height() as f64)
}

// ---------------------------------------------------------------------------
// Vector icons / logo / Material-ish shapes
// ---------------------------------------------------------------------------

fn draw_sparkle(cr: &Context, cx: f64, cy: f64, r: f64, color: Rgba) {
    // Original Aster mark: a concave four-point sparkle.
    let k = r * 0.14;
    cr.save();
    cr.new_path();
    cr.move_to(cx, cy - r);
    cr.curve_to(cx + k, cy - k, cx + k, cy - k, cx + r, cy);
    cr.curve_to(cx + k, cy + k, cx + k, cy + k, cx, cy + r);
    cr.curve_to(cx - k, cy + k, cx - k, cy + k, cx - r, cy);
    cr.curve_to(cx - k, cy - k, cx - k, cy - k, cx, cy - r);
    cr.close_path();
    set_source(cr, color);
    cr.fill();
    cr.restore();
}

fn draw_logo(cr: &Context, cx: f64, cy: f64, max_w: f64, max_h: f64, top: Rgba, bottom: Rgba) {
    let s = max_w.min(max_h);
    if s <= 0.0 {
        return;
    }
    // Large primary sparkle slightly up-left, smaller secondary sparkle
    // bottom-right, and a small bright dot top-right.
    draw_sparkle(cr, cx - s * 0.10, cy - s * 0.02, s * 0.40, top);
    draw_sparkle(cr, cx + s * 0.30, cy + s * 0.26, s * 0.17, bottom);
    draw_sparkle(cr, cx + s * 0.32, cy - s * 0.30, s * 0.09, top);
}

pub fn draw_speaker_icon(cr: &Context, cx: f64, cy: f64, size: f64, color: Rgba, muted: bool, unavailable: bool) {
    let s = size;
    cr.save();
    cr.translate(cx, cy);
    // Speaker body
    cr.new_path();
    rounded_rect_path(cr, -0.40 * s, -0.14 * s, 0.22 * s, 0.28 * s, 0.05 * s, 0.03 * s, 0.03 * s, 0.05 * s);
    set_source(cr, color);
    cr.fill();
    cr.new_path();
    cr.move_to(-0.20 * s, -0.14 * s);
    cr.line_to(-0.02 * s, -0.34 * s);
    cr.line_to(-0.02 * s, 0.34 * s);
    cr.line_to(-0.20 * s, 0.14 * s);
    cr.close_path();
    set_source(cr, color);
    cr.fill();
    if muted || unavailable {
        stroke_line(cr, 0.10 * s, -0.14 * s, 0.32 * s, 0.14 * s, 0.09 * s, color);
        stroke_line(cr, 0.32 * s, -0.14 * s, 0.10 * s, 0.14 * s, 0.09 * s, color);
    } else {
        cr.set_line_width(0.08 * s);
        cr.set_line_cap(cairo::LineCap::Round);
        set_source(cr, color);
        cr.new_path();
        cr.arc(-0.02 * s, 0.0, 0.18 * s, -0.75, 0.75);
        cr.stroke();
        cr.new_path();
        cr.arc(-0.02 * s, 0.0, 0.32 * s, -0.75, 0.75);
        cr.stroke();
    }
    cr.restore();
}

fn draw_search_icon(cr: &Context, cx: f64, cy: f64, size: f64, color: Rgba) {
    let s = size;
    cr.save();
    cr.set_line_width(0.11 * s);
    cr.set_line_cap(cairo::LineCap::Round);
    set_source(cr, color);
    cr.new_path();
    cr.arc(cx - 0.08 * s, cy - 0.08 * s, 0.30 * s, 0.0, 2.0 * PI);
    cr.stroke();
    cr.move_to(cx + 0.14 * s, cy + 0.14 * s);
    cr.line_to(cx + 0.38 * s, cy + 0.38 * s);
    cr.stroke();
    cr.restore();
}

fn draw_calendar_icon(cr: &Context, cx: f64, cy: f64, size: f64, color: Rgba) {
    let s = size;
    cr.save();
    cr.set_line_width(0.09 * s);
    cr.set_line_cap(cairo::LineCap::Round);
    set_source(cr, color);
    cr.new_path();
    rounded_rect_path(cr, cx - 0.38 * s, cy - 0.28 * s, 0.76 * s, 0.64 * s, 0.12 * s, 0.12 * s, 0.12 * s, 0.12 * s);
    cr.stroke();
    cr.move_to(cx - 0.38 * s, cy - 0.06 * s);
    cr.line_to(cx + 0.38 * s, cy - 0.06 * s);
    cr.stroke();
    cr.move_to(cx - 0.18 * s, cy - 0.40 * s);
    cr.line_to(cx - 0.18 * s, cy - 0.22 * s);
    cr.stroke();
    cr.move_to(cx + 0.18 * s, cy - 0.40 * s);
    cr.line_to(cx + 0.18 * s, cy - 0.22 * s);
    cr.stroke();
    cr.restore();
}

fn draw_window_glyph(cr: &Context, cx: f64, cy: f64, size: f64, color: Rgba) {
    let s = size;
    cr.save();
    cr.set_line_width(0.09 * s);
    set_source(cr, color);
    cr.new_path();
    rounded_rect_path(cr, cx - 0.38 * s, cy - 0.30 * s, 0.76 * s, 0.60 * s, 0.10 * s, 0.10 * s, 0.10 * s, 0.10 * s);
    cr.stroke();
    cr.move_to(cx - 0.38 * s, cy - 0.12 * s);
    cr.line_to(cx + 0.38 * s, cy - 0.12 * s);
    cr.stroke();
    cr.restore();
}

fn draw_star(cr: &Context, cx: f64, cy: f64, r: f64, color: Rgba) {
    cr.save();
    cr.new_path();
    for i in 0..10 {
        let angle = -PI / 2.0 + i as f64 * PI / 5.0;
        let radius = if i % 2 == 0 { r } else { r * 0.42 };
        let x = cx + radius * angle.cos();
        let y = cy + radius * angle.sin();
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    cr.close_path();
    set_source(cr, color);
    cr.fill();
    cr.restore();
}

fn draw_soft_burst(cr: &Context, cx: f64, cy: f64, diameter: f64, color: Rgba) {
    let base = diameter / 2.0;
    cr.save();
    cr.new_path();
    let steps = 160;
    for i in 0..=steps {
        let a = i as f64 / steps as f64 * 2.0 * PI;
        let r = base * (0.88 + 0.12 * (8.0 * a).cos());
        let x = cx + r * a.cos();
        let y = cy + r * a.sin();
        if i == 0 {
            cr.move_to(x, y);
        } else {
            cr.line_to(x, y);
        }
    }
    cr.close_path();
    set_source(cr, color);
    cr.fill();
    cr.restore();
}

fn draw_fallback_tile(cr: &Context, r: RectF, label: &str, theme: &Theme) {
    let radius = (r.w.min(r.h) * 0.28).min(12.0);
    fill_rounded(cr, r, (radius, radius, radius, radius), theme.palette.primary_container);
    let ch = label
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_else(|| "?".into());
    let spec = TextSpec {
        family: &theme.tokens.typography.title.medium.family,
        px: r.h * 0.46,
        weight: 500,
        italic: false,
        letter_spacing: 0.0,
    };
    let (w, h) = measure_text(cr, &ch, &spec);
    draw_text(
        cr,
        &ch,
        r.x + (r.w - w) / 2.0,
        r.y + (r.h - h) / 2.0,
        &spec,
        theme.palette.on_primary_container,
        None,
        false,
        pango::Alignment::Left,
    );
}

pub fn draw_app_icon(
    cr: &Context,
    icons: &mut IconCache,
    icon_name: Option<&str>,
    cx: f64,
    cy: f64,
    size: f64,
    fallback_label: &str,
    theme: &Theme,
) {
    if let Some(name) = icon_name {
        if let Some(surface) = icons.get(name, size.round() as i32) {
            let sw = surface.width() as f64;
            let sh = surface.height() as f64;
            if sw > 0.0 && sh > 0.0 {
                let scale = size / sw.max(sh);
                let dw = sw * scale;
                let dh = sh * scale;
                cr.save();
                cr.translate(cx - dw / 2.0, cy - dh / 2.0);
                cr.scale(scale, scale);
                let _ = cr.set_source_surface(surface.as_ref(), 0.0, 0.0);
                cr.source().set_filter(cairo::Filter::Good);
                cr.paint();
                cr.restore();
                return;
            }
        }
    }
    let r = RectF::new(cx - size / 2.0, cy - size / 2.0, size, size);
    draw_fallback_tile(cr, r, fallback_label, theme);
}

// ---------------------------------------------------------------------------
// Bar
// ---------------------------------------------------------------------------

pub fn draw_bar(cr: &Context, view: &ShellView, output: &OutputId, layout: &BarLayout, theme: &Theme, icons: &mut IconCache, now: chrono::DateTime<chrono::Local>) {
    let cfg = view.config_for(output);
    let bar = layout.bar;
    let radius = cfg.border.rounding.max(0) as f64;
    let border = theme.surface();
    if bar.w <= 0.0 || bar.h <= 0.0 {
        return;
    }
    cr.save();
    cr.new_path();
    rounded_rect_path(cr, bar.x, bar.y, bar.w, bar.h, 0.0, radius, radius, 0.0);
    set_source(cr, border);
    cr.fill();
    cr.restore();

    // Logo
    if let Some(rect) = layout.logo {
        draw_logo(
            cr,
            rect.x + rect.w / 2.0,
            rect.y + rect.h / 2.0,
            rect.w,
            rect.w * 0.90,
            theme.palette.primary,
            theme.palette.on_surface,
        );
    }

    // Workspaces pill
    if let Some(ws_layout) = &layout.workspaces {
        let pill = ws_layout.rect;
        fill_pill(cr, pill, theme.container());
        for slot in &ws_layout.slots {
            let cx = slot.indicator.x + slot.indicator.w / 2.0;
            let cy = slot.indicator.y + slot.indicator.h / 2.0;
            let local_active = slot.active || slot.focused;
            let fg = if local_active || slot.occupied || cfg.bar.workspaces.occupied_bg {
                theme.palette.on_surface
            } else {
                theme.palette.outline_variant
            };
            if matches!(cfg.bar.workspaces.display_type, aster_config::schema::BarWorkspaceDisplay::Text) {
                let mut text = slot.display_name.clone();
                match cfg.bar.workspaces.capitalisation {
                    aster_config::schema::BarWorkspaceCapitalisation::Upper => text = text.to_uppercase(),
                    aster_config::schema::BarWorkspaceCapitalisation::Lower => text = text.to_lowercase(),
                    _ => {}
                }
                let spec = TextSpec {
                    family: &theme.tokens.typography.workspaces_family,
                    px: theme.tokens.typography.body.small.size_px as f64,
                    weight: if local_active { 500 } else { 400 },
                    italic: false,
                    letter_spacing: 0.0,
                };
                let (tw, th) = measure_text(cr, &text, &spec);
                draw_text(
                    cr,
                    &text,
                    cx - tw / 2.0,
                    cy - th / 2.0,
                    &spec,
                    fg,
                    Some(slot.indicator.w),
                    true,
                    pango::Alignment::Center,
                );
            } else {
                // Shapes (default) and Icons (approximated with shapes in this slice).
                let base = slot.indicator.w.min(slot.indicator.h);
                if local_active {
                    draw_soft_burst(cr, cx, cy, base * 2.0 / 3.0, fg);
                } else if slot.occupied {
                    let d = base / 3.0;
                    let r = RectF::new(cx - d / 2.0, cy - d / 2.0, d, d);
                    fill_rounded(cr, r, (2.5, 2.5, 2.5, 2.5), fg);
                } else {
                    fill_circle(cr, cx, cy, base / 8.0, fg);
                }
            }
            for mini in &slot.mini_icons {
                let r = mini.rect;
                fill_rounded(
                    cr,
                    r,
                    (2.5, 2.5, 2.5, 2.5),
                    theme.palette.surface_container_high,
                );
                let spec = TextSpec {
                    family: &theme.tokens.typography.label.small.family,
                    px: (r.h * 0.72).max(7.0),
                    weight: 500,
                    italic: false,
                    letter_spacing: 0.0,
                };
                let (w, h) = measure_text(cr, &mini.label, &spec);
                draw_text(
                    cr,
                    &mini.label,
                    r.x + (r.w - w) / 2.0,
                    r.y + (r.h - h) / 2.0,
                    &spec,
                    theme.palette.on_surface_variant,
                    None,
                    false,
                    pango::Alignment::Left,
                );
            }
        }
    }

    // Active window: app icon + vertically rotated title (Material style).
    if let Some(rect) = layout.active_window {
        let focused = view.domain.focused_window();
        let icon_size = theme.tokens.typography.icon.medium_px as f64;
        let cx = rect.x + rect.w / 2.0;
        let icon_cy = rect.y + icon_size / 2.0;
        let icon_name = focused.and_then(|w| {
            let id = w.app_id.trim();
            if id.is_empty() { None } else { Some(id.to_string()) }
        });
        if let Some(name) = icon_name {
            draw_app_icon(
                cr,
                icons,
                Some(name.as_str()),
                cx,
                icon_cy,
                icon_size,
                name.as_str(),
                theme,
            );
        } else {
            draw_window_glyph(cr, cx, icon_cy, icon_size, theme.palette.primary);
        }
        let gap = theme.tokens.spacing.small as f64;
        let title_top = rect.y + icon_size + gap;
        let title_h = (rect.bottom() - title_top).max(0.0);
        let title = active_window_title(view, cfg);
        if title_h > 6.0 {
            let spec = TextSpec {
                family: &theme.tokens.typography.body.small.family,
                px: theme.tokens.typography.body.small.size_px as f64,
                weight: theme.tokens.typography.body.small.weight,
                italic: false,
                letter_spacing: 1.4,
            };
            let layout_text = make_layout(cr, &title, &spec, Some(title_h), true);
            let (_ink, logical) = layout_text.pixel_extents();
            let line_h = logical.height().max(1) as f64;
            cr.save();
            cr.rectangle(rect.x - 4.0, title_top, rect.w + 8.0, title_h);
            cr.clip();
            set_source(cr, theme.palette.primary);
            if cfg.bar.active_window.inverted {
                cr.translate(cx, title_top + title_h);
                cr.rotate(-PI / 2.0);
                cr.move_to(0.0, -line_h / 2.0);
            } else {
                cr.translate(cx, title_top);
                cr.rotate(PI / 2.0);
                cr.move_to(0.0, -line_h / 2.0);
            }
            pangocairo::functions::show_layout(cr, &layout_text);
            cr.restore();
        }
    }

    // Clock
    if let Some(clock) = &layout.clock {
        let rect = clock.rect;
        if cfg.bar.clock.background {
            fill_pill(cr, rect, theme.container());
        }
        let tokens = &theme.tokens;
        let pad = if cfg.bar.clock.background {
            tokens.padding.medium as f64
        } else {
            tokens.padding.extra_small as f64
        };
        let gap = tokens.spacing.extra_small as f64;
        let px = tokens.typography.body.small.size_px as f64 * 1.1;
        let line = text_line_height(px);
        let small_px = tokens.typography.body.small.size_px as f64 * 0.9;
        let cx = rect.x + rect.w / 2.0;
        let mut y = rect.y + pad;
        let colour = theme.palette.tertiary;
        let family = &tokens.typography.clock_family;
        if cfg.bar.clock.show_icon {
            let icon = 18.0_f64.min(rect.w);
            draw_calendar_icon(cr, cx, y + icon / 2.0, icon, colour);
            y += icon + gap;
        }
        if cfg.bar.clock.show_date {
            let weekday = now.format("%a").to_string();
            let day = now.format("%-d").to_string();
            let spec_small = TextSpec {
                family,
                px: small_px,
                weight: 400,
                italic: false,
                letter_spacing: 0.0,
            };
            let (w, h) = measure_text(cr, &weekday, &spec_small);
            draw_text(cr, &weekday, cx - w / 2.0, y, &spec_small, colour, None, false, pango::Alignment::Left);
            y += h;
            let spec_day = TextSpec {
                family,
                px: px,
                weight: 500,
                italic: false,
                letter_spacing: 0.0,
            };
            let (w, h) = measure_text(cr, &day, &spec_day);
            draw_text(cr, &day, cx - w / 2.0, y, &spec_day, colour, None, false, pango::Alignment::Left);
            y += h;
            // divider
            fill_rounded(
                cr,
                RectF::new(rect.x + 6.0, y + 2.0, rect.w - 12.0, 1.0),
                (0.0, 0.0, 0.0, 0.0),
                theme.palette.outline_variant,
            );
            y += 1.0 + gap * 2.0;
        }
        let spec = TextSpec {
            family,
            px,
            weight: 500,
            italic: false,
            letter_spacing: 1.0,
        };
        let hour = now.format("%H").to_string();
        let minute = now.format("%M").to_string();
        for text in [&hour, &minute] {
            let (w, _h) = measure_text(cr, text, &spec);
            let _ = draw_text(
                cr,
                text,
                cx - w / 2.0,
                y,
                &spec,
                colour,
                None,
                false,
                pango::Alignment::Left,
            );
            y += line;
        }
        if cfg.bar.clock.show_seconds {
            let seconds = now.format("%S").to_string();
            let (w, _h) = measure_text(cr, &seconds, &spec);
            let _ = draw_text(
                cr,
                &seconds,
                cx - w / 2.0,
                y,
                &spec,
                colour,
                None,
                false,
                pango::Alignment::Left,
            );
        }
    }

    // Status icons: only audio in this slice, driven by the real audio service.
    if let Some(status) = &layout.status_icons {
        if status.rect.h > 0.0 {
            fill_pill(cr, status.rect, theme.container());
        }
        if let Some(audio_rect) = status.audio {
            let cx = audio_rect.x + audio_rect.w / 2.0;
            let cy = audio_rect.y + audio_rect.h / 2.0;
            let icon = theme.tokens.typography.icon.medium_px as f64;
            let (colour, muted, unavailable) = audio_icon_state(&view.domain.audio, theme);
            draw_speaker_icon(cr, cx, cy, icon, colour, muted, unavailable);
        }
    }
}

fn audio_icon_state(audio: &AudioState, theme: &Theme) -> (Rgba, bool, bool) {
    match audio.health.state {
        HealthState::Available => {
            if audio.muted {
                (theme.palette.outline, true, false)
            } else {
                (theme.palette.on_surface, false, false)
            }
        }
        _ => (theme.palette.error, true, true),
    }
}

// ---------------------------------------------------------------------------
// Frame, Launcher, OSD
// ---------------------------------------------------------------------------

pub fn draw_border_frame(
    cr: &Context,
    w: f64,
    h: f64,
    view: &ShellView,
    output: &OutputId,
    theme: &Theme,
    exclude_left: Option<f64>,
) {
    let cfg = view.config_for(output);
    let t = border_thickness(cfg);
    if t < 0.5 || w <= 2.0 * t || h <= 2.0 * t {
        return;
    }
    let r = cfg.border.rounding.max(0) as f64;
    cr.save();
    if let Some(bar_w) = exclude_left {
        // The bar surface covers the left strip; clipping avoids compositing
        // two translucent surfaces over each other there.
        cr.rectangle(bar_w, 0.0, w - bar_w, h);
        cr.clip();
    }
    cr.set_fill_rule(FillRule::EvenOdd);
    cr.new_path();
    cr.rectangle(0.0, 0.0, w, h);
    rounded_rect_path(cr, t, t, w - 2.0 * t, h - 2.0 * t, r, r, r, r);
    set_source(cr, theme.surface());
    cr.fill();
    cr.restore();
}

fn ease(curve: &CubicBezier, progress: f32) -> f64 {
    curve.eval(progress.clamp(0.0, 1.0)) as f64
}

/// Draw the complete launcher panel (shadow, background, rows, search pill
/// and empty state) at `layout.panel` coordinates. The GTK Entry text widget
/// sits on top of the search pill; this function draws its placeholder.
pub fn draw_launcher_panel(
    cr: &Context,
    view: &ShellView,
    output: &OutputId,
    layout: &LauncherLayout,
    theme: &Theme,
    icons: &mut IconCache,
) {
    let cfg = view.config_for(output);
    let tokens = &theme.tokens;
    let panel = layout.panel;
    let radius = tokens.rounding.extra_large as f64;
    draw_shadow(
        cr,
        panel,
        radius,
        theme.palette.shadow,
        18.0,
        6.0,
    );
    fill_rounded(
        cr,
        panel,
        (radius, radius, radius, radius),
        theme.surface(),
    );

    // Results list
    if !layout.empty {
        let items = &view.domain.launcher.items;
        let selected = view.domain.launcher.selected;
        for (i, row) in layout.rows.iter().enumerate() {
            let Some(item) = items.get(layout.visible_start + i) else {
                continue;
            };
            let is_selected = layout.visible_start + i == selected;
            if is_selected {
                let hl_radius = tokens.rounding.large as f64;
                fill_rounded(
                    cr,
                    *row,
                    (hl_radius, hl_radius, hl_radius, hl_radius),
                    theme.palette.on_surface.with_alpha(0.08),
                );
            }
            let icon_size = (row.h * 0.58).min(row.w * 0.2);
            let pad_m = tokens.padding.medium as f64;
            let icon_cx = row.x + pad_m + icon_size / 2.0;
            let icon_cy = row.y + row.h / 2.0;
            draw_app_icon(
                cr,
                icons,
                item.icon.as_deref(),
                icon_cx,
                icon_cy,
                icon_size,
                &item.name,
                theme,
            );

            let text_x = row.x + pad_m + icon_size + tokens.spacing.medium as f64;
            let star_w = if item.favourite { 28.0 } else { 0.0 };
            let text_w = (row.right() - pad_m - star_w - text_x).max(10.0);
            let name_spec = TextSpec {
                family: &tokens.typography.body.medium.family,
                px: tokens.typography.body.medium.size_px as f64,
                weight: tokens.typography.body.medium.weight,
                italic: false,
                letter_spacing: 0.0,
            };
            let comment_spec = TextSpec {
                family: &tokens.typography.body.small.family,
                px: tokens.typography.body.small.size_px as f64,
                weight: tokens.typography.body.small.weight,
                italic: false,
                letter_spacing: 0.0,
            };
            let name_h = measure_text(cr, &item.name, &name_spec).1;
            let comment_text = if item.comment.is_empty() {
                item.id.as_str()
            } else {
                item.comment.as_str()
            };
            let comment_h = measure_text(cr, comment_text, &comment_spec).1;
            let gap = 0.0;
            let total_h = name_h + gap + comment_h;
            let top = row.y + (row.h - total_h) / 2.0;
            draw_text(
                cr,
                &item.name,
                text_x,
                top,
                &name_spec,
                theme.palette.on_surface,
                Some(text_w),
                true,
                pango::Alignment::Left,
            );
            draw_text(
                cr,
                comment_text,
                text_x,
                top + name_h + gap,
                &comment_spec,
                theme.palette.outline,
                Some(text_w),
                true,
                pango::Alignment::Left,
            );
            if item.favourite {
                draw_star(
                    cr,
                    row.right() - pad_m - 8.0,
                    row.y + row.h / 2.0,
                    8.0,
                    theme.palette.primary,
                );
            }
        }
    } else {
        // Empty state
        let list = layout.list;
        let cx = list.x + list.w / 2.0;
        let cy = list.y + list.h / 2.0;
        let (title, subtitle, title_colour) = match layout.empty_reason {
            EmptyReason::SourceUnavailable => (
                "Applications unavailable",
                "No .desktop entries were found in the XDG data directories",
                theme.palette.error,
            ),
            _ => (
                "No results",
                "Try searching for something else",
                theme.palette.on_surface_variant,
            ),
        };
        let title_spec = TextSpec {
            family: &tokens.typography.title.small.family,
            px: tokens.typography.title.small.size_px as f64,
            weight: 500,
            italic: false,
            letter_spacing: 0.0,
        };
        let sub_spec = TextSpec {
            family: &tokens.typography.body.medium.family,
            px: tokens.typography.body.medium.size_px as f64 * 0.9,
            weight: 400,
            italic: false,
            letter_spacing: 0.0,
        };
        let th = measure_text(cr, title, &title_spec).1;
        let sh = measure_text(cr, subtitle, &sub_spec).1;
        let total = th + 4.0 + sh;
        let top = cy - total / 2.0;
        draw_search_icon(
            cr,
            cx,
            top - 18.0,
            24.0,
            theme.palette.on_surface_variant,
        );
        let (tw, _) = measure_text(cr, title, &title_spec);
        draw_text(
            cr,
            title,
            cx - tw / 2.0,
            top,
            &title_spec,
            title_colour,
            None,
            false,
            pango::Alignment::Left,
        );
        let (sw, _) = measure_text(cr, subtitle, &sub_spec);
        draw_text(
            cr,
            subtitle,
            cx - sw / 2.0,
            top + th + 4.0,
            &sub_spec,
            theme.palette.on_surface_variant,
            Some(list.w - 24.0),
            true,
            pango::Alignment::Center,
        );
    }

    if let (Some(notice), Some(rect)) = (&view.domain.launcher.notice, layout.notice) {
        let spec = TextSpec {
            family: &tokens.typography.body.small.family,
            px: tokens.typography.body.small.size_px as f64 * 0.9,
            weight: 400,
            italic: false,
            letter_spacing: 0.0,
        };
        draw_text(
            cr,
            notice,
            rect.x,
            rect.y,
            &spec,
            theme.palette.error,
            Some(rect.w),
            true,
            pango::Alignment::Center,
        );
    }

    // Search pill (the GTK Entry draws the editable text/caret above it).
    let search = layout.search;
    fill_pill(cr, search, theme.container());
    let icon_size = (tokens.typography.icon.medium_px as f64 * 0.9).min(search.h * 0.55);
    let inset = tokens.padding.large as f64;
    draw_search_icon(
        cr,
        search.x + inset + icon_size / 2.0,
        search.y + search.h / 2.0,
        icon_size,
        theme.palette.on_surface_variant,
    );
    if view.domain.launcher.query.is_empty() {
        let spec = TextSpec {
            family: &tokens.typography.body.small.family,
            px: tokens.typography.body.small.size_px as f64,
            weight: tokens.typography.body.small.weight,
            italic: false,
            letter_spacing: 0.0,
        };
        let text_x = launcher_text_x(theme, &layout.search);
        let (_, th) = measure_text(cr, "Search applications…", &spec);
        draw_text(
            cr,
            "Search applications…",
            text_x,
            search.y + (search.h - th) / 2.0,
            &spec,
            theme.palette.on_surface_variant,
            Some((search.right() - inset - text_x).max(10.0)),
            true,
            pango::Alignment::Left,
        );
    }
    let _ = cfg;
}

pub fn launcher_text_x(theme: &Theme, search: &RectF) -> f64 {
    let tokens = &theme.tokens;
    let icon_size = (tokens.typography.icon.medium_px as f64 * 0.9).min(search.h * 0.55);
    search.x + tokens.padding.large as f64 + icon_size + tokens.spacing.medium as f64
}

pub fn draw_osd_panel(
    cr: &Context,
    view: &ShellView,
    output: &OutputId,
    layout: &OsdLayout,
    theme: &Theme,
) {
    let cfg = view.config_for(output);
    let tokens = &theme.tokens;
    let radius = tokens.rounding.extra_large as f64;
    draw_shadow(cr, layout.osd, radius, theme.palette.shadow, 14.0, 4.0);
    fill_rounded(
        cr,
        layout.osd,
        (radius, radius, radius, radius),
        theme.surface(),
    );
    let track = layout.track;
    let track_radius = track.w.min(track.h) / 2.0;
    fill_rounded(
        cr,
        track,
        (track_radius, track_radius, track_radius, track_radius),
        theme.container(),
    );
    // Fill rises from the handle to the bottom of the track (FilledSlider.qml).
    if layout.fill.h > 0.5 {
        cr.save();
        cr.new_path();
        rounded_rect_path(cr, track.x, track.y, track.w, track.h, track_radius, track_radius, track_radius, track_radius);
        cr.clip();
        set_source(cr, theme.palette.secondary);
        cr.rectangle(layout.fill.x, layout.fill.y, layout.fill.w, layout.fill.h);
        cr.fill();
        cr.restore();
    }
    let handle_radius = layout.handle.w.min(layout.handle.h) / 2.0;
    fill_rounded(
        cr,
        layout.handle,
        (handle_radius, handle_radius, handle_radius, handle_radius),
        theme.palette.inverse_surface,
    );
    let icon = (layout.handle.w * 0.62).min(24.0);
    draw_speaker_icon(
        cr,
        layout.handle.x + layout.handle.w / 2.0,
        layout.handle.y + layout.handle.h / 2.0,
        icon,
        theme.palette.inverse_on_surface,
        view.domain.osd.muted,
        false,
    );
    let _ = cfg;
}

// ---------------------------------------------------------------------------
// Top-level scene drawing used by GTK windows and snapshot tests
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct SceneProgress {
    /// Linear 0..1 open progress for the launcher.
    pub panel: f32,
    /// Linear 0..1 visibility progress for the volume OSD.
    pub osd: f32,
    /// Pointer hover state for `bar.persistent=false`.
    pub bar_hovered: bool,
}

pub struct DrawContext<'a> {
    pub view: &'a ShellView,
    pub output: &'a OutputId,
    /// Output logical size (GDK monitor geometry).
    pub width: f64,
    pub height: f64,
    pub now: chrono::DateTime<chrono::Local>,
    pub icons: &'a mut IconCache,
}

fn bar_fullscreen(view: &ShellView, output: &OutputId) -> bool {
    view.domain.output_has_fullscreen(output)
}

fn panel_progress_eased(theme: &Theme, progress: f32) -> f64 {
    ease(&theme.tokens.motion.curves.emphasized_decel, progress)
}

fn osd_progress_eased(theme: &Theme, progress: f32) -> f64 {
    ease(&theme.tokens.motion.curves.emphasized_decel, progress)
}

/// Draw the full-screen overlay scene (Hyprland): border frame, bar, panel, OSD.
pub fn draw_overlay_scene(cr: &Context, ctx: &mut DrawContext, progress: SceneProgress) {
    let view = ctx.view;
    let output = ctx.output;
    let cfg = view.config_for(output);
    let theme = view.theme_for(output);
    let w = ctx.width;
    let h = ctx.height;

    cr.save();
    cr.set_operator(Operator::Clear);
    cr.paint().ok();
    cr.set_operator(Operator::Over);
    cr.restore();

    let layout = bar_layout(view, output, w, h);
    let fullscreen = bar_fullscreen(view, output);
    let bar_visible = bar_should_show(cfg, output, fullscreen, progress.bar_hovered);
    draw_border_frame(
        cr,
        w,
        h,
        view,
        output,
        theme,
        bar_visible.then(|| bar_width(cfg)),
    );
    if bar_visible {
        draw_bar(cr, view, output, &layout, theme, ctx.icons, ctx.now);
    }

    if progress.panel > 0.001 {
        let l = launcher_layout(view, output, w, h, false);
        let alpha = panel_progress_eased(theme, progress.panel);
        cr.save();
        cr.push_group();
        draw_launcher_panel(cr, view, output, &l, theme, ctx.icons);
        let _ = cr.pop_group_to_source();
        let _ = cr.paint_with_alpha(alpha.clamp(0.0, 1.0));
        cr.restore();
    }
    if progress.osd > 0.001 {
        let l = osd_layout(view, output, w, h, false);
        let eased = osd_progress_eased(theme, progress.osd);
        let slide = (1.0 - eased) * 36.0;
        cr.save();
        cr.translate(slide, 0.0);
        cr.push_group();
        draw_osd_panel(cr, view, output, &l, theme);
        let _ = cr.pop_group_to_source();
        let _ = cr.paint_with_alpha(eased.clamp(0.0, 1.0));
        cr.restore();
    }
}

/// Draw the sized bar window (Niri): local coordinates `(0..bar_w, 0..h)`.
pub fn draw_sized_bar_scene(cr: &Context, ctx: &mut DrawContext, progress: SceneProgress) {
    let view = ctx.view;
    let output = ctx.output;
    let cfg = view.config_for(output);
    let theme = view.theme_for(output);
    let w = ctx.width;
    let h = ctx.height;
    cr.save();
    cr.set_operator(Operator::Clear);
    cr.paint().ok();
    cr.set_operator(Operator::Over);
    cr.restore();
    let fullscreen = bar_fullscreen(view, output);
    if !bar_should_show(cfg, output, fullscreen, progress.bar_hovered) {
        return;
    }
    let layout = bar_layout(view, output, w, h);
    draw_bar(cr, view, output, &layout, theme, ctx.icons, ctx.now);
}

/// Draw the sized launcher window (Niri). The Cairo origin is the panel's
/// top-left; `layout` is computed for the full output so drawing is translated
/// by `-layout.panel.origin`.
pub fn draw_sized_panel_scene(cr: &Context, ctx: &mut DrawContext, layout: &LauncherLayout, progress: f32) {
    let theme = ctx.view.theme_for(ctx.output);
    cr.save();
    cr.set_operator(Operator::Clear);
    cr.paint().ok();
    cr.set_operator(Operator::Over);
    cr.restore();
    let alpha = panel_progress_eased(theme, progress);
    if progress <= 0.001 {
        return;
    }
    cr.save();
    cr.translate(-layout.panel.x, -layout.panel.y);
    cr.push_group();
    draw_launcher_panel(cr, ctx.view, ctx.output, layout, theme, ctx.icons);
    let _ = cr.pop_group_to_source();
    let _ = cr.paint_with_alpha(alpha.clamp(0.0, 1.0));
    cr.restore();
}

/// Draw the sized OSD window (Niri). Origin is the OSD's top-left.
pub fn draw_sized_osd_scene(cr: &Context, ctx: &mut DrawContext, layout: &OsdLayout, progress: f32) {
    let theme = ctx.view.theme_for(ctx.output);
    cr.save();
    cr.set_operator(Operator::Clear);
    cr.paint().ok();
    cr.set_operator(Operator::Over);
    cr.restore();
    let alpha = osd_progress_eased(theme, progress);
    if progress <= 0.001 {
        return;
    }
    cr.save();
    cr.translate(-layout.osd.x, -layout.osd.y);
    cr.push_group();
    draw_osd_panel(cr, ctx.view, ctx.output, layout, theme);
    let _ = cr.pop_group_to_source();
    let _ = cr.paint_with_alpha(alpha.clamp(0.0, 1.0));
    cr.restore();
}

/// Convenience helper for hit testing bar regions in output coordinates.
pub fn hit_bar_workspace(layout: &BarLayout, x: f64, y: f64) -> Option<usize> {
    let ws = layout.workspaces.as_ref()?;
    if !ws.rect.contains(x, y) {
        return None;
    }
    ws.slots.iter().position(|s| s.rect.contains(x, y))
}

pub fn hit_launcher_row(layout: &LauncherLayout, x: f64, y: f64) -> Option<usize> {
    layout
        .rows
        .iter()
        .position(|row| row.contains(x, y))
        .map(|i| layout.visible_start + i)
}

pub fn launcher_layout_for_output(view: &ShellView, output: &OutputId, w: f64, h: f64) -> LauncherLayout {
    launcher_layout(view, output, w, h, false)
}

pub fn osd_layout_for_output(view: &ShellView, output: &OutputId, w: f64, h: f64) -> OsdLayout {
    osd_layout(view, output, w, h, false)
}

