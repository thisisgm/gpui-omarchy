use crate::{
    AssetSource, AtlasKey, AtlasTextureId, AtlasTile, Bounds, Corners, DevicePixels, HeadlessAtlas,
    ImageSource, ObjectFit, PlatformAtlas, Point, Result, SharedString, Size, Styled, StyledImage,
    SvgAtlasRaster, SvgAtlasTile, SvgRenderer, TestAppContext, TransformationMatrix, canvas, img,
    px, size, white,
};
use std::{
    borrow::Cow,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

fn image_svg(width: u32, height: u32, mixed: bool) -> String {
    let image = if mixed {
        format!(r#"<image width="1" height="1" xlink:href="data:image/png;base64,{PNG}"/>"#)
    } else {
        String::new()
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
            width="{width}" height="{height}"><rect width="{width}" height="{height}"/>{image}</svg>"#
    )
}

struct CountingSvg(AtomicUsize);

impl AssetSource for CountingSvg {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let width = path.parse().unwrap();
        Ok(Some(Cow::Owned(
            image_svg(width, width / 2, false).into_bytes(),
        )))
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

#[gpui::test]
fn svg_atlas_hits_parse_once_at_truncating_sizes(cx: &mut TestAppContext) {
    let source = Arc::new(CountingSvg(AtomicUsize::new(0)));
    cx.update(|cx| cx.svg_renderer = SvgRenderer::new(source.clone()));
    let mut cx = cx.add_empty_window();
    cx.update(|window, _| window.set_scale_factor(1.));

    let mut parses = Vec::new();
    for (intrinsic_width, display_width, limit) in [(22, 26, 1024), (28, 31, 1024), (22, 600, 1024)]
    {
        source.0.store(0, Ordering::Relaxed);
        cx.update(|window, _| {
            window.sprite_atlas = Rc::new(LimitedAtlas {
                inner: HeadlessAtlas::default(),
                limit,
            });
        });
        let path = SharedString::from(intrinsic_width.to_string());
        let display = size(px(display_width as f32), px(display_width as f32 / 2.));
        for _ in 0..2 {
            let path = path.clone();
            cx.draw(Point::default(), display, |_, _| {
                canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        let bounds = Bounds::new(Point::default(), display);
                        window
                            .paint_svg(
                                bounds,
                                path.clone(),
                                None,
                                TransformationMatrix::unit(),
                                white(),
                                cx,
                            )
                            .unwrap();
                        let sprite = window.next_frame.scene.monochrome_sprites.last().unwrap();
                        assert_eq!(sprite.bounds.size.width.0, display.width.0);
                        assert_eq!(sprite.bounds.size.height.0, display.height.0.ceil());
                        assert!(sprite.tile.bounds.size.width.0 <= limit);
                    },
                )
            });
        }
        parses.push(source.0.load(Ordering::Relaxed));
    }
    assert_eq!(
        parses,
        [1, 1, 1],
        "parse counts for 22/26, 28/31, and capped 22/600"
    );
}

#[gpui::test]
fn svg_image_layout_keeps_the_requested_scale(cx: &mut TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    let mut cx = cx.add_empty_window();
    let mut mismatches = Vec::new();
    for mixed in [false, true] {
        let bytes = image_svg(24, 12, mixed);
        let parsed = renderer.parse_svg(bytes.as_bytes()).unwrap();
        for scale in [0.5, 1., 2.] {
            let images = [
                (
                    "render_single_frame",
                    renderer
                        .render_single_frame(bytes.as_bytes(), scale)
                        .unwrap(),
                ),
                (
                    "render_parsed",
                    renderer.render_parsed(&parsed, scale).unwrap(),
                ),
            ];
            for (route, image) in images {
                let expected = size(px(24. * scale), px(12. * scale));
                for auto in [true, false] {
                    cx.draw(Point::default(), size(px(100.), px(100.)), |_, _| {
                        let image = img(ImageSource::Render(image.clone()));
                        if auto {
                            image.object_fit(ObjectFit::Fill)
                        } else {
                            image.size(px(100.)).object_fit(ObjectFit::None)
                        }
                    });
                    cx.update(|window, _| {
                        let sprite = window.rendered_frame.scene.polychrome_sprites.last().unwrap();
                        let expected = Bounds::new(Point::default(), expected).scale(window.scale_factor());
                        if sprite.bounds != expected {
                            mismatches.push(format!(
                                "{route}, mixed={mixed}, scale={scale}, auto={auto}: {:?} vs {expected:?}",
                                sprite.bounds
                            ));
                        }
                    });
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[gpui::test]
fn svg_mixed_image_paints_in_a_device_limited_atlas(cx: &mut TestAppContext) {
    let svg = image_svg(600, 30, true);
    let image = cx.update(|cx| {
        cx.svg_renderer()
            .render_single_frame(svg.as_bytes(), 1.)
            .unwrap()
    });
    assert_eq!(image.size(0), size(DevicePixels(1200), DevicePixels(60)));
    let mut cx = cx.add_empty_window();
    cx.update(|window, _| {
        window.sprite_atlas = Rc::new(LimitedAtlas {
            inner: HeadlessAtlas::default(),
            limit: 1024,
        });
    });
    let display = size(px(100.), px(5.));
    cx.draw(Point::default(), display, |_, _| {
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let bounds = Bounds::new(Point::default(), display);
                window
                    .paint_image(bounds, bounds, Corners::default(), image, 0, false)
                    .unwrap();
                let sprite = window.next_frame.scene.polychrome_sprites.last().unwrap();
                assert_eq!(sprite.bounds, bounds.scale(window.scale_factor()));
                assert!(sprite.tile.bounds.size.width.0 <= 1024);
                assert!(sprite.tile.bounds.size.height.0 <= 1024);
            },
        )
    });
}

struct LimitedAtlas {
    inner: HeadlessAtlas,
    limit: i32,
}

impl PlatformAtlas for LimitedAtlas {
    fn max_texture_dimension(&self) -> DevicePixels {
        DevicePixels(self.limit)
    }

    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.inner.get_or_insert_with(key, &mut || {
            let raster = build()?;
            if let Some((size, _)) = &raster {
                anyhow::ensure!(
                    size.width.0 <= self.limit && size.height.0 <= self.limit,
                    "tile {}x{} exceeds the {}-pixel texture limit",
                    size.width.0,
                    size.height.0,
                    self.limit
                );
            }
            Ok(raster)
        })
    }

    fn get_or_insert_svg_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<SvgAtlasRaster<'a>>>,
    ) -> Result<Option<SvgAtlasTile>> {
        self.inner.get_or_insert_svg_with(key, build)
    }

    fn remove(&self, key: &AtlasKey) {
        self.inner.remove(key);
    }

    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.inner.remove_where(predicate);
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.inner.texture_bytes(texture_id)
    }

    fn take_glyphs_invalidated(&self) -> bool {
        self.inner.take_glyphs_invalidated()
    }
}
