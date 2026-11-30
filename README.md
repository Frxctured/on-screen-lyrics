# On Screen Lyrics

Line-synced lyrics for whatever is playing, drawn as a transparent, click-through overlay on top of every window on Windows. It lives in the system tray and has a settings window where the real overlay is the live preview.

## How it works

- **Now playing:** Windows media controls (SMTC). Works with Spotify, browsers and most players.
- **Lyrics:** [LRCLIB](https://lrclib.net) first, then [Spicy Lyrics](https://spicylyrics.org) when LRCLIB has none. Spicy Lyrics results are credited on the overlay.
- **Overlay:** native Direct2D/DirectWrite window with optional glass blur of the desktop behind the text. It is hidden from screenshots and screen sharing unless "Allow being captured" is on.

## Layout

| Folder | What |
|---|---|
| `app` | Overlay and tray (`app.exe`), plus dev tools `fake_player` and `send_settings` |
| `core` | Settings schema, presets, IPC shared by both programs |
| `settings` | Settings window and setup wizard (Tauri 2, TypeScript) |
| `docs` | Design notes |

## Build

Requires Rust (MSVC) and Node.

```sh
cargo build --release -p app
cd settings && npm install && npm run tauri build -- --no-bundle
```

Run `target/release/app.exe`. The first start opens the setup wizard.
