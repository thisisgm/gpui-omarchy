//! Every pixel that changes between two presents lies within the damage that is reported.

use super::tests::{device_size, solid_quad};
use super::*;
use crate::damage::BLUR_STEPS;
use crate::test_allocator::{Allocated, allocated_by};
use gpui::{
    AtlasKey, AtlasTile, BackdropBlur, ContentMask, Corners, Edges, Hsla, ImageId, PathBuilder,
    PlatformAtlas as _, PlatformHeadlessRenderer as _, Point, PolychromeSprite, Quad,
    RenderGlyphParams, RenderImageParams, Shadow, SpriteAnimationId, TransformationMatrix,
    Underline, hsla, point, px, radians,
};
use std::{borrow::Cow, ffi::OsStr};

const SIZE: (i32, i32) = (320, 240);

/// A grayscale glyph with a shape of its own.
pub(super) fn mono_glyph(atlas: &WgpuAtlas, id: u32) -> AtlasTile {
    let key = AtlasKey::Glyph(RenderGlyphParams {
        font_id: gpui::FontId(1),
        glyph_id: gpui::GlyphId(id),
        font_size: px(14.),
        subpixel_variant: Point::default(),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    });
    let size = device_size(6 + id as i32 % 3, 9 + id as i32 % 4);
    let coverage = (0..size.width.0 * size.height.0)
        .map(|texel| (texel as u32 * 37 + id * 91) as u8)
        .collect::<Vec<_>>();
    atlas
        .get_or_insert_with(key, &mut || Ok(Some((size, Cow::Borrowed(&coverage)))))
        .expect("the atlas takes a small tile")
        .expect("the builder always returns a tile")
}

fn image_key(id: usize) -> AtlasKey {
    AtlasKey::Image(RenderImageParams {
        image_id: ImageId(id),
        frame_index: 0,
    })
}

fn image_tile(atlas: &WgpuAtlas, id: usize) -> AtlasTile {
    let pixels = [id as u8 * 60, 255 - id as u8 * 60, 90, 255].repeat(16 * 16);
    let size = device_size(16, 16);
    atlas
        .get_or_insert_with(image_key(id), &mut || {
            Ok(Some((size, Cow::Borrowed(&pixels))))
        })
        .expect("the atlas takes a small tile")
        .expect("the builder always returns a tile")
}

/// Turns something in place.
pub(super) fn turned(bounds: Bounds<ScaledPixels>, angle: f32) -> TransformationMatrix {
    let center = bounds.center();
    TransformationMatrix::unit()
        .translate(center)
        .rotate(radians(angle))
        .translate(point(ScaledPixels(-center.x.0), ScaledPixels(-center.y.0)))
}

fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    solid_quad(x, y, width, height, gpui::red()).bounds
}

/// A panel that blurs what is behind it.
#[derive(Clone, Copy)]
struct Panel {
    bounds: (f32, f32, f32, f32),
    radius: f32,
    corners: f32,
    clip_width: f32,
    opacity: f32,
}

