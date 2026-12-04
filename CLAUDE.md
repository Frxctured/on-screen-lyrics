# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Synced lyrics for whatever is playing, drawn as a transparent click-through overlay, on Windows and Linux (Wayland, wlr-layer-shell compositors). See README.md for the user-facing feature list.

## Commands

Requires Rust (MSVC toolchain on Windows) and Node; on Linux also WebKitGTK 4.1 / GTK 3 dev files.

```sh
cargo build --release -p app                       # overlay -> target/release/OnScreenLyrics(.exe)
cd settings && npm install && npm run tauri build -- --no-bundle   # settings -> target/release/settings-app.exe (Linux: on-screen-lyrics-settings)
cd settings && npm run tauri dev                   # settings window with Vite hot reload
cargo test -p app -p lyrics-core                   # what CI runs
cargo test -p app profanity                        # single test / filter by name
scripts/wincheck.sh --workspace --tests --bins     # from Linux: type-check the Windows build (needs zig, llvm-windres)
LY_PNG=/tmp/f.png cargo test -p app -- --ignored png   # Linux renderer: write a preview frame to a PNG
cargo test --release -p app -- --ignored bench --nocapture   # Linux renderer: time a wipe frame
scripts/icons.sh                                   # after editing assets/icon.svg: regenerate every icon (needs resvg, ImageMagick)
```

Never build the settings app with plain `cargo build`: without the Tauri CLI's `custom-protocol` feature it loads the dev-server URL and the window stays blank (on Linux it never even appears).

Dev tools (bins in `app/src/bin/`):

- `cargo run -p app --bin fake_player -- [artist] [title] [album] [duration_s] [start_pos_s]`: publishes a fake SMTC session (Windows) or MPRIS player (Linux), so no real player is needed.
- `cargo run -p app --bin send_settings -- <preset | settings.json | off> [hold_seconds]`: pushes settings to the running overlay (preview mode).

Debugging: set `LY_DEBUG=1` to append to `debug.log` in the data folder (`%LOCALAPPDATA%\OnScreenLyrics`, or `~/.local/share/OnScreenLyrics` on Linux; `lyrics_core::data_dir`). Errors go to `last-error.log` there. Settings (`settings.json`) and the lyrics cache also live in that folder.

## Architecture

Cargo workspace with three members (`spike/`, `spike2/` are excluded throwaway prototypes, gitignored):

- **`core`** (`lyrics-core`): settings schema (`Settings`, presets, `sanitize`, window layout, load/save) and the `ipc` module. Shared by both programs, so a schema change touches both sides.
- **`app`**: the overlay and tray, one process. Platform code sits behind `cfg` in `win/` and `linux/`; everything else is shared.
  - `main.rs`: picks the platform's `run()`, plus `log`/`dlog`.
  - `scene.rs`: what is on screen (preview samples, current lines, profanity masking), alignment, the wipe range, layout constants. Shared so both renderers agree.
  - `win/mod.rs`: Win32 window, tray, wndproc, timers, preview mode, WGC screen capture for the glass blur. `win/gfx.rs`: Direct2D/DirectWrite/DirectComposition renderer.
  - `linux/mod.rs`: wlr-layer-shell surface (sctk + calloop), preview mode, animation drawn on every refresh (frame callbacks), compositor blur (ext-background-effect). `linux/gfx.rs`: CPU renderer (cosmic-text layout and fallback, swash glyphs and outlines, tiny-skia compositing) mirroring `win/gfx.rs` pass for pass. `linux/tray.rs`: StatusNotifierItem tray (ksni).
  - `media/mod.rs`: shared now-playing state, `choose`, `set_state`; backends `media/smtc.rs` (Windows) and `media/mpris.rs` (Linux, zbus). Backends report through a notify callback, not window messages. `lyrics.rs`: lookup + on-disk cache (word-synced from the preferred source, Unison by default, then the other of Unison and Spicy Lyrics; then LRCLIB; then line-synced in the same order; Unison TTML is converted to LRC there). `lrc.rs`: parsing. `profanity.rs`: masking from `profanity.txt`.
- **`settings`**: Tauri 2 + vanilla TypeScript (`src/main.ts`). Rust side in `settings/src-tauri/src/lib.rs` exposes commands that call `lyrics-core`.

### Settings app and overlay talk over `WM_COPYDATA` (Windows) or a Unix socket (Linux)

There is no embedded preview: the real overlay is the preview. The settings app finds the overlay (window class `OnScreenLyrics`, or `$XDG_RUNTIME_DIR/OnScreenLyrics.sock`; see `lyrics_core::ipc`) and sends `CMD_SETTINGS` (full JSON) every second. The overlay enters preview mode with sample lyrics. Preview ends 3 s after the last message, or on `CMD_PREVIEW_OFF`. Then the overlay reloads `settings.json` from disk. The settings app starts the overlay from its own folder if it is not running, so both executables sit side by side (Linux packages: overlay in the Tauri resource folder `/usr/lib/On Screen Lyrics`, settings app on PATH; both programs look there too). On Linux the socket bind is also the overlay's single-instance lock, and the settings app is single-instance through tauri-plugin-single-instance.

### Linux specifics

- Monitor setting: the settings app stores the GTK monitor model (GTK 3 has no connector names); the overlay matches the `wl_output` name (`DP-1`) or model.
- "Hide over fullscreen" puts the surface on the Top layer, which fullscreen windows cover; otherwise Overlay. "Allow being captured" is the compositor's business; the UI hides it on Linux. Glass sliders other than padding do nothing there (the compositor's blur), so the UI shows only on/off and padding.
- Renderer cost: lines are always drawn from pre-drawn bitmaps; a frame that only moves the wipe redraws only the band of rows around the sung lines (`wipe_band`), and blurs touch only the box around the ink (`ink_box`). Keep it that way: before these, a frame took 8-14 ms instead of 1-3 ms.

The renderer draws on demand (line change, animation, capture frame, settings change), not in a fixed loop. Keep idle cost near zero; see `docs/native-renderer-scope.md` for why the overlay is native and not a webview.

## Constraints

- **Spicy Lyrics key:** `app/build.rs` bakes `SL_PK` (env var or repo `.env`) into the binary. Without it the app uses Unison and LRCLIB only. The build refuses a secret key (`sl_sk_`). Never commit `.env` or a secret key.
- **Version bump** touches: `app/Cargo.toml` (package and the `lyrics-core` dep), `core/Cargo.toml`, `settings/src-tauri/Cargo.toml`, `settings/package.json`, `settings/src-tauri/tauri.conf.json`, plus both lockfiles.
- **Release:** `.github/workflows/release.yml` runs on a `v*` tag push. It needs the `SL_PK` repo secret, tests, builds both programs and attaches the NSIS installer (`settings/src-tauri/hooks.nsh` kills the overlay on upgrade and uninstall) plus the Linux `.deb`, `.rpm` and `.tar.gz` to a GitHub release. `settings/src-tauri/tauri.linux.conf.json` swaps the bundled overlay path and targets for Linux.
- **Windows must keep building:** after Linux-side changes run `scripts/wincheck.sh`; CI builds both.
- **Profanity list:** `app/profanity.txt`, one lowercase word per line, trailing `*` matches longer words, whole-word matching. A test checks the format.
- Design specs and plans live in `docs/superpowers/`.
