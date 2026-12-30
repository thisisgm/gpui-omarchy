use crate::{
    FontId, GlyphId, Pixels, PlatformTextSystem, Point, PrecisePixels, SharedString, Size,
    TextAlign, point, px,
};
use gpui_util::collections::FxHashMap;

use smallvec::SmallVec;
use std::{
    borrow::Borrow,
    cell::RefCell,
    cmp,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::line_wrapper::{break_at, line_breaks};
use unicode_bidi::{BidiClass, BidiInfo, Level};
use unicode_linebreak::BreakOpportunity;
use unicode_segmentation::UnicodeSegmentation;

/// A laid out and styled line of text
#[derive(Default, Debug)]
pub struct LineLayout {
    /// The font size for this line
    pub font_size: Pixels,
    /// The width of the line
    pub width: Pixels,
    /// The ascent of the line
    pub ascent: Pixels,
    /// The descent of the line
    pub descent: Pixels,
    /// The shaped runs that make up this line
    pub runs: Vec<ShapedRun>,
    /// The length of the line in utf-8 bytes
    pub len: usize,
}

/// A run of text that has been shaped .
#[derive(Debug, Clone)]
pub struct ShapedRun {
    /// The font id for this run
    pub font_id: FontId,
    /// The glyphs that make up this run
    pub glyphs: ShapedGlyphs,
}

/// Glyphs in paint order, with the order of their source byte indices recorded.
#[derive(Clone, Debug, Default)]
pub struct ShapedGlyphs {
    glyphs: Vec<ShapedGlyph>,
    order: GlyphIndexOrder,
}

/// Order of source byte indices when visiting glyphs in paint order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GlyphIndexOrder {
    /// The sequence is empty or all indices are equal.
    #[default]
    Constant,
    /// Indices never decrease, and at least one pair increases.
    Ascending,
    /// Indices never increase, and at least one pair decreases.
    Descending,
    /// Indices both increase and decrease.
    Unordered,
}

impl GlyphIndexOrder {
    fn between(first: usize, second: usize) -> Self {
        match first.cmp(&second) {
            cmp::Ordering::Less => Self::Ascending,
            cmp::Ordering::Equal => Self::Constant,
            cmp::Ordering::Greater => Self::Descending,
        }
    }

    fn combine(self, other: Self) -> Self {
        use GlyphIndexOrder::{Ascending, Constant, Descending, Unordered};
        match (self, other) {
            (Constant, order) | (order, Constant) => order,
            (Ascending, Ascending) => Ascending,
            (Descending, Descending) => Descending,
            (Ascending, Descending | Unordered)
            | (Descending, Ascending | Unordered)
            | (Unordered, Ascending | Descending | Unordered) => Unordered,
        }
    }
}

impl ShapedGlyphs {
    /// Reuse a glyph buffer, scanning its indices in paint order to classify their order.
    pub fn from_vec(glyphs: Vec<ShapedGlyph>) -> Self {
        let mut order = GlyphIndexOrder::Constant;
        for pair in glyphs.windows(2) {
            order = order.combine(GlyphIndexOrder::between(pair[0].index, pair[1].index));
            if order == GlyphIndexOrder::Unordered {
                break;
            }
        }
        Self { glyphs, order }
    }

    /// Create an empty sequence with room for at least `capacity` glyphs.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            glyphs: Vec::with_capacity(capacity),
            order: GlyphIndexOrder::Constant,
        }
    }

    /// Recover the glyph buffer for edits that may change its order.
    pub fn into_vec(self) -> Vec<ShapedGlyph> {
        self.glyphs
    }

    pub(crate) fn positions_mut(&mut self) -> impl Iterator<Item = &mut Point<Pixels>> {
        self.glyphs.iter_mut().map(|glyph| &mut glyph.position)
    }

    /// Append a glyph in paint order.
    pub fn push(&mut self, glyph: ShapedGlyph) {
        if let Some(last) = self.last() {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, glyph.index));
        }
        self.glyphs.push(glyph);
    }

    /// Move another sequence of glyphs onto the end of this one.
    pub fn append(&mut self, other: &mut Self) {
        if let (Some(last), Some(first)) = (self.last(), other.first()) {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, first.index));
        }
        self.order = self.order.combine(std::mem::take(&mut other.order));
        self.glyphs.append(&mut other.glyphs);
    }

    /// Move a segment's glyphs into the coordinate space of its containing line.
    pub fn translate(&mut self, text_offset: usize, x_offset: Pixels) {
        for glyph in &mut self.glyphs {
            glyph.index += text_offset;
            glyph.position.x += x_offset;
        }
    }

    fn split_at_index(&self, byte_index: usize, x_offset: Pixels) -> (Self, Self) {
        let rebase = |glyph: &ShapedGlyph| ShapedGlyph {
            index: glyph.index - byte_index,
            position: point(glyph.position.x - x_offset, glyph.position.y),
            ..*glyph
        };
        let (left, right) = match self.order {
            GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending => {
                self.split_at(self.partition_point(|glyph| glyph.index < byte_index))
            }
            GlyphIndexOrder::Descending => {
                let (right, left) =
                    self.split_at(self.partition_point(|glyph| glyph.index >= byte_index));
                (left, right)
            }
            GlyphIndexOrder::Unordered => {
                let mut left = Self::default();
                let mut right = Self::default();
                for glyph in self.iter() {
                    if glyph.index < byte_index {
                        left.push(glyph.clone());
                    } else {
                        right.push(rebase(glyph));
                    }
                }
                return (left, right);
            }
        };
        let order = |slice: &[ShapedGlyph]| {
            if slice.first().map(|g| g.index) == slice.last().map(|g| g.index) {
                GlyphIndexOrder::Constant
            } else {
                self.order
            }
        };
        (
            Self {
                glyphs: left.to_vec(),
                order: order(left),
            },
            Self {
                glyphs: right.iter().map(rebase).collect(),
                order: order(right),
            },
        )
    }

    fn glyph_at_or_after(&self, index: usize) -> Option<&ShapedGlyph> {
        let first = self.first()?;
        match self.order {
            GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending => {
                if first.index >= index {
                    Some(first)
                } else {
                    self.get(self.partition_point(|glyph| glyph.index < index))
                }
            }
            GlyphIndexOrder::Descending => {
                let end = self.partition_point(|glyph| glyph.index >= index);
                let next_index = self.get(end.checked_sub(1)?)?.index;
                self.get(self[..end].partition_point(|glyph| glyph.index > next_index))
            }
            GlyphIndexOrder::Unordered => self
                .iter()
                .filter(|glyph| glyph.index >= index)
                .min_by_key(|glyph| glyph.index),
        }
    }
}

impl std::ops::Deref for ShapedGlyphs {
    type Target = [ShapedGlyph];

    fn deref(&self) -> &Self::Target {
        &self.glyphs
    }
}

impl FromIterator<ShapedGlyph> for ShapedGlyphs {
    fn from_iter<T: IntoIterator<Item = ShapedGlyph>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let mut result = Self::with_capacity(iter.size_hint().0);
        for glyph in iter {
            result.push(glyph);
        }
        result
    }
}

impl<'a> IntoIterator for &'a ShapedGlyphs {
    type Item = &'a ShapedGlyph;
    type IntoIter = std::slice::Iter<'a, ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for ShapedGlyphs {
    type Item = ShapedGlyph;
    type IntoIter = std::vec::IntoIter<ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.glyphs.into_iter()
    }
}

/// A single glyph, ready to paint.
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    /// The ID for this glyph, as determined by the text system.
    pub id: GlyphId,

    /// The position of this glyph in its containing line.
    pub position: Point<Pixels>,

    /// The index of this glyph in the original text.
    pub index: usize,

    /// Whether this glyph is an emoji
    pub is_emoji: bool,
}

pub(super) struct VisualGlyph<'a> {
    pub(super) glyph: &'a ShapedGlyph,
    run_index: usize,
    paint_index: usize,
    start_x: Pixels,
    end_x: Pixels,
}

#[inline]
fn nearest_cluster_index<'a>(
    mut glyphs: impl Iterator<Item = &'a ShapedGlyph>,
    x: Pixels,
    end: Pixels,
    end_index: usize,
) -> Option<usize> {
    let mut previous = glyphs.next()?;
    if x <= previous.position.x {
        return Some(previous.index);
    }
    for glyph in glyphs {
        if glyph.index == previous.index {
            continue;
        }
        if glyph.position.x >= x {
            return Some(if glyph.position.x - x < x - previous.position.x {
                glyph.index
            } else {
                previous.index
            });
        }
        previous = glyph;
    }
    Some(if x - previous.position.x < end - x {
        previous.index
    } else {
        end_index
    })
}

impl LineLayout {
    #[inline]
    fn index_for_single_row(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        closest: bool,
    ) -> Result<usize, usize> {
        if position.y.0 < 0. {
            return Err(0);
        }
        if (line_height.0 > 0. && position.y.0 >= line_height.0) || position.x.0 >= self.width.0 {
            return Err(self.len);
        }
        if position.x.0 < 0. {
            return Err(0);
        }
        if closest {
            Ok(self.closest_index_for_x(position.x))
        } else {
            self.index_for_x(position.x).ok_or(self.len)
        }
    }

    /// The distance from the top of a line of the given height to the baseline its glyphs
    /// are painted on.
    pub(crate) fn baseline_offset(&self, line_height: Pixels) -> Pixels {
        let padding_top = (line_height - self.ascent - self.descent) / 2.;
        padding_top + self.ascent
    }

