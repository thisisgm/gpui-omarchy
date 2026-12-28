//! Rules about where things are painted.

use std::collections::HashMap;

use accesskit::{Action, NodeId};
use gpui::{Hsla, Quad};
use serde_json::json;

use super::{Pass, Rule, Severity};
use crate::{Rect, semantics::is_interactive};

pub(super) fn non_finite_draw(pass: &mut Pass) {
    let scene = pass.input.scene;
    let describe = |values: &dyn std::fmt::Debug| format!("{values:?}");
    let mut broken: Vec<(&str, String)> = scene
        .non_finite_bounds()
        .iter()
        .map(|bounds| ("primitive", describe(&Rect::from_scaled(*bounds))))
        .collect();
    let mut check = |kind, values: &[f32]| {
        if !values.iter().all(|value| value.is_finite()) {
            broken.push((kind, describe(&values)));
        }
    };
    for quad in &scene.quads {
        check("quad", &quad_values(quad));
    }
    for shadow in &scene.shadows {
        check("shadow", &[shadow.blur_radius.as_f32()]);
        check("shadow", &color(shadow.color));
    }
    for underline in &scene.underlines {
        check("underline", &[underline.thickness.as_f32()]);
        check("underline", &color(underline.color));
    }
    for sprite in &scene.monochrome_sprites {
        check("sprite", &color(sprite.color));
    }
    for sprite in &scene.subpixel_sprites {
        check("sprite", &color(sprite.color));
    }
    for sprite in &scene.polychrome_sprites {
        check("image", &[sprite.opacity]);
    }
    for area in &pass.input.hit_areas {
        if !area.bounds.is_finite() {
            broken.push(("hitbox", describe(&area.bounds)));
        }
    }
    for text in pass.input.texts {
        for row in text.rows.iter().map(|row| Rect::from(*row)) {
            if !row.is_finite() {
                broken.push(("text", format!("{:?} {}", text.text, describe(&row))));
            }
        }
    }
    for (kind, value) in broken {
        // JSON has no infinity, so the value is a string.
        pass.findings.push(super::Finding {
            rule: Rule::NonFiniteDraw,
            severity: Severity::Error,
            wcag: None,
            message: format!("a painted {kind} has a value that isn't a finite number"),
            node: None,
            text: None,
            bounds: None,
            details: json!({ "kind": kind, "value": value }),
        });
    }
    for (id, node) in pass.semantics.nodes() {
        if let Some(bounds) = pass
            .semantics
            .bounds(node)
            .filter(|bounds| !bounds.is_finite())
        {
            pass.report_node(
                Rule::NonFiniteDraw,
                Severity::Error,
                id,
                "the node has bounds that aren't finite numbers".into(),
                json!({ "kind": "node", "value": describe(&bounds) }),
            );
        }
    }
}

fn color(color: Hsla) -> [f32; 4] {
    [color.h, color.s, color.l, color.a]
}

fn quad_values(quad: &Quad) -> [f32; 12] {
    let (radii, borders) = (quad.corner_radii, quad.border_widths);
    let fill = quad.background.as_solid().unwrap_or_default();
    [
        radii.top_left.as_f32(),
        radii.top_right.as_f32(),
        radii.bottom_right.as_f32(),
        radii.bottom_left.as_f32(),
        borders.top.as_f32(),
        borders.right.as_f32(),
        borders.bottom.as_f32(),
        borders.left.as_f32(),
        fill.h,
        fill.s,
        fill.l,
        fill.a,
    ]
}

pub(super) fn zero_size_interactive(pass: &mut Pass) {
    let is_flat = |bounds: Rect| bounds.is_finite() && (bounds.width <= 0. || bounds.height <= 0.);
    let mut reported: Vec<Rect> = Vec::new();
    for (id, node) in pass.semantics.nodes() {
        if !is_interactive(node) && !node.supports_action(Action::Focus) {
            continue;
        }
        let Some(bounds) = pass
            .semantics
            .bounds(node)
            .filter(|bounds| is_flat(*bounds))
        else {
            continue;
        };
        reported.push(bounds);
        pass.report_node(
            Rule::ZeroSizeInteractive,
            Severity::Error,
            id,
            "the node takes input but has no area".into(),
            json!({ "width": bounds.width, "height": bounds.height }),
        );
    }
    let tolerance = 1. / pass.input.scale_factor;
    for area in &pass.input.hit_areas {
        let is_known = reported
            .iter()
            .any(|bounds| bounds.is_close_to(area.bounds, tolerance));
        if is_flat(area.bounds) && !is_known {
            pass.report_painted(
                Rule::ZeroSizeInteractive,
                Severity::Warning,
                None,
                area.bounds,
                "a hitbox has no area, so the pointer never reaches it".into(),
                json!({ "width": area.bounds.width, "height": area.bounds.height }),
            );
        }
    }
}

