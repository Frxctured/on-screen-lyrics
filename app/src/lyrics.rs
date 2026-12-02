//! Lyrics lookup with an on-disk cache: Spicy Lyrics word-synced lyrics first, then LRCLIB. Blocking: call from a worker thread.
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
/// LRCLIB lyrics are cached after Spicy Lyrics had none; Spicy is asked again after this in case it has them by then.
const LRCLIB_RETRY: Duration = Duration::from_secs(7 * 24 * 3600);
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
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OnScreenLyrics");
    // `cache` held line-only lyrics from before Spicy came first; LRCLIB entries there never expire, so they would
    // keep songs from ever getting word timings.
    static DROP_OLD: std::sync::Once = std::sync::Once::new();
    DROP_OLD.call_once(|| {
        let _ = std::fs::remove_dir_all(base.join("cache"));
    });
    let dir = base.join("cache2");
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
pub(crate) fn get<T: serde::de::DeserializeOwned>(url: &str, q: &[(&str, &str)], bearer: Option<&str>) -> Result<Option<T>, ()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .http_status_as_error(false)
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut req = agent.get(url).header("User-Agent", concat!("OnScreenLyrics/", env!("CARGO_PKG_VERSION")));
    if let Some(k) = bearer {
        req = req.header("Authorization", format!("Bearer {k}"));
    }
    for (k, v) in q {
        req = req.query(k, v);
    }
    let mut resp = match req.call() { Ok(r) => r, Err(e) => { eprintln!("request error {url}: {e}"); crate::dlog(&format!("GET {url} failed: {e}")); return Err(()) } };
    let status = resp.status().as_u16();
    crate::dlog(&format!("GET {url} -> {status}")); // never the query or the key
    match status {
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
    let got = get::<Hit>("https://lrclib.net/api/get", &q, None)?;
    crate::dlog(&format!("lrclib get: {}", match &got { None => "not found", Some(h) if h.synced_lyrics.is_some() => "synced lyrics", Some(_) => "found, no synced lyrics" }));
    if let Some(s) = got.and_then(|h| h.synced_lyrics) {
        return Ok(Some(s));
    }
    // Fall back to search, preferring the closest duration.
    let hits = get::<Vec<Hit>>("https://lrclib.net/api/search", &[("track_name", t.title.as_str()), ("artist_name", t.artist.as_str())], None)?.unwrap_or_default();
    let n = hits.len();
    let best = hits
        .into_iter()
        .filter(|h| h.synced_lyrics.is_some() && h.duration.is_some_and(|d| (d - t.duration_s as f64).abs() <= 5.0))
        .min_by_key(|h| ((h.duration.unwrap_or(0.0) - t.duration_s as f64).abs() * 1000.0) as i64)
        .and_then(|h| h.synced_lyrics);
    crate::dlog(&format!("lrclib search: {n} hits, synced match within 5 s: {}", best.is_some()));
    Ok(best)
}

/// Searches Spicy Lyrics and returns the lyrics as LRC text with credit tags plus whether they have word timings, or
/// `None` when it has no synced lyrics.
fn spicy(t: &Track) -> Result<Option<(String, bool)>, ()> {
    if SPICY_KEY.is_empty() {
        return Ok(None);
    }
    if SPICY_BLOCKED_UNTIL.lock().unwrap().is_some_and(|u| Instant::now() < u) {
        crate::dlog("spicy: rate limited, skipped");
        return Err(()); // rate limited: not a "no lyrics" answer, so nothing gets cached
    }
    let dur = t.duration_s.to_string();
    let q = [("title", t.title.as_str()), ("artist", t.artist.as_str()), ("album", t.album.as_str()), ("duration", dur.as_str()), ("limit", "1")];
    let q: Vec<_> = q.into_iter().filter(|(_, v)| !v.is_empty()).collect(); // an empty parameter is a 400
    crate::dlog(&format!("spicy search: {q:?}"));
    let Some(search) = get::<Value>("https://api.spicylyrics.org/v1/tracks/search", &q, Some(SPICY_KEY))? else { return Ok(None) };
    // Only `exact` is safe to take automatically: another version of a song has different timings.
    let first = &search["Body"]["results"][0];
    crate::dlog(&if first.is_null() { "spicy top result: no results".to_string() } else { format!("spicy top result: {}", first.to_string().chars().take(300).collect::<String>()) });
    let Some(id) = first["id"].as_str().filter(|_| first["tier"] == "exact") else { return Ok(None) };
    let Some(lyrics) = get::<Value>(&format!("https://api.spicylyrics.org/v1/lyrics/{id}"), &[], Some(SPICY_KEY))? else { return Ok(None) };
    let r = spicy_to_lrc(&lyrics["Body"]);
    crate::dlog(match &r { Some((_, true)) => "spicy lyrics: word timing", Some((_, false)) => "spicy lyrics: line timing", None => "spicy lyrics: none usable (static or empty)" });
    Ok(r)
}