    /// The index for the character at the given x coordinate
    #[inline]
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x.0 >= self.width.0 {
            None
        } else {
            for run in self.runs.iter().rev() {
                for glyph in run.glyphs.iter().rev() {
                    if glyph.position.x.0 <= x.0 {
                        return Some(glyph.index);
                    }
                }
            }
            Some(0)
        }
    }

    /// closest_index_for_x returns the character boundary closest to the given x coordinate
    /// (e.g. to handle aligning up/down arrow keys)
    #[inline]
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        nearest_cluster_index(
            self.runs.iter().flat_map(|run| &run.glyphs),
            x,
            self.width,
            self.len,
        )
        .unwrap_or(0)
    }

    /// The x position of the character at the given index
    #[inline]
    pub fn x_for_index(&self, index: usize) -> Pixels {
        self.glyph_at_or_after(index)
            .map_or(self.width, |(glyph, _)| glyph.position.x)
    }

    /// The corresponding Font at the given index
    pub fn font_id_for_index(&self, index: usize) -> Option<FontId> {
        self.glyph_at_or_after(index).map(|(_, font_id)| font_id)
    }

    #[inline]
    fn glyph_at_or_after(&self, index: usize) -> Option<(&ShapedGlyph, FontId)> {
        let mut next_glyph: Option<(&ShapedGlyph, FontId)> = None;
        for run in &self.runs {
            if let Some(glyph) = run.glyphs.glyph_at_or_after(index) {
                if glyph.index == index {
                    return Some((glyph, run.font_id));
                }
                if next_glyph.is_none_or(|(next, _)| glyph.index < next.index) {
                    next_glyph = Some((glyph, run.font_id));
                }
            }
        }
        next_glyph
    }

    /// Index reordered glyphs once so successive splits only visit the glyphs they take.
    pub(super) fn reordered_glyphs(&self) -> Option<Vec<VisualGlyph<'_>>> {
        let mut previous_index = 0;
        if self.runs.iter().all(|run| {
            let Some(first) = run.glyphs.first() else {
                return true;
            };
            let ordered = matches!(
                run.glyphs.order,
                GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending
            ) && first.index >= previous_index;
            previous_index = run.glyphs.last().unwrap().index;
            ordered
        }) {
            return None;
        }

        let glyphs = self
            .runs
            .iter()
            .enumerate()
            .flat_map(|(run_index, run)| run.glyphs.iter().map(move |glyph| (run_index, glyph)))
            .enumerate();
        let mut glyphs = glyphs.peekable();
        let mut start_x = Pixels::ZERO;
        let mut visual = Vec::new();
        while let Some((paint_index, (run_index, glyph))) = glyphs.next() {
            let end_x = glyphs
                .peek()
                .map_or(self.width, |(_, (_, next))| next.position.x)
                .clamp(start_x, self.width);
            visual.push(VisualGlyph {
                glyph,
                run_index,
                paint_index,
                start_x,
                end_x,
            });
            start_x = end_x;
        }
        if visual
            .iter()
            .rev()
            .is_sorted_by_key(|cell| cell.glyph.index)
        {
            visual.reverse();
        } else {
            visual.sort_unstable_by_key(|cell| cell.glyph.index);
        }
        Some(visual)
    }

    /// Pack the selected visual advances into one fragment, retaining paint order.
    pub(super) fn pack_visual_glyphs(
        &self,
        glyphs: &mut [VisualGlyph<'_>],
        start_byte: usize,
    ) -> (Vec<ShapedRun>, PrecisePixels) {
        if glyphs
            .iter()
            .rev()
            .is_sorted_by_key(|cell| cell.paint_index)
        {
            glyphs.reverse();
        } else {
            glyphs.sort_unstable_by_key(|cell| cell.paint_index);
        }
        let mut runs: Vec<ShapedRun> = Vec::new();
        let mut last_run_index = None;
        let mut width = PrecisePixels::ZERO;
        for cell in glyphs {
            if last_run_index != Some(cell.run_index) {
                runs.push(ShapedRun {
                    font_id: self.runs[cell.run_index].font_id,
                    glyphs: ShapedGlyphs::default(),
                });
                last_run_index = Some(cell.run_index);
            }
            let mut glyph = cell.glyph.clone();
            glyph.index -= start_byte;
            let start_x = PrecisePixels::from(cell.start_x);
            let glyph_offset = PrecisePixels::from(glyph.position.x) - start_x;
            glyph.position.x = (width + glyph_offset).into();
            runs.last_mut().unwrap().glyphs.push(glyph);
            width += PrecisePixels::from(cell.end_x) - start_x;
        }
        (runs, width)
    }

    /// Split this layout at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` and `suffix` partition the glyphs by source byte. Each retains
    ///   its glyphs in paint order, with their visual advances packed together.
    /// - The suffix's byte indices are rebased to 0.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        let (left_runs, left_width, right_runs) = if byte_index == 0 {
            (Vec::new(), Pixels::ZERO, self.runs.clone())
        } else if let Some(mut glyphs) = self.reordered_glyphs() {
            let boundary = glyphs.partition_point(|cell| cell.glyph.index < byte_index);
            let (left, right) = glyphs.split_at_mut(boundary);
            let (left, left_width) = self.pack_visual_glyphs(left, 0);
            let (right, _) = self.pack_visual_glyphs(right, byte_index);
            (left, left_width.into(), right)
        } else {
            self.split_ordered_runs(byte_index)
        };

        let left = LineLayout {
            font_size: self.font_size,
            width: left_width,
            ascent: self.ascent,
            descent: self.descent,
            runs: left_runs,
            len: byte_index,
        };

        let right = LineLayout {
            font_size: self.font_size,
            width: self.width - left_width,
            ascent: self.ascent,
            descent: self.descent,
            runs: right_runs,
            len: self.len - byte_index,
        };

        (left, right)
    }

    fn split_ordered_runs(&self, byte_index: usize) -> (Vec<ShapedRun>, Pixels, Vec<ShapedRun>) {
        let x_offset = self
            .runs
            .iter()
            .find_map(|run| run.glyphs.glyph_at_or_after(byte_index))
            .map_or(self.width, |glyph| glyph.position.x)
            .clamp(Pixels::ZERO, self.width);

        // Partition glyph runs. A single run may contribute glyphs to both halves.
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let (left_glyphs, right_glyphs) = run.glyphs.split_at_index(byte_index, x_offset);

            if !left_glyphs.is_empty() {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: left_glyphs,
                });
            }

            if !right_glyphs.is_empty() {
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: right_glyphs,
                });
            }
        }

        (left_runs, x_offset, right_runs)
    }

    fn compute_wrap_boundaries(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let mut boundaries = SmallVec::new();
        let max_breaks = max_lines.map_or(usize::MAX, |lines| lines.saturating_sub(1));
        if max_breaks == 0
            || (self.width <= wrap_width
                && !line_breaks(text)
                    .any(|(ix, kind)| ix < text.len() && kind == BreakOpportunity::Mandatory))
        {
            return boundaries;
        }

        let mut glyphs: SmallVec<[_; 32]> = self
            .runs
            .iter()
            .enumerate()
            .flat_map(|(run_ix, run)| {
                run.glyphs
                    .iter()
                    .enumerate()
                    .map(move |(glyph_ix, glyph)| (WrapBoundary { run_ix, glyph_ix }, glyph))
            })
            .filter(|&(_, glyph)| glyph.index < text.len())
            .collect();

        // Take each advance from visual x order, then walk clusters in logical order.
        if !glyphs.is_sorted_by(|a, b| a.1.position.x <= b.1.position.x) {
            glyphs.sort_by(|a, b| f32::from(a.1.position.x).total_cmp(&f32::from(b.1.position.x)));
        }
        let mut clusters: SmallVec<[_; 32]> = glyphs
            .iter()
            .enumerate()
            .map(|(ix, &(boundary, glyph))| {
                let next_x = glyphs
                    .get(ix + 1)
                    .map_or(self.width, |(_, next)| next.position.x);
                (
                    glyph.index,
                    boundary,
                    (next_x - glyph.position.x).max(Pixels::ZERO),
                )
            })
            .collect();
        if !clusters.is_sorted_by_key(|cluster| cluster.0) {
            clusters.sort_unstable_by_key(|cluster| cluster.0);
        }

        let mut graphemes = text.grapheme_indices(true).peekable();
        let mut opportunities = line_breaks(text).peekable();
        let mut clusters = clusters.into_iter().peekable();
        let mut width = Pixels::ZERO;
        let mut last_wrap = 0;
        let mut candidate = None;
        let mut last_non_space = None;

        while let Some((index, boundary, mut advance)) = clusters.next() {
            while graphemes.peek().is_some_and(|&(start, _)| start < index) {
                graphemes.next();
            }
            let can_split = graphemes.peek().is_some_and(|&(start, _)| start == index);
            let limit = if can_split {
                let (_, grapheme) = graphemes.next().unwrap();
                index + grapheme.len()
            } else {
                index + 1
            };
            while let Some((_, _, next_advance)) = clusters.next_if(|cluster| cluster.0 < limit) {
                advance += next_advance;
            }

            let opportunity = break_at(&mut opportunities, index);
            let mandatory = opportunity == Some(BreakOpportunity::Mandatory);
            if opportunity.is_some() && last_non_space.is_some_and(|last| last >= last_wrap) {
                candidate = Some((index, boundary, width));
            }
            let is_space = text[index..].starts_with(' ');
            if !is_space {
                last_non_space = Some(index);
            }
            width += advance;
            // A zero-advance glyph stays on the current row, even after an overflow.
            if index > last_wrap
                && (mandatory
                    || (can_split
                        && advance > Pixels::ZERO
                        && width > wrap_width
                        && (!is_space || last_non_space.is_none_or(|last| last < last_wrap))))
            {
                let (start, at, prefix_width) = candidate
                    .take()
                    .filter(|_| !mandatory)
                    .unwrap_or((index, boundary, width - advance));
                last_wrap = start;
                width -= prefix_width;
                boundaries.push(at);
                if boundaries.len() == max_breaks {
                    break;
                }
                if index > last_wrap && width > wrap_width && !is_space {
                    last_wrap = index;
                    width = advance;
                    boundaries.push(boundary);
                    if boundaries.len() == max_breaks {
                        break;
                    }
                }
            }
        }
        boundaries
    }
}

/// A line of text that has been wrapped to fit a given width
#[derive(Default, Debug)]
pub struct WrappedLineLayout {
    /// The line layout, pre-wrapping.
    pub unwrapped_layout: Arc<LineLayout>,

    /// The boundaries at which the line was wrapped
    pub wrap_boundaries: SmallVec<[WrapBoundary; 1]>,

    /// The width of the line, if it was wrapped
    pub wrap_width: Option<Pixels>,

    // Bidi rows are kept in logical row order, with separate shaping after soft breaks.
    pub(super) bidi_rows: Vec<BidiRow>,
}

/// A row of a wrapped bidi line, shaped on its own with glyphs in visual order.
#[derive(Debug)]
pub(super) struct BidiRow {
    /// The byte index in the line where this row starts.
    pub(super) start: usize,
    /// Reshaped glyphs after a soft break. A single row uses the unwrapped layout.
    layout: Option<LineLayout>,
    /// Whether the row's paragraph runs right to left.
    rtl: bool,
    /// Caret x for each cluster start and for the row end, by ascending byte index.
    carets: Vec<(usize, Pixels)>,
}

