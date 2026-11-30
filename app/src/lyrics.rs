//! Lyrics lookup with an on-disk cache: LRCLIB first, then Spicy Lyrics. Blocking: call from a worker thread.
use crate::lrc::{self, Line};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Spicy Lyrics publishable key (`sl_pk_...`), set by build.rs from `SL_PK`. Public by design: it ships in the app.
/// Empty disables the source.
const SPICY_KEY: &str = env!("SL_PK");
/// Spicy Lyrics terms: stored responses must be refetched or dropped within 30 days. "No lyrics" uses the same age
/// so songs that get lyrics later are found again.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Cache file tags. `lrc::parse` ignores them because they are not timestamps.
const CREDIT_TAG: &str = "[osl-credit:";
const LINK_TAG: &str = "[osl-link:";

#[derive(Debug, Clone)]
pub struct Track {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_s: u32,
}

/// Lyrics plus the attribution a source requires to be shown with them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub lines: Vec<Line>,
    pub credit: Option<String>,
    /// (label, url) pairs for the people credited, opened from the tray menu.
    pub links: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Hit {
    #[serde(rename = "syncedLyrics")]
    synced_lyrics: Option<String>,
    duration: Option<f64>,
}

fn cache_file(t: &Track) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OnScreenLyrics").join("cache");
    std::fs::create_dir_all(&dir).ok()?;
    let name: String = format!("{} - {} - {}", t.artist, t.title, t.duration_s)
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' })
        .take(150)
        .collect();
    Some(dir.join(format!("{name}.lrc")))
}

/// Set after a 429 so the next lookups skip Spicy Lyrics until its `Retry-After` has passed.
static SPICY_BLOCKED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// `Ok(None)`: the service answered "not found". `Err`: network or server trouble, so the result must not be cached.
fn get<T: serde::de::DeserializeOwned>(url: &str, q: &[(&str, &str)], bearer: Option<&str>) -> Result<Option<T>, ()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .http_status_as_error(false)
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut req = agent.get(url).header("User-Agent", "OnScreenLyrics/0.1");
    if let Some(k) = bearer {
        req = req.header("Authorization", format!("Bearer {k}"));
    }
    for (k, v) in q {
        req = req.query(k, v);
    }
    let mut resp = match req.call() { Ok(r) => r, Err(e) => { eprintln!("request error {url}: {e}"); return Err(()) } };
    match resp.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        429 if bearer.is_some() => {
            let secs = resp.headers().get("Retry-After").and_then(|v| v.to_str().ok()?.parse().ok()).unwrap_or(60);
            *SPICY_BLOCKED_UNTIL.lock().unwrap() = Some(Instant::now() + Duration::from_secs(secs));
            return Err(());
        }
        _ => return Err(()),
    }
    match resp.body_mut().read_json() { Ok(v) => Ok(Some(v)), Err(e) => { eprintln!("json error {url}: {e}"); Err(()) } }
}

fn lrclib(t: &Track) -> Result<Option<String>, ()> {
    let dur = t.duration_s.to_string();
    let q = [("artist_name", t.artist.as_str()), ("track_name", t.title.as_str()), ("album_name", t.album.as_str()), ("duration", dur.as_str())];
    if let Some(s) = get::<Hit>("https://lrclib.net/api/get", &q, None)?.and_then(|h| h.synced_lyrics) {
        return Ok(Some(s));
    }
    // Fall back to search, preferring the closest duration.
    let hits = get::<Vec<Hit>>("https://lrclib.net/api/search", &[("track_name", t.title.as_str()), ("artist_name", t.artist.as_str())], None)?;
    Ok(hits
        .unwrap_or_default()
        .into_iter()
        .filter(|h| h.synced_lyrics.is_some() && h.duration.is_some_and(|d| (d - t.duration_s as f64).abs() <= 5.0))
        .min_by_key(|h| ((h.duration.unwrap_or(0.0) - t.duration_s as f64).abs() * 1000.0) as i64)
        .and_then(|h| h.synced_lyrics))
}

