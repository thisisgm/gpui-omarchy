use crate::{FontId, GlyphId, Pixels, PlatformTextSystem, Point, SharedString, Size, point, px};
use collections::FxHashMap;
use parking_lot::{Mutex, RwLock, RwLockUpgradableReadGuard};
use smallvec::SmallVec;
use std::{
    borrow::Borrow,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::line_wrapper::{break_at, line_breaks};
use unicode_bidi::{BidiInfo, Level};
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
    pub glyphs: Vec<ShapedGlyph>,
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

impl LineLayout {
    /// The index for the character at the given x coordinate
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x >= self.width {
            None
        } else {
            for run in self.runs.iter().rev() {
                for glyph in run.glyphs.iter().rev() {
                    if glyph.position.x <= x {
                        return Some(glyph.index);
                    }
                }
            }
            Some(0)
        }
    }

    /// closest_index_for_x returns the character boundary closest to the given x coordinate
    /// (e.g. to handle aligning up/down arrow keys)
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        let mut prev_index = 0;
        let mut prev_x = px(0.);

        for run in self.runs.iter() {
            for glyph in run.glyphs.iter() {
                if glyph.position.x >= x {
                    if glyph.position.x - x < x - prev_x {
                        return glyph.index;
                    } else {
                        return prev_index;
                    }
                }
                prev_index = glyph.index;
                prev_x = glyph.position.x;
            }
        }

        if self.len == 1 {
            if x > self.width / 2. {
                return 1;
            } else {
                return 0;
            }
        }

        self.len
    }

    /// The x position of the character at the given index
    pub fn x_for_index(&self, index: usize) -> Pixels {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return glyph.position.x;
                }
            }
        }
        self.width
    }

    /// The corresponding Font at the given index
    pub fn font_id_for_index(&self, index: usize) -> Option<FontId> {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return Some(run.font_id);
                }
            }
        }
        None
    }

    /// Split this layout at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)` with original positions.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        let x_offset = self.x_for_index(byte_index);

        // Partition glyph runs. A single run may contribute glyphs to both halves.
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let split_pos = run.glyphs.partition_point(|g| g.index < byte_index);

            if split_pos > 0 {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[..split_pos].to_vec(),
                });
            }

            if split_pos < run.glyphs.len() {
                let right_glyphs = run.glyphs[split_pos..]
                    .iter()
                    .map(|g| ShapedGlyph {
                        id: g.id,
                        position: point(g.position.x - x_offset, g.position.y),
                        index: g.index - byte_index,
                        is_emoji: g.is_emoji,
                    })
                    .collect();
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: right_glyphs,
                });
            }
        }

        let left = LineLayout {
            font_size: self.font_size,
            width: x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: left_runs,
            len: byte_index,
        };

        let right = LineLayout {
            font_size: self.font_size,
            width: self.width - x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: right_runs,
            len: self.len - byte_index,
        };

        (left, right)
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
                let (index, boundary, prefix_width) = candidate
                    .take()
                    .filter(|_| !mandatory)
                    .unwrap_or((index, boundary, width - advance));
                last_wrap = index;
                width -= prefix_width;
                boundaries.push(boundary);
                if boundaries.len() == max_breaks {
                    break;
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

    // Rows with bidi text are shaped separately, in logical row order.
    pub(super) bidi_rows: Vec<BidiRow>,
}

/// A row of a wrapped bidi line, shaped on its own with glyphs in visual order.
#[derive(Debug)]
pub(super) struct BidiRow {
    /// The byte index in the line where this row starts.
    pub(super) start: usize,
    /// The shaped row; glyph indices are relative to `start`.
    pub(super) layout: LineLayout,
    /// Whether the row's paragraph runs right to left.
    rtl: bool,
    /// Caret x for each cluster start and for the row end, by ascending byte index.
    carets: Vec<(usize, Pixels)>,
}

