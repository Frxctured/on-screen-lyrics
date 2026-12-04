//! Lyrics lookup with an on-disk cache: word-synced lyrics from Unison and Spicy Lyrics (preferred one first), then LRCLIB. Blocking: call
//! from a worker thread.
use crate::lrc::{self, Line};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Spicy Lyrics publishable key (`sl_pk_...`), set by build.rs from `SL_PK`. Public by design: it ships in the app.
/// Empty disables the source.
const SPICY_KEY: &str = env!("SL_PK");

/// Mirrors `Settings::lyrics_source`: Spicy Lyrics is asked before Unison when set.
pub static PREFER_SPICY: AtomicBool = AtomicBool::new(false);

/// Sets the source asked first. True when it changed, so the current song can be looked up again.
pub fn set_prefer_spicy(spicy: bool) -> bool {
    PREFER_SPICY.swap(spicy, Ordering::Relaxed) != spicy
}

pub fn has_spicy_key() -> bool {
    !SPICY_KEY.is_empty()
}
/// Spicy Lyrics terms: stored responses must be refetched or dropped within 30 days. "No lyrics" uses the same age
/// so songs that get lyrics later are found again.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// LRCLIB lyrics are cached after Spicy Lyrics and Unison had no word timings; they are asked again after this in
/// case they have them by then.
const LRCLIB_RETRY: Duration = Duration::from_secs(7 * 24 * 3600);
/// Cache file tags. `lrc::parse` ignores them because they are not timestamps.
const CREDIT_TAG: &str = "[osl-credit:";
const LINK_TAG: &str = "[osl-link:";
/// Unison (Better Lyrics' community lyrics): free reads, no key. Its terms require crediting Unison and the submitter,
/// each linked.
const UNISON: &str = "https://unison.betterlyrics.org";
const UNISON_CREDIT: &str = "Lyrics from Unison";
const TTM: &str = "http://www.w3.org/ns/ttml#metadata";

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
    let dir = lyrics_core::cache_dir()?;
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
    // Unison asks clients to send their name and a link, so its operators can get in touch
    let ua = concat!("OnScreenLyrics/", env!("CARGO_PKG_VERSION"), " (+https://github.com/Frxctured/on-screen-lyrics)");
    let mut req = agent.get(url).header("User-Agent", ua);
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

/// Looks the track up on Unison: LRC text with credit tags plus whether it has word timings, or `None`.
fn unison(t: &Track) -> Result<Option<(String, bool)>, ()> {
    if t.title.is_empty() || t.artist.is_empty() {
        return Ok(None);
    }
    let dur = t.duration_s.to_string();
    let mut q = vec![("song", t.title.as_str()), ("artist", t.artist.as_str())];
    if t.duration_s > 0 {
        q.push(("duration", dur.as_str())); // Unison matches within 2 s, so another version is not taken
    }
    let Some(v) = get::<Value>(&format!("{UNISON}/lyrics"), &q, None)? else {
        crate::dlog("unison: not found");
        return Ok(None);
    };
    if v["success"] != true {
        return Err(()); // the docs say to check this before reading `data`
    }
    let r = unison_to_lrc(&v["data"]);
    crate::dlog(match &r { Some((_, true)) => "unison lyrics: word timing", Some((_, false)) => "unison lyrics: line timing", None => "unison lyrics: none usable (plain or empty)" });
    Ok(r)
}

/// Converts a Unison lyric (`format` ttml or lrc) to LRC with credit tags, and whether it has word timings.
fn unison_to_lrc(d: &Value) -> Option<(String, bool)> {
    let lyrics = d["lyrics"].as_str()?;
    let body = match d["format"].as_str()? {
        "ttml" => ttml_to_lrc(lyrics)?,
        // community text: drop lines that would pose as our credit or tray links
        "lrc" => lyrics.lines().filter(|l| !l.trim_start().starts_with("[osl-")).map(|l| format!("{l}\n")).collect(),
        _ => return None,
    };
    let lines = lrc::parse(&body);
    if lines.is_empty() {
        return None;
    }
    let word = lines.iter().any(|l| !l.syls.is_empty() || !l.bg.is_empty());
    let clean = |s: &str| s.replace(['\n', '\r', '|'], " "); // keeps the tag lines intact
    let id = |v: &Value| v.as_str().filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))).map(str::to_string);
    let name = d["submitter"]["displayName"].as_str().map(clean);
    let mut out = match &name {
        Some(n) => format!("{CREDIT_TAG}{UNISON_CREDIT}, synced by {n}]\n"),
        None => format!("{CREDIT_TAG}{UNISON_CREDIT}]\n"),
    };
    let song = id(&d["videoId"]).map_or(UNISON.to_string(), |v| format!("{UNISON}/song/{v}"));
    out.push_str(&format!("{LINK_TAG}Lyrics on Unison|{song}]\n"));
    if let (Some(n), Some(k)) = (&name, id(&d["submitter"]["keyId"])) {
        out.push_str(&format!("{LINK_TAG}Synced by {n}|{UNISON}/curator/{k}]\n"));
    }
    out.push_str(&body);
    Some((out, word))
}

