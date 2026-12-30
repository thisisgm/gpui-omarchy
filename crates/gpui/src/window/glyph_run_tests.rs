// ! A glyph run pushes the sprites painting its glyphs one by one pushes, and looks tiles up only
// when its key moves.
use crate::{
    AtlasState, Bounds, ContentMask, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId,
    GlyphRun, HeadlessAtlasBackend, Hsla, IntoElement, LineLayout, NoopTextSystem, Pixels,
    PlatformTextSystem, Point, RenderGlyphParams, ShapedGlyph, ShapedGlyphs, ShapedRun, Size,
    Styled as _, TestAppContext, TextRenderingMode, VisualTestContext, Window, canvas, point, px,
    size,
};
use anyhow::Result;
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

// Raster bounds that differ by glyph, subpixel variant, scale, dilation and emoji, so a stale tile
// or offset shows.
#[derive(Default)]
struct Glyphs {
    raster_bounds_calls: AtomicUsize,
}

impl PlatformTextSystem for Glyphs {
    fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> Result<()> {
        Ok(())
    }
    fn all_font_names(&self) -> Vec<String> {
        Vec::new()
    }
    fn font_id(&self, _: &Font) -> Result<FontId> {
        Ok(FontId(1))
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        NoopTextSystem.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        NoopTextSystem.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        NoopTextSystem.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        NoopTextSystem.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.raster_bounds_calls.fetch_add(1, Ordering::Relaxed);
        let id = params.glyph_id.0 as i32;
        let scale = (params.scale_factor * 2.) as i32;
        let (variant, dilation) = (params.subpixel_variant.x as i32, params.dilation as i32);
        Ok(match (id, params.is_emoji) {
            (0, _) => Bounds::default(),
            (_, true) => Bounds {
                origin: point(DevicePixels(-1), DevicePixels(-6 * scale)),
                size: size(DevicePixels(8 * scale), DevicePixels(8 * scale)),
            },
            _ => Bounds {
                origin: point(
                    DevicePixels(variant - id % 3),
                    DevicePixels(-8 - id % 5 - dilation),
                ),
                size: size(
                    DevicePixels(3 + id % 7 + variant + dilation),
                    DevicePixels(9 + id % 4 + scale),
                ),
            },
        })
    }
    fn rasterize_glyph(
        &self,
        _: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let area = raster_bounds.size.width.0 * raster_bounds.size.height.0;
        Ok((raster_bounds.size, vec![0; area as usize]))
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        NoopTextSystem.layout_line(text, font_size, runs)
    }
    fn recommended_rendering_mode(&self, font_id: FontId, _: Pixels) -> TextRenderingMode {
        if font_id.0 == 1 {
            TextRenderingMode::Subpixel
        } else {
            TextRenderingMode::Grayscale
        }
    }
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        u8::from(color.l > 0.5)
    }
}

// Two fonts, fractional advances, a zero-sized glyph, vertical offsets either side of the baseline,
// and an emoji.
fn line() -> Arc<LineLayout> {
    let glyph = |id: u32, x: f32, y: f32, is_emoji: bool| ShapedGlyph {
        id: GlyphId(id),
        position: point(px(x), px(y)),
        index: 0,
        is_emoji,
    };
    let first = (1..12)
        .map(|id| glyph(id, id as f32 * 8.37 + 0.13, 0., false))
        .chain([glyph(0, 101., 0., false), glyph(13, 104.2, -1.6, false)]);
    Arc::new(LineLayout {
        font_size: px(14.),
        width: px(140.),
        ascent: px(11.),
        descent: px(3.),
        runs: vec![
            ShapedRun {
                font_id: FontId(1),
                glyphs: ShapedGlyphs::from_vec(first.collect()),
            },
            ShapedRun {
                font_id: FontId(2),
                glyphs: ShapedGlyphs::from_vec(vec![
                    glyph(21, 110.55, 0., false),
                    glyph(22, 118.9, 0.35, false),
                    glyph(5, 126.31, 0., true),
                ]),
            },
        ],
        len: 16,
    })
}

