//! CPU overlay renderer for Linux: cosmic-text for layout and font fallback, swash for glyphs and outlines,
//! tiny-skia for compositing. Mirrors the Direct2D renderer in `win/gfx.rs`: the same three text passes (other lines,
//! unsung, lit), the same easing and word-by-word wipe. Everything visual comes from `lyrics_core::Settings`.
//!
//! Lines are always drawn from pre-drawn looks (one bitmap per look). At rest a look is drawn unscaled at whole
//! pixels, so it is as sharp as text; while a line grows or shrinks the bitmap is scaled.
//! Not on Linux: glass blur (needs a screen capture; the compositor's own blur can stand in).
use crate::lrc::{Shown, Syl};
use crate::scene::*;
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Weight, Wrap};
use lyrics_core::{Align, BG_SCALE, Highlight, Settings, rgb};
use std::collections::BTreeMap;
use std::time::Instant;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Cap, Format, Join, Stroke, Vector};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

/// Line height as a multiple of the font size; close to Segoe UI's on Windows.
const LINE_H: f32 = 1.33;

/// A laid-out text: a cosmic-text buffer whose box is `maxw` wide, and its height.
struct Look {
    buf: Buffer,
    maxw: f32,
    h: f32,
}

/// One lyric line on screen. `from`/`to` hold (y, activeness 0..1, alpha, x offset); the drawn value eases between
/// them. The x offset slides a line that changed alignment from its old side to its new one.
struct LineView {
    text: String,
    small: Look,
    big: Look,
    align: Align,
    second: bool,
    syls: Vec<Syl>,
    bg: Option<BgView>,
    from: [f32; 4],
    to: [f32; 4],
    /// Pre-drawn (small, big) looks; dropped when the line's alignment changes.
    bmp: Option<[Pixmap; 2]>,
}

/// Background vocals of a line, drawn small under it.
struct BgView {
    text: String,
    look: Look,
    syls: Vec<Syl>,
    /// Pre-drawn (other lines, lit) looks.
    bmp: Option<[Pixmap; 2]>,
}

/// Attribution under the lyrics: y and alpha eased like a line (y from, y to, alpha from, alpha to).
struct CreditView {
    look: Look,
    f: [f32; 4],
    bmp: Option<Pixmap>,
}

impl LineView {
    fn hs(&self) -> f32 {
        if self.text.is_empty() { 0.0 } else { self.small.h }
    }
    fn hb(&self) -> f32 {
        if self.text.is_empty() { 0.0 } else { self.big.h }
    }
    /// Height the background part adds under the line.
    fn bg_extra(&self) -> f32 {
        self.bg.as_ref().map_or(0.0, |b| b.look.h + if self.text.is_empty() { 0.0 } else { BG_GAP })
    }
    /// When the last syllable of the line or its background vocals ends.
    fn end_ms(&self) -> Option<i64> {
        self.syls.iter().chain(self.bg.iter().flat_map(|b| &b.syls)).map(|s| s.end_ms).max()
    }
}

fn ease(v: &LineView, p: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| lerp(v.from[i], v.to[i], p))
}

fn ct_align(a: Align) -> cosmic_text::Align {
    match a {
        Align::Left => cosmic_text::Align::Left,
        Align::Center => cosmic_text::Align::Center,
        Align::Right => cosmic_text::Align::Right,
    }
}

/// `#RRGGBB` and an alpha as premultiplied RGBA 0..1.
fn premul(hex: &str, a: f32) -> [f32; 4] {
    let (r, g, b) = rgb(hex);
    [r * a, g * a, b * a, a]
}

/// The three offscreen text passes.
#[derive(Clone, Copy, PartialEq)]
enum Pass {
    /// Other lines: blurred, other-lines opacity.
    Inact,
    /// Not-yet-sung part of word-synced current lines.
    Unsung,
    /// Lit text: current lines, the sung part of word-synced ones. Gets the shadow and the glow.
    Act,
}

pub struct Gfx {
    fonts: FontSystem,
    scaler: ScaleContext,
    /// Font family actually used: the setting, or the system sans-serif when it is not installed (the default
    /// settings name a Windows font).
    family: Option<String>,
    s: Settings,
    w: u32,
    h: u32,
    inact: Pixmap,
    unsung: Pixmap,
    act: Pixmap,
    /// The other-lines layer with its blur and shadow; rebuilt only when that pass is redrawn.
    inact_done: Pixmap,
    /// Scratch for the lit layer and its effects.
    act_done: Pixmap,
    out: Pixmap,
    text_dirty: bool,
    lines: Vec<Shown>,
    views: BTreeMap<usize, LineView>,
    credit: Option<String>,
    credit_view: Option<CreditView>,
    pending: bool,
    relayout: bool,
    anim_at: Instant,
    animating: bool,
    pos_ms: i64,
    drawn_pos: i64,
}

fn pixmap(w: u32, h: u32) -> Pixmap {
    Pixmap::new(w.max(1), h.max(1)).expect("pixmap size")
}

