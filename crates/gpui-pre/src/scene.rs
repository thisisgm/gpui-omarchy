// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, ContentMask, Corners, Edges, Hsla, Pixels,
    Point, Radians, ScaledPixels, Size, bounds_tree::BoundsTree, point,
};
use std::{
    fmt::Debug,
    iter::Peekable,
    ops::{Add, Range, Sub},
    slice,
};

#[allow(non_camel_case_types, unused)]
#[expect(missing_docs)]
pub type PathVertex_ScaledPixels = PathVertex<ScaledPixels>;

#[expect(missing_docs)]
pub type DrawOrder = u32;

const INLINE_SORT_CAP: usize = 128;

fn sort_by_key_if_unsorted<T, K: Ord>(
    slice: &mut [T],
    mut key_fn: impl FnMut(&T) -> K,
    order: &mut Vec<usize>,
) {
    if slice.len() <= 1 || slice.is_sorted_by(|a, b| key_fn(a) <= key_fn(b)) {
        return;
    }
    // Use the original index to keep equal keys in input order on both sort paths.
    if slice.len() <= INLINE_SORT_CAP {
        let mut stack = [0usize; INLINE_SORT_CAP];
        let indices = &mut stack[..slice.len()];
        for (i, slot) in indices.iter_mut().enumerate() {
            *slot = i;
        }
        indices.sort_unstable_by_key(|&i| (key_fn(&slice[i]), i));
        apply_permutation(slice, indices);
        return;
    }
    order.clear();
    order.extend(0..slice.len());
    order.sort_unstable_by_key(|&i| (key_fn(&slice[i]), i));
    apply_permutation(slice, order);
}

