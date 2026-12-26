# Release Readiness Report — Aster Shell

**Audit date:** 2026-12-26 (UTC)  
**Revision audited:** `88c133f49d16996ef5e62e08a154398bc362f4d8`  
**Reference:** Caelestia `shell` v2.6.0 (`e357dfb2…`), `cli` v1.1.4 (`0a835419…`)  
**Detailed findings:** [FINAL_PARITY_REPORT.md](FINAL_PARITY_REPORT.md)

## Decision

> **NOT RELEASE-READY. NOT FEATURE-COMPLETE.**  
> **Release gate: FAILED (4 of 6 gate clauses fail, one partial, one pass).**  
> **Approval status: NOT APPROVED for a feature-complete release.**  
> Aster remains an **experimental vertical-slice / developer preview**: the implemented Hyprland slice is functional and passably tested, with core paths also working on the Niri test build, but most reference features and all lock/authentication functionality are absent, and adversarial testing found reproducible IPC and CLI footguns that must be fixed before any production claim.

---

## 1. Release gate checklist

| Gate clause | Verdict | Evidence |
| --- | --- | --- |
| Every required feature has a working implementation | **FAIL** | The reference feature matrix includes lock/auth, notifications, dashboard/media/visualiser, sidebar, utilities, session, tray, network, Bluetooth, battery, brightness, weather, wallpaper/background, Nexus settings, launcher sub-modes, most CLI commands, installer/updater/rollback — all absent. Only the vertical slice (bar, workspaces/focus, app-search launcher, PipeWire volume/OSD, IPC/CLI, live config, basic styling) exists. See parity report §2. |
| Every feature has verification evidence | **FAIL** | Implemented slice has extensive live/automated evidence (59 tests on host + clean Arch container, Hyprland 0.57.2 and Niri 26.04 live runs), but missing features have no implementation/evidence; loading state absent; Niri output hotplug/live scale fail or unverified; physical key press / real IME / pointer hover unverified. |
| Compositor-specific differences documented and approved | **PARTIAL / NOT APPROVED** | Differences are documented here and in the parity report (Niri sized-surface topology, whole-surface blur vs Hyprland alpha-cutoff layer rule, missing full-screen frame in Niri, Niri config-reload scaling bug). Approval has not been given; some differences are feature gaps, not acceptable alternatives. |
| Installation and rollback succeed on clean Arch | **FAIL** | No PKGBUILD, install script, updater, backup, or rollback exists. Clean `archlinux:latest` container **source build** succeeded (59/59 tests, release build zero warnings, artifacts built), but installation, interrupted update, backup restore, and rollback cannot be executed or verified. |
| No critical lock-screen or data-loss issue remains | **FAIL** | **Critical:** No lock screen / authentication / ext-session-lock implementation at all (F-01); all lock/auth gate tests impossible. **Medium data-loss/robustness:** `--socket <path>` deletes an existing regular file at the path and changes its parent directory mode to 0700 (F-05, reproduced with sentinel file). Default config writes were verified safe (atomic, preserved on failed writes). |
| Remaining limitations listed explicitly | **PASS** | Listed in §4 below and parity report §7. |

**Gate outcome:** **FAILED — do not label feature-complete, do not claim 100% compatibility, do not ship as a complete Caelestia replacement.**

---

## 2. What passed (vertical-slice acceptance only)

These results support calling the **implemented vertical slice** a solid developer preview on Hyprland, with encouraging Niri results:

