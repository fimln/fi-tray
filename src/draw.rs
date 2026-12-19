// Adapted from Argus (https://github.com/Ray-lea/Argus), AGPL-3.0-or-later.
// Modified for fi-tray (2026).

use std::cell::RefCell;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{BOOL, HSTRING, IUnknown, Interface, Ref, implement};

use crate::metrics::Snapshot;

const FAMILIES: [&str; 2] = ["Segoe UI Variable Text", "Segoe UI"];
const NAME_WEIGHT: f32 = 400.0;
const VALUE_WEIGHT: f32 = 500.0;

pub type Rgb = [f32; 3];

fn hex(value: u32) -> Rgb {
    [
        ((value >> 16) & 255) as f32 / 255.0,
        ((value >> 8) & 255) as f32 / 255.0,
        (value & 255) as f32 / 255.0,
    ]
}

struct Palette {
    ink: Rgb,
    high: Rgb,
    critical: Rgb,
    cpu: Rgb,
    ram: Rgb,
    net: Rgb,
}

fn palette(is_light: bool) -> Palette {
    if is_light {
        Palette {
            ink: hex(0x1a1a1a),
            high: hex(0xc27a00),
            critical: hex(0xc42b1c),
            cpu: hex(0x0a8bbd),
            ram: hex(0x6a52ec),
            net: hex(0x1f9d55),
        }
    } else {
        Palette {
            ink: hex(0xffffff),
            high: hex(0xf4b446),
            critical: hex(0xff6b6b),
            cpu: hex(0x46cff4),
            ram: hex(0x9b8cff),
            net: hex(0x4fd18b),
        }
    }
}

struct Segment<'a> {
    text: &'a str,
    color: Rgb,
    is_value: bool,
    x: i32,
}

#[derive(Default)]
pub struct PaintScratch {
    pixels: Vec<[f32; 4]>,
    samples: Vec<u8>,
    wide: Vec<u16>,
    mask: Mask,
    pub bgra: Vec<u8>,
}

#[derive(Default)]
struct Mask {
    bounds: Vec<RECT>,
    ink: Vec<u8>,
}

impl Mask {
    fn clear(&mut self) {
        self.bounds.clear();
        self.ink.clear();
    }

    fn record(&mut self, rect: RECT, samples: &[u8]) {
        self.bounds.push(rect);
        self.ink.extend_from_slice(samples);
    }

    fn paint(&self, painter: &Painter, pixels: &mut [[f32; 4]], width: i32, color: Rgb) {
        let height = pixels.len() as i32 / width.max(1);
        let brightness = color_brightness(color);
        let contrast = light_on_dark_contrast(painter.contrast, brightness);
        let mut offset = 0usize;

        for bounds in &self.bounds {
            let columns = bounds.right - bounds.left;
            for y in bounds.top.max(0)..bounds.bottom.min(height) {
                let row = offset + ((y - bounds.top) * columns) as usize;
                for x in bounds.left.max(0)..bounds.right.min(width) {
                    let Some(&coverage) = self.ink.get(row + (x - bounds.left) as usize) else {
                        continue;
                    };
                    if coverage == 0 {
                        continue;
                    }
                    let corrected = apply_alpha_correction(
                        enhance_contrast(f32::from(coverage) / 255.0, contrast),
                        brightness,
                        painter.gamma,
                    );
                    if let Some(px) = pixels.get_mut((y * width + x) as usize) {
                        blend(px, color, corrected.clamp(0.0, 1.0));
                    }
                }
            }
            offset += (columns * (bounds.bottom - bounds.top)) as usize;
        }
    }
}

pub struct RenderParams {
    pub bar_height: i32,
    pub scale: f32,
    pub max_width: i32,
    pub is_light: bool,
}

pub struct RenderedFrame<'a> {
    pub width: i32,
    pub height: i32,
    pub bgra: &'a [u8],
}

pub struct Painter {
    factory: IDWriteFactory3,
    renderer: IDWriteTextRenderer,
    collection: IDWriteFontCollection1,
    family: HSTRING,
    locale: HSTRING,
    formats: RefCell<[(u32, Option<IDWriteTextFormat>); 2]>,
    typography: IDWriteTypography,
    cap: f32,
    gamma: [f32; 4],
    contrast: f32,
}

