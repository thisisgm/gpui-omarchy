//! Semantic colors, control states, and WCAG contrast for opaque sRGB colors.

/// Background role shared by GUI and TUI surfaces.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Surface {
    Canvas,
    Elevated,
    Overlay,
    Input,
    Selection,
    Accent,
    Danger,
    Warning,
    Success,
    Subtle,
}

impl Surface {
    const ALL: [Self; 10] = [
        Self::Canvas,
        Self::Elevated,
        Self::Overlay,
        Self::Input,
        Self::Selection,
        Self::Accent,
        Self::Danger,
        Self::Warning,
        Self::Success,
        Self::Subtle,
    ];
}

/// Foreground role for text or control marks.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Ink {
    Primary,
    Secondary,
    Muted,
    Accent,
    OnAccent,
    Danger,
    Warning,
    Success,
    Disabled,
}

impl Ink {
    const ALL: [Self; 9] = [
        Self::Primary,
        Self::Secondary,
        Self::Muted,
        Self::Accent,
        Self::OnAccent,
        Self::Danger,
        Self::Warning,
        Self::Success,
        Self::Disabled,
    ];
}

/// Visual state used by a control's renderer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ControlState {
    Rest,
    Hover,
    Press,
    Focus,
    Active,
    Disabled,
}

/// Spacing preference shared by control layouts.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Density {
    Compact,
    Standard,
    Comfortable,
}

/// An opaque, eight-bit-per-channel sRGB color.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Rgb8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb8 {
    /// Reads the low 24 bits as `0xRRGGBB`.
    pub const fn from_hex(hex: u32) -> Self {
        let [_, r, g, b] = hex.to_be_bytes();
        Self { r, g, b }
    }

    /// Packs the color as `0xRRGGBB`.
    pub const fn to_hex(self) -> u32 {
        u32::from_be_bytes([0, self.r, self.g, self.b])
    }

    /// Returns WCAG relative luminance on a scale from zero to one.
    pub fn relative_luminance(self) -> f64 {
        fn linearize(channel: u8) -> f64 {
            let channel = f64::from(channel) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }

        0.2126 * linearize(self.r) + 0.7152 * linearize(self.g) + 0.0722 * linearize(self.b)
    }
}

/// Returns the symmetric WCAG contrast ratio, from 1:1 to 21:1.
pub fn contrast_ratio(a: Rgb8, b: Rgb8) -> f64 {
    let (a, b) = (a.relative_luminance(), b.relative_luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

const AA_TEXT: f64 = 4.5;
const AA_LARGE_OR_UI: f64 = 3.0;

/// Checks WCAG AA contrast for normal text without rounding the ratio.
pub fn meets_aa_text(a: Rgb8, b: Rgb8) -> bool {
    contrast_ratio(a, b) >= AA_TEXT
}

/// Checks WCAG AA contrast for large text or a non-text control mark.
pub fn meets_aa_large_or_ui(a: Rgb8, b: Rgb8) -> bool {
    contrast_ratio(a, b) >= AA_LARGE_OR_UI
}

/// The result of checking one foreground role against a surface role.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContrastCheck {
    pub surface: Surface,
    pub ink: Ink,
    pub ratio: f64,
    pub minimum: f64,
}

impl ContrastCheck {
    /// Reports whether the unrounded ratio meets the requested minimum.
    pub fn passes(self) -> bool {
        self.ratio >= self.minimum
    }
}

/// Complete mapping from semantic roles to palette colors.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemanticPalette {
    surfaces: [Rgb8; Surface::ALL.len()],
    inks: [Rgb8; Ink::ALL.len()],
}

impl SemanticPalette {
    /// Resolves each role once, in declaration order.
    pub fn new(surface: impl FnMut(Surface) -> Rgb8, ink: impl FnMut(Ink) -> Rgb8) -> Self {
        Self {
            surfaces: Surface::ALL.map(surface),
            inks: Ink::ALL.map(ink),
        }
    }

    /// Looks up the color for a background role.
    pub fn surface(&self, role: Surface) -> Rgb8 {
        self.surfaces[role as usize]
    }

    /// Looks up the color for a foreground role.
    pub fn ink(&self, role: Ink) -> Rgb8 {
        self.inks[role as usize]
    }

    /// Checks common text pairs at 4.5:1 and input/selection accent marks at 3:1.
    ///
    /// Disabled ink is exempt. Renderers can check any additional pairs with
    /// [`contrast_ratio`].
    pub fn audit_pairs(&self) -> impl Iterator<Item = ContrastCheck> + '_ {
        use Ink::{Accent, Danger, Muted, OnAccent, Primary, Secondary, Success, Warning};
        use Surface::{Canvas, Elevated, Input, Overlay, Selection, Subtle};

        [
            (Canvas, Primary, AA_TEXT),
            (Canvas, Secondary, AA_TEXT),
            (Canvas, Muted, AA_TEXT),
            (Canvas, Accent, AA_TEXT),
            (Canvas, Danger, AA_TEXT),
            (Canvas, Warning, AA_TEXT),
            (Canvas, Success, AA_TEXT),
            (Elevated, Primary, AA_TEXT),
            (Overlay, Primary, AA_TEXT),
            (Input, Primary, AA_TEXT),
            (Selection, Primary, AA_TEXT),
            (Subtle, Primary, AA_TEXT),
            (Surface::Accent, OnAccent, AA_TEXT),
            (Surface::Danger, Primary, AA_TEXT),
            (Surface::Warning, Primary, AA_TEXT),
            (Surface::Success, Primary, AA_TEXT),
            (Input, Accent, AA_LARGE_OR_UI),
            (Selection, Accent, AA_LARGE_OR_UI),
        ]
        .into_iter()
        .map(|(surface, ink, minimum)| ContrastCheck {
            surface,
            ink,
            ratio: contrast_ratio(self.surface(surface), self.ink(ink)),
            minimum,
        })
    }
}