fn by_glyph(window: &mut Window, line: &LineLayout, origin: Point<Pixels>, color: Hsla) {
    for run in &line.runs {
        for glyph in &run.glyphs {
            let at = point(origin.x + glyph.position.x, origin.y + glyph.position.y);
            if glyph.is_emoji {
                window
                    .paint_emoji(at, run.font_id, glyph.id, line.font_size)
                    .unwrap();
            } else {
                window
                    .paint_glyph(at, run.font_id, glyph.id, line.font_size, color)
                    .unwrap();
            }
        }
    }
}

// Paints into a cleared scene and returns every sprite the paint pushed, read before anything else
// draws.
fn sprites(cx: &mut VisualTestContext, paint: impl FnOnce(&mut Window) + 'static) -> Vec<String> {
    sprites_with_app(cx, |window, _| paint(window))
}

fn sprites_with_app(
    cx: &mut VisualTestContext,
    paint: impl FnOnce(&mut Window, &mut crate::App) + 'static,
) -> Vec<String> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let out = Rc::clone(&seen);
    cx.update(|window, _| window.next_frame.scene.clear());
    cx.draw(
        point(px(0.), px(0.)),
        size(px(400.), px(300.)),
        move |_, _| {
            canvas(
                |_, _, _| (),
                move |_, _, window, cx| {
                    let scene = &window.next_frame.scene;
                    let from = (
                        scene.monochrome_sprites.len(),
                        scene.subpixel_sprites.len(),
                        scene.polychrome_sprites.len(),
                    );
                    paint(window, cx);
                    let scene = &window.next_frame.scene;
                    let mono = scene.monochrome_sprites[from.0..]
                        .iter()
                        .map(|s| format!("{s:?}"));
                    let subpixel = scene.subpixel_sprites[from.1..]
                        .iter()
                        .map(|s| format!("{s:?}"));
                    let poly = scene.polychrome_sprites[from.2..]
                        .iter()
                        .map(|s| format!("{s:?}"));
                    *out.borrow_mut() = mono.chain(subpixel).chain(poly).collect();
                },
            )
            .size_full()
            .into_any_element()
        },
    );
    seen.take()
}

#[derive(Clone, Copy)]
struct Step {
    origin: Point<Pixels>,
    color: Hsla,
    scale: f32,
    opacity: Option<f32>,
    mask: Option<Bounds<Pixels>>,
}

fn paint(window: &mut Window, step: Step, f: impl FnOnce(&mut Window)) {
    window.with_element_opacity(step.opacity, |window| {
        window.with_content_mask(step.mask.map(|bounds| ContentMask { bounds }), f)
    });
}

fn gray(l: f32) -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l,
        a: 1.,
    }
}

struct CachedGlyph(Rc<Cell<usize>>);

impl crate::Render for CachedGlyph {
    fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
        self.0.set(self.0.get() + 1);
        canvas(
            |_, _, _| (),
            |bounds, (), window, _| {
                window
                    .paint_glyph(
                        bounds.origin + point(px(5.), px(20.)),
                        FontId(2),
                        GlyphId(21),
                        px(14.),
                        gray(0.2),
                    )
                    .unwrap();
            },
        )
        .size_full()
    }
}

struct CachedGlyphRoot(crate::Entity<CachedGlyph>);

impl crate::Render for CachedGlyphRoot {
    fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
        self.0
            .clone()
            .cached(crate::StyleRefinement::default().size(px(64.)))
    }
}

