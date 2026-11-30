# Spicy-style Lyrics Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Word-by-word fill, duet sides, background vocals, glow, alignment and a profanity filter in the overlay.

**Architecture:** Spicy syllable data is kept end to end: `lyrics.rs` writes it into the cached LRC text as enhanced
stamps plus `[osl-...]` tags, `lrc.rs` parses it into richer `Line`s and picks the set of current lines,
`profanity.rs` masks text at display time, and `gfx.rs` draws per-line alignment, wipe, glow and background lines.
New settings live in `core/src/lib.rs` and get controls in `settings/src/main.ts`.

**Tech Stack:** Rust 2024 workspace (`app`, `lyrics-core`, `settings-app`), `windows` 0.62 Direct2D/DirectWrite,
`ureq`, `serde_json`; Tauri 2 + TypeScript settings UI.

**Spec:** `docs/superpowers/specs/2026-11-30-spicy-style-lyrics-design.md`

## Global Constraints

- Tests: `cargo test -p app -p lyrics-core` (what CI runs). Build check: `cargo build -p app` and `cd settings && npm run build`.
- Every new setting has a serde default and is clamped/validated in `Settings::sanitize`; old `settings.json` must load.
- Defaults reproduce today's look: `align` center, `second_voice_color` empty, `glow_opacity` 0, `profanity` off.
- One new song costs at most 2 Spicy requests; cached songs none; no Spicy request while `SPICY_BLOCKED_UNTIL` holds.
- Spicy results and "no lyrics" expire after 30 days (`MAX_AGE`). LRCLIB results are looked up again after 7 days
  (`LRCLIB_RETRY`) while a Spicy key is built in, and still shown if that lookup fails; without a key they never expire.
- Idle and line-only playback must not render per frame; only current word-synced lines cause per-frame redraws.
- Outline keeps skipping colour-font (emoji) glyph runs. Respect `client_animations()` (no motion when off).
- Commits as the existing git identity; never commit `examples_priv/` or `.env`.

## Review Focus

1. Old cache files and plain LRCLIB LRC (no `<..>` stamps, no `[osl-` tags) must parse exactly as before → test in Task 2.
2. A Spicy line with empty Lead and only Background must show the small line, never "♪" → tests in Tasks 2 and 3.
3. Profanity masking must keep char count per syllable, including non-ASCII letters and words split across syllables ("fuck"+"ing") → test in Task 4.
4. Syllable gaps (end < next start) and held notes must survive the cache round-trip → test in Task 2.
5. Malformed `<..>` stamps or `[osl-` tags from a hand-edited cache must not panic → test in Task 2.

---

### Task 1: New settings in core

**Files:**
- Modify: `core/src/lib.rs`

**Interfaces:**
- Produces (all `Serialize/Deserialize`, kebab/lowercase like existing enums, `#[serde(default)]`):
  - `pub enum Align { Left, #[default] Center, Right }` with `pub fn mirrored(self) -> Align` (Left<->Right, Center stays).
  - `pub enum Highlight { #[default] Word, Line }`
  - `pub enum Profanity { #[default] Off, First, FirstLast }` (serde `"off" | "first" | "first-last"`).
  - `Settings` fields: `align: Align`, `align_before: Align`, `align_current: Align`, `align_after: Align`,
    `show_advanced: bool` (false), `highlight: Highlight`, `show_background: bool` (true), `profanity: Profanity`.
  - `Style` fields: `second_voice_color: String` (""), `wipe_softness: f32` (8.0), `glow_color: String` ("#FFFFFF"),
    `glow_size: f32` (8.0), `glow_opacity: f32` (0.0).
  - `pub const BG_SCALE: f32 = 0.8;` (background font size = `inactive_size * BG_SCALE`).