/// Searches Spicy Lyrics and returns the lyrics as LRC text with credit tags, or `None` when it has no synced lyrics.
fn spicy(t: &Track) -> Result<Option<String>, ()> {
    if SPICY_KEY.is_empty() {
        return Ok(None);
    }
    if SPICY_BLOCKED_UNTIL.lock().unwrap().is_some_and(|u| Instant::now() < u) {
        return Err(()); // rate limited: not a "no lyrics" answer, so nothing gets cached
    }
    let dur = t.duration_s.to_string();
    let q = [("title", t.title.as_str()), ("artist", t.artist.as_str()), ("album", t.album.as_str()), ("duration", dur.as_str()), ("limit", "1")];
    let q: Vec<_> = q.into_iter().filter(|(_, v)| !v.is_empty()).collect(); // an empty parameter is a 400
    let Some(search) = get::<Value>("https://api.spicylyrics.org/v1/tracks/search", &q, Some(SPICY_KEY))? else { return Ok(None) };
    // Only `exact` is safe to take automatically: another version of a song has different timings.
    let first = &search["Body"]["results"][0];
    let Some(id) = first["id"].as_str().filter(|_| first["tier"] == "exact") else { return Ok(None) };
    let Some(lyrics) = get::<Value>(&format!("https://api.spicylyrics.org/v1/lyrics/{id}"), &[], Some(SPICY_KEY))? else { return Ok(None) };
    Ok(spicy_to_lrc(&lyrics["Body"]))
}

fn lrc_stamp(secs: f64) -> String {
    let cs = (secs.max(0.0) * 100.0).round() as i64;
    format!("[{:02}:{:02}.{:02}]", cs / 6000, cs / 100 % 60, cs % 100)
}

/// Converts a Spicy Lyrics `Body` to LRC with credit tags. `Static` lyrics have no timings and give `None`.
fn spicy_to_lrc(b: &Value) -> Option<String> {
    let mut out = String::new();
    let source = b["source"].as_str().unwrap_or("unknown");
    let name = |c: &Value| c["username"].as_str().map(str::to_string);
    let (uploader, maker) = (name(&b["UploadAttribution"]["Uploader"]), name(&b["UploadAttribution"]["Maker"]));
    let credit = match (source, &uploader) {
        ("spicy_lyrics", Some(u)) => match &maker {
            Some(m) => format!("Lyrics from Spicy Lyrics, synced by {u}, made by {m}"),
            None => format!("Lyrics from Spicy Lyrics, synced by {u}"),
        },
        ("apple_music", _) => "Lyrics from Apple Music via Spicy Lyrics".to_string(),
        ("spotify", _) => "Lyrics from Spotify via Spicy Lyrics".to_string(),
        _ => "Lyrics via Spicy Lyrics".to_string(),
    };
    out.push_str(&format!("{CREDIT_TAG}{credit}]\n"));
    for (role, c) in [("Synced by", &b["UploadAttribution"]["Uploader"]), ("Made by", &b["UploadAttribution"]["Maker"])] {
        if let (Some(n), Some(url)) = (name(c), c["url"].as_str()) {
            out.push_str(&format!("{LINK_TAG}{role} {n}|{url}]\n"));
        }
    }
    let mut lines = 0;
    for l in b["Content"].as_array()? {
        let (start, text) = match b["Type"].as_str()? {
            "Line" => (l["StartTime"].as_f64()?, l["Text"].as_str()?.to_string()),
            "Syllable" => {
                let lead = &l["Lead"];
                let mut text = String::new();
                for s in lead["Syllables"].as_array()? {
                    text.push_str(s["Text"].as_str().unwrap_or(""));
                    if !s["IsPartOfWord"].as_bool().unwrap_or(false) {
                        text.push(' ');
                    }
                }
                let start = lead["StartTime"].as_f64().or_else(|| lead["Syllables"][0]["StartTime"].as_f64())?;
                (start, text.trim_end().to_string())
            }
            _ => return None,
        };
        out.push_str(&format!("{}{}\n", lrc_stamp(start), text.replace('\n', " ")));
        lines += 1;
    }
    (lines > 0).then_some(out)
}