// Each order[i] is the source for slot i and is overwritten with usize::MAX when visited.
fn apply_permutation<T>(slice: &mut [T], order: &mut [usize]) {
    for i in 0..slice.len() {
        let mut cur = i;
        if order[cur] == cur || order[cur] == usize::MAX {
            order[cur] = usize::MAX;
            continue;
        }
        loop {
            let next = order[cur];
            order[cur] = usize::MAX;
            if next == i {
                break;
            }
            slice.swap(cur, next);
            cur = next;
        }
    }
}

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(bytemuck::NoUninit, Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    primitive_bounds: BoundsTree,
    layer_stack: Vec<(DrawOrder, Bounds<ScaledPixels>)>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<Path<ScaledPixels>>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
    pub backdrop_blurs: Vec<BackdropBlur>,
    sort_indices: Vec<usize>,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
        self.backdrop_blurs.clear();
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    pub fn push_layer(&mut self, bounds: Bounds<ScaledPixels>) {
        let order = self.primitive_bounds.insert(bounds);
        self.layer_stack.push((order, bounds));
        self.paint_operations
            .push(PaintOperation::StartLayer(bounds));
    }

    pub fn pop_layer(&mut self) {
        self.layer_stack.pop();
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let mut primitive = primitive.into();
        let clipped_bounds = primitive
            .bounds()
            .intersect(&primitive.content_mask().bounds);

        if clipped_bounds.is_empty() {
            return;
        }

        let order = match &mut primitive {
            // A blur orders after everything its gaussian reads and all its open layers hold.
            Primitive::BackdropBlur(blur) => {
                let Some(radius) = BackdropBlur::clamp_radius(blur.radius) else {
                    return;
                };
                blur.radius = radius;
                let sampled_bounds = blur.sampled_bounds();
                let drawn_before = self
                    .layer_stack
                    .iter()
                    .fold(sampled_bounds, |bounds, (_, layer_bounds)| {
                        bounds.union(layer_bounds)
                    });
                let order = self.primitive_bounds.insert(drawn_before);
                // What open layers paint next draws over the blur; outermost first keeps inner over outer.
                for (layer_order, layer_bounds) in &mut self.layer_stack {
                    *layer_order = self.primitive_bounds.insert(*layer_bounds);
                }
                order
            }
            _ => self
                .layer_stack
                .last()
                .map(|(order, _)| *order)
                .unwrap_or_else(|| self.primitive_bounds.insert(clipped_bounds)),
        };
        match &mut primitive {
            Primitive::Shadow(shadow) => {
                shadow.order = order;
                self.shadows.push(*shadow);
            }
            Primitive::Quad(quad) => {
                quad.order = order;
                self.quads.push(*quad);
            }
            Primitive::Path(path) => {
                path.order = order;
                path.id = PathId(self.paths.len());
                self.paths.push(path.clone());
            }
            Primitive::Underline(underline) => {
                underline.order = order;
                self.underlines.push(*underline);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.order = order;
                self.monochrome_sprites.push(*sprite);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.order = order;
                self.subpixel_sprites.push(*sprite);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.order = order;
                self.polychrome_sprites.push(*sprite);
            }
            Primitive::Surface(surface) => {
                surface.order = order;
                self.surfaces.push(surface.clone());
            }
            Primitive::BackdropBlur(blur) => {
                blur.order = order;
                self.backdrop_blurs.push(*blur);
            }
        }
        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        for operation in &prev_scene.paint_operations[range] {
            match operation {
                PaintOperation::Primitive(primitive) => self.insert_primitive(primitive.clone()),
                PaintOperation::StartLayer(bounds) => self.push_layer(*bounds),
                PaintOperation::EndLayer => self.pop_layer(),
            }
        }
    }

    pub fn finish(&mut self) {
        sort_by_key_if_unsorted(
            &mut self.shadows,
            |shadow| shadow.order,
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(&mut self.quads, |quad| quad.order, &mut self.sort_indices);
        sort_by_key_if_unsorted(&mut self.paths, |path| path.order, &mut self.sort_indices);
        sort_by_key_if_unsorted(
            &mut self.underlines,
            |underline| underline.order,
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(
            &mut self.monochrome_sprites,
            |sprite| (sprite.order, sprite.tile.texture_id),
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(
            &mut self.subpixel_sprites,
            |sprite| (sprite.order, sprite.tile.texture_id),
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(
            &mut self.polychrome_sprites,
            |sprite| (sprite.order, sprite.tile.texture_id),
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(
            &mut self.surfaces,
            |surface| surface.order,
            &mut self.sort_indices,
        );
        sort_by_key_if_unsorted(
            &mut self.backdrop_blurs,
            |blur| blur.order,
            &mut self.sort_indices,
        );
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        BatchIterator {
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
            backdrop_blurs_start: 0,
            backdrop_blurs_iter: self.backdrop_blurs.iter().peekable(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
    BackdropBlur,
}

pub(crate) enum PaintOperation {
    Primitive(Primitive),
    StartLayer(Bounds<ScaledPixels>),
    EndLayer,
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(Path<ScaledPixels>),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
    BackdropBlur(BackdropBlur),
}

#[expect(missing_docs)]
impl Primitive {
    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
            Primitive::BackdropBlur(blur) => &blur.bounds,
        }
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
            Primitive::BackdropBlur(blur) => &blur.content_mask,
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, Path<ScaledPixels>>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
    backdrop_blurs_start: usize,
    backdrop_blurs_iter: Peekable<slice::Iter<'a, BackdropBlur>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        let orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (self.paths_iter.peek().map(|q| q.order), PrimitiveKind::Path),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
            (
                self.backdrop_blurs_iter.peek().map(|b| b.order),
                PrimitiveKind::BackdropBlur,
            ),
        ];
        // The runner-up key bounds how far the first kind can draw without changing order.
        let mut first = (u32::MAX, PrimitiveKind::BackdropBlur);
        let mut second = (u32::MAX, PrimitiveKind::BackdropBlur);
        let mut has_any = false;
        for (order_opt, kind) in orders_and_kinds {
            let Some(order) = order_opt else {
                continue;
            };
            let key = (order, kind);
            if !has_any || key < first {
                if has_any {
                    second = first;
                }
                first = key;
                has_any = true;
            } else if key < second {
                second = key;
            }
        }
        let (batch_kind, max_order_and_kind) = if has_any {
            (first.1, second)
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
            // Each blur reads the frame as drawn up to it, so blurs never batch together.
            PrimitiveKind::BackdropBlur => {
                let index = self.backdrop_blurs_start;
                self.backdrop_blurs_iter.next();
                self.backdrop_blurs_start += 1;
                Some(PrimitiveBatch::BackdropBlur(index))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
pub enum PrimitiveBatch {
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
    BackdropBlur(usize),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
            Self::BackdropBlur(index) => format!("backdrop blur {index}"),
        }
    }
}

#[derive(bytemuck::NoUninit, Default, Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(bytemuck::NoUninit, Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(bytemuck::NoUninit, Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub element_bounds: Bounds<ScaledPixels>,
    pub element_corner_radii: Corners<ScaledPixels>,
    /// 0 = drop shadow (rendered outside the element), 1 = inset shadow (rendered inside).
    pub inset: u32,
    pub pad: u32, // align to 8 bytes
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// A gaussian blur of what the window drew under a rounded rect, like CSS `backdrop-filter`.
#[derive(Debug, Copy, Clone)]
#[repr(C)]
pub struct BackdropBlur {
    /// Draw order, set when inserted into a scene.
    pub order: DrawOrder,
    /// The gaussian's standard deviation, as in CSS `blur()`.
    pub radius: ScaledPixels,
    /// The blurred region.
    pub bounds: Bounds<ScaledPixels>,
    /// The region's corner radii.
    pub corner_radii: Corners<ScaledPixels>,
    /// Clips the blurred region.
    pub content_mask: ContentMask<ScaledPixels>,
    /// How much of the blur is drawn, from the element's opacity.
    pub opacity: f32,
}

/// Standard deviations a blur's gaussian reads; shaders.wgsl `BACKDROP_REACH` matches it.
const BACKDROP_BLUR_REACH: f32 = 3.;

/// Maximum radius in device pixels, limiting downsampling to a 64 by 64 grid.
pub const MAX_BACKDROP_BLUR_RADIUS: f32 = 256.0;

impl BackdropBlur {
    /// Rejects invalid device radii and caps finite positive ones.
    pub fn clamp_radius(radius: ScaledPixels) -> Option<ScaledPixels> {
        if !radius.0.is_finite() || radius.0 <= 0.0 {
            return None;
        }
        Some(ScaledPixels(radius.0.min(MAX_BACKDROP_BLUR_RADIUS)))
    }

    /// How far the gaussian reads around the bounds.
    pub fn sampled_bounds(&self) -> Bounds<ScaledPixels> {
        self.bounds.dilate(self.radius * BACKDROP_BLUR_REACH)
    }
}

impl From<BackdropBlur> for Primitive {
    fn from(blur: BackdropBlur) -> Self {
        Primitive::BackdropBlur(blur)
    }
}

/// The style of a border.
#[derive(
    bytemuck::NoUninit, Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

/// A data type representing a 2 dimensional transformation that can be applied to an element.
#[derive(bytemuck::NoUninit, Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct TransformationMatrix {
    /// 2x2 matrix containing rotation and scale,
    /// stored row-major
    pub rotation_scale: [[f32; 2]; 2],
    /// translation vector
    pub translation: [f32; 2],
}

impl Eq for TransformationMatrix {}

impl TransformationMatrix {
    /// The unit matrix, has no effect.
    pub fn unit() -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [0.0, 0.0],
        }
    }

    /// Move the origin by a given point
    pub fn translate(mut self, point: Point<ScaledPixels>) -> Self {
        self.compose(Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [point.x.0, point.y.0],
        })
    }

    /// Clockwise rotation in radians around the origin
    pub fn rotate(self, angle: Radians) -> Self {
        self.compose(Self {
            rotation_scale: [
                [angle.0.cos(), -angle.0.sin()],
                [angle.0.sin(), angle.0.cos()],
            ],
            translation: [0.0, 0.0],
        })
    }

    /// Scale around the origin
    pub fn scale(self, size: Size<f32>) -> Self {
        self.compose(Self {
            rotation_scale: [[size.width, 0.0], [0.0, size.height]],
            translation: [0.0, 0.0],
        })
    }

    /// Perform matrix multiplication with another transformation
    /// to produce a new transformation that is the result of
    /// applying both transformations: first, `other`, then `self`.
    #[inline]
    pub fn compose(self, other: TransformationMatrix) -> TransformationMatrix {
        if other == Self::unit() {
            return self;
        }
        // Perform matrix multiplication
        TransformationMatrix {
            rotation_scale: [
                [
                    self.rotation_scale[0][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][0],
                    self.rotation_scale[0][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][1],
                ],
                [
                    self.rotation_scale[1][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][0],
                    self.rotation_scale[1][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][1],
                ],
            ],
            translation: [
                self.translation[0]
                    + self.rotation_scale[0][0] * other.translation[0]
                    + self.rotation_scale[0][1] * other.translation[1],
                self.translation[1]
                    + self.rotation_scale[1][0] * other.translation[0]
                    + self.rotation_scale[1][1] * other.translation[1],
            ],
        }
    }

    /// Apply transformation to a point, mainly useful for debugging
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        let input = [point.x.0, point.y.0];
        let mut output = self.translation;
        for (i, output_cell) in output.iter_mut().enumerate() {
            for (k, input_cell) in input.iter().enumerate() {
                *output_cell += self.rotation_scale[i][k] * *input_cell;
            }
        }
        Point::new(output[0].into(), output[1].into())
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::unit()
    }
}

#[derive(bytemuck::NoUninit, Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub tile: AtlasTile,
    pub transformation: TransformationMatrix,
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(bytemuck::NoUninit, Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub tile: AtlasTile,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(bytemuck::NoUninit, Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub tile: AtlasTile,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub image_buffer: objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>,
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[expect(missing_docs)]
pub struct PathId(pub usize);

/// A line made up of a series of vertices and control points.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct Path<P: Clone + Debug + Default + PartialEq> {
    pub id: PathId,
    pub order: DrawOrder,
    pub bounds: Bounds<P>,
    pub content_mask: ContentMask<P>,
    pub vertices: Vec<PathVertex<P>>,
    pub color: Background,
    start: Point<P>,
    current: Point<P>,
    contour_count: usize,
}

impl Path<Pixels> {
    /// Create a new path with the given starting point.
    pub fn new(start: Point<Pixels>) -> Self {
        Self {
            id: PathId(0),
            order: DrawOrder::default(),
            vertices: Vec::new(),
            start,
            current: start,
            bounds: Bounds {
                origin: start,
                size: Default::default(),
            },
            content_mask: Default::default(),
            color: Default::default(),
            contour_count: 0,
        }
    }

    /// Scale this path by the given factor.
    pub fn scale(&self, factor: f32) -> Path<ScaledPixels> {
        Path {
            id: self.id,
            order: self.order,
            bounds: self.bounds.scale(factor),
            content_mask: self.content_mask.scale(factor),
            vertices: self
                .vertices
                .iter()
                .map(|vertex| vertex.scale(factor))
                .collect(),
            start: self.start.map(|start| start.scale(factor)),
            current: self.current.scale(factor),
            contour_count: self.contour_count,
            color: self.color,
        }
    }

    /// Move the start, current point to the given point.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        self.start = to;
        self.current = to;
    }

    /// Draw a straight line from the current point to the given point.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }
        self.current = to;
    }

    /// Draw a curve from the current point to the given point, using the given control point.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }

        self.push_triangle(
            (self.current, ctrl, to),
            (point(0., 0.), point(0.5, 0.), point(1., 1.)),
        );
        self.current = to;
    }

    /// Push a triangle to the Path.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.bounds = self
            .bounds
            .union(&Bounds {
                origin: xy.0,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.1,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.2,
                size: Default::default(),
            });

        self.vertices.push(PathVertex {
            xy_position: xy.0,
            st_position: st.0,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.1,
            st_position: st.1,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.2,
            st_position: st.2,
            content_mask: Default::default(),
        });
    }
}

