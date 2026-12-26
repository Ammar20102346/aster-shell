# Final Adversarial Parity Report — Aster Shell vs pinned Caelestia

**Audit date:** 2026-12-26 (UTC)  
**Aster revision audited:** `88c133f49d16996ef5e62e08a154398bc362f4d8` (`Initial Aster Shell vertical slice (Rust + GTK4 for Hyprland)`)  
**Pinned official reference:** `caelestia-dots/shell` **v2.6.0** (`e357dfb27efd6fdc1313cf6f39e6003df4429a3b`), `caelestia-dots/cli` **v1.1.4** (`0a835419036758daa3600c50a52f38f2a4136e80`)  
**Companion document:** [RELEASE_READINESS_REPORT.md](RELEASE_READINESS_REPORT.md)

> **Verdict: FAIL for feature-complete / full parity.** Aster is a working, testable **vertical slice** (bar, workspaces/focused window, app-search launcher, PipeWire volume + OSD, IPC/CLI, live config, basic styling) on Hyprland, with core paths now also exercised live on Niri. It is **not** a complete Rust reimplementation of the reference: most reference modules and all security-sensitive lock/authentication functionality are absent. Do **not** call this "100% compatible" or feature-complete.

---

## 1. Environment, method and evidence

- **Host:** Arch Linux, kernel `7.3.9-arch1-1`, host Hyprland `0.57.2` (`11cbc6c5…`), host display HDMI-A-1 2560×1440, 15 GiB RAM.
- **Aster test build:** release binaries `target/release/aster-shell` and `target/release/aster`; `cargo test --workspace` → **59 passed, 0 failed** (host and clean container).
- **Hyprland live tests:** nested Hyprland `0.57.2`, isolated XDG roots under `/tmp/opencode/audit/h_*`, output `WAYLAND-1` 1233×1416 (scale 1; also 1.5 via monitor reload), shared host PipeWire (`PULSE_SERVER=unix:/run/user/1000/pulse/native`), host audio restored after tests.
- **Niri live tests:** nested Niri `26.04 (v26.04-modified)` winit backend running on host Wayland, output `winit` 1233×1416 scale 1. Input was driven by real `.desktop` fixture files, real `zenity` windows, `wtype` virtual-keyboard events, `wpctl`/PipeWire events, `niri msg`, and raw JSON-Lines IPC.
- **Clean Arch build/test:** `docker.io/library/archlinux:latest` in rootless Podman; packages `rust 1:1.101.0-1`, `gtk4 1:4.24.2-1`, `gtk4-layer-shell 1.3.0-1`, `pango`, `cairo`, `gdk-pixbuf2`, `libpulse`, `fontconfig`, `gcc`; source copied without `target/`; tests and release build passed. This is a **source build**, not an installation (no installer or package recipe exists).
- **Reference visual capture:** pinned `shell` v2.6.0 QML plus its C++ plugin built from tag source (317 Ninja targets) into an isolated prefix, run with Quickshell `0.3.2` under the same nested Hyprland. Screenshots: `evidence/screenshots/upstream-v2.6.0/`. Caveats: the host's installed `caelestia-shell 2.5.0` was not used for capture (only `qs`, `quickshell-git`); the isolated runtime lacked PipeWire access for upstream, so upstream OSD could not be captured; upstream idle includes its own "Config loaded" toast and its own fallback wallpaper. The capture is a reference for bar/launcher comparison, not a pixel-diff laboratory.
- **Method:** live exercises below were run adversarially (default, empty, error, disabled, malformed, overloaded, kill/crash/restart, hotplug, audio-device switch, subscription flood, connection exhaustion, `--socket` abuse, config permission failure), each writing machine-readable results under `evidence/results/` and logs/screenshots under `evidence/`.

### Evidence index

| Evidence | Path |
| --- | --- |
| Hyprland core (launcher, windows, audio, OSD, config, per-monitor, hotplug) | `evidence/results/hyprland-core.results.json` |
| Hyprland states/lifecycle (restart, compositor loss, empty, overloaded, audio unavailable) | `evidence/results/hyprland-states.results.json` |
| Hyprland stress/security (60 s subscription, IPC perf, connection cap, slow subscriber, `--socket` bug, symlink config) | `evidence/results/hyprland-stress-security.results.json` |
| Hyprland IPC dead-subscriber leak reproduction | `evidence/results/hyprland-ipc-subscriber-leak.results.json` |
| Hyprland scaling (config reload, `hl.monitor` eval, startup scale) | `evidence/results/hyprland-scaling-*.results.json` |
| Niri live, restart, config reload, scale probe | `evidence/results/niri*.results.json` |
| Upstream v2.6.0 capture | `evidence/results/upstream-capture.results.json` and `evidence/screenshots/upstream-v2.6.0/` |
| Clean Arch build/test log | `evidence/results/arch-container-build-test.log` |
| Static security inventory, metadata | `evidence/results/static-audit.txt`, `evidence/results/metadata.json` |
| Screenshots | `evidence/screenshots/{hyprland,hyprland-scale,niri,upstream-v2.6.0}/` |

---

## 2. Feature matrix (every audited row)

Status legend: **Verified** = live-verified and/or automated-tested for what is implemented; **Partial** = works in the slice with listed gaps; **Missing** = no implementation; **Unverified** = present but not exercised; **Fail** = required behavior fails. Reference rows are derived from the pinned `shell` v2.6.0 tree (`modules/`, `services/`, `daemons/`, `plugin/src/Caelestia/Config`) and `cli` v1.1.4 subcommands.

