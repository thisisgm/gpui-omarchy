//! Finds the parts of a window that changed since its last present, so that the compositor can
//! skip the rest. The whole window is still drawn: this only tells what is new about it.

use crate::WgpuAtlas;
use crate::wgpu_renderer::{instance_bytes, shows_blur};
use gpui::{
    AtlasTextureId, AtlasTile, BackdropBlur, Bounds, DevicePixels, PaintedPath, PathCurve,
    PathPaint, PathTile, Primitive, PrimitiveBatch, Quad, ScaledPixels, Scene, Shadow, Size,
    TransformationMatrix, TrimBuffer, Underline, trim_buffer,
};
use gpui_util::collections::{FxHashMap, FxHasher};
use smallvec::SmallVec;
use std::{ffi::OsStr, hash::Hasher as _, mem::offset_of};

/// The most rectangles one present reports.
const MAX_RECTS: usize = 8;

/// Damage that covers more of the window than this is reported as all of it.
const MAX_AREA_PERCENT: i64 = 60;

/// How far antialiasing may reach past the bounds of a primitive, in pixels.
const ANTIALIASING_PAD: f32 = 1.;

/// A transformed sprite that reaches further than this has no bounds here, because rounding could
/// move its edges by more than the margin around them. Nearer ones are off by half a pixel at most.
const MAX_TRANSFORMED_REACH: f32 = (1 << 20) as f32;

/// Turns all of this off if set to anything but an empty value or `0`.
pub(crate) const DISABLE_PARTIAL_DAMAGE_VARIABLE: &str = "GPUI_DISABLE_PARTIAL_DAMAGE";

pub(crate) type PresentDamage = SmallVec<[wgpu::wgt::Rect<u32>; MAX_RECTS]>;

fn partial_damage_enabled(disable: Option<&OsStr>) -> bool {
    disable.is_none_or(|value| value.is_empty() || value == "0")
}

