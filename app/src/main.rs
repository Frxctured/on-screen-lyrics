#![windows_subsystem = "windows"]
mod gfx;
mod lrc;
mod lyrics;
mod media;
mod profanity;
mod update;

use gfx::Gfx;
use lyrics_core::ipc::{CMD_HEARTBEAT, CMD_PREVIEW_OFF, CMD_SETTINGS};
use lyrics_core::{Rect, Settings};
use media::{Lyrics, SHARED};
use std::cell::RefCell;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings as CaptureSettings,
};

const WM_FRAME: u32 = WM_APP + 1;
const WM_STATE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_UPDATE: u32 = WM_APP + 4;
const MENU_SETTINGS: usize = 1;
const MENU_PAUSE: usize = 2;
const MENU_QUIT: usize = 3;
const MENU_SYNC_EARLIER: usize = 4;
const MENU_SYNC_LATER: usize = 5;
const MENU_SYNC_RESET: usize = 6;
const MENU_UPDATE: usize = 7;
const MENU_RETRY: usize = 8;
const MENU_LINK: usize = 100; // + index into Ui::links
const TRAY_ID: u32 = 1;
const SETTINGS_TITLE: PCWSTR = w!("On Screen Lyrics - Settings");
const TIMER_TICK: usize = 1;
const TIMER_PREVIEW: usize = 2;
const TIMER_ANIM: usize = 3;
const TIMER_DISPLAY: usize = 4;
const TIMER_FULLSCREEN: usize = 5;
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(3);
type CapErr = Box<dyn std::error::Error + Send + Sync>;

static FRAME: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Shown while the settings app is open. The middle entry (index 4) is the active line.
const SAMPLE: [&str; 9] = [
    "…and the night keeps pulling me in",
    "Neon rain on an empty street",
    "I can hear it coming back to me",
    "Hold on to the feeling a little longer",
    "This is how your lyrics will look",
    "Every line fades into the next",
    "Turn it up and let it play",
    "Somewhere the city never sleeps",
    "Sing it back one more time ✨",
];

struct Ui {
    gfx: Gfx,
    hwnd: HWND,
    settings: Settings,
    /// Relative to the monitor; `origin` is that monitor's top-left on the virtual desktop.
    rect: Rect,
    origin: (i32, i32),
    shown: bool,
    lines: Vec<lrc::Shown>,
    capture: Option<CaptureControl<Cap, CapErr>>,
    /// Set while the settings app is open; the overlay then shows sample lyrics.
    preview_until: Option<Instant>,
    /// Tray "Pause lyrics": nothing is shown while paused, except the settings preview.
    paused: bool,
    /// A fullscreen app covers the overlay's monitor (polled by TIMER_FULLSCREEN while `hide_in_fullscreen` is on).
    covered: bool,
    /// Attribution shown under the lyrics, and (label, url) links to the credited people for the tray menu.
    credit: Option<String>,
    links: Vec<(String, String)>,
    /// (tag, url) of a newer release, shown at the top of the tray menu.
    update: Option<(String, String)>,
}

thread_local! { static UI: RefCell<Option<Ui>> = const { RefCell::new(None) }; }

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

/// Playback position the lyrics follow, sync offset included.
fn now_ms(ui: &Ui) -> i64 {
    // Same check as `refresh`, so an expired preview's clock never drives real lyrics.
    if ui.preview_until.is_some_and(|t| t > Instant::now()) {
        // The preview's sample line is sung over 2.1 s; the rest of each 3 s loop shows it fully lit.
        static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
        return START.elapsed().as_millis() as i64 % 3000;
    }
    SHARED.lock().unwrap().pos_ms() + ui.settings.sync_offset_ms as i64
}

