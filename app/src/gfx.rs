//! Direct2D / DirectComposition overlay renderer. Everything visual comes from `lyrics_core::Settings`.
use lyrics_core::{Settings, rgb};
use std::mem::ManuallyDrop;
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

const OTHER: u8 = 0;
const ACTIVE: u8 = 1;
const CREDIT: u8 = 2;
/// Must match the room `Settings::window_rect` reserves for the credit line.
const CREDIT_SIZE: f32 = 12.0;
const CREDIT_GAP: f32 = 6.0;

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

/// Resources that depend on the overlay size; rebuilt when the size changes.
struct Res {
    swap: IDXGISwapChain1,
    glass: ID2D1Bitmap1,
    act: ID2D1Bitmap1,
    inact: ID2D1Bitmap1,
    blur_in: ID2D1Effect,
    blur_out: ID2D1Effect,
    blur_inact: ID2D1Effect,
    shadow_inact: ID2D1Effect,
    shadow_act: ID2D1Effect,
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
    r: Res,
    s: Settings,
    w: u32,
    h: u32,
    have_glass: bool,
    text_dirty: bool,
    /// Visible lines, top to bottom; `true` marks the active line.
    lines: Vec<(String, bool)>,
    /// Attribution drawn small under the lyrics.
    credit: Option<String>,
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
            self.ctx.SetTransform(&Matrix3x2::translation(x, y));
            self.ctx.DrawGeometry(&geo, &self.brush, self.width, &self.style);
            self.ctx.SetTransform(&Matrix3x2::identity());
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
            let r = Self::build_res(&dev, &factory, &ctx, &visual, &dcomp, w, h)?;
            let mut g = Gfx {
                dev, dxgi, factory, ctx, d2d, _dcomp: dcomp, _dtarget: dtarget, visual, dw, stroke, fill, line, fmt_big, fmt_small,
                fmt_credit, r, s: s.clone(), w, h, have_glass: false, text_dirty: true, lines: Vec::new(), credit: None,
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
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(fmt)
        }
    }

    unsafe fn credit_format(dw: &IDWriteFactory, s: &Settings) -> Result<IDWriteTextFormat> {
        unsafe {
            let family: Vec<u16> = s.font.family.encode_utf16().chain(std::iter::once(0)).collect();
            let fmt = dw.CreateTextFormat(PCWSTR(family.as_ptr()), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, CREDIT_SIZE, w!("en-us"))?;
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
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
            let act = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let inact = ctx.CreateBitmap(size, None, 0, &bitmap_props(true))?;
            let blur_in = effect(ctx, &CLSID_D2D1GaussianBlur, &glass)?;
            let blur_out = effect(ctx, &CLSID_D2D1GaussianBlur, &glass)?;
            for b in [&blur_in, &blur_out] {
                b.SetValue(2, D2D1_PROPERTY_TYPE_UNKNOWN, &1u32.to_le_bytes())?; // border mode: hard
            }
            let blur_inact = effect(ctx, &CLSID_D2D1GaussianBlur, &inact)?;
            let shadow_inact = ctx.CreateEffect(&CLSID_D2D1Shadow)?;
            shadow_inact.SetInput(0, &blur_inact.GetOutput()?, true);
            let shadow_act = effect(ctx, &CLSID_D2D1Shadow, &act)?;
            let mask = Self::make_mask(ctx, w, h, 0.65)?;
            Ok(Res { swap, glass, act, inact, blur_in, blur_out, blur_inact, shadow_inact, shadow_act, mask })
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
            self.r.mask = Self::make_mask(&self.ctx, self.w, self.h, s.blur.glass_feather)?;
            self.fmt_big = Self::format(&self.dw, &self.s, true)?;
            self.fmt_small = Self::format(&self.dw, &self.s, false)?;
            self.fmt_credit = Self::credit_format(&self.dw, &self.s)?;
            self.text_dirty = true;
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

    pub fn set_lines(&mut self, lines: Vec<(String, bool)>) {
        self.lines = lines;
        self.text_dirty = true;
    }

    pub fn set_credit(&mut self, credit: Option<String>) {
        self.credit = credit;
        self.text_dirty = true;
    }

    pub fn set_glass(&mut self, bgra: &[u8]) {
        if bgra.len() == (self.w * self.h * 4) as usize {
            unsafe {
                let _ = self.r.glass.CopyFromMemory(None, bgra.as_ptr() as _, self.w * 4);
            }
            self.have_glass = true;
        }
    }

    pub fn clear_glass(&mut self) {
        self.have_glass = false;
    }

    unsafe fn draw_layout(&self, layout: &IDWriteTextLayout, y: f32, outline: f32, fill: D2D1_COLOR_F, line: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            if outline > 0.0 {
                self.line.SetColor(&line);
                let r: IDWriteTextRenderer = OutlineRenderer {
                    ctx: self.ctx.clone(),
                    d2d: self.d2d.clone(),
                    brush: self.line.clone(),
                    style: self.stroke.clone(),
                    width: outline * 2.0, // stroke is centred on the edge; the fill covers the inner half
                }
                .into();
                layout.Draw(None, &r, 0.0, y)?;
            }
            self.fill.SetColor(&fill);
            self.ctx.DrawTextLayout(Vector2 { X: 0.0, Y: y }, layout, &self.fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
        Ok(())
    }

    pub unsafe fn render(&mut self) -> Result<()> {
        unsafe {
            let ctx = self.ctx.clone();
            let (w, h) = (self.w as f32, self.h as f32);
            let st = self.s.style.clone();
            if self.text_dirty {
                self.text_dirty = false;
                // Lay out every visible line (shrinking long ones to fit) and stack them centred vertically.
                let gap = 4.0;
                let avail = (w - 24.0).max(50.0);
                let mut items = Vec::new();
                let credit = self.credit.iter().map(|c| (c.clone(), CREDIT));
                for (text, kind) in self.lines.iter().map(|(t, a)| (t.clone(), if *a { ACTIVE } else { OTHER })).chain(credit) {
                    let fmt = match kind { ACTIVE => &self.fmt_big, CREDIT => &self.fmt_credit, _ => &self.fmt_small };
                    let utf16: Vec<u16> = text.encode_utf16().collect();
                    let layout = self.dw.CreateTextLayout(&utf16, fmt, w, h)?;
                    let mut m = DWRITE_TEXT_METRICS::default();
                    layout.GetMetrics(&mut m)?;
                    if m.width > avail {
                        let base = match kind { ACTIVE => self.s.font.active_size, CREDIT => CREDIT_SIZE, _ => self.s.font.inactive_size };
                        layout.SetFontSize((base * avail / m.width).max(base * 0.5), DWRITE_TEXT_RANGE { startPosition: 0, length: utf16.len() as u32 })?;
                        layout.GetMetrics(&mut m)?;
                    }
                    // The credit sits a little apart from the lyrics.
                    items.push((layout, kind, m.height + if kind == CREDIT { CREDIT_GAP } else { 0.0 }));
                }
                let total: f32 = items.iter().map(|i| i.2).sum::<f32>() + gap * items.len().saturating_sub(1) as f32;
                let mut y = (h - total) / 2.0;
                let mut placed = Vec::new();
                for (layout, kind, lh) in items {
                    placed.push((layout, kind, y + if kind == CREDIT { CREDIT_GAP } else { 0.0 }));
                    y += lh + gap;
                }
                let passes = [
                    (&self.r.inact, false, st.outline_inactive, hex_color(&st.inactive_color, 1.0)),
                    (&self.r.act, true, st.outline_active, hex_color(&st.active_color, 1.0)),
                ];
                for (target, act_pass, outline, fill) in passes {
                    ctx.SetTarget(target);
                    ctx.BeginDraw();
                    ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
                    for (layout, kind, y) in &placed {
                        // The credit is drawn in the active pass so the line blur never makes it unreadable.
                        let (outline, fill) = match *kind {
                            ACTIVE if act_pass => (outline, fill),
                            OTHER if !act_pass => (outline, fill),
                            CREDIT if act_pass => (st.outline_inactive.min(1.0), hex_color(&st.inactive_color, 0.75)),
                            _ => continue,
                        };
                        self.draw_layout(layout, *y, outline, fill, hex_color(&st.outline_color, 0.9))?;
                    }
                    ctx.EndDraw(None, None)?;
                }
            }

            let sfc: IDXGISurface = self.r.swap.GetBuffer(0)?;
            let mut tp = bitmap_props(true);
            tp.bitmapOptions = D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let target = ctx.CreateBitmapFromDxgiSurface(&sfc, Some(&tp))?;
            ctx.SetTarget(&target);
            ctx.BeginDraw();
            ctx.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            let lin = D2D1_INTERPOLATION_MODE_LINEAR;
            let over = D2D1_COMPOSITE_MODE_SOURCE_OVER;
            let layer = |opacity: f32, brush: Option<ID2D1Brush>| D2D1_LAYER_PARAMETERS1 {
                contentBounds: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h },
                geometricMask: ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity,
                opacityBrush: ManuallyDrop::new(brush),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            let glass_on = self.s.blur.glass_enabled && !self.s.allow_capture;
            if self.have_glass && glass_on {
                if self.s.blur.glass_outside > 0.0 {
                    ctx.DrawImage(&self.r.blur_out.GetOutput()?, None, None, lin, over);
                }
                ctx.PushLayer(&layer(1.0, Some(self.r.mask.cast::<ID2D1Brush>()?)), None);
                ctx.DrawImage(&self.r.blur_in.GetOutput()?, None, None, lin, over);
                ctx.PopLayer();
            }
            let off = Vector2 { X: 0.0, Y: st.shadow_offset_y };
            // Opacity is applied here (not in the brushes) so outline and fill fade together.
            ctx.PushLayer(&layer(st.inactive_opacity, None), None);
            ctx.DrawImage(&self.r.shadow_inact.GetOutput()?, Some(&off), None, lin, over);
            ctx.DrawImage(&self.r.blur_inact.GetOutput()?, None, None, lin, over);
            ctx.PopLayer();
            ctx.PushLayer(&layer(st.active_opacity, None), None);
            ctx.DrawImage(&self.r.shadow_act.GetOutput()?, Some(&off), None, lin, over);
            ctx.DrawImage(&self.r.act, None, None, lin, over);
            ctx.PopLayer();
            ctx.EndDraw(None, None)?;
            ctx.SetTarget(None);
            drop(target);
            self.r.swap.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
}