impl Painter {
    pub fn new() -> Option<Self> {
        // SAFETY: DirectWrite COM factory and font collection calls are thread-safe and checked.
        unsafe {
            let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let params: IDWriteRenderingParams1 = factory.CreateRenderingParams().ok()?.cast().ok()?;
            let mut collection = None;
            factory.GetSystemFontCollection(false, &mut collection, false).ok()?;
            let collection = collection?;

            let (family, index) = FAMILIES.iter().find_map(|name| {
                let (mut index, mut exists) = (0, BOOL(0));
                collection
                    .FindFamilyName(&HSTRING::from(*name), &mut index, &mut exists)
                    .ok()?;
                exists.as_bool().then(|| (HSTRING::from(*name), index))
            })?;

            let typography = factory.CreateTypography().ok()?;
            typography
                .AddFontFeature(DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                })
                .ok()?;

            let face = collection
                .GetFontFamily(index)
                .ok()?
                .GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )
                .ok()?;
            let mut metrics = DWRITE_FONT_METRICS::default();
            face.GetMetrics(&mut metrics);

            Some(Self {
                renderer: Renderer.into(),
                collection,
                family,
                locale: HSTRING::from("en-US"),
                formats: RefCell::new([(0, None), (0, None)]),
                typography,
                cap: f32::from(metrics.capHeight) / f32::from(metrics.designUnitsPerEm.max(1)),
                gamma: get_gamma_correction_ratios(params.GetGamma()),
                contrast: params.GetGrayscaleEnhancedContrast(),
                factory,
            })
        }
    }

    fn format(&self, size: f32, is_value: bool) -> Option<IDWriteTextFormat> {
        let size = size.max(1.0);
        let bits = size.to_bits();
        let slot = usize::from(is_value);
        if let Some((cached_bits, Some(fmt))) = self.formats.borrow().get(slot)
            && *cached_bits == bits
        {
            return Some(fmt.clone());
        }
        let weight = if is_value { VALUE_WEIGHT } else { NAME_WEIGHT };
        // SAFETY: Valid COM factory, font collection, and HSTRING parameters.
        let fmt = unsafe {
            let fmt = self
                .factory
                .CreateTextFormat(
                    &self.family,
                    &self.collection,
                    DWRITE_FONT_WEIGHT(weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    &self.locale,
                )
                .ok()?;
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(fmt3) = fmt.cast::<IDWriteTextFormat3>() {
                let _ = fmt3.SetFontAxisValues(&[DWRITE_FONT_AXIS_VALUE {
                    axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
                    value: weight,
                }]);
            }
            fmt
        };
        if let Some(entry) = self.formats.borrow_mut().get_mut(slot) {
            *entry = (bits, Some(fmt.clone()));
        }
        Some(fmt)
    }

    fn text_layout(&self, text: &str, size: f32, is_value: bool, wide: &mut Vec<u16>) -> Option<IDWriteTextLayout> {
        wide.clear();
        wide.extend(text.encode_utf16());
        let fmt = self.format(size, is_value)?;
        // SAFETY: `wide` slice and COM objects are valid for the CreateTextLayout call.
        unsafe {
            let layout = self
                .factory
                .CreateTextLayout(wide, &fmt, f32::INFINITY, f32::INFINITY)
                .ok()?;
            let _ = layout.SetTypography(
                &self.typography,
                DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: wide.len() as u32,
                },
            );
            Some(layout)
        }
    }

    fn measure_width(&self, text: &str, size: f32, is_value: bool, wide: &mut Vec<u16>) -> i32 {
        let Some(layout) = self.text_layout(text, size, is_value, wide) else {
            return 0;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a valid writable output struct.
        if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
            return 0;
        }
        metrics.widthIncludingTrailingWhitespace.ceil() as i32
    }

    fn rasterize(&self, layout: &IDWriteTextLayout, mask: &mut Mask, samples: &mut Vec<u8>, origin: [f32; 2]) {
        let mut target = DrawTarget {
            painter: self,
            mask,
            samples,
            baseline: origin[1],
        };
        // SAFETY: `target` stays alive on this stack frame throughout synchronous `Draw` callbacks.
        unsafe {
            let _ = layout.Draw(
                Some((&raw mut target).cast::<std::ffi::c_void>().cast_const()),
                &self.renderer,
                origin[0],
                origin[1],
            );
        }
    }

    pub fn render<'a>(
        &self,
        snapshot: Snapshot,
        params: RenderParams,
        scratch: &'a mut PaintScratch,
    ) -> Option<RenderedFrame<'a>> {
        let RenderParams {
            bar_height,
            scale,
            max_width,
            is_light,
        } = params;
        let height = bar_height.max(24);
        let font_size = (13.0 * scale).round().max(10.0);
        let pad_left = (6.0 * scale).round() as i32;
        let pad_right = (1.0 * scale).round() as i32;
        let label_gap = (5.0 * scale).round() as i32;
        let item_gap = (10.0 * scale).round() as i32;

        let pal = palette(is_light);
        let value_color = |pct: f32| {
            if pct >= 90.0 {
                pal.critical
            } else if pct >= 75.0 {
                pal.high
            } else {
                pal.ink
            }
        };

        let items = [
            ("CPU", pal.cpu, snapshot.cpu_text(), value_color(snapshot.cpu_percent)),
            ("RAM", pal.ram, snapshot.ram_text(), value_color(snapshot.ram_percent)),
            ("↓", pal.net, snapshot.rx_text(), pal.ink),
            ("↑", pal.net, snapshot.tx_text(), pal.ink),
        ];

        let mut segments = Vec::with_capacity(items.len() * 2);
        let mut cursor = pad_left;
        let mut included = 0usize;

        for (label, label_color, value, val_color) in &items {
            let gap = if included > 0 { item_gap } else { 0 };
            let lw = self.measure_width(label, font_size, false, &mut scratch.wide);
            let vw = self.measure_width(value, font_size, true, &mut scratch.wide);
            let next_end = cursor + gap + lw + label_gap + vw + pad_right;
            if max_width > 0 && next_end > max_width {
                break;
            }
            cursor += gap;
            segments.push(Segment {
                text: label,
                color: *label_color,
                is_value: false,
                x: cursor,
            });
            cursor += lw + label_gap;
            segments.push(Segment {
                text: value.as_str(),
                color: *val_color,
                is_value: true,
                x: cursor,
            });
            cursor += vw;
            included += 1;
        }

        if included == 0 {
            return None;
        }

        let width = (cursor + pad_right).max(1);
        let len = (width * height) as usize;
        scratch.pixels.clear();
        scratch.pixels.resize(len, [0.0; 4]);

        let baseline = ((height as f32 + self.cap * font_size) / 2.0).round();

        for seg in &segments {
            let Some(layout) = self.text_layout(seg.text, font_size, seg.is_value, &mut scratch.wide) else {
                continue;
            };
            scratch.mask.clear();
            self.rasterize(
                &layout,
                &mut scratch.mask,
                &mut scratch.samples,
                [seg.x as f32, baseline],
            );
            scratch.mask.paint(self, &mut scratch.pixels, width, seg.color);
        }

        scratch.bgra.resize(len * 4, 0);
        for (dst, &[r, g, b, a]) in scratch.bgra.as_chunks_mut::<4>().0.iter_mut().zip(&scratch.pixels) {
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            // Keep alpha >= 1 so the entire layered child window accepts mouse hover and clicks.
            *dst = if a == 0.0 {
                [0, 0, 0, 1]
            } else {
                [byte(b), byte(g), byte(r), byte(a).max(1)]
            };
        }

        Some(RenderedFrame {
            width,
            height,
            bgra: &scratch.bgra,
        })
    }
}