#[test]
fn evicting_a_glyph_repaints_cached_views() {
    use crate::AppContext as _;

    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let renders = Rc::new(Cell::new(0));
    let (_, mut cx) =
        app.add_window_view(|_, cx| CachedGlyphRoot(cx.new(|_| CachedGlyph(renders.clone()))));

    cx.update(|window, cx| {
        let tile = |window: &Window| window.rendered_frame.scene.monochrome_sprites[0].tile;
        let old_tile = tile(window);
        window.draw(cx);
        assert_eq!(renders.get(), 1);
        assert_eq!(tile(window), old_tile);

        window
            .sprite_atlas
            .remove_where(&mut |key| matches!(key, crate::AtlasKey::Glyph(_)));
        window.draw(cx);
        assert_eq!(renders.get(), 2);
        assert_ne!(tile(window), old_tile);

        window.draw(cx);
        assert_eq!(renders.get(), 2, "the new glyph tiles can be replayed");
    });
}

#[test]
fn mid_paint_glyph_eviction_schedules_refresh_for_cached_views() {
    use crate::{AppContext as _, ParentElement as _, div};

    struct MidPaintEvictRoot {
        cached: crate::Entity<CachedGlyph>,
        evict_once: Rc<Cell<bool>>,
        run: Rc<GlyphRun>,
    }

    impl crate::Render for MidPaintEvictRoot {
        fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
            let evict_once = self.evict_once.clone();
            let run = self.run.clone();
            div()
                .child(
                    self.cached
                        .clone()
                        .cached(crate::StyleRefinement::default().size(px(64.))),
                )
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            if evict_once.replace(false) {
                                window.sprite_atlas.remove_where(&mut |key| {
                                    matches!(key, crate::AtlasKey::Glyph(_))
                                });
                            }
                            window
                                .paint_glyph_run(
                                    bounds.origin + point(px(5.), px(20.)),
                                    &run,
                                    gray(0.2),
                                )
                                .unwrap();
                        },
                    )
                    .size(px(64.)),
                )
        }
    }

    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let renders = Rc::new(Cell::new(0));
    let evict_once = Rc::new(Cell::new(false));
    let (_, mut cx) = app.add_window_view(|_, cx| MidPaintEvictRoot {
        cached: cx.new(|_| CachedGlyph(renders.clone())),
        evict_once: evict_once.clone(),
        run: Rc::new(GlyphRun::new(line())),
    });

    let old_tile = cx.update(|window, _| {
        assert_eq!(renders.get(), 1);
        window.rendered_frame.scene.monochrome_sprites[0].tile
    });

    evict_once.set(true);
    cx.update(|window, cx| {
        window.draw(cx);
        assert!(!evict_once.get(), "sibling must run mid-paint eviction");
        assert_eq!(
            renders.get(),
            1,
            "cached child painted before sibling evicted"
        );
        assert_eq!(
            window.rendered_frame.scene.monochrome_sprites[0].tile,
            old_tile
        );
        assert!(
            !window.next_frame_callbacks.borrow().is_empty(),
            "mid-paint eviction must schedule a next-frame refresh"
        );
    });

    cx.platform_window()
        .simulate_frame_request(Default::default());
    cx.update(|window, _| {
        assert_eq!(renders.get(), 2, "mid-paint eviction queued a refresh");
        assert_ne!(
            window.rendered_frame.scene.monochrome_sprites[0].tile,
            old_tile
        );
    });
}