impl<T> Path<T>
where
    T: Clone + Debug + Default + PartialEq + PartialOrd + Add<T, Output = T> + Sub<Output = T>,
{
    #[allow(unused)]
    #[expect(missing_docs)]
    pub fn clipped_bounds(&self) -> Bounds<T> {
        self.bounds.intersect(&self.content_mask.bounds)
    }
}

impl From<Path<ScaledPixels>> for Primitive {
    fn from(path: Path<ScaledPixels>) -> Self {
        Primitive::Path(path)
    }
}

#[derive(Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathVertex<P: Clone + Debug + Default + PartialEq> {
    pub xy_position: Point<P>,
    pub st_position: Point<f32>,
    pub content_mask: ContentMask<P>,
}

#[expect(missing_docs)]
impl PathVertex<Pixels> {
    pub fn scale(&self, factor: f32) -> PathVertex<ScaledPixels> {
        PathVertex {
            xy_position: self.xy_position.scale(factor),
            st_position: self.st_position,
            content_mask: self.content_mask.scale(factor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(y)),
            size: size(ScaledPixels(width), ScaledPixels(height)),
        }
    }

    fn quad(bounds: Bounds<ScaledPixels>) -> Quad {
        Quad {
            bounds,
            content_mask: ContentMask { bounds },
            ..Default::default()
        }
    }

