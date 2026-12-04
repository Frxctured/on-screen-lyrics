//! What the overlay shows and where, independent of the platform: which lines are on screen, their alignment, the
//! word-by-word wipe position, and the layout constants both renderers share.
use crate::lrc::{self, Shown, Syl};
use crate::media::{Lyrics, SHARED};
use crate::{lyrics, profanity};
use lyrics_core::{Align, Settings};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Must match the room `Settings::window_rect` reserves for the credit line.
pub const CREDIT_SIZE: f32 = 12.0;
pub const CREDIT_GAP: f32 = 6.0;
/// A line wraps to at most this many rows; past that it shrinks. `Settings::window_rect` reserves room for it.
pub const MAX_ROWS: u32 = 2;
pub const GAP: f32 = 4.0;
pub const SIDE: f32 = 12.0;
pub const ANIM: Duration = Duration::from_millis(350);
/// Space between a line and its background vocals.
pub const BG_GAP: f32 = 2.0;
/// Background vocals are dimmer than the line they belong to while sung.
pub const BG_LIT: f32 = 0.7;
/// Preview mode ends this long after the settings app's last message.
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(3);

/// Shown while the settings app is open. The middle entry (index 4) is the active line.
pub const SAMPLE: [&str; 9] = [
    "…and the night keeps pulling me in",
    "Neon rain on an empty street",
    "I can hear it coming back to me",
    "Hold on to the feeling a little longer",
    "This is how your lyrics will look",
    "Every line fades into the next",
    "Turn it up and let it play",
    "Somewhere the city never sleeps",
    "Sing it back one more time ✨",
];

pub fn lerp(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}

/// Where a line sits relative to the lines being sung.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Group {
    Before,
    Current,
    After,
}

/// Alignment of a line: its group's alignment (all groups use `align` unless the advanced options are on), mirrored
/// for the second voice of a duet.
pub fn line_align(s: &Settings, group: Group, second: bool) -> Align {
    let a = match (s.show_advanced, group) {
        (false, _) => s.align,
        (true, Group::Before) => s.align_before,
        (true, Group::Current) => s.align_current,
        (true, Group::After) => s.align_after,
    };
    if second { a.mirrored() } else { a }
}

/// `text` broken into rows that start at the byte offsets `starts` (where the big look's rows start), so a line's
/// small look has exactly the rows of its big one. Wrapping each on its own goes wrong: the big look is usually
/// bolder, so a word that fits on a small row drops to the next big one, and the words jump as the line becomes
/// current. Whitespace before a break is dropped.
pub fn break_at(text: &str, starts: &[usize]) -> String {
    let mut out = String::with_capacity(text.len() + starts.len());
    let mut prev = 0;
    for &s in starts {
        if s <= prev || s >= text.len() || !text.is_char_boundary(s) {
            continue;
        }
        out.push_str(text[prev..s].trim_end());
        out.push('\n');
        prev = s;
    }
    out.push_str(&text[prev..]);
    out
}

/// Byte offsets in `text` where rows start (after the first), from the rows' lengths in UTF-16 units (DirectWrite).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn utf16_row_starts(text: &str, lengths: &[usize]) -> Vec<usize> {
    let mut ends = lengths.iter().take(lengths.len().saturating_sub(1)).scan(0, |at, l| {
        *at += l;
        Some(*at)
    });
    let mut next = ends.next();
    let (mut out, mut units) = (Vec::new(), 0);
    for (byte, c) in text.char_indices() {
        while let Some(end) = next.filter(|&e| e <= units) {
            if end > 0 && out.last() != Some(&byte) {
                out.push(byte);
            }
            next = ends.next();
        }
        units += c.len_utf16();
    }
    out
}

/// Left edge of something `width` wide placed with `align` in a window `w` wide.
pub fn line_x(align: Align, w: f32, width: f32) -> f32 {
    match align {
        Align::Left => SIDE,
        Align::Center => (w - width) / 2.0,
        Align::Right => w - SIDE - width,
    }
}

/// The point a line grows and shrinks around, so its aligned edge stays put.
pub fn origin_x(align: Align, w: f32) -> f32 {
    match align {
        Align::Left => SIDE,
        Align::Center => w / 2.0,
        Align::Right => w - SIDE,
    }
}

/// How much of a syllable is sung at `pos_ms`, 0..1.
pub fn sung_fraction(s: &Syl, pos_ms: i64) -> f32 {
    if pos_ms >= s.end_ms {
        1.0
    } else if pos_ms <= s.start_ms {
        0.0
    } else {
        (pos_ms - s.start_ms) as f32 / (s.end_ms - s.start_ms) as f32
    }
}

/// The sung part of a line in UTF-16 positions of its text: everything before the first return value is sung, and the
/// syllable being sung is (start, length, fraction). `lead` is how many leading characters the line text trimmed.
pub fn sung_range(syls: &[Syl], lead: usize, pos_ms: i64) -> (u32, Option<(u32, u32, f32)>) {
    let mut at = -(lead as i64);
    let mut full = 0;
    for s in syls {
        let len = s.text.encode_utf16().count() as i64;
        let f = sung_fraction(s, pos_ms);
        if f < 1.0 {
            return (full, (f > 0.0).then_some((at.max(0) as u32, (len + at.min(0)).max(0) as u32, f)));
        }
        at += len;
        full = at.max(0) as u32;
    }
    (full, None)
}

/// Room around a pre-drawn line for its outline. Whole pixels, so a bitmap drawn at a rounded position lands on the
/// pixel grid and stays as sharp as text.
pub fn margin(s: &Settings) -> f32 {
    (s.style.outline_active.max(s.style.outline_inactive) + 2.0).ceil()
}