#[test]
fn a_glyph_run_pushes_the_sprites_its_glyphs_push_one_by_one_and_resolves_only_when_its_key_moves()
{
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let mut cx = app.add_empty_window();
    let run = Rc::new(GlyphRun::new(line()));
    let at = |x: f32, y: f32| point(px(x), px(y));
    let base = Step {
        origin: at(10., 20.),
        color: gray(0.2),
        scale: 2.,
        opacity: None,
        mask: None,
    };
    let mask = Some(Bounds::new(at(40., 30.), size(px(60.), px(24.))));
    // Each step paints the run under one new condition, with whether that condition must look tiles
    // up again.
    let steps = [
        (base, true),
        (
            Step {
                origin: at(10., 57.4),
                ..base
            },
            false,
        ),
        (
            Step {
                origin: at(10., 3.5),
                ..base
            },
            false,
        ),
        (
            Step {
                origin: at(10.13, 3.5),
                ..base
            },
            true,
        ),
        (
            Step {
                origin: at(10.13, 3.5),
                color: gray(0.9),
                ..base
            },
            true,
        ),
        (
            Step {
                origin: at(10.13, 99.75),
                color: gray(0.95),
                ..base
            },
            false,
        ),
        (
            Step {
                origin: at(10.13, 99.75),
                color: gray(0.9),
                scale: 1.5,
                ..base
            },
            true,
        ),
        (
            Step {
                origin: at(37.62, 41.3),
                opacity: Some(0.5),
                mask,
                scale: 1.5,
                ..base
            },
            true,
        ),
        (
            Step {
                origin: at(37.62, 28.8),
                opacity: Some(0.5),
                mask,
                scale: 1.5,
                ..base
            },
            false,
        ),
    ];
    let mut resolves = 0;
    for (number, (step, resolves_again)) in steps.into_iter().enumerate() {
        cx.simulate_scale_factor_change(step.scale);
        let line = Arc::clone(run.line());
        let expected = sprites(&mut cx, move |window| {
            paint(window, step, |window| {
                by_glyph(window, &line, step.origin, step.color)
            })
        });
        let painted_run = Rc::clone(&run);
        let painted = sprites(&mut cx, move |window| {
            paint(window, step, |window| {
                window
                    .paint_glyph_run(step.origin, &painted_run, step.color)
                    .unwrap()
            })
        });
        assert!(
            !expected.is_empty(),
            "step {number} painted nothing to compare"
        );
        assert_eq!(
            painted, expected,
            "step {number} differs from painting glyph by glyph"
        );
        resolves += usize::from(resolves_again);
        assert_eq!(
            run.resolves(),
            resolves,
            "step {number} looked tiles up when it should not, or missed one"
        );
    }
}

#[test]
fn negative_glyph_origins_keep_their_subpixel_variant() {
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let mut cx = app.add_empty_window();
    cx.simulate_scale_factor_change(1.);
    let glyph = ShapedGlyph {
        id: GlyphId(3),
        position: Point::default(),
        index: 0,
        is_emoji: false,
    };
    let line = Arc::new(LineLayout {
        font_size: px(14.),
        width: px(8.),
        len: 1,
        runs: vec![ShapedRun {
            font_id: FontId(2),
            glyphs: [glyph].into_iter().collect(),
        }],
        ..Default::default()
    });
    let origin = point(px(-0.25), px(20.));
    let single = {
        let line = line.clone();
        sprites(&mut cx, move |window| {
            let from = window.next_frame.scene.monochrome_sprites.len();
            by_glyph(window, &line, origin, gray(0.2));
            // The raster fixture puts variant 3 three pixels to the right of the integer anchor.
            assert_eq!(
                window.next_frame.scene.monochrome_sprites[from]
                    .bounds
                    .left()
                    .0,
                2.
            );
        })
    };
    let batched = sprites(&mut cx, move |window| {
        window
            .paint_glyph_run(origin, &GlyphRun::new(line), gray(0.2))
            .unwrap();
    });
    assert_eq!(single, batched);
}

#[test]
fn a_glyph_run_moved_to_another_atlas_looks_its_tiles_up_there() {
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let run = Rc::new(GlyphRun::new(line()));
    let origin = point(px(10.), px(20.));
    let color = gray(0.2);
    let mut first = app.add_empty_window();
    let painted_run = Rc::clone(&run);
    sprites(&mut first, move |window| {
        window.paint_glyph_run(origin, &painted_run, color).unwrap()
    });
    // The second atlas hands out its ids in another order, so a tile carried over from the first
    // would show.
    let mut second = app.add_empty_window();
    let line = Arc::clone(run.line());
    sprites(&mut second, move |window| {
        by_glyph(window, &line, point(px(10.13), px(20.)), color)
    });
    let line = Arc::clone(run.line());
    let expected = sprites(&mut second, move |window| {
        by_glyph(window, &line, origin, color)
    });
    let painted_run = Rc::clone(&run);
    let painted = sprites(&mut second, move |window| {
        window.paint_glyph_run(origin, &painted_run, color).unwrap()
    });
    assert!(!expected.is_empty());
    assert_eq!(painted, expected);
    assert_eq!(run.resolves(), 2);
}