#[cfg(test)]
thread_local! {
    static BIDI_LEVEL_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn bidi_caret_levels(bidi: &BidiInfo<'_>) -> Vec<Level> {
    use BidiClass::*;

    if let [paragraph] = bidi.paragraphs.as_slice() {
        let levels = bidi.reordered_levels(paragraph, paragraph.range.clone());
        #[cfg(test)]
        BIDI_LEVEL_WORK.set(BIDI_LEVEL_WORK.get() + levels.len());
        return levels;
    }

    // reordered_levels clones all levels. Apply rule L1 directly to each paragraph's output slice.
    let mut levels = Vec::with_capacity(bidi.levels.len());
    for paragraph in &bidi.paragraphs {
        let range = paragraph.range.clone();
        levels.extend_from_slice(&bidi.levels[range.clone()]);
        let line_levels = &mut levels[range.clone()];
        let classes = &bidi.original_classes[range.clone()];
        let base = paragraph.level;
        let mut previous = base;
        let mut pending = None;
        #[cfg(test)]
        BIDI_LEVEL_WORK.set(BIDI_LEVEL_WORK.get() + 2 * range.len());

        for (index, ch) in bidi.text[range].char_indices() {
            match classes[index] {
                B | S => {
                    let start = pending.take().unwrap_or(index);
                    fill_bidi_levels(&mut line_levels[start..index + ch.len_utf8()], base);
                }
                WS | FSI | LRI | RLI | PDI => {
                    pending.get_or_insert(index);
                }
                RLE | LRE | RLO | LRO | PDF | BN => {
                    pending.get_or_insert(index);
                    // Retained formatting bytes follow the previous level until L1 resets them.
                    fill_bidi_levels(&mut line_levels[index..index + ch.len_utf8()], previous);
                }
                _ => pending = None,
            }
            previous = line_levels[index];
        }
        if let Some(start) = pending {
            fill_bidi_levels(&mut line_levels[start..], base);
        }
    }
    levels
}

fn fill_bidi_levels(levels: &mut [Level], level: Level) {
    #[cfg(test)]
    BIDI_LEVEL_WORK.set(BIDI_LEVEL_WORK.get() + levels.len());
    levels.fill(level);
}

impl BidiRow {
    /// `levels` holds the resolved bidi level of each byte of the row.
    pub(super) fn new(start: usize, layout: LineLayout, rtl: bool, levels: &[Level]) -> Self {
        let carets = Self::carets(&layout, levels);
        Self {
            start,
            layout: Some(layout),
            rtl,
            carets,
        }
    }

    fn unwrapped(layout: &LineLayout, bidi: &BidiInfo<'_>) -> Self {
        let mut carets = Self::carets(layout, &bidi_caret_levels(bidi));
        // A glyph can overhang the advance, but an edge caret stays on it.
        for (_, x) in &mut carets {
            *x = (*x).max(Pixels::ZERO).min(layout.width);
        }
        Self {
            start: 0,
            layout: None,
            rtl: bidi.paragraphs[0].level.is_rtl(),
            carets,
        }
    }

    fn carets(layout: &LineLayout, levels: &[Level]) -> Vec<(usize, Pixels)> {
        let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
        let mut clusters: Vec<(usize, Pixels, Pixels)> = glyphs
            .iter()
            .enumerate()
            .map(|(ix, glyph)| {
                let right = glyphs
                    .get(ix + 1)
                    .map_or(layout.width, |next| next.position.x);
                (glyph.index, glyph.position.x, right.max(glyph.position.x))
            })
            .collect();
        clusters.sort_by_key(|cluster| cluster.0);
        clusters.dedup_by(|next, cluster| {
            if next.0 != cluster.0 {
                return false;
            }
            cluster.1 = cluster.1.min(next.1);
            cluster.2 = cluster.2.max(next.2);
            true
        });
        let is_rtl = |index: usize| levels.get(index).is_some_and(|level| level.is_rtl());
        let mut carets: Vec<_> = clusters
            .iter()
            .map(|&(index, left, right)| (index, if is_rtl(index) { right } else { left }))
            .collect();
        let end = clusters.last().map_or(
            Pixels::ZERO,
            |&(index, left, right)| {
                if is_rtl(index) { left } else { right }
            },
        );
        carets.retain(|&(index, _)| index < layout.len);
        carets.push((layout.len, end));
        carets
    }

    fn x_for_index(&self, local: usize) -> Pixels {
        let ix = self.carets.partition_point(|&(index, _)| index <= local);
        self.carets[ix.saturating_sub(1)].1
    }

    /// The index whose caret is furthest toward the right or left edge of the row.
    fn edge_index(&self, right: bool) -> usize {
        let mut edge = self.carets[0];
        for &caret in &self.carets[1..] {
            let further = if right {
                caret.1 > edge.1
            } else {
                caret.1 < edge.1
            };
            // On a tie, take the index that the paragraph direction puts on that side.
            if further || (caret.1 == edge.1 && right != self.rtl) {
                edge = caret;
            }
        }
        edge.0
    }

    fn closest_index_for_x(&self, x: Pixels) -> usize {
        self.carets
            .iter()
            .min_by(|a, b| f32::from((x - a.1).abs()).total_cmp(&f32::from((x - b.1).abs())))
            .map_or(0, |&(index, _)| index)
    }
}

/// A boundary at which a line was wrapped
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WrapBoundary {
    /// The index in the run just before the line was wrapped
    pub run_ix: usize,
    /// The index of the glyph just before the line was wrapped
    pub glyph_ix: usize,
}

impl WrappedLineLayout {
    /// Iterates rows in paint order, including one row for an empty line.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = VisualRow<'_>> {
        (0..self.row_count()).map(|index| {
            VisualRow::at(
                &self.unwrapped_layout,
                &self.wrap_boundaries,
                &self.bidi_rows,
                index,
            )
        })
    }

    /// The number of visual rows, including the first row.
    pub fn row_count(&self) -> usize {
        self.wrap_boundaries.len() + 1
    }

    /// The greatest visual advance, including any overflow.
    pub fn content_width(&self) -> Pixels {
        self.rows()
            .map(VisualRow::width)
            .fold(Pixels::ZERO, Pixels::max)
    }

    /// Source offsets at the start of each continued row.
    pub fn soft_wrap_indices(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        (1..self.row_count()).map(|index| {
            self.bidi_rows.get(index).map_or_else(
                || {
                    self.glyph_at_boundary(&self.wrap_boundaries[index - 1])
                        .index
                },
                |row| row.start,
            )
        })
    }

    /// Places the rows for coordinate queries in the local alignment container.
    pub fn placed(
        &self,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> PlacedLine<'_> {
        PlacedLine::new(
            &self.unwrapped_layout,
            &self.wrap_boundaries,
            &self.bidi_rows,
            line_height,
            align,
            available_width,
        )
    }

    /// The length of the underlying text, in utf8 bytes.
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// The constrained width. Use content_width for the widest row, including overflow.
    pub fn width(&self) -> Pixels {
        self.wrap_width
            .unwrap_or(Pixels::MAX)
            .min(self.unwrapped_layout.width)
    }

    /// The size of the whole wrapped text, for the given line_height.
    /// can span multiple lines if there are multiple wrap boundaries.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        Size {
            width: self.width(),
            height: line_height * self.row_count(),
        }
    }

    /// The ascent of a line in this layout
    pub fn ascent(&self) -> Pixels {
        self.unwrapped_layout.ascent
    }

    /// The descent of a line in this layout
    pub fn descent(&self) -> Pixels {
        self.unwrapped_layout.descent
    }

    /// The wrap boundaries in this layout
    pub fn wrap_boundaries(&self) -> &[WrapBoundary] {
        &self.wrap_boundaries
    }

    /// The font size of this layout
    pub fn font_size(&self) -> Pixels {
        self.unwrapped_layout.font_size
    }

    /// The runs in this layout, sans wrapping
    pub fn runs(&self) -> &[ShapedRun] {
        &self.unwrapped_layout.runs
    }

    /// The index corresponding to a given position in this layout for the given line height.
    ///
    /// See also [`Self::closest_index_for_position`].
    #[inline]
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        if self.wrap_boundaries.is_empty() && self.bidi_rows.is_empty() {
            return self
                .unwrapped_layout
                .index_for_single_row(position, line_height, false);
        }
        self.placed(line_height, TextAlign::Left, self.width())
            .index_for_position(position)
    }

    /// The closest caret to a given position in this layout.
    #[inline]
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        if self.wrap_boundaries.is_empty() && self.bidi_rows.is_empty() {
            return self
                .unwrapped_layout
                .index_for_single_row(position, line_height, true);
        }
        self.placed(line_height, TextAlign::Left, self.width())
            .closest_index_for_position(position)
    }

    /// The pixel position of a byte index, preferring the row before a soft wrap.
    #[inline]
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        if self.wrap_boundaries.is_empty() && self.bidi_rows.is_empty() {
            return (index <= self.unwrapped_layout.len)
                .then(|| point(self.unwrapped_layout.x_for_index(index), Pixels::ZERO));
        }
        if self.bidi_rows.is_empty() && self.wrap_boundaries.len() <= 16 {
            let mut start_x = Pixels::ZERO;
            for (row, boundary) in self.wrap_boundaries.iter().enumerate() {
                let glyph = self.glyph_at_boundary(boundary);
                if index <= glyph.index {
                    let x = if index == glyph.index {
                        glyph.position.x
                    } else {
                        self.unwrapped_layout.x_for_index(index)
                    };
                    return Some(point(x - start_x, line_height * row));
                }
                start_x = glyph.position.x;
            }
            if index <= self.unwrapped_layout.len {
                return Some(point(
                    self.unwrapped_layout.x_for_index(index) - start_x,
                    line_height * self.wrap_boundaries.len(),
                ));
            }
            return None;
        }
        self.placed(line_height, TextAlign::Left, self.width())
            .position_for_index(index, WrapAffinity::Upstream)
    }

    fn glyph_at_boundary(&self, boundary: &WrapBoundary) -> &ShapedGlyph {
        &self.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix]
    }
}

/// The side of a soft wrap on which to place a caret.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WrapAffinity {
    /// Use the end of the preceding row.
    #[default]
    Upstream,
    /// Use the beginning of the following row.
    Downstream,
}