fn stamp_body(secs: f64) -> String {
    let cs = (secs.max(0.0) * 100.0).round() as i64;
    format!("{:02}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

fn lrc_stamp(secs: f64) -> String {
    format!("[{}]", stamp_body(secs))
}

/// Spicy syllables as enhanced-LRC text (`<t>seg<t>seg<t>`, see `lrc::parse`). A pause of 10 ms or more between two
/// syllables gets its own end stamp so held notes keep their length. Syllables without times give plain text.
fn syllable_text(syls: &[&Value]) -> String {
    let seg = |s: &Value| {
        let mut t = s["Text"].as_str().unwrap_or("").replace(['\n', '<', '>'], " ");
        if !s["IsPartOfWord"].as_bool().unwrap_or(false) {
            t.push(' ');
        }
        t
    };
    if syls.iter().any(|s| s["StartTime"].as_f64().is_none()) {
        return syls.iter().map(|s| seg(s)).collect::<String>().trim_end().to_string();
    }
    let mut out = String::new();
    for (i, s) in syls.iter().enumerate() {
        let start = s["StartTime"].as_f64().unwrap_or(0.0);
        let next = syls.get(i + 1).and_then(|n| n["StartTime"].as_f64());
        let end = s["EndTime"].as_f64().or(next).unwrap_or(start);
        let text = seg(s);
        out.push_str(&format!("<{}>{}", stamp_body(start), if next.is_none() { text.trim_end() } else { &text }));
        if next.is_none_or(|n| n - end >= 0.01) {
            out.push_str(&format!("<{}>", stamp_body(end)));
        }
    }
    out
}

/// Converts a Spicy Lyrics `Body` to LRC with credit tags, and whether it has word timings. `Static` lyrics have no
/// timings and give `None`.
fn spicy_to_lrc(b: &Value) -> Option<(String, bool)> {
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
    let word = b["Type"] == "Syllable";
    let mut lines = 0;
    for l in b["Content"].as_array()? {
        let (start, text, bg) = match b["Type"].as_str()? {
            "Line" => (l["StartTime"].as_f64()?, l["Text"].as_str()?.replace('\n', " "), String::new()),
            "Syllable" => {
                let lead = &l["Lead"];
                let syls: Vec<&Value> = lead["Syllables"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
                let bg: Vec<&Value> = l["Background"].as_array().into_iter().flatten().flat_map(|v| v["Syllables"].as_array().into_iter().flatten()).collect();
                let start = lead["StartTime"].as_f64().or_else(|| syls.first().or(bg.first()).and_then(|s| s["StartTime"].as_f64()))?;
                (start, syllable_text(&syls), if bg.is_empty() { String::new() } else { syllable_text(&bg) })
            }
            _ => return None,
        };
        let side = if l["OppositeAligned"].as_bool().unwrap_or(false) { lrc::SECOND_TAG } else { "" };
        out.push_str(&format!("{}{side}{text}\n", lrc_stamp(start)));
        if !bg.is_empty() {
            out.push_str(&format!("{}{bg}\n", lrc::BG_TAG));
        }
        lines += 1;
    }
    (lines > 0).then_some((out, word))
}

/// Chooses what to show and whether to cache it: Spicy word-synced lyrics, else LRCLIB, else Spicy line lyrics.
/// `None` is a temporary failure. A Spicy failure is never cached, so the next play tries Spicy again.
fn pick(spicy: Result<Option<(String, bool)>, ()>, lrclib: impl FnOnce() -> Result<Option<String>, ()>) -> Option<(String, bool)> {
    match spicy {
        Ok(Some((s, true))) => Some((s, true)),
        Ok(Some((s, false))) => Some((lrclib().ok().flatten().unwrap_or(s), true)),
        Ok(None) => lrclib().ok().map(|c| (c.unwrap_or_default(), true)),
        Err(()) => lrclib().ok().flatten().map(|c| (c, false)),
    }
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

/// Whether a cache entry is due for a new lookup, and whether it may still be shown when that lookup fails.
/// Spicy Lyrics results and "no lyrics" expire (Spicy terms) and are never shown stale. LRCLIB lyrics may be kept for
/// good, but Spicy is asked again now and then while it is enabled.
fn cache_state(s: &str, age: Option<Duration>, spicy_on: bool) -> (bool, bool) {
    let lrclib = !(s.is_empty() || s.contains(CREDIT_TAG));
    let max = if !lrclib { MAX_AGE } else if spicy_on { LRCLIB_RETRY } else { Duration::MAX };
    (age.is_none_or(|a| a >= max), lrclib)
}

/// Where cached or picked LRC text came from, for the debug log.
fn source(s: &str) -> &'static str {
    if s.is_empty() { "no lyrics" } else if s.contains(CREDIT_TAG) { "spicy" } else { "lrclib" }
}

/// Deletes the cached result for a track so the next `fetch` looks it up again.
pub(crate) fn forget(t: &Track) {
    if let Some(p) = cache_file(t) {
        let _ = std::fs::remove_file(p);
    }
}

/// Cached lookup. An empty cache file means no source had synced lyrics.
pub fn fetch(t: &Track) -> Found {
    crate::dlog(&format!("lookup: {t:?}"));
    let cache = cache_file(t);
    let mut stale = None;
    if let Some(p) = &cache {
        let age = std::fs::metadata(p).and_then(|m| m.modified()).ok().map(|m| SystemTime::now().duration_since(m).unwrap_or_default());
        if let Ok(s) = std::fs::read_to_string(p) {
            match cache_state(&s, age, !SPICY_KEY.is_empty()) {
                (false, _) => {
                    crate::dlog(&format!("cache hit: {}", source(&s)));
                    return parse(&s);
                }
                (true, true) => stale = Some(s),
                (true, false) => {}
            }
        }
    }
    // Temporary failure: show the old LRCLIB lyrics if there are any, and retry next time the song plays.
    let Some((text, keep)) = pick(spicy(t), || lrclib(t)) else {
        crate::dlog("pick: temporary failure, not cached");
        return stale.map(|s| parse(&s)).unwrap_or_default();
    };
    crate::dlog(&format!("pick: {}, {}", source(&text), if keep && cache.is_some() { "cached" } else { "not cached" }));
    if let (Some(p), true) = (cache, keep) {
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
                    { "Text": "Hel", "IsPartOfWord": true, "StartTime": 1.5, "EndTime": 1.8 },
                    { "Text": "lo", "IsPartOfWord": false, "StartTime": 1.8, "EndTime": 2.0 },
                    { "Text": "world", "StartTime": 2.5, "EndTime": 3.0 } ] } },
                { "Type": "Vocal", "Lead": { "Syllables": [ { "Text": "again", "StartTime": 65.25, "EndTime": 66.0 } ] } }
            ]
        });
        let (text, word) = spicy_to_lrc(&body).unwrap();
        assert!(word);
        let f = parse(&text);
        let got: Vec<(i64, &str)> = f.lines.iter().map(|l| (l.t_ms, l.text.as_str())).collect();
        assert_eq!(got, vec![(1500, "Hello world"), (65250, "again")]);
        let syls: Vec<(i64, i64, &str)> = f.lines[0].syls.iter().map(|s| (s.start_ms, s.end_ms, s.text.as_str())).collect();
        assert_eq!(syls, vec![(1500, 1800, "Hel"), (1800, 2000, "lo "), (2500, 3000, "world")]);
        assert_eq!(f.credit.as_deref(), Some("Lyrics from Spicy Lyrics, synced by ann"));
        assert_eq!(f.links, vec![("Synced by ann".to_string(), "https://spicylyrics.org/uid/1".to_string())]);
    }

    #[test]
    fn spicy_line_and_static_lyrics() {
        let line = serde_json::json!({ "source": "apple_music", "Type": "Line", "Content": [ { "Text": "a line", "StartTime": 2.0 } ] });
        let f = parse(&spicy_to_lrc(&line).unwrap().0);
        assert_eq!((f.lines[0].t_ms, f.lines[0].text.as_str()), (2000, "a line"));
        assert_eq!(f.credit.as_deref(), Some("Lyrics from Apple Music via Spicy Lyrics"));
        let stat = serde_json::json!({ "source": "spotify", "Type": "Static", "Lines": [ { "Text": "x" } ] });
        assert_eq!(spicy_to_lrc(&stat), None);
    }

    #[test]
    fn spicy_duet_and_background() {
        let body = serde_json::json!({
            "source": "spicy_lyrics", "Type": "Syllable",
            "Content": [ { "Type": "Vocal", "OppositeAligned": true,
                "Lead": { "Syllables": [], "StartTime": 3.573, "EndTime": 6.092 },
                "Background": [ { "Syllables": [
                    { "Text": "Ooh,", "IsPartOfWord": false, "StartTime": 3.573, "EndTime": 4.754 },
                    { "Text": "ooh", "IsPartOfWord": false, "StartTime": 4.754, "EndTime": 6.092 } ], "StartTime": 3.573, "EndTime": 6.092 } ] } ]
        });
        let f = parse(&spicy_to_lrc(&body).unwrap().0);
        assert_eq!(f.lines.len(), 1);
        let l = &f.lines[0];
        assert!(l.second);
        assert_eq!((l.t_ms, l.text.as_str(), l.bg_text().as_str()), (3570, "", "Ooh, ooh"));
        assert_eq!(l.bg.iter().map(|s| s.end_ms).collect::<Vec<_>>(), vec![4750, 6090]);
    }

    #[test]
    fn spicy_line_type_reads_side() {
        let line = serde_json::json!({ "Type": "Line", "Content": [ { "Text": "hi", "StartTime": 1.0, "OppositeAligned": true } ] });
        let (text, word) = spicy_to_lrc(&line).unwrap();
        assert!(!word);
        assert!(parse(&text).lines[0].second);
    }

    #[test]
    fn pick_table() {
        let word = || Ok(Some(("W".to_string(), true)));
        let line = || Ok(Some(("L".to_string(), false)));
        let lrc = || Ok(Some("C".to_string()));
        let none = || Ok(None);
        let err = || Err(());
        let r = |s: &str, c: bool| Some((s.to_string(), c));
        assert_eq!(pick(word(), || panic!("LRCLIB must not be asked")), r("W", true));
        assert_eq!(pick(line(), lrc), r("C", true));
        assert_eq!(pick(line(), none), r("L", true));
        assert_eq!(pick(line(), err), r("L", true));
        assert_eq!(pick(Ok(None), lrc), r("C", true));
        assert_eq!(pick(Ok(None), none), r("", true));
        assert_eq!(pick(Ok(None), err), None);
        assert_eq!(pick(Err(()), lrc), r("C", false));
        assert_eq!(pick(Err(()), none), None);
        assert_eq!(pick(Err(()), err), None);
    }

    #[test]
    fn cache_expiry() {
        let day = |d: u64| Some(Duration::from_secs(d * 24 * 3600));
        let spicy = format!("{CREDIT_TAG}x]\n[00:01.00]a");
        let lrclib = "[00:01.00]a";
        assert_eq!(cache_state(lrclib, day(6), true), (false, true));
        assert_eq!(cache_state(lrclib, day(8), true), (true, true)); // ask Spicy again, keep LRCLIB as fallback
        assert_eq!(cache_state(lrclib, day(9999), false), (false, true)); // no Spicy key: nothing new to find
        assert_eq!(cache_state(&spicy, day(29), true), (false, false));
        assert_eq!(cache_state(&spicy, day(31), true), (true, false)); // never shown stale
        assert_eq!(cache_state("", day(31), true), (true, false));
        assert_eq!(cache_state(lrclib, None, true), (true, true));
    }

    #[test]
    fn plain_lrc_has_no_credit() {
        let f = parse("[00:01.00]hi");
        assert_eq!((f.credit, f.links.len(), f.lines.len()), (None, 0, 1));
    }
}