### 2.1 Foundation, lifecycle, compositors

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 1 | Pure Rust workspace, no QML/Quickshell runtime | 6 crates, Rust + GTK4/Cairo/Pango | `Cargo.toml`, 59 tests pass host + clean Arch container | Verified for slice |
| 2 | Hyprland adapter: native IPC sockets, events, coalesced snapshots, reconnect/resync, Lua dispatchers | Implemented; live event-driven | Workspace/window/focus events, `hyprctl reload`, 3 hotplug cycles, compositor loss/restart, 10/20 toggles | Verified (slice) |
| 3 | Niri adapter / sized-surface topology | Implemented | Live on nested Niri 26.04: launcher, layers `aster-bar`/`aster-launcher`/`aster-osd`, windows/workspaces, OSD, config, restart | **Partial** — scale/output config reload not observed (F-06); hotplug unverified |
| 4 | One surface per output, binding, hotplug reconciliation, removed-output cleanup | Implemented for Hyprland; Niri single nested output | Hyprland: outputs `WAYLAND-1`+`HEADLESS-{1,2,3}`; 2 layers when 2 outputs; launcher on removed output closes; panel on primary survives other-output removal; 3 cycles clean, no panic | Verified Hyprland; **Unverified Niri hotplug** |
| 5 | Shell graceful stop / crash / duplicate-instance handling / stale socket recovery | Implemented | SIGTERM: rc 0, socket removed, layers gone; SIGKILL: layers gone, stale socket remains, restart reclaims; duplicate instance exits 6 with explicit log; Niri same via `niri msg layers`; socket mode `0600`, dir `0700` | Verified both compositors |
| 6 | Compositor restart / loss | Reference is a Wayland client too; Aster exits when compositor dies | Hyprland killed: log `Gdk-Message: Error flushing display: Broken pipe`, shell exits 1, stale socket left; new Hyprland+shell recovers, 1 layer, state healthy; Niri killed: exits 1 (`Connection reset by peer`), new Niri+shell recovers, doctor rc 0 | Verified (recovery requires shell restart; cannot survive compositor exit) |
| 7 | Compositor config reload (`hyprctl reload`, Niri config watch) | Hyprland refreshes; Niri omits `ConfigLoaded` | Hyprland `hyprctl reload` rc 0, healthy, launcher opens; Niri config file scale change applied by Niri (1233×1416@1 → 822×944@1.5) but Aster state stayed 1233×1416@1.0 and logged nothing | **Fail (Niri, F-06)**; Hyprland verified |
| 8 | Scaling / geometry changes | Hyprland reload path works; Hyprland `hl.monitor` eval emits no event; Niri stale | Start at scale 1.5: ready, layer OK, launcher typed `aster` → 3 items, OSD shown; live `hl.monitor` 1.0→1.5: monitor changed, Aster stayed stale (no compositor event); live config edit+reload 1→1.5→1: Aster updated rect/scale, layers stayed 1, launcher OK; Niri output scale/config stale | **Partial** (F-06; F-11 expected Hyprland behavior) |
| 9 | Fullscreen handling (hide bar/close drawers) | Present in code | Not live-exercised in this audit | Unverified |

### 2.2 Bar

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 10 | Vertical multi-monitor bar, Material tokens, frame, logo, click-through input regions | Implemented | Live Hyprland + Niri screenshots; `aster-drawers` Hyprland layer, `aster-bar` Niri sized layer; logo is intentional Aster rebrand sparkle | Verified (slice); full visual parity not met |
| 11 | Workspaces: active/occupied/unoccupied, switching, config (`shown`, labels, perMonitor, `activeTrail`, background, scroll, ignored tags) | Shapes mode only in practice; switching live | Hyprland workspace 1/2 active events; workspace pills + 4 slots; `showUnoccupied` placeholders; Niri workspaces 1/2 active; config fields parsed; Icons mode falls back to shapes, mini icons are initial tiles, special/scroll/click focus untested | **Partial** |
| 12 | Active window title/icon, focus tracking, compact/inverted, hover popout | Live focus title/app id; no popout | Hyprland: zenity focused → `title="Aster Audit Window"`, `app_id="zenity"`, `workspace="1"`; close → null; Niri same with id `2`; window closed cleanly; compact/inverted untested; no popout | **Partial** |
| 13 | Clock (date, seconds, icon, 24h/12h, hover/scroll) | 24h clock/date/vector icon; seconds live reload tested | Default screenshot; per-monitor `showSeconds=true` applied live + screenshot `09_per_monitor_seconds.png` / `35_niri_per_monitor_seconds.png`; no 12h/locale/hover/scroll | **Partial** |
| 14 | Status icons: network, bluetooth, battery, microphone, keyboard layout, lock status, audio | Only audio icon supported and disabled by default; others missing | Schema parses ids; renderer draws only audio when enabled; default screenshots show no status icons; upstream has a full status/power cluster | **Missing** |
| 15 | Tray, power/session button, popouts (audio/network/bt/battery/kblayout/lock/tray/activeWindow), bar scroll actions | Absent | No rendering code; grep/README confirmation | **Missing** |
| 16 | Bar hover reveal, drag gestures, pointer scroll actions | Config fields exist; pointer hover not exercised | `bar_should_show`/input-region code present; no pointer simulation in this audit; no scroll-action behavior verified | **Unverified / Partial** |

