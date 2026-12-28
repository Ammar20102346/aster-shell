# Aster Shell

[![License: GPL-3.0-only](https://img.shields.io/badge/license-GPL--3.0--only-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange?logo=rust&logoColor=white)](https://www.rust-lang.org)
[![GTK4](https://img.shields.io/badge/GTK-4.24%2B-4A8CF7?logo=gtk&logoColor=white)](https://gtk.org)
[![Wayland](https://img.shields.io/badge/Wayland-Hyprland-58D3F7)](https://hyprland.org)
[![Status](https://img.shields.io/badge/status-vertical%20slice-yellow)]()

Aster is a Rust + GTK4 Wayland desktop shell for Hyprland: a vertical multi-monitor bar, live workspaces and focused-window info, a desktop-entry launcher, PipeWire volume control with an OSD, IPC/CLI, live configuration and Material 3-inspired styling.

> **Status:** this repository is a **vertical slice** (foundation + five end-to-end features), not yet a full desktop shell. Lock screen/authentication, notifications, dashboard/media, tray, network, Bluetooth, settings, installer/updater/rollback and other shell features are not implemented. It intentionally contains no placeholder pages for features outside this slice.

## Screenshots

| Launcher search | Bar with focused window | Volume OSD |
| --- | --- | --- |
| <img src="evidence/launcher_typed.png" width="280" alt="Launcher searching for apps"> | <img src="evidence/bar_focused_window.png" width="280" alt="Vertical bar showing the focused window"> | <img src="evidence/osd_volume.png" width="280" alt="Volume OSD on the right edge"> |
| <img src="evidence/launcher_open.png" width="280" alt="Launcher open over the desktop"> | <img src="evidence/bar_idle.png" width="280" alt="Vertical bar idle"> | |

All screenshots are captured from the real shell running in a Hyprland session; see [`evidence/`](evidence/) for the rest.

## Features

- **Multi-monitor bar** (layer namespace `aster-drawers`, Top layer): border frame, original Aster sparkle logo, workspaces pill, rotated active-window title with real app icon, clock and audio status. One layer surface per output, bound to GDK monitors by connector → geometry → single-output fallback, with live geometry/scale/hotplug reconciliation.
- **Live compositor state**: Hyprland native IPC request/event sockets (no polling); events trigger coalesced normalized snapshots for workspaces, windows, focus and fullscreen. Fullscreen closes the launcher; removed outputs destroy their surfaces and close panels attached to them.
- **Launcher**: real XDG `.desktop` discovery and search (favourites, hidden regexes, optional fuzzy matching), real `GtkEntry` keyboard input (type, Up/Down, Enter, Escape, optional vim keys), argv-only detached launching with field-code parsing, initial-tile icon fallback when icons are unavailable.
- **Volume + OSD**: native PulseAudio-protocol client (`libpulse` over PipeWire). State is subscription-driven (default sink, volume, mute); a real system volume/mute change shows the OSD on the focused output and hides it after `osd.hideDelay`. Service loss is an explicit `Unavailable` state; commands return typed errors.
- **IPC + CLI**: versioned JSON Lines protocol on `$XDG_RUNTIME_DIR/aster/shell.sock` with typed errors, peer-UID check, 0600 socket, bounded line/connection limits, timeouts and event subscriptions. CLI: `aster state|panel|shell|audio|launcher|config|doctor`.
- **Live configuration**: `~/.config/aster/shell.json` (v0 camelCase schema with defaults) and per-monitor overrides in `~/.config/aster/monitors/<output>/shell.json`. Inotify watcher with debounce; invalid files never replace a valid snapshot (`degraded` diagnostics, last-known-good preserved); writes go through a lock file, temp file, fsync, atomic rename and directory fsync; symlinked config files are followed.
- **Styling**: Material 3 palette from `~/.local/state/aster/scheme.json` (if present) or the built-in default scheme; bundled OFL Google Sans Flex registered with fontconfig; tokens for color, typography, spacing, rounding and motion; transparency `base`/`layers` with light-mode adjustment; Hyprland `ignore_alpha` layer-blur compatible alpha.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `aster-core` | Pure domain models and reducer, cancel token, IPC DTOs, design tokens. No GTK, filesystem or sockets. |
| `aster-config` | Typed schema, validation/diagnostics, per-monitor overlay, atomic updates, watcher and last-known-good store. |
| `aster-compositor` | Compositor-neutral `CompositorSession` trait, capabilities, real Hyprland adapter (native sockets, Lua dispatchers, reconnect/resync), Niri adapter (core session paths), test double. |
| `aster-services` | Desktop-entry discovery/search/launch and PipeWire/Pulse audio client, plus test doubles. |
| `aster-ui` (lib + `aster-shell` bin) | GTK4 layer surfaces, Cairo/Pango rendering, surface manager, controller actor, IPC server, structured logging, session wiring. |
| `aster-cli` (`aster` bin) | CLI client, config validate/set, `doctor` diagnostics. |

## Build and run

Requirements: Rust ≥ 1.85, GTK 4.24 dev, `gtk4-layer-shell` 1.3 dev, Pango/Cairo, gdk-pixbuf, libpulse, fontconfig, and a Wayland session with `wlr-layer-shell` (Hyprland is supported).

```sh
cargo build --release            # target/release/aster-shell, target/release/aster
cargo test --workspace           # 59 tests, no compositor required
./target/release/aster-shell --log-format pretty --log-level info
./target/release/aster state --json
./target/release/aster doctor --json
```

Environment: `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`, `ASTER_COMPOSITOR=hyprland|niri`, `ASTER_LOG`, `ASTER_NIRI_BIN`. Flags: `--socket`, `--config-dir`, `--compositor`, `--log-format`, `--log-level`.

### Hyprland setup

```lua
-- launcher keybind
hl.bind("SUPER + space", hl.dsp.exec_cmd("aster panel toggle launcher"))

-- localized blur when transparency is enabled
hl.layer_rule({
  name = "aster-drawers-blur",
  match = { namespace = "^aster-drawers$" },
  blur = true,
  ignore_alpha = 0.65, -- ≈ appearance.transparency.base - 0.03..0.07
})
```

Example config (`~/.config/aster/shell.json`):

```json
{
  "appearance": { "transparency": { "enabled": true, "base": 0.72, "layers": 0.35 } },
  "bar": { "clock": { "showSeconds": true } },
  "osd": { "hideDelay": 3000 }
}
```

Per-monitor override (`~/.config/aster/monitors/<output>/shell.json`) deep-merges over global config; global-only keys (e.g. `general.apps`, `appearance.transparency`, `services`) are ignored with a diagnostic.

## CLI and IPC

```sh
aster state [--json]
aster panel open|close|toggle [launcher] [--output NAME]
aster shell toggle <drawer> | isOpen <drawer> | close
aster audio get | set <volume> | up | down | mute | unmute | toggle-mute
aster launcher search <query>
aster config validate [--json] | set <dotted.key> <json-value> | reload | get
aster doctor [--json]
```

Exit codes: `0` success, `2` usage/params/unknown method, `3` unavailable/unsupported capability, `5` config invalid, `6` busy, `1` other failure.

IPC request format:

```json
{"v":1,"id":1,"method":"shell.panel.toggle","params":{"panel":"launcher","output":null}}
{"v":1,"id":1,"ok":true,"result":{"panel":"launcher","output":"eDP-1"}}
{"v":1,"id":1,"ok":false,"error":{"code":"unsupported_capability","message":"…","details":{}}}
```

Methods: `state.get`, `system.health`, `doctor.run`, `compositor.capabilities`, `shell.panel.open|close|toggle`, `launcher.search`, `audio.get|set_volume|set_muted|toggle_mute`, `config.get|reload`; `events.subscribe` with `types: ["state.changed","config.changed","health"]`. There is no shell-exec or unlock method.

## Testing

```sh
cargo test --workspace           # 59 tests, no compositor required
```

The test suite covers the core domain/config, compositor adapters, services, UI controller/rendering/IPC server and CLI without requiring a running compositor. Example screenshots are in `evidence/`: `bar_idle.png`, `bar_focused_window.png`, `launcher_open.png`, `launcher_typed.png`, `osd_volume.png`.

## Known differences / not implemented in this slice

- No GPU SDF blob morph/shadow yet (Cairo rounded surfaces + soft shadow + fade animation); GPU SDF is the next milestone gate.
- Workspace active shape is a procedural sparkle/burst; full Material 3 shape path morphing is not implemented. `Icons` display mode falls back to shapes; mini window icons are initial tiles, not category glyphs.
- Bar `tray` and `power` (session drawer) entries are parsed but not drawn; status icons render only `audio`. Active-window icon uses the real app icon rather than a category glyph.
- Launcher: application search only (no `>` action modes/calculator/scheme/wallpaper/variant), no frequency database or clear button.
- OSD: volume only (no microphone/brightness sliders), vector speaker icon instead of Material Symbols glyph.
- Clock is 24-hour; locale 12h/AM-PM not implemented. Icons are drawn vectors or GTK icon-theme assets.
- Niri: core session paths are implemented, but live output/scale config refresh and output hotplug are not handled yet.
- Desktop focus/IME/AT-SPI behavior has not been validated manually.

## Next milestone

1. GPU SDF/shape spike at S3 start (smooth-union blob morph and shadows in `GtkGLArea`/GSK, exact Material shape paths, 60 fps gate).
2. Launcher sub-modes (`>` actions, calculator, wallpaper/scheme pickers).
3. Notifications D-Bus server/history/DND, sidebar/toasts.
4. Dashboard/media/performance/audio popouts and in-process visualizer.
5. Isolated `ext-session-lock` process with PAM hardening; then settings/Nexus, CLI/dotfiles, packaging.

## License and credits

Aster Shell is licensed under **GPL-3.0-only** (see `LICENSE`). It is an independent Rust/GTK4 implementation whose design was informed by the GPL-3.0-only Caelestia project; no upstream logos, QML/Quickshell runtime or branding are used. See `NOTICE` for attribution. The bundled Google Sans Flex font is licensed under the SIL Open Font License 1.1 (`assets/fonts/GoogleSansFlex-LICENSE.txt`).

## Related projects

- **[clipvault](https://github.com/Ammar20102346/clipvault)** — Wayland clipboard history manager in Rust with a StatusNotifierItem tray and standalone Quickshell UI.
- **[GRUB Carousel](https://github.com/Ammar20102346/grub-carousel)** — turns HTML pages and images into a graphical GRUB UEFI boot menu.
- **[n](https://github.com/Ammar20102346/n-notes)** — terminal notes and tasks with SQLite FTS5 search, wiki links and static HTML export.
