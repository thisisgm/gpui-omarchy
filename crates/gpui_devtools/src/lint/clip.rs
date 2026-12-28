//! Rules about what clipping hides.

use serde_json::json;

use super::{Pass, Rule, Severity};
use crate::{Rect, semantics::is_interactive};

/// A line of text, reduced to the height its glyphs take, and its clip.
struct Row {
    text: String,
    ink: Rect,
    clip: Rect,
}

fn rows(pass: &Pass) -> Vec<Row> {
    let viewport = pass.input.viewport;
    pass.input
        .texts
        .iter()
        .flat_map(|text| {
            text.rows.iter().map(move |row| {
                let row = Rect::from(*row);
                let height = row.height.min(text.font_size.as_f32());
                Row {
                    text: text.text.to_string(),
                    ink: Rect {
                        y: row.y + (row.height - height) / 2.,
                        height,
                        ..row
                    },
                    clip: Rect::from(text.clip).intersect(viewport),
                }
            })
        })
        .filter(|row| row.ink.is_finite() && row.clip.is_finite() && row.ink.area() > 0.)
        .collect()
}

pub(super) fn clip_slice(pass: &mut Pass) {
    let tolerance = pass.config.clip_tolerance;
    for Row { text, ink, clip } in rows(pass) {
        let shown = ink.intersect(clip);
        if shown.area() <= 0. || shown.height >= ink.height - tolerance {
            continue;
        }
        let fits = |area: Rect| area.height >= ink.height;
        let cut_above = clip.y > ink.y + tolerance;
        let cut_below = clip.bottom() < ink.bottom() - tolerance;
        let scrolls = (!cut_above || pass.may_scroll(clip, |rect| rect.y, fits))
            && (!cut_below || pass.may_scroll(clip, Rect::bottom, fits));
        if !scrolls {
            pass.report_painted(
                Rule::ClipSlice,
                Severity::Error,
                Some(&text),
                shown,
                format!(
                    "only {} of {} pixels of the line's height are visible",
                    shown.height, ink.height
                ),
                json!({ "visible": shown, "line": ink, "clip": clip }),
            );
        }
    }
}

pub(super) fn clip_violation(pass: &mut Pass) {
    for Row { text, ink, clip } in rows(pass) {
        // Text that is clipped away entirely isn't there to be read. What is cut from above or
        // below is up to `ClipSlice`.
        if ink.intersect(clip).area() > 0. && is_cut_at_a_side(pass, ink, clip) {
            let hidden = ink.width - ink.intersect(clip).width;
            pass.report_painted(
                Rule::ClipViolation,
                Severity::Error,
                Some(&text),
                ink,
                format!("{hidden} pixels of the text are cut off at a side"),
                json!({ "hidden": hidden, "clip": clip }),
            );
        }
    }
    for (id, node) in pass.semantics.nodes() {
        let Some(bounds) = pass
            .semantics
            .bounds(node)
            .filter(|bounds| is_interactive(node) && bounds.is_finite() && bounds.area() > 0.)
        else {
            continue;
        };
        // The tree doesn't say what clips a node, but the hitbox in the same place does.
        let device_pixel = 1. / pass.input.scale_factor;
        let Some(clip) = pass
            .input
            .hit_areas
            .iter()
            .find(|area| area.bounds.is_close_to(bounds, device_pixel))
            .map(|area| area.clip.intersect(pass.input.viewport))
        else {
            continue;
        };
        let shown = bounds.intersect(clip);
        let is_hidden = shown.area() <= 0.;
        let fits = |area: Rect| area.area() > 0.;
        let scrolls =
            pass.may_scroll(clip, |rect| rect.y, fits) || pass.may_scroll(clip, Rect::bottom, fits);
        if is_hidden && !scrolls || !is_hidden && is_cut_at_a_side(pass, bounds, clip) {
            let message = if is_hidden {
                "the control is clipped away, but still takes the focus".into()
            } else {
                let hidden = bounds.width - shown.width;
                format!("{hidden} pixels of the control are cut off at a side")
            };
            pass.report_node(
                Rule::ClipViolation,
                Severity::Error,
                id,
                message,
                json!({ "hidden": bounds.width - shown.width, "clip": clip }),
            );
        }
    }
}

/// Whether the left or the right of `bounds` is hidden and nothing there scrolls.
fn is_cut_at_a_side(pass: &Pass, bounds: Rect, clip: Rect) -> bool {
    let tolerance = pass.config.clip_tolerance;
    // An area narrower than a character shows nothing by scrolling.
    let fits = |area: Rect| area.width >= bounds.height;
    let cut_left = clip.x > bounds.x + tolerance;
    let cut_right = clip.right() < bounds.right() - tolerance;
    cut_left && !pass.may_scroll(clip, |rect| rect.x, fits)
        || cut_right && !pass.may_scroll(clip, Rect::right, fits)
}
