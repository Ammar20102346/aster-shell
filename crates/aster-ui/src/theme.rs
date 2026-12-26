//! Resolved design tokens for the active scheme and configuration.
//! Colour roles come from `$XDG_STATE_HOME/aster/scheme.json` when present
//! (the audited CLI contract), otherwise the pinned default scheme
//! (`catppuccin mocha dark tonalspot`).

use aster_config::schema::{
    AppearanceFont, FontStyleConfig, FontVariantConfig, ShellConfig,
};
use aster_core::tokens::{
    DesignTokens, FontStyleTokens, FontVariantTokens, IconFontTokens, MotionTokens, Palette, Rgba,
    ScaleTokens, TypographyTokens, pt_to_px,
};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct SchemeState {
    pub name: String,
    pub flavour: String,
    pub mode: String,
    pub variant: String,
    pub colours: BTreeMap<String, String>,
    pub source: Option<std::path::PathBuf>,
}

impl Default for SchemeState {
    fn default() -> Self {
        Self {
            name: "catppuccin".into(),
            flavour: "mocha".into(),
            mode: "dark".into(),
            variant: "tonalspot".into(),
            colours: BTreeMap::new(),
            source: None,
        }
    }
}

impl SchemeState {
    pub fn load_or_default(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(value) => {
                    let colours = value
                        .get("colours")
                        .and_then(|c| c.as_object())
                        .map(|map| {
                            map.iter()
                                .filter_map(|(k, v)| {
                                    v.as_str().map(|s| (k.clone(), s.to_string()))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut scheme = Self {
                        name: value
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("catppuccin")
                            .to_string(),
                        flavour: value
                            .get("flavour")
                            .and_then(|v| v.as_str())
                            .unwrap_or("mocha")
                            .to_string(),
                        mode: value
                            .get("mode")
                            .and_then(|v| v.as_str())
                            .unwrap_or("dark")
                            .to_string(),
                        variant: value
                            .get("variant")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tonalspot")
                            .to_string(),
                        colours,
                        source: Some(path.to_path_buf()),
                    };
                    if scheme.colours.is_empty() {
                        scheme.colours = BTreeMap::new();
                    }
                    scheme
                }
                Err(err) => {
                    tracing::warn!(target: "ui.theme", path = %path.display(), error = %err, "scheme.json is invalid; using pinned default scheme");
                    Self::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                tracing::warn!(target: "ui.theme", path = %path.display(), error = %err, "cannot read scheme.json; using pinned default scheme");
                Self::default()
            }
        }
    }

    pub fn palette(&self) -> Palette {
        let mut palette = Palette::default();
        if !self.colours.is_empty() {
            palette.apply_scheme_colours(&self.colours);
        }
        palette
    }

    pub fn is_light(&self) -> bool {
        self.mode.eq_ignore_ascii_case("light")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transparency {
    pub enabled: bool,
    pub base: f32,
    pub layers: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub tokens: DesignTokens,
    pub transparency: Transparency,
    pub light: bool,
}

fn normalize_family(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    match trimmed.to_ascii_lowercase().replace(' ', "").as_str() {
        "googlesansflex" => "Google Sans Flex".into(),
        "materialssymbolsrounded" => "Material Symbols Rounded".into(),
        _ => trimmed.to_string(),
    }
}

fn variant_token(
    family: &str,
    v: &FontVariantConfig,
    scale: f32,
    default_family: &str,
) -> FontVariantTokens {
    let family = v
        .family
        .as_deref()
        .map(|f| normalize_family(f, default_family))
        .unwrap_or_else(|| normalize_family(family, default_family));
    FontVariantTokens {
        family,
        size_px: pt_to_px(v.size as f32) * scale,
        weight: v.weight,
        italic: v.italic,
    }
}

fn style_tokens(
    style: &FontStyleConfig,
    scale: f32,
    default_family: &str,
) -> FontStyleTokens {
    let family = normalize_family(&style.family, default_family);
    FontStyleTokens {
        large: variant_token(&family, &style.large, scale, default_family),
        medium: variant_token(&family, &style.medium, scale, default_family),
        small: variant_token(&family, &style.small, scale, default_family),
    }
}

fn typography_from_config(font: &AppearanceFont) -> TypographyTokens {
    let scale = if font.scale.is_finite() {
        font.scale.clamp(0.25, 4.0) as f32
    } else {
        1.0
    };
    let defaults = TypographyTokens::default();
    let default_body_family = "Google Sans Flex";
    TypographyTokens {
        headline: style_tokens(&font.headline, scale, default_body_family),
        title: style_tokens(&font.title, scale, default_body_family),
        body: style_tokens(&font.body, scale, default_body_family),
        label: style_tokens(&font.label, scale, default_body_family),
        mono: style_tokens(&font.mono, scale, "CaskaydiaCove NF"),
        icon: IconFontTokens {
            family: normalize_family(&font.icon.family, "Material Symbols Rounded"),
            extra_large_px: pt_to_px(font.icon.extra_large.size as f32) * scale,
            large_px: pt_to_px(font.icon.large.size as f32) * scale,
            medium_px: pt_to_px(font.icon.medium.size as f32) * scale,
            small_px: pt_to_px(font.icon.small.size as f32) * scale,
        },
        clock_family: normalize_family(&font.clock, &defaults.clock_family),
        workspaces_family: normalize_family(&font.workspaces, &defaults.workspaces_family),
    }
}

impl Theme {
    pub fn from_config(config: &ShellConfig, scheme: &SchemeState) -> Self {
        let palette = scheme.palette();
        let typography = typography_from_config(&config.appearance.font);
        let motion = MotionTokens::default().scaled(config.appearance.anim.durations.scale);
        let tokens = DesignTokens {
            palette: palette.clone(),
            typography,
            rounding: ScaleTokens::BASE.scaled(config.appearance.rounding.scale),
            spacing: ScaleTokens::BASE.scaled(config.appearance.spacing.scale),
            padding: ScaleTokens::BASE.scaled(config.appearance.padding.scale),
            motion,
        };
        let light = scheme.is_light();
        let mut base = if config.appearance.transparency.base.is_finite() {
            config.appearance.transparency.base.clamp(0.0, 1.0) as f32
        } else {
            0.85
        };
        if light {
            base = (base - 0.1).max(0.0);
        }
        let layers = if config.appearance.transparency.layers.is_finite() {
            config.appearance.transparency.layers.clamp(0.0, 1.0) as f32
        } else {
            0.4
        };
        Self {
            palette,
            tokens,
            transparency: Transparency {
                enabled: config.appearance.transparency.enabled,
                base,
                layers,
            },
            light,
        }
    }

    /// Upstream `Colours.layer(colour, 0)`: translucent base surface.
    pub fn surface(&self) -> Rgba {
        self.layer0(self.palette.surface)
    }

    pub fn layer0(&self, colour: Rgba) -> Rgba {
        if self.transparency.enabled {
            colour.with_alpha(self.transparency.base)
        } else {
            colour
        }
    }

    /// Upstream `tPalette.m3surfaceContainer`: container elements use the
    /// `layers` alpha when transparency is enabled.
    pub fn container(&self) -> Rgba {
        self.layer1(self.palette.surface_container)
    }

    pub fn layer1(&self, colour: Rgba) -> Rgba {
        if self.transparency.enabled {
            colour.with_alpha(self.transparency.layers)
        } else {
            colour
        }
    }
}