fn draw(ui: &mut Ui) {
    // While fading out, the wipe stays as it was: the next track's clock must not un-sing the last line.
    if ui.shown {
        ui.gfx.set_pos(now_ms(ui));
    }
    if let Err(e) = unsafe { ui.gfx.render() } {
        log(&format!("render error: {e:?}"));
    }
    // About one frame per vsync while lines move; nothing otherwise.
    unsafe {
        if ui.gfx.animating() {
            SetTimer(Some(ui.hwnd), TIMER_ANIM, 15, None);
        } else {
            let _ = KillTimer(Some(ui.hwnd), TIMER_ANIM);
            if !ui.shown {
                let _ = ShowWindow(ui.hwnd, SW_HIDE); // the fade-out has finished
            }
        }
    }
}

/// Bounds of the monitor with this device name (`\\.\DISPLAY2`); the primary one when the name is empty or not connected.
fn monitor_rect(name: &str) -> RECT {
    unsafe extern "system" fn each(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let (want, found) = unsafe { &mut *(lp.0 as *mut (Vec<u16>, Option<RECT>)) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, (&raw mut mi).cast()) }.as_bool() {
            let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
            if mi.szDevice[..len] == want[..] {
                *found = Some(mi.monitorInfo.rcMonitor);
                return false.into();
            }
        }
        true.into()
    }
    let mut state = (name.encode_utf16().collect::<Vec<u16>>(), None);
    if !name.is_empty() {
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut state as isize));
        }
    }
    // The primary monitor always starts at (0, 0).
    state.1.unwrap_or_else(|| unsafe { RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) } })
}

/// True when `window` spans all of `monitor`. A maximized window stops at the taskbar, so it does not count.
/// shortcut: a maximized window over an auto-hidden taskbar fills the monitor and counts, until there is a cheap way to tell it from fullscreen.
fn covers(window: RECT, monitor: RECT) -> bool {
    window.left <= monitor.left && window.top <= monitor.top && window.right >= monitor.right && window.bottom >= monitor.bottom
}

/// A fullscreen app is in front on the overlay's monitor (`overlay_mon`).
fn fullscreen_in_front(own: HWND, overlay_mon: RECT) -> bool {
    unsafe {
        if SHQueryUserNotificationState().is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN) {
            return true;
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == own || fg == GetShellWindow() {
            return false;
        }
        let mut class = [0u16; 32];
        let len = GetClassNameW(fg, &mut class) as usize;
        if matches!(String::from_utf16_lossy(&class[..len]).as_str(), "Progman" | "WorkerW") {
            return false; // the desktop
        }
        let mut wr = RECT::default();
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetWindowRect(fg, &mut wr).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
            && mi.rcMonitor == overlay_mon
            && covers(wr, mi.rcMonitor)
    }
}

fn set_affinity(hwnd: HWND, allow_capture: bool) {
    let affinity = if allow_capture { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, affinity);
    }
}

fn stop_capture(ui: &mut Ui) {
    if let Some(c) = ui.capture.take() {
        let _ = c.stop();
    }
}

/// Glass capture runs only while the overlay is visible and glass is usable (it needs the overlay hidden from capture).
fn sync_capture(ui: &mut Ui) {
    let want = ui.shown && ui.settings.blur.glass_enabled && !ui.settings.allow_capture;
    if want && ui.capture.is_none() {
        ui.capture = start_capture(ui.hwnd, ui.rect, ui.settings.glass_fps, &ui.settings.monitor);
        dlog(&format!("capture started: {}", ui.capture.is_some()));
    } else if !want {
        stop_capture(ui);
        ui.gfx.clear_glass();
    }
}