impl Gfx {
    pub fn new(s: &Settings, w: u32, h: u32) -> Gfx {
        let mut g = Gfx {
            fonts: FontSystem::new(),
            scaler: ScaleContext::new(),
            family: None,
            s: s.clone(),
            w,
            h,
            inact: pixmap(w, h),
            unsung: pixmap(w, h),
            act: pixmap(w, h),
            inact_done: pixmap(w, h),
            act_done: pixmap(w, h),
            out: pixmap(w, h),
            text_dirty: true,
            lines: Vec::new(),
            views: BTreeMap::new(),
            credit: None,
            credit_view: None,
            pending: false,
            relayout: true,
            anim_at: Instant::now(),
            animating: false,
            pos_ms: 0,
            drawn_pos: 0,
        };
        g.apply(s, w, h);
        g
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// Applies new settings; the overlay size is passed in because the caller already sized the surface to it.
    pub fn apply(&mut self, s: &Settings, w: u32, h: u32) {
        self.s = s.clone();
        if (w, h) != (self.w, self.h) {
            (self.w, self.h) = (w, h);
            for p in [&mut self.inact, &mut self.unsung, &mut self.act, &mut self.inact_done, &mut self.act_done, &mut self.out] {
                *p = pixmap(w, h);
            }
        }
        let want = s.font.family.trim();
        let installed = self.fonts.db().faces().any(|f| f.families.iter().any(|(n, _)| n.eq_ignore_ascii_case(want)));
        self.family = installed.then(|| want.to_string());
        self.text_dirty = true;
        self.relayout = true;
        self.pending = true;
    }

    pub fn set_lines(&mut self, lines: Vec<Shown>) {
        self.lines = lines;
        self.pending = true;
    }

    pub fn set_credit(&mut self, credit: Option<String>) {
        self.credit = credit;
        self.pending = true;
    }

    /// True while lines are moving or a word-synced line is being sung; the caller then renders about every frame.
    pub fn animating(&self) -> bool {
        self.animating || self.views.values().any(|v| self.wipes(v) && v.end_ms().is_some_and(|e| self.pos_ms < e))
    }

    /// Sets the playback position for the wipe. True when the wipe on screen is now out of date.
    pub fn set_pos(&mut self, pos_ms: i64) -> bool {
        self.pos_ms = pos_ms;
        self.wipe_changed()
    }

    fn wipe_changed(&self) -> bool {
        let changed = |syls: &[Syl]| sung_range(syls, 0, self.pos_ms) != sung_range(syls, 0, self.drawn_pos);
        self.views.values().any(|v| self.wipes(v) && (changed(&v.syls) || v.bg.as_ref().is_some_and(|b| changed(&b.syls))))
    }

    /// A current word-synced line, drawn with the word-by-word wipe.
    fn wipes(&self, v: &LineView) -> bool {
        self.s.highlight == Highlight::Word && v.end_ms().is_some() && v.to[1] > 0.5
    }

    fn progress(&self) -> f32 {
        let p = (self.anim_at.elapsed().as_secs_f32() / ANIM.as_secs_f32()).min(1.0);
        1.0 - (1.0 - p).powi(3) // ease-out cubic
    }

    /// Wrapped layout that shrinks (to 60 % at most) while it needs more than `MAX_ROWS` rows.
    /// `wrap` narrows the wrap width (fraction of the window), so a small line breaks where its big look does.
    fn layout(&mut self, text: &str, size: f32, weight: u16, wrap: f32, align: Align) -> Look {
        self.layout_wrapped(text, size, weight, wrap, align, Wrap::WordOrGlyph)
    }

    /// A line's small look, with exactly the rows of its big look `big` (see `break_at`).
    fn layout_like(&mut self, text: &str, size: f32, weight: u16, wrap: f32, align: Align, big: &Look) -> Look {
        let starts: Vec<usize> = big.buf.layout_runs().skip(1).filter_map(|r| r.glyphs.iter().map(|g| g.start).min()).collect();
        self.layout_wrapped(&break_at(text, &starts), size, weight, wrap, align, Wrap::None)
    }

    fn layout_wrapped(&mut self, text: &str, size: f32, weight: u16, wrap: f32, align: Align, mode: Wrap) -> Look {
        let maxw = (self.w as f32 - 2.0 * SIDE).max(50.0) * wrap;
        let family = match &self.family {
            Some(f) => Family::Name(f),
            None => Family::SansSerif,
        };
        let attrs = Attrs::new().family(family).weight(Weight(weight));
        let mut cur = size;
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(cur, cur * LINE_H));
        buf.set_wrap(mode);
        buf.set_size(Some(maxw), None);
        buf.set_text(text, &attrs, Shaping::Advanced, Some(ct_align(align)));
        loop {
            buf.shape_until_scroll(&mut self.fonts, false);
            let rows = buf.layout_runs().count() as u32;
            if rows <= MAX_ROWS || cur <= size * 0.6 {
                let h = buf.layout_runs().map(|r| r.line_height).sum();
                return Look { buf, maxw, h };
            }
            cur *= 0.9;
            buf.set_metrics(Metrics::new(cur, cur * LINE_H));
        }
    }

    /// Lays out new lines and gives every line its new target. Same rules as the Windows renderer: lines that stay
    /// ease to their new place, lines that come or go slide with them while fading, a settings change snaps.
    fn retarget(&mut self) {
        let p = self.progress();
        let relayout = std::mem::take(&mut self.relayout);
        let mut old = std::mem::take(&mut self.views);
        let mut views = BTreeMap::new();
        let mut tops = Vec::new();
        let mut y = 0.0;
        let w = self.w as f32;
        let first = self.lines.iter().find(|l| l.active).map(|l| l.idx);
        let lines = self.lines.clone();
        for (i, Shown { idx, line, active }) in lines.iter().enumerate() {
            let text = &line.text;
            let group = match first {
                Some(a) if *idx < a => Group::Before,
                _ if *active => Group::Current,
                _ => Group::After,
            };
            let align = line_align(&self.s, group, line.second);
            let mut v = match old.remove(idx).filter(|v| !relayout && v.text == *text) {
                Some(v) => LineView { from: ease(&v, p), ..v },
                None => {
                    let f = self.s.font.clone();
                    let big = self.layout(text, f.active_size, f.active_weight, 1.0, align);
                    let small = self.layout_like(text, f.inactive_size, f.inactive_weight, (f.inactive_size / f.active_size).min(1.0), align, &big);
                    LineView { text: text.clone(), small, big, align, second: line.second, syls: Vec::new(), bg: None, from: [f32::NAN; 4], to: [0.0; 4], bmp: None }
                }
            };
            v.syls = line.syls.clone();
            let bg_text = if self.s.show_background { line.bg_text() } else { String::new() };
            if bg_text.is_empty() {
                v.bg = None;
            } else if v.bg.as_ref().is_none_or(|b| b.text != bg_text) {
                let f = self.s.font.clone();
                let look = self.layout(&bg_text, f.inactive_size * BG_SCALE, f.inactive_weight, 1.0, v.align);
                v.bg = Some(BgView { text: bg_text, look, syls: Vec::new(), bmp: None });
            }
            if let Some(b) = &mut v.bg {
                b.syls = line.bg.clone();
            }
            if v.align != align {
                // Slide from the old side: the offset that keeps the text where it is under the new alignment.
                let look = if *active { &v.big } else { &v.small };
                let tw = look.buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
                v.from[3] += line_x(v.align, w, tw) - line_x(align, w, tw);
                for l in [&mut v.small, &mut v.big].into_iter().chain(v.bg.as_mut().map(|b| &mut b.look)) {
                    for bl in l.buf.lines.iter_mut() {
                        bl.set_align(Some(ct_align(align)));
                    }
                    l.buf.shape_until_scroll(&mut self.fonts, false);
                }
                v.align = align;
                v.bmp = None;
                if let Some(b) = &mut v.bg {
                    b.bmp = None;
                }
            }
            if i > 0 {
                y += GAP;
            }
            tops.push(y);
            y += if *active { v.hb() } else { v.hs() } + v.bg_extra();
            views.insert(*idx, v);
        }
        let credit = self.credit.clone().map(|c| {
            // It sits under the upcoming lines, so it follows their side.
            let align = line_align(&self.s, Group::After, false);
            self.layout(&c, CREDIT_SIZE, 400, 1.0, align)
        });
        let total = y + credit.as_ref().map_or(0.0, |c| CREDIT_GAP + c.h);
        let (h, pad) = (self.h as f32, self.s.blur.glass_padding);
        // The block hugs the screen edge it is anchored to, so wrapped lines grow away from that edge.
        let top = match self.s.position.anchor.v() {
            0 => pad,
            2 => h - pad - total,
            _ => (h - total) / 2.0,
        };
        let mut shift = None;
        for (sh, (v, t)) in self.lines.iter().zip(views.values_mut().zip(&tops)) {
            v.to = [top + t, if sh.active { 1.0 } else { 0.0 }, 1.0, 0.0];
            if !v.from[0].is_nan() && shift.is_none() {
                shift = Some(v.to[0] - v.from[0]);
            }
        }
        let motion = shift.is_some() || !relayout;
        let shift = shift.unwrap_or(0.0);
        for v in views.values_mut() {
            if !motion {
                v.from = v.to;
            } else if v.from[0].is_nan() {
                v.from = [v.to[0] - shift, v.to[1], 0.0, 0.0]; // enters from where it would have been
            }
        }
        if motion {
            // Lines that left keep moving with the rest while they fade out.
            for (idx, v) in old {
                let cur = ease(&v, p);
                views.insert(idx, LineView { from: cur, to: [cur[0] + shift, cur[1], 0.0, cur[3]], ..v });
            }
        }
        self.views = views;
        let credit_y = top + y + CREDIT_GAP;
        let prev = self.credit_view.take().map(|c| (lerp(c.f[0], c.f[1], p), lerp(c.f[2], c.f[3], p), c));
        self.credit_view = match (credit, prev) {
            (Some(look), prev) => {
                let (y, a) = match prev {
                    Some((y, a, _)) if motion => (y, a),
                    _ if motion => (credit_y, 0.0), // fades in where it ends up
                    _ => (credit_y, 1.0),
                };
                Some(CreditView { look, f: [y, credit_y, a, 1.0], bmp: None })
            }
            // A credit that left moves with the lines while it fades out.
            (None, Some((y, a, c))) if motion => Some(CreditView { f: [y, y + shift, a, 0.0], ..c }),
            (None, _) => None,
        };
        self.anim_at = Instant::now();
        self.animating = motion;
        self.text_dirty = true;
    }

