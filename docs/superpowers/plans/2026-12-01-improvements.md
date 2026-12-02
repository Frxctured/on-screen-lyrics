# On Screen Lyrics: improvement plan (one step per session)

## Context

A review of the app turned up gaps: no single-instance guard, no reaction to display changes, primary monitor only, lyrics follow whatever Windows calls the "current" media session, tests only run when a release is tagged, no tray sync nudge, the overlay stays on top of fullscreen games, no update check, the release is an unsigned zip, and a 500 ms SMTC poll. The user also sees songs where lyrics fail even though the Spicy Lyrics Spotify plugin shows the right ones.

Each step below runs in its own fresh session (Sonnet). Steps are ordered by dependency. Each one is self-contained: read "Rules for every step" first, then do only that step.

Decisions already made by the user:
- Player choice: a "Follow" mode plus an app picker.
- Fullscreen hiding: an option, **on by default**.
- Distribution: NSIS installer now, replacing the zip. Code signing is a later follow-up.
- Updates: a tray item plus one Windows notification per new version, and a switch to turn the check off.
- Sync nudges go in the tray, in steps smaller than 250 ms (50 ms).

## Rules for every step

- Read `CLAUDE.md` in the repo root first. It covers the build/test commands, the architecture and the IPC.
- **New settings field pattern** (`core/src/lib.rs`):
  - Add the field to `Settings` with a value in `impl Default`. The struct is `#[serde(default)]`, so old files still load.
  - Choice enums get `#[serde(deserialize_with = "or_default")]`.
  - Clamp or validate the field in `Settings::sanitize`, because settings are untrusted (they come from a file and from IPC).
  - Add a test to `core/src/lib.rs` `mod tests`: an old JSON without the field loads with the default, and a bad value gets sanitized.
  - Add the UI row in `settings/src/main.ts` with the existing helpers `segRow`, `switchRow` and `sliderRow`, on the right `PAGES` entry.
- **Tray items** go in `tray_menu()` in `app/src/main.rs`. Follow the `MENU_*` constant pattern. Menu actions run on the UI thread through `UI.with(...)`.
- **The overlay must not save settings while the settings app is open** (`ui.preview_until.is_some()`). The settings app resends its own copy every second and saves it when it closes, so it would overwrite the overlay's save. Gray out (`MF_GRAYED`) tray items that save while preview is active.
- Pure logic (choosing a session, comparing versions, fullscreen geometry) goes in a small function with a unit test. Win32 glue does not need a test.
- Verify before you finish:
  - `cargo test -p app -p lyrics-core` passes.
  - `cargo build --release -p app` builds.
  - `cd settings && npm run build` passes if `settings/` changed.
  - Then do the manual check listed in the step.
- Git: commit as Frxctured, never with a work email. Commit only when the user asks. Don't bump the version.
- Keep changes surgical. Match the existing style: terse doc comments that explain why, and `shortcut:` comments for known limits.

---

## Step 1: CI test pipeline

Add `.github/workflows/ci.yml`. It triggers on `push` to `main` and on `pull_request`.

- Copy the setup from `.github/workflows/release.yml`: `windows-latest`, `dtolnay/rust-toolchain@stable`, `Swatinem/rust-cache@v2`, and `actions/setup-node@v4` with the npm cache.
- Steps:
  1. `cargo test -p app -p lyrics-core`. `SL_PK` stays unset, which is fine: the build allows an empty key.
  2. In `settings/`, run `npm ci` and then `npm run build`. This runs the TypeScript type check and creates `dist`, which `tauri::generate_context!` needs.
  3. `cargo check -p settings-app`.
- No secrets and no artifacts.

**Verify:** push a branch, open a PR, and check the run is green. Optionally break a test locally and confirm CI would fail.

## Step 2: Single-instance overlay

In `main()` (`app/src/main.rs`), before `RegisterClassW`:

- Call `CreateMutexW(None, true, w!("Local\\OnScreenLyrics"))`.
- If `GetLastError() == ERROR_ALREADY_EXISTS`, return `Ok(())` straight away.
- Keep the handle alive for the whole process.
- Add the `Win32_System_Threading` feature to the `windows` dependency in `app/Cargo.toml` if it is missing.

