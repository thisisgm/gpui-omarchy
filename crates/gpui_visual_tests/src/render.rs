use std::{borrow::Cow, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{
    AnyView, AnyWindowHandle, AppContext as _, AssetSource, Context, Entity, FontFallbacks,
    FrameCacheStats, IntoElement, ParentElement as _, Pixels, PlatformHeadlessRenderer,
    PlatformTextSystem, Point, Render, SharedString, StyleRefinement, Styled as _, TestAppContext,
    TextRenderingMode, Window, WindowHandle, div, px, size,
};
use gpui_renderer_wgpu::CosmicTextSystem;
use image::RgbaImage;

use crate::scene::{FrameContext, FrameName, Palette, SceneSpec, Variant};

const PLEX_REGULAR: &[u8] =
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
const LILEX_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");

/// The only fonts scenes use.
const FONTS: &[&[u8]] = &[
    PLEX_REGULAR,
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Italic.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBoldItalic.ttf"),
    LILEX_REGULAR,
    include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-Italic.ttf"),
    include_bytes!("../../../assets/fonts/lilex/Lilex-BoldItalic.ttf"),
    include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf"),
    include_bytes!("../fonts/noto/NotoSansHebrew-Regular.ttf"),
];

/// The fallback families, in order, of all text in scenes: the bundled font for Hebrew, which
/// IBM Plex Sans and Lilex lack.
pub const FALLBACK_FONTS: [&str; 1] = ["Noto Sans Hebrew"];

/// The platform's text system with only the bundled fonts, so that machines with different fonts
/// render alike.
pub fn text_system() -> Result<Arc<dyn PlatformTextSystem>> {
    let text_system = CosmicTextSystem::new_without_system_fonts(UI_FONT);
    text_system.add_fonts(FONTS.iter().map(|font| Cow::Borrowed(*font)).collect())?;
    Ok(Arc::new(text_system))
}

/// [`FALLBACK_FONTS`] as a fallback list, preceded by `families`.
pub fn fallback_fonts(families: &[&str]) -> FontFallbacks {
    FontFallbacks::from_fonts(
        families
            .iter()
            .chain(&FALLBACK_FONTS)
            .map(|family| family.to_string())
            .collect(),
    )
}

/// The font family of text a scene doesn't give a family.
pub(crate) const UI_FONT: &str = "IBM Plex Sans";
/// The monospace font family scenes use.
pub(crate) const MONO_FONT: &str = "Lilex";

/// The fonts of text inside SVGs, which GPUI loads through the app's assets.
struct SvgFonts;

impl AssetSource for SvgFonts {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf" => Some(Cow::Borrowed(PLEX_REGULAR)),
            "fonts/lilex/Lilex-Regular.ttf" => Some(Cow::Borrowed(LILEX_REGULAR)),
            _ => None,
        })
    }

    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// One captured frame of a scene.
pub struct RenderedImage {
    /// The frame this image shows.
    pub frame: FrameName,
    /// The file name, without extension, to save the image as.
    pub file_stem: String,
    /// The rendered pixels.
    pub image: RgbaImage,
}

/// What the window drew for one frame of a scene, read from the window rather than from pixels.
/// It needs no graphics driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSummary {
    /// The frame this describes.
    pub frame: FrameName,
    /// How many primitives of each kind the scene holds.
    pub primitives: PrimitiveCounts,
    /// How many hitboxes the frame registered.
    pub hitboxes: usize,
    /// How many nodes the accessibility tree holds.
    pub accessibility_nodes: usize,
    /// How many cached views the frame reused and painted anew.
    pub cache: FrameCacheStats,
}

/// How many primitives of each kind a scene holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs, reason = "named after the primitives they count")]
pub struct PrimitiveCounts {
    pub shadows: usize,
    pub quads: usize,
    pub paths: usize,
    pub underlines: usize,
    pub monochrome_sprites: usize,
    pub subpixel_sprites: usize,
    pub polychrome_sprites: usize,
}

/// Whether the scene's root view is drawn as a cached view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCaching {
    /// The root view paints anew every frame.
    Uncached,
    /// The root view is cached, and each captured frame reuses the paint of the frame before.
    Cached,
}

/// How [`SceneRenderer::render_with`] places a scene in its window.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Where the scene's top left corner is, in logical pixels. The window grows by as much.
    pub offset: Point<Pixels>,
    /// Whether the scene is drawn as a cached view.
    pub caching: ViewCaching,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            offset: Point::default(),
            caching: ViewCaching::Uncached,
        }
    }
}

