//! Direct2D / DirectComposition overlay renderer. Everything visual comes from `lyrics_core::Settings`.
use crate::lrc::{Shown, Syl};
use lyrics_core::{Align, BG_SCALE, Highlight, Settings, rgb};
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::*;
use windows_numerics::{Matrix3x2, Vector2};

/// Must match the room `Settings::window_rect` reserves for the credit line.
const CREDIT_SIZE: f32 = 12.0;
const CREDIT_GAP: f32 = 6.0;
/// A line wraps to at most this many rows; past that it shrinks. `Settings::window_rect` reserves room for it.
const MAX_ROWS: u32 = 2;
const GAP: f32 = 4.0;
const SIDE: f32 = 12.0;
const ANIM: Duration = Duration::from_millis(350);
/// Space between a line and its background vocals.
const BG_GAP: f32 = 2.0;
/// Background vocals are dimmer than the line they belong to while sung.
const BG_LIT: f32 = 0.7;

/// One lyric line on screen. `from`/`to` hold (y, activeness 0..1, alpha, x offset); the drawn value eases between
/// them. The x offset slides a line that changed alignment from its old side to its new one.
/// Each line keeps a layout in both looks so it can grow into the current line and shrink back out of it.
struct LineView {
    text: String,
    small: IDWriteTextLayout,
    big: IDWriteTextLayout,
    hs: f32,
    hb: f32,
    align: Align,
    second: bool,
    /// Word timings of the line, for the word-by-word wipe.
    syls: Vec<Syl>,
    /// Background vocals drawn small under the line.
    bg: Option<BgView>,
    from: [f32; 4],
    to: [f32; 4],
    /// Both looks pre-drawn (small, big), used only while animating: scaling a bitmap is cheap on the GPU, while
    /// scaled text is re-rasterised on the CPU every frame. Dropped when the animation ends.
    bmp: Option<[ID2D1Bitmap1; 2]>,
}

/// Background vocals of a line: one small look, wiped like the line when it has word timings.
struct BgView {
    text: String,
    layout: IDWriteTextLayout,
    h: f32,
    syls: Vec<Syl>,
    /// Pre-drawn lit look, like `LineView::bmp`.
    bmp: Option<ID2D1Bitmap1>,
}

impl LineView {
    /// Height the background part adds under the line.
    fn bg_extra(&self) -> f32 {
        self.bg.as_ref().map_or(0.0, |b| b.h + if self.text.is_empty() { 0.0 } else { BG_GAP })
    }

    /// When the last syllable of the line or its background vocals ends.
    fn end_ms(&self) -> Option<i64> {
        self.syls.iter().chain(self.bg.iter().flat_map(|b| &b.syls)).map(|s| s.end_ms).max()
    }
}

fn lerp(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}
fn ease(v: &LineView, p: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| lerp(v.from[i], v.to[i], p))
}

/// Where a line sits relative to the lines being sung.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Group {
    Before,
    Current,
    After,
}

/// Alignment of a line: its group's alignment (all groups use `align` unless the advanced options are on), mirrored
/// for the second voice of a duet.
fn line_align(s: &Settings, group: Group, second: bool) -> Align {
    let a = match (s.show_advanced, group) {
        (false, _) => s.align,
        (true, Group::Before) => s.align_before,
        (true, Group::Current) => s.align_current,
        (true, Group::After) => s.align_after,
    };
    if second { a.mirrored() } else { a }
}

/// Left edge of something `width` wide placed with `align` in a window `w` wide.
fn line_x(align: Align, w: f32, width: f32) -> f32 {
    match align {
        Align::Left => SIDE,
        Align::Center => (w - width) / 2.0,
        Align::Right => w - SIDE - width,
    }
}

/// The point a line grows and shrinks around, so its aligned edge stays put.
fn origin_x(align: Align, w: f32) -> f32 {
    match align {
        Align::Left => SIDE,
        Align::Center => w / 2.0,
        Align::Right => w - SIDE,
    }
}

/// How much of a syllable is sung at `pos_ms`, 0..1.
fn sung_fraction(s: &Syl, pos_ms: i64) -> f32 {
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
fn sung_range(syls: &[Syl], lead: usize, pos_ms: i64) -> (u32, Option<(u32, u32, f32)>) {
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
fn margin(s: &Settings) -> f32 {
    (s.style.outline_active.max(s.style.outline_inactive) + 2.0).ceil()
}

fn dwrite_align(a: Align) -> DWRITE_TEXT_ALIGNMENT {
    match a {
        Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
        Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
        Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
    }
}

fn layer_params(w: f32, h: f32, opacity: f32, brush: Option<ID2D1Brush>) -> D2D1_LAYER_PARAMETERS1 {
    D2D1_LAYER_PARAMETERS1 {
        contentBounds: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h },
        geometricMask: ManuallyDrop::new(None),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: Matrix3x2::identity(),
        opacity,
        opacityBrush: ManuallyDrop::new(brush),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
    }
}

/// Windows "Animation effects" (Settings > Accessibility > Visual effects). Off means no line animation.
fn client_animations() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut BOOL as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on.as_bool()
}