### 2.3 Launcher

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 17 | XDG `.desktop` discovery/filtering (Hidden, NoDisplay, OnlyShowIn/NotShowIn, TryExec, Type=Application, dedupe, size limit, symlinks) | Implemented | 8 fixture files → 3 entries (`Alpha`, `Beta`, `Broken`); hidden/OnlyShowIn/TryExec/Link excluded | Verified via unit + live entry count |
| 18 | App search, ordering, fuzzy option, favourite/hidden regexes | Implemented | Query `aster` live → `[Aster Beta, Aster Alpha, Aster Broken]` on both compositors; 600-app fixture; hidden regex `^aster-overload-59[0-9]\.desktop$` reduced query from 10→0 while 589 remained; favourite regex moved `Aster Audit App 589` first with `favourite=true`; fuzzy unit-tested, not live | Verified (slice) |
| 19 | Keyboard/IME entry: type, Up/Down wrap, Enter activate, Escape close, optional vim keys, reset | `GtkEntry`, real `wtype` input | Hyprland & Niri: typed `aster`, Down selects index 1 (`Aster Alpha`), Enter launches detached fixture marker `alpha` and closes; Escape closes/reset; `Tab` moves selection only with `vimKeybinds=true`; 20 Hyprland toggles alternate, 10 Niri toggles alternate, layers stable; no real IME/AT-SPI test | Verified (slice) |
| 20 | Launch failures / entry disappears / missing app | Explicit recoverable notice | `Aster Broken` → panel stays open, notice `Failed to launch Aster Broken: cannot launch /nonexistent/...`; Escape closes, reopen clears notice | Verified |
| 21 | Empty source, no results, loading states | Empty/no-results explicit; **no loading state** | Empty XDG dirs: `desktop_entry_count=0`, source `unavailable`/`launcher_source_empty`, launcher opens showing "Applications unavailable / No .desktop entries…"; `zzzz` → "No results"; 600 apps: IPC ready 43–143 ms, first layer 139–342 ms, no loading indicator (discovery synchronous before GTK start) | Empty/no-results Verified; **Loading Missing** |
| 22 | Overloaded launcher (600 apps, long/Unicode names, long comments, invalid file) | Implemented with scrolling | 600 fixtures → 600 search results; UI shows max 7 rows; 9×Down selected index 9 (`Aster Audit App 009`), screenshots `12_overloaded_launcher.png`, `13_overloaded_scrolled.png`; invalid desktop file warned, no crash | Verified |
| 23 | Real icon theme rendering vs initial fallback | Live runs show initial-letter tiles `A` for all fixtures despite `Icon=utilities-terminal`; upstream uses real theme icons | `02_launcher_open.png` vs `41_upstream_launcher_open.png` | **Partial gap** |
| 24 | Actions (`>` prefix), calculator, scheme/variant picker, wallpaper picker/carousel, usage-frequency DB, clear button, placeholder/command hint | Absent; placeholder is "Search applications…" vs upstream `Type ">" for commands` | README, code grep; upstream screenshot | **Missing** |
| 25 | Drag/hover open, panel keyboard modes, focus | Modal launcher keyboard exclusive verified; drag/hover absent/unverified | IPC open + wtype; pointer drag not implemented/tested | Partial |

### 2.4 Audio, OSD, device changes

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 26 | Real PipeWire/PulseAudio subscription client (no polling), volume/mute, reconnect | Implemented with libpulse over host pipewire-pulse | `wpctl set-volume … 0.37` → Aster volume 0.369995 and OSD visible in **80.8 ms** (Hyprland) / **120.9 ms** (Niri); `aster audio set 0.42` → `wpctl get-volume` `Volume: 0.42`; mute toggle → `[MUTED]` → unmute; `up`/`down` from 0.30 → 0.40 → 0.30; invalid text/out-of-range → rc 2, unchanged; `audio get` typed | Verified (slice) |
| 27 | Audio device/default-sink changes | Subscription sees default sink change | Live: `pactl load-module module-null-sink sink_name=aster_audit_null`, `set-default-sink aster_audit_null` → shell sink `aster_audit_null`, health available, CLI set 0.55 visible via `wpctl`; restore default + unload module → shell returns to original `alsa_output…`; original volume/mute restored | Verified (slice) |
| 28 | Audio unavailable / recovery / no false OSD | Explicit unavailable state | `PULSE_SERVER=unix:/tmp/opencode/audit/no-such-pulse-server` → `state=unavailable`, code `pulse_connect_failed`, reason `PAErr(-1)`; `audio set`/`toggle-mute` → rc 3 `service_unavailable`; host volume changes produce no OSD, shell stays alive; restart with real server → available; no recovery errors | Verified |
| 29 | Volume OSD, hide delay, disabled state, focused-output routing | Implemented | OSD visible + auto-hide verified on both compositors; `osd.enabled=false` volume change 0.61 produced no OSD; screenshots `06_osd_volume.png`, `34_niri_osd.png`; multi-output OSD routing not exercised | Verified single-output; multi-output untested |
| 30 | OSD drag/click pointer control | Code exists (`osd_volume_at`, `AudioSet`), pointer not simulated | Not exercised | Unverified |
| 31 | Microphone/brightness/keyboard-layout OSDs, visualizer, slider labels | Absent | No implementation | **Missing** |