pub(super) fn sibling_overlap(pass: &mut Pass) {
    let mut siblings: HashMap<Option<NodeId>, Vec<(NodeId, Rect)>> = HashMap::new();
    for (id, node) in pass.semantics.nodes() {
        if is_interactive(node)
            && let Some(bounds) = pass.semantics.bounds(node)
        {
            siblings
                .entry(pass.semantics.parent(id))
                .or_default()
                .push((id, bounds));
        }
    }
    let tolerance = pass.config.overlap_tolerance;
    let mut overlaps = Vec::new();
    for mut group in siblings.into_values() {
        // Sorted by their left edges, each control only meets those that start before it ends.
        group.sort_by(|(_, a), (_, b)| a.x.total_cmp(&b.x));
        for (index, (first, bounds)) in group.iter().enumerate() {
            for (second, other) in &group[index + 1..] {
                if other.x >= bounds.right() - tolerance {
                    break;
                }
                let shared = bounds.intersect(*other);
                if shared.width > tolerance && shared.height > tolerance {
                    overlaps.push((*first, *second, shared));
                }
            }
        }
    }
    overlaps.sort_by_key(|(first, second, _)| (first.0, second.0));
    for (first, second, shared) in overlaps {
        let name = pass.semantics.name(second);
        pass.report_node(
            Rule::SiblingOverlap,
            Severity::Error,
            first,
            format!(
                "the control and {} beside it cover each other by {} by {} pixels",
                name.map_or("another".into(), |name| format!("{name:?}")),
                shared.width,
                shared.height
            ),
            json!({ "other": second.0.to_string(), "overlap": shared }),
        );
    }
}

pub(super) fn redundant_overdraw(pass: &mut Pass) {
    let scale = pass.input.scale_factor;
    let min_area = pass.config.min_overdraw_area * scale * scale;
    let mut last: HashMap<[i32; 4], &Quad> = HashMap::new();
    let mut wasted = Vec::new();
    let is_opaque = |quad: &Quad| quad.background.as_solid().is_some_and(|fill| fill.a >= 1.);
    // Quads are sorted by when they are drawn.
    for quad in &pass.input.scene.quads {
        let bounds = Rect::from_scaled(quad.bounds);
        if !bounds.is_finite() || bounds.area() < min_area || !is_opaque(quad) {
            continue;
        }
        let place =
            [bounds.x, bounds.y, bounds.right(), bounds.bottom()].map(|edge| edge.round() as i32);
        if let Some(below) = last.insert(place, quad)
            && covers(quad, below)
        {
            wasted.push(bounds);
        }
    }
    for bounds in wasted {
        let bounds = bounds.scaled(1. / scale);
        pass.report_painted(
            Rule::RedundantOverdraw,
            Severity::Warning,
            None,
            bounds,
            "an opaque rectangle is hidden by another one in the same place".into(),
            json!({ "wasted_area": bounds.area() }),
        );
    }
}

/// Whether nothing of `below`, in the same place, shows around `above`.
fn covers(above: &Quad, below: &Quad) -> bool {
    let radii = |quad: &Quad| {
        let radii = quad.corner_radii;
        [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ]
    };
    let shown =
        Rect::from_scaled(below.bounds).intersect(Rect::from_scaled(below.content_mask.bounds));
    let clip = Rect::from_scaled(above.content_mask.bounds);
    radii(above)
        .iter()
        .zip(radii(below))
        .all(|(above, below)| *above <= below)
        && shown.intersect(clip).is_close_to(shown, 0.5)
}