/// Renders scenes with the platform's text system and headless renderer.
pub struct SceneRenderer {
    cx: TestAppContext,
    draws_pixels: bool,
}

impl Drop for SceneRenderer {
    fn drop(&mut self) {
        self.cx.shutdown();
    }
}

impl SceneRenderer {
    /// Creates a renderer on the backend `GPUI_HEADLESS_BACKEND` names. With `noop`, scenes are
    /// laid out and painted but not rasterized, so only [`Self::summarize`] works.
    pub fn new() -> Result<Self> {
        Self::with_renderer_factory(gpui_platform::current_headless_renderer)
    }

    fn with_renderer_factory(
        factory: impl Fn() -> Result<Option<Box<dyn PlatformHeadlessRenderer>>> + 'static,
    ) -> Result<Self> {
        let draws_pixels = factory()?.is_some();
        let cx = TestAppContext::builder()
            .with_text_system(text_system()?)
            .with_assets(Arc::new(SvgFonts))
            .with_renderer_factory(move || {
                Ok(factory()?.map(|renderer| {
                    Box::new(gpui_platform::ReadbackRenderer(renderer))
                        as Box<dyn PlatformHeadlessRenderer>
                }))
            })
            .build();
        Ok(Self { cx, draws_pixels })
    }

    /// Whether this renderer rasterizes, which it doesn't on the `noop` backend.
    pub fn draws_pixels(&self) -> bool {
        self.draws_pixels
    }

    /// Renders every frame of `scene` in `variant`.
    pub fn render(&mut self, scene: &SceneSpec, variant: Variant) -> Result<Vec<RenderedImage>> {
        self.render_with(scene, variant, RenderOptions::default())
    }

    /// Renders every frame of `scene` in `variant`, placed in its window as `options` say.
    pub fn render_with(
        &mut self,
        scene: &SceneSpec,
        variant: Variant,
        options: RenderOptions,
    ) -> Result<Vec<RenderedImage>> {
        self.for_each_frame(scene, variant, options, |cx, window, frame| {
            Ok(RenderedImage {
                frame: frame.name,
                file_stem: variant.file_stem(scene, frame),
                image: crate::compare::screenshot_rgba(
                    cx.update_window(window, |_, window, _| window.render_to_image())??,
                )?,
            })
        })
    }

    /// Draws every frame of `scene` in `variant` and describes what the window drew, on any
    /// backend.
    pub fn summarize(
        &mut self,
        scene: &SceneSpec,
        variant: Variant,
        options: RenderOptions,
    ) -> Result<Vec<FrameSummary>> {
        self.for_each_frame(scene, variant, options, |cx, window, frame| {
            let mut summary = cx.update_window(window, |_, window, _| {
                let scene = window.rendered_scene();
                FrameSummary {
                    frame: frame.name,
                    primitives: PrimitiveCounts {
                        shadows: scene.shadows.len(),
                        quads: scene.quads.len(),
                        paths: scene.paths.len(),
                        underlines: scene.underlines.len(),
                        monochrome_sprites: scene.monochrome_sprites.len(),
                        subpixel_sprites: scene.subpixel_sprites.len(),
                        polychrome_sprites: scene.polychrome_sprites.len(),
                    },
                    hitboxes: window.rendered_hitboxes().len(),
                    accessibility_nodes: 0,
                    cache: window.frame_cache_stats(),
                }
            })?;
            // Asked for last, since views aren't reused while a tree is built.
            cx.update_window(window, |_, window, _| window.set_a11y_inspected(true))?;
            redraw(cx, window)?;
            summary.accessibility_nodes = cx.update_window(window, |_, window, _| {
                window
                    .last_a11y_update()
                    .map_or(0, |update| update.tree.nodes.len())
            })?;
            cx.update_window(window, |_, window, _| window.set_a11y_inspected(false))?;
            Ok(summary)
        })
    }

