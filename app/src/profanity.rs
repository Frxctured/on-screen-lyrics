//! Optional masking of swear words, from the built-in list in `app/profanity.txt`.
use crate::lrc::{Line, Syl};
use lyrics_core::Profanity;
use std::sync::LazyLock;

/// (word, matches longer words starting with it)
static LIST: LazyLock<Vec<(String, bool)>> = LazyLock::new(|| {
    include_str!("../profanity.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|e| (e.trim_end_matches('*').to_string(), e.ends_with('*')))
        .collect()
});

fn listed(word: &str) -> bool {
    let w = word.to_lowercase();
    LIST.iter().any(|(e, stem)| if *stem { w.starts_with(e.as_str()) } else { w == *e })
}

/// Masks listed words, keeping their first (and with `FirstLast` their last) letter. The character count never
/// changes, so word timings still line up.
pub fn mask(text: &str, mode: Profanity) -> String {
    if mode == Profanity::Off {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let end = (i..chars.len()).find(|&j| !chars[j].is_alphanumeric()).unwrap_or(chars.len());
        let word = &chars[i..end];
        if listed(&word.iter().collect::<String>()) {
            let n = word.len();
            for (k, c) in word.iter().enumerate() {
                let keep = k == 0 || (mode == Profanity::FirstLast && k == n - 1 && n >= 3);
                out.push(if keep { *c } else { '*' });
            }
        } else {
            out.extend(word);
        }
        i = end;
    }
    out
}

/// Masks syllables as one text so words split across syllables are found, then hands each syllable back its own
/// characters.
fn mask_syls(syls: &mut [Syl], mode: Profanity) {
    let masked: Vec<char> = mask(&syls.iter().map(|s| s.text.as_str()).collect::<String>(), mode).chars().collect();
    let mut at = 0;
    for s in syls {
        let n = s.text.chars().count();
        s.text = masked[at..at + n].iter().collect();
        at += n;
    }
}

pub fn mask_line(l: &mut Line, mode: Profanity) {
    if mode == Profanity::Off {
        return;
    }
    l.text = mask(&l.text, mode);
    mask_syls(&mut l.syls, mode);
    mask_syls(&mut l.bg, mode);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyrics_core::Profanity::*;

    #[test]
    fn list_is_well_formed() {
        for e in include_str!("../profanity.txt").lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            assert_eq!(e, e.to_lowercase(), "entry {e:?} must be lowercase");
            assert!(!e.contains(char::is_whitespace), "entry {e:?} has whitespace");
            assert!(!e.trim_end_matches('*').contains('*') && e.matches('*').count() <= 1, "entry {e:?}: `*` only once, at the end");
            assert!(e.trim_end_matches('*').chars().all(char::is_alphanumeric), "entry {e:?} must be letters only");
        }
    }

    #[test]
    fn masks_modes() {
        assert_eq!(mask("Fuck, yes", First), "F***, yes");
        assert_eq!(mask("fucking", FirstLast), "f*****g");
        assert_eq!(mask("class ass", First), "class a**");
        assert_eq!(mask("fuck", Off), "fuck");
    }

    #[test]
    fn mask_line_keeps_syllable_lengths() {
        let syl = |t: &str| Syl { text: t.into(), ..Default::default() };
        let mut l = Line { text: "fucking hell".into(), syls: vec![syl("fu"), syl("cking "), syl("hell")], ..Default::default() };
        let before: Vec<usize> = l.syls.iter().map(|s| s.text.chars().count()).collect();
        mask_line(&mut l, FirstLast);
        let after: Vec<usize> = l.syls.iter().map(|s| s.text.chars().count()).collect();
        assert_eq!(before, after);
        assert_eq!(l.syls[0].text, "f*");
        assert_eq!(l.syls[1].text, "****g ");
        assert_eq!(l.text, "f*****g hell");
    }

    #[test]
    fn harmless_words_not_masked() {
        assert_eq!(mask("Arsenal arsenic prickly prick cock back the pistol", First), "Arsenal arsenic prickly prick cock back the pistol");
        assert_eq!(mask("arse arses arseholes cocksucker", First), "a*** a**** a******** c*********");
    }

    #[test]
    fn non_ascii_safe() {
        assert_eq!(mask("Scheiße fuck", First), "Scheiße f***");
    }
}