fn blend(pixel: &mut [f32; 4], color: Rgb, a: f32) {
    if a <= 0.0 {
        return;
    }
    let [r, g, b] = color;
    let inv = 1.0 - a;
    pixel[0] = r * a + pixel[0] * inv;
    pixel[1] = g * a + pixel[1] * inv;
    pixel[2] = b * a + pixel[2] * inv;
    pixel[3] = a + pixel[3] * inv;
}

fn color_brightness([r, g, b]: Rgb) -> f32 {
    r * 0.30 + g * 0.59 + b * 0.11
}

fn light_on_dark_contrast(enhanced_contrast: f32, brightness: f32) -> f32 {
    enhanced_contrast * (4.0 * (0.75 - brightness)).clamp(0.0, 1.0)
}

fn enhance_contrast(alpha: f32, contrast: f32) -> f32 {
    alpha * (contrast + 1.0) / (alpha * contrast + 1.0)
}

fn apply_alpha_correction(alpha: f32, brightness: f32, [g0, g1, g2, g3]: [f32; 4]) -> f32 {
    let brightness_adjustment = g0 * brightness + g1;
    let correction = brightness_adjustment * alpha + (g2 * brightness + g3);
    alpha + alpha * (1.0 - alpha) * correction
}

fn get_gamma_correction_ratios(gamma: f32) -> [f32; 4] {
    const RATIOS: [[f32; 4]; 13] = [
        [0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0, 0.0000 / 4.0],
        [0.0166 / 4.0, -0.0807 / 4.0, 0.2227 / 4.0, -0.0751 / 4.0],
        [0.0350 / 4.0, -0.1760 / 4.0, 0.4325 / 4.0, -0.1370 / 4.0],
        [0.0543 / 4.0, -0.2821 / 4.0, 0.6302 / 4.0, -0.1876 / 4.0],
        [0.0739 / 4.0, -0.3963 / 4.0, 0.8167 / 4.0, -0.2287 / 4.0],
        [0.0933 / 4.0, -0.5161 / 4.0, 0.9926 / 4.0, -0.2616 / 4.0],
        [0.1121 / 4.0, -0.6395 / 4.0, 1.1588 / 4.0, -0.2877 / 4.0],
        [0.1300 / 4.0, -0.7649 / 4.0, 1.3159 / 4.0, -0.3080 / 4.0],
        [0.1469 / 4.0, -0.8911 / 4.0, 1.4644 / 4.0, -0.3234 / 4.0],
        [0.1627 / 4.0, -1.0170 / 4.0, 1.6051 / 4.0, -0.3347 / 4.0],
        [0.1773 / 4.0, -1.1420 / 4.0, 1.7385 / 4.0, -0.3426 / 4.0],
        [0.1908 / 4.0, -1.2652 / 4.0, 1.8650 / 4.0, -0.3476 / 4.0],
        [0.2031 / 4.0, -1.3864 / 4.0, 1.9851 / 4.0, -0.3501 / 4.0],
    ];
    const NORM13: f32 = ((0x10000 as f64) / (255.0 * 255.0) * 4.0) as f32;
    const NORM24: f32 = ((0x100 as f64) / (255.0) * 4.0) as f32;
    let index = ((gamma * 10.0).round() as usize).clamp(10, 22) - 10;
    let [r0, r1, r2, r3] = RATIOS.get(index).copied().unwrap_or([0.0; 4]);
    [r0 * NORM13, r1 * NORM24, r2 * NORM13, r3 * NORM24]
}