/// One visual row borrowing its glyphs from a shaped line.
#[derive(Clone, Copy, Debug)]
pub struct VisualRow<'a> {
    pub(super) layout: &'a LineLayout,
    start: Option<WrapBoundary>,
    end: Option<WrapBoundary>,
    bidi: Option<&'a BidiRow>,
}

impl<'a> VisualRow<'a> {
    fn at(
        layout: &'a LineLayout,
        boundaries: &[WrapBoundary],
        bidi_rows: &'a [BidiRow],
        index: usize,
    ) -> Self {
        if let Some(bidi) = bidi_rows.get(index) {
            Self {
                layout: bidi.layout.as_ref().unwrap_or(layout),
                start: None,
                end: None,
                bidi: Some(bidi),
            }
        } else {
            Self {
                layout,
                start: index.checked_sub(1).map(|previous| boundaries[previous]),
                end: boundaries.get(index).copied(),
                bidi: None,
            }
        }
    }

    /// Returns run fragments in paint order, with positions relative to the shaping origin.
    pub fn runs(self) -> impl DoubleEndedIterator<Item = (FontId, &'a [ShapedGlyph])> {
        let first = self.start.map_or(0, |start| start.run_ix);
        let limit = self
            .end
            .map_or(self.layout.runs.len(), |end| end.run_ix + 1);
        (first..limit).filter_map(move |index| {
            let run = &self.layout.runs[index];
            let start = self
                .start
                .filter(|at| at.run_ix == index)
                .map_or(0, |at| at.glyph_ix);
            let end = self
                .end
                .filter(|at| at.run_ix == index)
                .map_or(run.glyphs.len(), |at| at.glyph_ix);
            (start != end).then(|| (run.font_id, &run.glyphs[start..end]))
        })
    }

    fn glyph_at(self, at: WrapBoundary) -> &'a ShapedGlyph {
        &self.layout.runs[at.run_ix].glyphs[at.glyph_ix]
    }

    pub(super) fn start_x(self) -> Pixels {
        self.start
            .map_or(Pixels::ZERO, |at| self.glyph_at(at).position.x)
    }

    pub(super) fn shaping_source_offset(self) -> usize {
        self.bidi.map_or(0, |row| row.start)
    }

    fn end_x(self) -> Pixels {
        self.end
            .map_or(self.layout.width, |at| self.glyph_at(at).position.x)
    }

    /// The horizontal advance of the row, including hanging spaces.
    pub fn width(self) -> Pixels {
        self.end_x() - self.start_x()
    }

    /// The source byte range covered by the row.
    pub fn source_range(self) -> Range<usize> {
        if let Some(bidi) = self.bidi {
            return bidi.start..bidi.start + self.layout.len;
        }
        let start = self.start.map_or(0, |at| self.glyph_at(at).index);
        let end = self
            .end
            .map_or(self.layout.len, |at| self.glyph_at(at).index);
        start..end
    }

    fn alignment_span(self, text: &str) -> (Pixels, Pixels) {
        let start = self.start_x();
        let end = self.end_x();
        if text.is_empty() {
            return (Pixels::ZERO, end - start);
        }
        if self.bidi.is_some() {
            let row_text = &text[self.source_range()];
            let ink_end = row_text.trim_end_matches(' ').len();
            if ink_end == 0 || ink_end == row_text.len() {
                return (Pixels::ZERO, end);
            }
            let mut glyphs = self.runs().flat_map(|(_, glyphs)| glyphs).peekable();
            let mut left = end;
            let mut right = Pixels::ZERO;
            while let Some(glyph) = glyphs.next() {
                if glyph.index < ink_end {
                    left = left.min(glyph.position.x);
                    right = right.max(glyphs.peek().map_or(end, |next| next.position.x));
                }
            }
            if right < left {
                return (Pixels::ZERO, end);
            }
            return (left, right - left);
        }
        let mut right = end;
        for glyph in self
            .runs()
            .rev()
            .flat_map(|(_, glyphs)| glyphs.iter().rev())
        {
            if text.as_bytes().get(glyph.index) != Some(&b' ') {
                break;
            }
            right = glyph.position.x;
        }
        (Pixels::ZERO, right - start)
    }

    fn edge_index(self, right: bool) -> usize {
        if let Some(bidi) = self.bidi {
            bidi.start + bidi.edge_index(right)
        } else {
            let range = self.source_range();
            if right { range.end } else { range.start }
        }
    }

    fn x_for_index(self, index: usize) -> Pixels {
        if let Some(bidi) = self.bidi {
            bidi.x_for_index(index - bidi.start)
        } else if self.end.is_some() && index == self.source_range().end {
            self.width()
        } else {
            self.layout.x_for_index(index) - self.start_x()
        }
    }
}

/// A line of visual rows placed in an alignment container.
#[derive(Clone, Copy, Debug)]
pub struct PlacedLine<'a> {
    layout: &'a LineLayout,
    boundaries: &'a [WrapBoundary],
    bidi_rows: &'a [BidiRow],
    text: &'a str,
    origin: Point<Pixels>,
    pub(super) line_height: Pixels,
    align: TextAlign,
    available_width: Pixels,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlacedRow<'a> {
    pub(super) row: VisualRow<'a>,
    pub(super) origin: Point<Pixels>,
    pub(super) alignment_width: Pixels,
}

impl<'a> PlacedLine<'a> {
    pub(super) fn new(
        layout: &'a LineLayout,
        boundaries: &'a [WrapBoundary],
        bidi_rows: &'a [BidiRow],
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Self {
        Self {
            layout,
            boundaries,
            bidi_rows,
            text: "",
            origin: Point::default(),
            line_height,
            align,
            available_width,
        }
    }

    /// Sets the origin of the alignment container.
    pub fn at(mut self, origin: Point<Pixels>) -> Self {
        self.origin = origin;
        self
    }

    pub(super) fn with_text(mut self, text: &'a str) -> Self {
        self.text = text;
        self
    }

    fn row_at(self, index: usize) -> PlacedRow<'a> {
        let row = VisualRow::at(self.layout, self.boundaries, self.bidi_rows, index);
        let (left, width) = row.alignment_span(self.text);
        let remaining = self.available_width - width;
        let x = self.origin.x - left
            + match self.align {
                TextAlign::Left => Pixels::ZERO,
                TextAlign::Center => remaining / 2.,
                TextAlign::Right => remaining,
            };
        PlacedRow {
            row,
            origin: point(x, self.row_y(index)),
            alignment_width: if row.bidi.is_some() {
                row.width()
            } else {
                width
            },
        }
    }

    #[inline]
    fn row_y(self, index: usize) -> Pixels {
        self.origin.y + self.line_height * index
    }

    fn source_len(self) -> usize {
        self.bidi_rows
            .last()
            .and_then(|row| row.layout.as_ref().map(|layout| row.start + layout.len))
            .unwrap_or(self.layout.len)
    }

    fn row_count(self) -> usize {
        if self.bidi_rows.is_empty() {
            self.boundaries.len() + 1
        } else {
            self.bidi_rows.len()
        }
    }

    pub(super) fn rows(self) -> impl ExactSizeIterator<Item = PlacedRow<'a>> {
        (0..self.row_count()).map(move |index| self.row_at(index))
    }

    /// The byte index under a point, or the nearest row edge outside the row.
    pub fn index_for_position(self, position: Point<Pixels>) -> Result<usize, usize> {
        self.hit_test(position, false)
    }

    /// The closest caret under a point, or the nearest row edge outside the row.
    pub fn closest_index_for_position(self, position: Point<Pixels>) -> Result<usize, usize> {
        self.hit_test(position, true)
    }

    fn hit_test(self, position: Point<Pixels>, closest: bool) -> Result<usize, usize> {
        if self.boundaries.is_empty()
            && self.bidi_rows.is_empty()
            && self.align == TextAlign::Left
            && self.origin == Point::default()
        {
            return self
                .layout
                .index_for_single_row(position, self.line_height, closest);
        }
        if position.y < self.origin.y {
            return Err(0);
        }
        let row_count = self.row_count();
        let index = if self.line_height > Pixels::ZERO {
            if position.y >= self.row_y(row_count) {
                return Err(self.source_len());
            }
            let mut index =
                (((position.y - self.origin.y) / self.line_height) as usize).min(row_count - 1);
            if position.y < self.row_y(index) {
                index = index.saturating_sub(1);
            } else if position.y >= self.row_y(index + 1) {
                index += 1;
            }
            index
        } else {
            0
        };
        let placed = self.row_at(index);
        let row = placed.row;
        let start = row.start_x();
        let shape_x = |x| placed.origin.x + (x - start);
        let end = shape_x(row.end_x().min(row.layout.width));
        let x = position.x;
        if x < placed.origin.x {
            return Err(row.edge_index(false));
        }
        if x >= end {
            return Err(row.edge_index(true));
        }
        if closest && let Some(bidi) = row.bidi {
            return Ok(bidi.start + bidi.closest_index_for_x(x - placed.origin.x));
        }
        if closest {
            let end_index = row.edge_index(true);
            Ok(nearest_cluster_index(
                row.runs().flat_map(|(_, glyphs)| glyphs),
                x - placed.origin.x + start,
                row.end_x().min(row.layout.width),
                end_index,
            )
            .unwrap_or(end_index))
        } else {
            for glyph in row.runs().rev().flat_map(|(_, glyphs)| glyphs.iter().rev()) {
                if shape_x(glyph.position.x) <= x {
                    return Ok(row.shaping_source_offset() + glyph.index);
                }
            }
            Ok(row.edge_index(false))
        }
    }

    /// The caret position for a source byte, with explicit soft-wrap affinity.
    #[inline]
    pub fn position_for_index(self, index: usize, affinity: WrapAffinity) -> Option<Point<Pixels>> {
        if index > self.source_len() {
            return None;
        }
        if self.boundaries.is_empty() && self.bidi_rows.is_empty() && self.align == TextAlign::Left
        {
            return Some(point(
                self.origin.x + self.layout.x_for_index(index),
                self.origin.y,
            ));
        }
        let preceding = |start| match affinity {
            WrapAffinity::Upstream => start < index,
            WrapAffinity::Downstream => start <= index,
        };
        let row = if self.bidi_rows.is_empty() {
            self.boundaries.partition_point(|at| {
                preceding(self.layout.runs[at.run_ix].glyphs[at.glyph_ix].index)
            })
        } else {
            self.bidi_rows
                .partition_point(|row| preceding(row.start))
                .saturating_sub(1)
        };
        if self.align == TextAlign::Left && self.text.is_empty() {
            let visual = VisualRow::at(self.layout, self.boundaries, self.bidi_rows, row);
            return Some(point(
                self.origin.x + visual.x_for_index(index),
                self.row_y(row),
            ));
        }
        let placed = self.row_at(row);
        Some(point(
            placed.origin.x + placed.row.x_for_index(index),
            placed.origin.y,
        ))
    }
}