    fn margin(&self) -> f32 {
        margin(&self.s)
    }

    /// Text colour of a line: the second voice's own colour when one is set.
    fn fill_for(&self, second: bool, active: bool) -> [f32; 4] {
        let st = &self.s.style;
        let hex = match (second && !st.second_voice_color.is_empty(), active) {
            (true, _) => &st.second_voice_color,
            (false, true) => &st.active_color,
            (false, false) => &st.inactive_color,
        };
        premul(hex, 1.0)
    }

    /// Pre-draws one look of a layout into a bitmap covering the window width, with `margin` around it for the
    /// outline. Bitmap pixel (bx, by) is line coordinate (bx + SIDE - margin, by - margin). `box_align` places the
    /// layout box (it is narrower than the window for the small look).
    fn look_bitmap(&mut self, look: &Look, outline: f32, fill: [f32; 4], box_align: Align) -> Pixmap {
        let mg = self.margin();
        let bw = (self.w as f32 - 2.0 * SIDE).max(50.0) + 2.0 * mg;
        let mut pm = pixmap(bw.ceil() as u32, (look.h + 2.0 * mg).ceil() as u32);
        let ox = line_x(box_align, self.w as f32, look.maxw) + mg - SIDE;
        let line = premul(&self.s.style.outline_color, 0.9);
        let mut glyphs = Vec::new();
        for run in look.buf.layout_runs() {
            for g in run.glyphs {
                glyphs.push(g.physical((ox, mg + run.line_y), 1.0));
            }
        }
        // Outline under every fill, as on Windows; colour glyphs (emoji) get none.
        let mut fills = Vec::with_capacity(glyphs.len());
        for pg in &glyphs {
            let img = self.glyph(pg.cache_key, None);
            let colour = img.as_ref().is_some_and(|i| i.content == Content::Color);
            if outline > 0.0 && !colour && let Some(o) = self.glyph(pg.cache_key, Some(outline * 2.0)) {
                blit_glyph(&mut pm, &o, pg.x, pg.y, line);
            }
            fills.push(img);
        }
        for (pg, img) in glyphs.iter().zip(fills) {
            if let Some(img) = img {
                blit_glyph(&mut pm, &img, pg.x, pg.y, fill);
            }
        }
        pm
    }

