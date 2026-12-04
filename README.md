# On Screen Lyrics

Synced lyrics for whatever is playing, drawn as a transparent, click-through overlay on top of every window on Windows and Linux (Wayland). It lives in the system tray and has a settings window where the real overlay is the live preview.

## How it works

- **Now playing:** Windows media controls (SMTC), or MPRIS on Linux. Works with Spotify, browsers and most players.
- **Lyrics:** word-synced lyrics from [Unison](https://unison.betterlyrics.org) (Better Lyrics' community lyrics), then from [Spicy Lyrics](https://spicylyrics.org) (the order can be swapped in settings), then [LRCLIB](https://lrclib.net), then line-synced lyrics from Unison or Spicy Lyrics. Spicy Lyrics and Unison results are credited on the overlay, with links in the tray menu.
- **Overlay:** native Direct2D/DirectWrite window with optional glass blur of the desktop behind the text. It is hidden from screenshots and screen sharing unless "Allow being captured" is on.
- **Overlay on Linux:** a layer-shell surface drawn on the CPU (cosmic-text, tiny-skia). It needs a compositor with wlr-layer-shell: niri, KDE Plasma, Hyprland, Sway and others, but not GNOME. The glass blur is the compositor's own blur, where it offers one (ext-background-effect, for example niri), and the compositor decides what screenshots and screen sharing see (niri: a `block-out-from` window rule).
- **Look:** word-by-word highlight when the lyrics have word timings, duet lines on opposite sides, background vocals as small lines, an optional glow, left/centre/right alignment and an optional profanity filter.

## Layout

| Folder | What |
|---|---|
| `app` | Overlay and tray (`OnScreenLyrics`), plus dev tools `fake_player` and `send_settings` |
| `core` | Settings schema, presets, IPC shared by both programs |
| `settings` | Settings window and setup wizard (Tauri 2, TypeScript) |
| `docs` | Design notes |

## Install

### Windows

Download `OnScreenLyrics-...-setup.exe` from the latest [release](../../releases/latest) and run it. It installs for the current user without admin rights and adds a Start menu entry that opens Settings. The first start opens the setup wizard.

The installer is unsigned, so SmartScreen shows "More info", then "Run anyway".

### Linux

The release has a `.deb`, an `.rpm` and a `.tar.gz` with both programs. After installing a package, start "On Screen Lyrics" from the app menu, which opens the setup wizard and starts the overlay. With the archive, keep `OnScreenLyrics` and `on-screen-lyrics-settings` in the same folder and run `./OnScreenLyrics`. Settings, the lyrics cache and logs live in `~/.local/share/OnScreenLyrics`.

The tray icon needs a StatusNotifierItem tray (waybar, most quickshell bars, KDE). "Start when you log in" writes `~/.config/autostart/OnScreenLyrics.desktop`. niri's systemd session runs it; elsewhere, add `OnScreenLyrics` to your compositor's startup commands.

## Build

Requires Rust (MSVC on Windows) and Node. On Linux also WebKitGTK 4.1 and GTK 3 development files (Debian/Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev`; Arch: `webkit2gtk-4.1 gtk3`).

```sh
cargo build --release -p app
cd settings && npm install && npm run tauri build -- --no-bundle
```

Build the settings app with `npm run tauri build`, not `cargo build`: a plain cargo build loads the page from the dev server and shows nothing. Run `target/release/OnScreenLyrics` (`.exe` on Windows). To build the installer instead, run `npm run tauri build -- --bundles nsis` in `settings/` after the overlay build; it lands in `target/release/bundle/nsis/`. On Linux use `--bundles deb,rpm`.

### Spicy Lyrics key (optional)

Without a key the app uses Unison and LRCLIB only, so word-by-word lyrics, duet sides and background vocals appear only for songs Unison has. To add Spicy Lyrics, use your own key (the official releases have their own, so forks don't share its limits):

1. Create an application on [developers.spicylyrics.org](https://developers.spicylyrics.org).
2. Enable client access and add the **No origin header** allowlist entry.
3. Copy `.env.example` to `.env` and set `SL_PK=sl_pk_...`, then rebuild. `SL_PK` can also be set as an environment variable, for example from a CI secret.

The key is built into `OnScreenLyrics.exe` and is public by design. Never use a secret key (`sl_sk_...`); the build refuses one.

## Profanity list

The optional profanity filter (Settings > General) masks words from [`app/profanity.txt`](app/profanity.txt). To add a word, edit that file and open a pull request: one lowercase word per line, and a trailing `*` also matches longer words (`fuck*` covers "fucking"). Matching is whole-word, so `ass` never masks "class". `cargo test -p app` checks the file format.

## License

[GPL-3.0](LICENSE). Lyrics belong to their sources (Spicy Lyrics, Unison, LRCLIB) and their terms apply.