- **Automated:** `cargo test --workspace` → **59 passed, 0 failed** on host and inside a clean `archlinux:latest` Podman container (no `target/` carried over).
- **Clean source build (Arch container):** dependencies installed from Arch repos (`rust 1:1.101.0-1`, `gtk4 1:4.24.2-1`, `gtk4-layer-shell 1.3.0-1`, `pango 1:1.59.0-1`, `cairo 1.18.6-1`, `gdk-pixbuf2 2.44.8-1`, `libpulse 17.0+…`, `fontconfig 2:18.4-1`, `gcc 16.2.1`); `cargo build --release` finished with **zero warnings**; binaries `aster` 3.60 MB and `aster-shell` 10.03 MB. `cargo clippy --workspace --all-targets` reports style warnings and is not clean.
- **Hyprland 0.57.2 live (nested, isolated XDG):**
  - one `aster-drawers` layer surface per output; baseline 1233×1416; duplicate-instance guard exit 6; graceful stop cleans socket/layers; SIGKILL leaves stale socket which is reclaimed on restart; layer surfaces disappear on crash;
  - launcher: real `.desktop` discovery (8 fixtures → 3 eligible), `wtype` typed `aster`, filtered list ordered `Aster Beta, Aster Alpha, Aster Broken`, Down selects Alpha, Enter launches detached fixture (`alpha` marker) and closes, Escape closes/reset, launch-failure notice for nonexistent Exec, vim `Tab`, 20 toggles alternate, one surface maintained;
  - focused window/workspace: real `zenity` window title/app_id/workspace observed, workspace 2 switch live, close restores null/Desktop;
  - audio: real PipeWire event (`wpctl set-volume 0.37`) → OSD visible in **80.8 ms**, volume 0.369995, auto-hidden; CLI set 0.42 → `wpctl` `Volume: 0.42`; mute/unmute round-trip; up/down increments 0.3→0.4→0.3; invalid values rc 2; default sink switched to temporary null sink and restored with shell following both; missing Pulse server → explicit `unavailable`/`pulse_connect_failed`, audio commands rc 3, no false OSD, restart recovery;
  - configuration: live valid reload; malformed JSON and semantic-invalid files → `degraded`, errors, revision unchanged, last-known-good retained, file untouched, launcher still works; fix recovery; unknown keys preserved; read-only config dir write fails cleanly (rc 1, file/effective unchanged, no temp leftovers); invalid config `config set` refuses (rc 5, unchanged); symlinked `shell.json` follows target, preserves symlink, watcher reload; disabled output/launcher/OSD states work and restore;
  - per-monitor overrides on `WAYLAND-1` and headless outputs apply with global-only-key warning; malformed/wrong-type overlay is skipped with error diagnostics (but F-07);
  - hotplug: 3× headless create/remove cycles (2 outputs → 2 layers each; launcher opened on new output; removal closes panel and destroys extra surface; back to 1 layer), panel opened on primary survives another output's add/remove, no panics;
  - scaling: start and live config-reload 1→1.5→1 update output rect/scale with layers stable and launcher/OSD working; `hl.monitor` eval scale change emits no Hyprland event so state stays stale until reload/event (F-11);
  - IPC: protocol errors (`unsupported_version`, `bad_request`, `unknown_method`, `unsupported_capability`, invalid params), 1 MiB line rejection, 0600 socket / 0700 dir, 1000 sequential `state.get` avg 0.032 ms/p95 0.039 ms/p99 0.071 ms, slow subscriber flood disconnected, 60.1 s subscription received 250/250 `state.changed` events; doctor rc 0 healthy.
- **Niri 26.04 (v26.04-modified, nested winit backend):**
  - baseline `compositor=niri`, `surface_topology=sized_regions`, layer `aster-bar`; launcher open adds `aster-launcher`, typing/Down/Enter launches fixture and closes/destroys launcher layer, no-results/Escape, 10 alternating toggles return to only `aster-bar`;
  - focused window (`Niri Audit Window`, workspace 1), workspace 2 focus live, close clean;
  - OSD latency **120.9 ms**, `aster-osd` layer during display then removed; auto-hide observed;
  - per-monitor `monitors/winit/shell.json` applies with global-only warning; malformed global → degraded, last-known-good, launcher works, recovery; disabled output → IPC open rc 3 and zero layers then restore;
  - SIGKILL → layers gone, stale socket, restart ready with `aster-bar`, doctor rc 0; Niri compositor loss → shell exits rc 1, fresh Niri + shell recovers;
  - **Fails/limits:** live output scale via `niri msg output` or Niri config file changes Niri (1233×1416@1 → 822×944@1.5) but Aster does not refresh (F-06); output hotplug not exercisable/unverified.
