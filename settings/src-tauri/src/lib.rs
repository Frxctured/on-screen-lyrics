use lyrics_core::{Settings, ipc};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{Manager, PhysicalPosition, WindowEvent};

/// Last settings JSON sent to the overlay; resent every second so a restarted overlay rejoins the preview.
static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(windows)]
const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const AUTOSTART_NAME: &str = "OnScreenLyrics";

/// The app's resource folder, set once at startup. Linux packages keep the overlay there (`/usr/lib/On Screen
/// Lyrics`), not next to this executable in `/usr/bin`.
static RESOURCES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The overlay executable: LY_OVERLAY_EXE, else next to this one (Windows installer, dev builds), else in the resource
/// folder (Linux packages). The path next to this one when none exists.
fn overlay_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LY_OVERLAY_EXE") {
        return Some(PathBuf::from(p));
    }
    let name = format!("OnScreenLyrics{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok()?.parent()?.join(&name);
    let packaged = RESOURCES.get().map(|d| d.join(&name)).filter(|p| p.exists());
    Some(if beside.exists() { beside } else { packaged.unwrap_or(beside) })
}

#[tauri::command]
fn default_settings() -> Settings {
    Settings::default()
}

#[tauri::command]
fn get_settings() -> Settings {
    lyrics_core::load()
}

/// Sanitizes, optionally saves, and sends the settings to the running overlay (which then previews them).
#[tauri::command]
fn update_settings(settings: Settings, persist: bool) -> Result<Settings, String> {
    let mut s = settings;
    s.sanitize();
    if persist {
        lyrics_core::save(&s).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string(&s).map_err(|e| e.to_string())?;
    ipc::send(ipc::CMD_SETTINGS, json.as_bytes());
    *LAST.lock().unwrap() = Some(json);
    Ok(s)
}

#[tauri::command]
fn apply_preset(settings: Settings, name: String) -> Result<Settings, String> {
    settings.with_preset(&name).ok_or_else(|| format!("unknown preset {name}"))
}

/// Installed font families (English names), sorted. Async so the scan runs off the main thread.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn list_fonts() -> Result<Vec<String>, String> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let mut out: Vec<String> = db.faces().filter_map(|f| f.families.first().map(|(name, _)| name.clone())).collect();
    out.sort_by_key(|n| n.to_lowercase());
    out.dedup();
    Ok(out)
}

/// Installed font families (English names), sorted. Async so the scan runs off the main thread.
#[cfg(windows)]
#[tauri::command]
async fn list_fonts() -> Result<Vec<String>, String> {
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::core::w;
    unsafe {
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| e.to_string())?;
        let mut coll = None;
        dw.GetSystemFontCollection(&mut coll, false).map_err(|e| e.to_string())?;
        let coll = coll.ok_or("no font collection")?;
        let mut out = Vec::new();
        for i in 0..coll.GetFontFamilyCount() {
            let Ok(names) = coll.GetFontFamily(i).and_then(|f| f.GetFamilyNames()) else { continue };
            let (mut idx, mut exists) = (0u32, false.into());
            if names.FindLocaleName(w!("en-us"), &mut idx, &mut exists).is_err() || !exists.as_bool() {
                idx = 0;
            }
            let Ok(len) = names.GetStringLength(idx) else { continue };
            let mut buf = vec![0u16; len as usize + 1];
            if names.GetString(idx, &mut buf).is_ok() {
                out.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
        }
        out.sort_by_key(|n| n.to_lowercase());
        out.dedup();
        Ok(out)
    }
}

/// Connected monitors as `{ name, label }`. `name` is what the overlay matches on: the `\\.\DISPLAYn` device name on
/// Windows, the monitor model on Linux (all GTK 3 offers; the overlay also accepts a connector name like `DP-1`).
#[tauri::command]
fn list_monitors(app: tauri::AppHandle) -> Result<Vec<serde_json::Value>, String> {
    let primary = app.primary_monitor().map_err(|e| e.to_string())?.and_then(|m| m.name().cloned());
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    Ok(monitors
        .iter()
        .filter_map(|m| {
            let name = m.name()?;
            let star = if primary.as_ref() == Some(name) { " (primary)" } else { "" };
            let label = match name.strip_prefix(r"\\.\DISPLAY") {
                Some(num) => format!("Display {num} — {}×{}{star}", m.size().width, m.size().height),
                None => format!("{name} — {}×{}{star}", m.size().width, m.size().height),
            };
            Some(serde_json::json!({ "name": name, "label": label }))
        })
        .collect())
}

/// "Spotify.exe" -> "Spotify", "Pkg.Name_hash!App" -> "Pkg.Name", "MSEdge" -> "MSEdge"; MPRIS ids "spotify" ->
/// "Spotify".
fn app_label(id: &str) -> String {
    let base = id.split(['!', '_']).next().unwrap_or(id);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if base.is_empty() {
        return id.to_string();
    }
    let mut c = base.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Players with an MPRIS name right now as `{ id, label }`; `id` is the id the overlay matches on (bus name without
/// prefix and instance suffix). Async so the D-Bus calls run off the main thread.
#[cfg(target_os = "linux")]
#[tauri::command]
async fn list_media_apps() -> Result<Vec<serde_json::Value>, String> {
    let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).map_err(|e| e.to_string())?;
    let names = dbus.list_names().map_err(|e| e.to_string())?;
    let mut ids: Vec<String> = names.iter().map(|n| n.as_str()).filter(|n| n.starts_with(lyrics_core::MPRIS_PREFIX)).map(lyrics_core::mpris_player_id).collect();
    ids.sort();
    ids.dedup();
    Ok(ids.iter().map(|id| serde_json::json!({ "id": id, "label": app_label(id) })).collect())
}

/// Players with a media session right now as `{ id, label }`; `id` is the `SourceAppUserModelId` the overlay matches on.
/// Async so the blocking WinRT calls run off the main thread.
#[cfg(windows)]
#[tauri::command]
async fn list_media_apps() -> Result<Vec<serde_json::Value>, String> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|o| o.join()).map_err(|e| e.to_string())?;
    let mut ids: Vec<String> = mgr.GetSessions().map_err(|e| e.to_string())?.into_iter().filter_map(|s| s.SourceAppUserModelId().ok()).map(|h| h.to_string()).collect();
    ids.sort();
    ids.dedup();
    Ok(ids.iter().map(|id| serde_json::json!({ "id": id, "label": app_label(id) })).collect())
}

