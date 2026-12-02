use lyrics_core::{Settings, ipc};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{Manager, PhysicalPosition, WindowEvent};

/// Last settings JSON sent to the overlay; resent every second so a restarted overlay rejoins the preview.
static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_NAME: &str = "OnScreenLyrics";

/// The overlay executable sits next to this one.
fn overlay_exe() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("OnScreenLyrics.exe"))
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

/// Connected monitors as `{ name, label }`. `name` is the `\\.\DISPLAYn` device name the overlay matches on.
#[tauri::command]
fn list_monitors(app: tauri::AppHandle) -> Result<Vec<serde_json::Value>, String> {
    let primary = app.primary_monitor().map_err(|e| e.to_string())?.and_then(|m| m.name().cloned());
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    Ok(monitors
        .iter()
        .filter_map(|m| {
            let name = m.name()?;
            let num = name.trim_start_matches(r"\\.\DISPLAY");
            let star = if primary.as_ref() == Some(name) { " (primary)" } else { "" };
            Some(serde_json::json!({ "name": name, "label": format!("Display {num} — {}×{}{star}", m.size().width, m.size().height) }))
        })
        .collect())
}

/// "Spotify.exe" -> "Spotify", "Pkg.Name_hash!App" -> "Pkg.Name", "MSEdge" -> "MSEdge".
fn app_label(id: &str) -> String {
    let base = id.split(['!', '_']).next().unwrap_or(id);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if base.is_empty() { id.to_string() } else { base.to_string() }
}

/// Players with a media session right now as `{ id, label }`; `id` is the `SourceAppUserModelId` the overlay matches on.
/// Async so the blocking WinRT calls run off the main thread.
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

/// Adds or removes the overlay from the current user's Windows startup list.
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
    tauri::Builder::default()
        .setup(|app| {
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
        .invoke_handler(tauri::generate_handler![default_settings, get_settings, update_settings, apply_preset, list_fonts, list_monitors, list_media_apps, set_autostart, show_window, close_app])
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
    }
}