impl Panel {
    const fn new(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Self {
        Self {
            bounds: (x, y, width, height),
            radius,
            corners: 9.,
            clip_width: 1000.,
            opacity: 1.,
        }
    }
}

/// The color on top of a panel.
fn tint() -> Hsla {
    hsla(0.6, 0.5, 0.7, 0.2)
}

/// What a small window shows: rows of text, a card with a shadow, an image, an icon and a curve.
/// Blurred panels are on top of those, and a label is on top of the panels.
#[derive(Clone)]
struct Ui {
    scale: f32,
    caret: bool,
    hovered_row: Option<usize>,
    words: [u32; 8],
    underlined: Option<bool>,
    blur: f32,
    shadow_color: Hsla,
    inset: bool,
    card: (f32, f32),
    card_clip: Option<(f32, f32)>,
    card_radius: f32,
    card_below_text: bool,
    image: Option<AtlasTile>,
    icon_angle: f32,
    curve: f32,
    panels: [Option<Panel>; 2],
    label: Option<u32>,
}

impl Default for Ui {
    fn default() -> Self {
        Self {
            scale: 1.,
            caret: true,
            hovered_row: None,
            words: [0, 1, 2, 3, 4, 5, 6, 7],
            underlined: None,
            blur: 6.,
            shadow_color: hsla(0., 0., 0., 0.6),
            inset: false,
            card: (200., 120.),
            card_clip: None,
            card_radius: 5.,
            card_below_text: false,
            image: None,
            icon_angle: 0.,
            curve: 20.,
            panels: [None; 2],
            label: None,
        }
    }
}

impl Ui {
    fn scene(&self, atlas: &WgpuAtlas) -> Scene {
        let mut scene = Scene::default();
        let scale = self.scale;
        let at = |x: f32, y: f32, width: f32, height: f32| {
            bounds(x * scale, y * scale, width * scale, height * scale)
        };
        let quad = |bounds, color| Quad {
            bounds,
            content_mask: ContentMask {
                bounds: at(0., 0., SIZE.0 as f32, SIZE.1 as f32),
            },
            ..solid_quad(0., 0., 1., 1., color)
        };
        let window = at(0., 0., SIZE.0 as f32, SIZE.1 as f32);
        scene.insert_primitive(quad(window, hsla(0.6, 0.2, 0.15, 1.)));
        if self.card_below_text {
            self.paint_card(&mut scene, &at);
        }
        for (row, word) in self.words.into_iter().enumerate() {
            let y = row as f32 * 18. + 8.;
            if self.hovered_row == Some(row) {
                scene.insert_primitive(Quad {
                    corner_radii: Corners::all(ScaledPixels(3. * scale)),
                    ..quad(at(4.5, y - 3.25, 150., 17.), hsla(0.6, 0.4, 0.4, 0.7))
                });
            }
            for column in 0..12_u32 {
                let tile = mono_glyph(atlas, (word * 5 + column * column) % 40);
                let x = column as f32 * 9. + 10.;
                let size = tile.bounds.size;
                scene.insert_primitive(MonochromeSprite {
                    edge_fade: [0.; 4],
                    order: 0,
                    animation: SpriteAnimationId::NONE,
                    tile,
                    bounds: at(x, y, size.width.0 as f32, size.height.0 as f32),
                    content_mask: ContentMask { bounds: window },
                    color: hsla(0.1, 0.3, 0.9, 1.),
                    transformation: TransformationMatrix::unit(),
                });
            }
        }
        if let Some(wavy) = self.underlined {
            scene.insert_primitive(Underline {
                order: 0,
                pad: 0,
                bounds: at(10., 55.5, 80., if wavy { 6. } else { 1. }),
                content_mask: ContentMask { bounds: window },
                color: hsla(0., 0.9, 0.6, 1.),
                thickness: ScaledPixels(scale),
                wavy: wavy.into(),
            });
        }
        if self.caret {
            scene.insert_primitive(quad(at(118., 26., 1.5, 13.), gpui::white()));
        }
        if !self.card_below_text {
            self.paint_card(&mut scene, &at);
        }
        if let Some(tile) = self.image {
            scene.insert_primitive(PolychromeSprite {
                edge_fade: [0.; 4],
                order: 0,
                pad: 0,
                tile,
                grayscale: false.into(),
                opacity: 1.,
                bounds: at(280., 10., 16., 16.),
                content_mask: ContentMask { bounds: window },
                corner_radii: Corners::all(ScaledPixels(4.)),
            });
        }
        let icon = at(170., 15., 24., 10.);
        scene.insert_primitive(MonochromeSprite {
            edge_fade: [0.; 4],
            order: 0,
            animation: SpriteAnimationId::NONE,
            tile: mono_glyph(atlas, 41),
            bounds: icon,
            content_mask: ContentMask { bounds: window },
            color: hsla(0.3, 0.8, 0.6, 1.),
            transformation: turned(icon, self.icon_angle),
        });
        let mut curve = PathBuilder::fill();
        curve.move_to(point(px(20.), px(180.)));
        curve.curve_to(
            point(px(90.), px(200.)),
            point(px(60.), px(180. - self.curve)),
        );
        curve.line_to(point(px(30.), px(220.)));
        curve.close();
        scene.insert_primitive(PaintedPath::new(
            curve.build().expect("the curve is valid"),
            scale,
            ContentMask {
                bounds: Bounds {
                    origin: Point::default(),
                    size: gpui::size(px(SIZE.0 as f32), px(SIZE.1 as f32)),
                },
            },
            hsla(0.8, 0.6, 0.5, 0.8).into(),
        ));
        for panel in self.panels.iter().flatten() {
            let (x, y, width, height) = panel.bounds;
            let bounds = at(x, y, width, height);
            let mask = at(x, y, panel.clip_width, height);
            let corner_radii = Corners::all(ScaledPixels(panel.corners * scale));
            scene.insert_primitive(BackdropBlur {
                order: 0,
                radius: ScaledPixels(panel.radius * scale),
                bounds,
                corner_radii,
                content_mask: ContentMask { bounds: mask },
                opacity: panel.opacity,
                pad: 0,
            });
            scene.insert_primitive(Quad {
                corner_radii,
                content_mask: ContentMask { bounds: mask },
                ..quad(bounds, tint())
            });
        }
        if let Some(label) = self.label {
            let tile = mono_glyph(atlas, label);
            scene.insert_primitive(MonochromeSprite {
                edge_fade: [0.; 4],
                order: 0,
                animation: SpriteAnimationId::NONE,
                tile,
                bounds: at(100., 70., 8., 11.),
                content_mask: ContentMask { bounds: window },
                color: gpui::white(),
                transformation: TransformationMatrix::unit(),
            });
        }
        scene.finish();
        scene
    }

    fn paint_card(
        &self,
        scene: &mut Scene,
        at: &impl Fn(f32, f32, f32, f32) -> Bounds<ScaledPixels>,
    ) {
        let ((x, y), (width, height)) = (self.card, (70., 50.));
        let clip = self.card_clip.map_or(
            at(0., 0., SIZE.0 as f32, SIZE.1 as f32),
            |(width, height)| at(x, y, width, height),
        );
        let radii = Corners::all(ScaledPixels(self.card_radius * self.scale));
        let reach = if self.inset { 0. } else { 3. * self.blur };
        let shadow = Shadow {
            order: 0,
            blur_radius: ScaledPixels(self.blur * self.scale),
            bounds: at(
                x - reach,
                y - reach,
                width + 2. * reach,
                height + 2. * reach,
            ),
            corner_radii: radii,
            content_mask: ContentMask { bounds: clip },
            color: self.shadow_color,
            shape_bounds: at(x, y, width, height),
            shape_corner_radii: radii,
            inset: self.inset.into(),
            pad: 0,
        };
        let card = Quad {
            content_mask: ContentMask { bounds: clip },
            corner_radii: radii,
            border_widths: Edges::all(ScaledPixels(1.5)),
            border_color: gpui::white(),
            ..solid_quad(0., 0., 1., 1., hsla(0.6, 0.3, 0.3, 0.9))
        };
        let card = Quad {
            bounds: at(x, y, width, height),
            ..card
        };
        if self.inset {
            scene.insert_primitive(card);
            scene.insert_primitive(shadow);
        } else {
            scene.insert_primitive(shadow);
            scene.insert_primitive(card);
        }
    }
}

/// A window whose presents are compared with one another.
struct Screen {
    renderer: WgpuHeadlessRenderer,
    atlas: Arc<WgpuAtlas>,
    damage: DamageTracker,
    shown: Option<image::RgbaImage>,
}

/// How much of the window one present changed, and how much of it was reported.
#[derive(Clone, Copy, Debug)]
struct Coverage {
    changed: usize,
    reported: usize,
    rects: usize,
    everything: bool,
}

impl Screen {
    fn new() -> anyhow::Result<Self> {
        Self::with_kill_switch(None)
    }