    /// Rasterises a glyph like cosmic-text's own swash cache does (colour outlines and bitmaps first, then the
    /// outline), or its stroke `stroke` px wide.
    fn glyph(&mut self, key: cosmic_text::CacheKey, stroke: Option<f32>) -> Option<swash::scale::image::Image> {
        let font = self.fonts.get_font(key.font_id, key.font_weight)?;
        let sw = font.as_swash();
        let mut b = self.scaler.builder(sw).size(f32::from_bits(key.font_size_bits)).hint(false);
        if let Some(v) = sw.variations().find_by_tag(swash::Tag::from_be_bytes(*b"wght")) {
            let wght = f32::from(key.font_weight.0).clamp(v.min_value(), v.max_value());
            b = b.normalized_coords(sw.variations().normalized_coords([(swash::Tag::from_be_bytes(*b"wght"), wght)]));
        }
        let mut scaler = b.build();
        let offset = Vector::new(key.x_bin.as_float(), key.y_bin.as_float());
        match stroke {
            None => Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])
                .format(Format::Alpha)
                .offset(offset)
                .render(&mut scaler, key.glyph_id),
            Some(width) => {
                let mut st = Stroke::new(width);
                st.join(Join::Round).cap(Cap::Round);
                Render::new(&[Source::Outline]).format(Format::Alpha).offset(offset).style(st).render(&mut scaler, key.glyph_id)
            }
        }
    }

    /// Makes sure every look the next frame draws is pre-drawn.
    fn ensure_bitmaps(&mut self) {
        let st = self.s.style.clone();
        let keys: Vec<usize> = self.views.keys().copied().collect();
        for k in keys {
            let mut v = self.views.remove(&k).unwrap();
            if v.bmp.is_none() {
                let small = self.look_bitmap(&v.small, st.outline_inactive, self.fill_for(v.second, false), v.align);
                let big = self.look_bitmap(&v.big, st.outline_active, self.fill_for(v.second, true), v.align);
                v.bmp = Some([small, big]);
            }
            if let Some(mut bg) = v.bg.take() {
                if bg.bmp.is_none() {
                    let inact = self.look_bitmap(&bg.look, st.outline_inactive, self.fill_for(v.second, false), v.align);
                    let act = self.look_bitmap(&bg.look, st.outline_active, self.fill_for(v.second, true), v.align);
                    bg.bmp = Some([inact, act]);
                }
                v.bg = Some(bg);
            }
            self.views.insert(k, v);
        }
        if let Some(mut c) = self.credit_view.take() {
            if c.bmp.is_none() {
                c.bmp = Some(self.look_bitmap(&c.look, st.outline_inactive.min(1.0), premul(&st.inactive_color, 0.75), Align::Center));
            }
            self.credit_view = Some(c);
        }
    }

    /// Vertical extent (top, bottom) of what is on screen, in whole pixels; the compositor blur goes behind it.
    pub fn content_span(&self) -> Option<(i32, i32)> {
        let p = self.progress();
        let (mut top, mut bottom) = (f32::MAX, f32::MIN);
        for v in self.views.values().filter(|v| v.to[2] > 0.0) {
            let c = ease(v, p);
            top = top.min(c[0]);
            bottom = bottom.max(c[0] + lerp(v.hs(), v.hb(), c[1]) + v.bg_extra());
        }
        if let Some(c) = self.credit_view.as_ref().filter(|c| c.f[3] > 0.0) {
            let cy = lerp(c.f[0], c.f[1], p);
            top = top.min(cy);
            bottom = bottom.max(cy + c.look.h);
        }
        (top < bottom).then(|| (top.floor() as i32, bottom.ceil() as i32))
    }

    /// Rows a line covers in the lit passes (its look plus outline margin, and its background vocals).
    fn act_extent(&self, v: &LineView, c: [f32; 4]) -> (f32, f32) {
        let mg = self.margin();
        (c[0] - mg - 1.0, c[0] + v.hs().max(v.hb()) + v.bg_extra() + mg + 1.0)
    }

    /// Rows a frame that only moves the wipe has to redraw in the lit passes: the lines being sung, grown until no
    /// other line or the credit straddles its edges (they are redrawn whole). None when nothing wipes.
    fn wipe_band(&self, p: f32) -> Option<(f32, f32)> {
        let mut band: Option<(f32, f32)> = None;
        for v in self.views.values().filter(|v| self.wipes(v)) {
            let (t, b) = self.act_extent(v, ease(v, p));
            band = Some(band.map_or((t, b), |(bt, bb)| (bt.min(t), bb.max(b))));
        }
        let (mut top, mut bottom) = band?;
        let mg = self.margin();
        let credit = self.credit_view.as_ref().map(|c| {
            let cy = lerp(c.f[0], c.f[1], p);
            (cy - mg - 1.0, cy + c.look.h + mg + 1.0)
        });
        loop {
            let (t0, b0) = (top, bottom);
            for (t, b) in self.views.values().map(|v| self.act_extent(v, ease(v, p))).chain(credit) {
                if t < bottom && b > top {
                    (top, bottom) = (top.min(t), bottom.max(b));
                }
            }
            if (top, bottom) == (t0, b0) {
                return Some((top, bottom));
            }
        }
    }

    /// Draws the next frame and returns it (premultiplied RGBA, `size()` large).
    ///
    /// Cost control, since this runs on the CPU about 60 times a second while a line is sung: the other-lines pass
    /// and its blur are redrawn only when lines move or change; a frame that only moves the wipe redraws the lit
    /// passes in the band around the lines being sung, and the effects and final composite only in that band plus
    /// the reach of the shadow and glow.
    pub fn render(&mut self) -> &Pixmap {
        if std::mem::take(&mut self.pending) {
            self.retarget();
        }
        let p = self.progress();
        let st = self.s.style.clone();
        let w = self.w as f32;
        let h = self.h as usize;
        let (small_size, big_size) = (self.s.font.inactive_size, self.s.font.active_size);
        let redraw_inact = self.text_dirty || self.animating;
        let redraw_act = redraw_inact || self.wipe_changed();
        if !redraw_act {
            return &self.out;
        }
        self.text_dirty = false;
        self.ensure_bitmaps();
        let clamp = |(t, b): (f32, f32)| ((t.floor().max(0.0) as usize).min(h), (b.ceil().max(0.0) as usize).min(h));
        let band = if redraw_inact { (0, h) } else { self.wipe_band(p).map_or((0, h), clamp) };
        let shadow_sigma = st.shadow_blur / 2.0;
        let glow_sigma = if st.glow_opacity > 0.0 { st.glow_size / 2.0 } else { 0.0 };
        let reach = (3.0 * shadow_sigma.max(glow_sigma)).ceil() as usize + st.shadow_offset_y.abs().ceil() as usize + 2;
        let rows = (band.0.saturating_sub(reach), (band.1 + reach).min(h));
        let credit = self.credit_view.as_ref().map(|c| (lerp(c.f[0], c.f[1], p), lerp(c.f[2], c.f[3], p)));
        // The credit gets the shadow with the lit text; with a glow it goes with the unsung text so it does not glow.
        let credit_pass = if st.glow_opacity > 0.0 { Pass::Unsung } else { Pass::Act };
        // The unsung part is drawn inside the current-line layer, so this ratio gives it the other-lines opacity.
        let unsung_alpha = if st.active_opacity > 0.0 { (st.inactive_opacity / st.active_opacity).min(1.0) } else { 0.0 };
        let in_band = |(t, b): (f32, f32)| (t.floor() as i64) < band.1 as i64 && (b.ceil() as i64) > band.0 as i64;
        for pass in [Pass::Inact, Pass::Unsung, Pass::Act] {
            if pass == Pass::Inact && !redraw_inact {
                continue; // only the wipe moved
            }
            let slot = match pass {
                Pass::Inact => &mut self.inact,
                Pass::Unsung => &mut self.unsung,
                Pass::Act => &mut self.act,
            };
            let mut target = std::mem::replace(slot, pixmap(1, 1));
            clear_rows(&mut target, band);
            for v in self.views.values() {
                let c = ease(v, p);
                if !in_band(self.act_extent(v, c)) {
                    continue;
                }
                let wipe = self.wipes(v);
                self.draw_bg(&mut target, v, c, pass, wipe, unsung_alpha);
                let wipe = wipe && !v.syls.is_empty();
                // A line is drawn in both looks, weighted by how current it is, so it grows and lights up.
                let weight = match pass {
                    Pass::Inact => 1.0 - c[1],
                    Pass::Unsung if wipe => c[1] * unsung_alpha,
                    Pass::Unsung => 0.0,
                    Pass::Act => c[1],
                };
                let alpha = c[2] * weight;
                if alpha < 0.004 {
                    continue;
                }
                let act_look = pass != Pass::Inact;
                let size = lerp(small_size, big_size, c[1]);
                let scale = if act_look { size / big_size } else { size / small_size };
                // Scale around the line's aligned edge, then move to its x offset and y.
                let (mut tx, mut ty) = (origin_x(v.align, w) * (1.0 - scale) + c[3], c[0]);
                if !self.animating {
                    (tx, ty) = (tx.round(), ty.round()); // whole pixels keep a resting look as sharp as text
                }
                let m = Transform::from_row(scale, 0.0, 0.0, scale, tx, ty);
                let b = &v.bmp.as_ref().unwrap()[act_look as usize];
                if wipe && pass == Pass::Act {
                    self.draw_sung(&mut target, &v.big, &v.syls, v.align, b, m, alpha);
                } else {
                    self.draw_bmp(&mut target, b, m, alpha);
                }
            }
            // Never in the other-lines pass: its blur would make the credit unreadable.
            if let (true, Some(cv), Some((cy, ca))) = (pass == credit_pass, &self.credit_view, credit) {
                let mg = self.margin();
                if let (Some(b), true) = (&cv.bmp, in_band((cy - mg - 1.0, cy + cv.look.h + mg + 1.0))) {
                    let cy = if self.animating { cy } else { cy.round() };
                    self.draw_bmp(&mut target, b, Transform::from_translate(0.0, cy), ca);
                }
            }
            *match pass {
                Pass::Inact => &mut self.inact,
                Pass::Unsung => &mut self.unsung,
                Pass::Act => &mut self.act,
            } = target;
        }
        if redraw_inact {
            // Other-lines layer: blurred text over its shadow (the shadow is cast by the blurred text).
            clear_rows(&mut self.inact_done, (0, h));
            let mut blurred = self.inact.clone();
            blur_rgba(&mut blurred, self.s.blur.line / 2.0);
            shadow_rows(&mut self.inact_done, &blurred, shadow_sigma, premul(&st.shadow_color, st.shadow_opacity), st.shadow_offset_y, (0, h));
            over_rows(&mut self.inact_done, &blurred, 1.0, (0, h));
        }
        self.drawn_pos = self.pos_ms;
        if self.animating && p >= 1.0 {
            self.animating = false;
            let lines = &self.lines;
            self.views.retain(|k, _| lines.iter().any(|l| l.idx == *k));
            if self.credit_view.as_ref().is_some_and(|c| c.f[3] == 0.0) {
                self.credit_view = None; // its fade-out has finished
            }
            self.text_dirty = true; // one more frame at whole pixels
        }
        // Lit layer: shadow, unsung text, glow, lit text. Then the final picture, both only where something changed.
        clear_rows(&mut self.act_done, rows);
        shadow_rows(&mut self.act_done, &self.act, shadow_sigma, premul(&st.shadow_color, st.shadow_opacity), st.shadow_offset_y, rows);
        over_rows(&mut self.act_done, &self.unsung, 1.0, rows);
        if glow_sigma > 0.0 {
            shadow_rows(&mut self.act_done, &self.act, glow_sigma, premul(&st.glow_color, st.glow_opacity), 0.0, rows);
        }
        over_rows(&mut self.act_done, &self.act, 1.0, rows);
        clear_rows(&mut self.out, rows);
        over_rows(&mut self.out, &self.inact_done, st.inactive_opacity, rows);
        over_rows(&mut self.out, &self.act_done, st.active_opacity, rows);
        &self.out
    }

    /// Draws a pre-drawn look with the line's transform `m`.
    fn draw_bmp(&self, target: &mut Pixmap, b: &Pixmap, m: Transform, alpha: f32) {
        let mg = self.margin() as i32;
        let exact = m.sx == 1.0 && m.sy == 1.0 && m.tx.fract() == 0.0 && m.ty.fract() == 0.0;
        let paint = PixmapPaint { opacity: alpha.clamp(0.0, 1.0), quality: if exact { FilterQuality::Nearest } else { FilterQuality::Bilinear }, ..Default::default() };
        target.draw_pixmap(SIDE as i32 - mg, -mg, b.as_ref(), &paint, m, None);
    }

    #[allow(clippy::too_many_arguments)] // same shape as the Windows renderer's draw_sung
    /// Draws the sung part of a word-synced current line: rows before the syllable being sung in full, its row up
    /// to the sung point with a soft edge `wipe_softness` px wide.
    fn draw_sung(&self, target: &mut Pixmap, look: &Look, syls: &[Syl], align: Align, b: &Pixmap, m: Transform, alpha: f32) {
        let cat: String = syls.iter().map(|s| s.text.as_str()).collect();
        let lead = cat.encode_utf16().count() - cat.trim_start().encode_utf16().count();
        let (full, partial) = sung_range(syls, lead, self.pos_ms);
        let total = cat.trim().encode_utf16().count() as u32;
        if full == 0 && partial.is_none() {
            return; // nothing sung yet: the soft edge would light the first letter early
        }
        let edge = match partial {
            Some((start, len, f)) => edge_in(look, start, len.max(1), f),
            None if full < total => edge_at(look, full),
            None => None,
        };
        let Some((row, x)) = edge else {
            self.draw_bmp(target, b, m, alpha);
            return;
        };
        let rows: Vec<(f32, f32)> = look.buf.layout_runs().map(|r| (r.line_top, r.line_height)).collect();
        let mg = self.margin();
        let ex = line_x(align, self.w as f32, look.maxw) + x; // the sung point in line coordinates
        let soft = self.s.style.wipe_softness;
        // Mask the look in its own pixels: rows above the edge row stay, the edge row fades out across the soft
        // edge, rows below go. The first and last bands reach into the margin so the outline is kept.
        let mut sung = b.clone();
        let bw = sung.width() as usize;
        let edge_bottom = rows.get(row).map_or(f32::MAX, |(t, h)| t + h);
        let edge_top = rows.get(row).map_or(0.0, |(t, _)| *t);
        let last = row + 1 >= rows.len();
        for (by, px) in sung.data_mut().chunks_exact_mut(bw * 4).enumerate() {
            let ly = by as f32 + 0.5 - mg;
            let on_edge = (ly >= edge_top || row == 0) && (ly < edge_bottom || last);
            let below = ly >= edge_bottom && !last;
            for (bx, p) in px.chunks_exact_mut(4).enumerate() {
                let k = if below {
                    0.0
                } else if on_edge {
                    let lx = bx as f32 + 0.5 + SIDE - mg;
                    if soft >= 0.5 { ((ex + soft / 2.0 - lx) / soft).clamp(0.0, 1.0) } else if lx <= ex { 1.0 } else { 0.0 }
                } else {
                    1.0
                };
                if k < 1.0 {
                    for c in p.iter_mut() {
                        *c = (*c as f32 * k + 0.5) as u8;
                    }
                }
            }
        }
        self.draw_bmp(target, &sung, m, alpha);
    }

    /// Draws a line's background vocals in one pass: under the line, other-lines look when it is not current, lit and
    /// dimmer (`BG_LIT`) when it is, wiped like the line when they have word timings.
    fn draw_bg(&self, target: &mut Pixmap, v: &LineView, c: [f32; 4], pass: Pass, wipe: bool, unsung_alpha: f32) {
        let Some(bg) = &v.bg else { return };
        let wipe = wipe && !bg.syls.is_empty();
        let weight = match pass {
            Pass::Inact => 1.0 - c[1],
            Pass::Unsung if wipe => c[1] * unsung_alpha,
            Pass::Unsung => 0.0,
            Pass::Act => c[1] * BG_LIT,
        };
        let alpha = c[2] * weight;
        if alpha < 0.004 {
            return;
        }
        let gap = if v.text.is_empty() { 0.0 } else { BG_GAP };
        let (mut tx, mut ty) = (c[3], c[0] + lerp(v.hs(), v.hb(), c[1]) + gap);
        if !self.animating {
            (tx, ty) = (tx.round(), ty.round());
        }
        let m = Transform::from_translate(tx, ty);
        let b = &bg.bmp.as_ref().unwrap()[(pass != Pass::Inact) as usize];
        if wipe && pass == Pass::Act {
            self.draw_sung(target, &bg.look, &bg.syls, v.align, b, m, alpha);
        } else {
            self.draw_bmp(target, b, m, alpha);
        }
    }
}