/// Reads lines and credit tags from cached LRC text.
fn parse(src: &str) -> Found {
    let tag = |l: &str, t: &str| l.strip_prefix(t).and_then(|r| r.strip_suffix(']')).map(str::to_string);
    let credit = src.lines().find_map(|l| tag(l.trim(), CREDIT_TAG));
    let links = src
        .lines()
        .filter_map(|l| tag(l.trim(), LINK_TAG))
        .filter_map(|v| v.split_once('|').map(|(a, b)| (a.to_string(), b.to_string())))
        .collect();
    Found { lines: lrc::parse(src), credit, links }
}

/// Cached lookup. An empty cache file means no source had synced lyrics.
pub fn fetch(t: &Track) -> Found {
    let cache = cache_file(t);
    if let Some(p) = &cache {
        let fresh = std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|m| SystemTime::now().duration_since(m).unwrap_or_default() < MAX_AGE);
        if let Ok(s) = std::fs::read_to_string(p) {
            // LRCLIB lyrics never expire; Spicy Lyrics results and "no lyrics" do.
            if fresh || !(s.is_empty() || s.contains(CREDIT_TAG)) {
                return parse(&s);
            }
        }
    }
    let text = match lrclib(t) {
        Ok(Some(s)) => Ok(s),
        Ok(None) => spicy(t).map(Option::unwrap_or_default),
        Err(()) => Err(()),
    };
    let Ok(text) = text else { return Found::default() }; // temporary failure: retry next time the song plays
    if let Some(p) = cache {
        let _ = std::fs::write(p, &text);
    }
    parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spicy_syllable_lyrics_become_lrc_with_credit() {
        let body = serde_json::json!({
            "source": "spicy_lyrics", "Type": "Syllable",
            "UploadAttribution": { "Uploader": { "id": "1", "username": "ann", "url": "https://spicylyrics.org/uid/1" } },
            "Content": [
                { "Type": "Vocal", "Lead": { "StartTime": 1.5, "Syllables": [
                    { "Text": "Hel", "IsPartOfWord": true }, { "Text": "lo", "IsPartOfWord": false }, { "Text": "world" } ] } },
                { "Type": "Vocal", "Lead": { "Syllables": [ { "Text": "again", "StartTime": 65.25 } ] } }
            ]
        });
        let f = parse(&spicy_to_lrc(&body).unwrap());
        let got: Vec<(i64, &str)> = f.lines.iter().map(|l| (l.t_ms, l.text.as_str())).collect();
        assert_eq!(got, vec![(1500, "Hello world"), (65250, "again")]);
        assert_eq!(f.credit.as_deref(), Some("Lyrics from Spicy Lyrics, synced by ann"));
        assert_eq!(f.links, vec![("Synced by ann".to_string(), "https://spicylyrics.org/uid/1".to_string())]);
    }

    #[test]
    fn spicy_line_and_static_lyrics() {
        let line = serde_json::json!({ "source": "apple_music", "Type": "Line", "Content": [ { "Text": "a line", "StartTime": 2.0 } ] });
        let f = parse(&spicy_to_lrc(&line).unwrap());
        assert_eq!((f.lines[0].t_ms, f.lines[0].text.as_str()), (2000, "a line"));
        assert_eq!(f.credit.as_deref(), Some("Lyrics from Apple Music via Spicy Lyrics"));
        let stat = serde_json::json!({ "source": "spotify", "Type": "Static", "Lines": [ { "Text": "x" } ] });
        assert_eq!(spicy_to_lrc(&stat), None);
    }

    #[test]
    fn plain_lrc_has_no_credit() {
        let f = parse("[00:01.00]hi");
        assert_eq!((f.credit, f.links.len(), f.lines.len()), (None, 0, 1));
    }
}
