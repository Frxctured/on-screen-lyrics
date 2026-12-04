//! Now playing from Windows SMTC (System Media Transport Controls).
use super::{FOLLOW, WAKE, choose, set_state, settling};
use crate::lyrics::Track;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

/// Seconds between the Windows FILETIME epoch (1601) and the Unix epoch, in 100 ns ticks.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

/// Set by the `SessionsChanged` handler: the worker must re-subscribe the per-session events.
static RESUB: AtomicBool = AtomicBool::new(true);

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

pub fn spawn() {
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
            let _ = poll(&mgr);
            // shortcut: 2 s fallback poll covers players without timeline events on seek; raise it once Spotify and browsers are confirmed to send them.
            let wait = if settling() { Duration::from_millis(500) } else { Duration::from_secs(2) };
            if let Err(RecvTimeoutError::Disconnected) = rx.recv_timeout(wait) {
                return;
            }
            while rx.try_recv().is_ok() {}
        }
    });
}

fn poll(mgr: &GlobalSystemMediaTransportControlsSessionManager) -> windows::core::Result<()> {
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
        set_state(String::new(), false, 0, None);
        return Ok(());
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
    set_state(key, playing, pos, Some(track));
    Ok(())
}