    fn blur(bounds: Bounds<ScaledPixels>) -> BackdropBlur {
        BackdropBlur {
            order: 0,
            radius: ScaledPixels(4.),
            bounds,
            corner_radii: Corners::default(),
            content_mask: ContentMask { bounds },
            opacity: 1.,
        }
    }

    fn kinds(scene: &Scene) -> Vec<String> {
        scene.batches().map(|batch| batch.label()).collect()
    }

    #[test]
    fn stable_scene_sort_uses_inline_and_heap_paths() {
        let mut scratch = Vec::new();
        for len in [INLINE_SORT_CAP, INLINE_SORT_CAP + 1] {
            let mut actual: Vec<_> = (0..len).map(|i| ((len - i) % 5, i)).collect();
            let mut expected = actual.clone();
            expected.sort_by_key(|&(key, _)| key);

            sort_by_key_if_unsorted(&mut actual, |&(key, _)| key, &mut scratch);

            assert_eq!(actual, expected);
            assert_eq!(scratch.len(), if len > INLINE_SORT_CAP { len } else { 0 });
        }

        scratch.clear();
        let mut sorted = [(1, 'a'), (1, 'b'), (2, 'c')];
        sort_by_key_if_unsorted(&mut sorted, |&(key, _)| key, &mut scratch);
        assert!(scratch.is_empty());
        assert_eq!(sorted, [(1, 'a'), (1, 'b'), (2, 'c')]);
    }