/// Applies settings: moves/resizes the window, rebuilds renderer state, restarts the capture when its region changed.
fn apply_settings(ui: &mut Ui, mut s: Settings) {
    s.sanitize();
    let mon = monitor_rect(&s.monitor);
    let rect = s.window_rect((mon.right - mon.left) as u32, (mon.bottom - mon.top) as u32);
    let origin = (mon.left, mon.top);
    let rect_changed = rect != ui.rect || origin != ui.origin;
    unsafe {
        if rect_changed {
            let _ = SetWindowPos(ui.hwnd, Some(HWND_TOPMOST), origin.0 + rect.x, origin.1 + rect.y, rect.w as i32, rect.h as i32, SWP_NOACTIVATE);
            // A resized layered window needs its layered state refreshed or DWM stops showing it.
            let _ = SetLayeredWindowAttributes(ui.hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
        if s.allow_capture != ui.settings.allow_capture {
            set_affinity(ui.hwnd, s.allow_capture);
        }
        if let Err(e) = ui.gfx.apply(&s, rect.w, rect.h) {
            log(&format!("apply error: {e:?}"));
        }
    }
    ui.rect = rect;
    ui.origin = origin;
    media::set_follow(s.follow, &s.follow_app);
    update::ENABLED.store(s.check_updates, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        if s.hide_in_fullscreen {
            SetTimer(Some(ui.hwnd), TIMER_FULLSCREEN, 1000, None);
        } else {
            let _ = KillTimer(Some(ui.hwnd), TIMER_FULLSCREEN);
            ui.covered = false;
        }
    }
    ui.settings = s;
    stop_capture(ui); // region or glass settings may have changed; sync_capture restarts it
    refresh(ui);
    if ui.shown {
        draw(ui);
    }
}

/// Recomputes what should be on screen from the playback state or the preview.
fn refresh(ui: &mut Ui) {
    let (before, after) = (ui.settings.lines_before as usize, ui.settings.lines_after as usize);
    let previewing = ui.preview_until.is_some_and(|t| t > Instant::now());
    let (mut lines, show, credit) = if previewing {
        let mut sample: Vec<lrc::Line> = SAMPLE.iter().map(|t| lrc::Line { text: t.to_string(), ..Default::default() }).collect();
        // The current line loops a word wipe (see `now_ms`) with background vocals, and the next line is a second
        // voice, so those settings are visible while editing.
        let words = SAMPLE[4].split_inclusive(' ').enumerate();
        sample[4].syls = words.map(|(i, w)| lrc::Syl { start_ms: i as i64 * 300, end_ms: i as i64 * 300 + 300, text: w.to_string() }).collect();
        sample[4].bg = vec![lrc::Syl { start_ms: 600, end_ms: 1800, text: "(ooh)".into() }];
        sample[5].second = true;
        (lrc::window(&sample, &[4], before, after), true, None)
    } else {
        let s = SHARED.lock().unwrap();
        match (&s.lyrics, s.playing) {
            (Lyrics::Found(f), true) if !ui.paused && !(ui.settings.hide_in_fullscreen && ui.covered) => {
                // Hidden background vocals must not keep a line lit or leave a blank line behind.
                let hidden;
                let all = if ui.settings.show_background { &f.lines } else { hidden = lrc::without_background(&f.lines); &hidden };
                let active = lrc::active(all, s.pos_ms() + ui.settings.sync_offset_ms as i64);
                (lrc::window(all, &active, before, after), true, Some(f.clone()))
            }
            _ => (Vec::new(), false, None),
        }
    };
    for l in &mut lines {
        profanity::mask_line(&mut l.line, ui.settings.profanity);
    }
    ui.links = credit.as_ref().map(|f| f.links.clone()).unwrap_or_default();
    let credit = credit.and_then(|f| f.credit.clone());
    let credit_changed = credit != ui.credit;
    if credit_changed {
        ui.credit = credit.clone();
        ui.gfx.set_credit(credit);
    }
    if show != ui.shown {
        ui.shown = show;
        unsafe {
            if show {
                let _ = ShowWindow(ui.hwnd, SW_SHOWNOACTIVATE);
                SetTimer(Some(ui.hwnd), TIMER_TICK, 100, None);
            } else {
                let _ = KillTimer(Some(ui.hwnd), TIMER_TICK);
            }
        }
        if !show {
            // Fade the lines out; `draw` hides the window when that is done.
            ui.lines.clear();
            ui.gfx.set_lines(Vec::new());
            draw(ui);
        }
    }
    sync_capture(ui);
    if show && (lines != ui.lines || credit_changed) {
        ui.lines = lines.clone();
        ui.gfx.set_lines(lines);
        draw(ui);
    } else if show && ui.gfx.set_pos(now_ms(ui)) {
        draw(ui); // a word wipe is out of date, e.g. after a seek within the line
    }
}

fn on_copydata(ui: &mut Ui, code: usize, data: &[u8]) {
    match code {
        CMD_SETTINGS => {
            if let Ok(mut s) = serde_json::from_slice::<Settings>(data) {
                s.sanitize();
                // The settings app resends its settings every second; an unchanged repeat only keeps the preview alive.
                if ui.preview_until.is_some() && s == ui.settings {
                    ui.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT);
                    return;
                }
                ui.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT);
                unsafe { SetTimer(Some(ui.hwnd), TIMER_PREVIEW, 1000, None) };
                ui.lines.clear();
                apply_settings(ui, s);
            }
        }
        // Only extends a running preview; after preview ends, the settings app starts a new one by sending settings.
        CMD_HEARTBEAT if ui.preview_until.is_some() => ui.preview_until = Some(Instant::now() + PREVIEW_TIMEOUT),
        CMD_PREVIEW_OFF => {
            ui.preview_until = None;
            unsafe {
                let _ = KillTimer(Some(ui.hwnd), TIMER_PREVIEW);
            }
            // Settings were saved by the settings app; reload them so the overlay matches the file.
            let s = lyrics_core::load();
            ui.lines.clear();
            apply_settings(ui, s);
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_STATE | WM_TIMER => {
            UI.with(|u| {
                if let Some(ui) = u.borrow_mut().as_mut() {
                    if msg == WM_TIMER && wp.0 == TIMER_ANIM {
                        draw(ui); // also runs a fade-out after the window stopped being shown
                    } else if msg == WM_TIMER && wp.0 == TIMER_DISPLAY {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_DISPLAY);
                        }
                        ui.lines.clear();
                        apply_settings(ui, ui.settings.clone()); // recomputes the rect from the new monitor size
                    } else if msg == WM_TIMER && wp.0 == TIMER_FULLSCREEN {
                        let covered = fullscreen_in_front(hwnd, monitor_rect(&ui.settings.monitor));
                        if covered != ui.covered {
                            ui.covered = covered;
                            refresh(ui);
                        }
                    } else if msg == WM_TIMER && wp.0 == TIMER_PREVIEW && ui.preview_until.is_some_and(|t| t <= Instant::now()) {
                        ui.preview_until = None;
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_PREVIEW);
                        }
                        let s = lyrics_core::load();
                        ui.lines.clear();
                        apply_settings(ui, s);
                    } else {
                        refresh(ui);
                    }
                }
            });
            LRESULT(0)
        }
        WM_FRAME => {
            UI.with(|u| {
                if let Some(ui) = u.borrow_mut().as_mut().filter(|ui| ui.shown) {
                    ui.gfx.set_glass(&FRAME.lock().unwrap());
                    draw(ui);
                }
            });
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            // Bounded: the settings JSON is a few KB; anything larger is not ours.
            if cds.cbData > 0 && cds.cbData <= 64 * 1024 && !cds.lpData.is_null() {
                let data = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec();
                UI.with(|u| u.borrow_mut().as_mut().map(|ui| on_copydata(ui, cds.dwData, &data)));
            } else if cds.dwData == CMD_PREVIEW_OFF || cds.dwData == CMD_HEARTBEAT {
                UI.with(|u| u.borrow_mut().as_mut().map(|ui| on_copydata(ui, cds.dwData, &[])));
            }
            LRESULT(1)
        }
        // These arrive in bursts; each one restarts the timer, so the re-apply runs once after they stop.
        WM_DISPLAYCHANGE => {
            unsafe { SetTimer(Some(hwnd), TIMER_DISPLAY, 300, None) };
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if wp.0 == SPI_SETWORKAREA.0 as usize {
                unsafe { SetTimer(Some(hwnd), TIMER_DISPLAY, 300, None) };
            }
            LRESULT(0)
        }
        WM_TRAY => {
            // lParam low word carries the mouse message for the tray icon.
            match (lp.0 & 0xFFFF) as u32 {
                WM_RBUTTONUP => tray_menu(hwnd),
                WM_LBUTTONDBLCLK => open_settings(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_UPDATE => {
            let found = update::FOUND.lock().unwrap().clone();
            if let Some((tag, _)) = &found {
                tray_balloon_once(hwnd, tag);
            }
            UI.with(|u| u.borrow_mut().as_mut().map(|ui| ui.update = found));
            LRESULT(0)
        }
        WM_DESTROY => {
            tray_icon_op(hwnd, NIM_DELETE);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m == TASKBAR_CREATED.load(std::sync::atomic::Ordering::Relaxed) => {
            tray_icon_op(hwnd, NIM_ADD); // Explorer restarted: its tray was rebuilt
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

static TASKBAR_CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A round blue icon drawn in code; replace with a real icon asset when branding exists.
fn make_icon() -> HICON {
    const N: i32 = 32;
    let mut bgra = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let d = (dx * dx + dy * dy).sqrt();
            let a = ((15.0 - d) * 255.0).clamp(0.0, 255.0) as u8; // anti-aliased edge
            let t = y as f32 / N as f32;
            bgra.extend_from_slice(&[(255.0 - 40.0 * t) as u8, (150.0 - 30.0 * t) as u8, (70.0 + 20.0 * t) as u8, a]);
        }
    }
    let and_mask = vec![0u8; (N * N / 8) as usize];
    unsafe { CreateIcon(None, N, N, 1, 32, and_mask.as_ptr(), bgra.as_ptr()).unwrap_or_default() }
}

fn tray_icon_op(hwnd: HWND, op: NOTIFY_ICON_MESSAGE) {
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: TRAY_ID, ..Default::default() };
    if op == NIM_ADD {
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = make_icon();
        for (i, c) in "On Screen Lyrics".encode_utf16().enumerate() {
            nid.szTip[i] = c;
        }
    }
    unsafe {
        let _ = Shell_NotifyIconW(op, &nid);
    }
}

/// Copies `s` into a fixed UTF-16 buffer, truncated, with a terminating NUL.
fn fill<const N: usize>(dst: &mut [u16; N], s: &str) {
    for (d, c) in dst.iter_mut().take(N - 1).zip(s.encode_utf16()) {
        *d = c;
    }
}

/// One balloon per release tag; the tag is remembered in a file the settings app never writes.
fn tray_balloon_once(hwnd: HWND, tag: &str) {
    let Some(file) = lyrics_core::data_dir().map(|d| d.join("update-notified.txt")) else { return };
    if std::fs::read_to_string(&file).is_ok_and(|t| t.trim() == tag) {
        return;
    }
    let _ = std::fs::write(&file, tag);
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: TRAY_ID, uFlags: NIF_INFO, ..Default::default() };
    fill(&mut nid.szInfoTitle, &format!("On Screen Lyrics v{} is available", tag.trim_start_matches('v')));
    fill(&mut nid.szInfo, "Open the tray menu to download it.");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_menu(hwnd: HWND) {
    let (paused, links, offset, previewing, update) = UI.with(|u| {
        u.borrow().as_ref().map(|ui| (ui.paused, ui.links.clone(), ui.settings.sync_offset_ms, ui.preview_until.is_some(), ui.update.clone())).unwrap_or_default()
    });
    let playing = SHARED.lock().unwrap().track.is_some();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if let Some((tag, _)) = &update {
            let _ = AppendMenuW(menu, MF_STRING, MENU_UPDATE, &HSTRING::from(format!("Update available: v{}", tag.trim_start_matches('v'))));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        for (i, (label, _)) in links.iter().enumerate() {
            let _ = AppendMenuW(menu, MF_STRING, MENU_LINK + i, &HSTRING::from(format!("{label} (profile)")));
        }
        if !links.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(menu, MF_STRING | if paused { MF_CHECKED } else { MF_UNCHECKED }, MENU_PAUSE, w!("Pause lyrics"));
        let _ = AppendMenuW(menu, MF_STRING | if playing { MF_ENABLED } else { MF_GRAYED }, MENU_RETRY, w!("Retry lyrics for this song"));
        if let Ok(sync) = CreatePopupMenu() {
            let _ = AppendMenuW(sync, MF_STRING, MENU_SYNC_EARLIER, w!("Show lyrics earlier (+50 ms)"));
            let _ = AppendMenuW(sync, MF_STRING, MENU_SYNC_LATER, w!("Show lyrics later (-50 ms)"));
            let _ = AppendMenuW(sync, MF_STRING, MENU_SYNC_RESET, w!("Reset to 0 ms"));
            // Gray while the settings app is open: it would overwrite the saved offset.
            let label = if offset == 0 { "Sync (0 ms)".to_string() } else { format!("Sync ({offset:+} ms)") };
            let _ = AppendMenuW(menu, MF_POPUP | if previewing { MF_GRAYED } else { MF_ENABLED }, sync.0 as usize, &HSTRING::from(label));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // required, or the menu does not close when clicking elsewhere
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        match cmd {
            MENU_SETTINGS => open_settings(),
            MENU_PAUSE => {
                UI.with(|u| {
                    if let Some(ui) = u.borrow_mut().as_mut() {
                        ui.paused = !ui.paused;
                        refresh(ui);
                    }
                });
            }
            MENU_RETRY => media::retry(),
            MENU_SYNC_EARLIER | MENU_SYNC_LATER | MENU_SYNC_RESET => {
                UI.with(|u| {
                    if let Some(ui) = u.borrow_mut().as_mut().filter(|ui| ui.preview_until.is_none()) {
                        ui.settings.sync_offset_ms = match cmd {
                            MENU_SYNC_EARLIER => ui.settings.sync_offset_ms + 50,
                            MENU_SYNC_LATER => ui.settings.sync_offset_ms - 50,
                            _ => 0,
                        };
                        ui.settings.sanitize();
                        let _ = lyrics_core::save(&ui.settings);
                        refresh(ui);
                        if ui.shown {
                            draw(ui);
                        }
                    }
                });
            }
            // The url comes from the GitHub API: only ever hand a github.com link to the shell.
            MENU_UPDATE => {
                if let Some((_, url)) = update.filter(|(_, u)| u.starts_with("https://github.com/")) {
                    ShellExecuteW(None, w!("open"), &HSTRING::from(url.as_str()), None, None, SW_SHOWNORMAL);
                }
            }
            MENU_QUIT => {
                let _ = DestroyWindow(hwnd);
            }
            // The url comes from the lyrics server: only ever hand a web link to the shell.
            c if c >= MENU_LINK => {
                if let Some((_, url)) = links.get(c - MENU_LINK).filter(|(_, u)| u.starts_with("https://")) {
                    ShellExecuteW(None, w!("open"), &HSTRING::from(url.as_str()), None, None, SW_SHOWNORMAL);
                }
            }
            _ => {}
        }
    }
}

/// Brings the settings window forward, or starts the settings app (found next to this exe or via LY_SETTINGS_EXE).
fn open_settings() {
    unsafe {
        if let Ok(h) = FindWindowW(None, SETTINGS_TITLE) {
            if h != HWND::default() {
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
                return;
            }
        }
    }
    let exe = std::env::var_os("LY_SETTINGS_EXE")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok().map(|p| p.with_file_name("settings-app.exe")));
    match exe.filter(|p| p.exists()) {
        Some(p) => {
            let _ = std::process::Command::new(p).spawn();
        }
        None => log("settings-app.exe not found next to the overlay"),
    }
}

struct Cap {
    r: Rect,
    hwnd: isize,
    tmp: Vec<u8>,
}

impl GraphicsCaptureApiHandler for Cap {
    type Flags = (Rect, isize);
    type Error = CapErr;
    fn new(ctx: Context<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        Ok(Self { r: ctx.flags.0, hwnd: ctx.flags.1, tmp: Vec::new() })
    }
    fn on_frame_arrived(&mut self, frame: &mut Frame, _c: InternalCaptureControl) -> std::result::Result<(), Self::Error> {
        dlog("frame");
        let (x, y) = (self.r.x as u32, self.r.y as u32);
        let fb = frame.buffer_crop(x, y, x + self.r.w, y + self.r.h)?;
        let data = fb.as_nopadding_buffer(&mut self.tmp);
        {
            let mut f = FRAME.lock().unwrap();
            f.clear();
            f.extend_from_slice(data);
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_FRAME, WPARAM(0), LPARAM(0));
        }
        Ok(())
    }
}

/// Glass-blur capture of the screen region behind the overlay.
fn start_capture(hwnd: HWND, rect: Rect, fps: u32, monitor: &str) -> Option<CaptureControl<Cap, CapErr>> {
    let chosen = Monitor::enumerate().ok().and_then(|all| all.into_iter().find(|m| !monitor.is_empty() && m.device_name().is_ok_and(|n| n == monitor)));
    let settings = CaptureSettings::new(
        chosen.or_else(|| Monitor::primary().ok())?,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(Duration::from_millis(1000 / fps.max(1) as u64)),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        (rect, hwnd.0 as isize),
    );
    match Cap::start_free_threaded(settings) {
        Ok(c) => Some(c),
        Err(e) => {
            log(&format!("capture failed: {e}"));
            None
        }
    }
}

fn main() -> Result<()> {
    unsafe {
        // Held until the process exits; a second copy (autostart plus a manual start) quits here.
        let _single_instance = CreateMutexW(None, true, w!("Local\\OnScreenLyrics"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let settings = lyrics_core::load();
        let mon = monitor_rect(&settings.monitor);
        let rect = settings.window_rect((mon.right - mon.left) as u32, (mon.bottom - mon.top) as u32);
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: w!("OnScreenLyrics"), ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
            w!("OnScreenLyrics"),
            w!("On Screen Lyrics"),
            WS_POPUP,
            mon.left + rect.x,
            mon.top + rect.y,
            rect.w as i32,
            rect.h as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        set_affinity(hwnd, settings.allow_capture);
        let gfx = Gfx::new(hwnd, &settings, rect.w, rect.h)?;
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui { gfx, hwnd, settings, rect, origin: (mon.left, mon.top), shown: false, lines: Vec::new(), capture: None, preview_until: None, paused: false, covered: false, credit: None, links: Vec::new(), update: None })
        });

        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), std::sync::atomic::Ordering::Relaxed);
        tray_icon_op(hwnd, NIM_ADD);
        if !lyrics_core::load().setup_done {
            open_settings(); // first run: start the setup wizard
        }

        UI.with(|u| {
            if let Some(ui) = u.borrow().as_ref() {
                media::set_follow(ui.settings.follow, &ui.settings.follow_app); // before the worker's first poll
                update::ENABLED.store(ui.settings.check_updates, std::sync::atomic::Ordering::Relaxed); // before the first check
                if ui.settings.hide_in_fullscreen {
                    SetTimer(Some(hwnd), TIMER_FULLSCREEN, 1000, None);
                }
            }
        });
        media::spawn(hwnd.0 as isize, WM_STATE);
        update::spawn(hwnd.0 as isize, WM_UPDATE);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn covers_only_when_the_window_spans_the_monitor() {
        let mon = r(0, 0, 1920, 1080);
        assert!(covers(r(0, 0, 1920, 1080), mon)); // fullscreen
        assert!(covers(r(-8, -8, 1928, 1088), mon)); // borderless with invisible borders
        assert!(!covers(r(-8, -8, 1928, 1040), mon)); // maximized: stops at the taskbar
        assert!(!covers(r(100, 100, 900, 700), mon)); // windowed
        // A fullscreen window on the neighbouring monitor does not cover this one.
        assert!(!covers(r(1920, 0, 3840, 1080), mon));
    }
}