### 2.5 Configuration

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 32 | Typed defaults, semantic validation, unknown-key diagnostics, unknown-key preservation | Subset schema only | Defaults load; type/semantic errors produce JSON pointers (`/osd/hideDelay`, `/launcher/maxShown`); unknown key warns and survives `config set`; existing unknown keys preserved; upstream has hundreds of fields across background/dashboard/lock/notifs/sidebar/utilities/nexus/session etc. not present | **Partial** (config parity far from complete) |
| 33 | Live reload, debounce, self-write dedupe, revision semantics, last-known-good | Implemented | Valid file reloaded live; malformed JSON and semantic-invalid files → `degraded=true`, errors>0, revision unchanged, effective settings retained, raw file untouched, launcher still works; fix → recovered; Niri same; revision only bumps on effective valid change | Verified (slice) |
| 34 | Per-monitor overlay merge, global-only rejection, disabled output/launcher/OSD | Implemented with diagnostics bug | Hyprland `monitors/WAYLAND-1` & `HEADLESS-*`, Niri `monitors/winit`: showSeconds applied, `general.apps` rejected with warning, per-output listed; malformed or wrongly typed overlay skipped with error diagnostic, file untouched, effective falls back to global; **but `degraded` stays `false`** while `error_count>0`; `config validate` rc 5; `enabled=false` removes layer surfaces & IPC open rc 3; `launcher.enabled=false` IPC open rc 3; OSD disabled suppresses OSD; restore works | Partial — F-07 |
| 35 | Atomic writes, locks, symlinks, failed-write safety | Implemented | Config dir chmod 500: `config set` rc 1 Permission denied, file hash unchanged, effective unchanged, no temp leftovers; restore perms → write succeeds, watcher applies live; `config set` on invalid file rc 5, file unchanged; symlinked `shell.json`: external target edit detected, `config set` preserves symlink and updates target, live reload | Verified (slice) |
| 36 | Backup/restore, rollback, settings presets | Absent | No backup/rollback mechanism; no disk snapshot of last-known-good (in-memory only) | **Missing** |

### 2.6 IPC, CLI, keybindings, resources

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 37 | Versioned JSONL IPC, typed errors, peer UID, 0600 socket, 0700 dir, 1 MiB line cap, timeouts | Implemented | Raw socket: v=2 → `unsupported_version`; missing v / bad JSON → `bad_request`; unknown method → `unknown_method`; >1 MiB → `bad_request` & close; dashboard → `unsupported_capability`; bad output/panel/volume → typed errors; socket `0600`, dir `0700`; `SO_PEERCRED` UID check in code (cross-UID live test not possible because dir is 0700; no separate-UID probe performed) | Verified except cross-UID live and F-04/F-05 |
| 38 | Event subscriptions (`state.changed`, `config.changed`, `health`), filtering, slow subscriber isolation | Implemented, with disconnect-reaping bug | 60.1 s subscription + 250 launcher toggles received exactly 250 `state.changed`, seq 16→265, stayed open; slow subscriber flooded with 700 events drained 167 then server closed it, shell stayed reachable/alive; **64 subscribe+close cycles blocked all new IPC for >1.5 s (CLI failed after 6257 ms) until one PipeWire event freed tasks in 67.8 ms (F-04)** | Partial — F-04 |
| 39 | 64-connection cap, backpressure, partial-line handling | Bounded at 64; no per-read idle timeout | Holding 63–64 connections blocks the next request until one closes (after close, pending request completes in 0.2 ms); `read_line_bounded` has no idle timeout, so same-UID clients can hold permits with partial lines | Partial — local same-UID DoS note |
| 40 | IPC performance | — | 1000 sequential `state.get` on one connection: 0 errors, avg 0.032 ms, p95 0.039 ms, p99 0.071 ms, max 0.125 ms | Verified |
| 41 | CLI surface: upstream `caelestia` (`shell`, `wallpaper`, `scheme`, `theme`, `screenshot`, `record`, `resizer`, `emoji`, `clipboard`, `toggle`, `install`, `update`) | Aster CLI has only slice commands (`state`, `panel`, `shell`, `audio`, `launcher search`, `config`, `doctor`); typed exit codes | All slice commands exercised live; upstream CLI commands absent | **Partial** (own CLI verified; upstream CLI parity Missing) |
| 42 | Hyprland keybindings (`hl.bind`/dispatcher) | Bind line present in sample harness; CLI toggle verified; physical key event not synthesized | `hyprctl binds` registration was verified in the earlier slice run; this audit verified the same CLI command path, not a hardware key press | Partial/Unverified physical key |
| 43 | Long-running resources / leaks | No obvious leak; high baseline memory | 60.1 s subscription: RSS 346–359 MB, PSS 139–152 MB (fluctuating), FDs 51–54 while test sockets open and 50 after close (baseline 49), threads 10–11; 1000 IPC calls stable; baseline RSS ~244–347 MB and PSS ~65–144 MB depending on stage | Verified operationally; memory footprint noted |

### 2.7 Styling and visual parity

| # | Reference feature / audit row | Aster status | Evidence / result | Verdict |
| --- | --- | --- | --- | --- |
| 44 | Material palette (`scheme.json` / default catppuccin mocha tonalspot), bundled Google Sans Flex, tokens | Implemented for slice | Font registration logged; scheme fallback default; transparency config applied live (`07_transparency_clock.png`); `scheme.json` invalid/missing falls back | Verified (slice) |
| 45 | Exact M3 shape paths, blob morph, SDF shadows, layer blur | Not implemented | Cairo rounded rects, procedural burst/gear approximation, simple fade/slide (400 ms panel, ~150 ms OSD), Niri whole-surface blur vs Hyprland alpha-cutoff rule; no GPU SDF | **Missing / gap** |
| 46 | Hover, focus, transitions, popouts visual states | Focus/selected row rendered; hover/animation parity unverified | Static screenshots only; upstream launcher uses real icons/empty-state layout/clear button; Aster differs; pointer hover not exercised | **Partial / Unverified** |
| 47 | Background, wallpaper, desktop clock, visualiser | Absent | Aster overlay is transparent over compositor/host background; upstream renders its fallback wallpaper | **Missing** |