- [ ] **Step 1: Write failing tests** in the existing `tests` module:
  - `new_fields_default_to_todays_look`: `Settings::default()` has `align == Align::Center`, all three group aligns Center, `style.second_voice_color == ""`, `style.glow_opacity == 0.0`, `profanity == Profanity::Off`, `show_background`, `highlight == Highlight::Word`.
  - `sanitize_new_fields`: `second_voice_color = "nope"` → `""`; `"#12ab34"` kept; `glow_color = "x"` → `"#FFFFFF"`; `wipe_softness = 1e9` → `40.0`; `glow_size = -1.0` → `0.0`; `glow_opacity = f32::NAN` → `0.0`.
  - `presets_keep_alignment_and_filter`: base with `align = Right`, `align_after = Left`, `show_advanced = true`, `profanity = First`, `highlight = Line`, `show_background = false`; every preset keeps all six, plus `second_voice_color`, `wipe_softness`, `glow_color`, `glow_size` and `glow_opacity`. Extend `every_preset_is_valid_and_keeps_non_look_settings` rather than duplicating its loop.
  - `background_room_in_window`: `window_rect(1920,1200).h` with `show_background = true` is greater than with `false`.
  - `old_json_loads`: `serde_json::from_str::<Settings>(r#"{"style":{"active_color":"#FF0000"}}"#)` ok and new fields equal defaults.
  - `align_mirror`: `Left.mirrored() == Right`, `Center.mirrored() == Center`.
- [ ] **Step 2: Run** `cargo test -p lyrics-core` → FAIL (types missing).
- [ ] **Step 3: Implement.** Clamps: `wipe_softness` 0..40, `glow_size` 0..40, `glow_opacity` 0..1. `second_voice_color` valid hex or `""`. `with_preset` keeps the six non-style fields (they are outside `Style`, so `..self.clone()` already does) and copies the five style fields above from the current style. Choice fields (`Align`, `Highlight`, `Profanity`, `Anchor`, `Unit`) use `deserialize_with = "or_default"`, so an unknown value resets only that field (test `bad_choice_resets_only_that_setting`). `window_rect`: current-line rows become `2 * row(active_size)` (two overlapping current lines), and when `show_background` add `(lines + 2) * (inactive_size * BG_SCALE * 1.4 + GAP)`; keep the existing comment style explaining the terms.
- [ ] **Step 4: Run** `cargo test -p lyrics-core` → PASS, and `cargo test -p app` still compiles/passes.
- [ ] **Step 5: Commit** `feat(core): settings for alignment, duets, word fill, glow, profanity filter`.

### Task 2: Rich lines in `lrc.rs`

**Files:**
- Modify: `app/src/lrc.rs`