impl BidiRow {
    /// `levels` holds the resolved bidi level of each byte of the row.
    fn new(start: usize, layout: LineLayout, rtl: bool, levels: &[Level]) -> Self {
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
        Self {
            start,
            layout,
            rtl,
            carets,
        }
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
    /// The length of the underlying text, in utf8 bytes.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// The width of this line, in pixels, whether or not it was wrapped.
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
            height: line_height * (self.wrap_boundaries.len() + 1),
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
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, false)
    }

    /// The closest index to a given position in this layout for the given line height.
    ///
    /// Closest means the character boundary closest to the given position.
    ///
    /// See also [`LineLayout::closest_index_for_x`].
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, true)
    }

    fn _index_for_position(
        &self,
        mut position: Point<Pixels>,
        line_height: Pixels,
        closest: bool,
    ) -> Result<usize, usize> {
        let wrapped_line_ix = (position.y / line_height) as usize;

        if !self.bidi_rows.is_empty() {
            let Some(row) = self.bidi_rows.get(wrapped_line_ix) else {
                return Err(0);
            };
            // As on wrapped lines without bidi text, a row start index draws on the row before.
            if position.x < Pixels::ZERO {
                return Err(row.start + row.edge_index(false));
            }
            if position.x >= row.layout.width {
                return Err(row.start + row.edge_index(true));
            }
            let local_index = if closest {
                Some(row.closest_index_for_x(position.x))
            } else {
                row.layout.index_for_x(position.x)
            };
            return local_index
                .map(|index| row.start + index)
                .ok_or(row.start + row.edge_index(true));
        }

        let wrapped_line_start_index;
        let wrapped_line_start_x;
        if wrapped_line_ix > 0 {
            let Some(line_start_boundary) = self.wrap_boundaries.get(wrapped_line_ix - 1) else {
                return Err(0);
            };
            let run = &self.unwrapped_layout.runs[line_start_boundary.run_ix];
            let glyph = &run.glyphs[line_start_boundary.glyph_ix];
            wrapped_line_start_index = glyph.index;
            wrapped_line_start_x = glyph.position.x;
        } else {
            wrapped_line_start_index = 0;
            wrapped_line_start_x = Pixels::ZERO;
        };

        let wrapped_line_end_index;
        let wrapped_line_end_x;
        if wrapped_line_ix < self.wrap_boundaries.len() {
            let next_wrap_boundary_ix = wrapped_line_ix;
            let next_wrap_boundary = self.wrap_boundaries[next_wrap_boundary_ix];
            let run = &self.unwrapped_layout.runs[next_wrap_boundary.run_ix];
            let glyph = &run.glyphs[next_wrap_boundary.glyph_ix];
            wrapped_line_end_index = glyph.index;
            wrapped_line_end_x = glyph.position.x;
        } else {
            wrapped_line_end_index = self.unwrapped_layout.len;
            wrapped_line_end_x = self.unwrapped_layout.width;
        };

        let mut position_in_unwrapped_line = position;
        position_in_unwrapped_line.x += wrapped_line_start_x;
        if position_in_unwrapped_line.x < wrapped_line_start_x {
            Err(wrapped_line_start_index)
        } else if position_in_unwrapped_line.x >= wrapped_line_end_x {
            Err(wrapped_line_end_index)
        } else {
            if closest {
                Ok(self
                    .unwrapped_layout
                    .closest_index_for_x(position_in_unwrapped_line.x))
            } else {
                // The shaper can place a trailing zero-width wrap boundary glyph slightly past
                // the line's width, so the row can extend past where `index_for_x` has glyphs.
                self.unwrapped_layout
                    .index_for_x(position_in_unwrapped_line.x)
                    .ok_or(wrapped_line_end_index)
            }
        }
    }

    /// Returns the pixel position for the given byte index.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        if !self.bidi_rows.is_empty() {
            // A wrap boundary index belongs to the end of the row before it, as below.
            let row_ix = self
                .bidi_rows
                .partition_point(|row| row.start < index)
                .saturating_sub(1);
            let row = &self.bidi_rows[row_ix];
            let local = index - row.start;
            if local > row.layout.len {
                return None;
            }
            return Some(point(row.x_for_index(local), line_height * row_ix));
        }

        let mut line_start_ix = 0;
        let mut line_end_indices = self
            .wrap_boundaries
            .iter()
            .map(|wrap_boundary| {
                let run = &self.unwrapped_layout.runs[wrap_boundary.run_ix];
                let glyph = &run.glyphs[wrap_boundary.glyph_ix];
                glyph.index
            })
            .chain([self.len()])
            .enumerate();
        for (ix, line_end_ix) in line_end_indices {
            let line_y = ix as f32 * line_height;
            if index < line_start_ix {
                break;
            } else if index > line_end_ix {
                line_start_ix = line_end_ix;
                continue;
            } else {
                let line_start_x = self.unwrapped_layout.x_for_index(line_start_ix);
                let x = self.unwrapped_layout.x_for_index(index) - line_start_x;
                return Some(point(x, line_y));
            }
        }

        None
    }
}

