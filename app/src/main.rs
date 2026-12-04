// The overlay runs without a console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]
mod lrc;
mod lyrics;
mod media;
mod profanity;
mod scene;
mod update;

/// The tray icon: 32x32 straight RGBA, rendered from assets/icon.svg by scripts/icons.sh.
const TRAY_ICON: &[u8; 32 * 32 * 4] = include_bytes!("../../assets/tray-32.rgba");

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;

/// Overwrites last-error.log in the data folder.
fn log(msg: &str) {
    if let Some(dir) = lyrics_core::data_dir() {
        let _ = std::fs::write(dir.join("last-error.log"), msg);
    }
}

/// Appends to debug.log when LY_DEBUG is set.
fn dlog(msg: &str) {
    if std::env::var_os("LY_DEBUG").is_none() {
        return;
    }
    use std::io::Write;
    if let Some(dir) = lyrics_core::data_dir() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("debug.log")) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Says so at startup when the build has no Spicy Lyrics key, since lyrics then quietly come out line-synced more often.
fn warn_no_key() {
    if !lyrics::has_spicy_key() {
        let msg = "built without an SL_PK key: Spicy Lyrics is off, so lyrics come from Unison and LRCLIB only";
        eprintln!("OnScreenLyrics: {msg}");
        dlog(msg);
    }
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    warn_no_key();
    win::run()
}

#[cfg(target_os = "linux")]
fn main() {
    warn_no_key();
    if let Err(e) = linux::run() {
        log(&format!("{e:#}"));
        eprintln!("OnScreenLyrics: {e:#}");
        std::process::exit(1);
    }
}
