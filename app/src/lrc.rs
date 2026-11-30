//! LRC parsing and "which line is active at this position" lookup.

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub t_ms: i64,
    pub text: String,
}

/// Parses `[mm:ss.xx]text` lines. A line may carry several timestamps. Tags such as `[ar:..]` are ignored.
pub fn parse(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for raw in src.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let Some(end) = r.find(']') else { break };
            match stamp(&r[..end]) {
                Some(t) => stamps.push(t),
                None => break, // metadata tag or garbage: stop collecting
            }
            rest = &r[end + 1..];
        }
        let text = rest.trim();
        out.extend(stamps.into_iter().map(|t_ms| Line { t_ms, text: text.to_string() }));
    }
    out.sort_by_key(|l| l.t_ms); // stable: keeps file order for equal stamps
    out
}

fn stamp(s: &str) -> Option<i64> {
    let (m, rest) = s.split_once(':')?;
    let (sec, frac) = rest.split_once(['.', ':']).unwrap_or((rest, ""));
    let (m, sec): (i64, i64) = (m.parse().ok()?, sec.parse().ok()?);
    let ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac[..3].parse::<i64>().ok()?,
    };
    Some(m * 60_000 + sec * 1000 + ms)
}

/// Index of the last line whose start is <= `pos_ms`, or `None` before the first line.
pub fn current_index(lines: &[Line], pos_ms: i64) -> Option<usize> {
    lines.partition_point(|l| l.t_ms <= pos_ms).checked_sub(1)
}

/// The lines to show as (index into `lines`, text, active): `before` lines above and `after` below the active one.
/// The index lets the renderer follow a line while it scrolls.
/// Before the first line nothing is active and the first lines are shown as upcoming. Empty lines become a note
/// when active and are dropped otherwise.
pub fn window(lines: &[Line], idx: Option<usize>, before: usize, after: usize) -> Vec<(usize, String, bool)> {
    let (start, end) = match idx {
        Some(i) => (i.saturating_sub(before), (i + after + 1).min(lines.len())),
        None => (0, (after + 1).min(lines.len())),
    };
    (start..end)
        .filter_map(|j| {
            let active = Some(j) == idx;
            match (lines[j].text.as_str(), active) {
                ("", true) => Some((j, "♪".to_string(), true)),
                ("", false) => None,
                (t, a) => Some((j, t.to_string(), a)),
            }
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

    #[test]
    fn window_around_active_line() {
        let l = parse("[00:01]a
[00:02]b
[00:03]
[00:04]d");
        assert_eq!(window(&l, Some(1), 1, 1), vec![(0, "a".into(), false), (1, "b".into(), true)]); // empty next line dropped
        assert_eq!(window(&l, Some(2), 1, 1), vec![(1, "b".into(), false), (2, "♪".into(), true), (3, "d".into(), false)]);
        assert_eq!(window(&l, None, 1, 1), vec![(0, "a".into(), false), (1, "b".into(), false)]);
        assert_eq!(window(&l, Some(3), 1, 1), vec![(3, "d".to_string(), true)]);
    }
}