    fn with_kill_switch(value: Option<&str>) -> anyhow::Result<Self> {
        let renderer = WgpuHeadlessRenderer::new()?;
        Ok(Self {
            atlas: renderer.core.atlas.clone(),
            renderer,
            damage: DamageTracker::new(true, value.map(OsStr::new)),
            shown: None,
        })
    }

    fn present(&mut self, ui: &Ui) -> anyhow::Result<Coverage> {
        self.draw(&ui.scene(&self.atlas), device_size(SIZE.0, SIZE.1), true)
    }

    /// Draws a frame as `WgpuRenderer::draw` does and compares it with what was presented last.
    fn draw(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
        presented: bool,
    ) -> anyhow::Result<Coverage> {
        self.damage.record(scene, size, &self.atlas);
        let rects = self.damage.rects();
        let image = self.renderer.render_scene_to_image(scene, size)?;
        let shown = self.shown.as_ref();
        let shown = shown.filter(|shown| shown.dimensions() == image.dimensions());
        assert!(shown.is_some() || rects.is_empty(), "{rects:?}");
        assert!(rects.len() <= 8, "{rects:?}");

        let (width, height) = image.dimensions();
        // Only the edge of the window may cut the margin around a change off.
        let strictly_inside = |x: u32, y: u32| {
            rects.iter().any(|rect| {
                let (right, bottom) = (rect.x + rect.w, rect.y + rect.h);
                (rect.x < x || x == 0)
                    && (rect.y < y || y == 0)
                    && (x + 1 < right || (x + 1 == width && x < right))
                    && (y + 1 < bottom || (y + 1 == height && y < bottom))
            })
        };
        let mut changed = 0;
        for (x, y, pixel) in image.enumerate_pixels() {
            if shown.is_none_or(|shown| shown.get_pixel(x, y) != pixel) {
                changed += 1;
                assert!(
                    rects.is_empty() || strictly_inside(x, y),
                    "pixel ({x}, {y}) changed outside of {rects:?}"
                );
            }
        }
        let area = |rect: &wgpu::wgt::Rect<u32>| (rect.w * rect.h) as usize;
        let everything = rects.is_empty();
        let coverage = Coverage {
            changed,
            reported: match everything {
                true => (width * height) as usize,
                false => rects.iter().map(area).sum(),
            },
            rects: rects.len(),
            everything,
        };
        if presented {
            self.damage.presented();
            self.shown = Some(image);
        }
        Ok(coverage)
    }
}

#[test]
fn shifted_cache_damage_covers_both_positions_and_respects_the_clip() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let size = device_size(SIZE.0, SIZE.1);
    let mut first = Scene::default();
    let mut quad = solid_quad(20., 20., 30., 20., hsla(0.25, 1., 0.5, 1.));
    let clip = ContentMask {
        bounds: Bounds::from_corners(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            point(ScaledPixels(90.), ScaledPixels(100.)),
        ),
    };
    quad.content_mask = clip;
    first.insert_primitive(quad);
    first.finish();
    screen.draw(&first, size, true)?;

    let mut moved = Scene::default();
    moved.replay_range_shifted(
        0..first.len(),
        &first,
        point(ScaledPixels(60.), ScaledPixels(0.)),
        clip,
    );
    moved.finish();
    let result = screen.draw(&moved, size, false)?;
    assert!(!result.everything);
    assert_eq!(result.changed, (30 + 10) * 20);
    let actual = screen
        .damage
        .rects()
        .iter()
        .map(|r| (r.x, r.y, r.w, r.h))
        .collect::<Vec<_>>();
    assert_eq!(actual, [(19, 19, 32, 22), (79, 19, 12, 22)]);
    Ok(())
}