### 2.8 Reference modules absent from Aster

| # | Reference module(s) / feature row | Aster status | Verdict |
| --- | --- | --- | --- |
| 48 | **Lock screen** (`modules/lock/*`: `WlSessionLock`, every-output lock surfaces, PAM, fingerprint/face auth hooks, failure/retry, recovery, lock IPC, idle/suspend lock, crash safety) | **No lock code, no PAM/auth, no ext-session-lock use, no idle lock**; upstream default `lock.enabled=true` | **Missing — critical gate fail (F-01)** |
| 49 | **Notifications**: D-Bus `org.freedesktop.Notifications` server, history, DND, grouping, action lists, inline reply, images, toasts | Absent (upstream `services/Notifs.qml`, `modules/notifications`, `modules/sidebar`) | Missing |
| 50 | **Dashboard**: weather, performance/resources (CPU/memory/network/storage/battery), media player (MPRIS, lyrics, cover art, visualiser), calendar/user | Absent (upstream `modules/dashboard/*`, `services/Players.qml`, `Weather.qml`) | Missing |
| 51 | **Sidebar** notification dock/groups/action lists | Absent | Missing |
| 52 | **Utilities**: quick toggles, idle inhibitor, recording card/list/delete, toasts | Absent | Missing |
| 53 | **Session drawer / power menu** (lock/suspend/reboot/shutdown/logout, GIFs) | Absent | Missing |
| 54 | **Tray** (StatusNotifier/DBus menus) and tray popout | Absent | Missing |
| 55 | **Network** (NetworkManager/Nmcli status, SSID/VPN, popout, add/edit saved networks) | Absent | Missing |
| 56 | **Bluetooth** (adapter/device status, popout, Nexus pairing/detail) | Absent | Missing |
| 57 | **Battery monitor/status/popout** | Absent | Missing |
| 58 | **Brightness/DDC/backlight** service + OSD + Nexus page | Absent | Missing |
| 59 | **Weather** service/page/dashboard | Absent | Missing |
| 60 | **Nexus settings app** (About, Apps, Audio, Bluetooth, Network, Panels, Services, Wallpaper & style, Language/Region, Windows rules) | Absent | Missing |
| 61 | **Daemons**: GameMode, IdleInhibit, IdleMonitors, BatteryMonitor, Shortcuts/global shortcut registration | Absent | Missing |
| 62 | **Services**: Colour/scheme generation & templates, Wallpapers, Players, Recorder, VPN, Screens, Time/clock timezone, Weather, Nmcli, Brightness | Only PulseAudio and a minimal scheme-file reader exist | Missing |
| 63 | **Area picker, window info/preview, screen capture/recording** | Absent | Missing |
| 64 | **Session/CLI tooling**: clipboard, emoji, install, record, resizer, scheme, screenshot, toggle, update; install/update/rollback/backup | Absent | Missing |
| 65 | **Suspend/resume and idle locking** | No idle/suspend handling; not exercised on host (deliberately avoided disrupting the desktop); task could not pass without lock/idle implementation | Missing / Not tested |

---

## 3. Requested test categories — results