fn f32b(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}
fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}
fn hex_color(hex: &str, a: f32) -> D2D1_COLOR_F {
    let (r, g, b) = rgb(hex);
    color(r, g, b, a)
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

/// Resources that depend on the overlay size; rebuilt when the size changes.
struct Res {
    swap: IDXGISwapChain1,
    glass: ID2D1Bitmap1,
    /// The finished, masked glass. Redrawn only when `glass_dirty`, so animation frames do not re-run the blurs.
    glass_done: ID2D1Bitmap1,
    act: ID2D1Bitmap1,
    inact: ID2D1Bitmap1,
    /// The not-yet-sung part of word-synced current lines, drawn under `act` without its shadow and glow.
    unsung: ID2D1Bitmap1,
    blur_in: ID2D1Effect,
    blur_out: ID2D1Effect,
    blur_inact: ID2D1Effect,
    shadow_inact: ID2D1Effect,
    shadow_act: ID2D1Effect,
    glow: ID2D1Effect,
    mask: ID2D1RadialGradientBrush,
}

pub struct Gfx {
    dev: ID3D11Device,
    dxgi: IDXGIDevice,
    factory: IDXGIFactory2,
    ctx: ID2D1DeviceContext,
    d2d: ID2D1Factory1,
    _dcomp: IDCompositionDevice,
    _dtarget: IDCompositionTarget,
    visual: IDCompositionVisual,
    dw: IDWriteFactory,
    stroke: ID2D1StrokeStyle,
    fill: ID2D1SolidColorBrush,
    line: ID2D1SolidColorBrush,
    fmt_big: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_credit: IDWriteTextFormat,
    fmt_bg: IDWriteTextFormat,
    r: Res,
    s: Settings,
    w: u32,
    h: u32,
    have_glass: bool,
    glass_dirty: bool,
    text_dirty: bool,
    /// Visible lines, top to bottom, as (lyric index, text, active).
    lines: Vec<Shown>,
    /// Lines on screen by lyric index, including ones fading out.
    views: BTreeMap<usize, LineView>,
    /// Attribution drawn small under the lyrics: layout, height, its y and alpha eased like a line (y from, y to,
    /// alpha from, alpha to), and its pre-drawn look, so frames that only move the wipe do not re-rasterise it.
    credit: Option<String>,
    credit_view: Option<(IDWriteTextLayout, f32, [f32; 4], Option<ID2D1Bitmap1>)>,
    /// Lines or credit changed: positions are recomputed on the next render.
    pending: bool,
    /// Text formats or size changed: every layout is rebuilt and nothing animates.
    relayout: bool,
    anim_at: Instant,
    animating: bool,
    /// Playback position for the word-by-word wipe, and the one the wipe was last drawn at.
    pos_ms: i64,
    drawn_pos: i64,
    /// Opacity ramp across the soft edge of the wipe.
    wipe: ID2D1LinearGradientBrush,
}

unsafe fn bitmap_props(target: bool) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: if target { D2D1_BITMAP_OPTIONS_TARGET } else { D2D1_BITMAP_OPTIONS_NONE },
        ..Default::default()
    }
}

unsafe fn effect(ctx: &ID2D1DeviceContext, clsid: &GUID, input: &ID2D1Bitmap1) -> Result<ID2D1Effect> {
    let e = unsafe { ctx.CreateEffect(clsid)? };
    let img: ID2D1Image = input.cast()?;
    unsafe { e.SetInput(0, &img, true) };
    Ok(e)
}

// Strokes glyph outlines for the text outline. Colour-font runs (emoji) are skipped so they get no border.
#[implement(IDWriteTextRenderer)]
struct OutlineRenderer {
    ctx: ID2D1DeviceContext,
    d2d: ID2D1Factory1,
    brush: ID2D1SolidColorBrush,
    style: ID2D1StrokeStyle,
    width: f32,
    /// The line's transform; glyph runs are placed inside it.
    base: Matrix3x2,
}

