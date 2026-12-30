use crate::{
    App, Bounds, ContentMask, DevicePixels, Half, Hsla, LineLayout, Pixels, PlacedLine, Point,
    PrecisePixels, RenderGlyphParams, Result, ScaledPixels, ShapedGlyph, SharedString,
    StrikethroughStyle, TextAlign, TextTrim, UnderlineStyle, Window, WrappedLineLayout, black,
    fill, point, size, underline_y_offset,
};
use derive_more::{Deref, DerefMut};
use smallvec::SmallVec;
use std::{ops::Range, sync::Arc};

use super::line_layout::VisualGlyph;

/// Pre-computed glyph data for efficient painting without per-glyph cache lookups.
///
/// This is produced by `ShapedLine::compute_glyph_raster_data` during prepaint
/// and consumed by `ShapedLine::paint_with_raster_data` during paint.
#[derive(Clone, Debug)]
pub struct GlyphRasterData {
    /// The raster bounds for each glyph, in paint order.
    pub bounds: Vec<Bounds<DevicePixels>>,
    /// The render params for each glyph (needed for sprite atlas lookup).
    pub params: Vec<RenderGlyphParams>,
}

/// Set the text decoration for a run of text.
#[derive(Debug, Clone)]
pub struct DecorationRun {
    /// The length of the run in utf-8 bytes.
    pub len: u32,

    /// The color for this run
    pub color: Hsla,

    /// The background color for this run
    pub background_color: Option<Hsla>,

    /// The underline style for this run
    pub underline: Option<UnderlineStyle>,

    /// The strikethrough style for this run
    pub strikethrough: Option<StrikethroughStyle>,
}

/// A line of text that has been shaped and decorated.
#[derive(Clone, Default, Debug, Deref, DerefMut)]
pub struct ShapedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<LineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: SmallVec<[DecorationRun; 32]>,
}

impl ShapedLine {
    /// Returns a forward-only cursor for this shaped line.
    pub fn cursor(&self) -> ShapedLineCursor<'_> {
        assert_eq!(
            self.len(),
            self.text.len(),
            "cannot split a shaped line with an adjusted length"
        );
        ShapedLineCursor {
            line: self,
            visual_glyphs: self.layout.reordered_glyphs(),
            byte_index: 0,
            run_index: 0,
            glyph_index: 0,
            decoration_index: 0,
            decoration_offset: 0,
            x_offset: PrecisePixels::ZERO,
        }
    }

    /// The length of the line in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len
    }

    /// The width of the shaped line in pixels.
    ///
    /// This is the glyph advance width computed by the text shaping system and is useful for
    /// incrementally advancing a "pen" when painting multiple fragments on the same row.
    pub fn width(&self) -> Pixels {
        self.layout.width
    }

    /// Override the len, useful if you're rendering text a
    /// as text b (e.g. rendering invisibles).
    pub fn with_len(mut self, len: usize) -> Self {
        let layout = self.layout.as_ref();
        self.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width: layout.width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs: layout.runs.clone(),
            len,
        });
        self
    }

    /// Paint the line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        self.paint_with_underline_handler(
            origin,
            line_height,
            align,
            align_width,
            window,
            cx,
            |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the line with a handler for each underline.
    pub fn paint_with_underline_handler(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
        mut paint_underline: impl FnMut(
            Range<usize>,
            Point<Pixels>,
            Pixels,
            &UnderlineStyle,
            &mut Window,
        ),
    ) -> Result<()> {
        let record = window.record_text(&self.text, self.layout.font_size);
        paint_line(
            self.layout
                .placed(line_height, align, align_width.unwrap_or(self.layout.width))
                .at(origin),
            &self.decoration_runs,
            record,
            window,
            &mut paint_underline,
        )
    }

    /// Paint the background of the line to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.layout
                .placed(line_height, align, align_width.unwrap_or(self.layout.width))
                .at(origin),
            &self.decoration_runs,
            window,
        )?;

        Ok(())
    }

    /// Split this shaped line at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` and `suffix` partition the glyphs by source byte. Each retains
    ///   its glyphs in paint order, with their visual advances packed together.
    /// - The suffix's byte indices are rebased to 0.
    /// - Decoration runs are partitioned at the boundary; a run that straddles it is
    ///   split into two with adjusted lengths.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (ShapedLine, ShapedLine) {
        let (left_layout, right_layout) = self.layout.split_at(byte_index);

        // Partition decoration runs. A run straddling the boundary is split into two.
        let mut left_decorations = SmallVec::new();
        let mut right_decorations = SmallVec::new();
        let mut decoration_offset = 0u32;
        let split_point = byte_index as u32;

        for decoration in &self.decoration_runs {
            let run_end = decoration_offset + decoration.len;

            if split_point != 0 && run_end <= split_point {
                left_decorations.push(decoration.clone());
            } else if decoration_offset >= split_point {
                right_decorations.push(decoration.clone());
            } else {
                let left_len = split_point - decoration_offset;
                let right_len = run_end - split_point;
                left_decorations.push(DecorationRun {
                    len: left_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
                right_decorations.push(DecorationRun {
                    len: right_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }

            decoration_offset = run_end;
        }

        // Split text
        let left_text = if byte_index == self.text.len() {
            self.text.clone()
        } else {
            SharedString::new(&self.text[..byte_index])
        };
        let right_text = if byte_index == 0 {
            self.text.clone()
        } else {
            SharedString::new(&self.text[byte_index..])
        };

        let left = ShapedLine {
            layout: Arc::new(left_layout),
            text: left_text,
            decoration_runs: left_decorations,
        };

        let right = ShapedLine {
            layout: Arc::new(right_layout),
            text: right_text,
            decoration_runs: right_decorations,
        };

        (left, right)
    }
}

/// Incrementally splits a [`ShapedLine`] at increasing UTF-8 byte boundaries.
///
/// Each piece preserves the original glyphs and decorations, rebased as in
/// [`ShapedLine::split_at`]. Glyphs are visited in source byte order and copied
/// once, with each piece emitted in paint order.
pub struct ShapedLineCursor<'a> {
    line: &'a ShapedLine,
    visual_glyphs: Option<Vec<VisualGlyph<'a>>>,
    byte_index: usize,
    run_index: usize,
    glyph_index: usize,
    decoration_index: usize,
    decoration_offset: u32,
    x_offset: PrecisePixels,
}

impl<'a> ShapedLineCursor<'a> {
    /// Takes the bytes since the previous boundary.
    ///
    /// Panics if the boundary precedes the previous one, exceeds the line's
    /// length, or falls inside a UTF-8 character.
    pub fn take_until(&mut self, byte_index: usize) -> ShapedLine {
        assert!(
            byte_index >= self.byte_index,
            "split boundary moved backwards"
        );
        assert!(
            byte_index <= self.line.len(),
            "split boundary exceeds line length"
        );
        assert!(
            self.line.text.is_char_boundary(byte_index),
            "split boundary is not a UTF-8 character boundary"
        );
        let previous_index = self.byte_index;
        let previous_x = self.x_offset;
        let (runs, width, next_x) = if let Some(glyphs) = &mut self.visual_glyphs {
            let start = self.glyph_index;
            self.glyph_index += glyphs[start..]
                .iter()
                .take_while(|cell| cell.glyph.index < byte_index)
                .count();
            let (runs, width) = self
                .line
                .layout
                .pack_visual_glyphs(&mut glyphs[start..self.glyph_index], previous_index);
            (runs, width.into(), previous_x + width)
        } else {
            let (runs, next_x) = self.take_ordered_runs(byte_index);
            (runs, next_x - Pixels::from(previous_x), next_x.into())
        };
        let mut decorations = SmallVec::new();
        while let Some(decoration) = self.line.decoration_runs.get(self.decoration_index)
            && byte_index != 0
            && (self.decoration_offset < byte_index as u32
                || (decoration.len == 0 && self.decoration_offset == byte_index as u32))
        {
            let end = self.decoration_offset + decoration.len;
            let start = self.decoration_offset.max(previous_index as u32);
            let len = end.min(byte_index as u32) - start;
            if len > 0 || decoration.len == 0 {
                decorations.push(DecorationRun {
                    len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }
            if end <= byte_index as u32 {
                self.decoration_index += 1;
                self.decoration_offset = end;
            } else {
                break;
            }
        }
        self.byte_index = byte_index;
        self.x_offset = next_x;
        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: self.line.layout.font_size,
                width,
                ascent: self.line.layout.ascent,
                descent: self.line.layout.descent,
                runs,
                len: byte_index - previous_index,
            }),
            text: SharedString::new(&self.line.text[previous_index..byte_index]),
            decoration_runs: decorations,
        }
    }

    fn take_ordered_runs(&mut self, byte_index: usize) -> (Vec<crate::ShapedRun>, Pixels) {
        let mut runs = Vec::new();
        let previous_x = self.x_offset();
        let mut next_x = self.line.layout.width;
        while let Some(run) = self.line.layout.runs.get(self.run_index) {
            let start = self.glyph_index;
            while let Some(glyph) = run.glyphs.get(self.glyph_index) {
                if glyph.index >= byte_index {
                    break;
                }
                self.glyph_index += 1;
            }
            let end = self.glyph_index;
            if start < end {
                runs.push(crate::ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[start..end]
                        .iter()
                        .map(|glyph| crate::ShapedGlyph {
                            id: glyph.id,
                            position: point(glyph.position.x - previous_x, glyph.position.y),
                            index: glyph.index - self.byte_index,
                            is_emoji: glyph.is_emoji,
                        })
                        .collect(),
                });
            }
            if let Some(glyph) = run.glyphs.get(self.glyph_index) {
                next_x = glyph.position.x;
                break;
            }
            self.run_index += 1;
            self.glyph_index = 0;
        }
        let next_x = if byte_index == 0 {
            Pixels::ZERO
        } else {
            next_x.clamp(previous_x, self.line.layout.width)
        };
        (runs, next_x)
    }

    /// Returns the cumulative advance of the pieces taken so far.
    pub fn x_offset(&self) -> Pixels {
        self.x_offset.into()
    }
}