/// Byte offset in `text` of UTF-16 position `pos`. The wipe counts in UTF-16 (as DirectWrite does), cosmic-text in
/// bytes; this is the one place that converts.
fn utf16_to_byte(text: &str, pos: u32) -> usize {
    let mut n = 0u32;
    for (i, ch) in text.char_indices() {
        if n >= pos {
            return i;
        }
        n += ch.len_utf16() as u32;
    }
    text.len()
}

/// The point `f` of the way through UTF-16 range (start, len), as (row, x in the layout box).
fn edge_in(look: &Look, start: u32, len: u32, f: f32) -> Option<(usize, f32)> {
    let text = look.buf.lines.first()?.text();
    let (bs, be) = (utf16_to_byte(text, start), utf16_to_byte(text, start + len));
    let hits: Vec<(usize, f32, f32)> = look
        .buf
        .layout_runs()
        .enumerate()
        .flat_map(|(row, r)| r.glyphs.iter().filter(|g| g.start >= bs && g.start < be).map(move |g| (row, g.x, g.w)))
        .collect();
    if hits.is_empty() {
        return edge_at(look, start);
    }
    let mut left = f * hits.iter().map(|h| h.2).sum::<f32>();
    for &(row, x, w) in &hits {
        if left <= w {
            return Some((row, x + left));
        }
        left -= w;
    }
    hits.last().map(|&(row, x, w)| (row, x + w))
}

