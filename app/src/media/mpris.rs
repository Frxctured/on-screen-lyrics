//! Now playing from MPRIS: every `org.mpris.MediaPlayer2.*` name on the session bus is a player.
//! Players announce changes with PropertiesChanged and Seeked; those only wake the worker, which then polls (like
//! the SMTC backend), with the same 2 s fallback poll because Position is never sent in PropertiesChanged.
//! Seeked does carry an exact position, and it is kept: Firefox reports Position in whole seconds, and as 0 after
//! a seek until the next pause, but sends Seeked with the exact position on every seek, play and pause.
use super::{FOLLOW, WAKE, choose, set_state, settling};
use crate::lyrics::Track;
use lyrics_core::mpris_player_id as player_id;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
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

/// The last Seeked of each player, by its unique bus name (`:1.92`): (position ms, when it came).
static SEEKED: Mutex<Option<HashMap<String, (i64, Instant)>>> = Mutex::new(None);

/// When the followed track last changed: a Seeked from before then belongs to the previous track.
static TRACK_SINCE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Records a Seeked signal's position for its sender.
fn on_seeked(msg: &zbus::Message) {
    let (Some(sender), Ok(us)) = (msg.header().sender().map(|s| s.to_string()), msg.body().deserialize::<i64>()) else { return };
    SEEKED.lock().unwrap().get_or_insert_with(HashMap::new).insert(sender, (us / 1000, Instant::now()));
}

/// Position to follow: the last Seeked carried forward by the time since (`seek`: position, age), when it agrees
/// with `reported` (Position, which may be cut to whole seconds) or `reported` is 0, the value Firefox gives
/// after a seek. Otherwise `reported`, e.g. for a player that seeked without a signal.
fn best_pos(reported: i64, seek: Option<(i64, Duration)>, playing: bool) -> i64 {
    let Some((at, age)) = seek else { return reported };
    let est = at + if playing { age.as_millis() as i64 } else { 0 };
    // Whole seconds are cut, not rounded: the true position is up to 1 s past `reported`. 1.5 s either way covers
    // that and a poll's delay.
    if reported == 0 || (est - (reported + 500)).abs() <= 1500 { est } else { reported }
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
        let seeked = rule.member().is_some_and(|m| m.as_str() == "Seeked");
        let (conn, tx) = (conn.clone(), tx.clone());
        std::thread::spawn(move || {
            let Ok(it) = MessageIterator::for_match_rule(rule, &conn, Some(16)) else { return };
            for msg in it {
                if let (true, Ok(msg)) = (seeked, &msg) {
                    on_seeked(msg);
                }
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
    let mut kept: Vec<&str> = Vec::new();
    let mut info: Vec<(String, bool)> = Vec::new();
    for n in &names {
        let Ok(p) = Proxy::new(conn, n.as_str(), PATH, PLAYER) else { continue };
        let playing = p.get_property::<String>("PlaybackStatus").is_ok_and(|s| s == "Playing");
        info.push((player_id(n), playing));
        proxies.push(p);
        kept.push(n);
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
    let reported = p.get_property::<i64>("Position").map(|us| us / 1000).unwrap_or(0);
    let dur_ms = meta.get("mpris:length").and_then(us_to_ms).unwrap_or(0);
    let artist = match meta.get("xesam:artist").and_then(|v| v.try_clone().ok()).and_then(|v| Vec::<String>::try_from(v).ok()) {
        Some(a) => a.join(", "),
        None => str_of(&meta, "xesam:artist"),
    };
    let track = Track { artist, title: str_of(&meta, "xesam:title"), album: str_of(&meta, "xesam:album"), duration_s: ((dur_ms + 500) / 1000).max(0) as u32 };
    let key = format!("{}|{}|{}", track.artist, track.title, track.duration_s);
    let since = {
        let mut t = TRACK_SINCE.lock().unwrap();
        if t.as_ref().is_none_or(|(k, _)| *k != key) {
            *t = Some((key.clone(), Instant::now()));
        }
        t.as_ref().unwrap().1
    };
    let owner = zbus::blocking::fdo::DBusProxy::new(conn).ok().and_then(|d| d.get_name_owner(kept[i].try_into().ok()?).ok());
    let seek = owner.and_then(|o| SEEKED.lock().unwrap().as_ref()?.get(o.as_str()).copied());
    // A Seeked from just before the track changed is the new track's start (players send it with the new title).
    let seek = seek.filter(|(_, at)| *at + Duration::from_secs(1) >= since).map(|(ms, at)| (ms, at.elapsed()));
    set_state(key, playing, best_pos(reported, seek, playing), Some(track));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::best_pos;
    use std::time::Duration;

    #[test]
    fn seeked_position_wins_when_it_agrees() {
        let ms = Duration::from_millis;
        // Firefox: Position cut to whole seconds, Seeked exact.
        assert_eq!(best_pos(44_000, Some((44_407, ms(300))), true), 44_707);
        assert_eq!(best_pos(44_000, Some((44_407, ms(300))), false), 44_407); // paused: no time passes
        // Firefox after a seek: Position is 0 until the next pause.
        assert_eq!(best_pos(0, Some((51_151, ms(5000))), true), 56_151);
        // No Seeked yet, or one the player's own Position disagrees with (seeked without a signal): Position.
        assert_eq!(best_pos(12_345, None, true), 12_345);
        assert_eq!(best_pos(90_000, Some((51_151, ms(5000))), true), 90_000);
    }
}