    /// Renders each of `scenes` in turn in one window, replacing the previous scene's view, and
    /// returns the first frame of each. The window is as large as the largest scene.
    pub fn render_in_sequence(
        &mut self,
        scenes: &[&SceneSpec],
        variant: Variant,
    ) -> Result<Vec<RgbaImage>> {
        let palette = variant.backdrop.palette();
        let window_size = scenes.iter().fold(size(px(1.), px(1.)), |max, scene| {
            size(
                max.width.max(scene.size.width),
                max.height.max(scene.size.height),
            )
        });
        let first = scenes.first().context("no scenes to render")?;
        let window = self.cx.open_headless_window(window_size, |window, cx| {
            let view = first.build(&palette, window, cx);
            cx.new(|_| Host {
                view,
                palette,
                offset: Point::default(),
                caching: ViewCaching::Uncached,
            })
        })?;
        self.draw_and_close(window, |cx, window, host| {
            cx.platform()
                .window(window)
                .expect("open simulated window")
                .simulate_scale_factor_change(variant.scale.0);

            let mut images = Vec::with_capacity(scenes.len());
            for (index, scene) in scenes.iter().enumerate() {
                if index > 0 {
                    cx.update_window(window, |_, window, cx| {
                        let view = scene.build(&palette, window, cx);
                        host.update(cx, |host, cx| {
                            host.view = view;
                            cx.notify();
                        });
                    })?;
                }
                settle(cx, window)?;
                images.push(crate::compare::screenshot_rgba(
                    cx.update_window(window, |_, window, _| window.render_to_image())??,
                )?);
            }
            Ok(images)
        })
    }

    /// How many windows are open. Every method closes the window it opens, even if it fails.
    pub fn open_windows(&mut self) -> usize {
        self.cx.update(|cx| cx.windows().len())
    }

    /// Opens a window on `scene` and calls `capture` with each frame drawn.
    fn for_each_frame<T>(
        &mut self,
        scene: &SceneSpec,
        variant: Variant,
        RenderOptions { offset, caching }: RenderOptions,
        mut capture: impl FnMut(&mut TestAppContext, AnyWindowHandle, &crate::scene::Frame) -> Result<T>,
    ) -> Result<Vec<T>> {
        let palette = variant.backdrop.palette();
        let window_size = size(scene.size.width + offset.x, scene.size.height + offset.y);
        let window = self.cx.open_headless_window(window_size, |window, cx| {
            let view = scene.build(&palette, window, cx);
            cx.new(|_| Host {
                view,
                palette,
                offset,
                caching,
            })
        })?;
        self.draw_and_close(window, |cx, window, host| {
            let view = cx.read_entity(&host, |host, _| host.view.clone());
            cx.platform()
                .window(window)
                .expect("open simulated window")
                .simulate_scale_factor_change(variant.scale.0);
            settle(cx, window)?;

            let mut captures = Vec::with_capacity(scene.frames.len());
            for frame in &scene.frames {
                (frame.prepare)(&mut FrameContext::new(cx, window, view.clone(), offset))
                    .with_context(|| format!("preparing frame {} of {}", frame.name, scene.name))?;
                redraw(cx, window)?;
                if caching == ViewCaching::Cached {
                    // Only the root draws again, so the scene's view reuses its last paint.
                    cx.update(|cx| host.update(cx, |_, cx| cx.notify()));
                    cx.update_window(window, |_, window, cx| window.draw(cx))?;
                }
                captures.push(capture(cx, window, frame)?);
            }
            Ok(captures)
        })
    }

    /// Calls `draw` with `window` and its root view, and closes the window even if that fails.
    fn draw_and_close<T>(
        &mut self,
        window: WindowHandle<Host>,
        draw: impl FnOnce(&mut TestAppContext, AnyWindowHandle, Entity<Host>) -> Result<T>,
    ) -> Result<T> {
        let drawn = window
            .entity(&self.cx)
            .context("the scene's window has no root view")
            .and_then(|host| draw(&mut self.cx, window.into(), host));
        let closed = self.close(window.into());
        let drawn = drawn?;
        closed?;
        Ok(drawn)
    }

    fn close(&mut self, window: AnyWindowHandle) -> Result<()> {
        self.cx.update_window(window, |_, window, cx| {
            // A scene may have chosen another mode for the whole app.
            cx.set_text_rendering_mode(TextRenderingMode::PlatformDefault);
            window.remove_window();
        })?;
        self.cx.run_until_parked_with_frame();
        Ok(())
    }
}

/// Draws until loading images and other tasks the first draw started have finished.
fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) -> Result<()> {
    redraw(cx, window)?;
    redraw(cx, window)
}