/// Where UTF-16 position `pos` starts, as (row, x in the layout box).
fn edge_at(look: &Look, pos: u32) -> Option<(usize, f32)> {
    let text = look.buf.lines.first()?.text();
    let b = utf16_to_byte(text, pos);
    let mut last = None;
    for (row, r) in look.buf.layout_runs().enumerate() {
        if let Some(g) = r.glyphs.iter().filter(|g| g.start >= b).min_by_key(|g| g.start) {
            return Some((row, g.x));
        }
        last = r.glyphs.last().map(|g| (row, g.x + g.w));
    }
    last
}

/// Composites a glyph image at (x, y) (its placement is relative to that point). Masks are tinted with the
/// premultiplied `color`; colour glyphs keep their own colours.
fn blit_glyph(pm: &mut Pixmap, img: &swash::scale::image::Image, x: i32, y: i32, color: [f32; 4]) {
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let pl = img.placement;
    let data = pm.data_mut();
    for gy in 0..pl.height as i32 {
        let py = y - pl.top + gy;
        if py < 0 || py >= ph {
            continue;
        }
        for gx in 0..pl.width as i32 {
            let px = x + pl.left + gx;
            if px < 0 || px >= pw {
                continue;
            }
            let i = (gy * pl.width as i32 + gx) as usize;
            let src = match img.content {
                Content::Mask => {
                    let a = img.data[i] as f32 / 255.0;
                    [color[0] * a, color[1] * a, color[2] * a, color[3] * a]
                }
                Content::Color => {
                    let s = &img.data[i * 4..i * 4 + 4];
                    let a = s[3] as f32 / 255.0;
                    [s[0] as f32 / 255.0 * a, s[1] as f32 / 255.0 * a, s[2] as f32 / 255.0 * a, a]
                }
                Content::SubpixelMask => {
                    let a = img.data[i * 4 + 3] as f32 / 255.0;
                    [color[0] * a, color[1] * a, color[2] * a, color[3] * a]
                }
            };
            if src[3] <= 0.0 {
                continue;
            }
            let o = ((py * pw + px) * 4) as usize;
            let d = &mut data[o..o + 4];
            for k in 0..4 {
                d[k] = (src[k] * 255.0 + d[k] as f32 * (1.0 - src[3])).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Makes rows `r0..r1` transparent.
fn clear_rows(pm: &mut Pixmap, (r0, r1): (usize, usize)) {
    let stride = pm.width() as usize * 4;
    pm.data_mut()[r0 * stride..r1 * stride].fill(0);
}

/// `x / 255`, rounded, for x up to 255 * 255.
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

/// Draws rows `r0..r1` of `src` over the same rows of `dst` (same size, premultiplied) with `opacity`.
fn over_rows(dst: &mut Pixmap, src: &Pixmap, opacity: f32, (r0, r1): (usize, usize)) {
    if opacity <= 0.0 {
        return;
    }
    let o = (opacity.min(1.0) * 255.0).round() as u32;
    let stride = dst.width() as usize * 4;
    let (d, s) = (&mut dst.data_mut()[r0 * stride..r1 * stride], &src.data()[r0 * stride..r1 * stride]);
    for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
        if s[3] == 0 {
            continue;
        }
        let sa = div255(s[3] as u32 * o);
        let keep = 255 - sa;
        for k in 0..4 {
            d[k] = (div255(s[k] as u32 * o) + div255(d[k] as u32 * keep)).min(255) as u8;
        }
    }
}

/// Box sizes whose three passes approximate a Gaussian with standard deviation `sigma`.
fn boxes(sigma: f32) -> [usize; 3] {
    let ideal = (12.0 * sigma * sigma / 3.0 + 1.0).sqrt();
    let mut lo = ideal.floor() as i32;
    if lo % 2 == 0 {
        lo -= 1;
    }
    let lo = lo.max(1);
    let hi = lo + 2;
    let m = ((12.0 * sigma * sigma - 3.0 * (lo * lo) as f32 - 12.0 * lo as f32 - 9.0) / (-4.0 * lo as f32 - 4.0)).round() as i32;
    [0, 1, 2].map(|i| if i < m { lo as usize } else { hi as usize })
}

/// One box blur pass of radius `r` along `count` lines of `len` values each; values in a line are `step` apart and
/// lines start `line` apart. Values beyond the ends count as 0. Uses a running sum, so the cost does not grow with `r`.
fn box_pass(src: &[f32], dst: &mut [f32], len: usize, count: usize, step: usize, line: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    for n in 0..count {
        let base = n * line;
        let mut acc: f32 = (0..=r.min(len - 1)).map(|i| src[base + i * step]).sum();
        for i in 0..len {
            dst[base + i * step] = acc * norm;
            if i + r + 1 < len {
                acc += src[base + (i + r + 1) * step];
            }
            if i >= r {
                acc -= src[base + (i - r) * step];
            }
        }
    }
}

/// Approximate Gaussian blur of one plane (w x h floats) in place.
fn blur_plane(plane: &mut [f32], w: usize, h: usize, sigma: f32) {
    if sigma < 0.3 || w == 0 || h == 0 {
        return;
    }
    let mut tmp = vec![0.0; plane.len()];
    for b in boxes(sigma) {
        let r = (b - 1) / 2;
        if r == 0 {
            continue;
        }
        box_pass(plane, &mut tmp, w, h, 1, w, r); // rows
        box_pass(&tmp, plane, h, w, w, 1, r); // columns
    }
}

/// Approximate Gaussian blur of a premultiplied pixmap in place.
fn blur_rgba(pm: &mut Pixmap, sigma: f32) {
    if sigma < 0.3 {
        return;
    }
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    // Text covers a small part of the window: blur only the box around it, plus what the blur spreads into.
    let Some((x0, x1, y0, y1)) = ink_box(pm, 0, h) else { return };
    let reach = (3.0 * sigma).ceil() as usize + 1;
    let (x0, x1, y0, y1) = (x0.saturating_sub(reach), (x1 + reach).min(w), y0.saturating_sub(reach), (y1 + reach).min(h));
    let bw = x1 - x0;
    let data = pm.data_mut();
    let px = |x: usize, y: usize| (y * w + x) * 4;
    for c in 0..4 {
        let mut plane: Vec<f32> = (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| data[px(x, y) + c] as f32).collect();
        blur_plane(&mut plane, bw, y1 - y0, sigma);
        for y in y0..y1 {
            for x in x0..x1 {
                data[px(x, y) + c] = plane[(y - y0) * bw + x - x0].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    // Keep it valid premultiplied: no colour above alpha.
    for y in y0..y1 {
        for p in data[px(x0, y)..px(x1, y)].chunks_exact_mut(4) {
            for c in 0..3 {
                p[c] = p[c].min(p[3]);
            }
        }
    }
}

/// The smallest box (x0..x1, y0..y1) holding every pixel with alpha in rows `r0..r1`, or None if they are empty.
fn ink_box(pm: &Pixmap, r0: usize, r1: usize) -> Option<(usize, usize, usize, usize)> {
    let w = pm.width() as usize;
    let data = pm.data();
    let (mut x0, mut x1, mut y0, mut y1) = (w, 0, usize::MAX, 0);
    for y in r0..r1 {
        let row = &data[y * w * 4..(y + 1) * w * 4];
        let Some(first) = row.chunks_exact(4).position(|p| p[3] != 0) else { continue };
        let last = w - 1 - row.chunks_exact(4).rev().position(|p| p[3] != 0).unwrap_or(0);
        (x0, x1) = (x0.min(first), x1.max(last + 1));
        y0 = y0.min(y);
        y1 = y + 1;
    }
    (y0 < y1).then_some((x0, x1, y0, y1))
}

/// Draws rows `r0..r1` of the shadow of `src` (its alpha, blurred, tinted with premultiplied `color`) into `dst`,
/// `dy` px lower. Same as Direct2D's shadow effect. Only the part of `src` that can reach those rows is blurred.
fn shadow_rows(dst: &mut Pixmap, src: &Pixmap, sigma: f32, color: [f32; 4], dy: f32, (r0, r1): (usize, usize)) {
    if color[3] <= 0.0 || r0 >= r1 {
        return;
    }
    let (w, h) = (src.width() as usize, src.height() as usize);
    let dy = dy.round() as isize;
    let reach = (3.0 * sigma).ceil() as usize + 1;
    // Source rows that can feed output rows r0..r1, narrowed to where there is ink, then grown by the blur's reach.
    let s0 = (r0 as isize - dy - reach as isize).clamp(0, h as isize) as usize;
    let s1 = (r1 as isize - dy + reach as isize).clamp(0, h as isize) as usize;
    let Some((x0, x1, y0, y1)) = ink_box(src, s0, s1) else { return };
    let (x0, x1, y0, y1) = (x0.saturating_sub(reach), (x1 + reach).min(w), y0.saturating_sub(reach), (y1 + reach).min(h));
    let bw = x1 - x0;
    let sd = src.data();
    let mut plane: Vec<f32> = (y0..y1).flat_map(|y| sd[(y * w + x0) * 4..(y * w + x1) * 4].chunks_exact(4).map(|p| p[3] as f32 / 255.0)).collect();
    blur_plane(&mut plane, bw, y1 - y0, sigma);
    let c = color.map(|v| (v * 255.0).round() as u32);
    let data = dst.data_mut();
    for y in r0..r1 {
        let sy = y as isize - dy;
        if sy < y0 as isize || sy >= y1 as isize {
            continue;
        }
        let row = &plane[(sy as usize - y0) * bw..(sy as usize - y0 + 1) * bw];
        let out = &mut data[(y * w + x0) * 4..(y * w + x1) * 4];
        for (d, &a) in out.chunks_exact_mut(4).zip(row) {
            let a = (a * 255.0).round() as u32;
            if a == 0 {
                continue;
            }
            let sa = div255(c[3] * a);
            let keep = 255 - sa;
            for k in 0..4 {
                d[k] = (div255(c[k] * a) + div255(d[k] as u32 * keep)).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_positions_map_to_bytes() {
        let t = "añ😀b";
        assert_eq!(utf16_to_byte(t, 0), 0);
        assert_eq!(utf16_to_byte(t, 1), 1);
        assert_eq!(utf16_to_byte(t, 2), 3); // ñ is 2 bytes, 1 UTF-16 unit
        assert_eq!(utf16_to_byte(t, 4), 7); // the emoji is 4 bytes, 2 UTF-16 units
        assert_eq!(utf16_to_byte(t, 9), t.len());
    }

    #[test]
    fn box_sizes_grow_with_sigma() {
        let small = boxes(1.0);
        let big = boxes(8.0);
        assert!(small.iter().all(|b| b % 2 == 1));
        assert!(big.iter().sum::<usize>() > small.iter().sum::<usize>());
    }

    #[test]
    fn blur_keeps_total_alpha() {
        let (w, h) = (40, 40);
        let mut plane = vec![0.0; w * h];
        plane[20 * w + 20] = 100.0;
        blur_plane(&mut plane, w, h, 3.0);
        let sum: f32 = plane.iter().sum();
        assert!((sum - 100.0).abs() < 1.0, "{sum}");
        assert!(plane[20 * w + 20] < 100.0);
    }

    #[test]
    fn renders_lines_without_panicking() {
        let s = Settings::default();
        let mut g = Gfx::new(&s, 800, 300);
        let (lines, _, _) = on_screen(&s, true, false);
        g.set_lines(lines);
        g.set_pos(900);
        let out = g.render();
        assert!(out.data().chunks_exact(4).any(|p| p[3] > 0), "something was drawn");
    }

    /// Times wipe-only frames at the default window size on a 2560x1440 monitor:
    /// `cargo test --release -p app -- --ignored bench --nocapture`.
    #[test]
    #[ignore]
    fn bench_wipe_frame() {
        let s = Settings::default();
        let r = s.window_rect(2560, 1440);
        let mut g = Gfx::new(&s, r.w, r.h);
        let (lines, _, _) = on_screen(&s, true, false);
        g.set_lines(lines);
        g.set_pos(0);
        g.render();
        std::thread::sleep(ANIM);
        g.render();
        let t = Instant::now();
        let n = 60;
        for i in 0..n {
            g.set_pos(i * 30);
            g.render();
        }
        println!("window {}x{}: {:.2} ms per wipe frame", r.w, r.h, t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        // A frame while lines move redraws everything, like this one.
        let t = Instant::now();
        for i in 0..n {
            g.set_pos(i * 30);
            g.text_dirty = true;
            g.render();
        }
        println!("window {}x{}: {:.2} ms per full frame", r.w, r.h, t.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }

    /// Lists lines of the cached lyrics whose small and big looks wrap differently, with the user's settings:
    /// `cargo test --release -p app -- --ignored wrap_mismatch --nocapture`.
    #[test]
    #[ignore]
    fn wrap_mismatch() {
        let s = lyrics_core::load();
        let r = s.window_rect(2560, 1440);
        let mut g = Gfx::new(&s, r.w, r.h);
        let f = s.font.clone();
        let rows = |l: &Look| l.buf.layout_runs().map(|r| r.glyphs.len()).collect::<Vec<_>>();
        let words = |l: &Look| l.buf.layout_runs().map(|r| r.text[r.glyphs.first().map_or(0, |g| g.start)..r.glyphs.last().map_or(0, |g| g.end)].to_string()).collect::<Vec<_>>();
        let (mut n, mut bad) = (0, 0);
        for e in std::fs::read_dir(lyrics_core::cache_dir().unwrap()).unwrap().flatten() {
            let file = crate::lrc::parse(&std::fs::read_to_string(e.path()).unwrap());
            for line in &file {
                n += 1;
                let big = g.layout(&line.text, f.active_size, f.active_weight, 1.0, Align::Center);
                let small = g.layout_like(&line.text, f.inactive_size, f.inactive_weight, (f.inactive_size / f.active_size).min(1.0), Align::Center, &big);
                if rows(&small).len() != rows(&big).len() || words(&small) != words(&big) {
                    bad += 1;
                    println!("{:?}\n  small {:?}\n  big   {:?}", line.text, words(&small), words(&big));
                }
            }
        }
        println!("{bad} of {n} lines wrap differently (window {}x{})", r.w, r.h);
    }

    /// Writes a preview frame over a grey backdrop to $LY_PNG: `LY_PNG=/tmp/x.png cargo test -p app -- --ignored png`.
    #[test]
    #[ignore]
    fn png_preview() {
        let path = std::env::var("LY_PNG").expect("set LY_PNG");
        let s = Settings::default();
        let mut g = Gfx::new(&s, 900, 360);
        let (lines, _, _) = on_screen(&s, true, false);
        g.set_lines(lines);
        g.set_pos(1000);
        g.render();
        std::thread::sleep(ANIM);
        g.set_pos(1000);
        g.text_dirty = true;
        g.render();
        g.set_pos(1500); // a wipe-only frame: exercises the band redraw
        let out = g.render().clone();
        let mut bg = pixmap(900, 360);
        bg.fill(tiny_skia::Color::from_rgba8(70, 90, 110, 255));
        over_rows(&mut bg, &out, 1.0, (0, 360));
        bg.save_png(path).unwrap();
    }
}