impl LineLayout {
    /// Places this unwrapped line in a local alignment container.
    pub fn placed(&self, line_height: Pixels, align: TextAlign, width: Pixels) -> PlacedLine<'_> {
        PlacedLine::new(self, &[], &[], line_height, align, width)
    }

    /// Paint this layout to the window, using the given decoration runs to color
    /// glyphs and draw underlines and strikethroughs.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint`] for callers that
    /// hold a bare layout and track decorations themselves.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        paint_line(
            self.placed(line_height, align, align_width.unwrap_or(self.width))
                .at(origin),
            decoration_runs,
            None, // Its string isn't known.
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of this layout to the window, using the given
    /// decoration runs to determine background colors.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint_background`] for
    /// callers that hold a bare layout and track decorations themselves.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.placed(line_height, align, align_width.unwrap_or(self.width))
                .at(origin),
            decoration_runs,
            window,
        )
    }
}

/// A line of text that has been shaped, decorated, and wrapped by the text layout system.
#[derive(Default, Debug, Deref, DerefMut)]
pub struct WrappedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<WrappedLineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: Vec<DecorationRun>,
}

impl WrappedLine {
    /// The length of the underlying, unwrapped layout, in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len()
    }

    /// Paint this line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        let align_width = match bounds {
            Some(bounds) => Some(bounds.size.width),
            None => self.layout.wrap_width,
        };

        let align =
            self.faded_alignment(align, align_width, line_height, window.align_faded_text());
        let record = window.record_text(&self.text, self.layout.font_size());
        paint_line(
            self.placed(
                line_height,
                align,
                align_width.unwrap_or(self.unwrapped_layout.width),
            )
            .at(origin),
            &self.decoration_runs,
            record,
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of line of text to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        let align_width = match bounds {
            Some(bounds) => Some(bounds.size.width),
            None => self.layout.wrap_width,
        };

        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        let align =
            self.faded_alignment(align, align_width, line_height, window.align_faded_text());
        paint_line_background(
            self.placed(
                line_height,
                align,
                align_width.unwrap_or(self.unwrapped_layout.width),
            )
            .at(origin),
            &self.decoration_runs,
            window,
        )
    }

    /// Places the rows using their text to account for hanging spaces.
    pub fn placed(&self, line_height: Pixels, align: TextAlign, width: Pixels) -> PlacedLine<'_> {
        let placed = self.layout.placed(line_height, align, width);
        if !self.wrap_boundaries.is_empty()
            || self
                .wrap_width
                .is_some_and(|width| self.unwrapped_layout.width > width)
        {
            placed.with_text(&self.text)
        } else {
            placed
        }
    }

    pub(crate) fn faded_alignment(
        &self,
        align: TextAlign,
        width: Option<Pixels>,
        line_height: Pixels,
        align_fade: bool,
    ) -> TextAlign {
        if align == TextAlign::Left
            && align_fade
            && width.is_some_and(|width| self.size(line_height).width > width)
            && unicode_bidi::BidiInfo::new(&self.text, None)
                .paragraphs
                .first()
                .is_some_and(|paragraph| paragraph.level.is_rtl())
        {
            TextAlign::Right
        } else {
            align
        }
    }
}

struct DecorationCursor<'a> {
    runs: &'a [DecorationRun],
    index: usize,
    start: usize,
    end: usize,
}

impl<'a> DecorationCursor<'a> {
    fn new(runs: &'a [DecorationRun]) -> Self {
        Self {
            runs,
            index: 0,
            start: 0,
            end: runs.first().map_or(0, |run| run.len as usize),
        }
    }

    fn seek(&mut self, index: usize) -> Option<&'a DecorationRun> {
        while index < self.start {
            self.index -= 1;
            self.end = self.start;
            self.start -= self.runs[self.index].len as usize;
        }
        while index >= self.end && self.index < self.runs.len() {
            self.index += 1;
            self.start = self.end;
            self.end += self.runs.get(self.index).map_or(0, |run| run.len as usize);
        }
        self.runs.get(self.index)
    }
}