pub(crate) struct LineLayoutCache {
    previous_frame: Mutex<FrameCache>,
    current_frame: RwLock<FrameCache>,
    platform_text_system: Arc<dyn PlatformTextSystem>,
    /// Advances when [`TextSystem::add_fonts`] successfully changes the font database.
    font_generation: Arc<AtomicUsize>,
    /// Records the generation represented by both frame caches.
    cached_font_generation: AtomicUsize,
}

#[derive(Default)]
struct FrameCache {
    lines: FxHashMap<Arc<CacheKey>, Arc<LineLayout>>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Arc<WrappedLineLayout>>,
    used_lines: Vec<Arc<CacheKey>>,
    used_wrapped_lines: Vec<Arc<CacheKey>>,

    // Content-addressable caches keyed by caller-provided text hash + layout params.
    // These allow cache hits without materializing a contiguous `SharedString`.
    //
    // IMPORTANT: To support allocation-free lookups, we store these maps using a key type
    // (`HashedCacheKeyRef`) that can be computed without building a contiguous `&str`/`SharedString`.
    // On miss, we allocate once and store under an owned `HashedCacheKey`.
    lines_by_hash: FxHashMap<Arc<HashedCacheKey>, Arc<LineLayout>>,
    wrapped_lines_by_hash: FxHashMap<Arc<HashedCacheKey>, Arc<WrappedLineLayout>>,
    used_lines_by_hash: Vec<Arc<HashedCacheKey>>,
    used_wrapped_lines_by_hash: Vec<Arc<HashedCacheKey>>,
}

#[derive(Clone, Default)]
pub(crate) struct LineLayoutIndex {
    font_generation: usize,
    lines_index: usize,
    wrapped_lines_index: usize,
    lines_by_hash_index: usize,
    wrapped_lines_by_hash_index: usize,
}

impl LineLayoutCache {
    pub fn new(
        platform_text_system: Arc<dyn PlatformTextSystem>,
        font_generation: Arc<AtomicUsize>,
    ) -> Self {
        let cached_font_generation = font_generation.load(Ordering::Acquire);
        Self {
            previous_frame: Mutex::default(),
            current_frame: RwLock::default(),
            platform_text_system,
            font_generation,
            cached_font_generation: AtomicUsize::new(cached_font_generation),
        }
    }

    pub fn layout_index(&self) -> LineLayoutIndex {
        let font_generation = self.clear_if_font_generation_changed();
        let frame = self.current_frame.read();
        LineLayoutIndex {
            font_generation,
            lines_index: frame.used_lines.len(),
            wrapped_lines_index: frame.used_wrapped_lines.len(),
            lines_by_hash_index: frame.used_lines_by_hash.len(),
            wrapped_lines_by_hash_index: frame.used_wrapped_lines_by_hash.len(),
        }
    }