struct DrawTarget<'a> {
    painter: &'a Painter,
    mask: &'a mut Mask,
    samples: &'a mut Vec<u8>,
    baseline: f32,
}

impl DrawTarget<'_> {
    fn glyphs(&mut self, run: &DWRITE_GLYPH_RUN, x: f32) -> windows::core::Result<()> {
        let Some(face) = run.fontFace.as_ref() else {
            return Ok(());
        };
        let face: IDWriteFontFace3 = face.cast()?;
        let (mut mode, mut grid) = (DWRITE_RENDERING_MODE1::default(), DWRITE_GRID_FIT_MODE::default());
        // SAFETY: Valid DirectWrite font face and writable output parameters.
        unsafe {
            face.GetRecommendedRenderingMode(
                run.fontEmSize,
                96.0,
                96.0,
                None,
                false,
                DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                DWRITE_MEASURING_MODE_NATURAL,
                None,
                &mut mode,
                &mut grid,
            )?;
        }
        if mode == DWRITE_RENDERING_MODE1_OUTLINE {
            mode = DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC;
        }
        // SAFETY: `run` is valid for the duration of this DrawGlyphRun callback.
        let analysis = unsafe {
            self.painter.factory.CreateGlyphRunAnalysis(
                run,
                None,
                mode,
                DWRITE_MEASURING_MODE_NATURAL,
                grid,
                DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                x,
                self.baseline,
            )?
        };
        // SAFETY: `analysis` is a valid COM object created above.
        let bounds = unsafe { analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)? };
        let (cols, rows) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        if cols <= 0 || rows <= 0 {
            return Ok(());
        }
        self.samples.clear();
        self.samples.resize((cols * rows) as usize, 0);
        // SAFETY: `self.samples` is sized to exactly `cols * rows` matching `bounds`.
        unsafe { analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, self.samples)? };
        self.mask.record(bounds, self.samples);
        Ok(())
    }
}

