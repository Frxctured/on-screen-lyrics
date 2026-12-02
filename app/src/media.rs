//! Now-playing via Windows SMTC (System Media Transport Controls), plus lyric loading per track.
use crate::lyrics::{self, Track};
use lyrics_core::Follow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Foundation::TypedEventHandler;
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
    /// The track `key` was made from; `None` when nothing is playing. Used by `retry`.
    pub track: Option<Track>,
}

impl Shared {
    pub fn pos_ms(&self) -> i64 {
        self.base_pos_ms + match (self.playing, self.base_at) { (true, Some(t)) => t.elapsed().as_millis() as i64, _ => 0 }
    }
}

pub static SHARED: Mutex<Shared> =
    Mutex::new(Shared { key: String::new(), pending: String::new(), playing: false, base_pos_ms: 0, base_at: None, lyrics: Lyrics::None, track: None });

/// Seconds between the Windows FILETIME epoch (1601) and the Unix epoch, in 100 ns ticks.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

fn post(hwnd: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0));
    }
}

/// Set by the `SessionsChanged` handler: the worker must re-subscribe the per-session events.
static RESUB: AtomicBool = AtomicBool::new(true);

/// True while a new key waits for a second poll to agree (see `set_state`).
fn settling() -> bool {
    let s = SHARED.lock().unwrap();
    s.pending != s.key
}

type Subs = Vec<(GlobalSystemMediaTransportControlsSession, [i64; 3])>;

fn unsubscribe(subs: &mut Subs) {
    for (s, t) in subs.drain(..) {
        let _ = s.RemoveMediaPropertiesChanged(t[0]);
        let _ = s.RemovePlaybackInfoChanged(t[1]);
        let _ = s.RemoveTimelinePropertiesChanged(t[2]);
    }
}

fn subscribe(mgr: &GlobalSystemMediaTransportControlsSessionManager, tx: &Sender<()>) -> Subs {
    let mut subs = Subs::new();
    for s in mgr.GetSessions().into_iter().flatten() {
        // Handlers run on WinRT threadpool threads, so they only wake the worker.
        let (a, b, c) = (tx.clone(), tx.clone(), tx.clone());
        let t = (|| {
            Ok::<_, windows::core::Error>([
                s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = a.send(()); Ok(()) }))?,
                s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| { let _ = b.send(()); Ok(()) }))?,
                s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| { let _ = c.send(()); Ok(()) }))?,
            ])
        })();
        if let Ok(t) = t {
            subs.push((s, t));
        }
    }
    subs
}

/// Starts the worker thread. `msg` is posted to `hwnd` whenever track, play state or lyrics change.
pub fn spawn(hwnd: isize, msg: u32) {
    std::thread::spawn(move || unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let Ok(mgr) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().and_then(|o| o.join()) else {
            return;
        };
        let (tx, rx) = channel::<()>();
        let _ = WAKE.set(tx.clone());
        let (t1, t2) = (tx.clone(), tx.clone());
        let _ = mgr.SessionsChanged(&TypedEventHandler::new(move |_, _| { RESUB.store(true, Ordering::SeqCst); let _ = t1.send(()); Ok(()) }));
        let _ = mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| { let _ = t2.send(()); Ok(()) }));
        let mut subs = Subs::new();
        loop {
            if RESUB.swap(false, Ordering::SeqCst) {
                unsubscribe(&mut subs);
                subs = subscribe(&mgr, &tx);
            }
            let _ = poll(&mgr, hwnd, msg);
            // shortcut: 2 s fallback poll covers players without timeline events on seek; raise it once Spotify and browsers are confirmed to send them.
            let wait = if settling() { Duration::from_millis(500) } else { Duration::from_secs(2) };
            if let Err(RecvTimeoutError::Disconnected) = rx.recv_timeout(wait) {
                return;
            }
            while rx.try_recv().is_ok() {}
        }
    });
}

/// Picks the session to follow. `sessions` is (AUMID, is playing); `current` is the index Windows calls current.
fn choose(sessions: &[(String, bool)], current: Option<usize>, follow: Follow, app: &str) -> Option<usize> {
    let matching = || sessions.iter().position(|(id, _)| id.eq_ignore_ascii_case(app));
    let auto = || current.filter(|&i| sessions[i].1).or_else(|| sessions.iter().position(|s| s.1)).or(current);
    match follow {
        Follow::Current => current,
        Follow::Auto => auto(),
        Follow::Prefer => matching().filter(|&i| sessions[i].1).or_else(auto),
        Follow::Only => matching(),
    }
}