    pub fn reuse_layouts(&self, range: Range<LineLayoutIndex>) {
        let font_generation = self.clear_if_font_generation_changed();
        if range.start.font_generation != font_generation
            || range.end.font_generation != font_generation
        {
            return;
        }
        let mut current_frame = &mut *self.current_frame.write();
        let mut previous_frame = &mut *self.previous_frame.lock();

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

        for key in &previous_frame.used_lines_by_hash
            [range.start.lines_by_hash_index..range.end.lines_by_hash_index]
        {
            if let Some((key, line)) = previous_frame.lines_by_hash.remove_entry(key) {
                current_frame.lines_by_hash.insert(key, line);
            }
            current_frame.used_lines_by_hash.push(key.clone());
        }

        for key in &previous_frame.used_wrapped_lines_by_hash
            [range.start.wrapped_lines_by_hash_index..range.end.wrapped_lines_by_hash_index]
        {
            if let Some((key, line)) = previous_frame.wrapped_lines_by_hash.remove_entry(key) {
                current_frame.wrapped_lines_by_hash.insert(key, line);
            }
            current_frame.used_wrapped_lines_by_hash.push(key.clone());
        }
    }

    pub fn truncate_layouts(&self, index: LineLayoutIndex) {
        let font_generation = self.clear_if_font_generation_changed();
        if index.font_generation != font_generation {
            return;
        }
        let mut current_frame = &mut *self.current_frame.write();
        current_frame.used_lines.truncate(index.lines_index);
        current_frame
            .used_wrapped_lines
            .truncate(index.wrapped_lines_index);
        current_frame
            .used_lines_by_hash
            .truncate(index.lines_by_hash_index);
        current_frame
            .used_wrapped_lines_by_hash
            .truncate(index.wrapped_lines_by_hash_index);
    }

    pub fn finish_frame(&self) {
        let _font_generation = self.clear_if_font_generation_changed();
        let mut curr_frame = self.current_frame.write();
        let mut prev_frame = self.previous_frame.lock();
        std::mem::swap(&mut *prev_frame, &mut *curr_frame);
        curr_frame.lines.clear();
        curr_frame.wrapped_lines.clear();
        curr_frame.used_lines.clear();
        curr_frame.used_wrapped_lines.clear();

        curr_frame.lines_by_hash.clear();
        curr_frame.wrapped_lines_by_hash.clear();
        curr_frame.used_lines_by_hash.clear();
        curr_frame.used_wrapped_lines_by_hash.clear();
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

        let current_frame = self.current_frame.upgradable_read();
        if let Some(layout) = current_frame.wrapped_lines.get(key) {
            return layout.clone();
        }

        let previous_frame_entry = self.previous_frame.lock().wrapped_lines.remove_entry(key);
        if let Some((key, layout)) = previous_frame_entry {
            let mut current_frame = RwLockUpgradableReadGuard::upgrade(current_frame);
            current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            current_frame.used_wrapped_lines.push(key);
            layout
        } else {
            drop(current_frame);
            let text = SharedString::from(text);
            let unwrapped_layout = self.layout_line::<&SharedString>(&text, font_size, runs, None);
            let wrap_boundaries = if let Some(wrap_width) = wrap_width {
                unwrapped_layout.compute_wrap_boundaries(text.as_ref(), wrap_width, max_lines)
            } else {
                SmallVec::new()
            };
            let bidi_rows = if wrap_boundaries.is_empty() || text.is_ascii() {
                Vec::new()
            } else {
                let bidi = BidiInfo::new(&text, None);
                if bidi.has_rtl() {
                    self.shape_bidi_rows(
                        &text,
                        font_size,
                        runs,
                        &unwrapped_layout,
                        &wrap_boundaries,
                        &bidi,
                    )
                } else {
                    Vec::new()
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

            let mut current_frame = self.current_frame.write();
            current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            current_frame.used_wrapped_lines.push(key);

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
                        glyphs: vec![glyph],
                    });
                }
            }
            shaped.len = row.len();
            shaped.ascent = layout.ascent;
            shaped.descent = layout.descent;
            let row_bidi = BidiInfo::new(row, Some(level));
            let mut levels = row_bidi.levels.clone();
            for paragraph in &row_bidi.paragraphs {
                let range = paragraph.range.clone();
                levels[range.clone()]
                    .copy_from_slice(&row_bidi.reordered_levels(paragraph, range.clone())[range]);
            }
            rows.push(BidiRow::new(start, shaped, level.is_rtl(), &levels));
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

        let current_frame = self.current_frame.upgradable_read();
        if let Some(layout) = current_frame.lines.get(key) {
            return layout.clone();
        }