/// An area of the window, in whole pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DamageRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl DamageRect {
    fn window(viewport: Size<DevicePixels>) -> Self {
        Self {
            left: 0,
            top: 0,
            right: viewport.width.0,
            bottom: viewport.height.0,
        }
    }

    /// Every pixel that a primitive with these bounds can touch.
    fn covering(
        bounds: Bounds<ScaledPixels>,
        mask: Bounds<ScaledPixels>,
        viewport: Size<DevicePixels>,
    ) -> Self {
        // An edge that isn't a number loses to one that is, so a mask like that clips nothing.
        let left = bounds.left().0.max(mask.left().0);
        let top = bounds.top().0.max(mask.top().0);
        let right = bounds.right().0.min(mask.right().0);
        let bottom = bounds.bottom().0.min(mask.bottom().0);
        let (width, height) = (viewport.width.0, viewport.height.0);
        if [left, top, right, bottom].iter().any(|edge| edge.is_nan()) {
            return Self::window(viewport);
        }
        let start = |edge: f32| (edge.floor() - ANTIALIASING_PAD).max(0.) as i32;
        let end = |edge: f32, limit: i32| ((edge.ceil() + ANTIALIASING_PAD) as i32).min(limit);
        Self {
            left: start(left),
            top: start(top),
            right: end(right, width),
            bottom: end(bottom, height),
        }
    }

    fn is_empty(&self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    fn area(&self) -> i64 {
        i64::from(self.right - self.left) * i64::from(self.bottom - self.top)
    }

    /// The part of a blur that shows something from within this area, given the area it is drawn in
    /// and how far it reads.
    fn blurred_into(&self, blur: &Self, reach: i32) -> Self {
        #[cfg(test)]
        BLUR_STEPS.set(BLUR_STEPS.get() + 1);
        Self {
            left: (self.left - reach).max(blur.left),
            top: (self.top - reach).max(blur.top),
            right: (self.right + reach).min(blur.right),
            bottom: (self.bottom + reach).min(blur.bottom),
        }
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How often a thread looked at what a blur shows of an area.
    pub(crate) static BLUR_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Areas that changed. There are only so many, however many are added.
#[derive(Default)]
struct Damage {
    everything: bool,
    rects: SmallVec<[DamageRect; MAX_RECTS]>,
}

impl Damage {
    /// Adds an area, joined with one that is there already if that covers nothing else, or if
    /// there is no room left.
    fn add(&mut self, rect: DamageRect) {
        let covered = |held: &DamageRect| held.union(&rect) == *held;
        if rect.is_empty() || self.rects.iter().any(covered) {
            return;
        }
        let closest = self
            .rects
            .iter()
            .map(|held| held.union(&rect).area() - held.area() - rect.area())
            .enumerate()
            .min_by_key(|&(_, extra)| extra);
        match closest {
            Some((index, extra)) if extra <= 0 || self.rects.len() == MAX_RECTS => {
                let joined = self.rects.swap_remove(index).union(&rect);
                self.add(joined);
            }
            _ => self.rects.push(rect),
        }
    }

    /// Adds what a blur shows of the areas so far. This takes the same time for every blur.
    fn blur(&mut self, blur: &DamageRect, reach: i32) {
        for rect in self.rects.clone() {
            self.add(rect.blurred_into(blur, reach));
        }
    }
}

/// A primitive as it was drawn. The hash is of everything that decides its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Painted {
    rect: DamageRect,
    hash: u64,
}

/// A primitive of a frame with blurs that matters for what those show.
struct Mark {
    /// Its place among the primitives of the frame.
    index: usize,
    kind: MarkKind,
}

enum MarkKind {
    /// It shows a new upload.
    Uploaded,
    /// It is a blur, which reads this far around its bounds.
    Blur { reach: i32 },
}

/// The part of each atlas texture that the next frame uploads. Adding an upload and looking up a
/// sprite take the same time however many textures there are.
#[derive(Default)]
pub(crate) struct UploadedAreas {
    areas: FxHashMap<AtlasTextureId, Bounds<DevicePixels>>,
    /// How often an entry was looked at.
    #[cfg(test)]
    pub(crate) lookups: std::cell::Cell<usize>,
}

impl UploadedAreas {
    pub(crate) fn clear(&mut self) {
        self.areas.clear();
    }

    pub(crate) fn add(&mut self, texture: AtlasTextureId, uploaded: Bounds<DevicePixels>) {
        #[cfg(test)]
        self.lookups.update(|lookups| lookups + 1);
        self.areas
            .entry(texture)
            .and_modify(|area| *area = area.union(&uploaded))
            .or_insert(uploaded);
    }

    fn contain_part_of(&self, tile: &AtlasTile) -> bool {
        if self.areas.is_empty() {
            return false;
        }
        #[cfg(test)]
        self.lookups.update(|lookups| lookups + 1);
        let area = self.areas.get(&tile.texture_id);
        area.is_some_and(|area| area.intersects(&tile.bounds))
    }
}

/// Finds what changed between one frame and the next. Every buffer is reused, so frames of a
/// steady size allocate nothing.
#[derive(Default)]
pub(crate) struct DamageTracker {
    enabled: bool,
    /// What the last frame depended on besides its primitives, or `None` if the next frame has
    /// nothing to be compared with.
    last_frame: Option<FrameState>,
    /// The primitives of the last two frames, in the order they were drawn.
    previous: Vec<Painted>,
    current: Vec<Painted>,
    pending: Damage,
    /// Empty if the whole window is damaged anyway.
    pub(crate) uploads: UploadedAreas,
    path: PathData,
    common: CommonOrder,
    /// The blurs of the last frame and what it uploaded, in the order they were drawn. Empty if it
    /// had no blurs.
    marks: Vec<Mark>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FrameState {
    size: Size<DevicePixels>,
    /// See [`WgpuAtlas::pending_changes`].
    atlas: (u64, u64),
}

impl DamageTracker {
    /// `supported` is whether the window can be presented in parts, and `disable` is the value of
    /// [`DISABLE_PARTIAL_DAMAGE_VARIABLE`].
    pub(crate) fn new(supported: bool, disable: Option<&OsStr>) -> Self {
        Self {
            enabled: supported && partial_damage_enabled(disable),
            ..Self::default()
        }
    }

    /// Makes the next frame count as changed everywhere.
    pub(crate) fn invalidate(&mut self) {
        self.last_frame = None;
    }

    /// Adds what is different about `scene` to the damage. This has to come before the frame is
    /// drawn, as that empties the list of pending uploads.
    pub(crate) fn record(&mut self, scene: &Scene, size: Size<DevicePixels>, atlas: &WgpuAtlas) {
        if !self.enabled {
            return;
        }
        let last_frame = self.last_frame;
        let mut everything = self.pending.everything;
        let atlas = atlas.pending_changes(&mut self.uploads, |atlas| {
            everything |= last_frame != Some(FrameState { size, atlas });
            !everything
        });
        self.last_frame = Some(FrameState { size, atlas });
        self.pending.everything = everything;
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        self.paint(scene, size);

        if !everything {
            self.damage_changes();
        }
        let area: i64 = self.pending.rects.iter().map(DamageRect::area).sum();
        let window = i64::from(size.width.0) * i64::from(size.height.0);
        self.pending.everything |= area * 100 > window * MAX_AREA_PERCENT;
    }

    /// Damages what changed between the last two frames, and where blurs show it. This goes once
    /// through the frame in the order it is drawn, as a blur shows only what is drawn before it.
    fn damage_changes(&mut self) {
        let mut changed = Damage::default();
        let mut marks = self.marks.iter().peekable();
        let mut pass_marks = |changed: &mut Damage, end: usize| {
            while let Some(mark) = marks.next_if(|mark| mark.index < end) {
                let rect = self.current[mark.index].rect;
                match mark.kind {
                    MarkKind::Uploaded => changed.add(rect),
                    MarkKind::Blur { reach } => changed.blur(&rect, reach),
                }
            }
        };
        self.common
            .each_change(&self.previous, &self.current, |index, rect| {
                pass_marks(&mut changed, index);
                changed.add(rect);
            });
        pass_marks(&mut changed, usize::MAX);
        for rect in changed.rects {
            self.pending.add(rect);
        }
    }

    /// The areas that changed since the last present that worked. None means everywhere.
    pub(crate) fn rects(&self) -> PresentDamage {
        if !self.enabled || self.pending.everything {
            return SmallVec::new();
        }
        if self.pending.rects.is_empty() {
            // Nothing changed, which an empty list can't say.
            return SmallVec::from_iter([wgpu::wgt::Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            }]);
        }
        let rects = self.pending.rects.iter();
        rects
            .map(|rect| wgpu::wgt::Rect {
                x: rect.left as u32,
                y: rect.top as u32,
                w: (rect.right - rect.left) as u32,
                h: (rect.bottom - rect.top) as u32,
            })
            .collect()
    }

    /// Forgets the damage, now that the compositor knows about it.
    pub(crate) fn presented(&mut self) {
        self.pending = Damage::default();
    }

    /// Gives back what the last frame didn't need.
    pub(crate) fn trim(&mut self) {
        let buffers: [&mut dyn TrimBuffer; 11] = [
            &mut self.previous,
            &mut self.current,
            &mut self.uploads.areas,
            &mut self.path.paints,
            &mut self.path.curves,
            &mut self.path.tiles,
            &mut self.common.positions,
            &mut self.common.later,
            &mut self.common.matches,
            &mut self.common.ends,
            &mut self.marks,
        ];
        for buffer in buffers {
            let used = buffer.len();
            trim_buffer(buffer, used);
        }
    }

    /// Lists the primitives of `scene`. The list says in which order they are drawn, so their
    /// order numbers, which shift when anything is added below them, are left out of the hashes.
    fn paint(&mut self, scene: &Scene, size: Size<DevicePixels>) {
        self.marks.clear();
        let has_blurs = scene
            .backdrop_blurs
            .iter()
            .any(|blur| shows_blur(blur, size));
        for batch in scene.batches() {
            match batch {
                PrimitiveBatch::Shadows(range) => {
                    for shadow in &scene.shadows[range] {
                        // The bounds of a shadow include how far its blur reaches.
                        let hash = hash_from(0, shadow, offset_of!(Shadow, blur_radius));
                        self.push(shadow.bounds, shadow.content_mask.bounds, hash, size);
                    }
                }
                PrimitiveBatch::Quads(range) => {
                    for quad in &scene.quads[range] {
                        let hash = hash_from(1, quad, offset_of!(Quad, border_style));
                        self.push(quad.bounds, quad.content_mask.bounds, hash, size);
                    }
                }
                PrimitiveBatch::Paths(range) => {
                    for path in &scene.paths[range] {
                        let hash = self.path.hash(path);
                        let primitive = Primitive::from(path.clone());
                        let mask = primitive.content_mask().bounds;
                        self.push(*primitive.bounds(), mask, hash, size);
                    }
                }
                PrimitiveBatch::Underlines(range) => {
                    for underline in &scene.underlines[range] {
                        let hash = hash_from(3, underline, offset_of!(Underline, bounds));
                        self.push(underline.bounds, underline.content_mask.bounds, hash, size);
                    }
                }
                PrimitiveBatch::MonochromeSprites { range, .. } => {
                    for sprite in &scene.monochrome_sprites[range] {
                        let hash = hash_from(4, sprite, offset_of!(gpui::MonochromeSprite, tile));
                        let bounds = transformed(sprite.bounds, sprite.transformation);
                        let rect = self.push(bounds, sprite.content_mask.bounds, hash, size);
                        self.damage_uploaded(&sprite.tile, rect, has_blurs);
                    }
                }
                PrimitiveBatch::SubpixelSprites { range, .. } => {
                    for sprite in &scene.subpixel_sprites[range] {
                        let hash = hash_from(5, sprite, offset_of!(gpui::SubpixelSprite, tile));
                        let bounds = transformed(sprite.bounds, sprite.transformation);
                        let rect = self.push(bounds, sprite.content_mask.bounds, hash, size);
                        self.damage_uploaded(&sprite.tile, rect, has_blurs);
                    }
                }
                PrimitiveBatch::PolychromeSprites { range, .. } => {
                    for sprite in &scene.polychrome_sprites[range] {
                        let hash = hash_from(6, sprite, offset_of!(gpui::PolychromeSprite, tile));
                        let mask = sprite.content_mask.bounds;
                        let rect = self.push(sprite.bounds, mask, hash, size);
                        self.damage_uploaded(&sprite.tile, rect, has_blurs);
                    }
                }
                // This renderer draws neither.
                PrimitiveBatch::Surfaces(_) | PrimitiveBatch::NativeViews(_) => {}
                PrimitiveBatch::BackdropBlurs(range) => {
                    let blurs = scene.backdrop_blurs[range].iter();
                    // The others aren't drawn.
                    for blur in blurs.filter(|blur| shows_blur(blur, size)) {
                        let hash = hash_from(7, blur, offset_of!(BackdropBlur, radius));
                        let rect = self.push(blur.bounds, blur.content_mask.bounds, hash, size);
                        let reach = blur.kernel().reach() as i32;
                        self.mark(rect, MarkKind::Blur { reach });
                    }
                }
            }
        }
    }

    /// Adds a primitive. Without `bounds`, it can be anywhere in the window.
    fn push(
        &mut self,
        bounds: impl Into<Option<Bounds<ScaledPixels>>>,
        mask: Bounds<ScaledPixels>,
        hash: u64,
        size: Size<DevicePixels>,
    ) -> DamageRect {
        let rect = match bounds.into() {
            Some(bounds) => DamageRect::covering(bounds, mask, size),
            None => DamageRect::window(size),
        };
        if !rect.is_empty() {
            self.current.push(Painted { rect, hash });
        }
        rect
    }

    /// Marks the primitive that was added last, which has this area.
    fn mark(&mut self, rect: DamageRect, kind: MarkKind) {
        if !rect.is_empty() {
            let index = self.current.len() - 1;
            self.marks.push(Mark { index, kind });
        }
    }

    /// The atlas may give the place of a removed image to a new one, whose sprite then looks the
    /// same from here.
    fn damage_uploaded(&mut self, tile: &AtlasTile, rect: DamageRect, has_blurs: bool) {
        if !self.uploads.contain_part_of(tile) {
            return;
        }
        if has_blurs {
            self.mark(rect, MarkKind::Uploaded);
        } else {
            self.pending.add(rect);
        }
    }
}

/// Hashes the bytes of a primitive from `start` on, apart from those of any other `kind`.
fn hash_from<T>(kind: u8, primitive: &T, start: usize) -> u64 {
    // SAFETY: only primitives are passed, which are uploaded to the GPU the same way.
    let bytes = unsafe { instance_bytes(std::slice::from_ref(primitive)) };
    let mut hasher = FxHasher::default();
    hasher.write_u8(kind);
    hasher.write(&bytes[start..]);
    hasher.finish()
}

/// The smallest bounds that contain `bounds` once it is transformed. They come from the same four
/// corners as in the shader, so a negative size is fine. `None` if the corners are too far away to
/// know, or not finite.
fn transformed(
    bounds: Bounds<ScaledPixels>,
    transformation: TransformationMatrix,
) -> Option<Bounds<ScaledPixels>> {
    if transformation == TransformationMatrix::unit() {
        return Some(bounds);
    }
    let mut top_left = [f32::INFINITY; 2];
    let mut bottom_right = [f32::NEG_INFINITY; 2];
    for corner in [
        bounds.origin,
        bounds.top_right(),
        bounds.bottom_left(),
        bounds.bottom_right(),
    ] {
        for (axis, [from_x, from_y]) in transformation.rotation_scale.into_iter().enumerate() {
            let (x, y) = (from_x * corner.x.0, from_y * corner.y.0);
            let translation = transformation.translation[axis];
            let reach = x.abs() + y.abs() + translation.abs();
            if reach.is_nan() || reach > MAX_TRANSFORMED_REACH {
                return None;
            }
            let position = x + y + translation;
            top_left[axis] = top_left[axis].min(position);
            bottom_right[axis] = bottom_right[axis].max(position);
        }
    }
    let point = |[x, y]: [f32; 2]| gpui::point(ScaledPixels(x), ScaledPixels(y));
    Some(Bounds::from_corners(point(top_left), point(bottom_right)))
}

/// Where the data of a path is put to be hashed.
#[derive(Default)]
struct PathData {
    paints: Vec<PathPaint>,
    curves: Vec<PathCurve>,
    tiles: Vec<PathTile>,
}

impl PathData {
    fn hash(&mut self, path: &PaintedPath) -> u64 {
        self.paints.clear();
        self.curves.clear();
        self.tiles.clear();
        path.append_to(&mut self.paints, &mut self.curves, &mut self.tiles);
        let mut hasher = FxHasher::default();
        hasher.write_u8(2);
        // SAFETY: these are uploaded to the GPU the same way.
        unsafe {
            hasher.write(instance_bytes(&self.paints));
            hasher.write(instance_bytes(&self.curves));
            hasher.write(instance_bytes(&self.tiles));
        }
        hasher.finish()
    }
}

/// Finds primitives that two frames draw in the same order, by their hashes. Those that repeat are
/// paired in the order they come, so more can be left over than what really changed, but not less.
#[derive(Default)]
struct CommonOrder {
    /// The first primitive of the old frame with each hash that is not matched yet, and for each
    /// primitive the next one that is the same.
    positions: FxHashMap<u64, Option<usize>>,
    later: Vec<Option<usize>>,
    matches: Vec<Match>,
    /// For each length, the match that ends an order of that many matches and comes first in the
    /// old frame. In the end, the longest order from its last match to its first.
    ends: Vec<usize>,
}

/// A primitive of the new frame, and the one of the old frame that it is paired with.
struct Match {
    old: usize,
    new: usize,
    /// The match before this one in the longest order of matches that ends here.
    before: Option<usize>,
}

impl CommonOrder {
    /// Calls `change` with the area of every primitive that is only in one of the frames, or that
    /// moved in front of or behind another. What the others draw outside of these is the same. The
    /// first argument is the place in the new frame where it is drawn, or from where on it is
    /// missing. These come in order.
    fn each_change(
        &mut self,
        old: &[Painted],
        new: &[Painted],
        mut change: impl FnMut(usize, DamageRect),
    ) {
        let same = |(old, new): &(&Painted, &Painted)| old == new;
        let start = old.iter().zip(new).take_while(same).count();
        let (old, new) = (&old[start..], &new[start..]);
        let end = old.iter().rev().zip(new.iter().rev());
        let end = end.take_while(same).count();
        let old = &old[..old.len() - end];
        let new = &new[..new.len() - end];

        let mut last = self.longest(old, new);
        self.ends.clear();
        while let Some(index) = last {
            self.ends.push(index);
            last = self.matches[index].before;
        }
        let (mut old_start, mut new_start) = (0, 0);
        let matches = self.ends.iter().rev().map(|&index| &self.matches[index]);
        let places = matches.map(|common| (common.old, common.new));
        for (old_end, new_end) in places.chain([(old.len(), new.len())]) {
            for painted in &old[old_start..old_end] {
                change(start + new_start, painted.rect);
            }
            for (index, painted) in new[new_start..new_end].iter().enumerate() {
                change(start + new_start + index, painted.rect);
            }
            (old_start, new_start) = (old_end + 1, new_end + 1);
        }
    }

    /// Pairs each new primitive with the first equal one of the old frame that is still free, and
    /// returns the last match of the longest order that these pairs share: the longest increasing
    /// subsequence of their places in the old frame. Other pairs could share a longer one.
    fn longest(&mut self, old: &[Painted], new: &[Painted]) -> Option<usize> {
        self.positions.clear();
        self.later.clear();
        self.later.resize(old.len(), None);
        self.matches.clear();
        self.ends.clear();
        for (index, painted) in old.iter().enumerate().rev() {
            self.later[index] = self.positions.insert(painted.hash, Some(index)).flatten();
        }
        for (new, painted) in new.iter().enumerate() {
            let Some(position) = self.positions.get_mut(&painted.hash) else {
                continue;
            };
            let Some(old) = *position else {
                continue;
            };
            *position = self.later[old];
            let matches = &self.matches;
            let length = self.ends.partition_point(|&end| matches[end].old < old);
            let before = length.checked_sub(1).map(|length| self.ends[length]);
            let index = self.matches.len();
            self.matches.push(Match { old, new, before });
            match self.ends.get_mut(length) {
                Some(end) => *end = index,
                None => self.ends.push(index),
            }
        }
        self.ends.last().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> DamageRect {
        DamageRect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// What changed between two frames of primitives that are named by letters.
    fn changes(old: &str, new: &str) -> String {
        let painted = |frame: &str| -> Vec<_> {
            let hashes = frame.bytes().map(u64::from);
            hashes
                .map(|hash| Painted {
                    // The place of a primitive tells which one it is.
                    rect: rect(hash as i32, 0, hash as i32 + 1, 1),
                    hash,
                })
                .collect()
        };
        let mut changed = Vec::new();
        let mut last = 0;
        CommonOrder::default().each_change(&painted(old), &painted(new), |index, rect| {
            assert!(last <= index && index <= new.len());
            last = index;
            changed.push(rect.left as u8);
        });
        changed.sort_unstable();
        String::from_utf8(changed).expect("the letters are ASCII")
    }

    #[test]
    fn only_what_is_new_gone_or_out_of_order_counts_as_changed() {
        for (old, new, expected) in [
            ("", "", ""),
            ("", "ab", "ab"),
            ("ab", "", "ab"),
            ("abcd", "abcd", ""),
            ("abcd", "abxd", "cx"),
            ("abcd", "axbycd", "xy"),
            // One primitive that moves in front of the others is the only one that changed.
            ("abcdef", "bcdefa", "aa"),
            ("bcdefa", "abcdef", "aa"),
            // Primitives that are the same are told apart by their order.
            ("xaxbxc", "yaxbxc", "xy"),
            ("xaxbxcx", "xaxbxcxx", "x"),
            // "bac" stays in order, but the first "a" is taken, so more than "ad" is reported.
            ("abac", "bacd", "abbd"),
        ] {
            assert_eq!(changes(old, new), expected, "from {old:?} to {new:?}");
        }
    }

    #[test]
    fn areas_are_joined_when_they_touch_or_there_are_too_many() {
        let mut damage = Damage::default();
        damage.add(rect(0, 0, 10, 10));
        damage.add(rect(10, 0, 20, 10));
        damage.add(rect(5, 5, 6, 6));
        damage.add(rect(7, 7, 7, 9));
        assert_eq!(damage.rects.as_slice(), [rect(0, 0, 20, 10)]);

        for index in 1..100 {
            damage.add(rect(index * 100, 0, index * 100 + 1, 1));
        }
        assert_eq!(damage.rects.len(), MAX_RECTS);
        let held = |x: i32| {
            let rects = damage.rects.iter();
            rects.clone().any(|rect| rect.left <= x && x < rect.right)
        };
        assert!((0..100).all(|index| held(index * 100)));
    }

    #[test]
    fn a_rect_covers_every_pixel_its_primitive_touches() {
        let bounds = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: gpui::point(ScaledPixels(x), ScaledPixels(y)),
            size: gpui::size(ScaledPixels(width), ScaledPixels(height)),
        };
        let viewport = gpui::size(DevicePixels(100), DevicePixels(50));
        let window = bounds(0., 0., 100., 50.);
        let covering = |primitive, mask| DamageRect::covering(primitive, mask, viewport);

        assert_eq!(
            covering(bounds(10.5, 10., 4., 4.), window),
            rect(9, 9, 16, 15)
        );
        assert_eq!(
            covering(bounds(10., 10., 40., 40.), bounds(20., 20., 5., 5.)),
            rect(19, 19, 26, 26)
        );
        assert_eq!(
            covering(bounds(-9e9, -9e9, 2e10, 2e10), window),
            rect(0, 0, 100, 50)
        );
        assert!(covering(bounds(200., 10., 5., 5.), window).is_empty());
        assert!(covering(bounds(-50., 10., 5., 5.), window).is_empty());
        assert_eq!(
            covering(bounds(f32::NAN, 1., 2., 2.), bounds(f32::NAN, 0., 1., 1.)),
            rect(0, 0, 100, 50)
        );

        let quarter = TransformationMatrix::unit().rotate(gpui::radians(std::f32::consts::PI / 2.));
        let turned = transformed(bounds(10., -20., 6., 4.), quarter).expect("it is near");
        // Turning by this angle isn't exact, so the left edge is just below 16.
        assert_eq!(covering(turned, window), rect(14, 9, 21, 17));

        let moved = |x: f32| {
            let offset = gpui::point(ScaledPixels(x), ScaledPixels(0.));
            TransformationMatrix::unit().translate(offset)
        };
        let reversed = transformed(bounds(24., 32., -8., -11.), moved(1.)).expect("it is near");
        assert_eq!(covering(reversed, window), rect(16, 20, 26, 33));
        for (left, offset) in [
            (67108864., -67108848.),
            (-2e6, 2e6),
            (f32::MAX, f32::MAX),
            (f32::NAN, 1.),
            (1., f32::INFINITY),
        ] {
            let far = transformed(bounds(left, 32., 8., 11.), moved(offset));
            assert_eq!(far, None, "{left} moved by {offset}");
        }
    }

    #[test]
    fn the_variable_turns_partial_damage_off() {
        let enabled = |value: Option<&str>| partial_damage_enabled(value.map(OsStr::new));
        assert!(enabled(None) && enabled(Some("")) && enabled(Some("0")));
        assert!(!enabled(Some("1")) && !enabled(Some("true")));
        assert!(DamageTracker::new(true, None).enabled);
        assert!(!DamageTracker::new(false, None).enabled);
    }
}