/// Follow mode and player from the settings, read by the worker on every poll.
static FOLLOW: Mutex<(Follow, String)> = Mutex::new((Follow::Auto, String::new()));
/// Wakes the worker; set once by `spawn`.
static WAKE: OnceLock<Sender<()>> = OnceLock::new();

/// Called from `apply_settings` with every settings change; wakes the worker only when the choice differs.
pub fn set_follow(follow: Follow, app: &str) {
    let mut f = FOLLOW.lock().unwrap();
    if f.0 == follow && f.1 == app {
        return;
    }
    *f = (follow, app.to_string());
    drop(f);
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(());
    }
}

/// Forgets the cached lyrics of the current track and looks them up again: clearing `key` makes the next poll see a new track.
pub fn retry() {
    let mut s = SHARED.lock().unwrap();
    let Some(t) = s.track.clone() else { return };
    lyrics::forget(&t);
    s.key.clear();
    s.pending.clear();
    drop(s);
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(());
    }
}

fn poll(mgr: &GlobalSystemMediaTransportControlsSessionManager, hwnd: isize, msg: u32) -> windows::core::Result<()> {
    let sessions: Vec<_> = mgr.GetSessions()?.into_iter().collect();
    let info: Vec<(String, bool)> = sessions
        .iter()
        .map(|s| {
            let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
            let playing = s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).is_ok_and(|st| st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
            (id, playing)
        })
        .collect();
    // COM identity first; the app id is a fallback in case the manager hands out a different wrapper for the same session.
    let current = mgr.GetCurrentSession().ok().and_then(|c| {
        let id = c.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
        sessions.iter().position(|s| *s == c).or_else(|| info.iter().position(|(i, _)| !id.is_empty() && *i == id))
    });
    let (follow, app) = FOLLOW.lock().unwrap().clone();
    let Some(i) = choose(&info, current, follow, &app) else {
        return set_state(hwnd, msg, String::new(), false, 0, None);
    };
    let (session, playing) = (&sessions[i], info[i].1);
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
    // shortcut: assumes the length catches up within one 500 ms re-poll, upgrade to a longer settle time if misses remain.
    if s.key != key && s.pending != key {
        s.pending = key;
        return Ok(());
    }
    s.pending = key.clone(); // a flip back to `key` must not leave a stale pending that keeps `settling()` true
    let changed = s.key != key || s.playing != playing;
    let new_track = s.key != key;
    s.playing = playing;
    s.base_pos_ms = pos;
    s.base_at = Some(Instant::now());
    if new_track {
        s.key = key.clone();
        s.track = track.clone();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, playing: bool) -> (String, bool) {
        (id.to_string(), playing)
    }

    #[test]
    fn choose_every_mode() {
        let spotify_paused = [s("Spotify.exe", false), s("MSEdge", true)];
        // Windows says Spotify is current, but YouTube is the one playing.
        assert_eq!(choose(&spotify_paused, Some(0), Follow::Current, ""), Some(0));
        assert_eq!(choose(&spotify_paused, Some(0), Follow::Auto, ""), Some(1));
        assert_eq!(choose(&spotify_paused, Some(0), Follow::Prefer, "spotify.exe"), Some(1)); // preferred app paused: like Auto
        assert_eq!(choose(&spotify_paused, Some(0), Follow::Only, "SPOTIFY.EXE"), Some(0)); // paused still counts
        let both = [s("Spotify.exe", true), s("MSEdge", true)];
        assert_eq!(choose(&both, Some(1), Follow::Auto, ""), Some(1)); // current plays: keep it
        assert_eq!(choose(&both, Some(1), Follow::Prefer, "Spotify.exe"), Some(0));
        assert_eq!(choose(&both, Some(1), Follow::Only, "Spotify.exe"), Some(0));
        let idle = [s("Spotify.exe", false), s("MSEdge", false)];
        assert_eq!(choose(&idle, Some(1), Follow::Auto, ""), Some(1)); // nothing plays: current
        assert_eq!(choose(&idle, None, Follow::Auto, ""), None);
        assert_eq!(choose(&idle, Some(1), Follow::Only, "Tidal"), None); // app not running
        assert_eq!(choose(&idle, Some(1), Follow::Only, ""), None);
        assert_eq!(choose(&[], None, Follow::Current, ""), None);
    }
}