/// The preview's clock: the sample line is sung over 2.1 s; the rest of each 3 s loop shows it fully lit.
pub fn preview_ms() -> i64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_millis() as i64 % 3000
}

/// What should be on screen: (lines, whether the overlay shows at all, the lyrics they came from for the credit).
/// `previewing` shows the sample lyrics; `hidden` (paused, or covered by a fullscreen app) shows nothing.
pub fn on_screen(s: &Settings, previewing: bool, hidden: bool) -> (Vec<Shown>, bool, Option<Arc<lyrics::Found>>) {
    let (before, after) = (s.lines_before as usize, s.lines_after as usize);
    let (mut lines, show, found) = if previewing {
        let mut sample: Vec<lrc::Line> = SAMPLE.iter().map(|t| lrc::Line { text: t.to_string(), ..Default::default() }).collect();
        // The current line loops a word wipe (see `preview_ms`) with background vocals, and the next line is a second
        // voice, so those settings are visible while editing.
        let words = SAMPLE[4].split_inclusive(' ').enumerate();
        sample[4].syls = words.map(|(i, w)| lrc::Syl { start_ms: i as i64 * 300, end_ms: i as i64 * 300 + 300, text: w.to_string() }).collect();
        sample[4].bg = vec![lrc::Syl { start_ms: 600, end_ms: 1800, text: "(ooh)".into() }];
        sample[5].second = true;
        (lrc::window(&sample, &[4], before, after), true, None)
    } else {
        let st = SHARED.lock().unwrap();
        match (&st.lyrics, st.playing) {
            (Lyrics::Found(f), true) if !hidden => {
                // Hidden background vocals must not keep a line lit or leave a blank line behind.
                let without;
                let all = if s.show_background { &f.lines } else { without = lrc::without_background(&f.lines); &without };
                let active = lrc::active(all, st.pos_ms() + s.sync_offset_ms as i64);
                (lrc::window(all, &active, before, after), true, Some(f.clone()))
            }
            _ => (Vec::new(), false, None),
        }
    };
    for l in &mut lines {
        profanity::mask_line(&mut l.line, s.profanity);
    }
    (lines, show, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duet_side_mirrors_group_alignment() {
        let mut s = Settings { align: Align::Right, ..Settings::default() };
        assert_eq!(line_align(&s, Group::Current, true), Align::Left);
        assert_eq!(line_align(&s, Group::Current, false), Align::Right);
        s.align = Align::Center;
        assert_eq!(line_align(&s, Group::After, true), Align::Center);
        s.show_advanced = true;
        s.align_after = Align::Left;
        assert_eq!(line_align(&s, Group::After, false), Align::Left);
        assert_eq!(line_align(&s, Group::After, true), Align::Right);
        assert_eq!(line_align(&s, Group::Before, false), Align::Center);
    }

    #[test]
    fn sung_fraction_edges() {
        let s = Syl { start_ms: 1000, end_ms: 2000, text: "a".into() };
        assert_eq!(sung_fraction(&s, 999), 0.0);
        assert_eq!(sung_fraction(&s, 1500), 0.5);
        assert_eq!(sung_fraction(&s, 2000), 1.0);
        let z = Syl { start_ms: 1000, end_ms: 1000, text: "a".into() };
        assert_eq!(sung_fraction(&z, 1000), 1.0);
        assert_eq!(sung_fraction(&z, 999), 0.0);
    }

    #[test]
    fn bitmap_margin_is_whole_pixels() {
        let mut s = Settings::default();
        assert_eq!(margin(&s), 4.0); // default outline 1.5 used to give 3.5 and a half-pixel blur
        s.style.outline_active = 0.0;
        s.style.outline_inactive = 2.5;
        assert_eq!(margin(&s), 5.0);
    }

    #[test]
    fn text_edge_per_alignment() {
        assert_eq!(line_x(Align::Left, 900.0, 300.0), 12.0);
        assert_eq!(line_x(Align::Center, 900.0, 300.0), 300.0);
        assert_eq!(line_x(Align::Right, 900.0, 300.0), 588.0);
    }

    #[test]
    fn utf16_rows_become_byte_offsets() {
        // DirectWrite row lengths include the trailing space.
        assert_eq!(utf16_row_starts("one two three", &[4, 4, 5]), vec![4, 8]);
        assert_eq!(utf16_row_starts("one", &[3]), Vec::<usize>::new());
        // 😀 is two UTF-16 units and four bytes; ñ is one unit and two bytes.
        assert_eq!(utf16_row_starts("a😀 ñb c", &[4, 3, 1]), vec![6, 10]);
        assert_eq!(utf16_row_starts("", &[]), Vec::<usize>::new());
    }

    #[test]
    fn rows_break_where_asked() {
        assert_eq!(break_at("It's not the same place without you", &[32]), "It's not the same place without\nyou");
        assert_eq!(break_at("goodbye-bye-bye", &[12]), "goodbye-bye-\nbye"); // inside a word: nothing dropped
        assert_eq!(break_at("one two three", &[4, 8]), "one\ntwo\nthree");
        assert_eq!(break_at("one two", &[]), "one two");
        assert_eq!(break_at("añb c", &[2, 0, 99]), "añb c"); // not a char boundary, start, past the end
    }

    #[test]
    fn preview_shows_samples_with_a_sung_line() {
        let (lines, show, found) = on_screen(&Settings::default(), true, false);
        assert!(show && found.is_none());
        let cur = lines.iter().find(|l| l.active).expect("an active line");
        assert_eq!(cur.line.text, SAMPLE[4]);
        assert!(!cur.line.syls.is_empty());
    }
}