#[test]
fn every_atlas_and_every_clear_gets_its_own_generation() {
    let mut first = AtlasState::new(HeadlessAtlasBackend::default());
    let second = AtlasState::new(HeadlessAtlasBackend::default());
    let before = first.generation();
    assert_ne!(before, second.generation());
    first.clear(|_| {});
    assert_ne!(first.generation(), before);
    assert_ne!(first.generation(), second.generation());
}

#[test]
fn a_glyph_run_looks_a_removed_glyph_tile_up_again() {
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(Arc::new(Glyphs::default()))
        .build();
    let mut cx = app.add_empty_window();
    let run = Rc::new(GlyphRun::new(line()));
    let origin = point(px(10.), px(20.));
    let color = gray(0.2);
    let painted_run = Rc::clone(&run);
    sprites(&mut cx, move |window| {
        window.paint_glyph_run(origin, &painted_run, color).unwrap();
    });
    let removed_run = Rc::clone(&run);
    cx.update(move |window, _| {
        let line = removed_run.line();
        let shaped = &line.runs[0];
        let glyph = &shaped.glyphs[0];
        let scale_factor = window.scale_factor();
        let x = (origin.x + glyph.position.x).0 * scale_factor;
        let variants = crate::SUBPIXEL_VARIANTS_X as f32;
        let quantized_x = super::round_half_toward_zero(x * variants) / variants;
        let key = RenderGlyphParams {
            font_id: shaped.font_id,
            glyph_id: glyph.id,
            font_size: line.font_size,
            subpixel_variant: point((quantized_x.fract() * variants) as u8, 0),
            scale_factor,
            is_emoji: false,
            subpixel_rendering: window
                .should_use_subpixel_rendering(shaped.font_id, line.font_size),
            dilation: window.text_system().glyph_dilation_for_color(color),
        }
        .into();
        assert!(
            window.sprite_atlas.contains(&key),
            "the run's first glyph has no tile"
        );
        let before = window.sprite_atlas.generation();
        window.sprite_atlas.remove(&key);
        assert!(!window.sprite_atlas.contains(&key));
        assert_ne!(
            window.sprite_atlas.generation(),
            before,
            "removing a glyph's tile kept the generation"
        );
    });
    let painted_run = Rc::clone(&run);
    let painted = sprites(&mut cx, move |window| {
        window.paint_glyph_run(origin, &painted_run, color).unwrap();
    });
    let line = Arc::clone(run.line());
    let expected = sprites(&mut cx, move |window| {
        by_glyph(window, &line, origin, color)
    });
    assert!(!expected.is_empty());
    assert_eq!(
        painted, expected,
        "the glyph run reused a removed atlas tile"
    );
    assert_eq!(
        run.resolves(),
        2,
        "the removal did not make the run look its tiles up again"
    );
}

fn wrapped_glyph_line(ids: &[u32]) -> crate::WrappedLine {
    let mut layout = crate::WrappedLineLayout::default();
    layout.unwrapped_layout = Arc::new(LineLayout {
        font_size: px(14.),
        width: px(8.) * ids.len(),
        ascent: px(11.),
        descent: px(3.),
        len: ids.len(),
        runs: vec![ShapedRun {
            font_id: FontId(2),
            glyphs: ids
                .iter()
                .enumerate()
                .map(|(index, &id)| ShapedGlyph {
                    id: GlyphId(id),
                    position: point(px(8.) * index, Pixels::ZERO),
                    index,
                    is_emoji: false,
                })
                .collect(),
        }],
    });
    crate::WrappedLine {
        layout: Arc::new(layout),
        text: "x".repeat(ids.len()).into(),
        decoration_runs: Vec::new(),
    }
}