**Interfaces:**
- Produces:
  - `pub struct Syl { pub start_ms: i64, pub end_ms: i64, pub text: String }` — `text` keeps its trailing space when the word ends there, so concatenated syllables equal the line text.
  - `pub struct Line { pub t_ms: i64, pub text: String, pub syls: Vec<Syl>, pub second: bool, pub bg: Vec<Syl> }` (derive `Default`).
  - `impl Line { pub fn bg_text(&self) -> String; pub fn end_ms(&self) -> Option<i64> /* max end over syls and bg, None if no syls and no bg */ }`
  - `pub struct Shown { pub idx: usize, pub line: Line, pub active: bool }` (derive `Clone, PartialEq, Debug`).
  - `pub fn active(lines: &[Line], pos_ms: i64) -> Vec<usize>`: the `current_index` line, plus the line right before it while `pos < end_ms`. At most two, sorted; an earlier line is never kept, so a bad end time cannot stretch the window.
  - `pub fn without_background(lines: &[Line]) -> Vec<Line>`: `main.rs` applies it before `active` when `show_background` is off, so background-only lines follow the empty-line rule.
  - `pub fn window(lines: &[Line], active: &[usize], before: usize, after: usize) -> Vec<Shown>`: range `min(active)-before ..= max(active)+after`; with no active line, the first `after+1` lines. Empty-text line: kept when it has `bg`; else "♪" when active, dropped otherwise (today's rule).
  - `current_index` stays as is.
- Cache text format (pinned here so Task 3 writes what this parses):
  - Main line: `[mm:ss.xx]` stamps, then optional `[osl-v2]` (second voice), then text. Syllable form: `<mm:ss.xx>seg<mm:ss.xx>seg...<mm:ss.xx>`; each stamp starts the following segment, the last stamp is the end. An empty segment between two stamps is a gap (previous syllable ends at the first of the two stamps).
    Example: `[00:03.57][osl-v2]<00:03.57>Hel<00:03.80>lo <00:04.10>world<00:04.40><00:04.60>again<00:05.00>`
  - Background: the next line `[osl-bg]<mm:ss.xx>...` (same syllable form) attaches to the previous timed line.
  - Line text = concatenation of syllable segments (trimmed); lines without `<` stamps behave as today.

- [ ] **Step 1: Write failing tests** (update existing tests for the new `window` signature):
  - `plain_lrc_unchanged`: existing `SRC` gives the same `(t_ms, text)` list, all `syls`/`bg` empty, `second == false`.
  - `syllables_with_gap_roundtrip`: the example above parses to text `"Hello world again"`, syls `[(3570,3800,"Hel"),(3800,4100,"lo "),(4100,4400,"world"),(4600,5000,"again")]`, `second == true`.
  - `background_attaches_and_bg_only_line_kept`: `"[00:03.57]\n[osl-bg]<00:03.57>Ooh, <00:04.75>ooh<00:06.09>"` → one line, text `""`, `bg_text() == "Ooh, ooh"`; `window(&l, &[0], 1, 1)` keeps it with its text `""` (no "♪").
  - `overlapping_lines_both_active`: line A syls 1000..3000, line B syls 2000..4000 → `active(&l, 2500) == [0,1]`, `active(&l, 3500) == [1]`; line-only lyrics `active` equals `current_index` as a one-element vec.
  - `gap_keeps_last_line_lit`: line A ends 2000, B starts 5000 → `active(&l, 3000) == [0]`.
  - `malformed_stamps_do_not_panic`: `"[00:01.00]<00:0x.00>a<>b<00:02"` and `"[osl-bg]<99:99.99>"` alone parse without panic (result content unspecified beyond not panicking); `stamp` returns `None` for a multi-byte char in the fraction and for values that overflow `i64`.
  - `far_off_running_line_does_not_stay_current` and `hidden_background_lines_follow_empty_rule`.
- [ ] **Step 2: Run** `cargo test -p app lrc` → FAIL.
- [ ] **Step 3: Implement** in `lrc.rs`, reusing `stamp()` for `<..>` contents. Update callers in `main.rs` (`refresh`, `SAMPLE` construction with `..Default::default()`) and `gfx.rs` (`set_lines(Vec<Shown>)`, `Gfx::lines: Vec<Shown>`, `LineView` compares `line`, not `text`) so the crate builds; rendering keeps using `line.text` until Task 5.
- [ ] **Step 4: Run** `cargo test -p app` → PASS; `cargo build -p app` OK.
- [ ] **Step 5: Commit** `feat(lrc): syllable timings, second voice and background lines`.

### Task 3: Spicy first, syllables into the cache

**Files:**
- Modify: `app/src/lyrics.rs`, `README.md` (How it works: source order)

**Interfaces:**
- Consumes: cache text format from Task 2.
- Produces:
  - `fn spicy(t) -> Result<Option<(String, bool)>, ()>` — LRC text and `word_synced` (Body `Type == "Syllable"`).
  - `fn spicy_to_lrc(b: &Value) -> Option<(String, bool)>`.
  - `fn pick(spicy: Result<Option<(String, bool)>, ()>, lrclib: impl FnOnce() -> Result<Option<String>, ()>) -> Option<(String, bool /*cache it*/)>`: rules below. `None` = temporary failure, show nothing, cache nothing.
  - `pub fn fetch(t: &Track) -> Found` unchanged signature.

`pick` rules:

| Spicy | LRCLIB | Result | Cache |
|---|---|---|---|
| Ok(Some(word)) | not asked | Spicy | yes |
| Ok(Some(line-only)) | Ok(Some) | LRCLIB | yes |
| Ok(Some(line-only)) | Ok(None) / Err | Spicy | yes |
| Ok(None) | Ok(Some) | LRCLIB | yes |
| Ok(None) | Ok(None) | "" (no lyrics) | yes |
| Ok(None) | Err | — | no (None) |
| Err | Ok(Some) | LRCLIB | **no** |
| Err | Ok(None) / Err | — | no (None) |

- [ ] **Step 1: Write failing tests:**
  - Update `spicy_syllable_lyrics_become_lrc_with_credit` to also assert syls of "Hello" are `[(1500,?,"Hel"),(…,"lo ")]` using `EndTime`s added to the fixture, and `word_synced == true`.
  - `spicy_duet_and_background`: fixture with `OppositeAligned: true`, empty `Lead.Syllables`, `Background` with two syllables (values from the spec's JSON) → one line, `second`, text `""`, `bg_text() == "Ooh, ooh"`, bg syl ends `[4754, 6092]`.
  - `spicy_line_type_reads_side`: `Type: "Line"` item with `OppositeAligned: true` → `second == true`, `word_synced == false`.
  - `pick_table`: one assert per table row above (closures return the row's LRCLIB value; the "not asked" row uses a closure that panics).
- [ ] **Step 2: Run** `cargo test -p app lyrics` → FAIL.
- [ ] **Step 3: Implement.** Syllable end stamp: write a gap (`<end><nextstart>`) only when `next.start - end >= 10 ms`. `Background` entries: concatenate all entries' syllables. Cache dir becomes `cache2`; on first `cache_file` call remove the old `cache` dir with `remove_dir_all` (ignore errors). Credit tag = Spicy for the expiry rule; `cache_state` decides expiry and stale fallback (test `cache_expiry`).
- [ ] **Step 4: Run** `cargo test -p app` → PASS.
- [ ] **Step 5: Manual check:** `cargo run -p app --bin fake_player -- "Lady Gaga" "Die With A Smile" "Die With A Smile" 252 0` with the overlay running; with `LY_DEBUG=1`, the new file in `%LOCALAPPDATA%\OnScreenLyrics\cache2` contains `<` stamps, `[osl-v2]` and `[osl-bg]`.
- [ ] **Step 6: Commit** `feat(lyrics): prefer Spicy word-synced lyrics, keep syllables, duets and background vocals`.

### Task 4: Profanity filter

**Files:**
- Create: `app/profanity.txt`, `app/src/profanity.rs`
- Modify: `app/src/main.rs` (mod + apply in `refresh`), `README.md` (section "Profanity list": edit `app/profanity.txt`, one word per line, `*` suffix for stems, open a PR)

**Interfaces:**
- Consumes: `lrc::Line`, `lyrics_core::Profanity`.
- Produces: `pub fn mask(text: &str, mode: Profanity) -> String`; `pub fn mask_line(l: &mut Line, mode: Profanity)` (masks `text`, `syls`, `bg`; syllable texts get the masked chars of their own char range, so per-syllable char counts never change).

- [ ] **Step 1: Write failing tests:**
  - `list_is_well_formed`: every non-comment, non-blank entry of `include_str!("../profanity.txt")` is lowercase, has no whitespace, and `*` appears at most once and only at the end.
  - `masks_modes`: with `fuck*` and `ass` in the list: `mask("Fuck, yes", First) == "F***, yes"`, `mask("fucking", FirstLast) == "f*****g"`, `mask("class ass", First) == "class a**"`, `mask("x", Off) == "x"`.
  - `mask_line_keeps_syllable_lengths`: line with syls `"fu"`,`"cking "`,`"hell"` → syl texts `"f*"`,`"****g "` (FirstLast) etc., char counts equal to input per syllable, and `text` equals the concatenation.
  - `non_ascii_safe`: `mask("Scheiße fuck", First)` does not panic and keeps `"Scheiße"`.
- [ ] **Step 2: Run** `cargo test -p app profanity` → FAIL.
- [ ] **Step 3: Implement.** Word = maximal run of `char::is_alphanumeric`; match lowercase against exact entries or `stem*` prefix entries. File header (in `#` comments) explains the format. Initial list: common English profanity (builder's choice). In `refresh`, apply `mask_line` to each `Shown.line` when `settings.profanity != Off`.
- [ ] **Step 4: Run** `cargo test -p app` → PASS.
- [ ] **Step 5: Commit** `feat: optional profanity filter with an editable word list`.

### Task 5: Alignment, duet sides, second voice colour

**Files:**
- Modify: `app/src/gfx.rs`

**Interfaces:**
- Consumes: `Shown`, `Align`, `Settings` fields from Task 1.
- Produces (pure, tested): `fn line_align(s: &Settings, group: Group, second: bool) -> Align` with `enum Group { Before, Current, After }` (second voice → `mirrored()`); `fn line_x(align: Align, w: f32, text_w: f32) -> f32` (left edge of the drawn text: Left → `SIDE`, Center → `(w - text_w)/2`, Right → `w - SIDE - text_w`).

- [ ] **Step 1: Write failing tests** in a `#[cfg(test)] mod tests` in `gfx.rs`: `line_align` for Right + second → Left, Center + second → Center, advanced `align_after = Left` + Group::After → Left; `line_x` for each align with `w = 900, text_w = 300` → `12, 300, 588`.
- [ ] **Step 2: Run** `cargo test -p app gfx` → FAIL.
- [ ] **Step 3: Implement.** Layout text alignment per line from `line_align` (DirectWrite `SetTextAlignment` on the layout, not the shared format). Scale matrix origin becomes the aligned edge (left edge for Left, centre for Center, right edge for Right) instead of `w/2`. `LineView.from/to` gain x (eased with y; the "enters from where it would have been" shift stays vertical only). Second-voice lines use `second_voice_color` for both passes when non-empty. Pre-drawn bitmaps (`line_bitmaps`) must respect the alignment too.
- [ ] **Step 4: Run** `cargo test -p app` → PASS. Manual: `cargo run -p app --bin send_settings -- <json with "align":"right"> 10` shows right-aligned preview; Task 3's duet song shows sides mirrored.
- [ ] **Step 5: Commit** `feat(overlay): text alignment, duet sides and second voice colour`.

### Task 6: Word fill, several current lines, glow

**Files:**
- Modify: `app/src/gfx.rs`, `app/src/main.rs`

**Interfaces:**
- Consumes: `Shown.active` (several may be true), `Line.syls`, `Style.wipe_softness/glow_*`, `Settings.highlight`.
- Produces: `pub fn set_pos(&mut self, pos_ms: i64)`; `pub fn animating(&self) -> bool` also true while any active line has syls, `highlight == Word`, and `pos` is inside that line's `t_ms..end_ms`. Pure, tested: `fn sung_fraction(s: &Syl, pos_ms: i64) -> f32` (0 before start, 1 at/after end, linear between).

- [ ] **Step 1: Write failing test** `sung_fraction_edges`: `Syl{1000,2000}` at 999 → 0, 1500 → 0.5, 2000 → 1, zero-length syl at its start → 1.
- [ ] **Step 2: Run** `cargo test -p app gfx` → FAIL.
- [ ] **Step 3: Implement.**
  - `retarget`: every `active` line gets `to[1] = 1.0`; the newest active line is the scroll anchor.
  - Wipe: for active lines with syls and `highlight == Word`, draw sung part at `active_opacity` and the rest at `inactive_opacity`, same colour, no line blur, no inactive shadow. Per syllable use `IDWriteTextLayout::HitTestTextRange` rects and a linear gradient opacity mask whose edge is `wipe_softness` px wide at `sung_fraction`. Only these lines are redrawn per frame; others keep the cached passes.
  - Glow: second `CLSID_D2D1Shadow` on the sung-part image, offset 0, colour `glow_color`, std `glow_size/2`, opacity `glow_opacity`; skipped entirely at opacity 0. With line highlight it covers the whole current line.
  - `main.rs`: `draw` calls `gfx.set_pos(pos)` first (`pos = SHARED.pos_ms() + sync_offset_ms`, or the preview clock); `refresh` uses `lrc::active` + new `window`.
- [ ] **Step 4: Run** `cargo test -p app` → PASS. Manual with the duet song: words wipe, overlapping lines both lit, glow at `glow_opacity` 0.6 follows the wipe; Task Manager shows no per-frame CPU when paused or on an LRCLIB-only song.
- [ ] **Step 5: Commit** `feat(overlay): word-by-word fill, overlapping current lines, glow`.

### Task 7: Background lines

**Files:**
- Modify: `app/src/gfx.rs`

**Interfaces:**
- Consumes: `Line.bg`, `Settings.show_background`, `BG_SCALE`.

- [ ] **Step 1: Implement.** `LineView` gets an optional background layout (`inactive_size * BG_SCALE`, inactive weight) placed directly under the line, same alignment; its height adds to the line's height in `retarget` and the glass extent. Opacity: `inactive_opacity` unsung, `0.7 * active_opacity` sung, with its own wipe from `bg` syls when the line is active. Hidden when `show_background` is false. A line with empty `text` and `bg` has main height 0.
- [ ] **Step 2: Run** `cargo test -p app` → PASS. Manual: "Ooh, ooh" at the song start shows as a small line on the second-voice side, no "♪".
- [ ] **Step 3: Commit** `feat(overlay): background vocal lines`.

### Task 8: Settings UI, preview, docs

**Files:**
- Modify: `settings/src/main.ts`, `app/src/main.rs` (`SAMPLE` preview), `README.md`

**Interfaces:**
- Consumes: all Task 1 field names.

- [ ] **Step 1: Implement UI** with existing helpers (`segRow`, `switchRow`, `colorRow`, `sliderRow`):
  - Position page: `segRow` "Alignment" (Left/Centre/Right) setting `align` and, unless `show_advanced`, all three group aligns; `switchRow` "Show advanced options" (rerender); when on, three `segRow`s "Align lines before / Align current line / Align lines after" (the Text page already uses "Lines before" / "Lines after" for line counts).
  - Text page, Color group: "Second voice" colour with a reset button that sets `""` (picker shows `active_color` while empty). New "Lyrics" group: `segRow` "Highlight" (Word by word / Whole line), `sliderRow` "Wipe softness" 0..40 px, `switchRow` "Show background vocals".
  - Effects page: "Glow" group: colour, "Strength" 0..100 % (`glow_opacity`, scale 100), "Size" 0..40 px.
  - General page: `segRow` "Profanity filter" (Off / f*** / f**k) with help "Masks swear words from a built-in list."
  - Wizard step "Play a song": text mentions Spicy Lyrics and LRCLIB.
- [ ] **Step 2: Preview sample** in `main.rs`: line 4 gets synthetic syls looping every 3 s (preview clock = `Instant` since preview start, mod 3000), line 5 is `second`, line 4 has a short `bg` ("(ooh)"), so alignment, second colour, wipe, glow and background are visible while editing.
- [ ] **Step 3: README:** How it works says Spicy Lyrics first for word-synced lyrics, then LRCLIB; features list mentions word fill, duets, background vocals, glow, profanity filter.
- [ ] **Step 4: Run** `cd settings && npm run build` OK; `cargo test -p app -p lyrics-core` PASS. Manual: open settings, change each new control, overlay preview reacts; reset buttons hide when values equal the preset baseline.
- [ ] **Step 5: Commit** `feat(settings): controls for alignment, duets, word fill, glow and profanity filter`.
