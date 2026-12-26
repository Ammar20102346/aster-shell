# Aster Shell

Aster is a Rust + GTK4 Wayland desktop shell for Hyprland: a vertical multi-monitor bar, live workspaces and focused-window info, a desktop-entry launcher, PipeWire volume control with an OSD, IPC/CLI, live configuration and Material 3-inspired styling.

This repository is a **vertical slice** (foundation + five end-to-end features), not yet a full desktop shell. It intentionally contains no placeholder pages for features outside this slice.

> **Audit status (2026-12-26):** an adversarial parity/release audit against Caelestia shell v2.6.0 (commit `e357dfb2`) found this repository **not feature-complete and not release-ready**. In particular, lock screen/authentication, notifications, dashboard/media, tray, network, Bluetooth, Nexus settings, installer/updater/rollback and many other reference features are absent, and reproducible IPC/socket robustness defects were found. See [docs/audit/FINAL_PARITY_REPORT.md](docs/audit/FINAL_PARITY_REPORT.md) and [docs/audit/RELEASE_READINESS_REPORT.md](docs/audit/RELEASE_READINESS_REPORT.md). The implemented slice was live-verified on Hyprland 0.57.2 and (core paths) nested Niri 26.04.

## Features

- **Multi-monitor bar** (layer namespace `aster-drawers`, Top layer): border frame, original Aster sparkle logo, workspaces pill, rotated active-window title with real app icon, clock and audio status. One layer surface per output, bound to GDK monitors by connector → geometry → single-output fallback, with live geometry/scale/hotplug reconciliation.
- **Live compositor state**: Hyprland native IPC request/event sockets (no polling); events trigger coalesced normalized snapshots for workspaces, windows, focus and fullscreen. Fullscreen closes the launcher; removed outputs destroy their surfaces and close panels attached to them.
- **Launcher**: real XDG `.desktop` discovery and search (favourites, hidden regexes, optional fuzzy matching), real `GtkEntry` keyboard input (type, Up/Down, Enter, Escape, optional vim keys), argv-only detached launching with field-code parsing, initial-tile icon fallback when icons are unavailable.
- **Volume + OSD**: native PulseAudio-protocol client (`libpulse` over PipeWire). State is subscription-driven (default sink, volume, mute); a real system volume/mute change shows the OSD on the focused output and hides it after `osd.hideDelay`. Service loss is an explicit `Unavailable` state; commands return typed errors.
- **IPC + CLI**: versioned JSON Lines protocol on `$XDG_RUNTIME_DIR/aster/shell.sock` with typed errors, peer-UID check, 0600 socket, bounded line/connection limits, timeouts and event subscriptions. CLI: `aster state|panel|shell|audio|launcher|config|doctor`.
- **Live configuration**: `~/.config/aster/shell.json` (v0 camelCase schema with audited defaults) and per-monitor overrides in `~/.config/aster/monitors/<output>/shell.json`. Inotify watcher with debounce; invalid files never replace a valid snapshot (`degraded` diagnostics, last-known-good preserved); writes go through a lock file, temp file, fsync, atomic rename and directory fsync; symlinked config files are followed.
- **Styling**: Material 3 palette from `~/.local/state/aster/scheme.json` (if present) or the built-in default scheme; bundled OFL Google Sans Flex registered with fontconfig; tokens for color, typography, spacing, rounding and motion; transparency `base`/`layers` with light-mode adjustment; Hyprland `ignore_alpha` layer-blur compatible alpha.

## Workspace

| Crate | Responsibility |
| --- | --- |
| `aster-core` | Pure domain models and reducer, cancel token, IPC DTOs, design tokens. No GTK, filesystem or sockets. |
| `aster-config` | Typed schema, validation/diagnostics, per-monitor overlay, atomic updates, watcher and last-known-good store. |
| `aster-compositor` | Compositor-neutral `CompositorSession` trait, capabilities, real Hyprland adapter (native sockets, Lua dispatchers, reconnect/resync), Niri adapter (nested Niri 26.04 core paths verified in the 2026-12-26 audit; live output-config refresh gap documented, no real-hardware verification), test double. |
| `aster-services` | Desktop-entry discovery/search/launch and PipeWire/Pulse audio client, plus test doubles. |
| `aster-ui` (lib + `aster-shell` bin) | GTK4 layer surfaces, Cairo/Pango rendering, surface manager, controller actor, IPC server, structured logging, session wiring. |
| `aster-cli` (`aster` bin) | CLI client, config validate/set, `doctor` diagnostics. |