    #[test]
    fn apply_permutation_consumes_disjoint_cycles_and_fixed_points() {
        let mut values = ['a', 'b', 'c', 'd', 'e', 'f'];
        let mut order = [2, 0, 1, 4, 3, 5];
        apply_permutation(&mut values, &mut order);
        assert_eq!(values, ['c', 'a', 'b', 'e', 'd', 'f']);
        assert_eq!(order, [usize::MAX; 6]);
    }

    #[test]
    fn batches_stop_at_runner_up_and_break_order_ties_by_kind() {
        let mut scene = Scene::default();
        scene.quads.extend([1, 2, 4, 4, 7].map(|order| Quad {
            order,
            ..Default::default()
        }));
        scene.paths.extend([2, 3, 4, 6].map(|order| {
            let mut path = Path::new(point(Pixels::default(), Pixels::default())).scale(1.);
            path.order = order;
            path
        }));
        scene.backdrop_blurs.push(BackdropBlur {
            order: 4,
            ..blur(bounds(0., 0., 1., 1.))
        });

        let mut batches = scene.batches();
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Quads(r)) if r == (0..2)));
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Paths(r)) if r == (0..2)));
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Quads(r)) if r == (2..4)));
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Paths(r)) if r == (2..3)));
        assert!(matches!(
            batches.next(),
            Some(PrimitiveBatch::BackdropBlur(0))
        ));
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Paths(r)) if r == (3..4)));
        assert!(matches!(batches.next(), Some(PrimitiveBatch::Quads(r)) if r == (4..5)));
        assert!(batches.next().is_none());
    }

    #[test]
    fn insert_backdrop_blur_rejects_invalid_radii_and_clamps_large_ones() {
        let mut scene = Scene::default();
        let mut blur = blur(bounds(20., 20., 40., 40.));
        for radius in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            blur.radius = ScaledPixels(radius);
            scene.insert_primitive(blur);
            assert!(scene.backdrop_blurs.is_empty(), "{radius}");
            assert_eq!(scene.len(), 0, "{radius}");
        }

        for radius in [MAX_BACKDROP_BLUR_RADIUS + 1.0, f32::MAX] {
            blur.radius = ScaledPixels(radius);
            scene.insert_primitive(blur);
            assert_eq!(
                scene.backdrop_blurs.last().unwrap().radius,
                ScaledPixels(MAX_BACKDROP_BLUR_RADIUS)
            );
        }
        assert_eq!(scene.len(), 2);
    }

    #[test]
    fn a_backdrop_blur_draws_between_what_is_under_it_and_what_is_over_it() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(bounds(0., 0., 100., 100.)));
        scene.insert_primitive(blur(bounds(20., 20., 40., 40.)));
        scene.insert_primitive(quad(bounds(20., 20., 40., 40.)));
        scene.insert_primitive(blur(bounds(30., 30., 10., 10.)));
        scene.finish();
        assert_eq!(
            kinds(&scene),
            [
                "quads (1)",
                "backdrop blur 0",
                "quads (1)",
                "backdrop blur 1"
            ]
        );
    }

    #[test]
    fn a_backdrop_blur_reads_past_its_bounds_and_out_of_layers() {
        let mut scene = Scene::default();
        // Stacked beside the blur, inside its gaussian's reach and outside its layer.
        for _ in 0..3 {
            scene.insert_primitive(quad(bounds(0., 0., 18., 18.)));
        }
        scene.push_layer(bounds(20., 20., 40., 40.));
        scene.insert_primitive(blur(bounds(20., 20., 40., 40.)));
        scene.pop_layer();
        scene.finish();
        assert_eq!(kinds(&scene), ["quads (3)", "backdrop blur 0"]);
    }

    #[test]
    fn what_a_layer_paints_after_a_backdrop_blur_draws_over_it() {
        let mut scene = Scene::default();
        scene.push_layer(bounds(0., 0., 100., 100.));
        scene.push_layer(bounds(10., 10., 80., 80.));
        scene.insert_primitive(quad(bounds(10., 10., 80., 80.)));
        scene.insert_primitive(blur(bounds(20., 20., 40., 40.)));
        scene.insert_primitive(quad(bounds(20., 20., 40., 40.)));
        scene.pop_layer();
        scene.insert_primitive(quad(bounds(30., 30., 10., 10.)));
        scene.pop_layer();
        scene.finish();
        assert_eq!(kinds(&scene), ["quads (1)", "backdrop blur 0", "quads (2)"]);
        let order_of = |at: Bounds<ScaledPixels>| {
            scene
                .quads
                .iter()
                .find(|quad| quad.bounds == at)
                .unwrap()
                .order
        };
        // The inner layer still draws over the outer one, as it did before the blur.
        assert!(order_of(bounds(20., 20., 40., 40.)) > order_of(bounds(30., 30., 10., 10.)));
    }

    #[test]
    fn what_a_layer_paints_past_its_bounds_after_a_backdrop_blur_draws_over_it() {
        let mut scene = Scene::default();
        // Stacked under the blur, away from the layer it is painted in.
        for _ in 0..2 {
            scene.insert_primitive(quad(bounds(100., 100., 20., 20.)));
        }
        scene.push_layer(bounds(0., 0., 10., 10.));
        scene.insert_primitive(blur(bounds(100., 100., 20., 20.)));
        scene.insert_primitive(quad(bounds(100., 100., 20., 20.)));
        scene.pop_layer();
        scene.finish();
        assert_eq!(kinds(&scene), ["quads (2)", "backdrop blur 0", "quads (1)"]);
    }

    #[test]
    fn a_backdrop_blur_orders_after_what_its_layer_painted_past_its_bounds() {
        let mut scene = Scene::default();
        for _ in 0..2 {
            scene.insert_primitive(quad(bounds(0., 0., 10., 10.)));
        }
        scene.push_layer(bounds(0., 0., 10., 10.));
        // Painted in the layer but outside its bounds, under the blur.
        scene.insert_primitive(quad(bounds(100., 100., 20., 20.)));
        scene.insert_primitive(blur(bounds(100., 100., 20., 20.)));
        scene.pop_layer();
        scene.finish();
        assert_eq!(kinds(&scene), ["quads (3)", "backdrop blur 0"]);
    }
}