- **Empty / error / overloaded / stress states:** empty source shows explicit unavailable UI; 600-app fixture (long/Unicode names/comments, malformed file) supports search/scroll/hidden/favourite regexes; no loading UI; audio unavailable state explicit; 64 held connections block new IPC until release (local same-UID only); 64 subscribe+close cycles expose F-04.
- **Pinned upstream visual capture:** official shell v2.6.0 QML + plugin built from tag ran under Quickshell 0.3.2 on the same nested Hyprland; idle/launcher/typed screenshots captured (`evidence/screenshots/upstream-v2.6.0/`). Aster's geometry/font/color baseline is close, but status/power/tray cluster, real theme icons, clear button, empty-state layout, M3 shape/SDF morphs, background and hover states are missing/different.

---

## 3. Blocking and non-blocking defects

### Release blockers (must fix before any feature-complete/production claim)

1. **F-01 (Critical) — Lock screen and authentication absent.** No `ext-session-lock` integration, no per-output lock surfaces, no PAM/biometric auth, no lock failure/recovery, no idle/suspend lock. The security requirements (lock covers every output; auth failure/recovery; shell crash cannot bypass active lock) are not implemented and therefore fail. Also no credentials exist to leak, but that is absence of subsystem, not a pass on lock security.
2. **F-02 (High) — Most reference features unimplemented.** Dashboard/media/lyrics/visualiser, notifications + D-Bus server + toasts, sidebar, utilities/toggles/idle-inhibitor/recording, session/power drawer, tray, network/NetworkManager, Bluetooth, battery, brightness/microphone OSDs, weather, wallpaper/background/desktop clock, Nexus settings, area picker/window info, launcher sub-modes (`>` actions, calculator, scheme/variant/wallpaper picker, usage DB, clear button), most upstream CLI commands. The project is not feature-complete.
3. **F-03 (High) — No packaging/installer/update/rollback.** Clean Arch **build** passes, but no clean Arch **installation** or rollback exists; interrupted update/backup restore/rollback tests cannot be run and the release gate fails.
4. **F-04 (Medium, IPC DoS) — Dead subscriber leak blocks IPC.** 64 `events.subscribe` + immediate close cycles hold all connection permits (`handle_subscription` never polls client EOF); `aster state` failed after 6257 ms (rc 3) until an unrelated PipeWire event freed permits in 67.8 ms. Needs disconnect detection/reaper (read half poll or idle timeout) and a regression test.
5. **F-05 (Medium, data loss footgun) — `--socket` path handling.** Supplying an existing non-socket path deletes that file (verified with sentinel regular file) and chmods its parent directory 755→700. Must only remove sockets (`S_ISSOCK`) it owns/created inside the XDG runtime aster directory, and must not chmod arbitrary parent directories.
6. **F-06 (Medium, Niri correctness) — Output config changes not refreshed.** Niri config reload/scale changes are ignored because `relevant_event_line` omits `ConfigLoaded`; live Niri scale probe showed stale 1233×1416@1.0 while Niri was 822×944@1.5. Niri output hotplug unverified (nested winit cannot create outputs; `output off/on` did not emit/apply in this build).

### Non-blocking but should be fixed before beta

- **F-07 (Low):** per-monitor errors leave `snapshot.degraded=false` while `error_count>0`; set degraded consistently or rename flag.
- **F-08 (Low):** `aster doctor` returns `ok=true`/exit 0 when audio or launcher source is `warn`; document or make strict mode.
- **F-09 (Low):** no idle timeout on request-line reads; 64 partial lines can pin connection permits (same-UID local only). Add read/idle timeouts and tests.
- **F-10 (Visual):** missing M3 shape paths/blob SDF, status/power/tray cluster, real theme icon rendering (live used letter tiles), clear button, placeholder/empty-state parity, background/wallpaper, hover/popout states, Niri screen-frame difference.
- **F-12:** physical global key presses, real IME/AT-SPI, pointer hover/drag, multi-output OSD routing still need real-session manual verification.
- **Tooling:** clippy not clean (style warnings); `cargo build --release` clean.