Nothing else changes. `ensure_overlay()` in `settings/src-tauri/src/lib.rs` already avoids a second start through a heartbeat, and the mutex covers the remaining cases (autostart plus a manual start).

**Verify:** start `target/release/OnScreenLyrics.exe` twice. There must be one tray icon and one process in Task Manager.

## Step 3: React to display changes

Today `monitor_size()` and the window rect are only computed in `apply_settings`. Nothing handles a change of resolution, scaling, or docking.

- In `wndproc`, handle `WM_DISPLAYCHANGE`. Also handle `WM_SETTINGCHANGE` when `wp == SPI_SETWORKAREA`. On either one, run `UI.with(|u| ... apply_settings(ui, ui.settings.clone()))`.
- `apply_settings` already recomputes the rect, moves the window, rebuilds gfx, and stops the capture so `sync_capture` restarts it with the new region.
- Messages can come in bursts. Debounce with a one-shot timer, `TIMER_DISPLAY` at 300 ms, that does the re-apply.

**Verify:** change the display resolution or scaling in Windows Settings while lyrics or the preview are showing (`cargo run -p app --bin fake_player`). The overlay must move to the right spot, and the glass blur must keep lining up with the screen behind it.

## Step 4: Choose the monitor

Depends on step 3.

**Setting:** `monitor: String` holds a device name such as `\\.\DISPLAY2`. Empty means primary, and empty is the default. In `sanitize`, truncate it to 64 characters.

**Overlay** (`app/src/main.rs`):

- Replace `monitor_size()` with `monitor_rect(name) -> RECT`. It walks `EnumDisplayMonitors` and `GetMonitorInfoW` with `MONITORINFOEXW`, compares `szDevice` against `name`, and returns `rcMonitor`. It falls back to the primary monitor when the name is empty or no longer connected.
- `Settings::window_rect` stays relative to the monitor. Callers add the monitor origin `(left, top)` in `SetWindowPos` and in `CreateWindowExW`.
- `start_capture`: use `windows_capture::monitor::Monitor::enumerate()`. Pick the monitor whose `device_name()` matches, falling back to `Monitor::primary()`. Keep the crop relative to that monitor (it already is).
- Step 3's display-change handler already covers a monitor being unplugged, because the fallback goes to primary.

**Settings app:**

- Add a Tauri command `list_monitors` in `settings/src-tauri/src/lib.rs` and register it in `generate_handler!`. It returns `[{ name, label }]`.
- Use `app.available_monitors()`. First check that `Monitor::name()` gives the `\\.\DISPLAYn` device name on Windows. If it does not, use `EnumDisplayMonitors` from the `windows` crate (add the `Win32_Graphics_Gdi` feature to `settings/src-tauri/Cargo.toml`).
- Label format: `Display 2 — 2560×1440` with ` (primary)` added for the primary monitor.
- In `positionRows()` in `main.ts`, add a `<select>` row "Monitor" at the top, built like `fontRow`. Its first option is "Primary monitor" with value `""`.

**Verify:** on a machine with two monitors, choose each one. The overlay and the glass blur must follow. Unplug the chosen monitor and check the overlay falls back to primary.

## Step 5: SMTC events instead of the 500 ms poll

All changes are in `app/src/media.rs`.

**Keep** `poll()`, `set_state()` and the `Shared` and `SHARED` model unchanged. `pos_ms()` already extrapolates the position between updates.

**Replace the loop in `spawn()`** with a worker thread that waits on a `std::sync::mpsc::Receiver<()>`:

- Manager events: `SessionsChanged` and `CurrentSessionChanged`.
- Per-session events: `MediaPropertiesChanged`, `PlaybackInfoChanged` and `TimelinePropertiesChanged`, on every session from `GetSessions()`.
- Every handler only sends `()` on the channel. Handlers run on WinRT threadpool threads, so they must do no work there.
- On `SessionsChanged`, unsubscribe the old per-session tokens (`Remove*` methods) and subscribe the new set.
- The worker runs `poll()` on each message, then drains any extra queued messages.