#[test]
fn every_changed_pixel_is_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let image = image_tile(&screen.atlas, 1);
    let base = Ui {
        image: Some(image),
        ..Ui::default()
    };
    assert!(screen.present(&base)?.everything, "nothing was shown yet");
    let same = screen.present(&base)?;
    assert_eq!((same.changed, same.reported, same.rects), (0, 1, 1));

    type Change = fn(&mut Ui);
    let changes: [(&str, Change); 17] = [
        ("caret blink", |ui| ui.caret = false),
        ("hover below text", |ui| ui.hovered_row = Some(3)),
        ("text change", |ui| ui.words[5] = 3),
        ("underline", |ui| ui.underlined = Some(false)),
        ("wavy underline", |ui| ui.underlined = Some(true)),
        ("shadow blur", |ui| ui.blur = 9.),
        ("shadow without blur", |ui| ui.blur = 0.),
        ("shadow color", |ui| {
            ui.shadow_color = hsla(0.9, 0.9, 0.5, 0.8)
        }),
        ("inset shadow", |ui| ui.inset = true),
        ("moved card", |ui| ui.card = (180.5, 130.25)),
        ("card moved out of the window", |ui| ui.card = (290., 215.)),
        ("clipped card", |ui| ui.card_clip = Some((40.5, 20.))),
        ("card corners", |ui| ui.card_radius = 12.),
        ("image gone", |ui| ui.image = None),
        ("turned icon", |ui| ui.icon_angle = 0.7),
        ("curve", |ui| ui.curve = 45.),
        ("everything at once", |ui| {
            ui.caret = false;
            ui.hovered_row = Some(0);
            ui.words[7] = 2;
            ui.icon_angle = 2.;
        }),
    ];
    for (name, change) in changes {
        let mut ui = base.clone();
        change(&mut ui);
        for (direction, ui) in [("to", &ui), ("back from", &base)] {
            let coverage = screen.present(ui)?;
            println!("{direction} {name}: {coverage:?}");
            assert!(coverage.changed > 0, "{name} shows");
            assert!(!coverage.everything, "{name} is only a part of the window");
        }
    }
    Ok(())
}

/// Panels that cover a part of the text and of the card, where the second one also reads what the
/// first one shows.
const PANELS: [Option<Panel>; 2] = [
    Some(Panel::new(60., 30., 90., 60., 4.)),
    Some(Panel::new(140., 60., 90., 80., 7.)),
];

#[test]
fn what_a_blur_shows_of_a_change_is_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui {
        panels: PANELS,
        label: Some(8),
        ..Ui::default()
    };
    screen.present(&base)?;
    let same = screen.present(&base)?;
    assert_eq!((same.changed, same.reported, same.rects), (0, 1, 1));

    type Change = fn(&mut Ui);
    let changes: [(&str, Change); 17] = [
        ("caret behind a panel", |ui| ui.caret = false),
        ("text beside a panel", |ui| ui.words[1] = 3),
        ("hover behind both", |ui| ui.hovered_row = Some(3)),
        ("underline", |ui| ui.underlined = Some(true)),
        ("card moved below a panel", |ui| ui.card = (190., 90.)),
        ("card moved away", |ui| ui.card = (240., 180.)),
        ("shadow color", |ui| {
            ui.shadow_color = hsla(0.9, 0.9, 0.5, 0.8)
        }),
        ("turned icon", |ui| ui.icon_angle = 0.7),
        ("label on top", |ui| ui.label = Some(9)),
        ("no label", |ui| ui.label = None),
        ("first panel gone", |ui| ui.panels[0] = None),
        ("second panel gone", |ui| ui.panels[1] = None),
        ("panels swapped", |ui| ui.panels.swap(0, 1)),
        ("radius", |ui| ui.panels[0].as_mut().unwrap().radius = 5.),
        ("corners", |ui| ui.panels[1].as_mut().unwrap().corners = 25.),
        ("clip", |ui| ui.panels[1].as_mut().unwrap().clip_width = 40.),
        ("moved panel", |ui| {
            let panel = ui.panels[0].as_mut().unwrap();
            (panel.bounds.0, panel.opacity) = (57., 0.5);
        }),
    ];
    for (name, change) in changes {
        let mut ui = base.clone();
        change(&mut ui);
        for (direction, ui) in [("to", &ui), ("back from", &base)] {
            let coverage = screen.present(ui)?;
            println!("{direction} {name}: {coverage:?}");
            assert!(coverage.changed > 0, "{name} shows");
            assert!(!coverage.everything, "{name} is only a part of the window");
        }
    }
    Ok(())
}

#[test]
fn a_change_out_of_reach_of_a_blur_leaves_it_alone() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui {
        panels: [Some(Panel::new(200., 120., 90., 80., 3.)), None],
        ..Ui::default()
    };
    screen.present(&base)?;
    let caret = screen.present(&Ui {
        caret: false,
        ..base.clone()
    })?;
    assert_eq!((caret.reported, caret.rects), (4 * 15, 1));
    // What is painted on top of a blur isn't blurred either.
    let panels = [Some(Panel::new(60., 30., 90., 80., 3.)), None];
    let base = Ui { panels, ..base };
    screen.present(&base)?;
    let label = screen.present(&Ui {
        label: Some(8),
        ..base
    })?;
    assert_eq!((label.reported, label.rects), (10 * 13, 1));
    Ok(())
}

#[test]
fn an_upload_behind_a_blur_is_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let atlas = screen.atlas.clone();
    image_tile(&atlas, 3);
    let first = image_tile(&atlas, 1);
    let ui = Ui {
        image: Some(first),
        panels: [
            // The image is beside the first panel, and only the first one shows any of it.
            Some(Panel::new(240., 5., 38., 40., 3.)),
            Some(Panel::new(190., 5., 48., 40., 3.)),
        ],
        ..Ui::default()
    };
    screen.present(&ui)?;
    atlas.remove(&image_key(1));
    let second = image_tile(&atlas, 2);
    assert_eq!(second.bounds, first.bounds, "the atlas reuses the place");
    let replaced = screen.present(&Ui {
        image: Some(AtlasTile {
            tile_id: first.tile_id,
            ..second
        }),
        ..ui
    })?;
    assert!(
        replaced.changed > 16 * 16 && !replaced.everything,
        "{replaced:?}"
    );
    Ok(())
}

