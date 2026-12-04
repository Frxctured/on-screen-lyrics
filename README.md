<div align="center">

<img src="assets/icon.svg" width="96" height="96" alt="On Screen Lyrics icon">

# On Screen Lyrics

**Synced lyrics for whatever is playing, floating over every window.**

A transparent, click-through overlay for Windows and Linux (Wayland) that sings along word by word with Spotify, your browser or almost any player.

[![Latest release](https://img.shields.io/github/v/release/Frxctured/on-screen-lyrics?style=flat-square&color=8b5cf6)](../../releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Frxctured/on-screen-lyrics/total?style=flat-square&color=3b82f6)](../../releases)
![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20(Wayland)-555?style=flat-square)
[![License](https://img.shields.io/github/license/Frxctured/on-screen-lyrics?style=flat-square)](LICENSE)

<img src="assets/preview.gif" width="512" alt="Lyrics wiping word by word over the desktop">

[**Download**](../../releases/latest) · [Features](#features) · [Install](#install) · [Build](#build)

</div>

---

## Features

- 🎤 **Word-by-word highlighting** when the lyrics have word timings, with line-by-line lyrics as the fallback.
- 👥 **Duets and background vocals.** Second singers go on the opposite side, and background vocals appear as small lines.
- 🪟 **Stays out of your way.** Click-through, always on top, and it lives in the system tray. Optionally hidden while a fullscreen app runs.
- 🎨 **Five presets** (Modern, Sleek, Bold, Minimal, Glow) as a starting point, then change any font, colour, outline, shadow, glow or glass blur you like.
- 👀 **Live preview.** The settings window uses the real overlay as its preview, so what you see is what you get.
- ⏱️ **Sync offset** in the tray menu for lyrics that run early or late.
- 🙈 **Private by default on Windows.** Hidden from screenshots and screen sharing unless "Allow being captured" is on.
- 🤬 **Optional profanity filter.**

## Where the lyrics come from

On Screen Lyrics reads what is playing from the Windows media controls (SMTC) or MPRIS on Linux, then looks for lyrics in this order:

1. Word-synced lyrics from [**Unison**](https://unison.betterlyrics.org), Better Lyrics' community lyrics
2. Word-synced lyrics from [**Spicy Lyrics**](https://spicylyrics.org)
3. [**LRCLIB**](https://lrclib.net)
4. Line-synced lyrics from Unison or Spicy Lyrics

You can make Spicy Lyrics the first choice in Settings > General. Lyrics from Unison and Spicy Lyrics are credited on the overlay, and the tray menu links to them.

## Install

### Windows

Download `OnScreenLyrics-...-setup.exe` from the [latest release](../../releases/latest) and run it. It installs for the current user without admin rights and adds a Start menu entry that opens Settings. The first start opens the setup wizard.

> [!NOTE]
> The installer is unsigned, so SmartScreen will warn you. Click **More info**, then **Run anyway**.

### Linux (Wayland)

The [latest release](../../releases/latest) has a `.deb`, an `.rpm` and a `.tar.gz` with both programs.

- **Package:** install it, then start "On Screen Lyrics" from the app menu. That opens the setup wizard and starts the overlay.
- **Archive:** keep `OnScreenLyrics` and `on-screen-lyrics-settings` in the same folder and run `./OnScreenLyrics`.

Settings, the lyrics cache and logs live in `~/.local/share/OnScreenLyrics`.

| Need | Works with |
|---|---|
| A compositor with wlr-layer-shell | niri, KDE Plasma, Hyprland, Sway and others. **Not GNOME.** |
| A StatusNotifierItem tray for the icon | waybar, most quickshell bars, KDE |
| Glass blur (optional) | Compositors with ext-background-effect, for example niri |

"Start when you log in" writes `~/.config/autostart/OnScreenLyrics.desktop`. niri's systemd session runs it. On other compositors, add `OnScreenLyrics` to your startup commands.

On Linux the compositor decides what screenshots and screen sharing see. On niri, use a `block-out-from` window rule.

## How it works

| | Windows | Linux |
|---|---|---|
| Now playing | SMTC | MPRIS |
| Drawing | Direct2D / DirectWrite | CPU, with cosmic-text and tiny-skia |
| Window | Native topmost window | wlr-layer-shell surface |
| Glass blur | Desktop blur behind the text | The compositor's own blur |

### Project layout

| Folder | What |
|---|---|
| `app` | Overlay and tray (`OnScreenLyrics`), plus the dev tools `fake_player` and `send_settings` |
| `core` | Settings schema, presets and IPC shared by both programs |
| `settings` | Settings window and setup wizard (Tauri 2, TypeScript) |
| `docs` | Design notes |

## Build

You need Rust (with MSVC on Windows) and Node. On Linux you also need the WebKitGTK 4.1 and GTK 3 development files:

- Debian/Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev`
- Arch: `webkit2gtk-4.1 gtk3`

```sh
cargo build --release -p app
cd settings && npm install && npm run tauri build -- --no-bundle
```

Then run `target/release/OnScreenLyrics` (`.exe` on Windows).

> [!IMPORTANT]
> Build the settings app with `npm run tauri build`, not `cargo build`. A plain cargo build loads the page from the dev server and shows nothing.

To build installers, run this in `settings/` after building the overlay:

- Windows: `npm run tauri build -- --bundles nsis`. The installer lands in `target/release/bundle/nsis/`.
- Linux: `npm run tauri build -- --bundles deb,rpm`.

### Spicy Lyrics key (optional)

Without a key the app uses only Unison and LRCLIB, so word-by-word lyrics, duet sides and background vocals appear only for songs Unison has. To add Spicy Lyrics, use your own key. The official releases have their own, so forks don't share its limits.

1. Create an application on [developers.spicylyrics.org](https://developers.spicylyrics.org).
2. Enable client access and add the **No origin header** allowlist entry.
3. Copy `.env.example` to `.env`, set `SL_PK=sl_pk_...`, then rebuild. `SL_PK` can also come from an environment variable, for example a CI secret.

The key is built into the overlay binary and is public by design.

> [!CAUTION]
> Never use a secret key (`sl_sk_...`). The build refuses one.

## Contributing to the profanity list

The optional profanity filter (Settings > General) masks the words in [`app/profanity.txt`](app/profanity.txt). To add a word, edit that file and open a pull request.

- One lowercase word per line.
- A trailing `*` also matches longer words: `fuck*` covers "fucking".
- Matching is whole-word, so `ass` never masks "class".

`cargo test -p app` checks the file's format.

## License

[GPL-3.0](LICENSE). Lyrics belong to their sources (Unison, Spicy Lyrics, LRCLIB), and their terms apply.