impl IDWritePixelSnapping_Impl for OutlineRenderer_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const core::ffi::c_void) -> Result<BOOL> {
        Ok(BOOL(1))
    }
    fn GetCurrentTransform(&self, _: *const core::ffi::c_void, t: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe { *t = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 } };
        Ok(())
    }
    fn GetPixelsPerDip(&self, _: *const core::ffi::c_void) -> Result<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for OutlineRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        _: *const core::ffi::c_void,
        x: f32,
        y: f32,
        _: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        unsafe {
            let run = &*run;
            let Some(face) = run.fontFace.as_ref() else { return Ok(()) };
            if let Ok(f2) = face.cast::<IDWriteFontFace2>() {
                if f2.IsColorFont().as_bool() {
                    return Ok(());
                }
            }
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            face.GetGlyphRunOutline(
                run.fontEmSize,
                run.glyphIndices,
                Some(run.glyphAdvances),
                Some(run.glyphOffsets),
                run.glyphCount,
                run.isSideways.as_bool(),
                run.bidiLevel % 2 == 1,
                &sink.cast::<ID2D1SimplifiedGeometrySink>()?,
            )?;
            sink.Close()?;
            self.ctx.SetTransform(&(Matrix3x2::translation(x, y) * self.base));
            self.ctx.DrawGeometry(&geo, &self.brush, self.width, &self.style);
            self.ctx.SetTransform(&self.base);
        }
        Ok(())
    }
    fn DrawUnderline(&self, _: *const core::ffi::c_void, _: f32, _: f32, _: *const DWRITE_UNDERLINE, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawStrikethrough(&self, _: *const core::ffi::c_void, _: f32, _: f32, _: *const DWRITE_STRIKETHROUGH, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawInlineObject(&self, _: *const core::ffi::c_void, _: f32, _: f32, _: Ref<IDWriteInlineObject>, _: BOOL, _: BOOL, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
}

impl Gfx {
    pub unsafe fn new(hwnd: HWND, s: &Settings, w: u32, h: u32) -> Result<Gfx> {
        unsafe {
            let mut dev: Option<ID3D11Device> = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?;
            let dev = dev.unwrap();
            let dxgi: IDXGIDevice = dev.cast()?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let ctx = d2d.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let dtarget = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            dtarget.SetRoot(&visual)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let stroke = d2d
                .CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES1 {
                        transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
                        startCap: D2D1_CAP_STYLE_ROUND,
                        endCap: D2D1_CAP_STYLE_ROUND,
                        dashCap: D2D1_CAP_STYLE_ROUND,
                        lineJoin: D2D1_LINE_JOIN_ROUND,
                        miterLimit: 1.0,
                        dashStyle: D2D1_DASH_STYLE_SOLID,
                        dashOffset: 0.0,
                    },
                    None,
                )?
                .cast::<ID2D1StrokeStyle>()?;
            let fill = ctx.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None)?;
            let line = ctx.CreateSolidColorBrush(&color(0.0, 0.0, 0.0, 1.0), None)?;
            let fmt_big = Self::format(&dw, s, true)?;
            let fmt_small = Self::format(&dw, s, false)?;
            let fmt_credit = Self::credit_format(&dw, s)?;
            let fmt_bg = Self::bg_format(&dw, s)?;
            let r = Self::build_res(&dev, &factory, &ctx, &visual, &dcomp, w, h)?;
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(0.0, 0.0, 0.0, 1.0) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(0.0, 0.0, 0.0, 0.0) },
            ];
            let coll = ctx.CreateGradientStopCollection(&stops, D2D1_COLOR_SPACE_SRGB, D2D1_COLOR_SPACE_SRGB, D2D1_BUFFER_PRECISION_8BPC_UNORM, D2D1_EXTEND_MODE_CLAMP, D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED)?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: Vector2 { X: 1.0, Y: 0.0 } };
            let wipe = ctx.CreateLinearGradientBrush(&props, None, &coll)?;
            let mut g = Gfx {
                dev, dxgi, factory, ctx, d2d, _dcomp: dcomp, _dtarget: dtarget, visual, dw, stroke, fill, line, fmt_big, fmt_small,
                fmt_credit, fmt_bg, r, s: s.clone(), w, h, have_glass: false, glass_dirty: true, text_dirty: true, lines: Vec::new(), views: BTreeMap::new(), credit: None, credit_view: None, pending: false,
                relayout: true, anim_at: Instant::now(), animating: false, pos_ms: 0, drawn_pos: 0, wipe,
            };
            g.apply_params()?;
            Ok(g)
        }
    }

    unsafe fn format(dw: &IDWriteFactory, s: &Settings, active: bool) -> Result<IDWriteTextFormat> {
        unsafe {
            let (size, weight) = if active { (s.font.active_size, s.font.active_weight) } else { (s.font.inactive_size, s.font.inactive_weight) };
            let family: Vec<u16> = s.font.family.encode_utf16().chain(std::iter::once(0)).collect();
            let fmt = dw.CreateTextFormat(PCWSTR(family.as_ptr()), None, DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(fmt)
        }
    }

    unsafe fn credit_format(dw: &IDWriteFactory, s: &Settings) -> Result<IDWriteTextFormat> {
        unsafe {
            let family: Vec<u16> = s.font.family.encode_utf16().chain(std::iter::once(0)).collect();
            let fmt = dw.CreateTextFormat(PCWSTR(family.as_ptr()), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, CREDIT_SIZE, w!("en-us"))?;
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(fmt)
        }
    }

    unsafe fn bg_format(dw: &IDWriteFactory, s: &Settings) -> Result<IDWriteTextFormat> {
        unsafe {
            let family: Vec<u16> = s.font.family.encode_utf16().chain(std::iter::once(0)).collect();
            let size = s.font.inactive_size * BG_SCALE;
            let fmt = dw.CreateTextFormat(PCWSTR(family.as_ptr()), None, DWRITE_FONT_WEIGHT(s.font.inactive_weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(fmt)
        }
    }

    unsafe fn build_res(
        dev: &ID3D11Device,
        factory: &IDXGIFactory2,
        ctx: &ID2D1DeviceContext,
        visual: &IDCompositionVisual,
        dcomp: &IDCompositionDevice,
        w: u32,
        h: u32,
    ) -> Result<Res> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForComposition(dev, &desc, None)?;
            visual.SetContent(&swap)?;
            dcomp.Commit()?;
            let size = D2D_SIZE_U { width: w, height: h };
            let glass = ctx.CreateBitmap(size, None, 0, &bitmap_props(false))?;
            let glass_done = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let act = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let inact = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let unsung = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let blur_in = effect(ctx, &CLSID_D2D1GaussianBlur, &glass)?;
            let blur_out = effect(ctx, &CLSID_D2D1GaussianBlur, &glass)?;
            for b in [&blur_in, &blur_out] {
                b.SetValue(2, D2D1_PROPERTY_TYPE_UNKNOWN, &1u32.to_le_bytes())?; // border mode: hard
            }
            let blur_inact = effect(ctx, &CLSID_D2D1GaussianBlur, &inact)?;
            let shadow_inact = ctx.CreateEffect(&CLSID_D2D1Shadow)?;
            shadow_inact.SetInput(0, &blur_inact.GetOutput()?, true);
            let shadow_act = effect(ctx, &CLSID_D2D1Shadow, &act)?;
            let glow = effect(ctx, &CLSID_D2D1Shadow, &act)?;
            let mask = Self::make_mask(ctx, w, h, 0.65)?;
            Ok(Res { swap, glass, glass_done, act, inact, unsung, blur_in, blur_out, blur_inact, shadow_inact, shadow_act, glow, mask })
        }
    }

    unsafe fn make_mask(ctx: &ID2D1DeviceContext, w: u32, h: u32, fade: f32) -> Result<ID2D1RadialGradientBrush> {
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(0.0, 0.0, 0.0, 1.0) },
                D2D1_GRADIENT_STOP { position: fade * 0.4, color: color(0.0, 0.0, 0.0, 1.0) },
                D2D1_GRADIENT_STOP { position: fade, color: color(0.0, 0.0, 0.0, 0.0) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(0.0, 0.0, 0.0, 0.0) },
            ];
            let coll = ctx.CreateGradientStopCollection(&stops, D2D1_COLOR_SPACE_SRGB, D2D1_COLOR_SPACE_SRGB, D2D1_BUFFER_PRECISION_8BPC_UNORM, D2D1_EXTEND_MODE_CLAMP, D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED)?;
            ctx.CreateRadialGradientBrush(
                &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: Vector2 { X: w as f32 / 2.0, Y: h as f32 / 2.0 },
                    gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                    radiusX: w as f32 / 2.0,
                    radiusY: h as f32 / 2.0,
                },
                None,
                &coll,
            )
        }
    }

    /// Pushes the current settings into effects, mask and text formats.
    unsafe fn apply_params(&mut self) -> Result<()> {
        unsafe {
            let s = &self.s;
            let std = |v: f32| f32b(&[v / 2.0]); // CSS-like radius to Gaussian standard deviation
            let r = &self.r;
            r.blur_in.SetValue(0, D2D1_PROPERTY_TYPE_UNKNOWN, &std(s.blur.glass_inside))?;
            r.blur_out.SetValue(0, D2D1_PROPERTY_TYPE_UNKNOWN, &std(s.blur.glass_outside))?;
            r.blur_inact.SetValue(0, D2D1_PROPERTY_TYPE_UNKNOWN, &std(s.blur.line))?;
            let (sr, sg, sb) = rgb(&s.style.shadow_color);
            for e in [&r.shadow_inact, &r.shadow_act] {
                e.SetValue(0, D2D1_PROPERTY_TYPE_UNKNOWN, &std(s.style.shadow_blur))?;
                e.SetValue(1, D2D1_PROPERTY_TYPE_UNKNOWN, &f32b(&[sr, sg, sb, s.style.shadow_opacity]))?;
            }
            let (gr, gg, gb) = rgb(&s.style.glow_color);
            r.glow.SetValue(0, D2D1_PROPERTY_TYPE_UNKNOWN, &std(s.style.glow_size))?;
            r.glow.SetValue(1, D2D1_PROPERTY_TYPE_UNKNOWN, &f32b(&[gr, gg, gb, s.style.glow_opacity]))?;
            self.r.mask = Self::make_mask(&self.ctx, self.w, self.h, s.blur.glass_feather)?;
            self.fmt_big = Self::format(&self.dw, &self.s, true)?;
            self.fmt_small = Self::format(&self.dw, &self.s, false)?;
            self.fmt_credit = Self::credit_format(&self.dw, &self.s)?;
            self.fmt_bg = Self::bg_format(&self.dw, &self.s)?;
            self.text_dirty = true;
            self.glass_dirty = true;
            self.relayout = true;
            self.pending = true;
        }
        Ok(())
    }

    /// Applies new settings; the overlay size is passed in because the caller already resized the window to it.
    pub unsafe fn apply(&mut self, s: &Settings, w: u32, h: u32) -> Result<()> {
        unsafe {
            self.s = s.clone();
            if (w, h) != (self.w, self.h) {
                self.w = w;
                self.h = h;
                self.r = Self::build_res(&self.dev, &self.factory, &self.ctx, &self.visual, &self._dcomp, w, h)?;
                self.have_glass = false;
            }
            self.apply_params()
        }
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

    /// Sets the playback position for the wipe. True when the wipe on screen is now out of date (a seek, or a line
    /// starting while nothing else moves), so the caller should render.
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
    unsafe fn layout(&self, text: &str, fmt: &IDWriteTextFormat, size: f32, wrap: f32) -> Result<(IDWriteTextLayout, f32)> {
        unsafe {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let avail = (self.w as f32 - 2.0 * SIDE).max(50.0) * wrap;
            let layout = self.dw.CreateTextLayout(&utf16, fmt, avail, self.h as f32)?;
            let mut cur = size;
            loop {
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                if m.lineCount <= MAX_ROWS || cur <= size * 0.6 {
                    return Ok((layout, m.height));
                }
                cur *= 0.9;
                layout.SetFontSize(cur, DWRITE_TEXT_RANGE { startPosition: 0, length: utf16.len() as u32 })?;
            }
        }
    }

    /// Lays out new lines and gives every line its new target. Lines that stay on screen ease there; lines that
    /// come or go slide along with them while fading. With no line in common (new song, seek, hiding) lines fade in
    /// and out in place; after a settings change it snaps.
    unsafe fn retarget(&mut self) -> Result<()> {
        unsafe {
            let p = self.progress();
            let relayout = std::mem::take(&mut self.relayout);
            let mut old = std::mem::take(&mut self.views);
            let mut views = BTreeMap::new();
            let mut tops = Vec::new();
            let mut y = 0.0;
            let w = self.w as f32;
            let first = self.lines.iter().find(|l| l.active).map(|l| l.idx);
            for (i, Shown { idx, line, active }) in self.lines.iter().enumerate() {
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
                        let f = &self.s.font;
                        let (small, hs) = self.layout(text, &self.fmt_small, f.inactive_size, (f.inactive_size / f.active_size).min(1.0))?;
                        let (big, hb) = self.layout(text, &self.fmt_big, f.active_size, 1.0)?;
                        for l in [&small, &big] {
                            l.SetTextAlignment(dwrite_align(align))?;
                        }
                        // A line with only background vocals takes no room of its own.
                        let (hs, hb) = if text.is_empty() { (0.0, 0.0) } else { (hs, hb) };
                        LineView { text: text.clone(), small, big, hs, hb, align, second: line.second, syls: Vec::new(), bg: None, from: [f32::NAN; 4], to: [0.0; 4], bmp: None }
                    }
                };
                v.syls = line.syls.clone();
                let bg_text = if self.s.show_background { line.bg_text() } else { String::new() };
                if bg_text.is_empty() {
                    v.bg = None;
                } else if v.bg.as_ref().is_none_or(|b| b.text != bg_text) {
                    let (layout, h) = self.layout(&bg_text, &self.fmt_bg, self.s.font.inactive_size * BG_SCALE, 1.0)?;
                    layout.SetTextAlignment(dwrite_align(v.align))?;
                    v.bg = Some(BgView { text: bg_text, layout, h, syls: Vec::new(), bmp: None });
                }
                if let Some(b) = &mut v.bg {
                    b.syls = line.bg.clone();
                }
                if v.align != align {
                    // Slide from the old side: the offset that keeps the text where it is under the new alignment.
                    let mut m = DWRITE_TEXT_METRICS::default();
                    (if *active { &v.big } else { &v.small }).GetMetrics(&mut m)?;
                    v.from[3] += line_x(v.align, w, m.width) - line_x(align, w, m.width);
                    for l in [&v.small, &v.big].into_iter().chain(v.bg.as_ref().map(|b| &b.layout)) {
                        l.SetTextAlignment(dwrite_align(align))?;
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
                y += if *active { v.hb } else { v.hs } + v.bg_extra();
                views.insert(*idx, v);
            }
            let credit = match &self.credit {
                Some(c) => {
                    let (l, ch) = self.layout(c, &self.fmt_credit, CREDIT_SIZE, 1.0)?;
                    // It sits under the upcoming lines, so it follows their side.
                    l.SetTextAlignment(dwrite_align(line_align(&self.s, Group::After, false)))?;
                    Some((l, ch))
                }
                None => None,
            };
            let total = y + credit.as_ref().map_or(0.0, |c| CREDIT_GAP + c.1);
            let (h, pad) = (self.h as f32, self.s.blur.glass_padding);
            // The block hugs the screen edge it is anchored to, so wrapped lines grow away from that edge.
            let top = match self.s.position.anchor.v() {
                0 => pad,
                2 => h - pad - total,
                _ => (h - total) / 2.0,
            };
            // `views` iterates in lyric order, the same order as `self.lines` and `tops`.
            let mut shift = None;
            for (sh, (v, t)) in self.lines.iter().zip(views.values_mut().zip(&tops)) {
                v.to = [top + t, if sh.active { 1.0 } else { 0.0 }, 1.0, 0.0];
                if !v.from[0].is_nan() && shift.is_none() {
                    shift = Some(v.to[0] - v.from[0]);
                }
            }
            let motion = (shift.is_some() || !relayout) && client_animations();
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
            let prev = self.credit_view.take().map(|(l, ch, f, b)| (l, ch, lerp(f[0], f[1], p), lerp(f[2], f[3], p), b));
            self.credit_view = match (credit, prev) {
                (Some((l, ch)), prev) => {
                    let (y, a) = match prev {
                        Some((_, _, y, a, _)) if motion => (y, a),
                        _ if motion => (credit_y, 0.0), // fades in where it ends up
                        _ => (credit_y, 1.0),
                    };
                    Some((l, ch, [y, credit_y, a, 1.0], None))
                }
                // A credit that left moves with the lines while it fades out.
                (None, Some((l, ch, y, a, b))) if motion => Some((l, ch, [y, y + shift, a, 0.0], b)),
                (None, _) => None,
            };
            self.anim_at = Instant::now();
            self.animating = motion;
            self.text_dirty = true;
            self.glass_dirty = true;
        }
        Ok(())
    }

    pub fn set_glass(&mut self, bgra: &[u8]) {
        if bgra.len() == (self.w * self.h * 4) as usize {
            unsafe {
                let _ = self.r.glass.CopyFromMemory(None, bgra.as_ptr() as _, self.w * 4);
            }
            self.have_glass = true;
            self.glass_dirty = true;
        }
    }

    pub fn clear_glass(&mut self) {
        self.have_glass = false;
    }

    /// Room around a pre-drawn line for its outline.
    fn margin(&self) -> f32 {
        margin(&self.s)
    }

    /// Pre-draws a line in the small (other lines) and big (current line) look. Call outside BeginDraw.
    unsafe fn line_bitmaps(&self, v: &LineView) -> Result<[ID2D1Bitmap1; 2]> {
        unsafe {
            let st = &self.s.style;
            let looks = [(&v.small, v.hs, st.outline_inactive, self.fill_for(v.second, false)), (&v.big, v.hb, st.outline_active, self.fill_for(v.second, true))];
            let mut out = Vec::new();
            for (layout, lh, outline, fill) in looks {
                out.push(self.look_bitmap(layout, lh, outline, fill, v.align)?);
            }
            Ok([out.remove(0), out.remove(0)])
        }
    }

    /// Pre-draws one look of a layout into a bitmap covering the window width. Call outside BeginDraw.
    unsafe fn look_bitmap(&self, layout: &IDWriteTextLayout, lh: f32, outline: f32, fill: D2D1_COLOR_F, align: Align) -> Result<ID2D1Bitmap1> {
        unsafe {
            let mg = self.margin();
            let bw = (self.w as f32 - 2.0 * SIDE).max(50.0) + 2.0 * mg;
            let size = D2D_SIZE_U { width: bw.ceil() as u32, height: (lh + 2.0 * mg).ceil() as u32 };
            let b = self.ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            self.ctx.SetTarget(&b);
            self.ctx.BeginDraw();
            self.ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            self.draw_layout(layout, Matrix3x2::translation(mg - SIDE, mg), 1.0, outline, fill, hex_color(&self.s.style.outline_color, 0.9), align)?;
            self.ctx.EndDraw(None, None)?;
            self.ctx.SetTarget(None);
            Ok(b)
        }
    }

    /// Text colour of a line: the second voice's own colour when one is set.
    fn fill_for(&self, second: bool, active: bool) -> D2D1_COLOR_F {
        let st = &self.s.style;
        let hex = match (second && !st.second_voice_color.is_empty(), active) {
            (true, _) => &st.second_voice_color,
            (false, true) => &st.active_color,
            (false, false) => &st.inactive_color,
        };
        hex_color(hex, 1.0)
    }

    /// Draws `layout` with `m` applied; `alpha` goes through a layer so outline and fill fade together.
    unsafe fn draw_layout(&self, layout: &IDWriteTextLayout, m: Matrix3x2, alpha: f32, outline: f32, fill: D2D1_COLOR_F, line: D2D1_COLOR_F, align: Align) -> Result<()> {
        unsafe {
            let ctx = &self.ctx;
            if alpha < 0.999 {
                ctx.PushLayer(&layer_params(self.w as f32, self.h as f32, alpha, None), None);
            }
            ctx.SetTransform(&m);
            // Place the layout box on the line's side; a narrowed small layout is narrower than the window.
            let x = line_x(align, self.w as f32, layout.GetMaxWidth());
            if outline > 0.0 {
                self.line.SetColor(&line);
                let r: IDWriteTextRenderer = OutlineRenderer {
                    ctx: ctx.clone(),
                    d2d: self.d2d.clone(),
                    brush: self.line.clone(),
                    style: self.stroke.clone(),
                    width: outline * 2.0, // stroke is centred on the edge; the fill covers the inner half
                    base: m,
                }
                .into();
                layout.Draw(None, &r, x, 0.0)?;
            }
            self.fill.SetColor(&fill);
            ctx.DrawTextLayout(Vector2 { X: x, Y: 0.0 }, layout, &self.fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            ctx.SetTransform(&Matrix3x2::identity());
            if alpha < 0.999 {
                ctx.PopLayer();
            }
        }
        Ok(())
    }

    /// Draws a pre-drawn line look with the line's transform, optionally clipped (in line coordinates).
    unsafe fn draw_bmp(&self, b: &ID2D1Bitmap1, m: Matrix3x2, alpha: f32, clip: Option<D2D_RECT_F>) {
        unsafe {
            let mg = self.margin();
            let sz = b.GetSize();
            self.ctx.SetTransform(&m);
            if let Some(c) = &clip {
                self.ctx.PushAxisAlignedClip(c, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let dest = D2D_RECT_F { left: SIDE - mg, top: -mg, right: SIDE - mg + sz.width, bottom: -mg + sz.height };
            self.ctx.DrawBitmap(b, Some(&dest), alpha, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            if clip.is_some() {
                self.ctx.PopAxisAlignedClip();
            }
            self.ctx.SetTransform(&Matrix3x2::identity());
        }
    }

    /// Draws the sung part of a word-synced current line: rows before the syllable being sung in full, its row up
    /// to the sung point with a soft edge `wipe_softness` px wide.
    unsafe fn draw_sung(&self, layout: &IDWriteTextLayout, syls: &[Syl], align: Align, b: &ID2D1Bitmap1, m: Matrix3x2, alpha: f32) -> Result<()> {
        unsafe {
            let cat: String = syls.iter().map(|s| s.text.as_str()).collect();
            let lead = cat.encode_utf16().count() - cat.trim_start().encode_utf16().count();
            let (full, partial) = sung_range(syls, lead, self.pos_ms);
            let total = cat.trim().encode_utf16().count() as u32;
            if full == 0 && partial.is_none() {
                return Ok(()); // nothing sung yet: the soft edge would light the first letter early
            }
            // The sung point as (text position, x in layout coordinates).
            let edge = match partial {
                Some((start, len, f)) => {
                    let len = len.max(1);
                    let mut n = 0;
                    let _ = layout.HitTestTextRange(start, len, 0.0, 0.0, None, &mut n); // asks for the box count
                    let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); n as usize];
                    layout.HitTestTextRange(start, len, 0.0, 0.0, Some(&mut hits), &mut n)?;
                    let hits = &hits[..(n as usize).min(hits.len())];
                    let mut left = f * hits.iter().map(|h| h.width).sum::<f32>();
                    let mut at = None;
                    for h in hits {
                        if left <= h.width {
                            at = Some((h.textPosition, h.left + left));
                            break;
                        }
                        left -= h.width;
                    }
                    at.or(hits.last().map(|h| (h.textPosition, h.left + h.width)))
                }
                None if full < total => {
                    let (mut x, mut y, mut hm) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
                    layout.HitTestTextPosition(full, false, &mut x, &mut y, &mut hm)?;
                    Some((full, x))
                }
                None => None,
            };
            let Some((pos, x)) = edge else {
                self.draw_bmp(b, m, alpha, None);
                return Ok(());
            };
            let mut n = 0;
            let _ = layout.GetLineMetrics(None, &mut n); // asks for the row count
            let mut rows = vec![DWRITE_LINE_METRICS::default(); n as usize];
            layout.GetLineMetrics(Some(&mut rows), &mut n)?;
            let mg = self.margin();
            let bx = line_x(align, self.w as f32, layout.GetMaxWidth());
            let soft = self.s.style.wipe_softness;
            let (mut start, mut top) = (0u32, 0.0f32);
            for (i, r) in rows.iter().enumerate() {
                let band_top = if i == 0 { top - mg } else { top };
                let band_bottom = if i + 1 == rows.len() { top + r.height + mg } else { top + r.height };
                let on_edge_row = pos < start + r.length || i + 1 == rows.len();
                let right = if on_edge_row { bx + x + soft / 2.0 } else { f32::MAX / 4.0 };
                let clip = D2D_RECT_F { left: -f32::MAX / 4.0, top: band_top, right, bottom: band_bottom };
                if on_edge_row && soft >= 0.5 {
                    // Fade the sung text out across the soft edge (gradient in line coordinates).
                    self.wipe.SetStartPoint(Vector2 { X: bx + x - soft / 2.0, Y: 0.0 });
                    self.wipe.SetEndPoint(Vector2 { X: bx + x + soft / 2.0, Y: 0.0 });
                    self.ctx.SetTransform(&m);
                    let mut lp = layer_params(self.w as f32, self.h as f32, 1.0, Some(self.wipe.cast::<ID2D1Brush>()?));
                    // Unbounded (D2D's InfiniteRect): bounds at the layout box would cut the outline above row 0.
                    lp.contentBounds = D2D_RECT_F { left: -f32::MAX, top: -f32::MAX, right: f32::MAX, bottom: f32::MAX };
                    self.ctx.PushLayer(&lp, None);
                    self.draw_bmp(b, m, alpha, Some(clip));
                    self.ctx.SetTransform(&m);
                    self.ctx.PopLayer();
                    self.ctx.SetTransform(&Matrix3x2::identity());
                } else {
                    self.draw_bmp(b, m, alpha, Some(clip));
                }
                if on_edge_row {
                    break;
                }
                start += r.length;
                top += r.height;
            }
        }
        Ok(())
    }

    /// Draws a line's background vocals in one pass: under the line, other-lines look when it is not current, lit and
    /// dimmer (`BG_LIT`) when it is, wiped like the line when they have word timings.
    unsafe fn draw_bg(&self, v: &LineView, c: [f32; 4], pass: Pass, wipe: bool, unsung_alpha: f32, outline: f32) -> Result<()> {
        unsafe {
            let Some(bg) = &v.bg else { return Ok(()) };
            let wipe = wipe && !bg.syls.is_empty();
            let weight = match pass {
                Pass::Inact => 1.0 - c[1],
                Pass::Unsung if wipe => c[1] * unsung_alpha,
                Pass::Unsung => 0.0,
                Pass::Act => c[1] * BG_LIT,
            };
            let alpha = c[2] * weight;
            if alpha < 0.004 {
                return Ok(());
            }
            let gap = if v.text.is_empty() { 0.0 } else { BG_GAP };
            let mut m = Matrix3x2::translation(c[3], c[0] + lerp(v.hs, v.hb, c[1]) + gap);
            match (&bg.bmp, wipe && pass != Pass::Inact) {
                (Some(b), true) => {
                    if !self.animating {
                        m.M31 = m.M31.round();
                        m.M32 = m.M32.round();
                    }
                    if pass == Pass::Act {
                        self.draw_sung(&bg.layout, &bg.syls, v.align, b, m, alpha)?;
                    } else {
                        self.draw_bmp(b, m, alpha, None);
                    }
                }
                _ => {
                    let outline_color = hex_color(&self.s.style.outline_color, 0.9);
                    self.draw_layout(&bg.layout, m, alpha, outline, self.fill_for(v.second, pass != Pass::Inact), outline_color, v.align)?;
                }
            }
        }
        Ok(())
    }

    pub unsafe fn render(&mut self) -> Result<()> {
        unsafe {
            if std::mem::take(&mut self.pending) {
                self.retarget()?;
            }
            let ctx = self.ctx.clone();
            let (w, h) = (self.w as f32, self.h as f32);
            let st = self.s.style.clone();
            let p = self.progress();
            let (small_size, big_size) = (self.s.font.inactive_size, self.s.font.active_size);
            // Vertical extent of what is on screen now, for the glass.
            let (mut top, mut bottom) = (f32::MAX, f32::MIN);
            for v in self.views.values().filter(|v| v.to[2] > 0.0) {
                let c = ease(v, p);
                top = top.min(c[0]);
                bottom = bottom.max(c[0] + lerp(v.hs, v.hb, c[1]) + v.bg_extra());
            }
            let credit_y = self.credit_view.as_ref().map(|(_, ch, f, _)| (lerp(f[0], f[1], p), *ch, lerp(f[2], f[3], p), f[3] > 0.0));
            if let Some((cy, ch, _, true)) = credit_y {
                top = top.min(cy);
                bottom = bottom.max(cy + ch);
            }
            let redraw_inact = self.text_dirty || self.animating;
            let redraw_act = redraw_inact || self.wipe_changed();
            if redraw_act {
                self.text_dirty = false;
                // Mid-animation frames draw pre-drawn bitmaps; the last frame draws sharp text again. Lines being sung
                // word by word always use their pre-drawn current look, so the per-frame wipe stays cheap.
                let use_bmp = self.animating && p < 1.0;
                let missing: Vec<usize> = self.views.iter().filter(|(_, v)| v.bmp.is_none() && (use_bmp || self.wipes(v))).map(|(k, _)| *k).collect();
                for k in missing {
                    let b = self.line_bitmaps(&self.views[&k])?;
                    self.views.get_mut(&k).unwrap().bmp = Some(b);
                }
                let bg_missing: Vec<usize> = self.views.iter().filter(|(_, v)| v.bg.as_ref().is_some_and(|b| b.bmp.is_none()) && self.wipes(v)).map(|(k, _)| *k).collect();
                for k in bg_missing {
                    let v = &self.views[&k];
                    let bg = v.bg.as_ref().unwrap();
                    let b = self.look_bitmap(&bg.layout, bg.h, st.outline_active, self.fill_for(v.second, true), v.align)?;
                    self.views.get_mut(&k).unwrap().bg.as_mut().unwrap().bmp = Some(b);
                }
                if let Some((layout, ch, _, None)) = &self.credit_view {
                    let b = self.look_bitmap(layout, *ch, st.outline_inactive.min(1.0), hex_color(&st.inactive_color, 0.75), Align::Center)?;
                    self.credit_view.as_mut().unwrap().3 = Some(b);
                }
                // The credit gets the shadow with the lit text, as it always had; with a glow it goes with the unsung
                // text instead, so it does not glow.
                let credit_pass = if st.glow_opacity > 0.0 { Pass::Unsung } else { Pass::Act };
                // The unsung part is drawn inside the current-line layer, so this ratio gives it the other-lines opacity.
                let unsung_alpha = if st.active_opacity > 0.0 { (st.inactive_opacity / st.active_opacity).min(1.0) } else { 0.0 };
                let passes = [(&self.r.inact, Pass::Inact, st.outline_inactive), (&self.r.unsung, Pass::Unsung, st.outline_active), (&self.r.act, Pass::Act, st.outline_active)];
                let outline_color = hex_color(&st.outline_color, 0.9);
                for (target, pass, outline) in passes {
                    if pass == Pass::Inact && !redraw_inact {
                        continue; // only the wipe moved
                    }
                    ctx.SetTarget(target);
                    ctx.BeginDraw();
                    ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
                    for v in self.views.values() {
                        let c = ease(v, p);
                        let wipe = self.wipes(v);
                        self.draw_bg(v, c, pass, wipe, unsung_alpha, outline)?;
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
                        let (layout, scale) = if act_look { (&v.big, size / big_size) } else { (&v.small, size / small_size) };
                        // Scale around the line's aligned edge, then move to its x offset and y.
                        let mut m = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: origin_x(v.align, w) * (1.0 - scale) + c[3], M32: c[0] };
                        match (&v.bmp, use_bmp || (wipe && act_look)) {
                            (Some(b), true) => {
                                if !self.animating {
                                    // Whole pixels keep a resting pre-drawn line as sharp as text.
                                    m.M31 = m.M31.round();
                                    m.M32 = m.M32.round();
                                }
                                let b = &b[act_look as usize];
                                if wipe && pass == Pass::Act {
                                    self.draw_sung(&v.big, &v.syls, v.align, b, m, alpha)?;
                                } else {
                                    self.draw_bmp(b, m, alpha, None);
                                }
                            }
                            _ => self.draw_layout(layout, m, alpha, outline, self.fill_for(v.second, act_look), outline_color, v.align)?,
                        }
                    }
                    // Never in the other-lines pass: its blur would make the credit unreadable.
                    if let (true, Some((_, _, _, Some(b))), Some((cy, _, ca, _))) = (pass == credit_pass, &self.credit_view, credit_y) {
                        let cy = if self.animating { cy } else { cy.round() };
                        self.draw_bmp(b, Matrix3x2::translation(0.0, cy), ca, None);
                    }
                    ctx.EndDraw(None, None)?;
                }
                self.drawn_pos = self.pos_ms;
                if self.animating && p >= 1.0 {
                    self.animating = false;
                    let lines = &self.lines;
                    self.views.retain(|k, _| lines.iter().any(|l| l.idx == *k));
                    if self.credit_view.as_ref().is_some_and(|(_, _, f, _)| f[3] == 0.0) {
                        self.credit_view = None; // its fade-out has finished
                    }
                    let keep: Vec<bool> = self.views.values().map(|v| self.wipes(v)).collect();
                    for (v, _) in self.views.values_mut().zip(keep).filter(|(_, k)| !k) {
                        v.bmp = None;
                        if let Some(b) = &mut v.bg {
                            b.bmp = None;
                        }
                    }
                    self.glass_dirty = true; // settle the glass on the final positions
                }
            }

            let lin = D2D1_INTERPOLATION_MODE_LINEAR;
            let over = D2D1_COMPOSITE_MODE_SOURCE_OVER;
            let layer = |opacity: f32, brush: Option<ID2D1Brush>| layer_params(w, h, opacity, brush);
            let glass_on = self.s.blur.glass_enabled && !self.s.allow_capture && self.have_glass && top < bottom;
            if glass_on && std::mem::take(&mut self.glass_dirty) {
                ctx.SetTarget(&self.r.glass_done);
                ctx.BeginDraw();
                ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
                // The glass covers the text block plus padding, not the whole (taller, wrap-ready) window.
                let pad = self.s.blur.glass_padding;
                let mask = &self.r.mask;
                mask.SetCenter(Vector2 { X: w / 2.0, Y: (top + bottom) / 2.0 });
                mask.SetRadiusX(w / 2.0);
                mask.SetRadiusY((bottom - top) / 2.0 + pad);
                if self.s.blur.glass_outside > 0.0 {
                    ctx.PushAxisAlignedClip(&D2D_RECT_F { left: 0.0, top: top - pad, right: w, bottom: bottom + pad }, D2D1_ANTIALIAS_MODE_ALIASED);
                    ctx.DrawImage(&self.r.blur_out.GetOutput()?, None, None, lin, over);
                    ctx.PopAxisAlignedClip();
                }
                ctx.PushLayer(&layer(1.0, Some(self.r.mask.cast::<ID2D1Brush>()?)), None);
                ctx.DrawImage(&self.r.blur_in.GetOutput()?, None, None, lin, over);
                ctx.PopLayer();
                ctx.EndDraw(None, None)?;
            }

            let sfc: IDXGISurface = self.r.swap.GetBuffer(0)?;
            let mut tp = bitmap_props(true);
            tp.bitmapOptions = D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let target = ctx.CreateBitmapFromDxgiSurface(&sfc, Some(&tp))?;
            ctx.SetTarget(&target);
            ctx.BeginDraw();
            ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            if glass_on {
                ctx.DrawImage(&self.r.glass_done, None, None, lin, over);
            }
            let off = Vector2 { X: 0.0, Y: st.shadow_offset_y };
            // Opacity is applied here (not in the brushes) so outline and fill fade together.
            ctx.PushLayer(&layer(st.inactive_opacity, None), None);
            ctx.DrawImage(&self.r.shadow_inact.GetOutput()?, Some(&off), None, lin, over);
            ctx.DrawImage(&self.r.blur_inact.GetOutput()?, None, None, lin, over);
            ctx.PopLayer();
            ctx.PushLayer(&layer(st.active_opacity, None), None);
            ctx.DrawImage(&self.r.shadow_act.GetOutput()?, Some(&off), None, lin, over);
            ctx.DrawImage(&self.r.unsung, None, None, lin, over);
            if st.glow_opacity > 0.0 {
                ctx.DrawImage(&self.r.glow.GetOutput()?, None, None, lin, over);
            }
            ctx.DrawImage(&self.r.act, None, None, lin, over);
            ctx.PopLayer();
            ctx.EndDraw(None, None)?;
            ctx.SetTarget(None);
            drop(target);
            self.r.swap.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyrics_core::Align;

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
        let s = crate::lrc::Syl { start_ms: 1000, end_ms: 2000, text: "a".into() };
        assert_eq!(sung_fraction(&s, 999), 0.0);
        assert_eq!(sung_fraction(&s, 1500), 0.5);
        assert_eq!(sung_fraction(&s, 2000), 1.0);
        let z = crate::lrc::Syl { start_ms: 1000, end_ms: 1000, text: "a".into() };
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
}