#[test]
fn small_changes_are_reported_tightly() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui::default();
    screen.present(&base)?;
    let caret = screen.present(&Ui {
        caret: false,
        ..base.clone()
    })?;
    // 1.5 by 13 pixels, which touch 2 by 13, and one more on each side.
    assert_eq!((caret.reported, caret.rects), (4 * 15, 1));

    screen.present(&base)?;
    let hover = Ui {
        hovered_row: Some(3),
        ..base.clone()
    };
    // The text of the row is now drawn after that of the others, which stays as it is.
    for ui in [&hover, &base] {
        let coverage = screen.present(ui)?;
        assert!(coverage.reported <= 154 * 21, "{coverage:?}");
    }
    Ok(())
}

#[test]
fn a_new_drawing_order_is_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui {
        card: (60., 40.),
        ..Ui::default()
    };
    screen.present(&base)?;
    for card_below_text in [true, false] {
        let coverage = screen.present(&Ui {
            card_below_text,
            ..base.clone()
        })?;
        assert!(coverage.changed > 0 && !coverage.everything, "{coverage:?}");
    }
    Ok(())
}

#[test]
fn a_new_size_or_scale_is_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let ui = Ui::default();
    screen.present(&ui)?;
    let scene = ui.scene(&screen.atlas);
    for size in [device_size(300, 260), device_size(SIZE.0, SIZE.1)] {
        assert!(screen.draw(&scene, size, true)?.everything);
        assert!(!screen.draw(&scene, size, true)?.everything);
    }
    let scaled = Ui {
        scale: 1.25,
        ..ui.clone()
    };
    for ui in [&scaled, &ui] {
        assert!(screen.present(ui)?.everything, "most of the window moved");
        assert_eq!(screen.present(ui)?.changed, 0);
    }
    screen.damage.invalidate();
    assert!(
        screen.present(&ui)?.everything,
        "a surface that was replaced"
    );
    Ok(())
}

#[test]
fn what_a_failed_present_would_have_shown_is_reported_later() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui::default();
    screen.present(&base)?;
    let size = device_size(SIZE.0, SIZE.1);
    let changes = [
        Ui {
            caret: false,
            ..base.clone()
        },
        Ui {
            words: [9; 8],
            ..base.clone()
        },
        Ui {
            icon_angle: 1.,
            ..base.clone()
        },
    ];
    for ui in &changes {
        let scene = ui.scene(&screen.atlas);
        screen.draw(&scene, size, false)?;
    }
    let last = screen.present(&changes[2])?;
    assert!(last.changed > 0 && !last.everything, "{last:?}");
    assert_eq!(screen.present(&changes[2])?.changed, 0);

    // A first present that fails leaves everything to the next one.
    let mut screen = Screen::new()?;
    let scene = base.scene(&screen.atlas);
    for presented in [false, false, true] {
        assert!(screen.draw(&scene, size, presented)?.everything);
    }
    assert!(!screen.draw(&scene, size, true)?.everything);
    Ok(())
}

#[test]
fn atlas_changes_behind_the_same_scene_are_reported() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let size = device_size(SIZE.0, SIZE.1);
    let atlas = screen.atlas.clone();
    // Keeps the texture alive while the other image is gone.
    image_tile(&atlas, 3);
    let first = image_tile(&atlas, 1);
    let ui = Ui {
        image: Some(first),
        ..Ui::default()
    };
    screen.present(&ui)?;

    // Another image takes the place of the first one, so its sprite is the same.
    atlas.remove(&image_key(1));
    let second = image_tile(&atlas, 2);
    assert_eq!(
        (second.texture_id, second.bounds),
        (first.texture_id, first.bounds),
        "the atlas reuses the place"
    );
    let ui = Ui {
        image: Some(AtlasTile {
            tile_id: first.tile_id,
            ..second
        }),
        ..ui
    };
    let replaced = screen.present(&ui)?;
    assert!(replaced.changed > 0 && !replaced.everything, "{replaced:?}");
    assert_eq!(screen.present(&ui)?.changed, 0);

    // A sprite whose texture is released isn't drawn any more.
    let stale = ui.scene(&atlas);
    atlas.remove(&image_key(2));
    atlas.remove(&image_key(3));
    let released = screen.draw(&stale, size, true)?;
    assert!(released.changed > 0 && released.everything, "{released:?}");

    // Glyphs that are evicted may have others in their place.
    let ui = Ui { image: None, ..ui };
    screen.present(&ui)?;
    assert!(!screen.present(&ui)?.everything);
    let generation = atlas.generation();
    atlas.evict_unused(2);
    assert_ne!(atlas.generation(), generation);
    let words = [30, 31, 32, 33, 34, 35, 36, 37];
    assert!(screen.present(&Ui { words, ..ui })?.everything);
    Ok(())
}

#[test]
fn the_kill_switch_reports_everything() -> anyhow::Result<()> {
    let mut screen = Screen::with_kill_switch(Some("1"))?;
    let mut ui = Ui::default();
    for _ in 0..4 {
        ui.caret = !ui.caret;
        assert!(screen.present(&ui)?.everything);
    }
    Ok(())
}

#[test]
fn only_vulkan_presents_in_parts() -> anyhow::Result<()> {
    let renderer = WgpuHeadlessRenderer::new()?;
    let backend = renderer.core.adapter_info.backend;
    let supported = renderer.context.supports_partial_present();
    println!("{backend:?} presents in parts: {supported}");
    assert!(backend == wgpu::Backend::Vulkan || !supported);
    assert!(!WgpuContext::new_noop()?.supports_partial_present());
    Ok(())
}

#[test]
fn random_changes_and_failed_presents_are_reported() -> anyhow::Result<()> {
    present_random_changes(Ui::default(), 14)
}

