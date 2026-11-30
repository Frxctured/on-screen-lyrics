//! LRC parsing and "which line is active at this position" lookup.

/// One syllable with its sung time. `text` keeps a trailing space where a word ends, so a line's syllables
/// concatenate to its text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Syl {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub t_ms: i64,
    pub text: String,
    /// Word timings; empty for line-synced lyrics.
    pub syls: Vec<Syl>,
    /// Sung by the second voice of a duet.
    pub second: bool,
    /// Background vocals sung with this line.
    pub bg: Vec<Syl>,
}

impl Line {
    pub fn bg_text(&self) -> String {
        self.bg.iter().map(|s| s.text.as_str()).collect::<String>().trim().to_string()
    }

    /// When the last syllable (main or background) ends; `None` for line-synced lyrics.
    pub fn end_ms(&self) -> Option<i64> {
        self.syls.iter().chain(&self.bg).map(|s| s.end_ms).max()
    }
}

/// A line to draw: its index in the lyrics (so the renderer can follow it while it scrolls), the line, and whether it
/// is being sung.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub idx: usize,
    pub line: Line,
    pub active: bool,
}

/// Cache tags written by `lyrics.rs`: second voice (after the timestamps) and a background line (attached to the line
/// above it).
pub const SECOND_TAG: &str = "[osl-v2]";
pub const BG_TAG: &str = "[osl-bg]";

/// Parses `[mm:ss.xx]text` lines. A line may carry several timestamps. Tags such as `[ar:..]` are ignored.
/// Word timings use enhanced-LRC stamps: `<t>seg<t>seg<t>`, where each stamp starts the next segment, the last stamp
/// ends the line, and an empty segment is a pause.
pub fn parse(src: &str) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    // Lines produced by the previous timed source line, which a following background line belongs to.
    let mut last = 0..0;
    for raw in src.lines() {
        let mut rest = raw.trim();
        if let Some(r) = rest.strip_prefix(BG_TAG) {
            let bg = syllables(r);
            for l in &mut out[last.clone()] {
                l.bg = bg.clone();
            }
            continue;
        }
        let mut stamps = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let Some(end) = r.find(']') else { break };
            match stamp(&r[..end]) {
                Some(t) => stamps.push(t),
                None => break, // metadata tag or garbage: stop collecting
            }
            rest = &r[end + 1..];
        }
        if stamps.is_empty() {
            continue;
        }
        let second = rest.starts_with(SECOND_TAG);
        let rest = rest.strip_prefix(SECOND_TAG).unwrap_or(rest).trim();
        let syls = syllables(rest);
        let text = if syls.is_empty() { rest.to_string() } else { syls.iter().map(|s| s.text.as_str()).collect::<String>().trim().to_string() };
        last = out.len()..out.len() + stamps.len();
        out.extend(stamps.into_iter().map(|t_ms| Line { t_ms, text: text.clone(), syls: syls.clone(), second, bg: Vec::new() }));
    }
    out.sort_by_key(|l| l.t_ms); // stable: keeps file order for equal stamps
    out
}

/// `<t>seg<t>seg<t>` to syllables. Anything malformed gives no syllables, so the text is shown as it is.
fn syllables(s: &str) -> Vec<Syl> {
    let mut parts: Vec<(i64, &str)> = Vec::new();
    let mut rest = s.trim_start();
    while let Some(r) = rest.strip_prefix('<') {
        let Some(end) = r.find('>') else { return Vec::new() };
        let Some(t) = stamp(&r[..end]) else { return Vec::new() };
        let r = &r[end + 1..];
        let seg_end = r.find('<').unwrap_or(r.len());
        parts.push((t, &r[..seg_end]));
        rest = &r[seg_end..];
    }
    if !rest.is_empty() {
        return Vec::new();
    }
    parts
        .iter()
        .enumerate()
        .filter(|(_, (_, seg))| !seg.is_empty())
        .map(|(i, (t, seg))| Syl { start_ms: *t, end_ms: parts.get(i + 1).map_or(*t, |p| p.0).max(*t), text: seg.to_string() })
        .collect()
}

fn stamp(s: &str) -> Option<i64> {
    let (m, rest) = s.split_once(':')?;
    let (sec, frac) = rest.split_once(['.', ':']).unwrap_or((rest, ""));
    let (m, sec): (i64, i64) = (m.parse().ok()?, sec.parse().ok()?);
    let ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac.get(..3)?.parse::<i64>().ok()?, // `get`: a hand-edited cache may put a multi-byte char here
    };
    m.checked_mul(60_000)?.checked_add(sec.checked_mul(1000)?)?.checked_add(ms)
}