/// Moves the layouts in `unused` that are held outside the cache into `cache`, and drops
/// the rest. The two never share a key, so only the smaller map's entries are moved.
fn keep_held_layouts<V>(
    cache: &mut FxHashMap<Arc<CacheKey>, Arc<V>>,
    unused: &mut FxHashMap<Arc<CacheKey>, Arc<V>>,
) {
    unused.retain(|_, layout| Arc::strong_count(layout) > 1);
    if unused.len() > cache.len() {
        std::mem::swap(cache, unused);
    }
    cache.extend(unused.drain());
}

fn recycle_layout_buffers<V>(
    unused: &mut FxHashMap<Arc<CacheKey>, V>,
    uses: &mut Vec<Arc<CacheKey>>,
    live: &FxHashMap<Arc<CacheKey>, V>,
    latest_uses: &[Arc<CacheKey>],
) {
    let recent = uses.len().max(latest_uses.len());
    uses.clear();
    if unused.capacity() > 1024.max(live.len().max(recent).saturating_mul(4)) {
        unused.shrink_to(live.len());
    }
    if uses.capacity() > 1024.max(recent.saturating_mul(4)) {
        uses.shrink_to(recent);
    }
}

pub(crate) struct LineLayoutCache {
    state: RefCell<LineLayoutCacheState>,
    platform_text_system: Arc<dyn PlatformTextSystem>,
    /// Advances when [`TextSystem::add_fonts`] successfully changes the font database.
    font_generation: Arc<AtomicUsize>,
    /// Records the generation represented by both frame caches.
    cached_font_generation: AtomicUsize,
}

#[derive(Default)]
struct LineLayoutCacheState {
    previous_frame: FrameCache,
    current_frame: FrameCache,
}

#[derive(Default)]
struct FrameCache {
    lines: FxHashMap<Arc<CacheKey>, Arc<LineLayout>>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Arc<WrappedLineLayout>>,
    used_lines: Vec<Arc<CacheKey>>,
    used_wrapped_lines: Vec<Arc<CacheKey>>,
}

#[derive(Clone, Default)]
pub(crate) struct LineLayoutIndex {
    font_generation: usize,
    lines_index: usize,
    wrapped_lines_index: usize,
}

impl LineLayoutCache {
    pub fn new(
        platform_text_system: Arc<dyn PlatformTextSystem>,
        font_generation: Arc<AtomicUsize>,
    ) -> Self {
        let cached_font_generation = font_generation.load(Ordering::Acquire);
        Self {
            state: RefCell::default(),
            platform_text_system,
            font_generation,
            cached_font_generation: AtomicUsize::new(cached_font_generation),
        }
    }

    pub fn layout_index(&self) -> LineLayoutIndex {
        let font_generation = self.clear_if_font_generation_changed();
        let state = self.state.borrow();
        let frame = &state.current_frame;
        LineLayoutIndex {
            font_generation,
            lines_index: frame.used_lines.len(),
            wrapped_lines_index: frame.used_wrapped_lines.len(),
        }
    }

    pub fn reuse_layouts(&self, range: Range<LineLayoutIndex>) {
        let font_generation = self.clear_if_font_generation_changed();
        if range.start.font_generation != font_generation
            || range.end.font_generation != font_generation
        {
            return;
        }
        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;

        for key in &previous_frame.used_lines[range.start.lines_index..range.end.lines_index] {
            if let Some((key, line)) = previous_frame.lines.remove_entry(key) {
                current_frame.lines.insert(key, line);
            }
            current_frame.used_lines.push(key.clone());
        }

        for key in &previous_frame.used_wrapped_lines
            [range.start.wrapped_lines_index..range.end.wrapped_lines_index]
        {
            if let Some((key, line)) = previous_frame.wrapped_lines.remove_entry(key) {
                current_frame.wrapped_lines.insert(key, line);
            }
            current_frame.used_wrapped_lines.push(key.clone());
        }
    }

    pub fn truncate_layouts(&self, index: LineLayoutIndex) {
        let font_generation = self.clear_if_font_generation_changed();
        if index.font_generation != font_generation {
            return;
        }
        let mut state = self.state.borrow_mut();
        let current_frame = &mut state.current_frame;
        current_frame.used_lines.truncate(index.lines_index);
        current_frame
            .used_wrapped_lines
            .truncate(index.wrapped_lines_index);
    }

    pub fn finish_frame(&self) {
        let _font_generation = self.clear_if_font_generation_changed();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *self.state.borrow_mut();
        std::mem::swap(previous_frame, current_frame);
        // Text that kept its measurement isn't shaped again, so the layouts it holds must
        // stay cached. Wrapped lines go first, since they hold their unwrapped lines.
        keep_held_layouts(
            &mut previous_frame.wrapped_lines,
            &mut current_frame.wrapped_lines,
        );
        keep_held_layouts(&mut previous_frame.lines, &mut current_frame.lines);
        recycle_layout_buffers(
            &mut current_frame.lines,
            &mut current_frame.used_lines,
            &previous_frame.lines,
            &previous_frame.used_lines,
        );
        recycle_layout_buffers(
            &mut current_frame.wrapped_lines,
            &mut current_frame.used_wrapped_lines,
            &previous_frame.wrapped_lines,
            &previous_frame.used_wrapped_lines,
        );
    }

    #[cfg(test)]
    pub(crate) fn last_frame_wrapped_line_count(&self) -> usize {
        self.state.borrow().previous_frame.used_wrapped_lines.len()
    }

    pub fn layout_wrapped_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        wrap_width: Option<Pixels>,
        max_lines: Option<usize>,
    ) -> Arc<WrappedLineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width,
            max_lines,
            force_width: None,
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.wrapped_lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let previous_frame_entry = state.previous_frame.wrapped_lines.remove_entry(key);
        if let Some((key, layout)) = previous_frame_entry {
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);
            layout
        } else {
            drop(state);
            let text = SharedString::from(text);
            let unwrapped_layout = self.layout_line::<&SharedString>(&text, font_size, runs, None);
            let wrap_boundaries = if let Some(wrap_width) = wrap_width {
                unwrapped_layout.compute_wrap_boundaries(text.as_ref(), wrap_width, max_lines)
            } else {
                SmallVec::new()
            };
            let bidi_rows = if text.is_ascii() {
                Vec::new()
            } else {
                let bidi = BidiInfo::new(&text, None);
                if !bidi.has_rtl() {
                    Vec::new()
                } else if wrap_boundaries.is_empty() {
                    vec![BidiRow::unwrapped(&unwrapped_layout, &bidi)]
                } else {
                    self.shape_bidi_rows(
                        &text,
                        font_size,
                        runs,
                        &unwrapped_layout,
                        &wrap_boundaries,
                        &bidi,
                    )
                }
            };
            let layout = Arc::new(WrappedLineLayout {
                bidi_rows,
                unwrapped_layout,
                wrap_boundaries,
                wrap_width,
            });
            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width,
                max_lines,
                force_width: None,
            });

            let mut state = self.state.borrow_mut();
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);

            layout
        }
    }

    fn shape_bidi_rows(
        &self,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
        layout: &LineLayout,
        boundaries: &[WrapBoundary],
        bidi: &BidiInfo<'_>,
    ) -> Vec<BidiRow> {
        let mut start = 0;
        let mut font_runs = runs.iter().copied();
        let mut pending = font_runs.next();
        let mut row_runs = SmallVec::<[FontRun; 4]>::new();
        let mut rows = Vec::with_capacity(boundaries.len() + 1);

        for end in boundaries
            .iter()
            .map(|boundary| layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index)
            .chain([text.len()])
        {
            let mut remaining = end - start;
            row_runs.clear();
            while remaining > 0 {
                let Some(run) = pending.as_mut() else { break };
                let len = remaining.min(run.len);
                row_runs.push(FontRun {
                    len,
                    font_id: run.font_id,
                });
                remaining -= len;
                run.len -= len;
                if run.len == 0 {
                    pending = font_runs.next();
                }
            }

            let row = &text[start..end];
            let paragraph = bidi
                .paragraphs
                .partition_point(|paragraph| paragraph.range.end <= start);
            let level = bidi
                .paragraphs
                .get(paragraph)
                .map_or(Level::ltr(), |paragraph| paragraph.level);
            // Keep the paragraph level for a row that starts with opposite-direction text.
            let mut marked = String::new();
            let mut prefix = 0;
            if BidiInfo::new(row, None)
                .paragraphs
                .first()
                .is_some_and(|paragraph| paragraph.level != level)
            {
                marked.push(if level.is_rtl() {
                    '\u{200f}'
                } else {
                    '\u{200e}'
                });
                prefix = marked.len();
                marked.push_str(row);
                if let Some(run) = row_runs.first_mut() {
                    run.len += prefix;
                }
            }
            let mut shaped = self.platform_text_system.layout_line(
                if prefix == 0 { row } else { &marked },
                font_size,
                &row_runs,
            );
            let mut glyphs: Vec<_> = shaped
                .runs
                .drain(..)
                .flat_map(|run| {
                    run.glyphs.into_iter().filter_map(move |mut glyph| {
                        glyph.index = glyph.index.checked_sub(prefix)?;
                        Some((run.font_id, glyph))
                    })
                })
                .collect();
            glyphs.sort_by(|(_, a), (_, b)| {
                f32::from(a.position.x).total_cmp(&f32::from(b.position.x))
            });
            for (font_id, glyph) in glyphs {
                if let Some(run) = shaped.runs.last_mut().filter(|run| run.font_id == font_id) {
                    run.glyphs.push(glyph);
                } else {
                    shaped.runs.push(ShapedRun {
                        font_id,
                        glyphs: ShapedGlyphs::from_vec(vec![glyph]),
                    });
                }
            }
            shaped.len = row.len();
            shaped.ascent = layout.ascent;
            shaped.descent = layout.descent;
            let row_bidi = BidiInfo::new(row, Some(level));
            rows.push(BidiRow::new(
                start,
                shaped,
                level.is_rtl(),
                &bidi_caret_levels(&row_bidi),
            ));
            start = end;
        }
        rows
    }

    pub fn layout_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            wrap_width: None,
            max_lines: None,
            force_width,
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
        } = &mut *state;
        if let Some((key, layout)) = previous_frame.lines.remove_entry(key) {
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        } else {
            let text = SharedString::from(text);
            let mut layout = self
                .platform_text_system
                .layout_line(&text, font_size, runs);

            if let Some(force_width) = force_width {
                apply_force_width_to_layout(&mut layout, force_width);
            }

            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                wrap_width: None,
                max_lines: None,
                force_width,
            });
            let layout = Arc::new(layout);
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        }
    }

    fn clear_if_font_generation_changed(&self) -> usize {
        let font_generation = self.font_generation.load(Ordering::Acquire);
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let mut state = self.state.borrow_mut();
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        *state = LineLayoutCacheState::default();
        self.cached_font_generation
            .store(font_generation, Ordering::Release);
        font_generation
    }
}