#[test]
fn random_changes_around_blurs_are_reported() -> anyhow::Result<()> {
    let base = Ui {
        panels: PANELS,
        ..Ui::default()
    };
    present_random_changes(base, 20)
}

/// Presents frames that each make a few of the first `kinds` changes below.
fn present_random_changes(mut ui: Ui, kinds: u32) -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let atlas = screen.atlas.clone();
    let images = [
        None,
        Some(image_tile(&atlas, 1)),
        Some(image_tile(&atlas, 2)),
    ];
    // A linear congruential generator, so that every run is the same.
    let mut state = 0x2545_f491_u64;
    let mut random = |limit: u32| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as u32 % limit
    };
    let (mut changed, mut partial) = (0, 0);
    const FRAMES: usize = 400;
    for _ in 0..FRAMES {
        for _ in 0..random(3) {
            match random(kinds) {
                0 => ui.caret = !ui.caret,
                1 => ui.hovered_row = Some(random(9) as usize).filter(|row| *row < 8),
                2 => ui.words[random(8) as usize] = random(12),
                3 => ui.words.swap(random(8) as usize, random(8) as usize),
                4 => ui.underlined = [None, Some(false), Some(true)][random(3) as usize],
                5 => ui.blur = random(20) as f32 / 2.,
                6 => ui.shadow_color.a = random(10) as f32 / 10.,
                7 => ui.inset = !ui.inset,
                8 => {
                    ui.card = (
                        random(1400) as f32 / 4. - 40.,
                        random(1000) as f32 / 4. - 30.,
                    )
                }
                9 => {
                    let clip = (random(300) as f32 / 4., random(200) as f32 / 4.);
                    ui.card_clip = Some(clip).filter(|clip| clip.0 > 20.);
                }
                10 => ui.card_below_text = !ui.card_below_text,
                11 => ui.image = images[random(3) as usize],
                12 => ui.icon_angle = random(700) as f32 / 100.,
                13 => ui.curve = random(80) as f32,
                14 => ui.label = Some(random(20)).filter(|label| *label > 3),
                15 => ui.panels.swap(0, 1),
                kind => {
                    let index = random(2) as usize;
                    let panel = ui.panels[index].get_or_insert(PANELS[index].unwrap());
                    match kind {
                        16 => {
                            panel.bounds.0 = random(1400) as f32 / 4. - 40.;
                            panel.bounds.1 = random(1000) as f32 / 4. - 30.;
                        }
                        17 => panel.radius = random(40) as f32 / 4. + 0.25,
                        18 => panel.corners = random(30) as f32,
                        _ => ui.panels[index] = None,
                    }
                }
            }
        }
        let scene = ui.scene(&atlas);
        let presented = random(5) > 0;
        let coverage = screen.draw(&scene, device_size(SIZE.0, SIZE.1), presented)?;
        changed += usize::from(coverage.changed > 0);
        partial += usize::from(!coverage.everything);
    }
    println!("{FRAMES} frames: {changed} changed something, {partial} were reported in parts");
    assert!(changed > FRAMES / 3 && partial > FRAMES / 2);
    Ok(())
}

#[test]
fn a_steady_frame_is_compared_without_allocating() -> anyhow::Result<()> {
    compare_without_allocating([None; 2])?;
    compare_without_allocating(PANELS)
}

fn compare_without_allocating(panels: [Option<Panel>; 2]) -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let base = Ui {
        panels,
        ..Ui::default()
    };
    let base_scene = base.scene(&screen.atlas);
    let hover = Ui {
        caret: false,
        hovered_row: Some(1),
        ..base
    };
    let scenes = [base_scene, hover.scene(&screen.atlas)];
    let size = device_size(SIZE.0, SIZE.1);
    for scene in scenes.iter().cycle().take(6) {
        screen.draw(scene, size, true)?;
    }
    let allocated = allocated_by(|| {
        for scene in scenes.iter().cycle().take(50) {
            screen.damage.record(scene, size, &screen.atlas);
            assert!(!screen.damage.rects().is_empty());
            screen.damage.presented();
        }
    });
    assert_eq!(allocated, Allocated::default());
    Ok(())
}

/// Puts a sprite 8 pixels wide and 11 high into an empty window and takes it away again. Returns
/// whether that damaged the whole window.
fn sprite_comes_and_goes(x: f32, width: f32, offset: f32) -> anyhow::Result<bool> {
    let size = device_size(SIZE.0, SIZE.1);
    let mut screen = Screen::new()?;
    let mut empty = Scene::default();
    empty.finish();
    let mut scene = Scene::default();
    scene.insert_primitive(MonochromeSprite {
        edge_fade: [0.; 4],
        order: 0,
        animation: SpriteAnimationId::NONE,
        tile: mono_glyph(&screen.atlas, 2),
        bounds: bounds(x, 32., width, 11.),
        content_mask: ContentMask {
            bounds: bounds(0., 0., SIZE.0 as f32, SIZE.1 as f32),
        },
        color: gpui::white(),
        transformation: TransformationMatrix::unit()
            .translate(point(ScaledPixels(offset), ScaledPixels(0.))),
    });
    scene.finish();
    screen.draw(&empty, size, true)?;
    let comes = screen.draw(&scene, size, true)?;
    let goes = screen.draw(&empty, size, true)?;
    println!("x {x}, width {width}, moved by {offset}: {comes:?}, {goes:?}");
    assert!(comes.changed > 0 && goes.changed == comes.changed);
    assert_eq!(comes.everything, goes.everything);
    Ok(comes.everything)
}