| Requested test | Result | Evidence |
| --- | --- | --- |
| Default state | PASS: `WAYLAND-1` output, `aster-drawers` layer, 3 filtered fixture entries, audio available; 59 unit tests; clean Arch source build | `hyprland-core.results.json` baseline |
| Empty state | PASS (slice): zero `.desktop` entries → `desktop_entry_count=0`, `launcher_source_empty`, explicit "Applications unavailable" UI, search count 0; doctor reports `launcher_source: warn` but rc 0 | `hyprland-states.results.json` empty_state; `11_empty_launcher.png` |
| Loading state | **FAIL/Missing**: no loading indicator; discovery is synchronous before GTK/UI start (600 entries: IPC ready 43–143 ms, first layer 139–342 ms) | `hyprland-states.results.json` overloaded.startup_timing |
| Error states | PASS (slice): nonexistent Exec → notice; malformed config → degraded + retained; missing Pulse server → unavailable + rc 3 commands + no OSD; bad compositor signature/no env/bad Niri binary → exit 3 explicit logs; unknown output/panel/method/bad params typed errors | core/states results |
| Disabled states | PASS (slice): `enabled=false` removes layers & rejects IPC open; `launcher.enabled=false` rejects open; `osd.enabled=false` suppresses OSD; all restored live on Hyprland and Niri | core/disabled_states, niri results |
| Overloaded state | PASS (slice): 600 apps, long/Unicode names/comments, malformed desktop file, scrolling, hidden/favourite regex, 700-event flood, slow subscriber, 64-connection cap, >1 MiB line, 1000 IPC calls; IPC dead-subscriber leak found | states, stress, ipc-leak results |
| Compositor restart | PASS (with Wayland limitation): Hyprland/Niri loss exits shell rc 1 (Wayland client cannot survive); fresh compositor + shell recover; `hyprctl reload` refreshes live | states/compositor_restart, niri-restart |
| Shell restart | PASS: SIGTERM clean (rc 0, socket/layers cleaned), SIGKILL stale socket reclaimed on restart, duplicate instance rc 6, layers exactly one | states/lifecycle, niri/restart |
| Output hotplugging | PASS on Hyprland (3 headless add/remove cycles; per-output override; open launcher on hotplug output; removal closes panel; primary-panel survival). Niri nested winit exposes no output create and `output off/on` did not change output or emit events → **unverified** | core/hotplug, niri-scale-output |
| Scaling | Hyprland: start at 1.5 and live config-reload 1→1.5→1 PASS; `hl.monitor` eval no event → stale until reload (compositor behavior). Niri: `niri msg output scale` & config file scale changed Niri to 822×944@1.5 while Aster stayed stale → **FAIL (F-06)** | scaling results, niri-scale-output, niri-config-reload |
| Per-monitor settings | PASS (slice) with diagnostics bug: Hyprland `WAYLAND-1` and `HEADLESS-*`; Niri `winit`; global-only key rejected with warning; malformed overlay skipped with errors but `degraded=false` | core/per_monitor, niri/config_states |
| Audio device changes | PASS (slice): default sink switched to temporary null sink and back, shell observes sink change, controls work; host sink/volume restored | core/audio_device_change |
| Network changes | **Not implemented** — no network service/UI; untestable | grep / matrix #55 |
| Bluetooth / media player appearance/disappearance | **Not implemented** — no Bluetooth or MPRIS code; untestable | grep / matrix #56/#50 |
| Suspend/resume and idle locking | **Not implemented / not tested**: no idle/suspend or lock code; host suspend deliberately not triggered. No evidence this gate can pass | matrix #48/#65 |
| Malformed config and failed writes | PASS (slice): malformed JSON, semantic errors, per-monitor bad files, read-only dir write failure, `config set` on corrupt file, symlink target, unknown-key preservation; F-07 noted | core/config, stress/symlink_config |
| Missing optional dependencies | PASS for available cases: missing Pulse server, missing Hyprland/Niri sockets, missing Niri binary, empty desktop dirs. Not tested: missing linked shared libraries (loader-level), missing libpulse (host/container have it), missing CLI on launcher launch (Exec failure equivalent) | states/startup_failures & audio_unavailable |
| Interrupted installation and updates | **Cannot test — no installer/updater/package exists.** Clean Arch build/test only | matrix #64, arch log |
| Backup restoration and rollback | **Cannot test — no backup/rollback feature.** In-memory last-known-good only | matrix #36 |
| Long-running subscriptions and resource usage | PASS with bug: 60.1 s, 250 events, no disconnect; 1000 IPC 0.032 ms avg; FDs/threads stable; memory high but stable; F-04 dead-subscriber leak | stress, ipc-leak, states memory |
| Clean Arch installation in isolated environment | **Build/test PASS, installation FAIL**: rootless Podman `archlinux:latest`, full dependency install, copy source, 59/59 tests pass, release build finishes zero warnings, artifacts 3.60 MB `aster` / 10.03 MB `aster-shell`; no PKGBUILD/install script/update/rollback exists | `arch-container-build-test.log` |

---

## 4. Security review

