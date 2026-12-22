//! Shared software-rendering primitives for native layered windows.
//!
//! All drawing happens in a premultiplied RGBA float buffer. Text and icon
//! glyphs are shaped by DirectWrite and rasterized the way Chromium does on
//! Windows (ClearType 3x1 averaged to an A8 mask, then Skia's mask-gamma LUT
//! applied per text color); the buffer is converted to premultiplied BGRA and
//! pushed to a layered window with `UpdateLayeredWindow`.

#![allow(dead_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows::core::{implement, IUnknownImpl, Interface, PCWSTR};
use windows::Win32::Foundation::BOOL as WinBool;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFactory2, IDWriteFont, IDWriteFontCollection,
    IDWriteFontFace, IDWriteFontFamily, IDWritePixelSnapping_Impl, IDWriteTextFormat,
    IDWriteTextRenderer, IDWriteTextRenderer_Impl, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_GLYPH_OFFSET,
    DWRITE_GLYPH_RUN, DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_GRID_FIT_MODE_ENABLED, DWRITE_MATRIX,
    DWRITE_MEASURING_MODE, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_RENDERING_MODE_NATURAL, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE, DWRITE_TEXTURE_CLEARTYPE_3x1,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};

pub type Hdc = isize;

const WS_EX_LAYERED: u32 = 0x0008_0000;
const ULW_ALPHA: u32 = 0x02;
const AC_SRC_OVER: u8 = 0;
const AC_SRC_ALPHA: u8 = 1;
const DIB_RGB_COLORS: u32 = 0;
const BI_RGB: u32 = 0;
const LOGPIXELSX: i32 = 88;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[link(name = "user32")]
extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    fn UpdateLayeredWindow(
        hwnd: isize,
        hdc_dst: isize,
        ppt_dst: *const isize,
        psize: *const Size,
        hdc_src: isize,
        ppt_src: *const isize,
        cr_key: u32,
        pblend: *const BlendFunction,
        flags: u32,
    ) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        pbmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn DeleteObject(obj: isize) -> i32;
    fn GetDeviceCaps(hdc: isize, index: i32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Logical-to-physical scale factor of the primary display (1.0 at 96 DPI).
pub fn dpi_scale() -> f64 {
    unsafe {
        let dc = GetDC(0);
        let dpi = GetDeviceCaps(dc, LOGPIXELSX);
        ReleaseDC(0, dc);
        if dpi > 0 {
            dpi as f64 / 96.0
        } else {
            1.0
        }
    }
}

struct DWriteCtx {
    factory: IDWriteFactory,
    factory2: Option<IDWriteFactory2>,
}

fn dwrite() -> Option<&'static DWriteCtx> {
    static CTX: OnceLock<Option<DWriteCtx>> = OnceLock::new();
    CTX.get_or_init(|| unsafe {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let factory2 = factory.cast::<IDWriteFactory2>().ok();
        Some(DWriteCtx { factory, factory2 })
    })
    .as_ref()
}

struct FontData {
    format: IDWriteTextFormat,
    px: f32,
    line_h: f32,
    ascent: f32,
    descent: f32,
}

/// Creates a DirectWrite-backed font handle: `px` is the em size in physical
/// pixels, `weight` is a GDI-style weight (400 normal, 600 semibold, ...).
pub fn create_font(px: f32, weight: i32, face: &str) -> isize {
    let px = px.max(1.0);
    let Some(dw) = dwrite() else {
        return 0;
    };
    match unsafe { build_font(dw, px, weight, face) } {
        Some(f) => Box::into_raw(Box::new(f)) as isize,
        None => 0,
    }
}

unsafe fn build_font(dw: &DWriteCtx, px: f32, weight: i32, face: &str) -> Option<FontData> {
    let w = DWRITE_FONT_WEIGHT(weight.clamp(1, 999));
    let family_w = wide(face);
    let locale_w = wide("en-us");
    let format = dw
        .factory
        .CreateTextFormat(
            PCWSTR(family_w.as_ptr()),
            None,
            w,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            px,
            PCWSTR(locale_w.as_ptr()),
        )
        .ok()?;
    let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
    let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);

    let mut metrics = DWRITE_FONT_METRICS::default();
    let mut got = false;
    let mut coll: Option<IDWriteFontCollection> = None;
    if dw.factory.GetSystemFontCollection(&mut coll, false).is_ok() {
        if let Some(coll) = coll {
            let mut index = 0u32;
            let mut exists = WinBool(0);
            if coll
                .FindFamilyName(PCWSTR(family_w.as_ptr()), &mut index, &mut exists)
                .is_ok()
                && exists.as_bool()
            {
                if let Ok(family) = coll.GetFontFamily(index) {
                    let family: IDWriteFontFamily = family;
                    if let Ok(font) = family.GetFirstMatchingFont(
                        w,
                        DWRITE_FONT_STRETCH_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                    ) {
                        let font: IDWriteFont = font;
                        font.GetMetrics(&mut metrics);
                        got = true;
                    }
                }
            }
        }
    }
    let (ascent, descent, line_h) = if got && metrics.designUnitsPerEm > 0 {
        let k = px / metrics.designUnitsPerEm as f32;
        let a = metrics.ascent as f32 * k;
        let d = metrics.descent as f32 * k;
        let g = (metrics.lineGap as f32 * k).max(0.0);
        (a, d, a + d + g)
    } else {
        (px * 0.8, px * 0.2, px * 1.33)
    };
    Some(FontData {
        format,
        px,
        line_h,
        ascent,
        descent,
    })
}

