# On Screen Lyrics

Synced lyrics for whatever is playing, drawn as a transparent, click-through overlay on top of every window on Windows. It lives in the system tray and has a settings window where the real overlay is the live preview.

## How it works

- **Now playing:** Windows media controls (SMTC). Works with Spotify, browsers and most players.
- **Lyrics:** [Spicy Lyrics](https://spicylyrics.org) when it has word-synced lyrics, then [LRCLIB](https://lrclib.net), then Spicy Lyrics' line-synced lyrics. Spicy Lyrics results are credited on the overlay.
- **Overlay:** native Direct2D/DirectWrite window with optional glass blur of the desktop behind the text. It is hidden from screenshots and screen sharing unless "Allow being captured" is on.
- **Look:** word-by-word highlight when the lyrics have word timings, duet lines on opposite sides, background vocals as small lines, an optional glow, left/centre/right alignment and an optional profanity filter.

## Layout

| Folder | What |
|---|---|
| `app` | Overlay and tray (`OnScreenLyrics.exe`), plus dev tools `fake_player` and `send_settings` |
| `core` | Settings schema, presets, IPC shared by both programs |
| `settings` | Settings window and setup wizard (Tauri 2, TypeScript) |
| `docs` | Design notes |

## Install

Download `OnScreenLyrics-...-setup.exe` from the latest [release](../../releases/latest) and run it. It installs for the current user without admin rights and adds a Start menu entry that opens Settings. The first start opens the setup wizard.

The installer is unsigned, so SmartScreen shows "More info", then "Run anyway".

## Build

Requires Rust (MSVC) and Node.

```sh
cargo build --release -p app
cd settings && npm install && npm run tauri build -- --no-bundle
```

Run `target/release/OnScreenLyrics.exe`. To build the installer instead, run `npm run tauri build -- --bundles nsis` in `settings/` after the overlay build; it lands in `target/release/bundle/nsis/`.

### Spicy Lyrics key (optional)

Without a key the app uses LRCLIB only, so there are no word-by-word lyrics, duet sides or background vocals. To add Spicy Lyrics, use your own key (the official releases have their own, so forks don't share its limits):

1. Create an application on [developers.spicylyrics.org](https://developers.spicylyrics.org).
2. Enable client access and add the **No origin header** allowlist entry.
3. Copy `.env.example` to `.env` and set `SL_PK=sl_pk_...`, then rebuild. `SL_PK` can also be set as an environment variable, for example from a CI secret.

The key is built into `OnScreenLyrics.exe` and is public by design. Never use a secret key (`sl_sk_...`); the build refuses one.

## Profanity list

The optional profanity filter (Settings > General) masks words from [`app/profanity.txt`](app/profanity.txt). To add a word, edit that file and open a pull request: one lowercase word per line, and a trailing `*` also matches longer words (`fuck*` covers "fucking"). Matching is whole-word, so `ass` never masks "class". `cargo test -p app` checks the file format.
