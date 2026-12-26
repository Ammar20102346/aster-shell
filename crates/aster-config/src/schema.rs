//! Typed configuration mirroring the pinned Aster `shell.json` schema for
//! the features implemented in this slice. Field names use camelCase on disk.
//!
//! Defaults come from the audited C++ headers (`Aster/Config/*.hpp`), not
//! from the stale README examples.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ShellConfig {
    /// Per-screen / global enable flag (`Screens.qml` filters by it).
    pub enabled: bool,
    pub bar: BarConfig,
    pub launcher: LauncherConfig,
    pub osd: OsdConfig,
    pub appearance: AppearanceConfig,
    pub border: BorderConfig,
    pub general: GeneralConfig,
    pub services: ServicesConfig,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bar: BarConfig::default(),
            launcher: LauncherConfig::default(),
            osd: OsdConfig::default(),
            appearance: AppearanceConfig::default(),
            border: BorderConfig::default(),
            general: GeneralConfig::default(),
            services: ServicesConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ListEntry {
    pub id: String,
    pub enabled: bool,
}

impl Default for ListEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
        }
    }
}

fn entries(list: &[(&str, bool)]) -> Vec<ListEntry> {
    list.iter()
        .map(|(id, enabled)| ListEntry {
            id: (*id).to_string(),
            enabled: *enabled,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarConfig {
    pub persistent: bool,
    pub show_on_hover: bool,
    pub drag_threshold: i32,
    pub excluded_screens: Vec<String>,
    pub entries: Vec<ListEntry>,
    pub workspaces: BarWorkspaces,
    pub active_window: BarActiveWindow,
    pub clock: BarClock,
    pub scroll_actions: BarScrollActions,
    pub status_icons: Vec<ListEntry>,
    pub popouts: BarPopouts,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            persistent: true,
            show_on_hover: true,
            drag_threshold: 20,
            excluded_screens: Vec::new(),
            entries: entries(&[
                ("logo", true),
                ("workspaces", true),
                ("spacer", true),
                ("activeWindow", true),
                ("spacer", true),
                ("tray", true),
                ("clock", true),
                ("statusIcons", true),
                ("power", true),
            ]),
            workspaces: BarWorkspaces::default(),
            active_window: BarActiveWindow::default(),
            clock: BarClock::default(),
            scroll_actions: BarScrollActions::default(),
            status_icons: entries(&[
                ("lockStatus", true),
                ("audio", false),
                ("microphone", false),
                ("kbLayout", false),
                ("network", true),
                ("bluetooth", true),
                ("battery", true),
            ]),
            popouts: BarPopouts::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BarWorkspaceDisplay {
    #[serde(rename = "Shapes", alias = "shapes")]
    Shapes,
    #[serde(rename = "Text", alias = "text")]
    Text,
    #[serde(rename = "Icons", alias = "icons")]
    Icons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BarWorkspaceCapitalisation {
    #[serde(rename = "Preserve", alias = "preserve")]
    Preserve,
    #[serde(rename = "Upper", alias = "upper")]
    Upper,
    #[serde(rename = "Lower", alias = "lower")]
    Lower,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarWorkspaces {
    pub shown: i32,
    pub active_indicator: bool,
    pub occupied_bg: bool,
    pub show_unoccupied: bool,
    pub per_monitor: bool,
    pub show_windows: bool,
    pub max_window_icons: i32,
    pub active_trail: bool,
    pub display_type: BarWorkspaceDisplay,
    pub special_display_type: BarWorkspaceDisplay,
    pub label: String,
    pub occupied_label: String,
    pub active_label: String,
    pub capitalisation: BarWorkspaceCapitalisation,
    pub ignored_tags: Vec<String>,
}

impl Default for BarWorkspaces {
    fn default() -> Self {
        Self {
            shown: 5,
            active_indicator: true,
            occupied_bg: false,
            show_unoccupied: true,
            per_monitor: true,
            show_windows: true,
            max_window_icons: 5,
            active_trail: true,
            display_type: BarWorkspaceDisplay::Shapes,
            special_display_type: BarWorkspaceDisplay::Icons,
            label: "  ".into(),
            occupied_label: "󰮯".into(),
            active_label: "󰮯".into(),
            capitalisation: BarWorkspaceCapitalisation::Preserve,
            ignored_tags: vec!["hide_in_bar".into(), "xwl_popup".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarActiveWindow {
    pub compact: bool,
    pub inverted: bool,
    pub show_on_hover: bool,
}

impl Default for BarActiveWindow {
    fn default() -> Self {
        Self {
            compact: false,
            inverted: false,
            show_on_hover: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarClock {
    pub background: bool,
    pub show_date: bool,
    pub show_icon: bool,
    pub show_seconds: bool,
}

impl Default for BarClock {
    fn default() -> Self {
        Self {
            background: false,
            show_date: false,
            show_icon: true,
            show_seconds: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarScrollActions {
    pub workspaces: bool,
    pub volume: bool,
    pub brightness: bool,
}

impl Default for BarScrollActions {
    fn default() -> Self {
        Self {
            workspaces: true,
            volume: true,
            brightness: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BarPopouts {
    pub active_window: bool,
    pub tray: bool,
    pub status_icons: bool,
}

impl Default for BarPopouts {
    fn default() -> Self {
        Self {
            active_window: true,
            tray: true,
            status_icons: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LauncherUseFuzzy {
    pub apps: bool,
    pub actions: bool,
    pub schemes: bool,
    pub variants: bool,
    pub wallpapers: bool,
}

impl Default for LauncherUseFuzzy {
    fn default() -> Self {
        Self {
            apps: false,
            actions: false,
            schemes: false,
            variants: false,
            wallpapers: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LauncherAction {
    pub enabled: bool,
    pub name: String,
    pub icon: String,
    pub description: String,
    pub command: Vec<String>,
    pub dangerous: bool,
}

impl Default for LauncherAction {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            icon: String::new(),
            description: String::new(),
            command: Vec::new(),
            dangerous: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LauncherConfig {
    pub enabled: bool,
    pub show_on_hover: bool,
    pub max_shown: i32,
    pub max_wallpapers: i32,
    pub special_prefix: String,
    pub action_prefix: String,
    pub enable_dangerous_actions: bool,
    pub drag_threshold: i32,
    pub vim_keybinds: bool,
    pub favourite_apps: Vec<String>,
    pub hidden_apps: Vec<String>,
    pub use_fuzzy: LauncherUseFuzzy,
    pub actions: Vec<LauncherAction>,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            show_on_hover: false,
            max_shown: 7,
            max_wallpapers: 9,
            special_prefix: "@".into(),
            action_prefix: ">".into(),
            enable_dangerous_actions: false,
            drag_threshold: 50,
            vim_keybinds: false,
            favourite_apps: Vec::new(),
            hidden_apps: Vec::new(),
            use_fuzzy: LauncherUseFuzzy::default(),
            actions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OsdConfig {
    pub enabled: bool,
    pub hide_delay: i32,
    pub enable_brightness: bool,
    pub enable_microphone: bool,
    pub show_on_hover: bool,
}

impl Default for OsdConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_delay: 2000,
            enable_brightness: true,
            enable_microphone: false,
            show_on_hover: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BorderConfig {
    pub thickness: i32,
    pub rounding: i32,
    pub smoothing: i32,
    pub screen_rounding: i32,
}

impl Default for BorderConfig {
    fn default() -> Self {
        Self {
            thickness: 10,
            rounding: 25,
            smoothing: 20,
            screen_rounding: 0,
        }
    }
}

impl BorderConfig {
    /// Upstream `BorderConfig::minThickness()` is 2; values below are clamped.
    pub fn clamped_thickness(&self) -> i32 {
        self.thickness.max(2)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScaleConfig {
    pub scale: f64,
}

impl Default for ScaleConfig {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FontVariantConfig {
    /// `None` / empty inherits the style family.
    pub family: Option<String>,
    pub size: i32,
    pub weight: u16,
    pub italic: bool,
    pub vaxes: BTreeMap<String, serde_json::Value>,
}

impl FontVariantConfig {
    fn new(size: i32, weight: u16) -> Self {
        Self {
            family: None,
            size,
            weight,
            italic: false,
            vaxes: BTreeMap::new(),
        }
    }
}

impl Default for FontVariantConfig {
    fn default() -> Self {
        Self::new(14, 400)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FontStyleConfig {
    pub family: String,
    pub large: FontVariantConfig,
    pub medium: FontVariantConfig,
    pub small: FontVariantConfig,
}

impl Default for FontStyleConfig {
    fn default() -> Self {
        Self {
            family: "GoogleSansFlex".into(),
            large: FontVariantConfig::new(16, 400),
            medium: FontVariantConfig::new(14, 400),
            small: FontVariantConfig::new(12, 400),
        }
    }
}

impl FontStyleConfig {
    fn style(family: &str, large: (i32, u16), medium: (i32, u16), small: (i32, u16)) -> Self {
        Self {
            family: family.into(),
            large: FontVariantConfig::new(large.0, large.1),
            medium: FontVariantConfig::new(medium.0, medium.1),
            small: FontVariantConfig::new(small.0, small.1),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IconFontConfig {
    pub family: String,
    pub extra_large: FontVariantConfig,
    pub large: FontVariantConfig,
    pub medium: FontVariantConfig,
    pub small: FontVariantConfig,
}

impl Default for IconFontConfig {
    fn default() -> Self {
        // Mirrors upstream `static_cast<int>(48 / 1.33)` etc. (Qt points).
        Self {
            family: "Material Symbols Rounded".into(),
            extra_large: FontVariantConfig::new(36, 400),
            large: FontVariantConfig::new(24, 400),
            medium: FontVariantConfig::new(18, 400),
            small: FontVariantConfig::new(15, 400),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppearanceFont {
    pub scale: f64,
    pub headline: FontStyleConfig,
    pub title: FontStyleConfig,
    pub body: FontStyleConfig,
    pub label: FontStyleConfig,
    pub mono: FontStyleConfig,
    pub icon: IconFontConfig,
    pub clock: String,
    pub workspaces: String,
}

impl Default for AppearanceFont {
    fn default() -> Self {
        Self {
            scale: 1.0,
            headline: FontStyleConfig::style(
                "GoogleSansFlex",
                (32, 500),
                (28, 500),
                (24, 500),
            ),
            title: FontStyleConfig::style("GoogleSansFlex", (22, 500), (16, 500), (14, 500)),
            body: FontStyleConfig::style("GoogleSansFlex", (16, 400), (14, 400), (12, 400)),
            label: FontStyleConfig::style("GoogleSansFlex", (14, 500), (12, 500), (11, 500)),
            mono: FontStyleConfig::style("CaskaydiaCove NF", (16, 400), (14, 400), (12, 400)),
            icon: IconFontConfig::default(),
            clock: "Rubik".into(),
            workspaces: "Rubik".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnimDurations {
    pub scale: f64,
}

impl Default for AnimDurations {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppearanceAnim {
    pub durations: AnimDurations,
}

impl Default for AppearanceAnim {
    fn default() -> Self {
        Self {
            durations: AnimDurations::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TransparencyConfig {
    pub enabled: bool,
    pub base: f64,
    pub layers: f64,
}

impl Default for TransparencyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base: 0.85,
            layers: 0.4,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppearanceConfig {
    pub deform_scale: f64,
    pub rounding: ScaleConfig,
    pub spacing: ScaleConfig,
    pub padding: ScaleConfig,
    pub font: AppearanceFont,
    pub anim: AppearanceAnim,
    pub transparency: TransparencyConfig,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            deform_scale: 1.0,
            rounding: ScaleConfig::default(),
            spacing: ScaleConfig::default(),
            padding: ScaleConfig::default(),
            font: AppearanceFont::default(),
            anim: AppearanceAnim::default(),
            transparency: TransparencyConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GeneralApps {
    pub terminal: Vec<String>,
    pub audio: Vec<String>,
    pub playback: Vec<String>,
    pub explorer: Vec<String>,
}

impl Default for GeneralApps {
    fn default() -> Self {
        Self {
            terminal: vec!["foot".into()],
            audio: vec!["pwvucontrol".into()],
            playback: vec!["mpv".into()],
            explorer: vec!["thunar".into()],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GeneralConfig {
    pub logo: String,
    pub language: String,
    pub show_over_fullscreen: bool,
    pub media_gif_speed_adjustment: f64,
    pub session_gif_speed: f64,
    pub apps: GeneralApps,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            logo: String::new(),
            language: String::new(),
            show_over_fullscreen: false,
            media_gif_speed_adjustment: 300.0,
            session_gif_speed: 0.7,
            apps: GeneralApps::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServicesConfig {
    /// Linear gain ceiling (`1.0` = 100%).
    pub max_volume: f64,
    pub audio_increment: f64,
    pub brightness_increment: f64,
    pub visualiser_bars: i32,
}

impl Default for ServicesConfig {
    fn default() -> Self {
        Self {
            max_volume: 1.0,
            audio_increment: 0.1,
            brightness_increment: 0.1,
            visualiser_bars: 60,
        }
    }
}