#[test]
fn a_sprite_moved_from_far_away_is_reported() -> anyhow::Result<()> {
    assert!(!sprite_comes_and_goes(100., 8., -84.)?);
    // Half the width is lost to rounding there, so its place can't be told from its center.
    assert!(sprite_comes_and_goes(67108864., 8., -67108848.)?);
    Ok(())
}

#[test]
fn a_sprite_with_a_negative_width_is_reported() -> anyhow::Result<()> {
    assert!(!sprite_comes_and_goes(24., -8., 1.)?);
    Ok(())
}

/// Gives each of `count` images a texture of its own and draws all of them. They stay uploads that
/// wait for the next frame.
fn uploaded_images(atlas: &WgpuAtlas, count: usize) -> anyhow::Result<Scene> {
    let pixels = [90, 160, 230, 255].repeat(513 * 8);
    let mut scene = Scene::default();
    for index in 0..count {
        let tile = atlas
            .get_or_insert_with(image_key(index), &mut || {
                Ok(Some((device_size(513, 8), Cow::Borrowed(&pixels))))
            })?
            .expect("the builder always returns a tile");
        let (column, row) = (index % 64, index / 64);
        scene.insert_primitive(PolychromeSprite {
            edge_fade: [0.; 4],
            order: 0,
            pad: 0,
            tile,
            grayscale: false.into(),
            opacity: 1.,
            bounds: bounds(column as f32 * 5., row as f32 * 3., 3., 2.),
            content_mask: ContentMask {
                bounds: bounds(0., 0., SIZE.0 as f32, SIZE.1 as f32),
            },
            corner_radii: Corners::default(),
        });
    }
    scene.finish();
    Ok(scene)
}

#[test]
fn many_uploads_are_each_looked_at_once() -> anyhow::Result<()> {
    const TEXTURES: usize = 4096;
    // So many textures would slow down the frames of other tests on a device that draws.
    let atlas = WgpuAtlas::from_context(&WgpuContext::new_noop()?);
    let mut damage = DamageTracker::new(true, None);
    let scene = uploaded_images(&atlas, TEXTURES)?;
    assert_eq!(scene.polychrome_sprites.len(), TEXTURES);
    let size = device_size(SIZE.0, SIZE.1);
    let mut record = |invalidate: bool| {
        if invalidate {
            damage.invalidate();
        }
        damage.uploads.lookups.set(0);
        damage.record(&scene, size, &atlas);
        let everything = damage.rects().is_empty();
        damage.presented();
        (damage.uploads.lookups.get(), everything)
    };

    // Nothing has to be looked up if the whole window is damaged anyway.
    assert_eq!(record(false), (0, true));
    // Once for the upload and once for the sprite.
    assert_eq!(record(false).0, 2 * TEXTURES);
    assert_eq!(record(true), (0, true));
    let allocated = allocated_by(|| {
        assert_eq!(record(false).0, 2 * TEXTURES);
    });
    assert_eq!(allocated, Allocated::default());
    Ok(())
}

#[test]
fn blurs_over_each_other_do_not_multiply_what_was_uploaded() -> anyhow::Result<()> {
    let atlas = WgpuAtlas::from_context(&WgpuContext::new_noop()?);
    let mut damage = DamageTracker::new(true, None);
    let mut scene = uploaded_images(&atlas, 1)?;
    for index in 0..18 {
        let radius = ScaledPixels(2.);
        scene.insert_primitive(BackdropBlur {
            order: 0,
            radius,
            bounds: bounds(index as f32, 0., 30., 30.),
            corner_radii: Corners::default(),
            content_mask: ContentMask {
                bounds: bounds(0., 0., SIZE.0 as f32, SIZE.1 as f32),
            },
            opacity: 1.,
            pad: 0,
        });
    }
    scene.finish();
    let size = device_size(SIZE.0, SIZE.1);
    damage.record(&scene, size, &atlas);
    damage.presented();
    let allocated = allocated_by(|| damage.record(&scene, size, &atlas));
    assert!(!damage.rects().is_empty());
    assert!(allocated.bytes < 4096, "{allocated:?}");
    Ok(())
}

/// How often a blur is compared with an area to find the damage of a frame that draws `blurs`
/// panels over 4096 images. They are uploaded again, and if `moved` they also moved.
fn blur_steps(blurs: usize, opacity: f32, moved: bool) -> anyhow::Result<usize> {
    let atlas = WgpuAtlas::from_context(&WgpuContext::new_noop()?);
    let size = device_size(SIZE.0, SIZE.1);
    let mut damage = DamageTracker::new(true, None);
    let mut steps = 0;
    for frame in 0..2 {
        let mut scene = uploaded_images(&atlas, 4096)?;
        if moved && frame == 1 {
            for sprite in &mut scene.polychrome_sprites {
                sprite.bounds.origin.x.0 += 1.;
            }
        }
        for _ in 0..blurs {
            scene.insert_primitive(BackdropBlur {
                order: 0,
                radius: ScaledPixels(2.),
                bounds: bounds(0., 0., 30., 30.),
                corner_radii: Corners::default(),
                content_mask: ContentMask {
                    bounds: bounds(0., 0., SIZE.0 as f32, SIZE.1 as f32),
                },
                opacity,
                pad: 0,
            });
        }
        scene.finish();
        BLUR_STEPS.set(0);
        damage.record(&scene, size, &atlas);
        steps = BLUR_STEPS.get();
        damage.presented();
    }
    println!("{blurs} blurs, opacity {opacity}, moved {moved}: {steps} steps");
    Ok(steps)
}