#[implement(IDWriteTextRenderer)]
struct Renderer;

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for Renderer_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const std::ffi::c_void) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(
        &self,
        _: *const std::ffi::c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> windows::core::Result<()> {
        if !transform.is_null() {
            // SAFETY: DirectWrite supplies a valid writable pointer to DWRITE_MATRIX.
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
        }
        Ok(())
    }

    fn GetPixelsPerDip(&self, _: *const std::ffi::c_void) -> windows::core::Result<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for Renderer_Impl {
    fn DrawGlyphRun(
        &self,
        context: *const std::ffi::c_void,
        x: f32,
        _y: f32,
        _measuring: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _effect: Ref<IUnknown>,
    ) -> windows::core::Result<()> {
        if context.is_null() || run.is_null() {
            return Ok(());
        }
        // SAFETY: `context` is the `&mut DrawTarget` passed to `layout.Draw` on this stack frame,
        // and `run` is a valid DirectWrite glyph run pointer for the callback duration.
        let (target, glyph_run) = unsafe { (&mut *(context.cast::<DrawTarget>().cast_mut()), &*run) };
        target.glyphs(glyph_run, x)
    }

    fn DrawUnderline(
        &self,
        _: *const std::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _: *const std::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        _: *const std::ffi::c_void,
        _: f32,
        _: f32,
        _: Ref<IDWriteInlineObject>,
        _: BOOL,
        _: BOOL,
        _: Ref<IUnknown>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_shrinks_dynamically_for_low_speeds() -> Result<(), Box<dyn std::error::Error>> {
        let Some(painter) = Painter::new() else {
            return Ok(());
        };
        let mut scratch = PaintScratch::default();
        let low = Snapshot {
            cpu_percent: 4.0,
            ram_percent: 46.0,
            rx_bytes_per_sec: 0,
            tx_bytes_per_sec: 0,
        };
        let high = Snapshot {
            cpu_percent: 100.0,
            ram_percent: 99.0,
            rx_bytes_per_sec: 11_850_000,
            tx_bytes_per_sec: 11_850_000,
        };
        let params = RenderParams {
            bar_height: 48,
            scale: 1.0,
            max_width: 0,
            is_light: false,
        };
        let low_width = painter.render(low, params, &mut scratch).ok_or("low frame")?.width;
        let high_width = painter
            .render(
                high,
                RenderParams {
                    bar_height: 48,
                    scale: 1.0,
                    max_width: 0,
                    is_light: false,
                },
                &mut scratch,
            )
            .ok_or("high frame")?
            .width;
        assert!(low_width < high_width);
        Ok(())
    }

    #[test]
    fn omits_trailing_items_when_room_is_narrow() -> Result<(), Box<dyn std::error::Error>> {
        let Some(painter) = Painter::new() else {
            return Ok(());
        };
        let mut scratch = PaintScratch::default();
        let snap = Snapshot {
            cpu_percent: 5.0,
            ram_percent: 50.0,
            rx_bytes_per_sec: 11_850_000,
            tx_bytes_per_sec: 362_500,
        };
        let full_width = painter
            .render(
                snap,
                RenderParams {
                    bar_height: 48,
                    scale: 1.0,
                    max_width: 0,
                    is_light: false,
                },
                &mut scratch,
            )
            .ok_or("full frame")?
            .width;
        let narrow_width = painter
            .render(
                snap,
                RenderParams {
                    bar_height: 48,
                    scale: 1.0,
                    max_width: full_width - 40,
                    is_light: false,
                },
                &mut scratch,
            )
            .ok_or("narrow frame")?
            .width;
        assert!(narrow_width <= full_width - 40);
        assert!(
            painter
                .render(
                    snap,
                    RenderParams {
                        bar_height: 48,
                        scale: 1.0,
                        max_width: 10,
                        is_light: false,
                    },
                    &mut scratch,
                )
                .is_none()
        );
        Ok(())
    }
}