/// Refreshes the whole window and delivers its display tick before capture.
fn redraw(cx: &mut TestAppContext, window: AnyWindowHandle) -> Result<()> {
    cx.update_window(window, |_, window, _| window.refresh())?;
    cx.run_until_parked_with_frame();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use gpui::{BgraImage, DevicePixels, Empty, HeadlessAtlas, PlatformAtlas, Scene, Size};

    use super::*;
    use crate::{Backdrop, Frame, ScaleFactor};

    const VARIANT: Variant = Variant {
        scale: ScaleFactor(1.0),
        backdrop: Backdrop::Light,
    };

    fn static_scene() -> SceneSpec {
        SceneSpec::new(
            "static",
            "An empty scene",
            size(px(32.), px(24.)),
            |_, _, cx| cx.new(|_| Empty).into(),
        )
    }

    #[test]
    fn scene_renderer_awaits_shutdown_on_drop_and_error() {
        let mut completions = Vec::new();
        for fail in [false, true] {
            let completed = Rc::new(Cell::new(0));
            let render = || -> Result<()> {
                let mut renderer = SceneRenderer::with_renderer_factory(|| Ok(None))?;
                renderer.cx.update(|cx| {
                    let completed = completed.clone();
                    cx.on_app_quit(move |cx| {
                        let timer = cx.background_executor().timer(Duration::from_millis(1));
                        let completed = completed.clone();
                        async move {
                            timer.await;
                            completed.set(completed.get() + 1);
                        }
                    })
                    .detach();
                });
                drop(renderer.cx.clone());
                assert_eq!(completed.get(), 0);
                let mut scene = static_scene();
                if fail {
                    scene =
                        scene.with_frames(vec![Frame::new("bad", |_| anyhow::bail!("bad frame"))]);
                }
                renderer.summarize(&scene, VARIANT, RenderOptions::default())?;
                Ok(())
            };
            let result = render();
            if fail {
                let error = result.unwrap_err();
                assert_eq!(
                    format!("{error:#}"),
                    "preparing frame bad of static: bad frame"
                );
            } else {
                result.unwrap();
            }
            completions.push(completed.get());
        }
        assert_eq!(completions, [1, 1], "success and error");
    }

    #[derive(Default)]
    struct Submissions {
        presents: Cell<usize>,
        readbacks: Cell<usize>,
    }

    struct CountingRenderer {
        submissions: Rc<Submissions>,
        atlas: Rc<HeadlessAtlas>,
    }

    impl PlatformHeadlessRenderer for CountingRenderer {
        fn render_scene_to_image(
            &mut self,
            _: &Scene,
            size: Size<DevicePixels>,
        ) -> Result<BgraImage> {
            self.submissions
                .readbacks
                .set(self.submissions.readbacks.get() + 1);
            BgraImage::from_bgra(
                size.width.into(),
                size.height.into(),
                vec![0; usize::from(size.width) * usize::from(size.height) * 4],
            )
        }

        fn render_scene(&mut self, _: &Scene, _: Size<DevicePixels>) -> Result<()> {
            self.submissions
                .presents
                .set(self.submissions.presents.get() + 1);
            Ok(())
        }

        fn sprite_atlas(&self) -> Rc<dyn PlatformAtlas> {
            self.atlas.clone()
        }
    }

    #[test]
    fn static_capture_only_submits_the_readback() -> Result<()> {
        let submissions = Rc::new(Submissions::default());
        let mut renderer = SceneRenderer::with_renderer_factory({
            let submissions = submissions.clone();
            move || {
                Ok(Some(Box::new(CountingRenderer {
                    submissions: submissions.clone(),
                    atlas: Rc::new(HeadlessAtlas::default()),
                })))
            }
        })?;
        assert_eq!(renderer.render(&static_scene(), VARIANT)?.len(), 1);
        assert_eq!(
            (submissions.presents.get(), submissions.readbacks.get()),
            (0, 1)
        );
        Ok(())
    }
}

/// The root view of a scene's window: the scene's view on the backdrop, in the UI font.
struct Host {
    view: AnyView,
    palette: Palette,
    offset: Point<Pixels>,
    caching: ViewCaching,
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let view = match self.caching {
            ViewCaching::Uncached => self.view.clone().into_any_element(),
            ViewCaching::Cached => self
                .view
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
        };
        let mut root = div();
        root.text_style().font_fallbacks = Some(fallback_fonts(&[]));
        // A mirrored window reflects this padding too, so it goes on the side that ends up left.
        let root = if window.layout_mirrored() {
            root.pr(self.offset.x)
        } else {
            root.pl(self.offset.x)
        };
        root.size_full()
            .pt(self.offset.y)
            .bg(self.palette.background)
            .text_color(self.palette.text)
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(view)
    }
}
