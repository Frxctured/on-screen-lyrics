//! Now playing from MPRIS: every `org.mpris.MediaPlayer2.*` name on the session bus is a player.
//! Players announce changes with PropertiesChanged and Seeked; those only wake the worker, which then polls (like
//! the SMTC backend), with the same 2 s fallback poll because Position is never sent in PropertiesChanged.
use super::{FOLLOW, WAKE, choose, set_state, settling};
use crate::lyrics::Track;
use lyrics_core::mpris_player_id as player_id;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::OwnedValue;
use zbus::MatchRule;
use zbus::message::Type as MessageType;

const PREFIX: &str = lyrics_core::MPRIS_PREFIX;
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";


/// Bus names of the players running now.
fn bus_names(conn: &Connection) -> Vec<String> {
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) else { return Vec::new() };
    let mut names: Vec<String> = dbus.list_names().unwrap_or_default().into_iter().map(|n| n.to_string()).filter(|n| n.starts_with(PREFIX)).collect();
    names.sort();
    names
}

/// The player that most recently started playing: Linux has no "current session", so this stands in for it.
static LAST_PLAYING: Mutex<String> = Mutex::new(String::new());

pub fn spawn() {
    std::thread::spawn(|| {
        let Ok(conn) = Connection::session() else {
            crate::log("no D-Bus session bus: now playing is unavailable");
            return;
        };
        let (tx, rx) = channel::<()>();
        let _ = WAKE.set(tx.clone());
        listen(&conn, tx);
        loop {
            let _ = poll(&conn);
            let wait = if settling() { Duration::from_millis(500) } else { Duration::from_secs(2) };
            if let Err(RecvTimeoutError::Disconnected) = rx.recv_timeout(wait) {
                return;
            }
            // Signals come in bursts (a track change sends several); one poll covers them all.
            std::thread::sleep(Duration::from_millis(30));
            while rx.try_recv().is_ok() {}
        }
    });
}

/// Wakes the worker on any player's property change or seek, and on players appearing or quitting.
fn listen(conn: &Connection, tx: Sender<()>) {
    let rules = [
        MatchRule::builder().msg_type(MessageType::Signal).interface("org.freedesktop.DBus.Properties").and_then(|b| b.member("PropertiesChanged")).and_then(|b| b.path(PATH)),
        MatchRule::builder().msg_type(MessageType::Signal).interface(PLAYER).and_then(|b| b.member("Seeked")).and_then(|b| b.path(PATH)),
        MatchRule::builder().msg_type(MessageType::Signal).interface("org.freedesktop.DBus").and_then(|b| b.member("NameOwnerChanged")).and_then(|b| b.arg0ns(PREFIX.trim_end_matches('.'))),
    ];
    for rule in rules.into_iter().flatten() {
        let rule = rule.build();
        let (conn, tx) = (conn.clone(), tx.clone());
        std::thread::spawn(move || {
            let Ok(it) = MessageIterator::for_match_rule(rule, &conn, Some(16)) else { return };
            for _ in it {
                if tx.send(()).is_err() {
                    return;
                }
            }
        });
    }
}

fn str_of(m: &HashMap<String, OwnedValue>, key: &str) -> String {
    m.get(key).and_then(|v| v.downcast_ref::<String>().ok()).unwrap_or_default()
}

/// Microseconds as ms; players send mpris:length as either a signed or an unsigned 64-bit integer.
fn us_to_ms(v: &OwnedValue) -> Option<i64> {
    v.downcast_ref::<i64>().ok().or_else(|| v.downcast_ref::<u64>().ok().map(|u| u as i64)).map(|us| us / 1000)
}

fn poll(conn: &Connection) -> zbus::Result<()> {
    let names = bus_names(conn);
    let mut proxies = Vec::new();
    let mut info: Vec<(String, bool)> = Vec::new();
    for n in &names {
        let Ok(p) = Proxy::new(conn, n.as_str(), PATH, PLAYER) else { continue };
        let playing = p.get_property::<String>("PlaybackStatus").is_ok_and(|s| s == "Playing");
        info.push((player_id(n), playing));
        proxies.push(p);
    }
    // The stand-in for Windows' current session: the last player seen playing, or the only one there is.
    let current = {
        let mut last = LAST_PLAYING.lock().unwrap();
        let keep = info.iter().position(|(id, playing)| *playing && *id == *last);
        if let Some(i) = keep.or_else(|| info.iter().position(|(_, playing)| *playing)) {
            *last = info[i].0.clone();
        }
        info.iter().position(|(id, _)| *id == *last).or(if info.is_empty() { None } else { Some(0) })
    };
    let (follow, app) = FOLLOW.lock().unwrap().clone();
    let Some(i) = choose(&info, current, follow, &app) else {
        set_state(String::new(), false, 0, None);
        return Ok(());
    };
    let (p, playing) = (&proxies[i], info[i].1);
    let meta: HashMap<String, OwnedValue> = p.get_property("Metadata").unwrap_or_default();
    // Some players (and paused browsers) do not answer Position; the lyrics then start from 0.
    let pos = p.get_property::<i64>("Position").map(|us| us / 1000).unwrap_or(0);
    let dur_ms = meta.get("mpris:length").and_then(us_to_ms).unwrap_or(0);
    let artist = match meta.get("xesam:artist").and_then(|v| v.try_clone().ok()).and_then(|v| Vec::<String>::try_from(v).ok()) {
        Some(a) => a.join(", "),
        None => str_of(&meta, "xesam:artist"),
    };
    let track = Track { artist, title: str_of(&meta, "xesam:title"), album: str_of(&meta, "xesam:album"), duration_s: ((dur_ms + 500) / 1000).max(0) as u32 };
    let key = format!("{}|{}|{}", track.artist, track.title, track.duration_s);
    set_state(key, playing, pos, Some(track));
    Ok(())
}
