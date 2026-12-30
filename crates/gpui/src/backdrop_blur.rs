use crate::{Bounds, ContentMask, Corners, DrawOrder, Primitive, ScaledPixels};

/// Blurs what the scene drew before it, like CSS `backdrop-filter: blur()`.
///
/// Everything painted earlier within the bounds and the [reach](BackdropBlurKernel::reach) of the
/// blur around them is blurred, and everything painted later stays sharp on top.
#[derive(Debug, Copy, Clone)]
#[repr(C)]
pub struct BackdropBlur {
    /// The blur's position among the scene's other primitives.
    pub order: DrawOrder,
    /// The standard deviation of the blur, in device pixels.
    pub radius: ScaledPixels,
    /// Where the blurred content shows, before clipping.
    pub bounds: Bounds<ScaledPixels>,
    /// The rounding of the bounds.
    pub corner_radii: Corners<ScaledPixels>,
    /// The clip applied to the blurred content. It doesn't limit what is blurred.
    pub content_mask: ContentMask<ScaledPixels>,
    /// How much of the sharp content the blurred content replaces, from 0 to 1.
    pub opacity: f32,
    /// Aligns the struct to 8 bytes.
    pub pad: u32,
}

impl BackdropBlur {
    /// The largest supported radius, in device pixels.
    pub const MAX_RADIUS: ScaledPixels = ScaledPixels(256.);

    /// Whether a blur of `radius` device pixels can be drawn. Others are never put in a scene.
    pub fn supports_radius(radius: ScaledPixels) -> bool {
        radius.0 > 0. && radius <= Self::MAX_RADIUS
    }

    /// How the blur is computed.
    pub fn kernel(&self) -> BackdropBlurKernel {
        BackdropBlurKernel::new(self.radius)
    }
}

impl From<BackdropBlur> for Primitive {
    fn from(blur: BackdropBlur) -> Self {
        Primitive::BackdropBlur(blur)
    }
}

/// The dual filter that approximates a Gaussian blur: the content is halved in size `levels`
/// times with a 13-tap filter, then doubled as often with a 9-tap tent.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct BackdropBlurKernel {
    /// How often the content is halved, from 1 to [`Self::MAX_LEVELS`].
    pub levels: u32,
    /// The distance between neighboring taps, in texels of the texture they read.
    pub tap_offset: f32,
    /// How much of the filtered content to mix into the sharp content. This is less than 1 only
    /// for a radius below the smallest that the filter has.
    pub strength: f32,
}

impl BackdropBlurKernel {
    /// The most often that content is halved.
    pub const MAX_LEVELS: u32 = 8;

    /// The variance that a single level adds with [`Self::MIN_TAP_OFFSET`], in its own texels.
    const MIN_LEVEL_VARIANCE: f32 = Self::level_variance(Self::MIN_TAP_OFFSET);

    /// Taps that are closer than this read the same texels again.
    const MIN_TAP_OFFSET: f32 = 0.5;

    /// The variance of both filters of one level together: 1.5 and 2 squared offsets for their
    /// taps, and 1 for the bilinear samples that these take.
    const fn level_variance(tap_offset: f32) -> f32 {
        3.5 * tap_offset * tap_offset + 1.
    }

    /// The variance of `levels` levels, if each of them added 1. The texels of a level are twice
    /// as large as those of the one before it.
    fn total_texel_area(levels: u32) -> f32 {
        ((1_u32 << (2 * levels)) - 1) as f32 / 3.
    }

    fn new(radius: ScaledPixels) -> Self {
        let radius = radius.0.clamp(0., BackdropBlur::MAX_RADIUS.0);
        let variance = radius * radius;
        let fits =
            |levels: &u32| variance / Self::total_texel_area(*levels) >= Self::MIN_LEVEL_VARIANCE;
        let levels = (2..=Self::MAX_LEVELS).take_while(fits).last().unwrap_or(1);
        let level_variance = variance / Self::total_texel_area(levels);
        Self {
            levels,
            tap_offset: ((level_variance - 1.).max(0.) / 3.5)
                .sqrt()
                .max(Self::MIN_TAP_OFFSET),
            strength: (level_variance / Self::MIN_LEVEL_VARIANCE).min(1.),
        }
    }

    /// How far away content can be and still change a blurred pixel, in device pixels.
    ///
    /// The filters of a level read up to 2 and 1 taps away, the second one in texels of twice the
    /// size, and a bilinear sample reads the texels around it.
    pub fn reach(&self) -> f32 {
        let texels = ((1_u32 << self.levels) - 1) as f32;
        (texels * (4. * self.tap_offset + 3.)).ceil()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, BoxShadow, Context, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, point, px, rgba, size,
    };