| Requirement / area | Result | Details |
| --- | --- | --- |
| Locking covers every output | **FAIL** | Aster has no session-lock implementation and never requests `ext-session-lock`; cannot lock any output. Upstream reference has `modules/lock` (`WlSessionLock`, per-output `LockSurface`) enabled by default. |
| Authentication failure and recovery | **FAIL / N/A** | No PAM/fingerprint/face code exists in Aster; no auth failure/recovery path to test. Upstream has PAM and configurable retries. |
| Shell crash cannot bypass an active session lock | **FAIL / N/A** | No Aster lock exists; therefore no guarantee. Shell crash behavior itself is clean (layer surfaces disappear, stale socket reclaimed on restart), but that is not a lock. |
| Credentials not logged/exposed via IPC | **PASS for the implemented surface (absence of credential subsystem)** | No password/token/secret/auth fields or PAM code in `crates/`. IPC allowlist has no shell/exec/unlock method. Logs reviewed in static audit and live runs contain no credentials. `config.get` returns only typed config/diagnostics. Note: serde error diagnostics can echo the invalid scalar for known keys; no credential-bearing key exists in the schema. |
| Unsafe code | Reviewed — 5 sites, no blocking issue found | `libc::getuid` (`ipc_server.rs:118`, `paths.rs:46`), `flock` lock/unlock (`store.rs:1000/1018`), `FcConfigAppFontAddFile` (`fonts.rs:42`), `pre_exec(setsid)` (`desktop.rs:656`). FFI arguments are validated/NUL-terminated; `pre_exec` closure only calls `setsid` and returns OS error; no raw pointer arithmetic, no `unsafe` in crypto/protocol code. Not run under Miri/ASan; not proof of absence. |
| Privileged operations | None / low risk | No setuid, `pkexec`, Polkit, `sudo`, or capability-raising code. Runs as desktop user; default socket dir 0700, socket 0600, `SO_PEERCRED` UID equality check. **Exception:** `--socket` arbitrary-parent chmod and non-socket unlink (F-05). |
| External command execution | Argv-only, no shell interpolation | `launch_entry` (`desktop.rs`) parses `.desktop` Exec with quote/field-code rules, calls `Command::new(program).args(args)` (optionally prefixed by configured terminal argv), sets `setsid` via `pre_exec`, stdio null, reaps child on detached thread. No `sh -c` invocation by Aster (test fixture explicitly has `Exec=sh -c …`, which is the fixture's choice). Niri adapter spawns the configured `niri` binary with fixed args; Hyprland adapter uses native Unix sockets and `lua_escape` for workspace id in Lua dispatcher. `.desktop` files remain trusted input by design; no app sandboxing. |
| Template hooks / privileged install hooks | None present | No installer, no template processing, no hooks; also means install/update/rollback feature is missing (F-03). |
| IPC hardening test results | Partial | Protocol bounds and typed errors verified; 64 connections cap works; slow subscriber disconnected on lag/write timeout; **dead-subscriber leak (F-04)** blocks all IPC after 64 subscribe+close cycles until an unrelated event; partial-line clients can hold permits indefinitely (no idle read timeout). All attacker models here are same-UID local. |
| Data-loss / filesystem safety | Finding F-05 + config behavior | Config atomic writes, lock, fsync, symlink-follow, failed-write preservation all verified good. However `start_ipc_server` chmods the parent of `--socket` to 0700 and unlinks any existing non-connectable path: live sentinel regular file deleted and parent mode changed 755→700. Default `$XDG_RUNTIME_DIR/aster/shell.sock` path is protected by 0700 runtime dir but the same code path should only remove sockets, not arbitrary files. |

---

## 5. Visual parity vs pinned upstream v2.6.0

Reference captures: `evidence/screenshots/upstream-v2.6.0/40_upstream_idle.png`, `41_upstream_launcher_open.png`, `42_upstream_launcher_typed.png`. Aster captures: `evidence/screenshots/hyprland/*`, `hyprland-scale/*`, `niri/*`.

| Aspect | Upstream v2.6.0 (captured) | Aster (captured) | Assessment |
| --- | --- | --- | --- |
| Canvas / geometry | 1233×1416; left rail; launcher bottom-center | Same resolution in Hyprland; same rail anchor and launcher bottom-center; Niri sized layers match 1233×1416 | Geometry baseline close |
| Bar contents | Logo, workspace indicator (ring/dot M3 shape), "Desktop" vertical label, bottom cluster: keyboard/input, audio/network, Bluetooth, microphone, power; date+clock | Logo (intentional Aster sparkle), workspace pill with procedural burst/gear, "Desktop"/window label, date+clock; default no status icon cluster; audio vector icon only if enabled | **Major difference**: status/power/tray entries missing |
| Bar frame / rounding | Rounded border frame around full output plus bar rail with rounded corners | Bar rail rounded; border frame drawn only in Hyprland fullscreen overlay topology; Niri sized topology has no screen-wide frame (`30_niri_baseline.png`) | **Gap / compositor topology difference** |
| Logo | Upstream drop/ring logo | Original Aster sparkle logo | Intentional rebrand (not a parity defect) |
| Workspaces / active indicator | M3 blob/shape morph (ring), smooth transition | Procedural gear/Burst approximation, simple state change | **Visual gap** (F-10) |
| Launcher layout | Panel bottom center, ~628 px wide, 7 visible rows at 1233×1416, rows ~57 px, selected row rounded highlight, real colored app icons, search pill with placeholder `Type ">" for commands`, clear X button | Same panel location/width/row rhythm; max 7 visible rows (600-app test scrolled); initial-letter icon tiles in all live fixture runs; placeholder `Search applications…`; no clear button | Layout close; **icons/placeholder/clear missing** |
| Launcher empty / no results | Inline large search icon + `No results` + `Try searching for something else`, clear button visible | Stacked icon above text, otherwise similar wording; no clear button (`03_launcher_no_results.png`) | Visible difference |
| Launcher error state | No equivalent captured | Launch-failure notice in red under row (`04_launcher_launch_error.png`) | Aster addition, not parity issue |
| Typography | Google Sans Flex, weights/sizes read from upstream tokens | Bundled Google Sans Flex registered; token-derived sizes; screenshots look close in weight/size | Close but not pixel-diffed |
| Colors | Catppuccin Mocha tonalspot default / dynamic scheme | Default scheme.json fallback to catppuccin mocha tonalspot; scheme.json colours applied; transparency/light adjustment | Palette close; not pixel-diffed |
| Animation / transitions | GPU SDF blob morph, expressive motion, scroll/drag deformation | Simple Cairo fade/slide (`panel_duration_ms=normal_ms` 200 ms? configured 400 ms in default struct, OSD ~150 ms), no blob/SDF | **Missing** |
| Hover/focus states | Hover highlights, focus rings, popouts, pointer interactions | Selected row/focus rendered; hover/popouts/pointer states not captured | Unverified / gap |
| OSD | Upstream PipeWire unavailable in isolated capture runtime → not captured | Aster vertical volume OSD at right-center with level fill and speaker icon (`06_osd_volume.png`, `34_niri_osd.png`) | No upstream comparison available; documented limitation |
| Background | Upstream renders its own fallback wallpaper (planet image) | Aster has no background module; nested screenshots show host/compositor background through transparent overlay | **Missing feature**, not a minor style diff |
| Compositor difference (unavoidable toolkit?) | Qt/Quickshell + C++ GPU plugin | GTK4/Cairo/Pango; no GPU shader pipeline; Niri's whole-surface blur vs Hyprland alpha-cutoff rule | Toolkit differences explain implementation mechanics, **not** absence of features/visual details; not approved as acceptable parity |

No automated pixel-diff was produced (different app sets, host background/wallpaper and upstream toast/pipewire limitations). The visual comparison above is explicitly source/screenshot-based, not a pixel-equivalence claim.

---

## 6. Findings register (all observed defects / gaps)

| ID | Severity | Finding | Reproduction / evidence |
| --- | --- | --- | --- |
| **F-01** | **Critical** | No lock screen, PAM/authentication, idle lock, or ext-session-lock integration; locking and auth failure/recovery requirements cannot be met. | Source greps (`password|pam_|pam_|ext-session-lock|hyprlock` absent); upstream `modules/lock/*`; matrix #48, #65; Security table |
| **F-02** | **High** | Not feature-complete against reference: dashboard, media/MPRIS, notifications, sidebar, utilities, session drawer, tray, network, Bluetooth, battery, mic/brightness, weather, wallpaper/background, Nexus settings, area picker/window info, visualizer, most CLI commands absent. | Matrix §2.2–2.8; grep inventory |
| **F-03** | **High** | No installation/update/rollback mechanism (no PKGBUILD/installer/updater), so clean Arch installation and interrupted-update/rollback gates cannot pass. Only clean source build/test verified. | `find` shows no PKGBUILD/scripts; `arch-container-build-test.log` |
| **F-04** | **Medium** | IPC dead-subscriber permit leak: `events.subscribe` handler never reads client EOF while idle. 64 subscribe→close cycles leave 64 tasks/permits allocated; new `state.get` times out (CLI failed after 6257 ms, exit 3); one unrelated PipeWire event frees permits in 67.8 ms. | `hyprland-ipc-subscriber-leak.results.json`; `ipc_server.rs` `handle_subscription` |
| **F-05** | **Medium** | `--socket <path>` chmods any supplied parent directory to 0700 and unlinks any non-connectable path (including regular files): sentinel file deleted, parent mode 755→700, then bound as socket. Data loss/footgun; default runtime socket path not affected. | `hyprland-stress-security.results.json` socket_path_handling; `ipc_server.rs:88-98` |
| **F-06** | **Medium** | Niri live output config changes not reflected: `niri msg output winit scale 1.5` and editing Niri config (`output "winit" { scale 1.5 }`) changed Niri logical output to 822×944@1.5 while Aster stayed 1233×1416@1.0 with no log/event. `relevant_event_line` omits `ConfigLoaded`; Niri 26.04 modified binary emitted no event for `niri msg output` changes in probe. Niri output hotplug unverified. | `niri-config-reload.results.json`, `niri-scale-output.results.json`, `niri.rs:271-297` |
| **F-07** | **Low** | Per-monitor malformed/wrong-type overlay yields error diagnostic and skipped override, but `ConfigSnapshot.degraded` remains `false` (only global parse failures set it). `state`/`config.get` can show `degraded=false, error_count=1`; CLI validate correctly returns rc 5. | `hyprland-core.results.json` per_monitor.malformed_overlay & semantic_invalid_overlay |
| **F-08** | **Low / informational** | `aster doctor` reports `ok=true` / exit 0 when audio is unavailable (`warn`) or launcher source is empty (`warn`); only compositor/config/IPC failures make it fail. Scripts relying on doctor miss degraded optional services. | states results (empty_state.doctor, audio_unavailable.doctor) |
| **F-09** | **Low** | Local same-UID DoS: 64 held connections or 64 partial request lines (no idle read timeout) can block CLI/IPC; only socket directory 0700/UID check separate users. | stress connection_saturation; `read_line_bounded` has no timeout |
| **F-10** | **Info** | Visual parity gaps: M3 shapes/SDF/blob morph, status/power/tray cluster, real theme icons, clear button/placeholder, empty-state layout, background/wallpaper, hover/popout states, Niri missing screen border frame. | §5, screenshots |
| **F-11** | **Info** | Hyprland `hl.monitor` scale eval emits no event-stream event (probe observed zero events for scale 1→1.5→1); Aster snapshot only refreshes on next relevant event or `hyprctl reload`. Config-reload scaling works. | `hyprland-scaling-live-eval.results.json`, `probe_hypr_scale_events` |
| **F-12** | **Info** | No physical keyboard presses for global bind were injected (wtype bypasses compositor binds); bind registration and identical CLI dispatcher path were verified earlier, manual hardware verification still required. | prior slice evidence; matrix #42 |

---

## 7. Verification notes / limitations of this audit

- Niri was tested with a prebuilt `niri 26.04 (v26.04-modified)` binary found at `/tmp/opencode/niri/pkg/usr/bin/niri` and its nested winit backend on host Wayland; real DRM/multi-output Niri hardware was not available. Niri hotplug and live output scale refresh could not be verified and one live scale test failed (F-06).
- Hyprland was tested nested on the host Wayland session; parent `input:follow_mouse` was temporarily set to 0 and restored to 1; host audio sink volume/mute and default sink were restored after tests. No host suspend/reboot was performed.
- Lock/auth tests are impossible because no lock/auth exists; do not interpret "no auth failures observed" as a pass.
- Pointer hover/drag and real IME/AT-SPI input were not exercised; keyboard input used `wtype` virtual-keyboard injection on both compositors.
- Clean Arch verification is a build/test from source in a container; there is no installer/package to validate, so the installation/rollback clauses of the release gate remain failed.
- `cargo build --release` emits zero compiler warnings; `cargo clippy --workspace --all-targets` is **not clean** (multiple style-level warnings across crates, no deny-level errors), so clippy is not claimed as a gate.
- The pinned upstream capture required building the upstream C++ plugin from v2.6.0 source into an isolated prefix because the host's installed `caelestia-shell` was 2.5.0; upstream PipeWire was unavailable in that isolated runtime and upstream OSD was not captured.
