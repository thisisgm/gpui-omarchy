use crate::{Bounds, Pixels};

pub(super) fn text_edge_fade(
    clip: Bounds<Pixels>,
    row: Bounds<Pixels>,
    width: Pixels,
    tolerance: Pixels,
) -> [f32; 4] {
    if width.0.is_nan() {
        return [0.; 4];
    }
    let width = width.0.min(clip.size.width.0);
    if !(width > 0. && width.is_finite()) {
        return [0.; 4];
    }

    let left = row.left() < clip.left() - tolerance;
    let right = row.right() > clip.right() + tolerance;
    if !left && !right {
        return [0.; 4];
    }
    [
        clip.left().0,
        clip.right().0,
        if left { width } else { 0. },
        if right { width } else { 0. },
    ]
}