/// TTML clock time (`h:m:s.f`, `m:s.f`, `s.f`) or offset (`1.5s`, `150ms`) in seconds.
fn ttml_time(s: &str) -> Option<f64> {
    let s = s.trim();
    let v = if let Some(ms) = s.strip_suffix("ms") {
        ms.parse::<f64>().ok()? / 1000.0
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse().ok()?
    } else {
        s.split(':').try_fold(0.0, |acc, p| Some(acc * 60.0 + p.parse::<f64>().ok()?))?
    };
    v.is_finite().then_some(v)
}

/// Timed `span`s under `parent` as Spicy-style syllables (for `syllable_text`); background (`x-bg`) spans go to `bg`.
/// Whitespace between spans ends a word. Spans with other roles (translation, romanization) are skipped.
fn ttml_spans(parent: roxmltree::Node, out: &mut Vec<Value>, mut bg: Option<&mut Vec<Value>>) {
    for n in parent.children() {
        if n.is_text() {
            if n.text().is_some_and(|t| t.chars().any(char::is_whitespace)) {
                if let Some(last) = out.last_mut() {
                    last["IsPartOfWord"] = false.into();
                }
            }
            continue;
        }
        if !n.is_element() || n.tag_name().name() != "span" {
            continue;
        }
        match n.attribute((TTM, "role")) {
            Some("x-bg") => {
                if let Some(b) = bg.as_deref_mut() {
                    ttml_spans(n, b, None);
                }
            }
            Some(_) => {}
            None => {
                let text: String = n.descendants().filter_map(|d| d.text().filter(|_| d.is_text())).collect();
                let (start, end) = (n.attribute("begin").and_then(ttml_time), n.attribute("end").and_then(ttml_time));
                out.push(serde_json::json!({ "Text": text.trim(), "IsPartOfWord": !text.ends_with(char::is_whitespace), "StartTime": start, "EndTime": end }));
            }
        }
    }
    if let Some(last) = out.last_mut() {
        last["IsPartOfWord"] = false.into();
    }
}

/// Text of a line-synced `p`, without translation, romanization or background spans.
fn ttml_text(n: roxmltree::Node) -> String {
    n.children()
        .map(|c| if c.is_text() { c.text().unwrap_or("").to_string() } else if c.is_element() && c.attribute((TTM, "role")).is_none() { ttml_text(c) } else { String::new() })
        .collect()
}

/// TTML (Apple Music style, as Unison and Better Lyrics Composer write it) to LRC. The first singer declared in the
/// head (`ttm:agent`, usually `v1`) is the main voice, even when another one sings first; lines by any other singer
/// are duet lines. Without declarations, the first singer heard is the main voice.
fn ttml_to_lrc(src: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(src).ok()?;
    let mut out = String::new();
    let mut main_agent = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "agent" && n.tag_name().namespace() == Some(TTM))
        .and_then(|n| n.attribute((roxmltree::NS_XML_URI, "id")));
    for p in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "p") {
        let Some(start) = p.attribute("begin").and_then(ttml_time) else { continue };
        let agent = p.attribute((TTM, "agent"));
        main_agent = main_agent.or(agent);
        let side = if agent.is_some() && agent != main_agent { lrc::SECOND_TAG } else { "" };
        let (mut syls, mut bg) = (Vec::new(), Vec::new());
        ttml_spans(p, &mut syls, Some(&mut bg));
        let text = if syls.is_empty() { ttml_text(p).split_whitespace().collect::<Vec<_>>().join(" ") } else { syllable_text(&syls.iter().collect::<Vec<_>>()) };
        out.push_str(&format!("{}{side}{text}\n", lrc_stamp(start)));
        if !bg.is_empty() {
            // Shown as written: parentheses stay if the lyric has them.
            out.push_str(&format!("{}{}\n", lrc::BG_TAG, syllable_text(&bg.iter().collect::<Vec<_>>())));
        }
    }
    (!out.is_empty()).then_some(out)
}

type Got = Result<Option<(String, bool)>, ()>;

