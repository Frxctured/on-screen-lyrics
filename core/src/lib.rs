//! Settings schema shared by the overlay and the settings app: defaults, presets, validation, window layout, load/save.
use serde::{Deserialize, Deserializer, Serialize};
use std::path::PathBuf;

/// For choice fields: an unknown value (e.g. from a hand edit) gives that field's default instead of failing the whole
/// file. Read as a `Value` first so a bad value is always consumed whole.
fn or_default<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(T::deserialize(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    #[default]
    Px,
    Percent,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    #[default]
    BottomCenter,
    BottomRight,
}

impl Anchor {
    /// Horizontal slot 0 = left, 1 = centre, 2 = right.
    fn h(self) -> i32 {
        use Anchor::*;
        match self {
            TopLeft | MiddleLeft | BottomLeft => 0,
            TopCenter | Center | BottomCenter => 1,
            _ => 2,
        }
    }
    /// Vertical slot 0 = top, 1 = middle, 2 = bottom.
    pub fn v(self) -> i32 {
        use Anchor::*;
        match self {
            TopLeft | TopCenter | TopRight => 0,
            MiddleLeft | Center | MiddleRight => 1,
            _ => 2,
        }
    }
}

/// Horizontal text alignment of a line.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    #[default]
    Center,
    Right,
}

impl Align {
    /// The side the second voice of a duet uses.
    pub fn mirrored(self) -> Align {
        match self {
            Align::Left => Align::Right,
            Align::Right => Align::Left,
            Align::Center => Align::Center,
        }
    }
}

/// How the current line lights up when the lyrics have word timings.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Highlight {
    #[default]
    Word,
    Line,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Profanity {
    #[default]
    Off,
    /// `f***`
    First,
    /// `f**k`
    FirstLast,
}

/// Which media session the overlay follows.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Follow {
    /// The current session if it plays, else the first one that plays.
    #[default]
    Auto,
    /// Whatever Windows calls the current session.
    Current,
    /// `follow_app` while it plays, else like Auto.
    Prefer,
    /// Only `follow_app`, even when paused.
    Only,
}

/// Which lyrics source is asked first. The other is still asked when the first has no word-synced lyrics.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LyricsSource {
    /// Unison (Better Lyrics' community lyrics).
    #[default]
    Unison,
    Spicy,
}