**Keep the track-change settle check.** `set_state` only accepts a new key once two polls agree (see the `pending` comment). This works today because polls are 500 ms apart. With events, the worker must re-poll 500 ms later while `pending` is non-empty: use `recv_timeout(500ms)` whenever `pending` differs from `key`.

**Fallback poll:**

- Use `recv_timeout(2s)` otherwise, because some players don't raise a timeline event on seek.
- Add `// shortcut: 2 s fallback poll covers players without timeline events on seek; raise it once Spotify and browsers are confirmed to send them.`
- Check with `LY_DEBUG=1` and `state.log` whether a seek in Spotify and in a browser produces an immediate entry.

**Verify:** use `fake_player`, Spotify and a browser tab:

- A track change shows the right lyrics. There must be no LRCLIB miss caused by the old song's length.
- Pause and resume are instant.
- A seek resyncs within 2 s.
- Idle CPU in Task Manager is ~0%.

## Step 6: Choose which player to follow

Depends on step 5.

**Settings:**

- `follow: Follow` with variants `Auto` (default), `Current`, `Prefer` and `Only`. It serializes as kebab-case and uses `or_default`.
- `follow_app: String`, a `SourceAppUserModelId`. In `sanitize`, truncate it to 256 characters.

**Pure function** in `media.rs`:

```rust
fn choose(sessions: &[(String /*aumid*/, bool /*playing*/)], current: Option<usize>, follow: Follow, app: &str) -> Option<usize>
```

- **Current:** use `current`.
- **Auto:** use `current` if it is playing. Otherwise use the first playing session. Otherwise use `current`.
- **Prefer:** use the session whose aumid matches `app` (case-insensitive) if it is playing. Otherwise behave like Auto.
- **Only:** use the matching session whether it is playing or paused. Otherwise `None`.

Add unit tests for each mode, including "Spotify paused, YouTube playing".

**Wiring:**

- `poll()` takes the session from `mgr.GetSessions()` and `choose(...)` instead of `GetCurrentSession()`.
- The overlay already reloads settings. Pass `follow` and `follow_app` to the media thread through a `Mutex` next to `SHARED`, set in `apply_settings`.
- Poke the worker channel whenever they change.

**Settings app:**

- Add a Tauri command `list_media_apps` that returns `[{ id, label }]` from `GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?.GetSessions()`. Add the `Media_Control` and `Foundation` features to `settings/src-tauri/Cargo.toml`.
- Build `label` from the AUMID: strip the `!App` suffix, the package hash and `.exe`, so `Spotify.exe` becomes "Spotify" and `MSEdge` stays "MSEdge". Keep the saved `follow_app` in the list even when it is not running now, as "(not running)".

**UI:** on the General page add a "Player" group:

- A `segRow` "Follow" with Auto / Windows / Prefer / Only, and help text that explains Auto.
- When the mode is Prefer or Only, a `<select>` of the apps.

**Verify:**

- With Spotify playing, start a YouTube video in a browser. Auto keeps Spotify while it plays. Prefer Spotify keeps Spotify. Only Spotify ignores YouTube completely, even when Spotify is paused.
- Current behaves like today.

## Step 7: Hide over fullscreen apps (option, on by default)

**Setting:** `hide_in_fullscreen: bool`, default `true`. This is a deliberate visible change for existing users, and the user chose it.

**Detection** in `app/src/main.rs`, pure part testable:

- `GetForegroundWindow()`. Ignore it if it is our own window, the desktop or the shell (`GetShellWindow()`, or the class `Progman` / `WorkerW`).
- Compare `GetWindowRect` with `rcMonitor` of `MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)`.
- The overlay counts as "covered" when the foreground window covers its whole monitor and that monitor is the overlay's monitor (from step 4's `monitor_rect`).
- Also treat `SHQueryUserNotificationState() == QUNS_RUNNING_D3D_FULL_SCREEN` as covered.
- Put the rect comparison in a function `covers(window: RECT, monitor: RECT) -> bool` with a test.

**Wiring:**