---

## 4. Remaining limitations (explicit)

- **Scope:** vertical slice only — Hyprland is the primary verified compositor; Niri core paths work on nested Niri 26.04 (`v26.04-modified`) with the caveats above, not real-hardware verified.
- **No lock/auth:** no lock screen, PAM, fingerprint/face, idle lock, or session-lock restoration logic. Security release gates are unmet.
- **No installer/updater/backup/rollback:** clean Arch source build verified only.
- **No hardware/keyboard/IME proof:** input drive used `wtype` virtual keyboard; physical compositor keybinds not synthesized; pointer hover/drag and GTK IME/AT-SPI untested.
- **Visual parity not exact:** original Aster logo is an intentional rebrand; visual gaps listed in parity report §5 and F-10. No automated pixel diff; upstream OSD not captured due isolated runtime PipeWire failure; upstream capture used pinned v2.6.0 QML + freshly built pinned plugin via Quickshell 0.3.2, with a "Config loaded" toast present in upstream idle.
- **High memory baseline:** shell RSS ~244–361 MB / PSS ~65–153 MB depending on stage and shared-memory accounting; stable across stress but large for a bar/launcher slice; not yet investigated for optimization.
- **Loading state absent:** desktop discovery is synchronous before GTK starts; no loading UI.
- **No network/bluetooth/media/suspend verification:** features absent; suspend/idle deliberately not triggered on the host desktop.
- **Niri binary provenance:** available test binary reports `niri 26.04 (v26.04-modified)`; results apply to that nested winit environment.

---

## 5. Required actions before requesting re-audit

**P0 — required for release gate**
1. Either implement the reference's lock/auth subsystem (per-output `ext-session-lock`, PAM + retry/recovery, idle/suspend lock, crash-safe association) or formally narrow the product scope and release-gate policy in writing; as written, the gate fails.
2. Implement or explicitly drop/approve all missing reference feature rows (parity matrix §2.8, launcher modes, visual/audio OSD features, status/tray/popout cluster, upstream CLI commands) — with automated + live evidence per feature.
3. Provide clean-Arch packaging/installation/update/rollback (PKGBUILD or installer), then execute and record: clean install, interrupted install/update, backup restore, rollback.
4. Fix F-04 (subscriber EOF detection/reaper) and F-05 (`--socket` safe path handling), with regression tests.
5. Fix F-06 (Niri `ConfigLoaded` handling / output reconciliation) and verify Niri output hotplug on real Niri hardware.

**P1 — beta hardening**
6. Fix F-07, F-08, F-09; add idle read timeout tests and connection-disconnect tests.
7. Close visual-parity gaps or obtain explicit approval for each unavoidable toolkit/compositor difference; add real icon rendering, factor label/clear button/placeholder/empty-state parity, M3 shape/SDF or approved alternative.
8. Real-session manual verification: physical keybind, pointer hover/drag, IME/AT-SPI, multi-output OSD, suspend/resume, compositor versions.

**Re-audit exit criteria:** all P0 items implemented with evidence; clean Arch install + rollback succeed; lock covers every output and auth failure/recovery pass; crash cannot bypass lock; all matrix rows either verified or explicitly approved out-of-scope; no critical/data-loss findings; parity and readiness reports re-issued with updated evidence.

---

## 6. Sign-off

| Role | Status |
| --- | --- |
| Adversarial parity audit | Completed 2026-12-26; verdict **FAIL (not feature-complete)** |
| Release readiness gate | **NOT RELEASE-READY / NOT APPROVED** |
| Scope recommendation | Continue as **experimental vertical-slice developer preview**; do not claim full Caelestia compatibility; address P0 before next release review |

**Bottom line:** The Rust/GTK4 slice is real and works on Hyprland (and largely on nested Niri), with strong failure-state handling for config, audio, hotplug and restarts. It is **not** a complete reimplementation, has **no lock screen**, **no installer/rollback**, and has two reproducible robustness defects (IPC subscriber permit leak, `--socket` file deletion). Treat it as an early slice, not a finished replacement.
