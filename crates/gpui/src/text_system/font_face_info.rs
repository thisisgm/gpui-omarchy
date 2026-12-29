use crate::{FallbackFontClass, GlyphId};
use skrifa::{
    FontRef,
    bitmap::{BitmapData, BitmapFormat, BitmapStrikes},
    raw::TableProvider as _,
};
use std::sync::Arc;

/// The color glyph formats a text system's rasterizer supports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColrSupport {
    /// Draws COLR version 0 layers.
    Layers,
    /// Draws COLR version 0 layers and version 1 paint graphs.
    PaintGraphs,
}

/// Whether a text system draws embedded color bitmaps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorBitmapSupport {
    /// Draws color bitmaps.
    Drawn,
    /// Uses outlines for glyphs with color bitmaps.
    NotDrawn,
}

/// Which color formats a text system can draw.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ColorGlyphSupport {
    /// Supported COLR formats.
    pub colr: ColrSupport,
    /// Support for embedded color bitmaps.
    pub bitmaps: ColorBitmapSupport,
}

/// Color glyph and fallback properties of an OpenType face.
#[derive(Clone, Debug, Default)]
pub struct FontFaceInfo {
    color_glyphs: Arc<[u16]>,
    monospace: bool,
}

impl FontFaceInfo {
    /// Reads the face at `face_index` in a font file or collection.
    pub fn from_font_data(data: &[u8], face_index: u32, support: ColorGlyphSupport) -> Self {
        let Ok(font) = FontRef::from_index(data, face_index) else {
            return Self::default();
        };
        let mut glyphs = Vec::new();
        if font.cpal().is_ok()
            && let Ok(colr) = font.colr()
        {
            if let Some(Ok(records)) = colr.base_glyph_records() {
                glyphs.extend(records.iter().map(|record| record.glyph_id().to_u16()));
            }
            if support.colr == ColrSupport::PaintGraphs
                && let Some(Ok(list)) = colr.base_glyph_list()
            {
                glyphs.extend(
                    list.base_glyph_paint_records()
                        .iter()
                        .map(|record| record.glyph_id().to_u16()),
                );
            }
        }
        if support.bitmaps == ColorBitmapSupport::Drawn {
            for format in [BitmapFormat::Cbdt, BitmapFormat::Sbix] {
                let Some(strikes) = BitmapStrikes::with_format(&font, format) else {
                    continue;
                };
                let count = font.maxp().map_or(0, |table| table.num_glyphs());
                glyphs.extend((0..count).filter(|&id| {
                    strikes.iter().any(|strike| {
                        strike
                            .get(skrifa::GlyphId::new(id.into()))
                            .is_some_and(|bitmap| {
                                matches!(bitmap.data, BitmapData::Bgra(_) | BitmapData::Png(_))
                            })
                    })
                }));
            }
        }
        glyphs.sort_unstable();
        glyphs.dedup();
        Self {
            color_glyphs: glyphs.into(),
            monospace: font.post().is_ok_and(|post| post.is_fixed_pitch() != 0),
        }
    }

    /// Whether the rasterizer draws this glyph in color.
    pub fn is_color_glyph(&self, glyph_id: GlyphId) -> bool {
        u16::try_from(glyph_id.0).is_ok_and(|id| self.color_glyphs.binary_search(&id).is_ok())
    }

    /// The spacing class to use if the face lacks a glyph.
    pub fn fallback_class(&self) -> FallbackFontClass {
        if self.monospace {
            FallbackFontClass::Monospace
        } else {
            FallbackFontClass::Proportional
        }
    }
}
