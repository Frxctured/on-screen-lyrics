//! Now-playing via Windows SMTC (System Media Transport Controls), plus lyric loading per track.
use crate::lyrics::{self, Track};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Media::Control::*;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub enum Lyrics {
    Loading,
    None,
    Found(Arc<lyrics::Found>),
}

pub struct Shared {
    pub key: String,
    /// A new key seen on one poll only; it becomes `key` when the next poll agrees.
    pending: String,
    pub playing: bool,
    base_pos_ms: i64,
    base_at: Option<Instant>,
    pub lyrics: Lyrics,
}

impl Shared {
    pub fn pos_ms(&self) -> i64 {
        self.base_pos_ms + match (self.playing, self.base_at) { (true, Some(t)) => t.elapsed().as_millis() as i64, _ => 0 }
    }
}

pub static SHARED: Mutex<Shared> =
    Mutex::new(Shared { key: String::new(), pending: String::new(), playing: false, base_pos_ms: 0, base_at: None, lyrics: Lyrics::None });

/// Seconds between the Windows FILETIME epoch (1601) and the Unix epoch, in 100 ns ticks.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

fn post(hwnd: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0));
    }
}

/// Starts the polling thread. `msg` is posted to `hwnd` whenever track, play state or lyrics change.
pub fn spawn(hwnd: isize, msg: u32) {
    std::thread::spawn(move || unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let Ok(mgr) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|o| o.join()) else {
            return;
        };
        loop {
            let _ = poll(&mgr, hwnd, msg);
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

fn poll(mgr: &GlobalSystemMediaTransportControlsSessionManager, hwnd: isize, msg: u32) -> windows::core::Result<()> {
    let Ok(session) = mgr.GetCurrentSession() else {
        return set_state(hwnd, msg, String::new(), false, 0, None);
    };
    let playing = session.GetPlaybackInfo()?.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let tl = session.GetTimelineProperties()?;
    let ms = |t: windows::Foundation::TimeSpan| t.Duration / 10_000;
    let dur_ms = ms(tl.EndTime()?) - ms(tl.StartTime()?);
    let now_ticks = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as i64 / 100 + EPOCH_DIFF_TICKS;
    let since_update = (now_ticks - tl.LastUpdatedTime()?.UniversalTime).max(0) / 10_000;
    let pos = ms(tl.Position()?) + if playing { since_update } else { 0 };
    let props = session.TryGetMediaPropertiesAsync()?.join()?;
    let (artist, title, album) = (props.Artist()?.to_string(), props.Title()?.to_string(), props.AlbumTitle()?.to_string());
    let track = Track { artist, title, album, duration_s: ((dur_ms + 500) / 1000).max(0) as u32 };
    let key = format!("{}|{}|{}", track.artist, track.title, track.duration_s);
    set_state(hwnd, msg, key, playing, pos, Some(track))
}

fn set_state(hwnd: isize, msg: u32, key: String, playing: bool, pos: i64, track: Option<Track>) -> windows::core::Result<()> {
    let mut s = SHARED.lock().unwrap();
    // Players publish the new title before the new length, so the first key after a track change can carry the
    // previous song's length. Fetching with it misses on LRCLIB and caches a false "no lyrics".
    // shortcut: assumes the length catches up within one 500 ms poll, upgrade to a longer settle time if misses remain.
    if s.key != key && s.pending != key {
        s.pending = key;
        return Ok(());
    }
    let changed = s.key != key || s.playing != playing;
    let new_track = s.key != key;
    s.playing = playing;
    s.base_pos_ms = pos;
    s.base_at = Some(Instant::now());
    if new_track {
        s.key = key.clone();
        s.lyrics = if track.as_ref().is_some_and(|t| t.duration_s > 0 && !t.title.is_empty()) { Lyrics::Loading } else { Lyrics::None };
        if let (Lyrics::Loading, Some(t)) = (&s.lyrics, track) {
            std::thread::spawn(move || {
                let found = lyrics::fetch(&t);
                let mut s = SHARED.lock().unwrap();
                if s.key == key {
                    s.lyrics = if found.lines.is_empty() { Lyrics::None } else { Lyrics::Found(Arc::new(found)) };
                    drop(s);
                    post(hwnd, msg);
                }
            });
        }
    }
    if changed && std::env::var_os("LY_DEBUG").is_some() {
        use std::io::Write;
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("OnScreenLyrics").join("state.log")) {
                let _ = writeln!(f, "key={:?} playing={} pos_ms={}", s.key, s.playing, pos);
            }
        }
    }
    drop(s);
    if changed {
        post(hwnd, msg);
    }
    Ok(())
}
