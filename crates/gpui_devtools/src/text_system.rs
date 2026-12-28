//! A text system without fonts, whose measurements are exact and fractional.

use std::borrow::Cow;

use anyhow::Result;
use gpui::{
    Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, LineLayout, Pixels,
    PlatformTextSystem, RenderGlyphParams, ShapedGlyph, ShapedGlyphs, ShapedRun, Size,
    TextRenderingMode, point, px, size,
};

const UNITS_PER_EM: f32 = 1000.;
/// How much of the line height is above the baseline.
const ASCENT: f32 = 0.8;
/// The height and width of the box drawn for a character, as a part of the ascent and advance.
const BOX: f32 = 0.75;

/// Gives every column of text the same fractional advance, so that layouts which only work when text
/// has a whole number of pixels fail the same way on every machine.
///
/// The measurements hold at a font size of 16 and scale with it. Characters are drawn as solid
/// boxes, wide ones such as CJK and emoji take two advances, and combining marks take none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FractionalTextSystem {
    advance: f32,
    line_height: f32,
}

impl FractionalTextSystem {
    /// The font size, in pixels, at which the measurements hold.
    pub const FONT_SIZE: f32 = 16.;

    /// Makes a text system whose characters are `advance` pixels wide and whose ascent and
    /// descent add up to `line_height`, at a font size of [`Self::FONT_SIZE`].
    ///
    /// # Panics
    ///
    /// Panics unless both are finite and positive.
    pub fn new(advance: f32, line_height: f32) -> Self {
        assert!(
            advance.is_finite() && advance > 0. && line_height.is_finite() && line_height > 0.,
            "invalid text measurements: {advance} and {line_height}"
        );
        Self {
            advance,
            line_height,
        }
    }

    /// The width of `text` at `font_size`.
    pub fn width(&self, text: &str, font_size: Pixels) -> Pixels {
        let columns: usize = text.chars().map(columns).sum();
        px(columns as f32 * self.advance * scale(font_size))
    }

    fn units(value: f32) -> f32 {
        value / Self::FONT_SIZE * UNITS_PER_EM
    }

    fn ink(&self, params: &RenderGlyphParams) -> Option<Size<f32>> {
        let character = char::from_u32(params.glyph_id.0)?;
        if character.is_whitespace() || character.is_control() || columns(character) == 0 {
            return None;
        }
        let scale = scale(params.font_size) * params.scale_factor;
        Some(size(
            columns(character) as f32 * self.advance * BOX * scale,
            self.line_height * ASCENT * BOX * scale,
        ))
    }
}

fn scale(font_size: Pixels) -> f32 {
    font_size.as_f32() / FractionalTextSystem::FONT_SIZE
}

/// How many advances a character takes.
fn columns(character: char) -> usize {
    match u32::from(character) {
        // Combining marks, zero width characters, direction marks and variation selectors.
        0x0300..=0x036f
        | 0x0591..=0x05bd
        | 0x064b..=0x065f
        | 0x200b..=0x200f
        | 0x202a..=0x202e
        | 0x2060..=0x2069
        | 0xfe00..=0xfe0f
        | 0xfeff => 0,
        // Hangul, CJK, full width forms and emoji.
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

impl PlatformTextSystem for FractionalTextSystem {
    fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> Result<()> {
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn font_id(&self, _: &Font) -> Result<FontId> {
        Ok(FontId(0))
    }

    fn font_metrics(&self, _: FontId) -> FontMetrics {
        let height = Self::units(self.line_height);
        let advance = Self::units(self.advance);
        FontMetrics {
            units_per_em: UNITS_PER_EM as u32,
            ascent: height * ASCENT,
            descent: -height * (1. - ASCENT),
            line_gap: 0.,
            underline_position: -height * (1. - ASCENT) / 2.,
            underline_thickness: UNITS_PER_EM / Self::FONT_SIZE,
            cap_height: height * ASCENT * BOX,
            x_height: height * ASCENT * BOX,
            bounding_box: Bounds {
                origin: point(0., -height * (1. - ASCENT)),
                size: size(advance, height),
            },
        }
    }

    fn typographic_bounds(&self, _: FontId, glyph: GlyphId) -> Result<Bounds<f32>> {
        let columns = char::from_u32(glyph.0).map_or(1, columns) as f32;
        Ok(Bounds {
            origin: point(0., 0.),
            size: size(
                columns * Self::units(self.advance) * BOX,
                Self::units(self.line_height) * ASCENT * BOX,
            ),
        })
    }

    fn advance(&self, _: FontId, glyph: GlyphId) -> Result<Size<f32>> {
        let columns = char::from_u32(glyph.0).map_or(1, columns) as f32;
        Ok(size(columns * Self::units(self.advance), 0.))
    }

    fn glyph_for_char(&self, _: FontId, character: char) -> Option<GlyphId> {
        Some(GlyphId(u32::from(character)))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let Some(ink) = self.ink(params) else {
            return Ok(Bounds::default());
        };
        let (width, height) = (ink.width.round().max(1.), ink.height.round().max(1.));
        Ok(Bounds {
            origin: point(DevicePixels(0), DevicePixels(-height as i32)),
            size: size(DevicePixels(width as i32), DevicePixels(height as i32)),
        })
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let bytes_per_pixel = if params.subpixel_rendering || params.is_emoji {
            4
        } else {
            1
        };
        let pixels = bounds.size.width.0.max(0) as usize * bounds.size.height.0.max(0) as usize;
        Ok((bounds.size, vec![u8::MAX; pixels * bytes_per_pixel]))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, _: &[FontRun]) -> LineLayout {
        let advance = self.advance * scale(font_size);
        let mut column = 0;
        let mut glyphs = ShapedGlyphs::default();
        for (index, character) in text.char_indices() {
            glyphs.push(ShapedGlyph {
                id: GlyphId(u32::from(character)),
                // Multiplied rather than added up, so long lines gather no rounding error.
                position: point(px(column as f32 * advance), px(0.)),
                index,
                is_emoji: false,
            });
            column += columns(character);
        }
        let height = self.line_height * scale(font_size);
        LineLayout {
            font_size,
            width: px(column as f32 * advance),
            ascent: px(height * ASCENT),
            descent: px(height * (1. - ASCENT)),
            runs: if glyphs.is_empty() {
                Vec::new()
            } else {
                vec![ShapedRun {
                    font_id: FontId(0),
                    glyphs,
                }]
            },
            len: text.len(),
        }
    }

    fn recommended_rendering_mode(&self, _: FontId, _: Pixels) -> TextRenderingMode {
        TextRenderingMode::Grayscale
    }
}
