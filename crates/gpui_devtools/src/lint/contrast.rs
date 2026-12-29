//! The rule that measures contrast in the rendered frame.

use std::collections::{BTreeMap, HashMap};

use accesskit::NodeId;
use gpui::BgraImage;
use gpui::{DrawOrder, Hsla, Quad, Rgba, TransformationMatrix};
use serde_json::json;

use super::{Pass, Rule, Severity};
use crate::Rect;

/// How many glyphs are measured together, few enough that the background hardly changes.
const GLYPHS: usize = 12;
/// How far around glyphs the background is sampled, in device pixels.
const RING: f32 = 2.;

type Rgb = [f32; 3];

/// A glyph or icon that shows, in device pixels.
struct Ink {
    bounds: Rect,
    color: Hsla,
    order: DrawOrder,
}

/// What a group of glyphs measured.
struct Measurement {
    ratio: f32,
    foreground: Rgb,
    background: Rgb,
    sampled: Rgb,
    bounds: Rect,
}

pub(super) fn low_contrast(pass: &mut Pass) {
    let Some(pixels) = pass.input.pixels else {
        return;
    };
    let quads = pass.input.scene.logical_quads();
    let mut rows: BTreeMap<(usize, usize), Vec<Ink>> = BTreeMap::new();
    let mut icons: HashMap<Option<NodeId>, Vec<Ink>> = HashMap::new();
    for ink in visible_ink(pass, &quads) {
        let center = logical(pass, ink.bounds).center();
        if is_disabled(pass, center) {
            continue;
        }
        match row_at(pass, center) {
            Some(row) => rows.entry(row).or_default().push(ink),
            None => icons.entry(pass.node_at(center)).or_default().push(ink),
        }
    }

    let mut worst: BTreeMap<usize, Measurement> = BTreeMap::new();
    for ((text, _), mut inks) in rows {
        inks.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
        for group in inks
            .chunk_by(|a, b| a.color == b.color)
            .flat_map(|same_color| same_color.chunks(GLYPHS))
        {
            if let Some(measured) = measure(pixels, group, &quads)
                && worst
                    .get(&text)
                    .is_none_or(|worst| measured.ratio < worst.ratio)
            {
                worst.insert(text, measured);
            }
        }
    }
    for (index, measured) in worst {
        let text = &pass.input.texts[index];
        let required = if text.font_size.as_f32() >= pass.config.large_text_size {
            pass.config.large_text_contrast
        } else {
            pass.config.text_contrast
        };
        report(pass, Some(&text.text), &measured, required);
    }

    let mut measured: Vec<Measurement> = icons
        .into_values()
        .filter_map(|inks| {
            inks.chunks(1)
                .filter_map(|icon| measure(pixels, icon, &quads))
                .min_by(|a, b| a.ratio.total_cmp(&b.ratio))
        })
        .collect();
    measured.sort_by(|a, b| {
        (a.bounds.y, a.bounds.x)
            .partial_cmp(&(b.bounds.y, b.bounds.x))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for measured in measured {
        report(pass, None, &measured, pass.config.icon_contrast);
    }
}

fn report(pass: &mut Pass, text: Option<&str>, measured: &Measurement, required: f32) {
    if measured.ratio >= required {
        return;
    }
    let (severity, what) = match text {
        Some(_) => (Severity::Error, "text"),
        // An icon beside its label is decoration, which nothing in a frame tells.
        None => (Severity::Warning, "icon"),
    };
    let bounds = logical(pass, measured.bounds);
    pass.report_painted(
        Rule::LowContrast,
        severity,
        text,
        bounds,
        format!(
            "the {what} has a contrast ratio of {:.2} to 1, under {required}",
            measured.ratio
        ),
        json!({
            "ratio": measured.ratio,
            "required": required,
            "foreground": hex(measured.foreground),
            "background": hex(measured.background),
            "sampled": hex(measured.sampled),
        }),
    );
}

/// The glyphs and icons that nothing opaque covers.
fn visible_ink(pass: &Pass, quads: &[Quad]) -> Vec<Ink> {
    let scene = pass.input.scene;
    let viewport = pass.input.viewport.scaled(pass.input.scale_factor);
    let monochrome = scene.monochrome_sprites.iter().map(|sprite| {
        (
            transformed(Rect::from_scaled(sprite.bounds), &sprite.transformation),
            sprite.content_mask.bounds,
            sprite.color,
            sprite.order,
        )
    });
    let subpixel = scene.subpixel_sprites.iter().map(|sprite| {
        (
            transformed(Rect::from_scaled(sprite.bounds), &sprite.transformation),
            sprite.content_mask.bounds,
            sprite.color,
            sprite.order,
        )
    });
    monochrome
        .chain(subpixel)
        .map(|(bounds, clip, color, order)| Ink {
            bounds: bounds
                .intersect(Rect::from_scaled(clip))
                .intersect(viewport),
            color,
            order,
        })
        .filter(|ink| ink.bounds.is_finite() && ink.bounds.area() > 0. && ink.color.a > 0.)
        .filter(|ink| {
            !quads.iter().any(|quad| {
                quad.order > ink.order
                    && quad.background.as_solid().is_some_and(|fill| fill.a >= 1.)
                    && shown(quad)
                        .intersect(ink.bounds)
                        .is_close_to(ink.bounds, 0.5)
            })
        })
        .collect()
}

fn shown(quad: &Quad) -> Rect {
    Rect::from_scaled(quad.bounds).intersect(Rect::from_scaled(quad.content_mask.bounds))
}

/// The bounds of a transformed rectangle.
fn transformed(bounds: Rect, transformation: &TransformationMatrix) -> Rect {
    if *transformation == TransformationMatrix::unit() {
        return bounds;
    }
    let [[a, b], [c, d]] = transformation.rotation_scale;
    let [dx, dy] = transformation.translation;
    let corners = [
        (bounds.x, bounds.y),
        (bounds.right(), bounds.y),
        (bounds.x, bounds.bottom()),
        (bounds.right(), bounds.bottom()),
    ]
    .map(|(x, y)| (a * x + b * y + dx, c * x + d * y + dy));
    let range = |values: [f32; 4]| {
        (
            values.into_iter().fold(f32::INFINITY, f32::min),
            values.into_iter().fold(f32::NEG_INFINITY, f32::max),
        )
    };
    let (left, right) = range(corners.map(|(x, _)| x));
    let (top, bottom) = range(corners.map(|(_, y)| y));
    Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

fn logical(pass: &Pass, bounds: Rect) -> Rect {
    bounds.scaled(1. / pass.input.scale_factor)
}

/// The text painted last at a point, and which of its rows.
fn row_at(pass: &Pass, position: (f32, f32)) -> Option<(usize, usize)> {
    pass.input
        .texts
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, text)| {
            let row = text
                .rows
                .iter()
                .position(|row| Rect::from(*row).contains(position))?;
            Some((index, row))
        })
}

/// WCAG asks nothing of controls that are disabled.
fn is_disabled(pass: &Pass, position: (f32, f32)) -> bool {
    pass.node_at(position).is_some_and(|id| {
        std::iter::once(id)
            .chain(pass.semantics.ancestors(id))
            .filter_map(|id| pass.semantics.get(id))
            .any(|node| node.is_disabled())
    })
}

/// Compares a group of glyphs of one color with what is around them. Returns `None` if they
/// don't show, or nothing is around them.
fn measure(pixels: &BgraImage, group: &[Ink], quads: &[Quad]) -> Option<Measurement> {
    let first = group.first()?;
    let bounds = group.iter().fold(first.bounds, |all, ink| {
        let (x, y) = (all.x.min(ink.bounds.x), all.y.min(ink.bounds.y));
        Rect {
            x,
            y,
            width: all.right().max(ink.bounds.right()) - x,
            height: all.bottom().max(ink.bounds.bottom()) - y,
        }
    });
    let around = Rect {
        x: bounds.x - RING,
        y: bounds.y - RING,
        width: bounds.width + 2. * RING,
        height: bounds.height + 2. * RING,
    };

    let mut inside = Vec::new();
    let mut outside: HashMap<[u8; 3], (u32, Rgb)> = HashMap::new();
    let range =
        |from: f32, to: f32, end: u32| (from.max(0.) as u32)..(to.ceil().max(0.) as u32).min(end);
    let width = u32::from(pixels.size().width);
    let height = u32::from(pixels.size().height);
    for y in range(around.y, around.bottom(), height) {
        for x in range(around.x, around.right(), width) {
            let [blue, green, red, _] = pixels.pixels()[y as usize * width as usize + x as usize];
            let color = [red, green, blue].map(f32::from);
            let center = (x as f32 + 0.5, y as f32 + 0.5);
            if group.iter().any(|ink| ink.bounds.contains(center)) {
                inside.push(color);
            } else {
                // Similar colors count as one, so that a gradient or noise has a background too.
                let (count, sum) = outside
                    .entry([red >> 4, green >> 4, blue >> 4])
                    .or_default();
                *count += 1;
                *sum = std::array::from_fn(|channel| sum[channel] + color[channel]);
            }
        }
    }
    let (_, (count, sum)) = outside
        .into_iter()
        .max_by_key(|(bucket, (count, _))| (*count, *bucket))?;
    let background = sum.map(|channel| channel / count as f32);
    let sampled = inside
        .into_iter()
        .max_by(|a, b| contrast(*a, background).total_cmp(&contrast(*b, background)))?;

    let declared = Rgba::from(first.color);
    let declared: Rgb = {
        let channels = [declared.r, declared.g, declared.b];
        std::array::from_fn(|channel| {
            let solid = channels[channel] * 255.;
            background[channel] + (solid - background[channel]) * declared.a
        })
    };
    let differs = |a: Rgb, b: Rgb| (0..3).any(|channel| (a[channel] - b[channel]).abs() > 4.);
    if !differs(sampled, background) && differs(declared, background) {
        return None;
    }
    // Thin strokes blend with the background, so no pixel may have the full color of the text.
    // Its color counts, unless something translucent on top changes it.
    let is_veiled = quads.iter().any(|quad| {
        quad.order > first.order
            && quad.background.as_solid().is_none_or(|fill| fill.a > 0.)
            && shown(quad).intersect(bounds).area() > 0.
    });
    let foreground = if blends(
        sampled,
        background,
        declared,
        if is_veiled { 0.9 } else { 0.3 },
    ) {
        declared
    } else {
        sampled
    };
    Some(Measurement {
        ratio: contrast(foreground, background),
        foreground,
        background,
        sampled,
        bounds,
    })
}

/// Whether `color` is `background` mixed with at least `coverage` of `ink`.
fn blends(color: Rgb, background: Rgb, ink: Rgb, coverage: f32) -> bool {
    let direction: Rgb = std::array::from_fn(|channel| ink[channel] - background[channel]);
    let length: f32 = direction.iter().map(|part| part * part).sum();
    if length < 1. {
        return true;
    }
    let along: f32 = (0..3)
        .map(|channel| (color[channel] - background[channel]) * direction[channel])
        .sum::<f32>()
        / length;
    // Subpixel antialiasing covers each channel by a different amount.
    along >= coverage
        && (0..3).all(|channel| {
            let mixed = background[channel] + direction[channel] * along;
            (color[channel] - mixed).abs() <= 24.
        })
}

/// The contrast ratio that WCAG 2.2 defines, from 1 to 21.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(color: Rgb) -> f32 {
    let [red, green, blue] = color.map(|channel| {
        let channel = channel / 255.;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

fn hex(color: Rgb) -> String {
    let [red, green, blue] = color.map(|channel| channel.round().clamp(0., 255.) as u8);
    format!("#{red:02x}{green:02x}{blue:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_matches_known_pairs() {
        let ratio = |a: Rgb, b: Rgb| (contrast(a, b) * 100.).round() / 100.;
        assert_eq!(ratio([0.; 3], [255.; 3]), 21.);
        assert_eq!(ratio([255.; 3], [255.; 3]), 1.);
        // The gray closest to the limit for text on white, and the first one past it.
        assert_eq!(ratio([118.; 3], [255.; 3]), 4.54);
        assert_eq!(ratio([119.; 3], [255.; 3]), 4.48);
        assert_eq!(ratio([255., 0., 0.], [255.; 3]), 4.);
    }

    #[test]
    fn a_blend_lies_between_its_colors() {
        let (white, blue) = ([255.; 3], [0., 0., 255.]);
        assert!(blends([128., 128., 255.], white, blue, 0.4));
        assert!(!blends([204., 204., 255.], white, blue, 0.4));
        assert!(!blends([255., 128., 128.], white, blue, 0.4));
    }
}