        let mut current_frame = RwLockUpgradableReadGuard::upgrade(current_frame);
        if let Some((key, layout)) = self.previous_frame.lock().lines.remove_entry(key) {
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

    /// Try to retrieve a previously-shaped line layout using a caller-provided content hash.
    ///
    /// This is a *non-allocating* cache probe: it does not materialize any text. If the layout
    /// is not already cached in either the current frame or previous frame, returns `None`.
    ///
    /// Contract (caller enforced):
    /// - Same `text_hash` implies identical text content (collision risk accepted by caller).
    /// - `text_len` should be the UTF-8 byte length of the text (helps reduce accidental collisions).
    pub fn try_layout_line_by_hash(
        &self,
        text_hash: u64,
        text_len: usize,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
    ) -> Option<Arc<LineLayout>> {
        let _font_generation = self.clear_if_font_generation_changed();
        let key_ref = HashedCacheKeyRef {
            text_hash,
            text_len,
            font_size,
            runs,
            wrap_width: None,
            force_width,
        };

        let current_frame = self.current_frame.read();
        if let Some((_, layout)) = current_frame.lines_by_hash.iter().find(|(key, _)| {
            HashedCacheKeyRef {
                text_hash: key.text_hash,
                text_len: key.text_len,
                font_size: key.font_size,
                runs: key.runs.as_slice(),
                wrap_width: key.wrap_width,
                force_width: key.force_width,
            } == key_ref
        }) {
            return Some(layout.clone());
        }

        let previous_frame = self.previous_frame.lock();
        if let Some((_, layout)) = previous_frame.lines_by_hash.iter().find(|(key, _)| {
            HashedCacheKeyRef {
                text_hash: key.text_hash,
                text_len: key.text_len,
                font_size: key.font_size,
                runs: key.runs.as_slice(),
                wrap_width: key.wrap_width,
                force_width: key.force_width,
            } == key_ref
        }) {
            return Some(layout.clone());
        }

        None
    }

    /// Layout a line of text using a caller-provided content hash as the cache key.
    ///
    /// This enables cache hits without materializing a contiguous `SharedString` for `text`.
    /// If the cache misses, `materialize_text` is invoked to produce the `SharedString` for shaping.
    ///
    /// Contract (caller enforced):
    /// - Same `text_hash` implies identical text content (collision risk accepted by caller).
    /// - `text_len` should be the UTF-8 byte length of the text (helps reduce accidental collisions).
    pub fn layout_line_by_hash(
        &self,
        text_hash: u64,
        text_len: usize,
        font_size: Pixels,
        runs: &[FontRun],
        force_width: Option<Pixels>,
        materialize_text: impl FnOnce() -> SharedString,
    ) -> Arc<LineLayout> {
        let _font_generation = self.clear_if_font_generation_changed();
        let key_ref = HashedCacheKeyRef {
            text_hash,
            text_len,
            font_size,
            runs,
            wrap_width: None,
            force_width,
        };

        // Fast path: already cached (no allocation).
        let current_frame = self.current_frame.upgradable_read();
        if let Some((_, layout)) = current_frame.lines_by_hash.iter().find(|(key, _)| {
            HashedCacheKeyRef {
                text_hash: key.text_hash,
                text_len: key.text_len,
                font_size: key.font_size,
                runs: key.runs.as_slice(),
                wrap_width: key.wrap_width,
                force_width: key.force_width,
            } == key_ref
        }) {
            return layout.clone();
        }

        let mut current_frame = RwLockUpgradableReadGuard::upgrade(current_frame);

        // Try to reuse from previous frame without allocating; do a linear scan to find a matching key.
        // (We avoid `drain()` here because it would eagerly move all entries.)
        let mut previous_frame = self.previous_frame.lock();
        if let Some(existing_key) = previous_frame
            .used_lines_by_hash
            .iter()
            .find(|key| {
                HashedCacheKeyRef {
                    text_hash: key.text_hash,
                    text_len: key.text_len,
                    font_size: key.font_size,
                    runs: key.runs.as_slice(),
                    wrap_width: key.wrap_width,
                    force_width: key.force_width,
                } == key_ref
            })
            .cloned()
        {
            if let Some((key, layout)) = previous_frame.lines_by_hash.remove_entry(&existing_key) {
                current_frame
                    .lines_by_hash
                    .insert(key.clone(), layout.clone());
                current_frame.used_lines_by_hash.push(key);
                return layout;
            }
        }

        let text = materialize_text();
        let mut layout = self
            .platform_text_system
            .layout_line(&text, font_size, runs);

        if let Some(force_width) = force_width {
            apply_force_width_to_layout(&mut layout, force_width);
        }

        let key = Arc::new(HashedCacheKey {
            text_hash,
            text_len,
            font_size,
            runs: SmallVec::from(runs),
            wrap_width: None,
            force_width,
        });
        let layout = Arc::new(layout);
        current_frame
            .lines_by_hash
            .insert(key.clone(), layout.clone());
        current_frame.used_lines_by_hash.push(key);
        layout
    }

    fn clear_if_font_generation_changed(&self) -> usize {
        let font_generation = self.font_generation.load(Ordering::Acquire);
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let mut current_frame = self.current_frame.write();
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        *current_frame = FrameCache::default();
        *self.previous_frame.lock() = FrameCache::default();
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
        for glyph in run.glyphs.iter_mut() {
            let shaped_x = glyph.position.x;

            if shaped_x > last_base_shaped_x + force_width * 0.5 {
                let forced_x = glyph_pos * force_width;
                if (shaped_x - forced_x).abs() > px(1.) {
                    glyph.position.x = forced_x;
                }
                last_base_shaped_x = shaped_x;
                last_base_actual_x = glyph.position.x;
                glyph_pos += 1;
            } else {
                glyph.position.x = last_base_actual_x + (shaped_x - last_base_shaped_x);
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

#[derive(Clone, Debug)]
struct HashedCacheKey {
    text_hash: u64,
    text_len: usize,
    font_size: Pixels,
    runs: SmallVec<[FontRun; 1]>,
    wrap_width: Option<Pixels>,
    force_width: Option<Pixels>,
}

#[derive(Copy, Clone)]
struct HashedCacheKeyRef<'a> {
    text_hash: u64,
    text_len: usize,
    font_size: Pixels,
    runs: &'a [FontRun],
    wrap_width: Option<Pixels>,
    force_width: Option<Pixels>,
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl PartialEq for HashedCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.text_hash == other.text_hash
            && self.text_len == other.text_len
            && self.font_size == other.font_size
            && self.runs.as_slice() == other.runs.as_slice()
            && self.wrap_width == other.wrap_width
            && self.force_width == other.force_width
    }
}

impl Eq for HashedCacheKey {}

impl Hash for HashedCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text_hash.hash(state);
        self.text_len.hash(state);
        self.font_size.hash(state);
        self.runs.as_slice().hash(state);
        self.wrap_width.hash(state);
        self.force_width.hash(state);
    }
}

impl PartialEq for HashedCacheKeyRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.text_hash == other.text_hash
            && self.text_len == other.text_len
            && self.font_size == other.font_size
            && self.runs == other.runs
            && self.wrap_width == other.wrap_width
            && self.force_width == other.force_width
    }
}

impl Eq for HashedCacheKeyRef<'_> {}

impl Hash for HashedCacheKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text_hash.hash(state);
        self.text_len.hash(state);
        self.font_size.hash(state);
        self.runs.hash(state);
        self.wrap_width.hash(state);
        self.force_width.hash(state);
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
    use crate::GlyphId;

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
            assert_eq!((row.start, row.layout.len), (start, len));
            assert!(row.rtl);
            assert_eq!(row.layout.ascent, unwrapped.ascent);
            assert_eq!(row.layout.descent, unwrapped.descent);
        }
        // The layout backend sees the RTL mark, but the painted row has only its own bytes.
        let glyphs = &rows[1].layout.runs[0].glyphs;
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

    fn make_layout(glyphs: Vec<ShapedGlyph>) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(100.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs,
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