pub fn delete_font(font: isize) {
    if font != 0 {
        unsafe {
            drop(Box::from_raw(font as *mut FontData));
        }
    }
}

/// One shaped glyph run as reported by the DirectWrite text layout.
#[derive(Clone)]
struct RunData {
    face: IDWriteFontFace,
    em_size: f32,
    glyphs: Vec<u16>,
    advances: Vec<f32>,
    offsets: Vec<DWRITE_GLYPH_OFFSET>,
    sideways: bool,
    bidi_level: u32,
    baseline_x: f32,
    baseline_y: f32,
}

#[implement(IDWriteTextRenderer)]
struct RunCollector {
    runs: std::sync::Arc<Mutex<Vec<RunData>>>,
}

impl IDWritePixelSnapping_Impl for RunCollector_Impl {
    fn IsPixelSnappingDisabled(&self, _ctx: *const c_void) -> windows::core::Result<WinBool> {
        Ok(WinBool(0))
    }
    fn GetCurrentTransform(
        &self,
        _ctx: *const c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> windows::core::Result<()> {
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }
    fn GetPixelsPerDip(&self, _ctx: *const c_void) -> windows::core::Result<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for RunCollector_Impl {
    fn DrawGlyphRun(
        &self,
        _ctx: *const c_void,
        baselineoriginx: f32,
        baselineoriginy: f32,
        _measuringmode: DWRITE_MEASURING_MODE,
        glyphrun: *const DWRITE_GLYPH_RUN,
        _desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _effect: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        let this = self.get_impl();
        unsafe {
            if glyphrun.is_null() {
                return Ok(());
            }
            let gr = &*glyphrun;
            let n = gr.glyphCount as usize;
            let slot: &Option<IDWriteFontFace> = &gr.fontFace;
            let Some(face) = slot.as_ref().cloned() else {
                return Ok(());
            };
            let glyphs = if n > 0 && !gr.glyphIndices.is_null() {
                std::slice::from_raw_parts(gr.glyphIndices, n).to_vec()
            } else {
                Vec::new()
            };
            let advances = if n > 0 && !gr.glyphAdvances.is_null() {
                std::slice::from_raw_parts(gr.glyphAdvances, n).to_vec()
            } else {
                vec![0.0; n]
            };
            let offsets = if n > 0 && !gr.glyphOffsets.is_null() {
                std::slice::from_raw_parts(gr.glyphOffsets, n).to_vec()
            } else {
                vec![DWRITE_GLYPH_OFFSET::default(); n]
            };
            if let Ok(mut guard) = this.runs.lock() {
                guard.push(RunData {
                    face,
                    em_size: gr.fontEmSize,
                    glyphs,
                    advances,
                    offsets,
                    sideways: gr.isSideways.as_bool(),
                    bidi_level: gr.bidiLevel,
                    baseline_x: baselineoriginx,
                    baseline_y: baselineoriginy,
                });
            }
        }
        Ok(())
    }
    fn DrawUnderline(
        &self,
        _ctx: *const c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _underline: *const windows::Win32::Graphics::DirectWrite::DWRITE_UNDERLINE,
        _effect: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn DrawStrikethrough(
        &self,
        _ctx: *const c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _strikethrough: *const windows::Win32::Graphics::DirectWrite::DWRITE_STRIKETHROUGH,
        _effect: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn DrawInlineObject(
        &self,
        _ctx: *const c_void,
        _originx: f32,
        _originy: f32,
        _inlineobject: Option<&windows::Win32::Graphics::DirectWrite::IDWriteInlineObject>,
        _issideways: WinBool,
        _isrighttoleft: WinBool,
        _effect: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Shapes a single line of text. Returns the glyph runs and the total advance
/// width; `spacing` is added between adjacent glyphs (CSS letter-spacing).
unsafe fn shape_runs(font: &FontData, text: &str, spacing: f32) -> Option<(Vec<RunData>, f32)> {
    let dw = dwrite()?;
    if text.is_empty() {
        return Some((Vec::new(), 0.0));
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let layout = dw
        .factory
        .CreateTextLayout(&utf16, &font.format, 1.0e6, 1.0e5)
        .ok()?;
    let runs = std::sync::Arc::new(Mutex::new(Vec::<RunData>::new()));
    let renderer: IDWriteTextRenderer = RunCollector { runs: runs.clone() }.into();
    layout.Draw(None, &renderer, 0.0, 0.0).ok()?;
    let mut runs: Vec<RunData> = runs.lock().ok()?.clone();
    drop(renderer);
    if spacing != 0.0 {
        let total: usize = runs.iter().map(|r| r.advances.len()).sum();
        let mut seen = 0usize;
        for r in runs.iter_mut() {
            for a in r.advances.iter_mut() {
                seen += 1;
                if seen < total {
                    *a += spacing;
                }
            }
        }
    }
    let advance = runs
        .iter()
        .map(|r| r.baseline_x + r.advances.iter().sum::<f32>())
        .fold(0.0f32, f32::max);
    Some((runs, advance))
}

/// Rasterizes shaped runs into a raw coverage mask the way Chromium does on
/// Windows: DirectWrite ClearType (3x1 subpixel) rendering averaged to
/// grayscale, matching Skia's `SkScalerContext_DW::RGBToA8` before preblend.
/// The gamma/contrast LUT is applied later, per text color, in `blend_mask`.
unsafe fn rasterize_runs(runs: &[RunData], off_x: f32, off_y: f32, w: i32, h: i32, data: &mut [f32]) {
    let Some(dw) = dwrite() else {
        return;
    };
    if w <= 0 || h <= 0 {
        return;
    }
    for r in runs {
        let n = r.glyphs.len();
        if n == 0 {
            continue;
        }
        let gr = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(r.face.clone())),
            fontEmSize: r.em_size,
            glyphCount: n as u32,
            glyphIndices: r.glyphs.as_ptr(),
            glyphAdvances: r.advances.as_ptr(),
            glyphOffsets: r.offsets.as_ptr(),
            isSideways: WinBool(if r.sideways { 1 } else { 0 }),
            bidiLevel: r.bidi_level,
        };
        let bx = r.baseline_x + off_x;
        let by = r.baseline_y + off_y;
        // Skia's SkScalerContext_DW picks hinted (non-symmetric) rendering for
        // small text and symmetric smoothing above the gasp threshold (20ppem
        // for Segoe UI), always with grid fitting and natural measuring.
        let rmode = if r.em_size <= 20.0 {
            DWRITE_RENDERING_MODE_NATURAL
        } else {
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC
        };
        let analysis = if let Some(f2) = &dw.factory2 {
            f2.CreateGlyphRunAnalysis(
                &gr,
                None,
                rmode,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_ENABLED,
                DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE,
                bx,
                by,
            )
            .ok()
        } else {
            dw.factory
                .CreateGlyphRunAnalysis(
                    &gr,
                    1.0,
                    None,
                    rmode,
                    DWRITE_MEASURING_MODE_NATURAL,
                    bx,
                    by,
                )
                .ok()
        };
        let Some(analysis) = analysis else {
            continue;
        };
        let Ok(bounds) = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_CLEARTYPE_3x1) else {
            continue;
        };
        let bw = bounds.right - bounds.left;
        let bh = bounds.bottom - bounds.top;
        if bw <= 0 || bh <= 0 {
            continue;
        }
        let mut buf = vec![0u8; (bw as usize) * (bh as usize) * 3];
        if analysis
            .CreateAlphaTexture(DWRITE_TEXTURE_CLEARTYPE_3x1, &bounds, &mut buf)
            .is_err()
        {
            continue;
        }
        // DWrite returns texture bounds relative to the layout box origin,
        // with the baseline origin (bx, by) already included.
        let base_x = bounds.left;
        let base_y = bounds.top;
        for yy in 0..bh {
            let my = base_y + yy;
            if my < 0 || my >= h {
                continue;
            }
            for xx in 0..bw {
                let mx = base_x + xx;
                if mx < 0 || mx >= w {
                    continue;
                }
                let o = ((yy * bw + xx) * 3) as usize;
                let a = (buf[o] as u32 + buf[o + 1] as u32 + buf[o + 2] as u32) / 3;
                if a > 0 {
                    let cell = &mut data[(my as usize) * (w as usize) + mx as usize];
                    *cell = (*cell + a as f32 / 255.0).min(1.0);
                }
            }
        }
    }
}

/// Skia mask-gamma correcting LUT (sRGB device transfer, `SK_GAMMA_CONTRAST`
/// 0.5) for the 3-bit luminance table indexed by the green channel, as used by
/// Chromium for A8 text masks (`SkTMaskGamma<3, 3, 2>` / `fPreBlend.fG`).
fn mask_lut_for(color: [f32; 3]) -> &'static [f32; 256] {
    static LUTS: OnceLock<[[f32; 256]; 8]> = OnceLock::new();
    let luts = LUTS.get_or_init(|| {
        let mut all = [[0f32; 256]; 8];
        for (i, table) in all.iter_mut().enumerate() {
            let lum = ((i << 5) | (i << 2) | (i >> 1)) as f64;
            let src = lum / 255.0;
            let lin_src = srgb_to_linear(src);
            let dst = 1.0 - src;
            let lin_dst = srgb_to_linear(dst);
            let adjusted = 0.5 * lin_dst;
            let near = (src - dst).abs() < 1.0 / 256.0;
            for (k, slot) in table.iter_mut().enumerate() {
                let raw = k as f64 / 255.0;
                let srca = raw + (1.0 - raw) * adjusted * raw;
                let v = if near {
                    srca
                } else {
                    let lin_out = lin_src * srca + (1.0 - srca) * lin_dst;
                    let out = linear_to_srgb(lin_out);
                    (out - dst) / (src - dst)
                };
                *slot = ((v * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8) as f32 / 255.0;
            }
        }
        all
    });
    let g = (color[1].clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
    &luts[(g >> 5).min(7)]
}

#[inline]
fn srgb_to_linear(x: f64) -> f64 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(x: f64) -> f64 {
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

/// Coverage mask for a single-line text run.
pub struct TextMask {
    pub w: i32,
    pub h: i32,
    pub data: Vec<f32>,
    pub pad: i32,
}

/// A premultiplied RGBA float canvas backed by a 32-bit top-down DIB.
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<f32>,
    mem_dc: Hdc,
    dib: isize,
    old_bmp: isize,
    bits: *mut u8,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Option<Self> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(0);
            if dc == 0 {
                return None;
            }
            let bmi = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: w,
                    height: -h,
                    planes: 1,
                    bit_count: 32,
                    compression: BI_RGB,
                    size_image: 0,
                    x_pels: 0,
                    y_pels: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let dib = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0);
            if dib == 0 || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, dib);
            Some(Self {
                w,
                h,
                px: vec![0.0; (w as usize) * (h as usize) * 4],
                mem_dc: dc,
                dib,
                old_bmp,
                bits: bits as *mut u8,
            })
        }
    }

    pub fn clear(&mut self) {
        self.px.fill(0.0);
    }

    #[inline]
    fn blend_idx(&mut self, idx: usize, rgb: [f32; 3], a: f32) {
        if a <= 0.0 {
            return;
        }
        let k = 1.0 - a;
        let p = &mut self.px[idx * 4..idx * 4 + 4];
        p[0] = rgb[0] * a + p[0] * k;
        p[1] = rgb[1] * a + p[1] * k;
        p[2] = rgb[2] * a + p[2] * k;
        p[3] = a + p[3] * k;
    }

    /// Fill an anti-aliased rounded rectangle. `color` is straight RGBA in 0..1.
    pub fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: [f32; 4]) {
        if w <= 0.0 || h <= 0.0 || color[3] <= 0.0 {
            return;
        }
        let x0 = ((x - 1.0).floor() as i32).max(0);
        let y0 = ((y - 1.0).floor() as i32).max(0);
        let x1 = ((x + w + 1.0).ceil() as i32).min(self.w);
        let y1 = ((y + h + 1.0).ceil() as i32).min(self.h);
        let hx = w * 0.5;
        let hy = h * 0.5;
        let rr = r.clamp(0.0, hx.min(hy));
        let cx = x + hx;
        let cy = y + hy;
        for iy in y0..y1 {
            let py = iy as f32 + 0.5;
            let qy = (py - cy).abs() - (hy - rr);
            for ix in x0..x1 {
                let px = ix as f32 + 0.5;
                let qx = (px - cx).abs() - (hx - rr);
                let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
                let sd = outside + qx.max(qy).min(0.0) - rr;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = color[3] * cov;
                    self.blend_idx((iy as usize) * (self.w as usize) + ix as usize, [color[0], color[1], color[2]], a);
                }
            }
        }
    }

    /// Horizontal two-stop gradient rounded rectangle (straight RGB stops).
    pub fn fill_round_rect_gradient_h(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        left: [f32; 3],
        right: [f32; 3],
        alpha: f32,
    ) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let x0 = ((x - 1.0).floor() as i32).max(0);
        let y0 = ((y - 1.0).floor() as i32).max(0);
        let x1 = ((x + w + 1.0).ceil() as i32).min(self.w);
        let y1 = ((y + h + 1.0).ceil() as i32).min(self.h);
        let hx = w * 0.5;
        let hy = h * 0.5;
        let rr = r.clamp(0.0, hx.min(hy));
        let cx = x + hx;
        let cy = y + hy;
        for iy in y0..y1 {
            let py = iy as f32 + 0.5;
            let qy = (py - cy).abs() - (hy - rr);
            for ix in x0..x1 {
                let px = ix as f32 + 0.5;
                let qx = (px - cx).abs() - (hx - rr);
                let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
                let sd = outside + qx.max(qy).min(0.0) - rr;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let t = ((px - x) / w).clamp(0.0, 1.0);
                    let rgb = [
                        left[0] + (right[0] - left[0]) * t,
                        left[1] + (right[1] - left[1]) * t,
                        left[2] + (right[2] - left[2]) * t,
                    ];
                    let a = alpha * cov;
                    self.blend_idx((iy as usize) * (self.w as usize) + ix as usize, rgb, a);
                }
            }
        }
    }

    /// Stroke a rounded rectangle with the border lying inside the box.
    pub fn stroke_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, thickness: f32, color: [f32; 4]) {
        if w <= 0.0 || h <= 0.0 || thickness <= 0.0 || color[3] <= 0.0 {
            return;
        }
        let x0 = ((x - 1.0).floor() as i32).max(0);
        let y0 = ((y - 1.0).floor() as i32).max(0);
        let x1 = ((x + w + 1.0).ceil() as i32).min(self.w);
        let y1 = ((y + h + 1.0).ceil() as i32).min(self.h);
        let hx = w * 0.5;
        let hy = h * 0.5;
        let rr = r.clamp(0.0, hx.min(hy));
        let cx = x + hx;
        let cy = y + hy;
        for iy in y0..y1 {
            let py = iy as f32 + 0.5;
            let qy = (py - cy).abs() - (hy - rr);
            for ix in x0..x1 {
                let px = ix as f32 + 0.5;
                let qx = (px - cx).abs() - (hx - rr);
                let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
                let sd = outside + qx.max(qy).min(0.0) - rr;
                let outer = (0.5 - sd).clamp(0.0, 1.0);
                let inner = (0.5 - (sd + thickness)).clamp(0.0, 1.0);
                let cov = outer - inner;
                if cov > 0.0 {
                    let a = color[3] * cov;
                    self.blend_idx((iy as usize) * (self.w as usize) + ix as usize, [color[0], color[1], color[2]], a);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: [f32; 4]) {
        self.fill_round_rect(cx - r, cy - r, r * 2.0, r * 2.0, r, color);
    }

    /// Ring arc for spinners. Angles in radians, 0 = +X, clockwise on screen.
    pub fn stroke_arc(&mut self, cx: f32, cy: f32, r: f32, thickness: f32, start: f32, sweep: f32, color: [f32; 4]) {
        if r <= 0.0 || thickness <= 0.0 || color[3] <= 0.0 {
            return;
        }
        let pad = r + thickness + 1.0;
        let x0 = ((cx - pad).floor() as i32).max(0);
        let y0 = ((cy - pad).floor() as i32).max(0);
        let x1 = ((cx + pad).ceil() as i32).min(self.w);
        let y1 = ((cy + pad).ceil() as i32).min(self.h);
        let full = sweep >= std::f32::consts::TAU - 0.001;
        let two_pi = std::f32::consts::TAU;
        for iy in y0..y1 {
            let dy = iy as f32 + 0.5 - cy;
            for ix in x0..x1 {
                let dx = ix as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let ring = (0.5 - ((dist - r).abs() - thickness * 0.5)).clamp(0.0, 1.0);
                if ring <= 0.0 {
                    continue;
                }
                let mut ang_cov = 1.0;
                if !full {
                    let mut rel = (dy.atan2(dx) - start).rem_euclid(two_pi);
                    if rel > two_pi - 0.0001 {
                        rel = 0.0;
                    }
                    let a_in = (rel * dist + 0.5).clamp(0.0, 1.0);
                    let a_out = ((sweep - rel) * dist + 0.5).clamp(0.0, 1.0);
                    ang_cov = a_in * a_out;
                }
                let cov = ring * ang_cov;
                if cov > 0.0 {
                    let a = color[3] * cov;
                    self.blend_idx((iy as usize) * (self.w as usize) + ix as usize, [color[0], color[1], color[2]], a);
                }
            }
        }
    }

    /// Soft shadow of a rounded rectangle (CSS-like box-shadow).
    pub fn round_rect_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        color: [f32; 3],
        alpha: f32,
    ) {
        let blur_r = ((blur * 0.5).round() as i32).max(1);
        let pad = blur_r * 2 + 2;
        let ox = x.round() as i32 - pad + offset_x.round() as i32;
        let oy = y.round() as i32 - pad + offset_y.round() as i32;
        let mw = w.round() as i32 + pad * 2;
        let mh = h.round() as i32 + pad * 2;
        if mw <= 0 || mh <= 0 {
            return;
        }
        let mut mask = vec![0f32; (mw as usize) * (mh as usize)];
        let sx = ox as f32;
        let sy = oy as f32;
        for iy in 0..mh {
            let py = sy + iy as f32 + 0.5;
            for ix in 0..mw {
                let px = sx + ix as f32 + 0.5;
                mask[(iy as usize) * (mw as usize) + ix as usize] = round_rect_coverage(px, py, x, y, w, h, r);
            }
        }
        box_blur(&mut mask, mw as usize, mh as usize, blur_r as usize);
        box_blur(&mut mask, mw as usize, mh as usize, blur_r as usize);
        for iy in 0..mh {
            let cy = oy + iy;
            if cy < 0 || cy >= self.h {
                continue;
            }
            for ix in 0..mw {
                let cx = ox + ix;
                if cx < 0 || cx >= self.w {
                    continue;
                }
                let m = mask[(iy as usize) * (mw as usize) + ix as usize];
                if m > 0.0 {
                    let a = (m * alpha).clamp(0.0, 1.0);
                    self.blend_idx((cy as usize) * (self.w as usize) + cx as usize, color, a);
                }
            }
        }
    }

    /// Draw an RGBA image already resized to the destination rectangle, with
    /// rounded-corner anti-aliasing.
    pub fn draw_rgba_image(&mut self, img: &image::RgbaImage, x: f32, y: f32, radius: f32) {
        let iw = img.width() as i32;
        let ih = img.height() as i32;
        let ox = x.round() as i32;
        let oy = y.round() as i32;
        let x0 = ox.max(0);
        let y0 = oy.max(0);
        let x1 = (ox + iw).min(self.w);
        let y1 = (oy + ih).min(self.h);
        for cy in y0..y1 {
            let py = cy as f32 + 0.5;
            for cx in x0..x1 {
                let px = cx as f32 + 0.5;
                let cov = round_rect_coverage(px, py, x, y, iw as f32, ih as f32, radius);
                if cov <= 0.0 {
                    continue;
                }
                let sx = (cx - ox) as u32;
                let sy = (cy - oy) as u32;
                if sx >= img.width() || sy >= img.height() {
                    continue;
                }
                let p = img.get_pixel(sx, sy).0;
                let a = (p[3] as f32 / 255.0) * cov;
                if a <= 0.0 {
                    continue;
                }
                self.blend_idx(
                    (cy as usize) * (self.w as usize) + cx as usize,
                    [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0],
                    a,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Text helpers (DirectWrite shaping and grayscale rasterization)
    // -----------------------------------------------------------------------

    pub fn font_height(&mut self, font: isize) -> i32 {
        if font == 0 {
            return 16;
        }
        let f = unsafe { &*(font as *const FontData) };
        f.line_h.ceil().max(1.0) as i32
    }

    pub fn text_width(&mut self, font: isize, text: &str) -> f32 {
        if text.is_empty() || font == 0 {
            return 0.0;
        }
        let f = unsafe { &*(font as *const FontData) };
        unsafe { shape_runs(f, text, 0.0).map(|(_, w)| w).unwrap_or(0.0) }
    }

    pub fn text_width_spaced(&mut self, font: isize, text: &str, spacing: f32) -> f32 {
        if text.is_empty() || font == 0 {
            return 0.0;
        }
        let f = unsafe { &*(font as *const FontData) };
        unsafe { shape_runs(f, text, spacing).map(|(_, w)| w).unwrap_or(0.0) }
    }

    /// Rasterize a single line of text; the glyph box starts at (pad, pad).
    /// Returns raw (linear) coverage: the Chromium-style mask-gamma LUT is
    /// applied per text color in `blend_mask`.
    pub fn text_mask(&mut self, font: isize, text: &str, spacing: f32) -> TextMask {
        let empty = TextMask { w: 0, h: 0, data: Vec::new(), pad: 0 };
        if text.is_empty() || font == 0 {
            return empty;
        }
        let f = unsafe { &*(font as *const FontData) };
        let Some((runs, advance)) = (unsafe { shape_runs(f, text, spacing) }) else {
            return empty;
        };
        let pad = 3i32;
        let line_h = f.line_h.ceil().max(1.0);
        let descend = runs
            .iter()
            .map(|r| r.baseline_y + f.descent)
            .fold(f.ascent + f.descent, f32::max);
        let box_h = line_h.max(descend);
        let w = ((advance.ceil() as i32) + pad * 2 + 4).clamp(1, 16384);
        let h = (box_h.ceil() as i32 + pad * 2).clamp(1, 1024);
        let mut data = vec![0f32; (w as usize) * (h as usize)];
        unsafe {
            rasterize_runs(&runs, pad as f32, pad as f32, w, h, &mut data);
        }
        TextMask { w, h, data, pad }
    }

    /// Rasterize text centered both ways inside a box (used for icons/labels).
    pub fn text_mask_centered(&mut self, font: isize, text: &str, box_w: i32, box_h: i32) -> TextMask {
        let bw = box_w.clamp(1, 4096);
        let bh = box_h.clamp(1, 4096);
        let empty = TextMask { w: 0, h: 0, data: Vec::new(), pad: 0 };
        if text.is_empty() || font == 0 {
            return empty;
        }
        let f = unsafe { &*(font as *const FontData) };
        let Some((runs, advance)) = (unsafe { shape_runs(f, text, 0.0) }) else {
            return empty;
        };
        let ox = (bw as f32 - advance) * 0.5;
        let oy = (bh as f32 - f.line_h) * 0.5;
        let mut data = vec![0f32; (bw as usize) * (bh as usize)];
        unsafe {
            rasterize_runs(&runs, ox, oy, bw, bh, &mut data);
        }
        TextMask { w: bw, h: bh, data, pad: 0 }
    }

    /// Blend a coverage mask at (x, y) (the text box origin). The raw mask
    /// coverage is gamma-corrected for `color` the way Skia does for A8 text
    /// masks (sRGB transfer + contrast), which gives Chromium's text weight.
    /// `clip` is an optional (left, top, right, bottom) rectangle in canvas pixels.
    /// `fade` is an optional (top_px, bottom_px) soft mask measured from canvas edges.
    pub fn blend_mask(
        &mut self,
        mask: &TextMask,
        x: f32,
        y: f32,
        color: [f32; 4],
        clip: Option<(f32, f32, f32, f32)>,
        fade: Option<(f32, f32)>,
    ) {
        if mask.w <= 0 || mask.h <= 0 || color[3] <= 0.0 {
            return;
        }
        let ox = x.round() as i32 - mask.pad;
        let oy = y.round() as i32 - mask.pad;
        let mut cl = 0i32;
        let mut ct = 0i32;
        let mut cr = self.w;
        let mut cb = self.h;
        if let Some((l, t, r, b)) = clip {
            cl = cl.max(l.floor() as i32);
            ct = ct.max(t.floor() as i32);
            cr = cr.min(r.ceil() as i32);
            cb = cb.min(b.ceil() as i32);
        }
        let x0 = ox.max(cl).max(0);
        let y0 = oy.max(ct).max(0);
        let x1 = (ox + mask.w).min(cr).min(self.w);
        let y1 = (oy + mask.h).min(cb).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let hf = self.h as f32;
        let lut = mask_lut_for([color[0], color[1], color[2]]);
        for cy in y0..y1 {
            let mut fade_y = 1.0f32;
            if let Some((ft, fb)) = fade {
                let py = cy as f32 + 0.5;
                let ftop = if ft > 0.0 { (py / ft).clamp(0.0, 1.0) } else { 1.0 };
                let fbot = if fb > 0.0 { ((hf - py) / fb).clamp(0.0, 1.0) } else { 1.0 };
                fade_y = ftop.min(fbot);
                if fade_y <= 0.0 {
                    continue;
                }
            }
            let my = (cy - oy) as usize;
            for cx in x0..x1 {
                let mx = (cx - ox) as usize;
                let raw = mask.data[my * (mask.w as usize) + mx];
                if raw <= 0.0 {
                    continue;
                }
                let cov = lut[((raw * 255.0 + 0.5) as usize).min(255)];
                if cov <= 0.0 {
                    continue;
                }
                let a = color[3] * cov * fade_y;
                self.blend_idx((cy as usize) * (self.w as usize) + cx as usize, [color[0], color[1], color[2]], a);
            }
        }
    }

    /// Blurred shadow/glow of a coverage mask.
    pub fn blend_mask_shadow(
        &mut self,
        mask: &TextMask,
        x: f32,
        y: f32,
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        color: [f32; 3],
        alpha: f32,
        clip: Option<(f32, f32, f32, f32)>,
        fade: Option<(f32, f32)>,
    ) {
        if mask.w <= 0 || mask.h <= 0 || alpha <= 0.0 {
            return;
        }
        let blur_r = ((blur * 0.5).round() as i32).max(1);
        let p = blur_r * 2 + 2;
        let mw = mask.w + p * 2;
        let mh = mask.h + p * 2;
        let mut buf = vec![0f32; (mw as usize) * (mh as usize)];
        // Shadows use the raw (linear) glyph coverage: Chromium's blurred
        // text-shadow layer is built from the unpreblended mask.
        for yy in 0..mask.h {
            for xx in 0..mask.w {
                let v = mask.data[(yy as usize) * (mask.w as usize) + xx as usize];
                if v != 0.0 {
                    buf[((yy + p) as usize) * (mw as usize) + (xx + p) as usize] = v;
                }
            }
        }
        box_blur(&mut buf, mw as usize, mh as usize, blur_r as usize);
        box_blur(&mut buf, mw as usize, mh as usize, blur_r as usize);
        let ox = x.round() as i32 - mask.pad - p + offset_x.round() as i32;
        let oy = y.round() as i32 - mask.pad - p + offset_y.round() as i32;
        let mut cl = 0i32;
        let mut ct = 0i32;
        let mut cr = self.w;
        let mut cb = self.h;
        if let Some((l, t, r, b)) = clip {
            cl = cl.max(l.floor() as i32);
            ct = ct.max(t.floor() as i32);
            cr = cr.min(r.ceil() as i32);
            cb = cb.min(b.ceil() as i32);
        }
        let x0 = ox.max(cl).max(0);
        let y0 = oy.max(ct).max(0);
        let x1 = (ox + mw).min(cr).min(self.w);
        let y1 = (oy + mh).min(cb).min(self.h);
        let hf = self.h as f32;
        for cy in y0..y1 {
            let mut fade_y = 1.0f32;
            if let Some((ft, fb)) = fade {
                let py = cy as f32 + 0.5;
                let ftop = if ft > 0.0 { (py / ft).clamp(0.0, 1.0) } else { 1.0 };
                let fbot = if fb > 0.0 { ((hf - py) / fb).clamp(0.0, 1.0) } else { 1.0 };
                fade_y = ftop.min(fbot);
                if fade_y <= 0.0 {
                    continue;
                }
            }
            for cx in x0..x1 {
                let m = buf[((cy - oy) as usize) * (mw as usize) + (cx - ox) as usize];
                if m > 0.0 {
                    let a = (m * alpha * fade_y).clamp(0.0, 1.0);
                    self.blend_idx((cy as usize) * (self.w as usize) + cx as usize, color, a);
                }
            }
        }
    }

    /// Write the float buffer into the DIB and update the layered window.
    pub fn present(&mut self, hwnd: isize) -> Result<(), u32> {
        if self.bits.is_null() || self.w <= 0 || self.h <= 0 {
            return Err(0);
        }
        let n = (self.w as usize) * (self.h as usize);
        unsafe {
            for i in 0..n {
                let r = (self.px[i * 4] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                let g = (self.px[i * 4 + 1] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                let b = (self.px[i * 4 + 2] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                let a = (self.px[i * 4 + 3] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                let p = self.bits.add(i * 4);
                *p = b;
                *p.add(1) = g;
                *p.add(2) = r;
                *p.add(3) = a;
            }
            let size = Size { cx: self.w, cy: self.h };
            let src = [0isize; 2];
            let blend = BlendFunction {
                blend_op: AC_SRC_OVER,
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: AC_SRC_ALPHA,
            };
            let res = UpdateLayeredWindow(
                hwnd,
                0,
                ptr::null(),
                &size,
                self.mem_dc,
                src.as_ptr(),
                0,
                &blend,
                ULW_ALPHA,
            );
            if res == 0 {
                Err(GetLastError())
            } else {
                Ok(())
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            if self.mem_dc != 0 {
                if self.old_bmp != 0 {
                    SelectObject(self.mem_dc, self.old_bmp);
                }
                if self.dib != 0 {
                    DeleteObject(self.dib);
                }
                DeleteDC(self.mem_dc);
            }
        }
    }
}

#[inline]
pub fn round_rect_coverage(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    if w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let hx = w * 0.5;
    let hy = h * 0.5;
    let rr = r.clamp(0.0, hx.min(hy));
    let qx = (px - (x + hx)).abs() - (hx - rr);
    let qy = (py - (y + hy)).abs() - (hy - rr);
    let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let sd = outside + qx.max(qy).min(0.0) - rr;
    (0.5 - sd).clamp(0.0, 1.0)
}

pub fn box_blur(buf: &mut [f32], w: usize, h: usize, r: usize) {
    if r == 0 || w == 0 || h == 0 {
        return;
    }
    let div = (2 * r + 1) as f32;
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut s = 0.0f32;
            for dx in -(r as isize)..=(r as isize) {
                let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                s += buf[y * w + xx];
            }
            tmp[y * w + x] = s / div;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut s = 0.0f32;
            for dy in -(r as isize)..=(r as isize) {
                let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                s += tmp[yy * w + x];
            }
            buf[y * w + x] = s / div;
        }
    }
}

/// Convenience: load an image from bytes, crop-fill to `w`x`h`.
pub fn decode_cover(bytes: &[u8], w: u32, h: u32) -> Option<image::RgbaImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (iw, ih) = (rgba.width(), rgba.height());
    if iw == 0 || ih == 0 || w == 0 || h == 0 {
        return None;
    }
    let scale = (w as f32 / iw as f32).max(h as f32 / ih as f32);
    let nw = ((iw as f32 * scale).ceil() as u32).max(w);
    let nh = ((ih as f32 * scale).ceil() as u32).max(h);
    let resized = image::imageops::resize(&rgba, nw, nh, image::imageops::FilterType::Triangle);
    let x = (nw - w) / 2;
    let y = (nh - h) / 2;
    Some(image::imageops::crop_imm(&resized, x, y, w, h).to_image())
}