#[test]
fn the_work_for_blurs_grows_with_their_number_only() -> anyhow::Result<()> {
    let mut counted = Vec::new();
    for moved in [false, true] {
        counted.push((0, blur_steps(128, 0., moved)?));
        for blurs in [0, 1, 128, 256] {
            counted.push((blurs, blur_steps(blurs, 1., moved)?));
        }
    }
    for (blurs, steps) in counted {
        assert!(steps <= 8 * blurs, "{blurs} blurs took {steps} steps");
        assert!(steps >= blurs, "each one is looked at");
    }
    Ok(())
}

#[test]
fn a_blur_that_is_not_drawn_is_no_damage() -> anyhow::Result<()> {
    let mut screen = Screen::new()?;
    let with_panel = |panel: Option<Panel>, caret: bool| Ui {
        panels: [panel, None],
        caret,
        ..Ui::default()
    };
    let shown = Panel::new(60., 20., 90., 60., 4.);
    let transparent = Panel {
        opacity: 0.,
        ..shown
    };
    let outside = Panel {
        bounds: (-200., 20., 90., 60.),
        ..shown
    };
    let blurs_only = |ui: &Ui, screen: &Screen| {
        let mut scene = ui.scene(&screen.atlas);
        // The tint on top of a panel would be damage of its own.
        scene.quads.retain(|quad| quad.background != tint().into());
        scene
    };
    let size = device_size(SIZE.0, SIZE.1);
    for hidden in [transparent, outside] {
        let scene = blurs_only(&with_panel(None, true), &screen);
        screen.draw(&scene, size, true)?;
        let scene = blurs_only(&with_panel(Some(hidden), true), &screen);
        let comes = screen.draw(&scene, size, true)?;
        assert_eq!((comes.changed, comes.reported), (0, 1));
        // The caret is behind it.
        let scene = blurs_only(&with_panel(Some(hidden), false), &screen);
        assert_eq!(screen.draw(&scene, size, true)?.reported, 4 * 15);
        let scene = blurs_only(&with_panel(Some(shown), false), &screen);
        let appears = screen.draw(&scene, size, true)?;
        assert!(appears.changed > 0 && !appears.everything, "{appears:?}");
    }
    Ok(())
}

/// The renderer of a window, without the window. It has an error state of its own, as other tests
/// use the same device.
fn windowless_renderer() -> anyhow::Result<WgpuRenderer> {
    let WgpuHeadlessRenderer { core, context, .. } = WgpuHeadlessRenderer::new()?;
    let config = WgpuSurfaceConfig {
        size: device_size(SIZE.0, SIZE.1),
        transparent: false,
        preferred_present_mode: None,
        desired_maximum_frame_latency: 2,
    };
    let alpha_mode = wgpu::CompositeAlphaMode::Opaque;
    Ok(WgpuRenderer {
        context: None,
        compositor_gpu: None,
        surface_config: WgpuRenderer::surface_configuration_for(
            &context.device,
            &config,
            core.target_format,
            wgpu::PresentMode::Fifo,
            alpha_mode,
        ),
        surface_configured: false,
        surface_config_provisional: false,
        configure_refusals: ConfigureRefusals::default(),
        select_gpu: false,
        atlas: core.atlas.clone(),
        state: RendererState::Unconfigured { core },
        transparent_alpha_mode: alpha_mode,
        opaque_alpha_mode: alpha_mode,
        max_texture_size: context.device.limits().max_texture_dimension_2d,
        is_bgr: false,
        failed_frame_count: 0,
        device_errors: Arc::default(),
        observed_error_generation: 0,
        last_surface_error: None,
        needs_redraw: false,
        suboptimal: SuboptimalRebuild::default(),
        damage: DamageTracker::new(true, None),
        gpu_fence: None,
        gpu_completions: Arc::default(),
    })
}

/// Draws the same scene once more, without a surface. Returns the error of an earlier frame and
/// the number of rectangles: none is the whole window, and an unchanged one has one.
fn present_again(renderer: &mut WgpuRenderer) -> (Option<String>, usize) {
    let scene = Ui::default().scene(&renderer.atlas);
    let error = renderer.take_frame_error();
    let size = device_size(SIZE.0, SIZE.1);
    renderer.damage.record(&scene, size, &renderer.atlas);
    let rects = renderer.damage.rects().len();
    // Takes the uploads, as drawing the frame does.
    let device = &renderer.core().expect("it has a device").resources.device;
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.atlas.before_frame(&mut encoder);
    renderer.damage.presented();
    (error, rects)
}

#[test]
fn a_window_that_lost_its_contents_is_presented_whole() -> anyhow::Result<()> {
    let mut renderer = windowless_renderer()?;
    assert_eq!(present_again(&mut renderer), (None, 0));
    assert_eq!(present_again(&mut renderer), (None, 1));
    renderer.invalidate_damage();
    assert_eq!(present_again(&mut renderer), (None, 0));
    assert_eq!(present_again(&mut renderer), (None, 1));
    Ok(())
}

#[test]
fn a_frame_with_a_gpu_error_is_presented_again_whole() -> anyhow::Result<()> {
    let mut renderer = windowless_renderer()?;
    assert_eq!(present_again(&mut renderer), (None, 0));
    let error = || "a draw failed".to_string();
    renderer.device_errors.record(error());
    assert_eq!(present_again(&mut renderer), (Some(error()), 0));
    assert_eq!(present_again(&mut renderer), (None, 1));
    renderer.last_surface_error = Some(error());
    assert_eq!(present_again(&mut renderer), (Some(error()), 0));
    assert_eq!(present_again(&mut renderer), (None, 1));
    Ok(())
}
