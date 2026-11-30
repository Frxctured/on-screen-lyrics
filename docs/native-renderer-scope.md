# Native overlay renderer: scope

Status: scoping only, nothing built. Follows the Phase 1 spike in `spike/`.

## Why
The webview spike proved the glass blur works (WGC capture, self-excluded, ~25 fps) but costs ~45% of one core and ~337 MB private RAM while running. Custom CSS is dropped from the product, so the web engine is no longer required for the overlay. Goal: overlay cost small enough for an always-running tray app.

Measured baseline (spike, release): CPU 13% Rust capture+downsample+IPC, 14% renderer, 9.5% GPU process, 10% WebView2 browser process. RAM ~60 MB Rust + ~277 MB WebView2.

## Proposed architecture
- **Rust process, Windows only.** Crate `windows` 0.62 (already in the spike) with Direct2D, DirectWrite, Direct3D11, DXGI, DirectComposition features. Bindings exist for all of them.
- **Overlay window:** borderless, topmost, click-through, no taskbar entry. Presented through a DXGI flip-model swap chain with premultiplied alpha attached to a DirectComposition visual, so per-pixel transparency costs no CPU copy.
- **Text:** DirectWrite for layout. It brings system font enumeration, loading a custom font file, and font fallback (needed for Japanese/Korean/Cyrillic lyrics) for free.
- **Effects:** Direct2D effects on the GPU: Gaussian blur (per-line blur, shadow), glyph-run geometry stroked for outlines, opacity per line.
- **Glass blur:** `windows-capture` exposes the captured frame as an `ID3D11Texture2D` (`Frame::as_raw_texture`). It stays on the GPU: copy to a texture on our own device, wrap as a D2D bitmap, blur it twice (inside and outside intensity), blend with a gradient opacity mask. This removes the CPU downsample and the IPC that cost 13% in the spike.
- **Render loop:** on demand only. Redraw when a lyric line changes, during a transition animation, when a capture frame arrives (glass on), or when settings change. Idle with no song = no frames, no capture.
- **Settings window:** keep Tauri, but the app starts with zero windows and creates the settings webview only when opened and destroys it on close. WebView2 memory exists only while settings are open. Tray stays native.
- **Live preview (the "preview equals runtime" requirement):** the preview is the real overlay. While settings are open, the overlay shows sample lyrics at its real position over the real desktop and updates live as settings change over IPC. Nothing is re-implemented in the web UI. Trade-off: the preview appears on screen at the overlay position, not inside the settings window.

## Alternatives considered
- **wgpu + glyphon/cosmic-text:** portable, but outline, shadow and blur would be custom shaders. More work than Direct2D, no gain on a Windows-only app.
- **Skia (skia-safe):** excellent text effects, but large binary and slow builds. No gain over Direct2D here.
- **Keep the webview and tune it:** cheaper to do, but a ~100–150 MB renderer floor remains.

## Spike 2 (first deliverable, throwaway)
Build a native overlay with hardcoded lines and the full effect stack. Pass criteria, all measured in a release build:
1. Click-through transparent window with 3 lyric lines, outline, shadow, active/inactive sizes and opacity, per-line blur.
2. Glass blur from the GPU capture texture, inside/outside intensity with a gradient fade, no visible edge when outside = 0, no capture border, no self-capture feedback.
3. Japanese, Korean and emoji lines render with fallback fonts.
4. Idle (no song): RAM under ~40 MB, CPU ~0%. Playing with glass on: CPU under ~10% of one core. These targets are my estimates, not measured. If missed, report the real numbers.
5. Tray with Quit, and settings-open/close not leaking memory.

## Risks
- Direct2D plus DirectComposition setup is verbose COM code with `unsafe`. Expect the biggest cost here; Rust errors are descriptive but the Windows API failure modes are not.
- Text outline via glyph-run geometry may look worse than CSS `-webkit-text-stroke` at small sizes. Mitigate with stroke-behind-fill.
- Capture texture comes from `windows-capture`'s own D3D11 device. Sharing it with our D2D device needs a shared texture or a copy. Small cost, but a detail to verify.
- Animations (line scroll, fades) must be hand-written tweens. No CSS transitions.
- More code to maintain than the webview approach. Estimated renderer size 1.5k–2.5k lines of Rust (rough guess).

## Effect on the main plan
Phases 1 (spike) becomes spike 2 (native). Phase 3 (settings and wizard) keeps a web UI, but its preview becomes the live native overlay. Everything else (SMTC, Spotify PKCE, LRCLIB, settings schema) is unchanged. Settings are exposed as a Rust struct with serde, so the schema no longer needs CSS variables.

## Decision (made)
Live preview is the real on-screen overlay (WYSIWYG), not an embedded preview.

## Spike 2 results (`spike2/`, release build, measured)
Built: Win32 window + DirectComposition + Direct2D + DirectWrite, tray with Quit, WGC capture, GPU Gaussian blur with radial opacity mask, per-line blur, shadow effect, 16-tap offset outline, Japanese/Korean/colour-emoji fallback confirmed in a screenshot.

| Case | CPU (one core) | RAM private / working set |
|---|---|---|
| Overlay, glass off | 0.5% | 118 MB / 61 MB |
| Glass on, 15 fps, text re-rendered every frame | 23.6% | ~103 / 80 MB |
| Glass on, 15 fps, text layers cached | 7.5% | ~100 / 80 MB |
| Glass on, 30 fps, text layers cached | 12.9% | ~100 / 85 MB |

Webview spike for comparison: ~45% CPU, ~337 MB private.

Not met: idle RAM target of ~40 MB (actual ~60 MB working set with glass off). Met: CPU under 10% at 15 fps.
Deviations from the scope: capture frames are read back through the CPU (`buffer_crop`) instead of the zero-copy GPU texture. Capture alone costs ~4.5% at 15 fps, so the zero-copy path is an optimisation, not a blocker. Outline uses offset stamping, not glyph-geometry stroke. No line-change animation yet. Verified by the user: mouse click-through works; the blur lags very slightly behind a fast-moving bright window (accepted). Not verified: no capture border and no self-capture feedback with the overlay excluded (screenshots can't show an excluded window).

Follow-ups done after review: the outline is now a true glyph-geometry stroke (custom `IDWriteTextRenderer`) that skips colour-font glyphs, so emoji get no border; inactive-line opacity is applied at composite time so outline and fill fade together. Required setting added to the plan: **"Allow being captured"** (default off) with an explanation in the UI, because the overlay uses `WDA_EXCLUDEFROMCAPTURE` so it neither shows in screenshots/recordings/screen shares nor blurs itself. Open design point: when the user turns it on, the glass blur needs another way to avoid capturing the overlay's own pixels.