    struct Panel {
        opacity: f32,
        radius: f32,
    }

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(rgba(0x202020ff)).child(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(20.))
                    .w(px(40.))
                    .h(px(30.))
                    .rounded(px(5.))
                    .opacity(self.opacity)
                    .backdrop_blur(px(self.radius))
                    .shadow(vec![BoxShadow::new(
                        px(0.),
                        px(2.),
                        rgba(0x000000ff).into(),
                    )])
                    .bg(rgba(0xffffff40)),
            )
        }
    }

    #[gpui::test]
    fn an_element_blurs_what_is_behind_its_shadow_and_background(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Panel {
            opacity: 0.5,
            radius: 8.,
        });
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(2.);
        cx.update_window(handle.into(), |_, window, cx| {
            window.draw(cx);
            let scene = &window.rendered_frame.scene;
            let [blur] = scene.backdrop_blurs[..] else {
                panic!("{:?}", scene.backdrop_blurs);
            };
            let scaled = |x: f32, y: f32| (ScaledPixels(x), ScaledPixels(y));
            let (x, y) = scaled(20., 40.);
            let (width, height) = scaled(80., 60.);
            assert_eq!(blur.bounds, Bounds::new(point(x, y), size(width, height)));
            assert_eq!(blur.corner_radii, Corners::all(ScaledPixels(10.)));
            assert_eq!((blur.radius.0, blur.opacity), (16., 0.5));

            let window_background = scene.quads[0].order;
            let own = [scene.shadows[0].order, scene.quads[1].order];
            assert!(window_background <= blur.order, "{window_background}");
            assert!(own.iter().all(|order| *order > blur.order), "{own:?}");
        })
        .unwrap();
    }

    #[gpui::test]
    fn an_element_without_a_visible_blur_puts_none_in_the_scene(cx: &mut TestAppContext) {
        for (opacity, radius) in [(1., 0.), (1., -3.), (1., f32::INFINITY), (0., 8.)] {
            let handle = cx.add_window(|_, _| Panel { opacity, radius });
            cx.update_window(handle.into(), |_, window, cx| {
                window.draw(cx);
                let blurs = &window.rendered_frame.scene.backdrop_blurs;
                assert!(blurs.is_empty(), "{blurs:?}");
            })
            .unwrap();
        }
    }

    #[gpui::test]
    fn a_radius_above_the_largest_is_drawn_as_the_largest(cx: &mut TestAppContext) {
        let handle = cx.add_window(|_, _| Panel {
            opacity: 1.,
            radius: 300.,
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.draw(cx);
            let blurs = &window.rendered_frame.scene.backdrop_blurs;
            let radii = blurs.iter().map(|blur| blur.radius).collect::<Vec<_>>();
            assert_eq!(radii, [BackdropBlur::MAX_RADIUS]);
        })
        .unwrap();
    }

    #[test]
    fn the_kernel_has_the_variance_of_the_radius() {
        for step in 1..=2560 {
            let radius = step as f32 / 10.;
            let kernel = BackdropBlurKernel::new(ScaledPixels(radius));
            let variance = kernel.strength
                * BackdropBlurKernel::total_texel_area(kernel.levels)
                * BackdropBlurKernel::level_variance(kernel.tap_offset);
            let error = variance.sqrt() / radius - 1.;
            assert!(error.abs() < 1e-3, "radius {radius}: {kernel:?}");
            assert!((1..=BackdropBlurKernel::MAX_LEVELS).contains(&kernel.levels));
            // Taps that are further apart leave gaps between the texels they read.
            assert!((0.5..1.6).contains(&kernel.tap_offset), "{kernel:?}");
            assert!(kernel.strength > 0. && kernel.strength <= 1.);
            assert!(kernel.reach() >= 3. * radius, "radius {radius}: {kernel:?}");
        }
    }

    #[test]
    fn only_a_positive_finite_radius_up_to_the_largest_is_supported() {
        for (radius, supported) in [
            (0.01, true),
            (256., true),
            (0., false),
            (-1., false),
            (256.1, false),
            (f32::INFINITY, false),
            (f32::NAN, false),
        ] {
            let radius = ScaledPixels(radius);
            assert_eq!(
                BackdropBlur::supports_radius(radius),
                supported,
                "{radius:?}"
            );
        }
    }
}