/// Adds or removes the overlay from the current user's XDG autostart (`~/.config/autostart`), which desktop
/// sessions (and niri through systemd's xdg-desktop-autostart.target) run at login.
#[cfg(target_os = "linux")]
#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    let dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").ok_or("no home folder")?).join(".config"),
    }
    .join("autostart");
    let file = dir.join("OnScreenLyrics.desktop");
    if enabled {
        let exe = overlay_exe().ok_or("overlay executable not found")?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // Exec quoting per the desktop entry spec: double quotes, with \, ", ` and $ escaped.
        let quoted: String = exe.display().to_string().chars().flat_map(|c| if matches!(c, '\\' | '"' | '`' | '$') { vec!['\\', c] } else { vec![c] }).collect();
        let entry = format!("[Desktop Entry]\nType=Application\nName=On Screen Lyrics\nComment=Synced lyrics overlay\nExec=\"{quoted}\"\nTerminal=false\nX-GNOME-Autostart-enabled=true\n");
        std::fs::write(&file, entry).map_err(|e| e.to_string())
    } else {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// Adds or removes the overlay from the current user's Windows startup list.
#[cfg(windows)]
#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    use winreg::RegKey;
    use winreg::enums::*;
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(AUTOSTART_KEY, KEY_SET_VALUE).map_err(|e| e.to_string())?;
    if enabled {
        let exe = overlay_exe().ok_or("overlay executable not found")?;
        key.set_value(AUTOSTART_NAME, &format!("\"{}\"", exe.display())).map_err(|e| e.to_string())
    } else {
        match key.delete_value(AUTOSTART_NAME) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// The window starts hidden (see tauri.conf.json); the page calls this after its first render to avoid a blank flash.
#[tauri::command]
fn show_window(window: tauri::WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

/// The new version's number when the "clearing the cache may help" notice should show.
#[tauri::command]
fn cache_notice() -> Option<String> {
    lyrics_core::cache_notice(env!("CARGO_PKG_VERSION"))
}

#[tauri::command]
fn dismiss_cache_notice() {
    lyrics_core::dismiss_cache_notice(env!("CARGO_PKG_VERSION"));
}

/// Deletes the lyrics cache and has the overlay look up the current song again.
#[tauri::command]
fn clear_cache() -> Result<(), String> {
    lyrics_core::clear_cache(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    ipc::send(ipc::CMD_RETRY, &[0]);
    Ok(())
}

#[tauri::command]
fn close_app(app: tauri::AppHandle) {
    app.exit(0);
}

/// Starts the overlay if it is not running, so the preview has something to talk to.
fn ensure_overlay() {
    if ipc::send(ipc::CMD_HEARTBEAT, &[0]) {
        return;
    }
    if let Some(exe) = overlay_exe().filter(|p| p.exists()) {
        let _ = std::process::Command::new(exe).spawn();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // Must be the first plugin. The second copy exits and the first brings its window forward.
    #[cfg(target_os = "linux")]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }));
    builder
        .setup(|app| {
            if let Ok(dir) = app.path().resource_dir() {
                let _ = RESOURCES.set(dir);
            }
            ensure_overlay();
            // Keep the overlay in preview mode while this window is open.
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    match LAST.lock().unwrap().clone() {
                        Some(json) => ipc::send(ipc::CMD_SETTINGS, json.as_bytes()),
                        None => ipc::send(ipc::CMD_HEARTBEAT, &[0]),
                    };
                }
            });
            // Park the window at the right edge so it covers the overlay as little as possible.
            let w = app.get_webview_window("main").unwrap();
            // Match the system theme before the page paints, so there is no white or dark flash.
            let base = if w.theme().ok() == Some(tauri::Theme::Light) { (243, 243, 243, 255) } else { (32, 32, 32, 255) };
            let _ = w.set_background_color(Some(tauri::window::Color(base.0, base.1, base.2, base.3)));
            if let (Some(m), Ok(size)) = (w.primary_monitor()?, w.outer_size()) {
                let _ = w.set_position(PhysicalPosition::new(m.size().width as i32 - size.width as i32 - 40, 40));
            }
            Ok(())
        })
        .on_window_event(|_, e| {
            if matches!(e, WindowEvent::Destroyed) {
                ipc::send(ipc::CMD_PREVIEW_OFF, &[]);
            }
        })
        .invoke_handler(tauri::generate_handler![default_settings, get_settings, update_settings, apply_preset, list_fonts, list_monitors, list_media_apps, set_autostart, show_window, close_app, cache_notice, dismiss_cache_notice, clear_cache])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::app_label;

    #[test]
    fn labels_from_aumid() {
        assert_eq!(app_label("Spotify.exe"), "Spotify");
        assert_eq!(app_label("MSEdge"), "MSEdge");
        assert_eq!(app_label("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Microsoft.ZuneMusic");
        assert_eq!(app_label("!App"), "!App");
        assert_eq!(app_label("spotify"), "Spotify");
        assert_eq!(app_label("firefox"), "Firefox");
    }
}
