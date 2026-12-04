//! Now playing, shared by the platform backends (Windows SMTC, Linux MPRIS), plus lyric loading per track.
//! A backend polls its sessions, picks one with `choose` and reports it through `set_state`.
use crate::lyrics::{self, Track};
use lyrics_core::Follow;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

#[cfg(target_os = "linux")]
mod mpris;
#[cfg(windows)]
mod smtc;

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

/// True while a new key waits for a second poll to agree (see `set_state`).
fn settling() -> bool {
    let s = SHARED.lock().unwrap();
    s.pending != s.key
}

/// Called whenever track, play state or lyrics change; set once by `spawn`. Runs on a background thread.
static NOTIFY: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

fn notify() {
    if let Some(f) = NOTIFY.get() {
        f();
    }
}

/// Starts the now-playing worker thread. `notify` runs whenever track, play state or lyrics change.
pub fn spawn(notify: impl Fn() + Send + Sync + 'static) {
    let _ = NOTIFY.set(Box::new(notify));
    #[cfg(windows)]
    smtc::spawn();
    #[cfg(target_os = "linux")]
    mpris::spawn();
}

/// Picks the session to follow. `sessions` is (player id, is playing); `current` is the index the system calls
/// current (Windows only; Linux has no such notion and passes the most recently active player).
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

fn set_state(key: String, playing: bool, pos: i64, track: Option<Track>) {
    let mut s = SHARED.lock().unwrap();
    // Players publish the new title before the new length, so the first key after a track change can carry the
    // previous song's length. Fetching with it misses on LRCLIB and caches a false "no lyrics".
    // shortcut: assumes the length catches up within one 500 ms re-poll, upgrade to a longer settle time if misses remain.
    if s.key != key && s.pending != key {
        s.pending = key;
        return;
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
                    notify();
                }
            });
        }
    }
    if changed && std::env::var_os("LY_DEBUG").is_some() {
        use std::io::Write;
        if let Some(dir) = lyrics_core::data_dir() {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("state.log")) {
                let _ = writeln!(f, "key={:?} playing={} pos_ms={}", s.key, s.playing, pos);
            }
        }
    }
    drop(s);
    if changed {
        notify();
    }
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
