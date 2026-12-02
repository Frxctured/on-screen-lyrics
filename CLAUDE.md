# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Windows-only app: synced lyrics for whatever is playing, drawn as a transparent click-through overlay. See README.md for the user-facing feature list.

## Commands

Requires Rust (MSVC toolchain) and Node.

```sh
cargo build --release -p app                       # overlay -> target/release/OnScreenLyrics.exe
cd settings && npm install && npm run tauri build -- --no-bundle   # settings -> target/release/settings-app.exe
cd settings && npm run tauri dev                   # settings window with Vite hot reload
cargo test -p app -p lyrics-core                   # what CI runs
cargo test -p app profanity                        # single test / filter by name
```

Dev tools (bins in `app/src/bin/`):

- `cargo run -p app --bin fake_player -- [artist] [title] [album] [duration_s] [start_pos_s]`: publishes a fake SMTC session, so no real player is needed.
- `cargo run -p app --bin send_settings -- <preset | settings.json | off> [hold_seconds]`: pushes settings to the running overlay (preview mode).

Debugging: set `LY_DEBUG=1` to append to `%LOCALAPPDATA%\OnScreenLyrics\debug.log`. Errors go to `last-error.log` there. Settings (`settings.json`) and the lyrics cache also live in that folder.

## Architecture

Cargo workspace with three members (`spike/`, `spike2/` are excluded throwaway prototypes, gitignored):

- **`core`** (`lyrics-core`): settings schema (`Settings`, presets, `sanitize`, window layout, load/save) and the `ipc` module. Shared by both programs, so a schema change touches both sides.
- **`app`**: the overlay and tray, one Win32 process.
  - `main.rs`: window, tray, wndproc, timers, preview mode, WGC screen capture for the glass blur.
  - `gfx.rs`: Direct2D/DirectWrite/DirectComposition renderer (text layers, word wipe, glow, glass, fades).
  - `media.rs`: now playing from Windows SMTC. `lyrics.rs`: lookup + on-disk cache (word-synced from Spicy Lyrics, then Unison; then LRCLIB; then line-synced from Spicy, then Unison; Unison TTML is converted to LRC there). `lrc.rs`: parsing. `profanity.rs`: masking from `profanity.txt`.
- **`settings`**: Tauri 2 + vanilla TypeScript (`src/main.ts`). Rust side in `settings/src-tauri/src/lib.rs` exposes commands that call `lyrics-core`.

### Settings app and overlay talk over `WM_COPYDATA`

There is no embedded preview: the real overlay is the preview. The settings app finds the overlay window by class `OnScreenLyrics` and sends `CMD_SETTINGS` (full JSON) every second. The overlay enters preview mode with sample lyrics. Preview ends 3 s after the last message, or on `CMD_PREVIEW_OFF`. Then the overlay reloads `settings.json` from disk. The settings app starts `OnScreenLyrics.exe` from its own folder if it is not running, so both exes must sit side by side.

The renderer draws on demand (line change, animation, capture frame, settings change), not in a fixed loop. Keep idle cost near zero; see `docs/native-renderer-scope.md` for why the overlay is native and not a webview.

## Constraints

- **Spicy Lyrics key:** `app/build.rs` bakes `SL_PK` (env var or repo `.env`) into the binary. Without it the app uses Unison and LRCLIB only. The build refuses a secret key (`sl_sk_`). Never commit `.env` or a secret key.
- **Version bump** touches: `app/Cargo.toml` (package and the `lyrics-core` dep), `core/Cargo.toml`, `settings/src-tauri/Cargo.toml`, `settings/package.json`, `settings/src-tauri/tauri.conf.json`, plus both lockfiles.
- **Release:** `.github/workflows/release.yml` runs on a `v*` tag push. It needs the `SL_PK` repo secret, tests, builds both exes and attaches the NSIS installer (`settings/src-tauri/hooks.nsh` kills the overlay on upgrade and uninstall) to a GitHub release.
- **Profanity list:** `app/profanity.txt`, one lowercase word per line, trailing `*` matches longer words, whole-word matching. A test checks the format.
- Design specs and plans live in `docs/superpowers/`.