/// Background vocal lines use the other-lines font size times this.
pub const BG_SCALE: f32 = 0.8;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Position {
    #[serde(deserialize_with = "or_default")]
    pub anchor: Anchor,
    /// Unit of `offset_x`, `offset_y` and `width`.
    #[serde(deserialize_with = "or_default")]
    pub unit: Unit,
    /// Distance from the anchored screen edge (ignored on the centre axis, where it shifts the overlay).
    pub offset_x: f32,
    pub offset_y: f32,
    pub width: f32,
}
impl Default for Position {
    fn default() -> Self {
        Self { anchor: Anchor::BottomCenter, unit: Unit::Px, offset_x: 0.0, offset_y: 80.0, width: 900.0 }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Font {
    pub family: String,
    pub active_size: f32,
    pub inactive_size: f32,
    pub active_weight: u16,
    pub inactive_weight: u16,
}
impl Default for Font {
    fn default() -> Self {
        Self { family: "Segoe UI Variable Display".into(), active_size: 28.0, inactive_size: 16.0, active_weight: 700, inactive_weight: 400 }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Style {
    /// `#RRGGBB`
    pub active_color: String,
    pub inactive_color: String,
    pub active_opacity: f32,
    pub inactive_opacity: f32,
    pub outline_color: String,
    pub outline_active: f32,
    pub outline_inactive: f32,
    pub shadow_color: String,
    pub shadow_opacity: f32,
    pub shadow_blur: f32,
    pub shadow_offset_y: f32,
    /// `#RRGGBB` for the second voice of a duet, or empty to use the normal colours.
    pub second_voice_color: String,
    /// Width of the soft edge of the word-by-word wipe, in px. 0 is a hard edge.
    pub wipe_softness: f32,
    /// Glow around the sung text. Opacity 0 turns it off.
    pub glow_color: String,
    pub glow_size: f32,
    pub glow_opacity: f32,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            active_color: "#FFFFFF".into(),
            inactive_color: "#FFFFFF".into(),
            active_opacity: 1.0,
            inactive_opacity: 0.45,
            outline_color: "#000000".into(),
            outline_active: 1.5,
            outline_inactive: 1.0,
            shadow_color: "#000000".into(),
            shadow_opacity: 0.7,
            shadow_blur: 4.0,
            shadow_offset_y: 2.0,
            second_voice_color: String::new(),
            wipe_softness: 8.0,
            glow_color: "#FFFFFF".into(),
            glow_size: 8.0,
            glow_opacity: 0.0,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Blur {
    /// Blur radius (CSS-like px) applied to the lines that are not active.
    pub line: f32,
    pub glass_enabled: bool,
    /// Glass blur behind the text.
    pub glass_inside: f32,
    /// Glass blur at the edges. 0 makes the edge invisible; equal to `glass_inside` shows the edge.
    pub glass_outside: f32,
    /// Where the inside blur has fully faded, as a fraction of the overlay radius (0..1).
    pub glass_feather: f32,
    /// Extra space around the text that the glass blur covers, in px.
    pub glass_padding: f32,
}
impl Default for Blur {
    fn default() -> Self {
        // Off by default on Linux: there it is the compositor's blur, a hard-edged rectangle that (niri's default
        // xray mode) shows the wallpaper, not the feathered capture of what is behind that Windows draws.
        Self { line: 1.6, glass_enabled: cfg!(windows), glass_inside: 24.0, glass_outside: 0.0, glass_feather: 0.65, glass_padding: 36.0 }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub preset: String,
    pub position: Position,
    pub lines_before: u32,
    pub lines_after: u32,
    /// Where the main voice sits; a duet's second voice uses the mirrored side.
    #[serde(deserialize_with = "or_default")]
    pub align: Align,
    /// Per-group alignments. Equal to `align` unless the advanced options were used.
    #[serde(deserialize_with = "or_default")]
    pub align_before: Align,
    #[serde(deserialize_with = "or_default")]
    pub align_current: Align,
    #[serde(deserialize_with = "or_default")]
    pub align_after: Align,
    /// Settings window only: shows the per-group alignments.
    pub show_advanced: bool,
    #[serde(deserialize_with = "or_default")]
    pub highlight: Highlight,
    pub show_background: bool,
    #[serde(deserialize_with = "or_default")]
    pub profanity: Profanity,
    pub font: Font,
    pub style: Style,
    pub blur: Blur,
    /// Positive shows lyrics earlier.
    pub sync_offset_ms: i32,
    /// Most glass blur updates per second. The screen behind is only captured when it changes; each update costs CPU.
    /// Not part of the look, so presets leave it alone.
    pub glass_fps: u32,
    /// Off (default): the overlay is hidden from screenshots, recordings and screen sharing, and from its own glass capture.
    pub allow_capture: bool,
    pub autostart: bool,
    pub setup_done: bool,
    /// Device name of the monitor to draw on, such as `\\.\DISPLAY2`. Empty (or not connected) means the primary one.
    pub monitor: String,
    #[serde(deserialize_with = "or_default")]
    pub follow: Follow,
    /// `SourceAppUserModelId` of the player for `Prefer` and `Only`.
    pub follow_app: String,
    /// Hide the lyrics while a fullscreen app covers the overlay's monitor.
    pub hide_in_fullscreen: bool,
    /// Ask GitHub once a day whether a newer release is out.
    pub check_updates: bool,
    #[serde(deserialize_with = "or_default")]
    pub lyrics_source: LyricsSource,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preset: "modern".into(),
            position: Position::default(),
            lines_before: 1,
            lines_after: 1,
            align: Align::Center,
            align_before: Align::Center,
            align_current: Align::Center,
            align_after: Align::Center,
            show_advanced: false,
            highlight: Highlight::Word,
            show_background: true,
            profanity: Profanity::Off,
            font: Font::default(),
            style: Style::default(),
            blur: Blur::default(),
            sync_offset_ms: 0,
            glass_fps: 15,
            allow_capture: false,
            autostart: false,
            setup_done: false,
            monitor: String::new(),
            follow: Follow::Auto,
            follow_app: String::new(),
            hide_in_fullscreen: true,
            check_updates: true,
            lyrics_source: LyricsSource::Unison,
        }
    }
}

pub const PRESETS: [&str; 5] = ["modern", "sleek", "bold", "minimal", "glow"];

fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { lo }
}

fn valid_hex(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// `#RRGGBB` to 0..1 floats; falls back to white for malformed input.
pub fn rgb(hex: &str) -> (f32, f32, f32) {
    if !valid_hex(hex) {
        return (1.0, 1.0, 1.0);
    }
    let c = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(255) as f32 / 255.0;
    (c(1), c(3), c(5))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Settings {
    /// Looks up a preset by name. Only the look changes; position, sync, capture and autostart are kept from `self`.
    pub fn with_preset(&self, name: &str) -> Option<Settings> {
        let mut s = Settings { preset: name.to_string(), ..self.clone() };
        let (font, style, blur, before, after) = match name {
            "modern" => (Font::default(), Style::default(), Blur::default(), 1, 1),
            "sleek" => (
                Font { family: "Segoe UI Variable Display".into(), active_size: 26.0, inactive_size: 15.0, active_weight: 300, inactive_weight: 300 },
                Style { inactive_opacity: 0.35, outline_active: 0.0, outline_inactive: 0.0, shadow_opacity: 0.5, shadow_blur: 6.0, shadow_offset_y: 1.0, ..Style::default() },
                Blur { line: 0.0, glass_inside: 14.0, glass_feather: 0.75, glass_padding: 44.0, ..Blur::default() },
                1,
                1,
            ),
            "bold" => (
                Font { family: "Segoe UI".into(), active_size: 38.0, inactive_size: 20.0, active_weight: 900, inactive_weight: 700 },
                Style { inactive_opacity: 0.55, outline_active: 3.0, outline_inactive: 2.0, shadow_opacity: 0.9, shadow_blur: 5.0, shadow_offset_y: 3.0, ..Style::default() },
                Blur { line: 0.8, glass_enabled: false, ..Blur::default() },
                2,
                2,
            ),
            "minimal" => (
                Font { family: "Segoe UI".into(), active_size: 22.0, inactive_size: 14.0, active_weight: 600, inactive_weight: 400 },
                Style { inactive_opacity: 0.5, outline_active: 0.0, outline_inactive: 0.0, shadow_opacity: 0.6, shadow_blur: 3.0, shadow_offset_y: 1.0, ..Style::default() },
                Blur { line: 0.0, glass_enabled: false, ..Blur::default() },
                0,
                1,
            ),
            // Cantarell is a Linux font; where it is missing the renderers fall back to the system's sans-serif.
            "glow" => (
                Font { family: "Cantarell".into(), ..Font::default() },
                Style { outline_active: 0.0, outline_inactive: 0.0, ..Style::default() },
                Blur { glass_enabled: false, ..Blur::default() },
                1,
                1,
            ),
            _ => return None,
        };
        // The glow is otherwise the user's own (below); a preset built around it sets it.
        let glow = match name {
            "glow" => Some(("#FFFFFF".to_string(), 8.0, 0.7)),
            _ => None,
        };
        s.font = font;
        // Second voice colour, fill softness and glow are the user's own choices, not part of a preset's look.
        let mine = &self.style;
        s.style = Style {
            second_voice_color: mine.second_voice_color.clone(),
            wipe_softness: mine.wipe_softness,
            glow_color: mine.glow_color.clone(),
            glow_size: mine.glow_size,
            glow_opacity: mine.glow_opacity,
            ..style
        };
        if let Some((color, size, opacity)) = glow {
            (s.style.glow_color, s.style.glow_size, s.style.glow_opacity) = (color, size, opacity);
        }
        s.blur = blur;
        s.lines_before = before;
        s.lines_after = after;
        Some(s)
    }

    /// Forces every value into a supported range. Settings arrive from a file and from another process, so they are untrusted.
    pub fn sanitize(&mut self) {
        let p = &mut self.position;
        let (max_off, max_w) = match p.unit {
            Unit::Px => (8000.0, 8000.0),
            Unit::Percent => (100.0, 100.0),
        };
        p.offset_x = clampf(p.offset_x, -max_off, max_off);
        p.offset_y = clampf(p.offset_y, -max_off, max_off);
        p.width = clampf(p.width, if p.unit == Unit::Px { 200.0 } else { 10.0 }, max_w);
        self.monitor = self.monitor.chars().take(64).collect(); // not `truncate`: that panics inside a multi-byte char
        self.follow_app = self.follow_app.chars().take(256).collect();
        self.lines_before = self.lines_before.min(4);
        self.lines_after = self.lines_after.min(4);
        let f = &mut self.font;
        f.family.truncate(100);
        if f.family.trim().is_empty() {
            f.family = Font::default().family;
        }
        f.active_size = clampf(f.active_size, 8.0, 120.0);
        f.inactive_size = clampf(f.inactive_size, 8.0, 120.0);
        f.active_weight = f.active_weight.clamp(100, 900);
        f.inactive_weight = f.inactive_weight.clamp(100, 900);
        let st = &mut self.style;
        for c in [&mut st.active_color, &mut st.inactive_color, &mut st.outline_color, &mut st.shadow_color, &mut st.glow_color] {
            if !valid_hex(c) {
                *c = "#FFFFFF".into();
            }
        }
        if !valid_hex(&st.second_voice_color) {
            st.second_voice_color.clear();
        }
        st.wipe_softness = clampf(st.wipe_softness, 0.0, 40.0);
        st.glow_size = clampf(st.glow_size, 0.0, 40.0);
        st.glow_opacity = clampf(st.glow_opacity, 0.0, 1.0);
        st.active_opacity = clampf(st.active_opacity, 0.0, 1.0);
        st.inactive_opacity = clampf(st.inactive_opacity, 0.0, 1.0);
        st.outline_active = clampf(st.outline_active, 0.0, 12.0);
        st.outline_inactive = clampf(st.outline_inactive, 0.0, 12.0);
        st.shadow_opacity = clampf(st.shadow_opacity, 0.0, 1.0);
        st.shadow_blur = clampf(st.shadow_blur, 0.0, 40.0);
        st.shadow_offset_y = clampf(st.shadow_offset_y, -40.0, 40.0);
        let b = &mut self.blur;
        b.line = clampf(b.line, 0.0, 20.0);
        b.glass_inside = clampf(b.glass_inside, 0.0, 100.0);
        b.glass_outside = clampf(b.glass_outside, 0.0, 100.0);
        b.glass_feather = clampf(b.glass_feather, 0.1, 1.0);
        b.glass_padding = clampf(b.glass_padding, 0.0, 200.0);
        self.sync_offset_ms = self.sync_offset_ms.clamp(-10_000, 10_000);
        self.glass_fps = self.glass_fps.clamp(5, 30);
    }

    /// Overlay window rectangle on a monitor of the given size (monitor at 0,0).
    pub fn window_rect(&self, mon_w: u32, mon_h: u32) -> Rect {
        let p = &self.position;
        let (mw, mh) = (mon_w as f32, mon_h as f32);
        let to_px = |v: f32, whole: f32| if p.unit == Unit::Percent { v / 100.0 * whole } else { v };
        let w = to_px(p.width, mw).clamp(200.0, mw) as u32;
        let lines = (self.lines_before + self.lines_after) as f32;
        // Every line may wrap to 2 rows (MAX_ROWS in app/src/gfx.rs), and up to two overlapping lines can be current at
        // once. The last term is room for the small source credit line some lyrics must show (12 px text).
        let row = |size: f32| size * 1.4 * 2.0;
        let mut content = 2.0 * row(self.font.active_size) + lines * (row(self.font.inactive_size) + 4.0) + 12.0 * 1.4 + 10.0;
        if self.show_background {
            // One small background row under every line on screen.
            content += (lines + 2.0) * (self.font.inactive_size * BG_SCALE * 1.4 + 4.0);
        }
        let h = ((content + 2.0 * self.blur.glass_padding).ceil() as u32).clamp(60, mon_h);
        let (ox, oy) = (to_px(p.offset_x, mw), to_px(p.offset_y, mh));
        let x = match p.anchor.h() {
            0 => ox,
            1 => (mw - w as f32) / 2.0 + ox,
            _ => mw - w as f32 - ox,
        };
        let y = match p.anchor.v() {
            0 => oy,
            1 => (mh - h as f32) / 2.0 + oy,
            _ => mh - h as f32 - oy,
        };
        Rect { x: x.round().clamp(0.0, (mon_w - w) as f32) as i32, y: y.round().clamp(0.0, (mon_h - h) as f32) as i32, w, h }
    }
}

/// Settings, lyrics cache and logs: `%LOCALAPPDATA%\OnScreenLyrics` on Windows, `$XDG_DATA_HOME/OnScreenLyrics`
/// (default `~/.local/share/OnScreenLyrics`) elsewhere.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    #[cfg(not(windows))]
    let base = match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local/share"),
    };
    let p = base.join("OnScreenLyrics");
    std::fs::create_dir_all(&p).ok()?;
    Some(p)
}

/// Where looked-up lyrics are kept, one file per track.
pub fn cache_dir() -> Option<PathBuf> {
    Some(data_dir()?.join("cache"))
}

/// The app version that last told the user about clearing the cache (see `cache_notice`).
fn notice_file() -> Option<PathBuf> {
    Some(data_dir()?.join("cache-notice-version"))
}

/// Some(version) when this version is new since the user last cleared the cache or dismissed the notice, and there
/// is a cache: lyrics saved by an older version may miss fixes in how they are read, so clearing may help.
pub fn cache_notice(version: &str) -> Option<String> {
    let seen = std::fs::read_to_string(notice_file()?).unwrap_or_default();
    let cached = std::fs::read_dir(cache_dir()?).ok()?.next().is_some();
    (seen.trim() != version && cached).then(|| version.to_string())
}

/// Hides the cache notice until the next version.
pub fn dismiss_cache_notice(version: &str) {
    if let Some(f) = notice_file() {
        let _ = std::fs::write(f, version);
    }
}

/// Deletes every cached lyric and hides the cache notice until the next version.
pub fn clear_cache(version: &str) -> std::io::Result<()> {
    dismiss_cache_notice(version);
    match std::fs::remove_dir_all(cache_dir().ok_or_else(|| std::io::Error::other("no data folder"))?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Bus name prefix of MPRIS players (Linux now playing).
pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";

/// The id an MPRIS player is followed by (`Settings::follow_app` on Linux): its bus name without the prefix and
/// without the per-launch instance suffix, so "Only this player" keeps working after a browser restart.
/// `org.mpris.MediaPlayer2.firefox.instance_1_92` -> `firefox`, `...chromium.instance12345` -> `chromium`.
pub fn mpris_player_id(bus_name: &str) -> String {
    let id = bus_name.strip_prefix(MPRIS_PREFIX).unwrap_or(bus_name);
    match id.find(".instance") {
        Some(i) if i > 0 => id[..i].to_string(),
        _ => id.to_string(),
    }
}

pub fn settings_path() -> Option<PathBuf> {
    Some(data_dir()?.join("settings.json"))
}

/// Missing or unreadable file gives defaults; a readable file is sanitized.
pub fn load() -> Settings {
    let mut s = settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .unwrap_or_default();
    s.sanitize();
    s
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    let p = settings_path().ok_or_else(|| std::io::Error::other("no data dir"))?;
    // Write to a temp file first so a crash never leaves a half-written settings file.
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    std::fs::rename(tmp, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_valid_and_keeps_non_look_settings() {
        let mut base = Settings::default();
        base.position.anchor = Anchor::TopRight;
        base.sync_offset_ms = 250;
        base.glass_fps = 8;
        base.allow_capture = true;
        base.align = Align::Right;
        base.align_after = Align::Left;
        base.show_advanced = true;
        base.profanity = Profanity::First;
        base.highlight = Highlight::Line;
        base.show_background = false;
        base.style.second_voice_color = "#12AB34".into();
        base.style.wipe_softness = 0.0;
        base.style.glow_color = "#FF0000".into();
        base.style.glow_size = 20.0;
        base.style.glow_opacity = 0.5;
        for name in PRESETS {
            let s = base.with_preset(name).unwrap();
            let st = &s.style;
            assert_eq!((st.second_voice_color.as_str(), st.wipe_softness), ("#12AB34", 0.0));
            let glow = if name == "glow" { ("#FFFFFF", 8.0, 0.7) } else { ("#FF0000", 20.0, 0.5) };
            assert_eq!((st.glow_color.as_str(), st.glow_size, st.glow_opacity), glow);
            assert_eq!((s.align, s.align_after, s.show_advanced), (Align::Right, Align::Left, true));
            assert_eq!((s.profanity, s.highlight, s.show_background), (Profanity::First, Highlight::Line, false));
            let mut clamped = s.clone();
            clamped.sanitize();
            assert_eq!(s, clamped, "preset {name} changes under sanitize");
            assert_eq!(s.position, base.position);
            assert_eq!(s.sync_offset_ms, 250);
            assert_eq!(s.glass_fps, 8);
            assert!(s.allow_capture);
            assert_eq!(s.preset, name);
        }
        assert!(base.with_preset("nope").is_none());
    }

    #[test]
    fn partial_json_fills_defaults_and_roundtrips() {
        let s: Settings = serde_json::from_str(r#"{"font":{"active_size":40},"position":{"anchor":"top-left"}}"#).unwrap();
        assert_eq!(s.font.active_size, 40.0);
        assert_eq!(s.font.family, Font::default().family);
        assert_eq!(s.position.anchor, Anchor::TopLeft);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn sanitize_rejects_garbage() {
        let mut s = Settings::default();
        s.font.active_size = f32::NAN;
        s.style.active_color = "red; drop".into();
        s.blur.glass_inside = 1e9;
        s.lines_before = 999;
        s.position.width = -5.0;
        s.sanitize();
        assert_eq!(s.font.active_size, 8.0);
        assert_eq!(s.style.active_color, "#FFFFFF");
        assert_eq!(s.blur.glass_inside, 100.0);
        assert_eq!(s.lines_before, 4);
        assert_eq!(s.position.width, 200.0);
    }

    #[test]
    fn window_rect_anchors_and_units() {
        let mut s = Settings::default();
        s.position = Position { anchor: Anchor::BottomCenter, unit: Unit::Px, offset_x: 0.0, offset_y: 80.0, width: 900.0 };
        let r = s.window_rect(1920, 1200);
        assert_eq!((r.x, r.w), ((1920 - 900) / 2, 900));
        assert_eq!(r.y, 1200 - r.h as i32 - 80);
        s.position = Position { anchor: Anchor::TopLeft, unit: Unit::Percent, offset_x: 10.0, offset_y: 5.0, width: 50.0 };
        let r = s.window_rect(1920, 1200);
        assert_eq!((r.x, r.y, r.w), (192, 60, 960));
        s.position.anchor = Anchor::MiddleRight;
        let r = s.window_rect(1920, 1200);
        assert_eq!(r.x, 1920 - 960 - 192);
        s.position.offset_x = 5000.0; // off-screen offsets are pulled back on screen
        s.position.unit = Unit::Px;
        let r = s.window_rect(1920, 1200);
        assert!(r.x >= 0 && r.x as u32 + r.w <= 1920);
    }

    #[test]
    fn new_fields_default_to_todays_look() {
        let s = Settings::default();
        assert_eq!((s.align, s.align_before, s.align_current, s.align_after), (Align::Center, Align::Center, Align::Center, Align::Center));
        assert_eq!(s.style.second_voice_color, "");
        assert_eq!(s.style.glow_opacity, 0.0);
        assert_eq!(s.profanity, Profanity::Off);
        assert_eq!(s.highlight, Highlight::Word);
        assert!(s.show_background && !s.show_advanced);
    }

    #[test]
    fn sanitize_new_fields() {
        let mut s = Settings::default();
        s.style.second_voice_color = "nope".into();
        s.style.glow_color = "x".into();
        s.style.wipe_softness = 1e9;
        s.style.glow_size = -1.0;
        s.style.glow_opacity = f32::NAN;
        s.sanitize();
        assert_eq!(s.style.second_voice_color, "");
        assert_eq!(s.style.glow_color, "#FFFFFF");
        assert_eq!((s.style.wipe_softness, s.style.glow_size, s.style.glow_opacity), (40.0, 0.0, 0.0));
        s.style.second_voice_color = "#12ab34".into();
        s.sanitize();
        assert_eq!(s.style.second_voice_color, "#12ab34");
    }

    #[test]
    fn background_room_in_window() {
        let mut s = Settings::default();
        let with = s.window_rect(1920, 1200).h;
        s.show_background = false;
        assert!(with > s.window_rect(1920, 1200).h);
    }

    #[test]
    fn old_json_loads_with_new_defaults() {
        let s: Settings = serde_json::from_str(r##"{"style":{"active_color":"#FF0000"}}"##).unwrap();
        assert_eq!(s.style.active_color, "#FF0000");
        assert_eq!((s.align, s.profanity, s.style.glow_opacity), (Align::Center, Profanity::Off, 0.0));
        assert_eq!(serde_json::to_string(&Profanity::FirstLast).unwrap(), r#""first-last""#);
    }

    #[test]
    fn bad_choice_resets_only_that_setting() {
        let s: Settings = serde_json::from_str(
            r##"{"align":"middle","align_after":{"x":[1]},"highlight":5,"profanity":"first","position":{"anchor":"nowhere","unit":"percent","width":50},"lines_after":3,"style":{"active_color":"#FF0000"}}"##,
        )
        .unwrap();
        assert_eq!((s.align, s.align_after, s.highlight), (Align::Center, Align::Center, Highlight::Word));
        assert_eq!((s.position.anchor, s.position.unit, s.position.width), (Anchor::BottomCenter, Unit::Percent, 50.0));
        assert_eq!((s.profanity, s.lines_after, s.style.active_color.as_str()), (Profanity::First, 3, "#FF0000"));
    }

    #[test]
    fn monitor_defaults_to_primary_and_is_truncated() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.monitor, "");
        let mut s = Settings { monitor: "D".repeat(500), ..Settings::default() };
        s.sanitize();
        assert_eq!(s.monitor.len(), 64);
        s.monitor = "é".repeat(100);
        s.sanitize();
        assert_eq!(s.monitor.chars().count(), 64);
    }

    #[test]
    fn follow_defaults_to_auto_and_is_sanitized() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!((s.follow, s.follow_app.as_str()), (Follow::Auto, ""));
        let s: Settings = serde_json::from_str(r#"{"follow":"nope"}"#).unwrap();
        assert_eq!(s.follow, Follow::Auto);
        let s: Settings = serde_json::from_str(r#"{"follow":"prefer"}"#).unwrap();
        assert_eq!(s.follow, Follow::Prefer);
        assert_eq!(serde_json::to_string(&Follow::Only).unwrap(), r#""only""#);
        let mut s = Settings { follow_app: "é".repeat(500), ..Settings::default() };
        s.sanitize();
        assert_eq!(s.follow_app.chars().count(), 256);
    }

    #[test]
    fn hide_in_fullscreen_defaults_on() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.hide_in_fullscreen);
        let s: Settings = serde_json::from_str(r#"{"hide_in_fullscreen":false}"#).unwrap();
        assert!(!s.hide_in_fullscreen);
        // A bool needs no clamping; a non-bool value must not survive loading.
        assert!(serde_json::from_str::<Settings>(r#"{"hide_in_fullscreen":"x"}"#).is_err());
    }

    #[test]
    fn lyrics_source_defaults_to_unison() {
        assert_eq!(Settings::default().lyrics_source, LyricsSource::Unison);
        let s: Settings = serde_json::from_str(r#"{"lyrics_source":"spicy"}"#).unwrap();
        assert_eq!(s.lyrics_source, LyricsSource::Spicy);
        let s: Settings = serde_json::from_str(r#"{"lyrics_source":"nope"}"#).unwrap();
        assert_eq!(s.lyrics_source, LyricsSource::Unison);
    }

    #[test]
    fn check_updates_defaults_on() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert!(s.check_updates);
        let s: Settings = serde_json::from_str(r#"{"check_updates":false}"#).unwrap();
        assert!(!s.check_updates);
        // A bool needs no clamping; a non-bool value must not survive loading.
        assert!(serde_json::from_str::<Settings>(r#"{"check_updates":"x"}"#).is_err());
    }

    #[test]
    fn align_mirror() {
        assert_eq!(Align::Left.mirrored(), Align::Right);
        assert_eq!(Align::Right.mirrored(), Align::Left);
        assert_eq!(Align::Center.mirrored(), Align::Center);
    }

    #[test]
    fn mpris_ids_drop_prefix_and_instance() {
        assert_eq!(mpris_player_id("org.mpris.MediaPlayer2.firefox.instance_1_92"), "firefox");
        assert_eq!(mpris_player_id("org.mpris.MediaPlayer2.chromium.instance12345"), "chromium");
        assert_eq!(mpris_player_id("org.mpris.MediaPlayer2.spotify"), "spotify");
        assert_eq!(mpris_player_id("spotify"), "spotify");
    }

    #[test]
    fn colour_parsing() {
        assert_eq!(rgb("#FF0000"), (1.0, 0.0, 0.0));
        assert_eq!(rgb("bad"), (1.0, 1.0, 1.0));
    }
}

/// Talking to the running overlay from the settings app (and dev tools): `WM_COPYDATA` on Windows, a Unix socket
/// elsewhere. Both carry a command code and a payload (the settings JSON for `CMD_SETTINGS`).
pub mod ipc {
    /// Full settings JSON: applies them and keeps the overlay in preview mode.
    pub const CMD_SETTINGS: usize = 1;
    /// Leave preview mode and reload settings from disk.
    pub const CMD_PREVIEW_OFF: usize = 2;
    /// Keeps preview mode alive without changing anything.
    pub const CMD_HEARTBEAT: usize = 3;
    /// Look up the current track's lyrics again (sent after the cache is cleared).
    pub const CMD_RETRY: usize = 4;
    /// Bounded: the settings JSON is a few KB; anything larger is not ours.
    pub const MAX_PAYLOAD: usize = 64 * 1024;

    #[cfg(windows)]
    pub use win::send;
    #[cfg(unix)]
    pub use unix::*;

    #[cfg(windows)]
    mod win {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::System::DataExchange::COPYDATASTRUCT;
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA};
        use windows::core::w;

        /// Returns false when the overlay is not running or did not answer in time.
        pub fn send(code: usize, data: &[u8]) -> bool {
            unsafe {
                let Ok(hwnd) = FindWindowW(w!("OnScreenLyrics"), None) else { return false };
                if hwnd == HWND::default() {
                    return false;
                }
                let cds = COPYDATASTRUCT { dwData: code, cbData: data.len() as u32, lpData: data.as_ptr() as *mut _ };
                let mut result = 0usize;
                SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut result)).0 != 0
            }
        }
    }

    /// One message per connection: code (1 byte), payload length (u32 little-endian), payload. The overlay answers
    /// with one byte once it has handled the message, so `send` can tell a running overlay from a stale socket.
    #[cfg(unix)]
    mod unix {
        use super::MAX_PAYLOAD;
        use std::io::{Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::path::PathBuf;
        use std::time::Duration;

        const TIMEOUT: Duration = Duration::from_secs(1);

        /// `$XDG_RUNTIME_DIR/OnScreenLyrics.sock`, or the data folder when there is no runtime dir.
        pub fn socket_path() -> Option<PathBuf> {
            let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(crate::data_dir)?;
            Some(dir.join("OnScreenLyrics.sock"))
        }

        /// Returns false when the overlay is not running or did not answer in time.
        pub fn send(code: usize, data: &[u8]) -> bool {
            let Some(path) = socket_path() else { return false };
            let go = || -> std::io::Result<()> {
                let mut s = UnixStream::connect(path)?;
                s.set_read_timeout(Some(TIMEOUT))?;
                s.set_write_timeout(Some(TIMEOUT))?;
                let mut msg = Vec::with_capacity(5 + data.len());
                msg.push(code as u8);
                msg.extend_from_slice(&(data.len() as u32).to_le_bytes());
                msg.extend_from_slice(data);
                s.write_all(&msg)?;
                s.read_exact(&mut [0u8])
            };
            go().is_ok()
        }

        /// Reads one message from a connection the overlay accepted. None for anything malformed or too large.
        pub fn read_message(s: &mut UnixStream) -> Option<(usize, Vec<u8>)> {
            s.set_read_timeout(Some(TIMEOUT)).ok()?;
            let mut head = [0u8; 5];
            s.read_exact(&mut head).ok()?;
            let len = u32::from_le_bytes(head[1..5].try_into().ok()?) as usize;
            if len > MAX_PAYLOAD {
                return None;
            }
            let mut data = vec![0u8; len];
            s.read_exact(&mut data).ok()?;
            Some((head[0] as usize, data))
        }

        /// Tells the sender the message was handled.
        pub fn ack(s: &mut UnixStream) {
            let _ = s.write_all(&[1]);
        }

        /// Binds the overlay's socket, which doubles as the single-instance lock: `Ok(None)` when another overlay
        /// already answers on it. A socket left behind by a crashed overlay is replaced.
        pub fn listen() -> std::io::Result<Option<UnixListener>> {
            let path = socket_path().ok_or_else(|| std::io::Error::other("no runtime dir"))?;
            match UnixListener::bind(&path) {
                Ok(l) => Ok(Some(l)),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    if UnixStream::connect(&path).is_ok() {
                        return Ok(None);
                    }
                    std::fs::remove_file(&path)?;
                    UnixListener::bind(&path).map(Some)
                }
                Err(e) => Err(e),
            }
        }
    }
}