/// Chooses what to show and whether to cache it: word-synced lyrics from the preferred source (`first`), then the
/// other (`second`); else LRCLIB; else line lyrics from `first`, then `second`. `None` is a temporary failure. A
/// result picked while Spicy or Unison failed is not cached, so the next play asks them again.
fn pick(first: Got, second: impl FnOnce() -> Got, lrclib: impl FnOnce() -> Result<Option<String>, ()>) -> Option<(String, bool)> {
    let word = |r: &Got| matches!(r, Ok(Some((_, true))));
    if word(&first) {
        return first.ok().flatten().map(|(s, _)| (s, true));
    }
    let second = second();
    if word(&second) {
        return second.ok().flatten().map(|(s, _)| (s, true));
    }
    let keep = first.is_ok() && second.is_ok();
    let lrclib = lrclib();
    let all_answered = keep && lrclib.is_ok();
    let line = |r: Got| r.ok().flatten().map(|(s, _)| s);
    match lrclib.ok().flatten().or_else(|| line(first)).or_else(|| line(second)) {
        Some(s) => Some((s, keep)),
        None => all_answered.then(|| (String::new(), true)),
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
/// Credited results (Spicy Lyrics, Unison) and "no lyrics" expire (Spicy terms; Unison lyrics get community edits) and
/// are never shown stale. LRCLIB lyrics may be kept for good, but Spicy and Unison are asked again now and then.
fn cache_state(s: &str, age: Option<Duration>) -> (bool, bool) {
    let lrclib = !(s.is_empty() || s.contains(CREDIT_TAG));
    let max = if lrclib { LRCLIB_RETRY } else { MAX_AGE };
    (age.is_none_or(|a| a >= max), lrclib)
}

/// Where cached or picked LRC text came from, for the debug log.
fn source(s: &str) -> &'static str {
    if s.is_empty() {
        "no lyrics"
    } else if s.contains(&format!("{CREDIT_TAG}{UNISON_CREDIT}")) {
        "unison"
    } else if s.contains(CREDIT_TAG) {
        "spicy"
    } else {
        "lrclib"
    }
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
            match cache_state(&s, age) {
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
    let picked = if PREFER_SPICY.load(Ordering::Relaxed) { pick(spicy(t), || unison(t), || lrclib(t)) } else { pick(unison(t), || spicy(t), || lrclib(t)) };
    let Some((text, keep)) = picked else {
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
        let s = |v: &str, w: bool| -> Got { Ok(Some((v.to_string(), w))) };
        let lrc = || Ok(Some("C".to_string()));
        // generic, so one name serves both the second-source and the LRCLIB argument
        fn none<T>() -> Result<Option<T>, ()> { Ok(None) }
        fn err<T>() -> Result<Option<T>, ()> { Err(()) }
        let r = |s: &str, c: bool| Some((s.to_string(), c));
        let no_lrclib = || panic!("LRCLIB must not be asked");
        // the first source word-synced wins; the second and LRCLIB are not asked
        assert_eq!(pick(s("W", true), || panic!("the second source must not be asked"), no_lrclib), r("W", true));
        // the second source word-synced beats LRCLIB and the first source's line lyrics
        assert_eq!(pick(Ok(None), || s("U", true), no_lrclib), r("U", true));
        assert_eq!(pick(s("L", false), || s("U", true), no_lrclib), r("U", true));
        assert_eq!(pick(Err(()), || s("U", true), no_lrclib), r("U", true));
        // no word timings anywhere: LRCLIB, then the first source's line lyrics, then the second's
        assert_eq!(pick(s("L", false), none, lrc), r("C", true));
        assert_eq!(pick(s("L", false), || s("UL", false), none), r("L", true));
        assert_eq!(pick(s("L", false), none, err), r("L", true));
        assert_eq!(pick(Ok(None), || s("UL", false), none), r("UL", true));
        assert_eq!(pick(Ok(None), || s("UL", false), err), r("UL", true));
        assert_eq!(pick(Ok(None), none, lrc), r("C", true));
        assert_eq!(pick(Ok(None), none, none), r("", true));
        assert_eq!(pick(Ok(None), none, err), None);
        // the first or second source failed: show a fallback but do not cache it
        assert_eq!(pick(Err(()), none, lrc), r("C", false));
        assert_eq!(pick(Ok(None), err, lrc), r("C", false));
        assert_eq!(pick(s("L", false), err, none), r("L", false));
        assert_eq!(pick(Err(()), none, none), None);
        assert_eq!(pick(Ok(None), err, none), None);
        assert_eq!(pick(Err(()), err, err), None);
    }

    #[test]
    fn cache_expiry() {
        let day = |d: u64| Some(Duration::from_secs(d * 24 * 3600));
        let spicy = format!("{CREDIT_TAG}x]\n[00:01.00]a");
        let lrclib = "[00:01.00]a";
        assert_eq!(cache_state(lrclib, day(6)), (false, true));
        assert_eq!(cache_state(lrclib, day(8)), (true, true)); // ask Spicy and Unison again, keep LRCLIB as fallback
        assert_eq!(cache_state(&spicy, day(29)), (false, false));
        assert_eq!(cache_state(&spicy, day(31)), (true, false)); // never shown stale
        assert_eq!(cache_state("", day(31)), (true, false));
        assert_eq!(cache_state(lrclib, None), (true, true));
    }

    #[test]
    fn ttml_times() {
        assert_eq!(ttml_time("2:30.140"), Some(150.14));
        assert_eq!(ttml_time("1:02:03.5"), Some(3723.5));
        assert_eq!(ttml_time("12.5"), Some(12.5));
        assert_eq!(ttml_time("1.5s"), Some(1.5));
        assert_eq!(ttml_time("150ms"), Some(0.15));
        assert_eq!(ttml_time("x"), None);
        assert_eq!(ttml_time("NaN"), None);
    }

    #[test]
    fn ttml_main_voice_is_the_first_declared_singer() {
        // v2 sings first, but v1 is declared first: v1 is the main voice, v2 the duet side.
        let ttml = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><head><metadata>
<ttm:agent xml:id="v1" type="person"/><ttm:agent xml:id="v2" type="other"/></metadata></head><body><div>
<p begin="1" ttm:agent="v2">intro</p><p begin="2" ttm:agent="v1">main</p></div></body></tt>"#;
        let f = parse(&ttml_to_lrc(ttml).unwrap());
        let got: Vec<(&str, bool)> = f.lines.iter().map(|l| (l.text.as_str(), l.second)).collect();
        assert_eq!(got, vec![("intro", true), ("main", false)]);
    }

    #[test]
    fn unison_ttml_becomes_lrc_with_credit() {
        let ttml = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><body><div>
<p begin="1.5s" ttm:agent="v1"><span begin="00:01.500" end="00:01.800">Hel</span><span begin="0:01.800" end="0:02.000">lo</span> <span begin="2.5" end="3">world</span><span ttm:role="x-translation">Hallo Welt</span><span ttm:role="x-bg"><span begin="3.1" end="3.5">(Ooh</span> <span begin="3.5" end="4">ooh)</span></span></p>
<p begin="1:05.250" end="1:06" ttm:agent="v2"><span begin="1:05.250" end="1:06">again</span></p>
<p begin="1:10" ttm:agent="v1">Just a line <span ttm:role="x-roman">x</span></p>
</div></body></tt>"#;
        let d = serde_json::json!({ "videoId": "Ugr4KKK_SqY", "format": "ttml", "lyrics": ttml,
            "submitter": { "displayName": "ann|x", "keyId": "a80e8e" } });
        let (text, word) = unison_to_lrc(&d).unwrap();
        assert!(word);
        let f = parse(&text);
        let got: Vec<(i64, &str, bool)> = f.lines.iter().map(|l| (l.t_ms, l.text.as_str(), l.second)).collect();
        assert_eq!(got, vec![(1500, "Hello world", false), (65250, "again", true), (70000, "Just a line", false)]);
        let syls: Vec<(i64, i64, &str)> = f.lines[0].syls.iter().map(|s| (s.start_ms, s.end_ms, s.text.as_str())).collect();
        assert_eq!(syls, vec![(1500, 1800, "Hel"), (1800, 2000, "lo "), (2500, 3000, "world")]);
        assert_eq!(f.lines[0].bg_text(), "(Ooh ooh)"); // as written
        assert_eq!(f.credit.as_deref(), Some("Lyrics from Unison, synced by ann x"));
        assert_eq!(f.links, vec![
            ("Lyrics on Unison".to_string(), "https://unison.betterlyrics.org/song/Ugr4KKK_SqY".to_string()),
            ("Synced by ann x".to_string(), "https://unison.betterlyrics.org/curator/a80e8e".to_string()),
        ]);
        assert_eq!(source(&text), "unison");
    }

    #[test]
    fn unison_lrc_and_plain() {
        let d = serde_json::json!({ "format": "lrc", "lyrics": "[osl-link:evil|https://x.example]\n[00:01.00]hi", "submitter": { "keyId": "bad id!" } });
        let (text, word) = unison_to_lrc(&d).unwrap();
        assert!(!word);
        let f = parse(&text);
        assert_eq!((f.lines[0].text.as_str(), f.credit.as_deref()), ("hi", Some("Lyrics from Unison")));
        assert_eq!(f.links, vec![("Lyrics on Unison".to_string(), "https://unison.betterlyrics.org".to_string())]);
        assert_eq!(unison_to_lrc(&serde_json::json!({ "format": "plain", "lyrics": "hi" })), None);
        assert_eq!(unison_to_lrc(&serde_json::json!({ "format": "ttml", "lyrics": "<tt" })), None);
    }

    #[test]
    fn plain_lrc_has_no_credit() {
        let f = parse("[00:01.00]hi");
        assert_eq!((f.credit, f.links.len(), f.lines.len()), (None, 0, 1));
    }
}