// Combining marks (e.g. Thai vowel signs, Arabic diacritics) are shaped by
// HarfBuzz at the same x position as their base character. The force-width
// loop must not advance the cell counter for these zero-advance glyphs,
// otherwise they get displaced into the next cell. We detect them by checking
// whether shaped x has advanced by at least half a cell beyond the last base.
fn apply_force_width_to_layout(layout: &mut LineLayout, force_width: Pixels) {
    let mut glyph_pos: usize = 0;
    // NEG_INFINITY ensures the first glyph is always classified as a base.
    let mut last_base_shaped_x = px(f32::NEG_INFINITY);
    let mut last_base_actual_x = px(0.);

    for run in layout.runs.iter_mut() {
        for position in run.glyphs.positions_mut() {
            let shaped_x = position.x;

            if shaped_x > last_base_shaped_x + force_width * 0.5 {
                let forced_x = glyph_pos * force_width;
                if (shaped_x - forced_x).abs() > px(1.) {
                    position.x = forced_x;
                }
                last_base_shaped_x = shaped_x;
                last_base_actual_x = position.x;
                glyph_pos += 1;
            } else {
                position.x = last_base_actual_x + (shaped_x - last_base_shaped_x);
            }
        }
    }
}

/// A run of text with a single font.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[expect(missing_docs)]
pub struct FontRun {
    pub len: usize,
    pub font_id: FontId,
}

trait AsCacheKeyRef {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_>;
}

#[derive(Clone, Debug, Eq)]
struct CacheKey {
    text: SharedString,
    font_size: Pixels,
    runs: SmallVec<[FontRun; 1]>,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct CacheKeyRef<'a> {
    text: &'a str,
    font_size: Pixels,
    runs: &'a [FontRun],
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl Eq for dyn AsCacheKeyRef + '_ {}

impl Hash for dyn AsCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state)
    }
}

impl AsCacheKeyRef for CacheKey {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        CacheKeyRef {
            text: &self.text,
            font_size: self.font_size,
            runs: self.runs.as_slice(),
            wrap_width: self.wrap_width,
            max_lines: self.max_lines,
            force_width: self.force_width,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_cache_key_ref().eq(&other.as_cache_key_ref())
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state);
    }
}

impl<'a> Borrow<dyn AsCacheKeyRef + 'a> for Arc<CacheKey> {
    fn borrow(&self) -> &(dyn AsCacheKeyRef + 'a) {
        self.as_ref() as &dyn AsCacheKeyRef
    }
}