- Add a timer `TIMER_FULLSCREEN` at 1000 ms. It runs while the setting is on, and is started and stopped in `apply_settings`.
- It stores `ui.covered` and calls `refresh(ui)` when the value changes.
- In `refresh`, the non-preview branch shows lyrics only when `!(ui.settings.hide_in_fullscreen && ui.covered)`. The preview ignores `covered`.
- Reuse the existing fade-out path: `show = false` already fades out and hides.

**UI:** a `switchRow` "Hide over fullscreen apps" under "Startup and privacy" on the General page. Help text: "Games and fullscreen videos. Turn off to keep lyrics on top of everything."

**Verify:**

- A fullscreen YouTube video or a borderless game hides the lyrics within about 1 s, and they come back on exit.
- A maximized (not fullscreen) window does not hide them.
- With the switch off, lyrics stay on top.

## Step 8: Tray sync nudge

- Add a tray submenu "Sync (+120 ms)" that shows the current offset. It contains:
  - "Show lyrics earlier (+50 ms)"
  - "Show lyrics later (−50 ms)"
  - "Reset to 0 ms"
- Each action:
  1. Changes `ui.settings.sync_offset_ms` by ±50 or sets it to 0.
  2. Clamps it with `sanitize`.
  3. Saves with `lyrics_core::save(&ui.settings)`.
  4. Redraws with `refresh(ui)`, then `draw(ui)` if `ui.shown`.
- Gray out the submenu while preview is active (see the rules).
- In `settings/src/main.ts`, change the "Sync offset" slider step from `50` to `10`.

**Verify:** while a song plays, nudge several times. The lyrics shift each time, the value survives an overlay restart, and the slider in Settings shows the same value.

## Step 9: Update check

**Reuse** `get()` in `app/src/lyrics.rs` by making it `pub(crate)`. Update the User-Agent there to `OnScreenLyrics/{CARGO_PKG_VERSION}`, which is a correctness fix.

**Setting:** `check_updates: bool`, default `true`. Add a switch on the General page in a group "Updates" with the help text "Asks GitHub once a day whether a new version is out."

**Overlay:**

- Add a thread `update::spawn(hwnd)` in a new `app/src/update.rs`.
- At startup and then every 24 h, if `check_updates` is on, it GETs `https://api.github.com/repos/Frxctured/on-screen-lyrics/releases/latest` and reads `tag_name` and `html_url`.
- `newer(tag, env!("CARGO_PKG_VERSION")) -> bool` strips the `v` and compares `(major, minor, patch)` numerically. Add unit tests, including `v0.10.0 > 0.9.9` and a malformed tag giving false.
- When a newer version is found, store `(tag, url)` in a `Mutex` and post `WM_APP + 4`.

**On that message:**

- Set `ui.update`.
- Add a top tray item "Update available: vX.Y.Z" that opens `url` with the existing `ShellExecuteW` https-only pattern (see `MENU_LINK`). Add a separator after it.
- Show a balloon once per version: `Shell_NotifyIconW(NIM_MODIFY, ...)` with `NIF_INFO`, `szInfoTitle` "On Screen Lyrics vX.Y.Z is available" and `szInfo` "Open the tray menu to download it."
- Remember the last notified tag in `data_dir()/update-notified.txt`, not in settings, so the settings app never overwrites it.
- Do not install anything automatically.

**Verify:**

- Temporarily build with a lower `CARGO_PKG_VERSION`, or point the code at a test repo. The tray item and a single balloon appear, and there is no balloon on the next start.
- With `check_updates` off, no request is made. Check this with `LY_DEBUG` logging of the request.

## Step 10: NSIS installer

**`settings/src-tauri/tauri.conf.json`:**

- Set `bundle.targets` to `["nsis"]`.
- Add `bundle.resources` with `{ "../../target/release/OnScreenLyrics.exe": "OnScreenLyrics.exe" }`. This puts the overlay next to `settings-app.exe`, which both `overlay_exe()` and `open_settings()` expect.
- Set `productName` to "On Screen Lyrics", which names the Start menu shortcut and the install folder. Keep the window `title` "On Screen Lyrics - Settings", because `SETTINGS_TITLE` in `app/src/main.rs` finds the window by it.
- Use `bundle.windows.nsis.installMode` `"currentUser"`, which needs no admin.