fn cap_baseline_offset(ascent: Pixels, descent: Pixels, cap: Pixels) -> Pixels {
    if cap.0.is_finite() && cap > Pixels::ZERO && cap <= ascent {
        (descent - (ascent - cap)) / 2.
    } else {
        Pixels::ZERO
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static DECORATION_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn has_glyph_decorations(run: &DecorationRun) -> bool {
    #[cfg(test)]
    DECORATION_CHECKS.set(DECORATION_CHECKS.get() + 1);
    run.underline.is_some() || run.strikethrough.is_some()
}

/// `record` is what [`Window::record_text`] returned for the line, or `None` if its string isn't
/// known.
fn paint_line(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    record: Option<usize>,
    window: &mut Window,
    paint_underline: &mut dyn FnMut(
        Range<usize>,
        Point<Pixels>,
        Pixels,
        &UnderlineStyle,
        &mut Window,
    ),
) -> Result<()> {
    window.paint_layer(|window| {
        let line_height = line.line_height;
        let mut decoration = DecorationCursor::new(decoration_runs);
        let mut has_line_decorations = None;
        let text_system = window.text_system().clone();
        for placed in line.rows() {
            let row = placed.row;
            let layout = row.layout;
            let start_x = row.start_x();
            let source_offset = row.shaping_source_offset();
            let padding_top = (line_height - layout.ascent - layout.descent) / 2.;
            let trim_offset = if window.text_trim() == TextTrim::Cap {
                layout.runs.first().map_or(Pixels::ZERO, |run| {
                    let cap = text_system.cap_height(run.font_id, layout.font_size);
                    cap_baseline_offset(layout.ascent, layout.descent, cap)
                })
            } else {
                Pixels::ZERO
            };
            let baseline_offset = point(Pixels::ZERO, padding_top + layout.ascent + trim_offset);
            let underline_y_offset =
                underline_y_offset(line_height, layout.ascent, layout.descent) + trim_offset;
            let bounds = Bounds::new(placed.origin, size(placed.alignment_width, line_height));
            let unit = window.enter_text_unit(bounds, true);
            window.set_text_fade_row(bounds);
            window.record_text_row(record, bounds);
            let content_mask = window.snapped_content_mask();
            let scale = window.scale_factor();
            let cull_glyph_runs = !bounds.scale(scale).intersects(&content_mask.bounds)
                && window.can_cull_glyph_runs();
            let mut current_underline = None;
            let mut current_strikethrough = None;
            let mut run_start = 0;
            let mut run_end = 0;
            let mut color = black();
            for (font_id, glyphs) in row.runs() {
                let skip_glyphs = cull_glyph_runs
                    && cull_glyph_run(
                        window,
                        glyphs,
                        placed.origin + baseline_offset,
                        start_x,
                        text_system.bounding_box(font_id, layout.font_size),
                        layout.font_size,
                        content_mask,
                    );
                if skip_glyphs
                    && !*has_line_decorations
                        .get_or_insert_with(|| decoration_runs.iter().any(has_glyph_decorations))
                {
                    continue;
                }
                let mut glyph_paint = None;
                for glyph in glyphs {
                    let glyph_origin = point(
                        placed.origin.x + (glyph.position.x - start_x),
                        placed.origin.y,
                    );
                    let index = source_offset + glyph.index;
                    let mut finished_underline: Option<(
                        Point<Pixels>,
                        UnderlineStyle,
                        Range<usize>,
                    )> = None;
                    let mut finished_strikethrough: Option<(Point<Pixels>, StrikethroughStyle)> =
                        None;
                    if index < run_start || index >= run_end {
                        let style_run = decoration.seek(index);
                        run_start = decoration.start;
                        run_end = decoration.end;

                        if let Some(style_run) = style_run {
                            let style_run_start = run_start;
                            let underline = style_run.underline.map(|mut style| {
                                style.color = Some(style.color.unwrap_or(style_run.color));
                                style
                            });
                            let strikethrough = style_run.strikethrough.map(|mut style| {
                                style.color = Some(style.color.unwrap_or(style_run.color));
                                style
                            });
                            if let Some((_, underline_style, underline_range)) =
                                &mut current_underline
                            {
                                if underline.as_ref() != Some(underline_style) {
                                    finished_underline = current_underline.take();
                                } else {
                                    underline_range.start = underline_range.start.min(run_start);
                                    underline_range.end = underline_range.end.max(run_end);
                                }
                            }
                            if let Some(underline) = underline {
                                current_underline.get_or_insert((
                                    point(glyph_origin.x, glyph_origin.y + underline_y_offset),
                                    underline,
                                    style_run_start..style_run_start + style_run.len as usize,
                                ));
                            }
                            if let Some((_, strikethrough_style)) = &mut current_strikethrough
                                && strikethrough.as_ref() != Some(strikethrough_style)
                            {
                                finished_strikethrough = current_strikethrough.take();
                            }
                            if let Some(strikethrough) = strikethrough {
                                current_strikethrough.get_or_insert((
                                    point(
                                        glyph_origin.x,
                                        glyph_origin.y
                                            + (((layout.ascent * 0.5) + baseline_offset.y) * 0.5),
                                    ),
                                    strikethrough,
                                ));
                            }

                            color = style_run.color;
                        } else {
                            run_end = usize::MAX;
                            finished_underline = current_underline.take();
                            finished_strikethrough = current_strikethrough.take();
                        }
                    }

                    if let Some((mut underline_origin, underline_style, underline_range)) =
                        finished_underline
                    {
                        underline_origin.x =
                            decoration_start(underline_origin.x, glyph_origin.x, layout.font_size);
                        paint_underline(
                            underline_range,
                            underline_origin,
                            glyph_origin.x - underline_origin.x,
                            &underline_style,
                            window,
                        );
                    }

                    if let Some((mut strikethrough_origin, strikethrough_style)) =
                        finished_strikethrough
                    {
                        strikethrough_origin.x = decoration_start(
                            strikethrough_origin.x,
                            glyph_origin.x,
                            layout.font_size,
                        );
                        window.paint_strikethrough(
                            strikethrough_origin,
                            glyph_origin.x - strikethrough_origin.x,
                            &strikethrough_style,
                        );
                    }

                    if !skip_glyphs {
                        let origin =
                            glyph_origin + baseline_offset + point(Pixels::ZERO, glyph.position.y);
                        let painted = if glyph.is_emoji {
                            window.paint_emoji_in_mask(
                                origin,
                                font_id,
                                glyph.id,
                                layout.font_size,
                                content_mask,
                            )
                        } else {
                            let (paint_color, paint) = glyph_paint.get_or_insert_with(|| {
                                (
                                    color,
                                    window.glyph_paint_style(font_id, layout.font_size, color),
                                )
                            });
                            if *paint_color != color {
                                *paint_color = color;
                                *paint = window.glyph_paint_style(font_id, layout.font_size, color);
                            }
                            window.paint_prepared_glyph(origin, glyph.id, content_mask, *paint)
                        };
                        if painted.is_err() {
                            window.exit_text_unit(unit);
                            return painted;
                        }
                    }
                }
            }
            let last_line_end_x = placed.origin.x + row.width();
            if let Some((mut underline_start, underline_style, underline_range)) =
                current_underline.take()
            {
                underline_start.x =
                    decoration_start(underline_start.x, last_line_end_x, layout.font_size);
                paint_underline(
                    underline_range,
                    underline_start,
                    last_line_end_x - underline_start.x,
                    &underline_style,
                    window,
                );
            }

            if let Some((mut strikethrough_start, strikethrough_style)) =
                current_strikethrough.take()
            {
                strikethrough_start.x =
                    decoration_start(strikethrough_start.x, last_line_end_x, layout.font_size);
                window.paint_strikethrough(
                    strikethrough_start,
                    last_line_end_x - strikethrough_start.x,
                    &strikethrough_style,
                );
            }
            window.exit_text_unit(unit);
        }
        Ok(())
    })
}

fn decoration_start(start: Pixels, end: Pixels, font_size: Pixels) -> Pixels {
    if start == end {
        start - font_size.half()
    } else {
        start
    }
}

fn cull_glyph_run(
    window: &mut Window,
    glyphs: &[ShapedGlyph],
    baseline: Point<Pixels>,
    start_x: Pixels,
    font_bounds: Bounds<Pixels>,
    font_size: Pixels,
    mask: ContentMask<ScaledPixels>,
) -> bool {
    let scale = window.scale_factor();
    if !scale.is_finite()
        || scale <= 0.
        || !font_size.0.is_finite()
        || font_size <= Pixels::ZERO
        || font_bounds.is_empty()
    {
        return false;
    }
    let mut min = glyphs[0].position;
    let mut max = min;
    for glyph in glyphs {
        let position = glyph.position;
        if glyph.is_emoji || !position.x.0.is_finite() || !position.y.0.is_finite() {
            return false;
        }
        min.x = min.x.min(position.x);
        min.y = min.y.min(position.y);
        max.x = max.x.max(position.x);
        max.y = max.y.max(position.y);
    }

    // Include either sign of the font bounds plus room for overhang, hinting and raster rounding.
    let pad = font_size * 2. + crate::px(4. / scale);
    let margin = point(
        font_bounds.left().abs().max(font_bounds.right().abs()) + pad,
        font_bounds.top().abs().max(font_bounds.bottom().abs()) + pad,
    );
    let row_offset = point(start_x, Pixels::ZERO);
    let bounds = Bounds::from_corners(
        baseline + (min - row_offset) - margin,
        baseline + (max - row_offset) + margin,
    );
    let scaled = bounds.scale(scale);
    if !scaled.top().0.is_finite()
        || !scaled.bottom().0.is_finite()
        || !scaled.left().0.is_finite()
        || !scaled.right().0.is_finite()
        || scaled.intersects(&mask.bounds)
    {
        return false;
    }
    window.record_clipped_paint_bounds(bounds);
    true
}

fn has_background(decoration_runs: &[DecorationRun]) -> bool {
    decoration_runs
        .iter()
        .any(|run| run.background_color.is_some())
}

fn paint_line_background(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    window: &mut Window,
) -> Result<()> {
    window.paint_layer(|window| {
        let line_height = line.line_height;
        let mut decoration = DecorationCursor::new(decoration_runs);
        for placed in line.rows() {
            let row = placed.row;
            let start_x = row.start_x();
            let source_offset = row.shaping_source_offset();
            let bounds = Bounds::new(placed.origin, size(placed.alignment_width, line_height));
            let unit = window.enter_text_unit(bounds, false);
            let mut current_background = None;
            let mut run_start = 0;
            let mut run_end = 0;
            for (_, glyphs) in row.runs() {
                for glyph in glyphs {
                    let glyph_origin = point(
                        placed.origin.x + (glyph.position.x - start_x),
                        placed.origin.y,
                    );
                    let index = source_offset + glyph.index;
                    let mut finished_background: Option<(Point<Pixels>, Hsla)> = None;
                    if index < run_start || index >= run_end {
                        let style_run = decoration.seek(index);
                        run_start = decoration.start;
                        run_end = decoration.end;

                        if let Some(style_run) = style_run {
                            if let Some((_, background_color)) = &mut current_background
                                && style_run.background_color.as_ref() != Some(background_color)
                            {
                                finished_background = current_background.take();
                            }
                            if let Some(run_background) = style_run.background_color {
                                current_background.get_or_insert((
                                    point(glyph_origin.x, glyph_origin.y),
                                    run_background,
                                ));
                            }
                        } else {
                            run_end = usize::MAX;
                            finished_background = current_background.take();
                        }
                    }

                    if let Some((mut background_origin, background_color)) = finished_background {
                        background_origin.x = decoration_start(
                            background_origin.x,
                            glyph_origin.x,
                            row.layout.font_size,
                        );
                        window.paint_quad(fill(
                            Bounds {
                                origin: background_origin,
                                size: size(glyph_origin.x - background_origin.x, line_height),
                            },
                            background_color,
                        ));
                    }
                }
            }
            if let Some((mut origin, color)) = current_background {
                let right = placed.origin.x + row.width();
                origin.x = decoration_start(origin.x, right, row.layout.font_size);
                window.paint_quad(fill(
                    Bounds::new(origin, size(right - origin.x, line_height)),
                    color,
                ));
            }
            window.exit_text_unit(unit);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, FontId, GlyphId, IntoElement, Render, ShapedGlyph, ShapedGlyphs,
        ShapedRun, Styled, TestAppContext, TextRun, Underline, canvas, font, hsla,
    };
    use crate::{WrapBoundary, px};
    use std::rc::Rc;

    #[test]
    fn wave4b2a_cap_trim_uses_only_valid_font_metrics() {
        assert_eq!(cap_baseline_offset(px(14.), px(4.), px(8.)), px(-1.));
        assert_eq!(cap_baseline_offset(px(14.), px(6.), px(12.)), px(2.));
        for cap in [0., -1., 15., f32::NAN, f32::INFINITY] {
            assert_eq!(cap_baseline_offset(px(14.), px(4.), px(cap)), px(0.));
        }
    }

    #[test]
    fn decorations_follow_logical_indices_in_visual_order() {
        let runs =
            [black(), hsla(0.5, 1., 0.5, 1.), hsla(0.8, 1., 0.5, 1.)].map(|color| DecorationRun {
                len: 2,
                color,
                background_color: Some(color),
                underline: None,
                strikethrough: None,
            });
        let mut cursor = DecorationCursor::new(&runs);
        for (index, run) in [(4, 2), (2, 1), (0, 0), (3, 1), (5, 2), (1, 0)] {
            assert_eq!(cursor.seek(index).unwrap().color, runs[run].color);
            assert_eq!(cursor.start..cursor.end, run * 2..(run + 1) * 2);
        }
    }

    #[test]
    fn visual_row_ranges_follow_bidi_wrap_boundaries() {
        let text = "\u{05d0}\u{05d1} \u{05d2}\u{05d3} \u{05d4}\u{05d5}";
        let background = Some(hsla(0.5, 1., 0.5, 1.));
        let underline = Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        });
        let runs = [
            TextRun {
                len: 2,
                ..Default::default()
            },
            TextRun {
                len: 10,
                background_color: background,
                underline,
                ..Default::default()
            },
            TextRun {
                len: 2,
                ..Default::default()
            },
        ];
        let system = crate::WindowTextSystem::new(Arc::new(crate::TextSystem::new(Arc::new(
            crate::NoopTextSystem::new(),
        ))));
        let width = px(30.);
        let lines = system
            .shape_text(text.into(), px(16.), &runs, Some(width), None)
            .unwrap();
        let line = &lines[0];
        let ranges: Vec<_> = line.rows().map(crate::VisualRow::source_range).collect();
        assert_eq!(ranges, [0..5, 5..10, 10..14]);
    }

    /// Helper: build a ShapedLine from glyph descriptors without the platform text system.
    /// Each glyph is described as (byte_index, x_position).
    fn make_shaped_line(
        text: &str,
        glyphs: &[(usize, f32)],
        width: f32,
        decorations: &[DecorationRun],
    ) -> ShapedLine {
        let shaped_glyphs = glyphs
            .iter()
            .map(|&(index, x)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(x), px(0.0)),
                index,
                is_emoji: false,
            })
            .collect();

        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(width),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![ShapedRun {
                    font_id: FontId(0),
                    glyphs: shaped_glyphs,
                }],
                len: text.len(),
            }),
            text: SharedString::new(text),
            decoration_runs: SmallVec::from(decorations.to_vec()),
        }
    }

    #[test]
    fn bidi_alignment_excludes_logical_trailing_spaces_on_the_visual_left() {
        use super::super::line_layout::BidiRow;
        use unicode_bidi::Level;

        let shaped = make_shaped_line(
            " \u{05d0}\u{05d1} ",
            &[(5, 0.), (3, 10.), (1, 20.), (0, 30.)],
            40.,
            &[],
        );
        let layout = Arc::into_inner(shaped.layout).unwrap();
        let empty = LineLayout::default();
        let rows = [BidiRow::new(0, layout, true, &[Level::rtl(); 6])];
        let origin = point(px(10.), px(20.));
        for (align, expected) in [
            (TextAlign::Left, px(10.)),
            (TextAlign::Center, px(20.)),
            (TextAlign::Right, px(30.)),
        ] {
            let placed = PlacedLine::new(&empty, &[], &rows, px(20.), align, px(50.))
                .with_text(&shaped.text)
                .at(origin);
            let row = placed.rows().next().unwrap();
            assert_eq!(row.origin.x + px(10.), expected, "{align:?}");
        }
    }

    #[test]
    fn right_aligned_single_row_keeps_trailing_spaces_that_fit() {
        let line = make_shaped_line("a  ", &[(0, 0.), (1, 10.), (2, 20.)], 30., &[]);
        let align_width = px(50.);
        let wrapped = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: line.layout,
                wrap_width: Some(align_width),
                ..Default::default()
            }),
            text: line.text,
            decoration_runs: Vec::new(),
        };
        let origin = point(px(10.), px(20.));
        let row = wrapped
            .placed(px(16.), TextAlign::Right, align_width)
            .at(origin)
            .rows()
            .next()
            .unwrap();
        assert_eq!(row.origin.x, px(30.));
    }

    #[test]
    fn test_hanging_spaces_do_not_count_in_a_row_width() {
        let glyphs: Vec<(usize, f32)> = (0..11).map(|ix| (ix, ix as f32 * 10.)).collect();
        // "Address bar" wrapped before "bar", so the first row ends with a space that hangs past a 75px room.
        let line = make_shaped_line("Address bar", &glyphs, 110., &[]);
        let boundaries = [WrapBoundary {
            run_ix: 0,
            glyph_ix: 8,
        }];
        let origin = point(px(10.), px(20.));
        for (align, first_row_x) in [
            (TextAlign::Left, 10.),
            (TextAlign::Center, 12.5),
            (TextAlign::Right, 15.),
        ] {
            let placed = PlacedLine::new(&line.layout, &boundaries, &[], px(16.), align, px(75.))
                .with_text(&line.text)
                .at(origin);
            let rows: Vec<_> = placed.rows().collect();
            assert_eq!(rows[0].origin.x, px(first_row_x), "{align:?}");
            assert_eq!(rows[0].alignment_width, px(70.));
            assert_eq!(rows[0].row.width(), px(80.));
            assert_eq!(rows[1].alignment_width, px(30.));
            assert_eq!(
                placed.position_for_index(8, crate::WrapAffinity::Upstream),
                Some(point(px(first_row_x + 80.), px(20.)))
            );
            assert_eq!(
                placed.position_for_index(8, crate::WrapAffinity::Downstream),
                Some(rows[1].origin)
            );
            assert_eq!(placed.index_for_position(rows[1].origin), Ok(8));
        }

        let trailing = make_shaped_line("Address ", &glyphs[..8], 80., &[]);
        let placed = trailing.layout.placed(px(16.), TextAlign::Right, px(75.));
        assert_eq!(
            placed
                .with_text(&trailing.text)
                .rows()
                .next()
                .unwrap()
                .alignment_width,
            px(70.)
        );
        assert_eq!(placed.rows().next().unwrap().alignment_width, px(80.));

        let indent = make_shaped_line("    ab", &glyphs[..6], 60., &[]);
        let boundaries = [
            WrapBoundary {
                run_ix: 0,
                glyph_ix: 2,
            },
            WrapBoundary {
                run_ix: 0,
                glyph_ix: 4,
            },
        ];
        let placed = PlacedLine::new(
            &indent.layout,
            &boundaries,
            &[],
            px(16.),
            TextAlign::Left,
            px(20.),
        )
        .with_text(&indent.text);
        assert_eq!(placed.rows().nth(1).unwrap().alignment_width, px(0.));
    }

    #[gpui::test]
    fn inherited_decoration_colors_coalesce_by_resolved_style(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let red = hsla(0., 1., 0.5, 1.);
            let explicit = DecorationRun {
                len: 1,
                color: red,
                background_color: None,
                underline: Some(UnderlineStyle {
                    color: Some(red),
                    thickness: px(1.),
                    ..Default::default()
                }),
                strikethrough: Some(StrikethroughStyle {
                    color: Some(red),
                    thickness: px(1.),
                }),
            };
            let inherited = DecorationRun {
                underline: explicit.underline.map(|style| UnderlineStyle {
                    color: None,
                    ..style
                }),
                strikethrough: explicit.strikethrough.map(|style| StrikethroughStyle {
                    color: None,
                    ..style
                }),
                ..explicit
            };
            let black_ink = DecorationRun {
                color: black(),
                ..inherited
            };
            let line = underline_test_line(
                "abcd",
                &[explicit.clone(), inherited, explicit, black_ink],
                false,
                window,
            );
            let mut spans = Vec::new();
            window.next_frame.scene.clear();
            line.paint_with_underline_handler(
                point(px(40.), px(10.)),
                px(20.),
                TextAlign::Left,
                None,
                window,
                cx,
                |range, _, _, style, _| spans.push((range, style.color)),
            )
            .unwrap();
            assert_eq!(spans, [(0..3, Some(red)), (3..4, Some(black()))]);
            assert_eq!(window.next_frame.scene.underlines.len(), 2);
        });
    }

    #[gpui::test]
    fn test_underline_handler_matches_default_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(hsla(0., 1., 0.5, 1.)),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                color: Some(hsla(0.5, 1., 0.5, 1.)),
                wavy: false,
                ..first_style
            };
            let fallback_style = UnderlineStyle {
                color: Some(black()),
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "aébcde",
                &[
                    decoration.clone(),
                    DecorationRun {
                        len: 2,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: None,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(UnderlineStyle {
                            color: None,
                            ..first_style
                        }),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                false,
                window,
            );
            assert_eq!(line.width(), px(48.));
            for origin_x in [-3.25, 0., 4.25] {
                for (align, align_width, offset) in [
                    (TextAlign::Left, None, 0.),
                    (TextAlign::Center, None, 0.),
                    (TextAlign::Right, None, 0.),
                    (TextAlign::Left, Some(px(96.)), 0.),
                    (TextAlign::Center, Some(px(96.)), 24.),
                    (TextAlign::Right, Some(px(96.)), 48.),
                ] {
                    let origin = point(px(origin_x), px(12.25));
                    let line_height = px(20.);
                    window.next_frame.scene.clear();
                    line.paint(origin, line_height, align, align_width, window, cx)
                        .unwrap();
                    let original = window.next_frame.scene.underlines.clone();
                    window.next_frame.scene.clear();
                    line.layout
                        .paint(
                            origin,
                            line_height,
                            align,
                            align_width,
                            &line.decoration_runs,
                            window,
                            cx,
                        )
                        .unwrap();
                    assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);

                    window.next_frame.scene.clear();
                    let mut strokes = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, window| {
                            strokes.push((range, origin, width, *style));
                            window.paint_underline(origin, width, style);
                        },
                    )
                    .unwrap();
                    let start = px(origin_x + offset);
                    let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                    assert_eq!(
                        strokes,
                        [
                            (0..3, point(start, y), px(16.), first_style),
                            (4..5, point(start + px(24.), y), px(8.), fallback_style),
                            (5..7, point(start + px(32.), y), px(16.), last_style),
                        ]
                    );
                    assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);

                    window.next_frame.scene.clear();
                    let mut captured = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, _| {
                            captured.push((range, origin, width, *style))
                        },
                    )
                    .unwrap();
                    assert_eq!(captured, strokes);
                    assert_eq!(window.next_frame.scene.underlines.len(), 0);
                }
            }
            for text in ["", "abc"] {
                let line = underline_test_line(text, &[], false, window);
                let mut calls = 0;
                line.paint_with_underline_handler(
                    point(px(4.), px(10.)),
                    px(20.),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                    |_, _, _, _, _| calls += 1,
                )
                .unwrap();
                assert_eq!(calls, 0);
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_reports_zero_advance_geometry(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                wavy: false,
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "ab",
                &[
                    decoration.clone(),
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                true,
                window,
            );
            let half_width = line.font_size.half();
            let origin = point(px(40.25), px(10.25));
            let line_height = px(20.);
            let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
            for (align, offset) in [
                (TextAlign::Left, 0.),
                (TextAlign::Center, 16.),
                (TextAlign::Right, 32.),
            ] {
                window.next_frame.scene.clear();
                line.paint(origin, line_height, align, Some(px(32.)), window, cx)
                    .unwrap();
                let original = window.next_frame.scene.underlines.clone();
                window.next_frame.scene.clear();
                let mut strokes = Vec::new();
                line.paint_with_underline_handler(
                    origin,
                    line_height,
                    align,
                    Some(px(32.)),
                    window,
                    cx,
                    |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let end = origin.x + px(offset);
                let start = point(end - half_width, y);
                let width = end - start.x;
                assert_eq!(
                    strokes,
                    [
                        (0..1, start, width, first_style),
                        (1..2, start, width, last_style),
                    ]
                );
                assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_matches_wrapped_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            for zero_advance in [false, true] {
                let line = underline_test_line(
                    "abcd",
                    &[DecorationRun {
                        len: 4,
                        color: black(),
                        background_color: None,
                        underline: Some(style),
                        strikethrough: None,
                    }],
                    zero_advance,
                    window,
                );
                let half_width = line.font_size.half();
                let origin = point(px(40.25), px(10.25));
                let line_height = px(20.);
                let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                let wrapped = WrappedLine {
                    layout: Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout,
                        wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                            run_ix: 0,
                            glyph_ix: 2,
                        }]),
                        wrap_width: Some(px(16.)),
                        bidi_rows: Vec::new(),
                    }),
                    text: line.text,
                    decoration_runs: line.decoration_runs.into_vec(),
                };
                window.next_frame.scene.clear();
                wrapped
                    .paint(origin, line_height, TextAlign::Left, None, window, cx)
                    .unwrap();
                let original = window.next_frame.scene.underlines.clone();
                window.next_frame.scene.clear();
                let mut strokes = Vec::new();
                paint_line(
                    wrapped
                        .placed(line_height, TextAlign::Left, px(16.))
                        .at(origin),
                    &wrapped.decoration_runs,
                    None,
                    window,
                    &mut |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let (start, width) = if zero_advance {
                    let start = origin.x - half_width;
                    (start, origin.x - start)
                } else {
                    (origin.x, px(16.))
                };
                assert_eq!(
                    strokes,
                    [
                        (0..4, point(start, y), width, style),
                        (0..4, point(start, y + line_height), width, style),
                    ]
                );
                assert_underline_primitives_eq(&window.next_frame.scene.underlines, &original);
            }
        });
    }

    #[test]
    fn test_split_at_invariants() {
        // Split "abcdef" at every possible byte index and verify structural invariants.
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[],
        );

        for i in 0..=6 {
            let (left, right) = line.split_at(i);

            assert_eq!(
                left.width() + right.width(),
                line.width(),
                "widths must sum at split={i}"
            );
            assert_eq!(
                left.len() + right.len(),
                line.len(),
                "lengths must sum at split={i}"
            );
            assert_eq!(
                format!("{}{}", left.text.as_ref(), right.text.as_ref()),
                "abcdef",
                "text must concatenate at split={i}"
            );
            assert_eq!(left.font_size, line.font_size, "font_size at split={i}");
            assert_eq!(right.ascent, line.ascent, "ascent at split={i}");
            assert_eq!(right.descent, line.descent, "descent at split={i}");
        }

        // Edge: split at 0 produces no left runs, full content on right
        let (left, right) = line.split_at(0);
        assert_eq!(left.runs.len(), 0);
        assert_eq!(right.runs[0].glyphs.len(), 6);

        // Edge: split at end produces full content on left, no right runs
        let (left, right) = line.split_at(6);
        assert_eq!(left.runs[0].glyphs.len(), 6);
        assert_eq!(right.runs.len(), 0);
    }

    #[test]
    fn test_split_at_glyph_rebasing() {
        // Two font runs (simulating a font fallback boundary at byte 3):
        //   run A (FontId 0): glyphs at bytes 0,1,2  positions 0,10,20
        //   run B (FontId 1): glyphs at bytes 3,4,5  positions 30,40,50
        // Successive splits simulate the incremental splitting done during wrap.
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(60.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(0),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(0.0), px(0.0)),
                                index: 0,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(10.0), px(0.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(20.0), px(0.0)),
                                index: 2,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(1),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(30.0), px(0.0)),
                                index: 3,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(40.0), px(0.0)),
                                index: 4,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(50.0), px(0.0)),
                                index: 5,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 6,
            }),
            text: "abcdef".into(),
            decoration_runs: SmallVec::new(),
        };

        // First split at byte 2 — mid-run in run A
        let (first, remainder) = line.split_at(2);
        assert_eq!(first.text.as_ref(), "ab");
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].font_id, FontId(0));

        // Remainder "cdef" should have two runs: tail of A (1 glyph) + all of B (3 glyphs)
        assert_eq!(remainder.text.as_ref(), "cdef");
        assert_eq!(remainder.runs.len(), 2);
        assert_eq!(remainder.runs[0].font_id, FontId(0));
        assert_eq!(remainder.runs[0].glyphs.len(), 1);
        assert_eq!(remainder.runs[0].glyphs[0].index, 0);
        assert_eq!(remainder.runs[0].glyphs[0].position.x, px(0.0));
        assert_eq!(remainder.runs[1].font_id, FontId(1));
        assert_eq!(remainder.runs[1].glyphs[0].index, 1);
        assert_eq!(remainder.runs[1].glyphs[0].position.x, px(10.0));

        // Second split at byte 2 within remainder — crosses the run boundary
        let (second, final_part) = remainder.split_at(2);
        assert_eq!(second.text.as_ref(), "cd");
        assert_eq!(final_part.text.as_ref(), "ef");
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(final_part.runs[0].glyphs[0].position.x, px(0.0));

        // Widths must sum across all three pieces
        assert_eq!(
            first.width() + second.width() + final_part.width(),
            line.width()
        );
    }

    #[test]
    fn test_split_at_decorations() {
        // Three decoration runs: red [0..2), green [2..5), blue [5..6).
        // Split at byte 3 — red goes entirely left, green straddles, blue goes entirely right.
        let red = Hsla {
            h: 0.0,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let green = Hsla {
            h: 0.3,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let blue = Hsla {
            h: 0.6,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };

        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[
                DecorationRun {
                    len: 2,
                    color: red,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 3,
                    color: green,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 1,
                    color: blue,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
            ],
        );

        let (left, right) = line.split_at(3);

        // Left: red(2) + green(1) — green straddled, left portion has len 1
        assert_eq!(left.decoration_runs.len(), 2);
        assert_eq!(left.decoration_runs[0].len, 2);
        assert_eq!(left.decoration_runs[0].color, red);
        assert_eq!(left.decoration_runs[1].len, 1);
        assert_eq!(left.decoration_runs[1].color, green);

        // Right: green(2) + blue(1) — green straddled, right portion has len 2
        assert_eq!(right.decoration_runs.len(), 2);
        assert_eq!(right.decoration_runs[0].len, 2);
        assert_eq!(right.decoration_runs[0].color, green);
        assert_eq!(right.decoration_runs[1].len, 1);
        assert_eq!(right.decoration_runs[1].color, blue);
    }

    struct UnderlineHandlerTestView(Rc<dyn Fn(&mut Window, &mut App)>);

    impl Render for UnderlineHandlerTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let paint = self.0.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    window.with_element_opacity(Some(0.5), |window| paint(window, cx));
                },
            )
            .size_full()
        }
    }

    fn test_underline_handler_at_scales(
        cx: &mut TestAppContext,
        paint: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let window = cx.add_window(move |_, _| UnderlineHandlerTestView(Rc::new(paint)));
        for scale in [1., 1.25, 1.5, 2., 3.] {
            cx.platform()
                .expect_window(window.into())
                .simulate_scale_factor_change(scale);
            cx.update_window(window.into(), |_, window, cx| window.draw(cx))
                .unwrap();
        }
    }

    fn underline_test_line(
        text: &str,
        decorations: &[DecorationRun],
        zero_advance: bool,
        window: &Window,
    ) -> ShapedLine {
        let mut line = window.text_system().shape_line(
            SharedString::new(text),
            px(16.),
            &[TextRun {
                len: text.len(),
                font: font("Lilex"),
                color: black(),
                ..TextRun::default()
            }],
            None,
        );
        line.decoration_runs = SmallVec::from(decorations.to_vec());
        with_glyph_advance(line, if zero_advance { px(0.) } else { px(8.) })
    }

    fn with_glyph_advance(mut line: ShapedLine, advance: Pixels) -> ShapedLine {
        let layout = &line.layout;
        let mut runs = layout.runs.clone();
        // Multiplied, not summed, like the shaper positions glyphs exactly.
        let mut glyph_count = 0;
        for position in runs.iter_mut().flat_map(|run| run.glyphs.positions_mut()) {
            position.x = advance * glyph_count as f32;
            glyph_count += 1;
        }
        let width = advance * glyph_count as f32;
        line.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs,
            len: layout.len,
        });
        line
    }

    fn assert_underline_primitives_eq(actual: &[Underline], expected: &[Underline]) {
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(actual.bounds, expected.bounds);
            assert_eq!(actual.content_mask, expected.content_mask);
            assert_eq!(actual.color, expected.color);
            assert_eq!(actual.thickness, expected.thickness);
            assert_eq!(actual.wavy, expected.wavy);
            assert_eq!(actual.order, expected.order);
            assert_eq!(actual.wave_thickness, expected.wave_thickness);
        }
    }

    #[gpui::test]
    fn test_underline_stays_on_its_glyph_on_long_lines(cx: &mut TestAppContext) {
        const GLYPHS: usize = 20_000;
        let advance = px(8.1);
        // Scrolled far right, where an f32 steps by 1/64 px: summing the glyph steps drifts.
        let origin = point(px(100_000.), px(0.));
        test_underline_handler_at_scales(cx, move |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: false,
            };
            let plain = DecorationRun {
                len: GLYPHS as u32 - 1,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let underlined = DecorationRun {
                len: 1,
                underline: Some(style),
                ..plain
            };
            let line =
                underline_test_line(&"a".repeat(GLYPHS), &[plain, underlined], false, window);
            let line = with_glyph_advance(line, advance);
            let last_glyph_x = line.layout.runs[0].glyphs[GLYPHS - 1].position.x;

            let mut underline_x = None;
            line.paint_with_underline_handler(
                origin,
                px(20.),
                TextAlign::Left,
                None,
                window,
                cx,
                |_, start, _, _, _| underline_x = Some(start.x),
            )
            .unwrap();

            assert_eq!(underline_x, Some(origin.x + last_glyph_x));
        });
    }

    #[test]
    fn test_cursor_preserves_shaping_metadata_across_runs() {
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(50.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(3),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(11),
                                position: point(px(0.0), px(1.0)),
                                index: 0,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(12),
                                position: point(px(17.0), px(1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(13),
                                position: point(px(19.0), px(-1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(8),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(21),
                                position: point(px(25.0), px(1.0)),
                                index: 5,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(22),
                                position: point(px(41.0), px(1.0)),
                                index: 7,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 10,
            }),
            text: "a😀bcdef".into(),
            decoration_runs: SmallVec::new(),
        };
        let mut cursor = line.cursor();
        let first = cursor.take_until(5);
        assert_eq!(first.text.as_ref(), "a😀");
        assert_eq!(first.runs[0].font_id, FontId(3));
        assert_eq!(first.runs[0].glyphs[0].id, GlyphId(11));
        assert!(first.runs[0].glyphs[0].is_emoji);
        assert_eq!(first.runs[0].glyphs[1].index, 1);
        assert_eq!(first.runs[0].glyphs[1].position, point(px(17.0), px(1.0)));
        assert_eq!(first.runs[0].glyphs.len(), 3);
        assert_eq!(first.runs[0].glyphs[2].index, 1);
        assert_eq!(first.runs[0].glyphs[2].position, point(px(19.0), px(-1.0)));
        assert_eq!(cursor.x_offset(), px(25.0));

        let second = cursor.take_until(7);
        assert_eq!(second.text.as_ref(), "bc");
        assert_eq!(second.runs[0].font_id, FontId(8));
        assert_eq!(second.runs[0].glyphs[0].id, GlyphId(21));
        assert_eq!(second.runs[0].glyphs[0].index, 0);
        assert_eq!(second.runs[0].glyphs[0].position, point(px(0.0), px(1.0)));
        assert_eq!(cursor.x_offset(), px(41.0));

        let final_part = cursor.take_until(10);
        assert_eq!(final_part.text.as_ref(), "def");
        assert_eq!(final_part.runs[0].font_id, FontId(8));
        assert_eq!(final_part.runs[0].glyphs[0].id, GlyphId(22));
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(
            final_part.runs[0].glyphs[0].position,
            point(px(0.0), px(1.0))
        );
    }

    #[test]
    fn test_split_at_descending_glyph_indices() {
        // A right-to-left run is shaped in visual order, so its byte indices descend.
        let line = make_shaped_line(
            "abcdef",
            &[
                (5, 0.0),
                (4, 10.0),
                (3, 20.0),
                (2, 30.0),
                (1, 40.0),
                (0, 50.0),
            ],
            60.0,
            &[],
        );

        for split in 0..=6 {
            let (left, right) = line.split_at(split);
            assert_eq!(left.width(), px(10.) * split, "prefix at split={split}");
            assert_eq!(right.width(), px(10.) * (6 - split));
            for piece in [&left, &right] {
                for (visual_index, glyph) in
                    piece.runs.iter().flat_map(|run| &run.glyphs).enumerate()
                {
                    assert_eq!(glyph.position.x, px(10.) * visual_index, "split={split}");
                }
            }

            let left_indices: Vec<usize> = left
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();
            let right_indices: Vec<usize> = right
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();

            assert!(
                left_indices.iter().all(|index| *index < split),
                "left glyphs must precede split={split}: {left_indices:?}"
            );
            assert!(
                right_indices.iter().all(|index| *index < 6 - split),
                "right glyphs must be rebased below {} at split={split}: {right_indices:?}",
                6 - split
            );
            assert_eq!(
                left_indices.len() + right_indices.len(),
                6,
                "every glyph must land in exactly one half at split={split}"
            );
            assert_eq!(left.width() + right.width(), line.width());
        }

        let mut cursor = line.cursor();
        for boundary in 1..=line.len() {
            let piece = cursor.take_until(boundary);
            assert_eq!(piece.width(), px(10.));
            assert_eq!(piece.runs[0].glyphs[0].position.x, Pixels::ZERO);
            assert_eq!(cursor.x_offset(), px(10.) * boundary);
        }
    }

    #[test]
    fn test_cursor_preserves_existing_visual_order_splitting() {
        let line = make_shaped_line("abc", &[(0, 0.0), (2, 10.0), (1, 20.0)], 30.0, &[]);
        let mut cursor = line.cursor();
        for boundary in [0, 1, 2, 3] {
            assert!(
                cursor.take_until(boundary).width() >= Pixels::ZERO,
                "negative width at byte {boundary}"
            );
        }

        let mut cursor = line.cursor();
        let mut remainder = line.clone();
        let mut previous_boundary = 0;
        for (boundary, width) in [(0, 0.), (1, 10.), (1, 0.), (2, 10.), (3, 10.), (3, 0.)] {
            let (expected, rest) = remainder.split_at(boundary - previous_boundary);
            let actual = cursor.take_until(boundary);
            assert_eq!(actual.width(), px(width), "piece ending at byte {boundary}");
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.width(), expected.width());
            assert_eq!(actual.runs.len(), expected.runs.len());
            for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                assert_eq!(actual.font_id, expected.font_id);
                assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                    assert_eq!(actual.id, expected.id);
                    assert_eq!(actual.index, expected.index);
                    assert_eq!(actual.position, expected.position);
                }
            }
            assert_eq!(cursor.x_offset(), px(10.) * boundary);
            remainder = rest;
            previous_boundary = boundary;
        }
    }

    #[test]
    fn test_cursor_partitions_one_decoration_across_three_chunks() {
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[DecorationRun {
                len: 6,
                color: Hsla {
                    h: 0.2,
                    s: 0.4,
                    l: 0.6,
                    a: 1.0,
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
        );
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(2).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(4).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(6).decoration_runs[0].len, 2);
    }

    #[test]
    fn test_cursor_matches_successive_splits_at_ordered_boundaries() {
        let decorations: Vec<_> = [0, 2, 0, 3, 1]
            .into_iter()
            .map(|len| DecorationRun {
                len,
                color: Hsla {
                    h: len as f32 / 10.0,
                    s: 0.5,
                    l: 0.5,
                    a: 1.0,
                },
                background_color: Some(black()),
                underline: None,
                strikethrough: None,
            })
            .collect();
        let line = make_shaped_line(
            "abcdef",
            &[(0, 5.0), (0, 5.0), (2, 15.0), (4, 25.0), (5, 35.0)],
            45.0,
            &decorations,
        );
        for first in 0..=line.len() {
            for second in first..=line.len() {
                let mut cursor = line.cursor();
                let mut remainder = line.clone();
                let mut previous_boundary = 0;
                let mut total_width = px(0.0);
                let mut text = String::new();
                for boundary in [first, second, line.len(), line.len()] {
                    let (expected, rest) = remainder.split_at(boundary - previous_boundary);
                    let actual = cursor.take_until(boundary);
                    assert_eq!(actual.text, expected.text);
                    assert_eq!(actual.len(), expected.len());
                    assert_eq!(actual.width(), expected.width());
                    assert_eq!(actual.runs.len(), expected.runs.len());
                    for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                        assert_eq!(actual.font_id, expected.font_id);
                        assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                        for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                            assert_eq!(actual.id, expected.id);
                            assert_eq!(actual.index, expected.index);
                            assert_eq!(actual.position, expected.position);
                        }
                    }
                    assert_eq!(actual.decoration_runs.len(), expected.decoration_runs.len());
                    for (actual, expected) in
                        actual.decoration_runs.iter().zip(&expected.decoration_runs)
                    {
                        assert_eq!(actual.len, expected.len);
                        assert_eq!(actual.color, expected.color);
                        assert_eq!(actual.background_color, expected.background_color);
                    }
                    total_width += actual.width();
                    text.push_str(&actual.text);
                    remainder = rest;
                    previous_boundary = boundary;
                }
                assert_eq!(total_width, line.width());
                assert_eq!(text, line.text.as_ref());
            }
        }
    }

    #[test]
    fn test_cursor_empty_chunks_and_repeated_boundaries() {
        let line = make_shaped_line("ab", &[(0, 5.0), (1, 15.0)], 20.0, &[]);
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(1).text.as_ref(), "a");
        assert_eq!(cursor.take_until(2).text.as_ref(), "b");
        assert_eq!(cursor.take_until(2).text.as_ref(), "");
        let empty = make_shaped_line("", &[], 0.0, &[]);
        let piece = empty.cursor().take_until(0);
        assert!(piece.text.is_empty());
        assert!(piece.runs.is_empty());
        assert_eq!(piece.width(), px(0.0));
    }

    #[test]
    fn test_cursor_rejects_invalid_boundaries() {
        let line = make_shaped_line("é", &[(0, 0.0)], 10.0, &[]);
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(1);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        cursor.take_until(2);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(0);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(3);
            }))
            .is_err()
        );
    }
}