impl AsCacheKeyRef for CacheKeyRef<'_> {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        *self
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{GlyphId, NoopTextSystem, TextRun, TextSystem, WindowTextSystem, font};

    #[test]
    fn bidi_caret_levels_adjust_multiple_paragraphs_in_linear_work() {
        let many = "\u{05d0}\u{001c}".repeat(4096);
        let mixed = concat!(
            "\u{05d0}\u{202a}abc \u{202c}\t\u{05d1} \u{200b}\u{2029}",
            "abc \u{2067}\u{05d0} \u{2069}\u{001c}",
            "\u{05d0}\u{202d}xyz  \u{202c}\u{200b}",
        );
        for text in [many.as_str(), mixed, "\u{05d0}\u{202a}abc \u{202c}\t  ", ""] {
            let bidi = BidiInfo::new(text, None);
            let mut expected = bidi.levels.clone();
            for paragraph in &bidi.paragraphs {
                let range = paragraph.range.clone();
                let reordered = bidi.reordered_levels(paragraph, range.clone());
                expected[range.clone()].copy_from_slice(&reordered[range]);
            }
            BIDI_LEVEL_WORK.set(0);
            assert_eq!(bidi_caret_levels(&bidi), expected);
            let work = BIDI_LEVEL_WORK.get();
            assert!(
                (text.len()..=4 * text.len()).contains(&work),
                "adjusted {work} byte levels for {} bytes of text",
                text.len()
            );
        }
    }

    #[test]
    fn layout_buffers_shrink_to_recent_demand_after_a_spike() {
        let system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let runs = [TextRun {
            len: 4,
            ..Default::default()
        }];
        for count in [8192, 128, 128, 128] {
            for index in 0..count {
                let text = format!("{index:04}");
                system.layout_line(&text, px(14.), &runs, None);
                system
                    .shape_text(text.into(), px(14.), &runs, Some(px(24.)), None)
                    .unwrap();
            }
            system.finish_frame();
        }
        let state = system.line_layout_cache.state.borrow();
        for frame in [&state.current_frame, &state.previous_frame] {
            let capacities = [
                frame.lines.capacity(),
                frame.wrapped_lines.capacity(),
                frame.used_lines.capacity(),
                frame.used_wrapped_lines.capacity(),
            ];
            assert!(
                capacities
                    .iter()
                    .all(|capacity| (128..=1024).contains(capacity)),
                "{capacities:?}"
            );
        }
    }

    #[test]
    fn shape_line_shares_its_text_with_the_layout_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        // Long enough to be stored on the heap rather than inline.
        let text = SharedString::from("let value = compute_something(argument_one, argument_two);");
        let runs = [TextRun {
            len: text.len(),
            font: font("Lilex"),
            ..Default::default()
        }];

        text_system.shape_line(text.clone(), px(14.), &runs, None);
        let state = text_system.line_layout_cache.state.borrow();
        let (key, _) = state.current_frame.lines.iter().next().unwrap();
        assert_eq!(key.text.as_ptr(), text.as_ptr());
    }

    #[test]
    fn layouts_held_outside_the_cache_outlive_frames_that_dont_use_them() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let shape = |text: &'static str| {
            let runs = [TextRun {
                len: text.len(),
                font: font("Lilex"),
                ..Default::default()
            }];
            text_system
                .shape_text(text.into(), px(14.), &runs, Some(px(100.)), None)
                .unwrap()
                .remove(0)
                .layout
        };

        let held = shape("held");
        let dropped = Arc::downgrade(&shape("dropped").unwrapped_layout);
        for _ in 0..3 {
            text_system.finish_frame();
        }

        assert!(Arc::ptr_eq(&shape("held"), &held));
        assert!(dropped.upgrade().is_none());
    }

    pub(in crate::text_system) const WORD_BREAK_CASES: &[(&str, &str, &str)] = &[
        ("hello", " ", "world"),
        ("Привет", " ", "миру"),
        ("Γεια", " ", "κόσμε"),
        ("مرحبا", " ", "العالم"),
        ("שלום", " ", "עולם"),
        ("سلام", " ", "جهان"),
        ("خوش", " ", "آمدید"),
        ("नमस्ते", " ", "दुनिया"),
        ("வணக்கம்", " ", "உலகம்"),
        ("ආයුබෝවන්", " ", "ලෝකය"),
        ("안녕하세요", " ", "반가워요"),
        ("ภาษา", "\u{200b}", "ไทย"),
    ];

    #[test]
    fn shaped_clusters_use_unicode_breaks() {
        for &(first, separator, second) in WORD_BREAK_CASES {
            let prefix = format!("{first}{separator}");
            let text = format!("{prefix}{second}");
            let mut x = 0.0;
            let glyphs = text
                .grapheme_indices(true)
                .map(|(index, grapheme)| {
                    let glyph = glyph_at(x, index);
                    if grapheme != "\u{200b}" {
                        x += 1.0;
                    }
                    glyph
                })
                .collect();
            let mut layout = make_layout(glyphs);
            layout.width = px(x);
            let width = prefix
                .graphemes(true)
                .filter(|&g| g != "\u{200b}")
                .count()
                .max(second.graphemes(true).count());
            let boundaries = layout.compute_wrap_boundaries(&text, px(width as f32), None);
            assert_eq!(boundaries.len(), 1, "{text}");
            assert_eq!(
                layout.runs[0].glyphs[boundaries[0].glyph_ix].index,
                prefix.len(),
                "{text}"
            );

            let first_grapheme = first.graphemes(true).next().unwrap();
            let boundaries = layout.compute_wrap_boundaries(&text, px(1.), None);
            assert_eq!(
                layout.runs[0].glyphs[boundaries[0].glyph_ix].index,
                first_grapheme.len(),
                "{text}"
            );
        }
    }

    #[test]
    fn rtl_and_mixed_wrap_boundaries_follow_logical_bytes() {
        for (first, second) in [
            ("مرحبا بكم ", "أهلا وسهلا"),
            ("שלום חברים ", "בוקר טוב"),
            ("مرحبا بكم ", "GPUI42 هنا"),
        ] {
            let text = format!("{first}{second}");
            let bidi = BidiInfo::new(&text, None);
            let starts: Vec<_> = text.grapheme_indices(true).map(|(idx, _)| idx).collect();
            let levels: Vec<_> = starts.iter().map(|&idx| bidi.levels[idx]).collect();
            let visual = BidiInfo::reorder_visual(&levels);
            let glyphs = visual
                .iter()
                .enumerate()
                .rev()
                .map(|(x, &logical)| glyph_at(x as f32, starts[logical]))
                .collect();
            let mut layout = make_layout(glyphs);
            layout.width = px(starts.len() as f32);
            let width = px(first
                .graphemes(true)
                .count()
                .max(second.graphemes(true).count()) as f32);
            let boundaries = layout.compute_wrap_boundaries(&text, width, None);
            assert_eq!(boundaries.len(), 1, "{text}");
            assert_eq!(
                layout.runs[0].glyphs[boundaries[0].glyph_ix].index,
                first.len(),
                "{text}"
            );
        }
    }

    #[test]
    fn shape_bidi_rows_rebases_an_opposite_direction_row() {
        let text = "\u{05d0}\u{05d1} abc";
        let row_start = "\u{05d0}\u{05d1} ".len();
        let cache = LineLayoutCache::new(Arc::new(crate::NoopTextSystem::new()), Arc::default());
        let mut unwrapped = make_layout(vec![glyph_at(0., 0), glyph_at(10., row_start)]);
        unwrapped.len = text.len();
        let rows = cache.shape_bidi_rows(
            text,
            unwrapped.font_size,
            &[FontRun {
                font_id: FontId(0),
                len: text.len(),
            }],
            &unwrapped,
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 1,
            }],
            &BidiInfo::new(text, None),
        );

        assert_eq!(rows.len(), 2);
        for (row, start, len) in [(&rows[0], 0, row_start), (&rows[1], row_start, 3)] {
            let layout = row.layout.as_ref().unwrap();
            assert_eq!((row.start, layout.len), (start, len));
            assert!(row.rtl);
            assert_eq!(layout.ascent, unwrapped.ascent);
            assert_eq!(layout.descent, unwrapped.descent);
        }
        // The layout backend sees the RTL mark, but the painted row has only its own bytes.
        let glyphs = &rows[1].layout.as_ref().unwrap().runs[0].glyphs;
        assert!(glyphs.is_sorted_by_key(|glyph| glyph.position.x));
        assert!(glyphs[0].position.x > Pixels::ZERO);
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.index).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    fn bidi_row(
        start: usize,
        glyphs: &[(f32, usize)],
        len: usize,
        rtl: bool,
        levels: &[u8],
    ) -> BidiRow {
        let mut layout = make_layout(
            glyphs
                .iter()
                .map(|&(x, index)| glyph_at(x, index))
                .collect(),
        );
        layout.width = px(glyphs.len() as f32);
        layout.len = len;
        let levels: Vec<_> = levels
            .iter()
            .map(|&level| Level::new(level).unwrap())
            .collect();
        BidiRow::new(start, layout, rtl, &levels)
    }

    #[test]
    fn bidi_row_carets_follow_direction_and_row_edges() {
        // "ab " then Hebrew "אב" (two bytes each) in a left-to-right paragraph.
        let ltr = WrappedLineLayout {
            bidi_rows: vec![
                bidi_row(0, &[(0., 0), (1., 1), (2., 2)], 3, false, &[0; 3]),
                bidi_row(3, &[(0., 2), (1., 0)], 4, false, &[1; 4]),
            ],
            ..Default::default()
        };
        let height = px(10.);
        let at = |x: f32, row: usize| point(px(x), height * row);
        let position = |layout: &WrappedLineLayout, index| layout.position_for_index(index, height);
        assert_eq!(position(&ltr, 0), Some(at(0., 0)));
        assert_eq!(position(&ltr, 2), Some(at(2., 0)));
        // The wrap boundary index draws at the end of the row before it.
        assert_eq!(position(&ltr, 3), Some(at(3., 0)));
        assert_eq!(position(&ltr, 5), Some(at(1., 1)));
        assert_eq!(position(&ltr, 7), Some(at(0., 1)));
        assert_eq!(position(&ltr, 8), None);
        let hit = |x: f32, row: f32| point(px(x), height * row + px(1.));
        assert_eq!(ltr.index_for_position(hit(-1., 0.), height), Err(0));
        assert_eq!(ltr.index_for_position(hit(5., 0.), height), Err(3));
        // An edge hit returns the index with the caret at that edge; 3 starts row 1, so draws on row 0.
        assert_eq!(ltr.index_for_position(hit(-1., 1.), height), Err(7));
        assert_eq!(ltr.index_for_position(hit(5., 1.), height), Err(3));
        assert_eq!(ltr.closest_index_for_position(hit(2.9, 0.), height), Ok(3));
        assert_eq!(ltr.closest_index_for_position(hit(0.1, 1.), height), Ok(7));
        assert_eq!(ltr.index_for_position(hit(0.5, 1.), height), Ok(5));

        // Hebrew "אב " then "ab" in a right-to-left paragraph.
        let rtl = WrappedLineLayout {
            bidi_rows: vec![
                bidi_row(0, &[(0., 4), (1., 2), (2., 0)], 5, true, &[1; 5]),
                bidi_row(5, &[(0., 0), (1., 1)], 2, true, &[2; 2]),
            ],
            ..Default::default()
        };
        let x = |index| position(&rtl, index).unwrap();
        assert_eq!(
            [x(0), x(2), x(4), x(5)],
            [at(3., 0), at(2., 0), at(1., 0), at(0., 0)]
        );
        assert_eq!([x(6), x(7)], [at(1., 1), at(2., 1)]);
        assert_eq!(rtl.index_for_position(hit(-1., 0.), height), Err(5));
        assert_eq!(rtl.index_for_position(hit(5., 0.), height), Err(0));
        assert_eq!(rtl.index_for_position(hit(-1., 1.), height), Err(5));
        assert_eq!(rtl.index_for_position(hit(5., 1.), height), Err(7));
        assert_eq!(rtl.closest_index_for_position(hit(2.9, 0.), height), Ok(0));

        // Equal carets at an edge resolve by paragraph direction.
        let tied = WrappedLineLayout {
            bidi_rows: vec![bidi_row(0, &[(0., 0), (0., 3), (1., 4)], 5, true, &[2; 5])],
            ..Default::default()
        };
        assert_eq!(tied.index_for_position(hit(-1., 0.), height), Err(3));
    }

    #[test]
    fn hit_test_in_row_extending_past_line_width() {
        // A trailing zero-advance boundary glyph can sit past the line width (ZED-BW8).
        let mut unwrapped = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(1., 1),
            glyph_at(2., 2),
            glyph_at(3.5, 3),
        ]);
        unwrapped.width = px(3.);
        unwrapped.len = 4;
        let layout = WrappedLineLayout {
            unwrapped_layout: Arc::new(unwrapped),
            wrap_boundaries: SmallVec::from_vec(vec![
                WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 2,
                },
                WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 3,
                },
            ]),
            ..Default::default()
        };
        let height = px(10.);
        let hit = |x| layout.index_for_position(point(px(x), height + px(1.)), height);
        assert_eq!(hit(0.9), Ok(2));
        for x in [1., 1.2, 1.49, 1.5] {
            assert_eq!(hit(x), Err(3), "row-local x={x}");
        }
    }

    #[test]
    fn wrapped_word_splits_again_if_it_still_overflows() {
        let layout = LineLayout {
            len: 4,
            width: px(6.),
            ..make_layout(vec![
                glyph_at(0., 0),
                glyph_at(1., 1),
                glyph_at(2., 2),
                glyph_at(3., 3),
            ])
        };
        let boundaries = layout.compute_wrap_boundaries("a aa", px(3.), None);
        assert_eq!(
            boundaries.iter().map(|at| at.glyph_ix).collect::<Vec<_>>(),
            [2, 3]
        );
    }

    #[test]
    fn fractional_row_and_glyph_boundaries_match_paint() {
        let advance = px(7.1);
        let len = 12;
        let layout = Arc::new(LineLayout {
            len,
            width: advance * len,
            ..make_layout(
                (0..len)
                    .map(|index| glyph_at((advance * index).0, index))
                    .collect(),
            )
        });
        let boundaries = (2..len)
            .step_by(2)
            .map(|glyph_ix| WrapBoundary {
                run_ix: 0,
                glyph_ix,
            })
            .collect();
        let layout = WrappedLineLayout {
            unwrapped_layout: layout,
            wrap_boundaries: boundaries,
            ..Default::default()
        };
        let origin = point(px(130.25), px(39.7));
        for height in (100..=200).map(|tenths| px(tenths as f32 / 10.)) {
            let placed = layout
                .placed(height, TextAlign::Center, px(100.))
                .at(origin);
            for index in 0..len {
                let at = placed
                    .position_for_index(index, WrapAffinity::Downstream)
                    .unwrap();
                assert_eq!(
                    placed.index_for_position(at),
                    Ok(index),
                    "{index} {height:?}"
                );
                if index % 2 == 1 {
                    let before = point(px(at.x.0.next_down()), at.y);
                    assert_eq!(placed.index_for_position(before), Ok(index - 1));
                }
            }
            for row in 1..layout.row_count() {
                let at = placed
                    .position_for_index(row * 2, WrapAffinity::Downstream)
                    .unwrap();
                let before = point(at.x + px(1.), px(at.y.0.next_down()));
                assert_eq!(placed.index_for_position(before), Ok(row * 2 - 2));
            }
        }
    }

    #[test]
    fn avoids_a_row_containing_only_the_space_between_words() {
        let layout = make_layout(vec![glyph_at(0., 0), glyph_at(1., 1), glyph_at(2., 2)]);
        let boundaries = layout.compute_wrap_boundaries("a b", px(1.), None);
        assert_eq!(
            boundaries.as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }]
        );
    }

    fn glyph_at(x: f32, index: usize) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(0),
            position: point(px(x), px(0.)),
            index,
            is_emoji: false,
        }
    }

    #[test]
    fn split_preserves_glyph_order_across_run_joins() {
        for indices in [
            [1, 1, 1, 1],
            [0, 0, 2, 3],
            [3, 1, 1, 0],
            [1, 3, 0, 2],
            [0, 2, 1, 0],
        ] {
            let source: Vec<_> = indices
                .iter()
                .enumerate()
                .map(|(x, &index)| glyph_at(x as f32, index))
                .collect();
            for join in 0..=source.len() {
                let mut glyphs = ShapedGlyphs::from_vec(source[..join].to_vec());
                let mut suffix = source[join..].iter().cloned().collect();
                glyphs.append(&mut suffix);
                assert_eq!(glyphs.order, ShapedGlyphs::from_vec(source.clone()).order);
                assert_eq!(suffix.order, GlyphIndexOrder::Constant);
                for split in 0..=4 {
                    let (left, right) = glyphs.split_at_index(split, px(10.));
                    for (half, is_right) in [(left, false), (right, true)] {
                        assert_eq!(half.order, ShapedGlyphs::from_vec(half.to_vec()).order);
                        let actual = half.iter().map(|g| (g.index, g.position.x));
                        let expected = source
                            .iter()
                            .filter(|g| (g.index >= split) == is_right)
                            .map(|g| {
                                if is_right {
                                    (g.index - split, g.position.x - px(10.))
                                } else {
                                    (g.index, g.position.x)
                                }
                            });
                        assert!(
                            actual.eq(expected),
                            "indices={indices:?}, join={join}, split={split}"
                        );
                    }
                }
            }
        }
    }

    fn make_layout(glyphs: Vec<ShapedGlyph>) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(100.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }],
            len: 0,
        }
    }

    fn glyph_x_positions(layout: &LineLayout) -> Vec<f32> {
        layout.runs[0]
            .glyphs
            .iter()
            .map(|g| f32::from(g.position.x))
            .collect()
    }

    #[test]
    fn closest_index_for_x_handles_empty_and_ltr_lines() {
        assert_eq!(make_layout(Vec::new()).closest_index_for_x(px(0.)), 0);

        let mut layout = make_layout(vec![glyph_at(0., 0)]);
        layout.width = px(10.);
        layout.len = 1;
        assert_eq!(layout.closest_index_for_x(px(4.9)), 0);
        assert_eq!(layout.closest_index_for_x(px(5.1)), 1);

        layout.runs[0].glyphs.push(glyph_at(10., 1));
        layout.width = px(20.);
        layout.len = 2;
        for (x, index) in [(5., 0), (5.1, 1), (14.9, 1), (15., 2), (20., 2)] {
            assert_eq!(layout.closest_index_for_x(px(x)), index, "x = {x}");
        }
    }

    fn assert_cluster_caret_after_translation(split_run: bool) {
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(5., 0),
            glyph_at(10., 3),
            glyph_at(15., 3),
        ]);
        layout.width = px(20.);
        layout.len = 6;
        if split_run {
            let glyphs = std::mem::take(&mut layout.runs[0].glyphs);
            layout.runs[0].glyphs = glyphs[..1].iter().cloned().collect();
            layout.runs.push(ShapedRun {
                font_id: FontId(1),
                glyphs: glyphs[1..].iter().cloned().collect(),
            });
        }
        let results = [0., 100.].map(|offset| {
            let placed = PlacedLine::new(&layout, &[], &[], px(18.), TextAlign::Left, px(20.))
                .at(point(px(offset), Pixels::ZERO));
            [6., 16.].map(|x| placed.closest_index_for_position(point(px(offset + x), px(1.))))
        });
        assert_eq!(results, [[Ok(3), Ok(6)]; 2]);
    }

    #[test]
    fn r2_cluster_caret_survives_translation() {
        assert_cluster_caret_after_translation(false);
    }

    #[test]
    fn r2_split_run_cluster_caret_survives_translation() {
        assert_cluster_caret_after_translation(true);
    }

    #[test]
    fn test_wrap_preserves_shaped_clusters() {
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(5., 0),
            glyph_at(10., 3),
            glyph_at(15., 3),
        ]);
        layout.width = px(20.);
        layout.len = "你好".len();
        assert_eq!(
            layout
                .compute_wrap_boundaries("你好", px(15.), None)
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );

        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 0)]);
        layout.width = px(20.);
        layout.len = 1;
        assert!(
            layout
                .compute_wrap_boundaries("a", px(10.), None)
                .is_empty()
        );
    }

    #[test]
    fn test_wrap_right_to_left_text() {
        // Boundaries name the logical first glyph of the next row; bidi rows are reshaped per row.
        for (text, indices, expected_boundaries) in [
            ("אבג דהו", vec![11, 9, 7, 6, 4, 2, 0], vec![2]),
            ("a אבג b", vec![0, 1, 6, 4, 2, 8, 9], vec![4, 6]),
        ] {
            let mut layout = make_layout(
                indices
                    .iter()
                    .enumerate()
                    .map(|(position, index)| glyph_at(position as f32 * 10., *index))
                    .collect(),
            );
            layout.width = px(indices.len() as f32 * 10.);
            layout.len = text.len();
            assert_eq!(
                layout.compute_wrap_boundaries(text, px(40.), None),
                expected_boundaries
                    .into_iter()
                    .map(|glyph_ix| WrapBoundary {
                        run_ix: 0,
                        glyph_ix
                    })
                    .collect::<SmallVec<[WrapBoundary; 1]>>(),
                "{text:?}",
            );
        }
    }

    #[test]
    fn test_wrap_ignores_breaks_inside_shaped_clusters() {
        let text = "x a-bcde";
        let mut layout = make_layout(
            [0, 1, 2, 5, 6, 7]
                .into_iter()
                .map(|index| glyph_at(index as f32 * 10., index))
                .collect(),
        );
        layout.width = px(80.);
        layout.len = text.len();
        assert_eq!(
            layout
                .compute_wrap_boundaries(text, px(60.), None)
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );
    }

    #[test]
    fn test_force_width_latin_unchanged() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(8., 1), glyph_at(16., 2)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_marks_not_advanced() {
        let cell_width = px(8.);
        // Simulates Thai "กี" — base consonant at x=0, combining vowel also at x=0
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // ี (combining mark, same x)
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0.]);
    }

    #[test]
    fn test_force_width_base_after_combining_mark() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(0., 3), glyph_at(8., 6)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 8.]);
    }

    #[test]
    fn test_force_width_multiple_combining_marks() {
        let cell_width = px(8.);
        // Simulates "ก้" — base + vowel + tone mark (two combining marks stacked)
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // vowel (combining)
            glyph_at(0., 6), // tone mark (combining)
            glyph_at(8., 9), // next base
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 0., 8.]);
    }

    #[test]
    fn test_force_width_corrects_drifted_base_positions() {
        let cell_width = px(8.);
        // Font metrics don't perfectly match cell grid — glyphs drift >1px from cell boundary
        let mut layout = make_layout(vec![
            glyph_at(0.5, 0),  // within 1px tolerance, kept as-is
            glyph_at(10.2, 1), // >1px off from 8.0, corrected
            glyph_at(19.8, 2), // >1px off from 16.0, corrected
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_mark_after_within_tolerance_base() {
        let cell_width = px(8.);
        // Base glyph is within 1px of grid so it keeps its shaped position.
        // The combining mark must align to the base's actual position, not the grid slot.
        let mut layout = make_layout(vec![glyph_at(0.5, 0), glyph_at(0.5, 3)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 0.5]);
    }

    #[test]
    fn test_wrap_ignores_the_sign_of_a_zero_wrap_width_in_the_cache() {
        let runs = [FontRun {
            len: 2,
            font_id: FontId(1),
        }];

        let cold_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        let cold = cold_cache.layout_wrapped_line("ab", px(0.), &runs, Some(px(0.)), None);

        let warm_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        warm_cache.layout_wrapped_line("ab", px(0.), &runs, Some(-px(0.)), None);
        let warm = warm_cache.layout_wrapped_line("ab", px(0.), &runs, Some(px(0.)), None);

        assert_eq!(warm.wrap_boundaries, cold.wrap_boundaries);
    }

    #[test]
    fn test_wrap_cache_distinguishes_max_lines() {
        let text = "one two three four five six";
        let runs = [FontRun {
            len: text.len(),
            font_id: FontId(1),
        }];
        let cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());

        let unclamped = cache.layout_wrapped_line(text, px(14.), &runs, Some(px(50.)), None);
        assert!(unclamped.wrap_boundaries.len() > 1);

        let clamped = cache.layout_wrapped_line(text, px(14.), &runs, Some(px(50.)), Some(1));
        assert!(clamped.wrap_boundaries.is_empty());
    }

    /// A one-run layout of ASCII `text` with every glyph 10px wide.
    fn monospaced(text: &str) -> LineLayout {
        let glyphs = (0..text.len())
            .map(|ix| glyph_at(ix as f32 * 10., ix))
            .collect();
        LineLayout {
            width: px(text.len() as f32 * 10.),
            len: text.len(),
            ..make_layout(glyphs)
        }
    }

    /// The rows `text` wraps into at `wrap_width`, each row the text between two wrap boundaries.
    fn wrapped_rows(text: &str, wrap_width: f32) -> Vec<String> {
        let layout = monospaced(text);
        let mut starts = layout
            .compute_wrap_boundaries(text, px(wrap_width), None)
            .iter()
            .map(|boundary| layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index)
            .collect::<Vec<_>>();
        starts.insert(0, 0);
        starts.push(text.len());
        starts
            .windows(2)
            .map(|row| text[row[0]..row[1]].to_owned())
            .collect()
    }

    #[test]
    fn test_wrap_hangs_a_space_that_overflows() {
        // "Address" fills 70px of 75; the space after it overflows on its own and hangs on the first row.
        assert_eq!(wrapped_rows("Address bar", 75.), ["Address ", "bar"]);
        // The word before the overflowing space fits, so it stays on its row instead of moving down.
        assert_eq!(wrapped_rows("ab cd ef", 55.), ["ab cd ", "ef"]);
        // Every space of a run past the edge hangs, and the next row starts at the next word.
        assert_eq!(wrapped_rows("ab   cd", 25.), ["ab   ", "cd"]);
        // A space at the end of the text hangs too, so it never makes a row of its own.
        assert_eq!(wrapped_rows("Address ", 75.), ["Address "]);
        // A space that fits still breaks before the next word as before.
        assert_eq!(wrapped_rows("ab cd", 35.), ["ab ", "cd"]);
    }

    #[test]
    fn test_wrap_leading_whitespace_still_breaks() {
        // Before the first word nothing hangs, so an indent wider than the room still breaks.
        assert_eq!(wrapped_rows("    ab", 25.), ["  ", "  ", "ab"]);
    }

    #[test]
    fn test_wrap_no_row_starts_with_a_space() {
        let text = "Show the address bar above the list";
        for wrap_width in (30..=text.len() * 10).step_by(5) {
            let rows = wrapped_rows(text, wrap_width as f32);
            assert_eq!(rows.concat(), text);
            for row in &rows[1..] {
                assert!(!row.starts_with(' '), "{rows:?} at {wrap_width}");
            }
            for row in &rows {
                let ink = row.trim_end_matches(' ').len() as f32 * 10.;
                assert!(ink <= wrap_width as f32, "{rows:?} at {wrap_width}");
            }
        }
    }
}
