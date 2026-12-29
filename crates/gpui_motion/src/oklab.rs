//! Oklab conversion, interpolation, and spring motion for sRGB colors.

use crate::{Spring, SpringConfig};
use gpui::{Hsla, Rgba};

/// An Oklab color with unassociated alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Oklab {
    /// Perceptual lightness. Black is zero and white is one.
    pub l: f32,
    /// The green-to-red opponent channel.
    pub a: f32,
    /// The blue-to-yellow opponent channel.
    pub b: f32,
    /// Unassociated alpha in the display range.
    pub alpha: f32,
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0. }
}

fn display_channel(value: f32) -> f32 {
    if value.is_nan() {
        0.
    } else {
        value.clamp(0., 1.)
    }
}

impl Oklab {
    fn sanitized(self) -> Self {
        Self {
            l: finite_or_zero(self.l),
            a: finite_or_zero(self.a),
            b: finite_or_zero(self.b),
            alpha: display_channel(self.alpha),
        }
    }
}

impl From<Rgba> for Oklab {
    fn from(color: Rgba) -> Self {
        let linear = |channel: f32| {
            let channel = f64::from(display_channel(channel));
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (linear(color.r), linear(color.g), linear(color.b));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        Self {
            l: (0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s) as f32,
            a: (1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s) as f32,
            b: (0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s) as f32,
            alpha: display_channel(color.a),
        }
    }
}

impl From<Oklab> for Rgba {
    /// Converts to sRGB, clipping out-of-gamut channels to the display range.
    fn from(color: Oklab) -> Self {
        let color = color.sanitized();
        let srgb = |channel: f64| {
            let channel = channel.clamp(0., 1.);
            if channel <= 0.0031308 {
                (12.92 * channel) as f32
            } else {
                (1.055 * channel.powf(1. / 2.4) - 0.055) as f32
            }
        };
        let (l, a, b) = (f64::from(color.l), f64::from(color.a), f64::from(color.b));
        let lx = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
        let mx = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
        let sx = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
        Self {
            r: srgb(4.0767416621 * lx - 3.3077115913 * mx + 0.2309699292 * sx),
            g: srgb(-1.2684380046 * lx + 2.6097574011 * mx - 0.3413193965 * sx),
            b: srgb(-0.0041960863 * lx - 0.7034186147 * mx + 1.7076147010 * sx),
            a: color.alpha,
        }
    }
}

impl From<Hsla> for Oklab {
    fn from(color: Hsla) -> Self {
        Self::from(Rgba::from(Hsla {
            h: finite_or_zero(color.h),
            s: display_channel(color.s),
            l: display_channel(color.l),
            a: display_channel(color.a),
        }))
    }
}

impl From<Oklab> for Hsla {
    fn from(color: Oklab) -> Self {
        Self::from(Rgba::from(color))
    }
}

/// Interpolates two sRGB colors in Oklab. A NaN amount acts like zero.
pub fn lerp_oklab(from: impl Into<Oklab>, to: impl Into<Oklab>, t: f32) -> Oklab {
    let t = if t.is_nan() { 0. } else { t.clamp(0., 1.) };
    let from = from.into().sanitized();
    let to = to.into().sanitized();
    let t = f64::from(t);
    let lerp = |a, b| (f64::from(a) * (1. - t) + f64::from(b) * t) as f32;
    Oklab {
        l: lerp(from.l, to.l),
        a: lerp(from.a, to.a),
        b: lerp(from.b, to.b),
        alpha: lerp(from.alpha, to.alpha),
    }
}

/// Four scalar springs operating on lightness, the opponent channels, and alpha.
#[derive(Clone, Debug)]
pub struct OklabSpring {
    channels: [Spring; 4],
}

impl OklabSpring {
    /// Starts at the supplied color, at rest.
    pub fn new(color: impl Into<Oklab>, config: SpringConfig) -> Self {
        let Oklab { l, a, b, alpha } = color.into().sanitized();
        Self {
            channels: [l, a, b, alpha].map(|value| Spring::new(value, config)),
        }
    }

    /// Retargets without interrupting any of the current channel velocities.
    pub fn set_target(&mut self, color: impl Into<Oklab>) {
        let Oklab { l, a, b, alpha } = color.into().sanitized();
        for (spring, target) in self.channels.iter_mut().zip([l, a, b, alpha]) {
            spring.set_target(target);
        }
    }

    /// Returns the current perceptual color. Alpha is limited to the display range.
    pub fn color(&self) -> Oklab {
        let [l, a, b, alpha] = self
            .channels
            .each_ref()
            .map(|spring| spring.state().position);
        Oklab {
            l,
            a,
            b,
            alpha: alpha.clamp(0., 1.),
        }
    }

    /// Advances by seconds, or instantly settles when reduced motion is enabled.
    pub fn step(&mut self, dt: f32, reduce_motion: bool) -> Oklab {
        for spring in &mut self.channels {
            spring.step_with_reduce_motion(dt, reduce_motion);
        }
        self.color()
    }

    /// Reports whether every channel has settled.
    pub fn is_settled(&self) -> bool {
        self.channels.iter().all(Spring::is_settled)
    }
}