## Build and run

Requirements: Rust ≥ 1.85, GTK 4.24 dev, `gtk4-layer-shell` 1.3 dev, Pango/Cairo, gdk-pixbuf, libpulse, fontconfig, and a Wayland session with `wlr-layer-shell` (tested on Hyprland 0.57.2).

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

## Verification

Automated: **59 tests pass** (core 11, config 11, compositor 6, services 6, UI controller 7 + render 10 + IPC server 4, CLI 4) and the release build has zero warnings.

Live Hyprland 0.57.2 (nested compositor, isolated XDG roots):

- one `aster-drawers` layer surface per output; IPC open/close/toggle verified for 20 consecutive cycles with no surface leaks; 3 hotplug cycles (add headless output → 2 surfaces; open launcher on it; remove output while open → panel closes, surface destroyed, back to 1 surface, no panic).
- keyboard via `wtype`: typing `aster` filtered to the two fixture `.desktop` apps, Down moved selection, Enter launched the detached fixture process (marker file) and closed/reset the panel; Escape closed a no-results query and reset state.
- real audio events: `wpctl set-volume @DEFAULT_AUDIO_SINK@ 0.37` reached the shell and showed the OSD in **43–73 ms**; OSD hid after its deadline (2–3 s); `aster audio set 0.42` appeared as 0.42 in `wpctl`; mute/unmute round-tripped.
- live config reload (revision bump, transparency/clock/OSD changes), corrupt JSON → `degraded` with last-known-good retained and invalid file untouched, per-monitor override applied with a global-only-key warning.
- IPC protocol checks: unsupported version, missing version, malformed JSON, oversized line, unknown method, typed capability/param errors, event subscription filtering; socket mode 600 / runtime dir 700.
- `aster doctor --json` exits 0 with config, IPC, compositor, audio and launcher source healthy.

Screenshots (`evidence/`): `bar_idle.png`, `bar_focused_window.png`, `launcher_open.png`, `launcher_typed.png`, `osd_volume.png` (Hyprland, 1233×1416).

## Known differences / not implemented in this slice

- No GPU SDF blob morph/shadow yet (Cairo rounded surfaces + soft shadow + fade animation); GPU SDF is the next milestone gate.
- Workspace active shape is a procedural sparkle/burst; full Material 3 shape path morphing is not implemented. `Icons` display mode falls back to shapes; mini window icons are initial tiles, not category glyphs.
- Bar `tray` and `power` (session drawer) entries are parsed but not drawn; status icons render only `audio`. Active-window icon uses the real app icon rather than a category glyph.
- Launcher: application search only (no `>` action modes/calculator/scheme/wallpaper/variant), no frequency database or clear button.
- OSD: volume only (no microphone/brightness sliders), vector speaker icon instead of Material Symbols glyph.
- Clock is 24-hour; locale 12h/AM-PM not implemented. Icons are drawn vectors or GTK icon-theme assets.
- Niri: core paths were live-verified in the 2026-12-26 audit on nested Niri 26.04 (`v26.04-modified`, winit backend); however live output/scale config refresh is not observed (the adapter ignores `ConfigLoaded`), output hotplug is unverified, and real-hardware Niri was not tested. See `docs/audit/`.
- Actual physical key presses were not synthesized; keybind registration, identical dispatcher execution via compositor IPC, and CLI toggling were verified. Desktop focus/IME/AT-SPI behavior needs real-session manual verification.

## Next milestone

1. GPU SDF/shape spike at S3 start (smooth-union blob morph and shadows in `GtkGLArea`/GSK, exact Material shape paths, 60 fps gate).
2. Launcher sub-modes (`>` actions, calculator, wallpaper/scheme pickers).
3. Notifications D-Bus server/history/DND, sidebar/toasts.
4. Dashboard/media/performance/audio popouts and in-process visualizer.
5. Isolated `ext-session-lock` process with PAM hardening; then settings/Nexus, CLI/dotfiles, packaging.

## License and credits

Aster Shell is licensed under **GPL-3.0-only** (see `LICENSE`). It is an independent Rust/GTK4 implementation whose design was informed by a parity audit of the GPL-3.0-only Caelestia project (shell v2.6.0 / cli v1.1.4, audit dated 2026-12-26); no upstream logos, QML/Quickshell runtime or branding are used. See `NOTICE` for attribution. The bundled Google Sans Flex font is licensed under the SIL Open Font License 1.1 (`assets/fonts/GoogleSansFlex-LICENSE.txt`).