#[test]
fn r2_offscreen_wrapped_line_keeps_raster_keys_cold() {
    let backend = Arc::new(Glyphs::default());
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(backend.clone())
        .build();
    let (_, mut cx) = app.add_window_view(|_, _| crate::EmptyView);
    let ids: Vec<_> = (1..=48).collect();
    let items = sprites_with_app(&mut cx, move |window, cx| {
        let line = wrapped_glyph_line(&ids);
        window.with_content_mask(
            Some(ContentMask {
                bounds: Bounds::new(Point::default(), size(px(80.), px(80.))),
            }),
            |window| {
                let outer = window.next_frame.scene.begin_replay_bounds();
                line.paint(
                    point(px(0.), px(3000.)),
                    px(14.),
                    crate::TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .unwrap();
                let coverage = window.next_frame.scene.end_replay_bounds(outer);
                assert!(!coverage.is_empty());
                assert!(coverage.top() >= crate::ScaledPixels(2900.));
            },
        );
    });
    assert!(items.is_empty());
    assert_eq!(backend.raster_bounds_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn offscreen_color_runs_scan_decorations_once() {
    const RUNS: usize = 2048;
    let backend = Arc::new(Glyphs::default());
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(backend.clone())
        .build();
    let (_, mut cx) = app.add_window_view(|_, _| crate::EmptyView);
    cx.simulate_scale_factor_change(1.);

    let layout = |count| LineLayout {
        font_size: px(14.),
        width: px(8.) * count,
        ascent: px(11.),
        descent: px(3.),
        len: count,
        runs: (0..count)
            .map(|index| ShapedRun {
                font_id: FontId(1 + index % 2),
                glyphs: [ShapedGlyph {
                    id: GlyphId(2),
                    position: point(px(8.) * index, Pixels::ZERO),
                    index,
                    is_emoji: false,
                }]
                .into_iter()
                .collect(),
            })
            .collect(),
    };
    let decorations = |count| {
        (0..count)
            .map(|index| crate::DecorationRun {
                len: 1,
                color: if index % 2 == 0 {
                    crate::black()
                } else {
                    crate::white()
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            })
            .collect::<Vec<_>>()
    };
    let paint = |cx: &mut VisualTestContext, count, y| {
        sprites_with_app(cx, move |window, cx| {
            let layout = layout(count);
            let decorations = decorations(count);
            window.with_content_mask(
                Some(ContentMask {
                    bounds: Bounds::new(Point::default(), size(px(80.), px(80.))),
                }),
                |window| {
                    let outer = window.next_frame.scene.begin_replay_bounds();
                    layout
                        .paint(
                            point(px(0.), px(y)),
                            px(14.),
                            crate::TextAlign::Left,
                            None,
                            &decorations,
                            window,
                            cx,
                        )
                        .unwrap();
                    let coverage = window.next_frame.scene.end_replay_bounds(outer);
                    if y == 3000. {
                        assert!(!coverage.is_empty());
                        assert!(coverage.top() >= crate::ScaledPixels(2900.));
                        assert!(coverage.right() >= crate::ScaledPixels((RUNS - 1) as f32 * 8.));
                    }
                },
            );
        })
    };

    crate::DECORATION_CHECKS.set(0);
    let items = paint(&mut cx, RUNS, 3000.);
    assert!(items.is_empty());
    assert_eq!(backend.raster_bounds_calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        crate::DECORATION_CHECKS.get(),
        RUNS,
        "culled decoration checks"
    );

    crate::DECORATION_CHECKS.set(0);
    assert_eq!(paint(&mut cx, 8, 8.).len(), 8);
    assert_eq!(
        crate::DECORATION_CHECKS.get(),
        0,
        "visible decoration checks"
    );
}

#[test]
fn r2_edge_ink_stays_visible_and_clipped_bounds_stay_cached() {
    let backend = Arc::new(Glyphs::default());
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(backend.clone())
        .build();
    let (_, mut cx) = app.add_window_view(|_, _| crate::EmptyView);
    cx.simulate_scale_factor_change(1.);
    let draw = |cx: &mut VisualTestContext, left| {
        sprites_with_app(cx, move |window, cx| {
            let line = wrapped_glyph_line(&[2, 3]);
            let mask = ContentMask {
                bounds: Bounds::new(Point::default(), size(px(16.), px(32.))),
            };
            window.with_content_mask(Some(mask), |window| {
                line.paint(
                    point(px(left), px(4.)),
                    px(14.),
                    crate::TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .unwrap();
                if left == 17. {
                    let sprites = &window.next_frame.scene.monochrome_sprites;
                    assert_eq!(
                        sprites.last().unwrap().bounds.left(),
                        crate::ScaledPixels(15.)
                    );
                }
            });
        })
    };
    let first = draw(&mut cx, 17.);
    assert_eq!(first.len(), 1);
    assert_eq!(backend.raster_bounds_calls.load(Ordering::Relaxed), 2);

    // Replace the shared bounds cache to expose any repeated lookup by the window.
    cx.update(|window, _| {
        window.text_system = Rc::new(crate::WindowTextSystem::new(Arc::new(
            crate::TextSystem::new(backend.clone()),
        )));
    });
    assert_eq!(draw(&mut cx, 17.), first);
    assert_eq!(backend.raster_bounds_calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        draw(&mut cx, 4.).len(),
        2,
        "a clipped entry can acquire a tile"
    );
    assert_eq!(backend.raster_bounds_calls.load(Ordering::Relaxed), 2);
}

#[test]
fn r2_cached_offscreen_text_repaints_when_moved_into_mask() {
    use crate::{AppContext as _, ParentElement as _, div};

    struct CachedText(Rc<Cell<usize>>);
    impl crate::Render for CachedText {
        fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            crate::StyledText::new("cached text")
        }
    }

    struct Root {
        child: crate::Entity<CachedText>,
        top: Rc<Cell<Pixels>>,
    }
    impl crate::Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
            let mut style = div()
                .absolute()
                .top(self.top.get())
                .left(px(4.))
                .w(px(140.))
                .h(px(24.));
            div()
                .relative()
                .size_full()
                .child(self.child.clone().cached(style.style().clone()))
        }
    }

    let backend = Arc::new(Glyphs::default());
    let mut app = TestAppContext::builder()
        .with_seed(0)
        .with_text_system(backend.clone())
        .build();
    let top = Rc::new(Cell::new(px(3000.)));
    let renders = Rc::new(Cell::new(0));
    let (root, mut cx) = app.add_window_view(|_, cx| Root {
        child: cx.new(|_| CachedText(renders.clone())),
        top: top.clone(),
    });
    cx.update(|window, cx| {
        let sprites =
            |window: &Window| format!("{:?}", window.rendered_frame.scene.monochrome_sprites);
        assert!(window.rendered_frame.scene.monochrome_sprites.is_empty());
        let cold_calls = backend.raster_bounds_calls.load(Ordering::Relaxed);
        let before = renders.get();
        window.draw(cx);
        assert_eq!(renders.get(), before, "offscreen text was replayed");

        root.update(cx, |_, cx| {
            top.set(px(4.));
            cx.notify();
        });
        window.draw(cx);
        assert!(renders.get() > before, "revealed text must repaint");
        assert!(!window.rendered_frame.scene.monochrome_sprites.is_empty());
        let revealed = sprites(window);
        window.refresh();
        window.draw(cx);
        assert_eq!(sprites(window), revealed);
        assert_eq!(
            cold_calls, 0,
            "offscreen cached paint must keep raster keys cold"
        );
    });
}
