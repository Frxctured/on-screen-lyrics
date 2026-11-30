# Spicy-style lyrics: word fill, duets, background vocals, glow, profanity filter

## Intent

The Spicy Lyrics Spotify plugin looks better than our overlay in a few specific ways: words light up as they are sung,
duets put the two voices on opposite sides, background vocals show as small lines under the main one, and the sung text
glows. We want those effects in our overlay, each one configurable, without losing what we already have (scroll/grow
line animation, presets, glass, outline, shadow). Separately, we want an optional profanity filter.

Reference recordings (not committed): `examples_priv/line-by-line.mp4`, `examples_priv/word-by-word.mp4`.

## Goals

- Word-by-word highlight when the lyrics have syllable timings.
- Duet layout driven by the source's voice-side flag, plus a second-voice colour.
- Text alignment setting (left / centre / right), with optional per-group alignment behind "Show advanced options".
- Background vocal lines.
- Glow on the sung text.
- Profanity filter with a built-in word list that is easy to extend through a PR.

## Non-goals

- More than two voice sides (the data has only one boolean per line).
- Romanisation, translations, static (untimed) lyrics.
- A user-editable word list inside the app.
- Changing how line-only lyrics (LRCLIB) look, apart from alignment, glow and the filter.

## Anti-goals

- Burning the Spicy Lyrics rate limit: one new song must still cost at most 2 Spicy requests, and cached songs none.
- CPU cost while nothing is being sung: idle and line-only playback must stay at today's cost.
- Any visible change for existing users until they touch a new setting (new defaults reproduce today's look), except
  that word-synced songs now highlight word by word and background vocals now appear.

## Constraints

- Renderer is Direct2D/DirectWrite in `app/src/gfx.rs`; it pre-draws lines into bitmaps while animating to keep CPU low.
  Respect the Windows "Animation effects" switch (`client_animations`) as today.
- Settings come from a file and another process: every new field must be clamped/validated in `Settings::sanitize`
  and have a serde default so old `settings.json` files still load. An unknown value in a choice setting (alignment,
  highlight, profanity, anchor, unit) resets only that setting to its default, not the whole file.
- Spicy Lyrics terms: stored responses are refetched or dropped within 30 days (already enforced via `MAX_AGE`).
- Outline must keep skipping colour-font (emoji) glyph runs.
- Observed Spicy rate limit: `ratelimit-limit: 30` per window.

## Spicy Lyrics data (verified on "Die With A Smile", type `Syllable`)

```json
{ "Type": "Vocal", "OppositeAligned": true,
  "Lead": { "StartTime": 3.573, "EndTime": 6.092, "Syllables": [] },
  "Background": [ { "StartTime": 3.573, "EndTime": 6.092, "Syllables": [
      { "Text": "Ooh,", "IsPartOfWord": false, "StartTime": 3.573, "EndTime": 4.754 },
      { "Text": "ooh",  "IsPartOfWord": false, "StartTime": 4.754, "EndTime": 6.092 } ] } ] }
```

- `OppositeAligned` per line: the second voice.
- `Lead.Syllables` may be empty when the line is background-only (today this becomes an empty line, shown as "♪": a bug).
- `Background` is an array; take all its entries' syllables as one background line.
- `Line` type: only line timings. Read `OppositeAligned` if present, else treat as main voice.

## Approaches considered

**Source order**
- A. Spicy first, LRCLIB fallback. **Picked**: word timings whenever Spicy has them; rate limit is far away for one user.
- B. LRCLIB first (today). Rejected: word-by-word would almost never show.
- C. Setting. Rejected: extra option and cache-key complexity for no clear gain.

**Duet layout**
- Mirror around the user's alignment. **Picked** (refined by the user): main voice uses the configured alignment, the
  second voice the opposite side; on centre both stay centred and only the second-voice colour differs.
- Always left/right like Spicy. Rejected: ignores the alignment setting.

**Line changing alignment while it becomes current** (advanced alignments)
- Slide horizontally while it moves vertically. **Picked.**
- Crossfade. Rejected: reads as a jump.

## Design

Build in this order; each part is usable on its own.

### 1. Lyrics data

- Source preference (my call, same request cost as "Spicy first"): Spicy `Syllable` > LRCLIB > Spicy `Line`. Spicy is
  queried first; a Spicy `Line` result is only used when LRCLIB has nothing, so songs LRCLIB already serves only change
  when they gain word timings. Existing 429 back-off stays.
- Spicy error (429, network, timeout) (my call): fall back to LRCLIB for display but do not cache, so the next play
  retries Spicy. While the 429 block is active no Spicy request is made, so this cannot exceed 2 requests per play.
- `spicy_to_lrc` keeps per-syllable start **and** end times, `IsPartOfWord`, `OppositeAligned` and the background
  syllables. Background-only lines are kept as lines with empty main text and a background line.
- Cache format: extend the LRC text we already write. Per-syllable stamps in the enhanced-LRC style (`<mm:ss.xx>`), and
  our own `[osl-...]` tags for voice side and background, like the existing `[osl-credit:` tags. Exact encoding is the
  builder's call, but it must round-trip start and end per syllable (held notes matter) and plain LRC must still parse.
- `lrc::Line` gains: syllables (text, start, end, part-of-word), second-voice flag, optional background syllables.
  Lines without syllables behave exactly as today.
- Cache invalidation (my call): because LRCLIB cache entries never expire, songs cached from LRCLIB would never get
  Spicy word timings. Use a new cache directory (`cache2`) so every song is looked up once more under the new order.
  The old `cache` directory can be deleted by the app on start.
- LRCLIB retry (user decision): while a Spicy key is built in, a cached LRCLIB result is looked up again after 7 days
  (`LRCLIB_RETRY`), in case Spicy has word timings by then. If that lookup fails, the old LRCLIB lyrics are still
  shown. Without a key, LRCLIB results never expire.

### 2. Alignment and duets

- New settings (kept across presets, like position — my call; presets also keep `second_voice_color`,
  `wipe_softness` and the glow settings, which are the user's own choices — user decision):
  - `align`: `left | center | right`, default `center`.
  - `align_before`, `align_current`, `align_after`: same values. In normal mode the UI keeps all three equal to `align`;
    with **Show advanced options** on, the three are shown separately.
  - `show_advanced`: bool, default false. UI only, stored so it persists.
  - `second_voice_color`: `#RRGGBB` or empty, default empty (my call). Empty = second-voice lines use the normal
    active / inactive colours, so nothing changes until picked. When set it replaces both colours on second-voice
    lines; existing opacities apply on top. UI: colour picker plus a reset that returns it to empty.
- Second-voice lines use the mirrored alignment of their group (left <-> right, centre stays centre).
- Renderer: text alignment becomes per line. Growing/shrinking a line scales around its aligned edge (today it scales
  around the horizontal centre). When a line's alignment changes as it moves between groups, its x eases alongside y
  with the same animation timing.

### 3. Word fill and glow

- Overlapping lines (user decision): up to two lines can be current at once, like Spicy: the last started line, plus
  the line right before it while its syllables (background included) still run. Every current line is full size and
  keeps wiping; the scroll follows the newest current line. Between lines, the last started line stays lit until the
  next starts, as today. Line-only lyrics keep exactly one current line. `window_rect` reserves room for those 2
  current lines. An earlier line is never kept current, so a bad end time cannot stretch the window.
- Only for lines with syllable timings; others highlight as a whole line, as today.
- New settings:
  - `highlight`: `word | line`, default `word`. `line` forces today's behaviour even when syllables exist.
  - `wipe_softness`: px width of the soft wipe edge, default ~8, 0 = hard edge.
  - `glow_color` (default `#FFFFFF`), `glow_size` (blur px), `glow_opacity` (default 0 = off).
- Current line is drawn at the current-line size. Sung part at `active_opacity`; unsung part in the same colour
  (active / second-voice) at `inactive_opacity`, sharp: no line blur and no inactive shadow, as in the reference
  video (my call). Same for background syllables. Each syllable wipes left to right over its own start..end; across wrapped rows the
  wipe follows reading order.
- Glow applies only to the sung part, so it follows the wipe. With line highlight it covers the whole current line.
- Cost: while a word-synced line is current, only that line is redrawn per frame (the render loop runs about once per
  vsync during the line, like it does during line animations). Other lines keep the cached path.
- Wizard text "Synced lyrics come from LRCLIB" in `settings/src/main.ts` must mention Spicy Lyrics too.

### 4. Background lines

- Drawn directly under their main line, same side/alignment, at `inactive_size * 0.8`, with their own word fill.
- Dimmer than the main line: `inactive_opacity` while not sung, ~70 % of `active_opacity` while sung.
- `show_background`: bool, default true.
- Background-only lines show just the small line, never "♪". With `show_background` off, background vocals are
  removed before the current lines are picked, so such a line follows the empty-line rule ("♪" while current, else
  dropped) and hidden vocals never keep a line lit.
- `Settings::window_rect` must reserve room for background lines.

### 5. Profanity filter

- Word list: `app/profanity.txt`, one entry per line, `#` comments, compiled in with `include_str!`. A trailing `*`
  matches stems (`fuck*` covers "fucking"). The file header explains the format; a README section says "edit this file
  and open a PR".
- Matching: whole words, case-insensitive, punctuation ignored at word edges. Words with a common harmless meaning in
  lyrics stay off the list or are listed only in clear-cut forms (no `cock`, no `prick*`; `arse` instead of `arse*`,
  which masked "Arsenal") — user decision.
- Setting `profanity`: `off | first | first-last`, default `off`. `first` -> `f***`, `first-last` -> `f**k`. Mask keeps
  the word length so syllable wipes still line up.
- Applied at display time, not in the cache, so toggling is instant.
- Test: the real list parses (no empty entries, `*` only at the end), and masking examples including "class" not
  matching "ass".

### Settings UI placement (my call)

- Position page: Alignment (segmented), Show advanced options switch, and the three advanced alignments.
- Text page: Second voice colour (Color group); Highlight, Wipe softness, Show background vocals (new "Lyrics" group).
- Effects page: Glow group.
- General page: Profanity filter.
- Overlay preview sample (`SAMPLE` in `app/src/main.rs`) gains a second-voice line and a background line, and its current
  line loops a word wipe, so the new settings are visible while editing.

## Left to the builder

- Exact cache text encoding (within the constraints above).
- How `lrc::window` / `Gfx::set_lines` carry the richer line data.
- How the wipe is drawn (e.g. hit-testing syllable ranges in the layout and a gradient opacity brush), and glow effect
  wiring, as long as idle cost does not rise.
- Initial contents of the profanity list.
- Default values for glow size and wipe softness.
