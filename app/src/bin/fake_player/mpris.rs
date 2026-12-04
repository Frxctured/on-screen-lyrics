//! A fake MPRIS player on the session bus (`org.mpris.MediaPlayer2.fake_player`), always playing.
use std::collections::HashMap;
use std::time::Instant;
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

struct Root;

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> &str {
        "Fake Player"
    }
}

struct Player {
    meta: HashMap<String, OwnedValue>,
    start: Instant,
    pos_s: i64,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        "Playing"
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        self.meta.iter().map(|(k, v)| (k.clone(), v.try_clone().expect("plain value"))).collect()
    }
    /// Microseconds, like real players.
    #[zbus(property)]
    fn position(&self) -> i64 {
        self.pos_s * 1_000_000 + self.start.elapsed().as_micros() as i64
    }
}

pub fn run(artist: String, title: String, album: String, dur: i64, pos: i64) -> zbus::Result<()> {
    let v = |x: Value| OwnedValue::try_from(x).expect("plain value");
    let meta = HashMap::from([
        ("mpris:trackid".to_string(), v(ObjectPath::try_from("/org/mpris/MediaPlayer2/track/1")?.into())),
        ("mpris:length".to_string(), v((dur * 1_000_000).into())),
        ("xesam:title".to_string(), v(title.into())),
        ("xesam:album".to_string(), v(album.into())),
        ("xesam:artist".to_string(), v(vec![artist].into())),
    ]);
    let _conn = zbus::blocking::connection::Builder::session()?
        .name("org.mpris.MediaPlayer2.fake_player")?
        .serve_at("/org/mpris/MediaPlayer2", Root)?
        .serve_at("/org/mpris/MediaPlayer2", Player { meta, start: Instant::now(), pos_s: pos })?
        .build()?;
    println!("fake MPRIS player playing, Ctrl+C to stop");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