/// Index of the last line whose start is <= `pos_ms`, or `None` before the first line.
pub fn current_index(lines: &[Line], pos_ms: i64) -> Option<usize> {
    lines.partition_point(|l| l.t_ms <= pos_ms).checked_sub(1)
}

/// The lines being sung, in lyric order: the last started line (it stays lit until the next one starts), plus the
/// line before it while its syllables still run, so overlapping lines are current together. At most two, as
/// `Settings::window_rect` reserves room for; a far-off line with a bad end time cannot stretch the window.
pub fn active(lines: &[Line], pos_ms: i64) -> Vec<usize> {
    let Some(cur) = current_index(lines, pos_ms) else { return Vec::new() };
    let prev = cur.checked_sub(1).filter(|&i| lines[i].end_ms().is_some_and(|e| pos_ms < e));
    prev.into_iter().chain([cur]).collect()
}

/// The lines with their background vocals removed, for when those are hidden: a line with only background vocals is
/// then empty and follows the empty-line rule of `window`.
pub fn without_background(lines: &[Line]) -> Vec<Line> {
    lines.iter().map(|l| Line { bg: Vec::new(), ..l.clone() }).collect()
}

/// The lines to show: `before` lines above the first active one and `after` below the last.
/// Before the first line nothing is active and the first lines are shown as upcoming. Empty lines become a note
/// when active and are dropped otherwise, unless they carry background vocals.
pub fn window(lines: &[Line], active: &[usize], before: usize, after: usize) -> Vec<Shown> {
    let (start, end) = match (active.first(), active.last()) {
        (Some(a), Some(b)) => (a.saturating_sub(before), (b + after + 1).min(lines.len())),
        _ => (0, (after + 1).min(lines.len())),
    };
    (start..end)
        .filter_map(|j| {
            let is_active = active.contains(&j);
            let mut line = lines[j].clone();
            if line.text.is_empty() && line.bg.is_empty() {
                if !is_active {
                    return None;
                }
                line.text = "♪".to_string();
            }
            Some(Shown { idx: j, line, active: is_active })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "[ar:Someone]\n[ti:Song]\n[00:01.50]first\n[00:05.00]second\n[01:00.5][00:10.25]chorus\n[00:20]\nnot a lyric line\n";

    #[test]
    fn parses_stamps_multi_stamps_and_ignores_tags() {
        let l = parse(SRC);
        let got: Vec<(i64, &str)> = l.iter().map(|x| (x.t_ms, x.text.as_str())).collect();
        assert_eq!(got, vec![(1500, "first"), (5000, "second"), (10250, "chorus"), (20000, ""), (60500, "chorus")]);
    }

    #[test]
    fn fraction_widths() {
        assert_eq!(stamp("00:01.5"), Some(1500));
        assert_eq!(stamp("00:01.50"), Some(1500));
        assert_eq!(stamp("00:01.500"), Some(1500));
        assert_eq!(stamp("ar:foo"), None);
    }

    #[test]
    fn active_line_lookup() {
        let l = parse(SRC);
        assert_eq!(current_index(&l, 0), None);
        assert_eq!(current_index(&l, 1500), Some(0));
        assert_eq!(current_index(&l, 4999), Some(0));
        assert_eq!(current_index(&l, 5000), Some(1));
        assert_eq!(current_index(&l, 999_999), Some(4));
        assert_eq!(current_index(&[], 10), None);
    }

    fn shown(v: &[Shown]) -> Vec<(usize, &str, bool)> {
        v.iter().map(|s| (s.idx, s.line.text.as_str(), s.active)).collect()
    }

    fn syls(l: &Line) -> Vec<(i64, i64, &str)> {
        l.syls.iter().map(|s| (s.start_ms, s.end_ms, s.text.as_str())).collect()
    }

    #[test]
    fn window_around_active_line() {
        let l = parse("[00:01]a
[00:02]b
[00:03]
[00:04]d");
        assert_eq!(shown(&window(&l, &[1], 1, 1)), vec![(0, "a", false), (1, "b", true)]); // empty next line dropped
        assert_eq!(shown(&window(&l, &[2], 1, 1)), vec![(1, "b", false), (2, "♪", true), (3, "d", false)]);
        assert_eq!(shown(&window(&l, &[], 1, 1)), vec![(0, "a", false), (1, "b", false)]);
        assert_eq!(shown(&window(&l, &[3], 1, 1)), vec![(3, "d", true)]);
    }

    #[test]
    fn plain_lrc_unchanged() {
        for l in parse(SRC) {
            assert!(l.syls.is_empty() && l.bg.is_empty() && !l.second);
        }
    }

    #[test]
    fn syllables_with_gap_roundtrip() {
        let l = parse("[00:03.57][osl-v2]<00:03.57>Hel<00:03.80>lo <00:04.10>world <00:04.40><00:04.60>again<00:05.00>");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].text, "Hello world again");
        assert!(l[0].second);
        assert_eq!(syls(&l[0]), vec![(3570, 3800, "Hel"), (3800, 4100, "lo "), (4100, 4400, "world "), (4600, 5000, "again")]);
        assert_eq!(l[0].end_ms(), Some(5000));
    }

    #[test]
    fn background_attaches_and_bg_only_line_kept() {
        let l = parse("[00:03.57]\n[osl-bg]<00:03.57>Ooh, <00:04.75>ooh<00:06.09>");
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].text.as_str(), l[0].bg_text().as_str()), ("", "Ooh, ooh"));
        assert_eq!(l[0].end_ms(), Some(6090));
        assert_eq!(shown(&window(&l, &[0], 1, 1)), vec![(0, "", true)]);
        assert_eq!(shown(&window(&l, &[], 1, 1)), vec![(0, "", false)]);
    }

    #[test]
    fn overlapping_lines_both_active() {
        let l = parse("[00:01.00]<00:01.00>a<00:03.00>\n[00:02.00]<00:02.00>b<00:04.00>");
        assert_eq!(active(&l, 2500), vec![0, 1]);
        assert_eq!(active(&l, 3500), vec![1]);
        let plain = parse(SRC);
        assert_eq!(active(&plain, 5000), vec![1]);
        assert_eq!(active(&plain, 0), Vec::<usize>::new());
    }

    #[test]
    fn gap_keeps_last_line_lit() {
        let l = parse("[00:01.00]<00:01.00>a<00:02.00>\n[00:05.00]<00:05.00>b<00:06.00>");
        assert_eq!(active(&l, 3000), vec![0]);
    }

    #[test]
    fn malformed_stamps_do_not_panic() {
        let _ = parse("[00:01.00]<00:0x.00>a<>b<00:02");
        let _ = parse("[osl-bg]<99:99.99>");
        let _ = parse("[00:01.00][osl-v2]<00:01.00>");
        assert_eq!(stamp("00:01.a€"), None);
        assert_eq!(stamp("00:01.€"), None);
        assert_eq!(stamp("99999999999999999:00"), None);
        assert_eq!(stamp("00:9223372036854775807"), None);
        let _ = parse("[00:01.a€]x\n[00:01.00]<00:01.a€>a<00:02.00>\n[99999999999999999:00]y");
    }

    #[test]
    fn far_off_running_line_does_not_stay_current() {
        // Line 0 claims to run for an hour; only the line right before the current one may stay lit with it.
        let l = parse("[00:01.00]<00:01.00>a<59:00.00>\n[00:02.00]b\n[00:03.00]c\n[00:04.00]d");
        assert_eq!(active(&l, 1500), vec![0]);
        assert_eq!(active(&l, 2500), vec![0, 1]);
        assert_eq!(active(&l, 4500), vec![3]);
        assert_eq!(shown(&window(&l, &active(&l, 4500), 1, 1)), vec![(2, "c", false), (3, "d", true)]);
    }

    #[test]
    fn hidden_background_lines_follow_empty_rule() {
        let l = without_background(&parse("[00:01.00]a\n[00:03.57]\n[osl-bg]<00:03.57>Ooh, <00:04.75>ooh<00:06.09>\n[00:07.00]b"));
        assert!(l.iter().all(|x| x.bg.is_empty()));
        assert_eq!(shown(&window(&l, &active(&l, 1500), 0, 2)), vec![(0, "a", true), (2, "b", false)]);
        assert_eq!(shown(&window(&l, &active(&l, 4000), 0, 2)), vec![(1, "♪", true), (2, "b", false)]);
    }
}