**NSIS hooks** (`bundle.windows.nsis.installerHooks` pointing to `settings/src-tauri/hooks.nsh`):

- `NSIS_HOOK_PREINSTALL`: `nsExec::Exec 'taskkill /IM OnScreenLyrics.exe /F'`, so an upgrade can replace the exe.
- `NSIS_HOOK_PREUNINSTALL`: the same `taskkill`, plus `DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "OnScreenLyrics"`. The names match `AUTOSTART_KEY` and `AUTOSTART_NAME` in `settings/src-tauri/src/lib.rs`.
- Leave `%LOCALAPPDATA%\OnScreenLyrics` (settings and cache) in place.

**`.github/workflows/release.yml`:**

- Keep the overlay build first, because the resource must exist before bundling.
- Change the settings build to `npm run tauri build -- --bundles nsis`.
- Replace the Package step: upload `target/release/bundle/nsis/*-setup.exe` as the artifact and as the release file. The zip is dropped.

**README:** replace the "Run `target/release/OnScreenLyrics.exe`" instructions with installer instructions. Keep the dev build instructions. Add one line saying the installer is unsigned, so SmartScreen shows "More info, then Run anyway".

**Follow-up (not in this step):** code signing. The options are SignPath Foundation (free for open source, needs an application) and Azure Trusted Signing (paid, needs identity verification). Both plug into the release job as a step after the build.

**Verify:**

1. Build locally: `cargo build --release -p app`, then in `settings/` run `npm run tauri build -- --bundles nsis`.
2. Install. The Start menu entry opens Settings, and the overlay starts.
3. Turn on "Start with Windows", sign out and in, and check the overlay starts.
4. Reinstall over a running overlay. It must succeed.
5. Uninstall. The overlay is killed and the Run value is gone (`reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).

## Step 11: Find out why Spicy Lyrics misses songs

This is investigation first. The Spicy plugin matches by Spotify track ID, but we search by title, artist, album and duration, and we only accept `tier == "exact"` (`spicy()` in `app/src/lyrics.rs`). A miss is cached as "no lyrics" for 30 days (`MAX_AGE`), so one bad lookup sticks.

1. **Logging:**
   - With `LY_DEBUG` set, append the Spicy search query and the top result (`tier`, title, artist, duration) to `debug.log`.
   - Append the LRCLIB outcome too.
   - Reuse the `dlog` pattern. It lives in `main.rs`, so move it to a shared spot or copy the 5 lines.
2. **Tray item "Retry lyrics for this song":**
   - Delete `cache_file(&track)` for the current track and refetch.
   - The track is in `SHARED`. Add `pub fn retry()` in `media.rs` that clears `key` so the next poll treats the track as new.
   - Gray it out when nothing is playing.
3. **Ask the user** for 3–5 failing songs. Have them reproduce each with `LY_DEBUG=1` and read the log.
4. **Fix based on the evidence only.** Likely causes, to confirm or rule out:
   - SMTC title suffixes such as " - Remastered 2011" or " (feat. X)".
   - An album name that differs.
   - Several artists given as "A, B".
   - Non-exact tiers that are really the same recording.

   Respect the spec's anti-goal (`docs/superpowers/specs/2026-11-30-spicy-style-lyrics-design.md`): a new song may cost **at most 2 Spicy requests**. If a second search with a cleaned title is added, it replaces the lyrics request only when the first search found nothing, so the total stays at 2.

   Add a unit test for any title-cleaning function.

**Verify:** the songs the user reported now show Spicy word-synced lyrics. Songs that already worked still do. Also check `cargo test -p app`.

---

## Not planned

These were considered and skipped:

- Single instance for the settings app.
- Automatic update install.
- A "wrong lyrics" picker in the UI.
- Per-song sync offsets.
- WM_DPICHANGED handling. The overlay already sizes in physical pixels, and step 3 re-applies settings on display changes.
