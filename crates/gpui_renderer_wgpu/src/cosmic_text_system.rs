use anyhow::{Context as _, Ok, Result};
use cosmic_text::{
    Attrs, AttrsList, Ellipsize, Family, Font as CosmicTextFont,
    FontFeatures as CosmicFontFeatures, FontSystem, LayoutLine, ShapeBuffer, ShapeLine, Stretch,
    Style, Weight, fallback::FontFallbackIter,
};
use gpui::{
    Bounds, ColorBitmapSupport, ColorGlyphSupport, ColrSupport, DevicePixels, FallbackFontClass,
    Font, FontFaceInfo, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun, GlyphId,
    IsZero as _, LineLayout, MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem,
    RenderGlyphParams, SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, ShapedGlyph, ShapedRun,
    SharedString, Size, TextEpochConfig, TextEpochToken, TextRenderingMode, point, size,
};

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use crate::fontconfig_on_demand::OnDemandFonts;
use gpui_util::collections::FxHashMap;
use itertools::Itertools;
use parking_lot::RwLock;
use skrifa::raw::{FontRef, TableProvider as _, tables::cmap::PlatformId};
use smallvec::SmallVec;
use std::{
    borrow::Cow,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use swash::{
    scale::{Render, ScaleContext, Source, StrikeWith},
    zeno::{Format, Vector},
};
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation;

// Subtracting glyph advances in cosmic-text RTL layout can leave a residual of about 1e-5 px.
const RTL_ORIGIN_SNAP_EPSILON: f32 = 1e-4;

/// The second field is whether the desktop prefers grayscale antialiasing. Text epochs made from
/// this system share it, since the desktop's choice reaches the platform's text system, not theirs.
pub struct CosmicTextSystem(RwLock<CosmicTextSystemState>, Arc<AtomicBool>);

/// The desktop's preferred antialiasing, which [`TextRenderingMode::PlatformDefault`] resolves to.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SystemTextRenderingMode {
    /// Subpixel antialiasing for a horizontal RGB panel.
    #[default]
    Subpixel,
    /// Grayscale antialiasing.
    Grayscale,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontKey {
    family: SharedString,
    features: FontFeatures,
    fallbacks: Option<FontFallbacks>,
}

impl FontKey {
    fn new(family: SharedString, features: FontFeatures, fallbacks: Option<FontFallbacks>) -> Self {
        Self {
            family,
            features,
            fallbacks,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LoadedFontKey {
    database_id: cosmic_text::fontdb::ID,
    font: FontKey,
    weight: u16,
    requested_weight: u16,
}

struct CosmicTextSystemState {
    generation: usize,
    custom_fonts: Vec<Arc<Cow<'static, [u8]>>>,
    preferred_fallbacks: FxHashMap<(FontId, char), SharedString>,
    font_system: FontSystem,
    scratch: ShapeBuffer,
    shape_line: Option<ShapeLine>,
    layout_lines: Vec<LayoutLine>,
    swash_scale_context: ScaleContext,
    pending_glyph_images: FxHashMap<RenderGlyphParams, swash::scale::image::Image>,
    /// Contains all already loaded fonts, including all faces. Indexed by `FontId`.
    loaded_fonts: Vec<LoadedFont>,
    loaded_font_ids_by_key: FxHashMap<LoadedFontKey, FontId>,
    font_ids_by_cosmic_id: FxHashMap<(cosmic_text::fontdb::ID, u16), FontId>,
    /// Caches the `FontId`s associated with a specific family to avoid iterating the font database
    /// for every font face in a family.
    font_ids_by_family_cache: FxHashMap<FontKey, SmallVec<[FontId; 4]>>,
    system_font_fallback: String,
    missing_glyph_sink: Option<Arc<dyn MissingGlyphSink>>,
    /// Set when installed fonts are read on first use instead of all at startup.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    on_demand: Option<OnDemandFonts>,
}

struct LoadedFont {
    font: Arc<CosmicTextFont>,
    features: CosmicFontFeatures,
    face_info: FontFaceInfo,
    charmap: Option<Charmap>,
    primary_family_name: Option<SharedString>,
    stretch: Stretch,
    style: Style,
    weight: Weight,
    requested_weight: Weight,
    weight_axis: Option<WeightAxis>,
    coords: Vec<swash::NormalizedCoord>,
    /// All faces of each requested fallback family, in matching order.
    user_fallback_chain: Arc<[(FontId, SharedString)]>,
}

struct LoadedFontData(Arc<CosmicTextFont>);

impl AsRef<[u8]> for LoadedFontData {
    fn as_ref(&self) -> &[u8] {
        self.0.data()
    }
}

/// The normalized variation coordinates that draw `font` at `weight`.
fn coords_of(
    font: &CosmicTextFont,
    weight: cosmic_text::Weight,
    weight_axis: Option<WeightAxis>,
) -> Vec<swash::NormalizedCoord> {
    if weight_axis.is_none() {
        return Vec::new();
    }
    font.as_swash()
        .variations()
        .normalized_coords([(WGHT, weight.0 as f32)])
        .collect()
}

/// The weight axis of a variable font.
const WGHT: swash::Tag = swash::Tag::from_be_bytes(*b"wght");

/// The range of a variable face's weight axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WeightAxis {
    min: u16,
    max: u16,
}

impl WeightAxis {
    /// Reads `font`'s weight axis. A font whose axis is out of order is
    /// treated as having none, since font files are untrusted.
    fn of(font: swash::FontRef<'_>) -> Option<Self> {
        let axis = font.variations().find(|axis| axis.tag() == WGHT)?;
        let min = axis.min_value().round();
        let max = axis.max_value().round();
        if min > max {
            return None;
        }
        Some(Self {
            min: min as u16,
            max: max as u16,
        })
    }

    /// The weight on this axis closest to `weight`.
    fn clamp(self, weight: cosmic_text::Weight) -> cosmic_text::Weight {
        let Self { min, max } = self;
        cosmic_text::Weight(weight.0.clamp(min, max))
    }
}

/// The weight the caller asked for, as cosmic-text stores weights, within the
/// 1 to 1000 OpenType allows, so a weight from outside that range can't load
/// a font of its own.
fn cosmic_weight(weight: gpui::FontWeight) -> cosmic_text::Weight {
    cosmic_text::Weight(weight.0.round().clamp(1., 1000.) as u16)
}

struct FontMatchProperties {
    primary_family_name: SharedString,
    stretch: Stretch,
    style: Style,
    weight: Weight,
    fallback_weight: Weight,
    features: CosmicFontFeatures,
    fallback_chain: Arc<[(FontId, SharedString)]>,
}

impl FontMatchProperties {
    fn attributes<'a>(&'a self, font_id: FontId, family_name: &'a str) -> Attrs<'a> {
        Attrs::new()
            .metadata(font_id.0)
            .family(Family::Name(family_name))
            .stretch(self.stretch)
            .style(self.style)
            .weight(self.weight)
            .font_features(self.features.clone())
    }
}

impl CosmicTextSystem {
    /// Returns the selected face's weight and style, which may differ from the request.
    pub fn font_weight_and_style(
        &self,
        font_id: FontId,
    ) -> Result<(gpui::FontWeight, gpui::FontStyle)> {
        let state = self.0.read();
        let font = state
            .loaded_fonts
            .get(font_id.local_index())
            .filter(|_| font_id.text_epoch() == state.generation)
            .context("invalid font ID")?;
        let style = match font.style {
            cosmic_text::Style::Normal => gpui::FontStyle::Normal,
            cosmic_text::Style::Italic => gpui::FontStyle::Italic,
            cosmic_text::Style::Oblique => gpui::FontStyle::Oblique,
        };
        Ok((gpui::FontWeight(font.weight.0 as f32), style))
    }

    /// Builds reports for unresolved source indices after an outer text system
    /// has applied its own fallback.
    pub fn missing_glyphs(
        &self,
        text: &str,
        font_runs: &[FontRun],
        missing_text_indices: impl IntoIterator<Item = usize>,
    ) -> Vec<MissingGlyph> {
        self.0
            .read()
            .missing_glyphs(text, font_runs, missing_text_indices)
    }

    pub fn new(system_font_fallback: &str) -> Self {
        Self::from_font_system(FontSystem::new(), system_font_fallback)
    }

    pub fn new_without_system_fonts(system_font_fallback: &str) -> Self {
        let font_system = FontSystem::new_with_locale_and_db(
            "en-US".to_string(),
            cosmic_text::fontdb::Database::new(),
        );
        Self::from_font_system(font_system, system_font_fallback)
    }

    /// Starts with no fonts parsed; families and fallback faces are read through fontconfig when first used.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn new_on_demand(system_font_fallback: &str) -> Self {
        let font_system = FontSystem::new_with_locale_and_db(
            locale_from_env(),
            cosmic_text::fontdb::Database::new(),
        );
        let system = Self::from_font_system(font_system, system_font_fallback);
        system.0.write().on_demand = Some(OnDemandFonts::default());
        system
    }

    fn from_font_system(font_system: FontSystem, system_font_fallback: &str) -> Self {
        let state = RwLock::new(CosmicTextSystemState {
            generation: 0,
            custom_fonts: Vec::new(),
            preferred_fallbacks: FxHashMap::default(),
            font_system,
            scratch: ShapeBuffer::default(),
            shape_line: None,
            layout_lines: Vec::with_capacity(1),
            swash_scale_context: ScaleContext::new(),
            pending_glyph_images: FxHashMap::default(),
            loaded_fonts: Vec::new(),
            loaded_font_ids_by_key: FxHashMap::default(),
            font_ids_by_cosmic_id: FxHashMap::default(),
            font_ids_by_family_cache: FxHashMap::default(),
            system_font_fallback: system_font_fallback.to_string(),
            missing_glyph_sink: None,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            on_demand: None,
        });
        Self(state, Arc::default())
    }

    /// Sets the desktop's preferred antialiasing, which text with
    /// [`TextRenderingMode::PlatformDefault`] uses, here and in the text epochs made from this
    /// system.
    ///
    /// Returns whether the preference changed, in which case windows must repaint their text.
    pub fn set_system_rendering_mode(&self, mode: SystemTextRenderingMode) -> bool {
        let grayscale = mode == SystemTextRenderingMode::Grayscale;
        self.1.swap(grayscale, Ordering::Relaxed) != grayscale
    }
}

/// Bounds raster images kept between a bounds query and its rasterization.
const MAX_PENDING_GLYPH_IMAGES: usize = 512;
/// Rejects a locale string too long to be a real BCP 47 tag.
const MAX_LOCALE_TAG_LEN: usize = 128;
/// Divides stale-font metrics safely; every other metric of a stale font is zero.
const STALE_FONT_UNITS_PER_EM: u32 = 1;

/// The BCP 47 tag cosmic-text's script fallback ranks by, from the POSIX locale.
/// Sample input: LANG="ja_JP.UTF-8" gives "ja-JP"; unset or "C" gives "en-US".
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn locale_from_env() -> String {
    let posix = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    normalize_locale(&posix).unwrap_or_else(|_| "en-US".into())
}

/// Sample input: "ja_JP.UTF-8@euro" gives "ja-JP"; "C" or "POSIX" gives "en-US".
fn normalize_locale(posix: &str) -> Result<String> {
    let tag = posix
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-");
    if tag == "C" || tag == "POSIX" {
        return Ok("en-US".into());
    }
    anyhow::ensure!(
        !tag.is_empty()
            && tag.len() <= MAX_LOCALE_TAG_LEN
            && tag
                .split('-')
                .all(|part| !part.is_empty()
                    && part.bytes().all(|byte| byte.is_ascii_alphanumeric())),
        "invalid text locale"
    );
    Ok(tag)
}

impl PlatformTextSystem for CosmicTextSystem {
    fn text_epoch(&self) -> usize {
        self.0.read().generation
    }
    fn prepare_text_epoch(
        &self,
        config: &TextEpochConfig,
        token: &TextEpochToken,
    ) -> Result<Arc<dyn PlatformTextSystem>> {
        let locale = normalize_locale(&config.locale)?;
        anyhow::ensure!(!config.fonts.is_empty(), "text epoch requires held fonts");
        let (custom_fonts, system_fallback, missing_glyph_sink) = {
            let state = self.0.read();
            (
                state.custom_fonts.clone(),
                state.system_font_fallback.clone(),
                state.missing_glyph_sink.clone(),
            )
        };
        anyhow::ensure!(token.is_current(), "text epoch superseded");
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let on_demand = OnDemandFonts::reload(&locale, config.fontconfig_file.as_deref())?;
        let mut db = cosmic_text::fontdb::Database::new();
        for source in &custom_fonts {
            db.load_font_source(cosmic_text::fontdb::Source::Binary(source.clone()));
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        db.load_system_fonts();
        let mut system = Self::from_font_system(
            FontSystem::new_with_locale_and_db(locale, db),
            &system_fallback,
        );
        system.1 = self.1.clone();
        {
            let mut state = system.0.write();
            state.generation = token.generation();
            state.custom_fonts = custom_fonts;
            state.missing_glyph_sink = missing_glyph_sink;
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            {
                state.on_demand = Some(on_demand);
            }
        }
        let mut font_ids = Vec::new();
        for font in &config.fonts {
            anyhow::ensure!(token.is_current(), "text epoch superseded");
            font_ids.push(system.font_id(font)?);
        }
        {
            let mut state = system.0.write();
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            state.prepare_fallbacks(&font_ids, &config.text, token)?;
            state.prewarm_fonts(&font_ids);
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            state.on_demand.as_mut().unwrap().freeze();
        }
        anyhow::ensure!(token.is_current(), "text epoch superseded");
        Ok(Arc::new(system))
    }

    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.write().add_fonts(fonts)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.0.write().missing_glyph_sink = sink;
    }

    fn all_font_names(&self) -> Vec<String> {
        let state = self.0.read();
        #[allow(unused_mut)]
        let mut result = state
            .font_system
            .db()
            .faces()
            .filter_map(|face| face.families.first().map(|family| family.0.clone()))
            .collect_vec();
        // On demand the database holds only what was used so far; fontconfig's cache lists the rest.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(on_demand) = &state.on_demand {
            result.extend(on_demand.family_names());
        }
        result.sort_unstable();
        result.dedup();
        result
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let mut state = self.0.write();
        let key = FontKey::new(
            font.family.clone(),
            font.features.clone(),
            font.fallbacks.clone(),
        );
        let candidates = if let Some(font_ids) = state.font_ids_by_family_cache.get(&key) {
            font_ids.as_slice()
        } else {
            let font_ids =
                state.load_family(&font.family, &font.features, font.fallbacks.as_ref())?;
            state.font_ids_by_family_cache.insert(key.clone(), font_ids);
            state.font_ids_by_family_cache[&key].as_ref()
        };

        let candidates: SmallVec<[FontId; 4]> = candidates
            .iter()
            .copied()
            .filter(|&font_id| state.glyph_for_char(font_id, 'm').is_some())
            .collect();
        let ix = find_best_match(font, &candidates, &state)?;
        state.instance_for_weight(candidates[ix], key, font.weight)
    }

    fn font_family_name(&self, id: FontId) -> Option<SharedString> {
        let state = self.0.read();
        if id.text_epoch() != state.generation {
            return None;
        }
        let loaded = state.loaded_fonts.get(id.local_index())?;
        state
            .font_system
            .db()
            .face(loaded.font.id())?
            .families
            .first()
            .map(|family| family.0.clone().into())
    }

    fn font_data(&self, id: FontId) -> Option<gpui::SharedFontData> {
        let state = self.0.read();
        if id.text_epoch() != state.generation {
            return None;
        }
        let loaded = state.loaded_fonts.get(id.local_index())?;
        Some(Arc::new(LoadedFontData(loaded.font.clone())))
    }

    fn generic_svg_font_family(&self, family: gpui::SvgFontFamily) -> Option<SharedString> {
        let mut state = self.0.write();
        let generic = match family {
            gpui::SvgFontFamily::Serif => Family::Serif,
            gpui::SvgFontFamily::SansSerif => Family::SansSerif,
            gpui::SvgFontFamily::Monospace => Family::Monospace,
            gpui::SvgFontFamily::Cursive => Family::Cursive,
            gpui::SvgFontFamily::Fantasy => Family::Fantasy,
        };
        let mapped = state.font_system.db().family_name(&generic).to_owned();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        state.load_on_demand_family(&mapped);
        let db = state.font_system.db();
        let available = db.faces().any(|face| {
            (generic != Family::Monospace || face.monospaced)
                && face.families.iter().any(|(name, _)| *name == mapped)
        });
        if available {
            Some(mapped.into())
        } else if generic == Family::Monospace {
            db.faces()
                .filter(|face| face.monospaced)
                .find_map(|face| face.families.first())
                .map(|(name, _)| name.clone().into())
        } else if generic == Family::SansSerif {
            Some(state.system_font_fallback.clone().into())
        } else {
            None
        }
    }

    fn svg_font_index(&self, id: FontId) -> u32 {
        let state = self.0.read();
        state
            .current_font(id)
            .and_then(|loaded| state.font_system.db().face(loaded.font.id()))
            .map_or(0, |face| face.index)
    }

    fn svg_fallback_font(
        &self,
        id: FontId,
        character: char,
        excluded: &[FontId],
    ) -> Option<FontId> {
        self.0.write().svg_fallback_font(id, character, excluded)
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.0.write().prewarm_fonts(font_ids);
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let state = self.0.read();
        let Some(loaded_font) = state.current_font(font_id) else {
            log::error!("font metrics requested for {font_id:?} from another text epoch");
            return FontMetrics {
                units_per_em: STALE_FONT_UNITS_PER_EM,
                ascent: 0.,
                descent: 0.,
                line_gap: 0.,
                underline_position: 0.,
                underline_thickness: 0.,
                cap_height: 0.,
                x_height: 0.,
                bounding_box: Bounds::default(),
            };
        };
        let metrics = loaded_font.font.as_swash().metrics(&loaded_font.coords);

        FontMetrics {
            units_per_em: metrics.units_per_em as u32,
            ascent: metrics.ascent,
            descent: -metrics.descent,
            line_gap: metrics.leading,
            underline_position: metrics.underline_offset,
            underline_thickness: metrics.stroke_size,
            cap_height: metrics.cap_height,
            x_height: metrics.x_height,
            bounding_box: match loaded_font.font.metrics().bounds {
                Some(b) if b.x_min < b.x_max && b.y_min < b.y_max => {
                    Bounds::from_corners(point(b.x_min, b.y_min), point(b.x_max, b.y_max))
                }
                _ => Bounds::new(
                    point(0., -metrics.descent),
                    size(metrics.max_width, metrics.ascent + metrics.descent),
                ),
            },
        }
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let state = &mut *self.0.write();
        let loaded = state
            .loaded_fonts
            .get(font_id.local_index())
            .filter(|_| font_id.text_epoch() == state.generation)
            .context("font belongs to another text epoch")?;
        let mut scaler = state
            .swash_scale_context
            .builder(loaded.font.as_swash())
            .normalized_coords(&loaded.coords)
            .build();
        let glyph = u16::try_from(glyph_id.0)?;
        let outline = scaler
            .scale_color_outline(glyph)
            .or_else(|| scaler.scale_outline(glyph))
            .context("glyph has no scalable outline")?;
        let bounds = outline.bounds();
        Ok(Bounds::from_corners(
            point(bounds.min.x, bounds.min.y),
            point(bounds.max.x, bounds.max.y),
        ))
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.0.read().advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.0.write().raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.write().rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.0.write().layout_line(text, font_size, runs)
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        if self.1.load(Ordering::Relaxed) {
            TextRenderingMode::Grayscale
        } else {
            TextRenderingMode::Subpixel
        }
    }
}

impl CosmicTextSystemState {
    fn current_font(&self, font_id: FontId) -> Option<&LoadedFont> {
        (font_id.text_epoch() == self.generation)
            .then(|| self.loaded_fonts.get(font_id.local_index()))
            .flatten()
    }

    fn loaded_font(&self, font_id: FontId) -> &LoadedFont {
        assert_eq!(
            font_id.text_epoch(),
            self.generation,
            "font belongs to another text epoch"
        );
        &self.loaded_fonts[font_id.local_index()]
    }

    fn font_match_properties(&self, font_id: FontId) -> Option<FontMatchProperties> {
        if font_id.text_epoch() != self.generation
            || font_id.local_index() >= self.loaded_fonts.len()
        {
            return None;
        }
        let loaded_font = self.loaded_font(font_id);
        let Some(primary_family_name) = loaded_font.primary_family_name.clone() else {
            log::warn!("font face has no family names for font_id {:?}", font_id);
            return None;
        };

        Some(FontMatchProperties {
            primary_family_name,
            stretch: loaded_font.stretch,
            style: loaded_font.style,
            weight: loaded_font.weight,
            fallback_weight: loaded_font.requested_weight,
            features: loaded_font.features.clone(),
            fallback_chain: Arc::clone(&loaded_font.user_fallback_chain),
        })
    }

    fn svg_fallback_font(
        &mut self,
        id: FontId,
        character: char,
        excluded: &[FontId],
    ) -> Option<FontId> {
        let properties = self.font_match_properties(id)?;
        let excluded_faces: SmallVec<[_; 4]> = std::iter::once(id)
            .chain(excluded.iter().copied())
            .filter_map(|id| self.current_font(id))
            .map(|font| font.font.id())
            .collect();

        for &(fallback, _) in &*properties.fallback_chain {
            let loaded = self.current_font(fallback)?;
            if !excluded_faces.contains(&loaded.font.id())
                && self
                    .font_system
                    .db()
                    .face(loaded.font.id())
                    .is_some_and(|face| svg_font_covers(&loaded.font, face.index, character))
            {
                return Some(fallback);
            }
        }

        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        self.load_on_demand_fallbacks([character]);
        let attrs = properties.attributes(id, &properties.primary_family_name);
        let matches = self.font_system.get_font_matches(&attrs);
        let families = [&attrs.family];
        let script = match character.script() {
            Script::Common | Script::Inherited | Script::Latin | Script::Unknown => None,
            script => Some(script),
        };
        let mut utf8 = [0; 4];
        let collection_indices: FxHashMap<_, _> = self
            .font_system
            .db()
            .faces()
            .filter(|face| face.index != 0)
            .map(|face| (face.id, face.index))
            .collect();
        let candidate = FontFallbackIter::new(
            &mut self.font_system,
            &matches,
            &families,
            script.as_slice(),
            character.encode_utf8(&mut utf8),
            attrs.weight,
        )
        .find(|font| {
            !excluded_faces.contains(&font.id())
                && svg_font_covers(
                    font,
                    collection_indices.get(&font.id()).copied().unwrap_or(0),
                    character,
                )
        })?;
        self.font_id_for_cosmic_id(candidate.id(), properties.fallback_weight)
            .ok()
    }

    fn prewarm_fonts(&mut self, font_ids: &[FontId]) {
        for &font_id in font_ids {
            let Some(properties) = self.font_match_properties(font_id) else {
                continue;
            };
            let primary_attributes =
                properties.attributes(font_id, &properties.primary_family_name);
            self.font_system.get_font_matches(&primary_attributes);

            for (fallback_id, fallback_name) in &*properties.fallback_chain {
                let fallback_attributes =
                    self.fallback_attributes(&properties, *fallback_id, fallback_name);
                self.font_system.get_font_matches(&fallback_attributes);
            }
        }
    }

    #[profiling::function]
    fn add_fonts(&mut self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.font_ids_by_family_cache.clear();
        let db = self.font_system.db_mut();
        for bytes in fonts {
            let source = Arc::new(bytes);
            db.load_font_source(cosmic_text::fontdb::Source::Binary(source.clone()));
            self.custom_fonts.push(source);
        }
        Ok(())
    }

    fn faces_in_family(&self, name: &str) -> SmallVec<[cosmic_text::fontdb::ID; 4]> {
        self.font_system
            .db()
            .faces()
            .filter(|face| face.families.iter().any(|family| name == family.0))
            .map(|face| face.id)
            .collect()
    }

    /// Reads the family's files through fontconfig; true when a new face entered the database.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn load_on_demand_family(&mut self, family: &str) -> bool {
        let Some(on_demand) = self.on_demand.as_mut() else {
            return false;
        };
        let files = on_demand.new_family_files(family);
        self.load_font_files(files)
    }

    /// Reads fontconfig's covering face for each character; true when a new face entered the database.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn load_on_demand_fallbacks(&mut self, chars: impl IntoIterator<Item = char>) -> bool {
        let Some(on_demand) = self.on_demand.as_mut() else {
            return false;
        };
        let files = on_demand.new_covering_files(chars);
        self.load_font_files(files)
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn load_font_files(&mut self, files: Vec<std::path::PathBuf>) -> bool {
        if files.is_empty() {
            return false;
        }
        // db_mut also drops cosmic-text's match cache, so its fallback sees the new faces.
        let db = self.font_system.db_mut();
        let mut loaded = false;
        for file in files {
            match db.load_font_file(&file) {
                std::result::Result::Ok(()) => loaded = true,
                Err(error) => log::warn!("could not load font {}: {error}", file.display()),
            }
        }
        loaded
    }

    /// Resolves exact fontconfig families before freezing the snapshot, including collection face identity.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn prepare_fallbacks(
        &mut self,
        font_ids: &[FontId],
        text: &[SharedString],
        token: &TextEpochToken,
    ) -> Result<()> {
        let mut chars = std::collections::BTreeSet::new();
        for line in text {
            chars.extend(line.chars());
        }
        let mut loaded_paths = std::collections::HashSet::new();
        for &font_id in font_ids {
            let properties = self
                .font_match_properties(font_id)
                .context("invalid held font")?;
            for &ch in &chars {
                anyhow::ensure!(token.is_current(), "text epoch superseded");
                if ch.is_control()
                    || matches!(ch, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
                    || self.glyph_for_char(font_id, ch).is_some()
                    || properties
                        .fallback_chain
                        .iter()
                        .any(|(id, _)| self.glyph_for_char(*id, ch).is_some())
                {
                    continue;
                }
                let matched = self
                    .on_demand
                    .as_mut()
                    .unwrap()
                    .covering(&properties.primary_family_name, ch)?;
                let Some((path, family)) = matched else {
                    log::warn!("no fontconfig face covers U+{:04X}", ch as u32);
                    continue;
                };
                if loaded_paths.insert(path.clone()) {
                    self.load_font_files(vec![path]);
                }
                let family: SharedString = family.into();
                self.load_on_demand_family(&family);
                let ids = self.load_family(&family, &FontFeatures::default(), None)?;
                if !ids.iter().any(|id| self.glyph_for_char(*id, ch).is_some()) {
                    log::warn!(
                        "fontconfig family {family} does not cover U+{:04X}",
                        ch as u32
                    );
                    continue;
                }
                self.preferred_fallbacks.insert((font_id, ch), family);
            }
        }
        Ok(())
    }

    #[profiling::function]
    fn load_family(
        &mut self,
        name: &str,
        features: &FontFeatures,
        fallbacks: Option<&FontFallbacks>,
    ) -> Result<SmallVec<[FontId; 4]>> {
        let loaded_font_key = FontKey::new(
            SharedString::from(name.to_owned()),
            features.clone(),
            fallbacks.cloned(),
        );

        // recurse with `fallbacks = None` so a fallback family cannot pull in
        // another chain. missing fallback families are dropped so a typo in
        // settings still lets the primary family load.
        let fallback_families: Vec<SmallVec<[(FontId, SharedString); 4]>> = match fallbacks {
            Some(fallbacks) if !fallbacks.fallback_list().is_empty() => {
                let mut fallback_families = Vec::new();
                for fallback_name in fallbacks.fallback_list() {
                    let fb_key = FontKey::new(
                        SharedString::from(fallback_name.clone()),
                        features.clone(),
                        None,
                    );
                    let fb_ids = if let Some(cached) = self.font_ids_by_family_cache.get(&fb_key) {
                        cached.clone()
                    } else {
                        let loaded = self.load_family(fallback_name, features, None)?;
                        self.font_ids_by_family_cache.insert(fb_key, loaded.clone());
                        loaded
                    };
                    let mut faces = SmallVec::new();
                    for fb_id in fb_ids {
                        let db_id = self.loaded_fonts[fb_id.local_index()].font.id();
                        if let Some(face) = self.font_system.db().face(db_id)
                            && let Some(family) = face.families.first()
                        {
                            faces.push((fb_id, SharedString::from(family.0.clone())));
                        }
                    }
                    fallback_families.push(faces);
                }
                fallback_families
            }
            _ => Vec::new(),
        };

        let name = gpui::font_name_with_fallbacks(name, &self.system_font_fallback).to_owned();
        #[allow(unused_mut)]
        let mut families = self.faces_in_family(&name);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if families.is_empty() && self.load_on_demand_family(&name) {
            families = self.faces_in_family(&name);
        }

        // Load a variable face once per named instance weight, so that
        // asking for bold picks the Bold instance instead of drawing the
        // default instance for every weight.
        let families = families
            .into_iter()
            .flat_map(|id| self.weights_of(id).into_iter().map(move |w| (id, w)))
            .collect::<SmallVec<[_; 4]>>();

        let cosmic_features = cosmic_font_features(features);

        let mut loaded_font_ids = SmallVec::new();
        for (database_id, (weight, weight_axis)) in families {
            let key = LoadedFontKey {
                database_id,
                font: loaded_font_key.clone(),
                weight: weight.0,
                requested_weight: weight.0,
            };
            let user_fallback_chain = self.fallback_chain_for_face(
                fallback_families.iter().map(|faces| faces.as_slice()),
                database_id,
                weight,
            );
            if let Some(&font_id) = self.loaded_font_ids_by_key.get(&key) {
                self.loaded_fonts[font_id.local_index()].user_fallback_chain = user_fallback_chain;
                loaded_font_ids.push(font_id);
                continue;
            }

            let face = self
                .font_system
                .db()
                .face(database_id)
                .context("font face not found in cosmic-text database")?;
            let primary_family_name = face
                .families
                .first()
                .map(|family| SharedString::from(family.0.clone()));
            let (stretch, style) = (face.stretch, face.style);
            let font = self
                .font_system
                .get_font(
                    database_id,
                    if weight_axis.is_some() {
                        weight
                    } else {
                        cosmic_text::Weight::NORMAL
                    },
                )
                .context("Could not load font")?;

            let font_id = FontId::for_text_epoch(self.loaded_fonts.len(), self.generation)?;
            loaded_font_ids.push(font_id);
            let coords = coords_of(&font, weight, weight_axis);
            self.loaded_fonts.push(LoadedFont {
                font,
                features: cosmic_features.clone(),
                face_info: font_face_info(self.font_system.db(), database_id),
                charmap: charmap_of(self.font_system.db(), database_id),
                primary_family_name,
                stretch,
                style,
                user_fallback_chain,
                weight,
                requested_weight: weight,
                weight_axis,
                coords,
            });
            self.loaded_font_ids_by_key.insert(key, font_id);
        }

        Ok(loaded_font_ids)
    }

    /// Returns `font_id` drawn at `requested_weight` where its weight axis
    /// allows, with its fallback faces picked for `requested_weight`.
    ///
    /// `find_best_match` only chooses among the loaded faces and named
    /// instances, so a weight between two instances, or any weight of a
    /// variable face without named instances, needs a font of its own. So
    /// does a weight the primary family lacks when it has fallbacks, whose
    /// faces may have it.
    fn instance_for_weight(
        &mut self,
        font_id: FontId,
        font_key: FontKey,
        requested_weight: gpui::FontWeight,
    ) -> Result<FontId> {
        let requested_weight = cosmic_weight(requested_weight);
        let LoadedFont {
            font,
            features,
            face_info,
            charmap,
            user_fallback_chain,
            weight: loaded_weight,
            requested_weight: loaded_requested_weight,
            weight_axis,
            coords,
            primary_family_name,
            stretch,
            style,
        } = self.loaded_font(font_id);
        let weight = weight_axis.map_or(*loaded_weight, |axis| axis.clamp(requested_weight));
        let requested_weight = if user_fallback_chain.is_empty() {
            weight
        } else {
            requested_weight
        };
        if weight == *loaded_weight && requested_weight == *loaded_requested_weight {
            return Ok(font_id);
        }

        let database_id = font.id();
        let user_fallback_chain = self.fallback_chain_for_face(
            user_fallback_chain.chunk_by(|(_, family), (_, next_family)| family == next_family),
            database_id,
            requested_weight,
        );
        let key = LoadedFontKey {
            database_id,
            font: font_key,
            weight: weight.0,
            requested_weight: requested_weight.0,
        };
        if let Some(&instance_id) = self.loaded_font_ids_by_key.get(&key) {
            self.loaded_fonts[instance_id.local_index()].user_fallback_chain = user_fallback_chain;
            return Ok(instance_id);
        }

        let weight_axis = *weight_axis;
        let features = features.clone();
        let face_info = face_info.clone();
        let charmap = *charmap;
        let primary_family_name = primary_family_name.clone();
        let (stretch, style) = (*stretch, *style);
        let (font, coords) = if weight == *loaded_weight {
            (Arc::clone(font), coords.clone())
        } else {
            let font = self
                .font_system
                .get_font(database_id, weight)
                .context("could not load font at the requested weight")?;
            let coords = coords_of(&font, weight, weight_axis);
            (font, coords)
        };
        let instance_id = FontId::for_text_epoch(self.loaded_fonts.len(), self.generation)?;
        self.loaded_fonts.push(LoadedFont {
            font,
            features,
            face_info,
            charmap,
            primary_family_name,
            stretch,
            style,
            user_fallback_chain,
            weight,
            requested_weight,
            weight_axis,
            coords,
        });
        self.loaded_font_ids_by_key.insert(key, instance_id);
        Ok(instance_id)
    }

    /// The fallback chain of a primary face: each family's faces in turn,
    /// those matching the face's style first, then those closest to `weight`.
    fn fallback_chain_for_face<'a>(
        &self,
        fallback_families: impl IntoIterator<Item = &'a [(FontId, SharedString)]>,
        database_id: cosmic_text::fontdb::ID,
        weight: cosmic_text::Weight,
    ) -> Arc<[(FontId, SharedString)]> {
        let db = self.font_system.db();
        let style = db.face(database_id).map(|face| face.style);
        fallback_families
            .into_iter()
            .flat_map(|faces| {
                let mut faces = faces.to_vec();
                faces.sort_by_key(|(font_id, _)| {
                    let loaded = &self.loaded_fonts[font_id.local_index()];
                    let face_style = db.face(loaded.font.id()).map(|face| face.style);
                    (face_style != style, loaded.weight.0.abs_diff(weight.0))
                });
                faces
            })
            .collect()
    }

    /// Attributes that select the fallback face `font_id` itself, rather than
    /// the face of its family closest to the primary font. A variable
    /// fallback face is drawn at the requested weight where its axis allows.
    fn fallback_attributes<'a>(
        &self,
        properties: &'a FontMatchProperties,
        font_id: FontId,
        family_name: &'a str,
    ) -> Attrs<'a> {
        let loaded = self.loaded_font(font_id);
        let style = self
            .font_system
            .db()
            .face(loaded.font.id())
            .map_or(properties.style, |face| face.style);
        properties
            .attributes(font_id, family_name)
            .weight(
                loaded
                    .weight_axis
                    .map_or(loaded.weight, |axis| axis.clamp(properties.fallback_weight)),
            )
            .style(style)
            .stretch(loaded.stretch)
    }

    /// Returns the weights to load a face at, and its weight axis if it has
    /// one: the weights of a variable face's named instances, or the face's
    /// own weight.
    fn weights_of(
        &mut self,
        id: cosmic_text::fontdb::ID,
    ) -> SmallVec<[(cosmic_text::Weight, Option<WeightAxis>); 4]> {
        let own = self
            .font_system
            .db()
            .face(id)
            .map_or(cosmic_text::Weight::NORMAL, |face| face.weight);
        let mut weights: SmallVec<[(cosmic_text::Weight, Option<WeightAxis>); 4]> = SmallVec::new();
        if let Some(font) = self.font_system.get_font(id, cosmic_text::Weight::NORMAL) {
            let font = font.as_swash();
            if let Some(weight_axis) = WeightAxis::of(font)
                && let Some(axis) = font.variations().position(|axis| axis.tag() == WGHT)
            {
                for instance in font.instances() {
                    if let Some(value) = instance.values().nth(axis) {
                        let weight = cosmic_text::Weight(value.round() as u16);
                        weights.push((weight_axis.clamp(weight), Some(weight_axis)));
                    }
                }
                if weights.is_empty() {
                    weights.push((weight_axis.clamp(own), Some(weight_axis)));
                }
                weights.sort_by_key(|(weight, _)| weight.0);
                weights.dedup();
                return weights;
            }
        }
        weights.push((own, None));
        weights
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let loaded = self
            .current_font(font_id)
            .context("font belongs to another text epoch")?;
        let glyph_metrics = loaded.font.as_swash().glyph_metrics(&loaded.coords);
        Ok(Size {
            width: glyph_metrics.advance_width(glyph_id.0 as u16),
            height: glyph_metrics.advance_height(glyph_id.0 as u16),
        })
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let LoadedFont { font, charmap, .. } = self.current_font(font_id)?;
        charmap.and_then(|charmap| charmap.map(font, ch))
    }

    fn raster_bounds(&mut self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let Some(image) = self.render_glyph_image(params)? else {
            return Ok(Bounds::default());
        };
        let bounds = Bounds {
            origin: point(image.placement.left.into(), (-image.placement.top).into()),
            size: size(image.placement.width.into(), image.placement.height.into()),
        };
        if !bounds.is_zero() {
            if self.pending_glyph_images.len() >= MAX_PENDING_GLYPH_IMAGES {
                self.pending_glyph_images.clear();
            }
            self.pending_glyph_images.insert(params.clone(), image);
        }
        Ok(bounds)
    }

    #[profiling::function]
    fn rasterize_glyph(
        &mut self,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        }

        let mut image = match self.pending_glyph_images.remove(params) {
            Some(image) => image,
            None => self
                .render_glyph_image(params)?
                .context("no glyph image for nonempty raster bounds")?,
        };
        let bitmap_size = glyph_bounds.size;
        match image.content {
            swash::scale::image::Content::Color | swash::scale::image::Content::SubpixelMask => {
                // Convert from RGBA to BGRA.
                for pixel in image.data.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                Ok((bitmap_size, image.data))
            }
            swash::scale::image::Content::Mask => {
                if params.is_emoji {
                    let expanded = image
                        .data
                        .iter()
                        .flat_map(|&alpha| [0, 0, 0, alpha])
                        .collect();
                    Ok((bitmap_size, expanded))
                } else if params.subpixel_rendering {
                    // We must always return RGBA data when subpixel rendering is requested.
                    let expanded = image.data.iter().flat_map(|&a| [a, a, a, a]).collect();
                    Ok((bitmap_size, expanded))
                } else {
                    Ok((bitmap_size, image.data))
                }
            }
        }
    }

    fn render_glyph_image(
        &mut self,
        params: &RenderGlyphParams,
    ) -> Result<Option<swash::scale::image::Image>> {
        anyhow::ensure!(
            params.font_id.text_epoch() == self.generation,
            "stale text epoch glyph"
        );
        let loaded_font = self
            .loaded_fonts
            .get(params.font_id.local_index())
            .context("invalid font ID")?;
        let font_ref = loaded_font.font.as_swash();
        let pixel_size = f32::from(params.font_size);

        let subpixel_offset = Vector::new(
            params.subpixel_variant.x as f32 / SUBPIXEL_VARIANTS_X as f32 / params.scale_factor,
            params.subpixel_variant.y as f32 / SUBPIXEL_VARIANTS_Y as f32 / params.scale_factor,
        );

        let mut scaler = self
            .swash_scale_context
            .builder(font_ref)
            .size(pixel_size * params.scale_factor)
            .hint(true)
            .normalized_coords(&loaded_font.coords)
            .build();

        let sources: &[Source] = if params.is_emoji {
            &[
                Source::ColorOutline(0),
                Source::ColorBitmap(StrikeWith::BestFit),
                Source::Outline,
            ]
        } else {
            &[Source::Bitmap(StrikeWith::ExactSize), Source::Outline]
        };

        let mut renderer = Render::new(sources);
        if params.subpixel_rendering {
            // There seems to be a bug in Swash where the B and R values are swapped.
            renderer
                .format(Format::subpixel_bgra())
                .offset(subpixel_offset);
        } else {
            renderer.format(Format::Alpha).offset(subpixel_offset);
        }

        let glyph_id: u16 = params.glyph_id.0.try_into()?;
        Ok(renderer.render(&mut scaler, glyph_id))
    }

    /// This is used when cosmic_text has chosen a fallback font instead of using the requested
    /// font, typically to handle some unicode characters. When this happens, `loaded_fonts` may not
    /// yet have an entry for this fallback font, and so one is added.
    ///
    /// Note that callers shouldn't use this `FontId` somewhere that will retrieve the corresponding
    /// `LoadedFont.features`, as it will have an arbitrarily chosen or empty value. The only
    /// current use of this field is for the *input* of `layout_line`, and so it's fine to use
    /// `font_id_for_cosmic_id` when computing the *output* of `layout_line`.
    fn font_id_for_cosmic_id(
        &mut self,
        id: cosmic_text::fontdb::ID,
        weight: cosmic_text::Weight,
    ) -> Result<FontId> {
        // For a variable face, the font must match the weight the glyph was
        // shaped at. Results are cached, since fallback glyphs land here on
        // every layout.
        if let Some(&font_id) = self.font_ids_by_cosmic_id.get(&(id, weight.0)) {
            return Ok(font_id);
        }
        if let Some(ix) = self.loaded_fonts.iter().position(|loaded_font| {
            loaded_font.font.id() == id
                && (loaded_font.weight_axis.is_none() || loaded_font.weight == weight)
        }) {
            let font_id = FontId::for_text_epoch(ix, self.generation)?;
            self.font_ids_by_cosmic_id.insert((id, weight.0), font_id);
            Ok(font_id)
        } else {
            let asked = weight;
            let weight_axis = self
                .weights_of(id)
                .iter()
                .find_map(|(_, weight_axis)| *weight_axis);
            let weight = if weight_axis.is_some() {
                weight
            } else {
                cosmic_text::Weight::NORMAL
            };
            let font = self
                .font_system
                .get_font(id, weight)
                .context("failed to get fallback font from cosmic-text font system")?;
            let face = self
                .font_system
                .db()
                .face(id)
                .context("fallback font face not found in cosmic-text database")?;
            let primary_family_name = face
                .families
                .first()
                .map(|family| SharedString::from(family.0.clone()));
            let (stretch, style, face_weight) = (face.stretch, face.style, face.weight);

            let font_id = FontId::for_text_epoch(self.loaded_fonts.len(), self.generation)?;
            let weight = if weight_axis.is_some() {
                weight
            } else {
                face_weight
            };
            let coords = coords_of(&font, weight, weight_axis);
            self.loaded_fonts.push(LoadedFont {
                font,
                features: CosmicFontFeatures::new(),
                face_info: font_face_info(self.font_system.db(), id),
                charmap: charmap_of(self.font_system.db(), id),
                primary_family_name,
                stretch,
                style,
                user_fallback_chain: Arc::from(Vec::new()),
                weight,
                requested_weight: weight,
                weight_axis,
                coords,
            });
            self.font_ids_by_cosmic_id.insert((id, asked.0), font_id);

            Ok(font_id)
        }
    }

    #[profiling::function]
    fn layout_line(&mut self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        if font_runs
            .iter()
            .any(|run| run.font_id.text_epoch() != self.generation)
        {
            log::error!("layout_line got a font run from another text epoch");
            return LineLayout {
                font_size,
                len: text.len(),
                ..LineLayout::default()
            };
        }
        if contains_paragraph_separator(text) {
            self.layout_line_with_separators(text, font_size, font_runs)
        } else {
            self.layout_line_no_separators(text, font_size, font_runs)
        }
    }

    fn layout_line_with_separators(
        &mut self,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> LineLayout {
        let mut layout = LineLayout {
            font_size,
            len: text.len(),
            ..Default::default()
        };
        let mut paragraph_start = 0;

        for (separator_start, separator) in text
            .char_indices()
            .filter(|(_, character)| is_paragraph_separator(*character))
        {
            let separator_end = separator_start + separator.len_utf8();
            self.shape_segment(
                text,
                paragraph_start..separator_start,
                font_size,
                font_runs,
                &mut layout,
            );
            self.shape_segment(
                text,
                separator_start..separator_end,
                font_size,
                font_runs,
                &mut layout,
            );
            paragraph_start = separator_end;
        }

        self.shape_segment(
            text,
            paragraph_start..text.len(),
            font_size,
            font_runs,
            &mut layout,
        );

        layout
    }

    fn shape_segment(
        &mut self,
        text: &str,
        range: Range<usize>,
        font_size: Pixels,
        font_runs: &[FontRun],
        layout: &mut LineLayout,
    ) {
        if range.is_empty() {
            return;
        }

        let segment_font_runs = clip_font_runs(font_runs, range.clone());
        let segment =
            self.layout_line_no_separators(&text[range.clone()], font_size, &segment_font_runs);

        for mut run in segment.runs {
            run.glyphs.translate(range.start, layout.width);
            if let Some(same_run) = layout
                .runs
                .last_mut()
                .filter(|last| last.font_id == run.font_id)
            {
                same_run.glyphs.append(&mut run.glyphs);
            } else {
                layout.runs.push(run);
            }
        }

        layout.width += segment.width;
        layout.ascent = layout.ascent.max(segment.ascent);
        layout.descent = layout.descent.max(segment.descent);
    }

    fn layout_line_no_separators(
        &mut self,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> LineLayout {
        let mut attrs_list = AttrsList::new(&Attrs::new());
        let mut offs = 0;
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        let mut previous_font = None;
        for run in font_runs {
            let run_end = offs + run.len;

            if previous_font != Some(run.font_id)
                && let Some(font) = self.current_font(run.font_id)
            {
                previous_font = Some(run.font_id);
                let metrics = font.font.metrics();
                if metrics.units_per_em > 0 {
                    let upem = f32::from(metrics.units_per_em);
                    max_ascent = max_ascent.max(f32::from(font_size) * (metrics.ascent / upem));
                    max_descent = max_descent.max(f32::from(font_size) * (-metrics.descent / upem));
                }
            }

            let Some(properties) = self.font_match_properties(run.font_id) else {
                offs = run_end;
                continue;
            };

            let primary_attrs = properties.attributes(run.font_id, &properties.primary_family_name);
            let fallback_attrs: SmallVec<[Attrs<'_>; 4]> = properties
                .fallback_chain
                .iter()
                .map(|(font_id, family_name)| {
                    self.fallback_attributes(&properties, *font_id, family_name)
                })
                .collect();

            let spans = if properties.fallback_chain.is_empty() {
                let mut spans = SmallVec::<[RunSpan; 4]>::new();
                spans.push(RunSpan {
                    start: offs,
                    end: run_end,
                    slot: None,
                    font_id: run.font_id,
                });
                spans
            } else {
                let loaded_fonts = &self.loaded_fonts;
                let covers = |id: FontId, ch: char| charmap_covers(loaded_fonts, id, ch);
                compute_run_spans(
                    text,
                    offs,
                    run.len,
                    run.font_id,
                    &properties.fallback_chain,
                    &covers,
                )
            };

            for span in spans {
                let attrs = match span.slot {
                    None => &primary_attrs,
                    Some(ix) => &fallback_attrs[ix],
                };
                attrs_list.add_span(span.start..span.end, attrs);
            }
            if !self.preferred_fallbacks.is_empty() {
                for (offset, grapheme) in text[offs..run_end].grapheme_indices(true) {
                    if let Some(family) = grapheme
                        .chars()
                        .find_map(|ch| self.preferred_fallbacks.get(&(run.font_id, ch)))
                    {
                        attrs_list.add_span(
                            offs + offset..offs + offset + grapheme.len(),
                            &primary_attrs.clone().family(Family::Name(family)),
                        );
                    }
                }
            }
            offs = run_end;
        }

        let mut shape_line = self.shape_line.take();
        let line = match shape_line.as_mut() {
            Some(existing) => {
                existing.build(
                    &mut self.font_system,
                    text,
                    &attrs_list,
                    cosmic_text::Shaping::Advanced,
                    4,
                );
                existing
            }
            None => shape_line.insert(ShapeLine::new(
                &mut self.font_system,
                text,
                &attrs_list,
                cosmic_text::Shaping::Advanced,
                4,
            )),
        };
        if attrs_list
            .spans_iter()
            .next()
            .is_some_and(|(range, _)| *range != (0..text.len()))
        {
            order_runs_in_rtl_words(line);
        }
        let mut layout_lines = std::mem::take(&mut self.layout_lines);
        layout_lines.clear();
        // Cosmic-text 0.19's no-wrap path skips an initial span whose bidi level
        // opposes the paragraph direction. Word wrapping without a width limit
        // keeps the span on the same line with its original glyph indices.
        let wrap = if line
            .spans
            .first()
            .is_some_and(|span| span.level.is_rtl() != line.rtl)
        {
            cosmic_text::Wrap::Word
        } else {
            cosmic_text::Wrap::None
        };
        line.layout_to_buffer(
            &mut self.scratch,
            f32::from(font_size),
            None, // We do our own wrapping
            wrap,
            Ellipsize::None,
            None,
            &mut layout_lines,
            None,
            cosmic_text::Hinting::Disabled,
        );
        let line_rtl = line.rtl;
        self.shape_line = shape_line;

        let Some(layout) = layout_lines.first_mut() else {
            self.layout_lines = layout_lines;
            return LineLayout {
                font_size,
                width: Pixels::ZERO,
                ascent: max_ascent.into(),
                descent: max_descent.into(),
                runs: Vec::new(),
                len: text.len(),
            };
        };

        // GPUI hit-tests from the right of a line's glyphs in visual order.
        if line_rtl {
            layout.glyphs.reverse();
            for cluster in layout.glyphs.chunk_by_mut(|a, b| a.start == b.start) {
                cluster.reverse();
            }
        }
        let has_missing_glyph = layout.glyphs.iter().any(|glyph| glyph.glyph_id == 0);
        // Each character is looked up once, so this re-layout happens at most once per new script.
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if has_missing_glyph && self.on_demand.is_some() {
            let uncovered: SmallVec<[char; 8]> = layout
                .glyphs
                .iter()
                .filter(|glyph| glyph.glyph_id == 0)
                .filter_map(|glyph| text.get(glyph.start..).and_then(|rest| rest.chars().next()))
                .collect();
            if !uncovered.is_empty() && self.load_on_demand_fallbacks(uncovered) {
                self.layout_lines = layout_lines;
                return self.layout_line_no_separators(text, font_size, font_runs);
            }
        }

        let missing_glyphs = has_missing_glyph
            .then(|| self.missing_glyph_sink.as_ref())
            .flatten()
            .map(|_| {
                self.missing_glyphs(
                    text,
                    font_runs,
                    layout
                        .glyphs
                        .iter()
                        .filter(|glyph| glyph.glyph_id == 0)
                        .map(|glyph| glyph.start),
                )
            });

        let mut runs: Vec<ShapedRun> = Vec::with_capacity(1);
        let total_glyphs = layout.glyphs.len();
        for glyph in &layout.glyphs {
            let mut font_id = FontId(glyph.metadata);
            let mut loaded_font = self.loaded_font(font_id);
            if loaded_font.font.id() != glyph.font_id
                || (loaded_font.weight_axis.is_some() && loaded_font.weight != glyph.font_weight)
            {
                match self.font_id_for_cosmic_id(glyph.font_id, glyph.font_weight) {
                    std::result::Result::Ok(resolved_id) => {
                        font_id = resolved_id;
                        loaded_font = self.loaded_font(font_id);
                    }
                    Err(error) => {
                        log::warn!(
                            "failed to resolve cosmic font id {:?}: {error:#}",
                            glyph.font_id
                        );
                        continue;
                    }
                }
            }
            let gx = if line_rtl && glyph.x.abs() < RTL_ORIGIN_SNAP_EPSILON {
                0.0
            } else {
                glyph.x
            };
            let shaped_glyph = ShapedGlyph {
                id: GlyphId(glyph.glyph_id as u32),
                position: point(
                    (gx + glyph.x_offset * f32::from(font_size)).into(),
                    (glyph.y - glyph.y_offset * f32::from(font_size)).into(),
                ),
                index: glyph.start,
                is_emoji: loaded_font
                    .face_info
                    .is_color_glyph(GlyphId(u32::from(glyph.glyph_id))),
            };

            if let Some(last_run) = runs
                .last_mut()
                .filter(|last_run| last_run.font_id == font_id)
            {
                last_run.glyphs.push(shaped_glyph);
            } else {
                let mut glyphs = Vec::with_capacity(if runs.is_empty() { total_glyphs } else { 4 });
                glyphs.push(shaped_glyph);
                runs.push(ShapedRun {
                    font_id,
                    glyphs: gpui::ShapedGlyphs::from_vec(glyphs),
                });
            }
        }

        if let Some((sink, missing_glyphs)) = self.missing_glyph_sink.as_ref().zip(missing_glyphs) {
            sink.report(missing_glyphs);
        }

        let (ascent, descent) = if max_ascent > 0. || max_descent > 0. {
            (max_ascent, max_descent)
        } else {
            (layout.max_ascent, layout.max_descent)
        };
        let result = LineLayout {
            font_size,
            width: layout.w.into(),
            ascent: ascent.into(),
            descent: descent.into(),
            runs,
            len: text.len(),
        };
        self.layout_lines = layout_lines;
        result
    }

    fn missing_glyphs(
        &self,
        text: &str,
        font_runs: &[FontRun],
        missing_text_indices: impl IntoIterator<Item = usize>,
    ) -> Vec<MissingGlyph> {
        let mut missing_text_indices = missing_text_indices.into_iter().peekable();
        if missing_text_indices.peek().is_none() {
            return Vec::new();
        }
        let mut missing_text_indices = missing_text_indices.collect::<Vec<_>>();
        missing_text_indices.sort_unstable();
        missing_text_indices.dedup();

        let mut font_run_index = 0;
        let mut font_run_end = font_runs.first().map_or(0, |font_run| font_run.len);
        let mut missing_glyphs = Vec::new();
        let mut missing_index = 0;
        for (grapheme_start, grapheme) in text.grapheme_indices(true) {
            let grapheme_end = grapheme_start + grapheme.len();
            while missing_text_indices
                .get(missing_index)
                .is_some_and(|text_index| *text_index < grapheme_start)
            {
                missing_index += 1;
            }
            let Some(&text_index) = missing_text_indices.get(missing_index) else {
                break;
            };
            if text_index >= grapheme_end {
                continue;
            }

            while font_run_end <= text_index && font_run_index + 1 < font_runs.len() {
                font_run_index += 1;
                let Some(font_run) = font_runs.get(font_run_index) else {
                    break;
                };
                font_run_end += font_run.len;
            }
            let font_class = self.fallback_font_class(
                font_runs
                    .get(font_run_index)
                    .or_else(|| font_runs.last())
                    .map(|font_run| font_run.font_id),
            );
            missing_glyphs.push(MissingGlyph::new(grapheme.into(), font_class));
            while missing_text_indices
                .get(missing_index)
                .is_some_and(|text_index| *text_index < grapheme_end)
            {
                missing_index += 1;
            }
        }
        missing_glyphs
    }

    fn fallback_font_class(&self, font_id: Option<FontId>) -> FallbackFontClass {
        let Some(loaded_font) = font_id.and_then(|font_id| self.current_font(font_id)) else {
            return FallbackFontClass::Proportional;
        };
        loaded_font.face_info.fallback_class()
    }
}

#[inline(always)]
fn is_paragraph_separator(character: char) -> bool {
    unicode_bidi::bidi_class(character) == unicode_bidi::BidiClass::B
}

fn contains_paragraph_separator(text: &str) -> bool {
    if text
        .bytes()
        .any(|byte| matches!(byte, b'\n' | b'\r' | 0x1c | 0x1d | 0x1e))
    {
        return true;
    }

    !text.is_ascii() && text.chars().any(is_paragraph_separator)
}

fn clip_font_runs(font_runs: &[FontRun], range: Range<usize>) -> SmallVec<[FontRun; 4]> {
    let mut clipped = SmallVec::new();
    let mut offs = 0;
    for run in font_runs {
        let run_start = offs;
        offs += run.len;
        if offs <= range.start {
            continue;
        }
        if run_start >= range.end {
            break;
        }
        let start = run_start.max(range.start);
        let end = offs.min(range.end);
        if start < end {
            clipped.push(FontRun {
                len: end - start,
                font_id: run.font_id,
            });
        }
    }
    clipped
}

#[cfg(feature = "font-kit")]
fn find_best_match(
    font: &Font,
    candidates: &[FontId],
    state: &CosmicTextSystemState,
) -> Result<usize> {
    let candidate_properties = candidates
        .iter()
        .map(|font_id| {
            let database_id = state.loaded_font(*font_id).font.id();
            let face_info = state
                .font_system
                .db()
                .face(database_id)
                .context("font face not found in database")?;
            Ok(face_info_into_properties(face_info))
        })
        .collect::<Result<SmallVec<[_; 4]>>>()?;

    let ix =
        font_kit::matching::find_best_match(&candidate_properties, &font_into_properties(font))
            .context("requested font family contains no font matching the other parameters")?;

    Ok(ix)
}

#[cfg(not(feature = "font-kit"))]
fn find_best_match(
    font: &Font,
    candidates: &[FontId],
    state: &CosmicTextSystemState,
) -> Result<usize> {
    if candidates.is_empty() {
        anyhow::bail!("requested font family contains no font matching the other parameters");
    }
    if candidates.len() == 1 {
        return Ok(0);
    }

    let target_weight = font.weight.0;
    let target_italic = matches!(
        font.style,
        gpui::FontStyle::Italic | gpui::FontStyle::Oblique
    );

    let mut best_index = 0;
    let mut best_score = u32::MAX;

    for (index, font_id) in candidates.iter().enumerate() {
        let face = state.loaded_font(*font_id);
        let stretch_rank = |stretch: Stretch| -> i32 {
            match stretch {
                Stretch::UltraCondensed => 1,
                Stretch::ExtraCondensed => 2,
                Stretch::Condensed => 3,
                Stretch::SemiCondensed => 4,
                Stretch::Normal => 5,
                Stretch::SemiExpanded => 6,
                Stretch::Expanded => 7,
                Stretch::ExtraExpanded => 8,
                Stretch::UltraExpanded => 9,
            }
        };
        // Stretch takes priority over style and weight when matching a face.
        const STRETCH_RANK_PENALTY: u32 = 100_000;
        let stretch_penalty = (stretch_rank(face.stretch) - stretch_rank(Stretch::Normal))
            .unsigned_abs()
            * STRETCH_RANK_PENALTY;
        let is_italic = matches!(
            face.style,
            cosmic_text::Style::Italic | cosmic_text::Style::Oblique
        );
        let style_penalty: u32 = if is_italic == target_italic { 0 } else { 1000 };
        let weight_diff = (face.weight.0 as i32 - target_weight as i32).unsigned_abs();
        let score = stretch_penalty + style_penalty + weight_diff;

        if score < best_score {
            best_score = score;
            best_index = index;
        }
    }

    Ok(best_index)
}

/// one contiguous slice of a `FontRun` that maps to a single slot. `slot` is
/// `None` for the primary font and `Some(ix)` for `fallback_chain[ix]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunSpan {
    start: usize,
    end: usize,
    slot: Option<usize>,
    font_id: FontId,
}

/// walks `text[run_offset..run_offset + run_len]` and groups codepoints into
/// spans. inheriting codepoints stay in the current span so shaping clusters
/// like emoji zwj sequences and combining marks are not torn apart.
fn compute_run_spans(
    text: &str,
    run_offset: usize,
    run_len: usize,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> SmallVec<[RunSpan; 4]> {
    let mut spans = SmallVec::new();
    let run_end = run_offset + run_len;
    if run_end <= run_offset {
        return spans;
    }
    if fallback_chain.is_empty() {
        spans.push(RunSpan {
            start: run_offset,
            end: run_end,
            slot: None,
            font_id: primary,
        });
        return spans;
    }
    let run_text = &text[run_offset..run_end];
    let mut span_start = run_offset;
    let mut span_slot: Option<usize> = None;
    let mut span_font_id = primary;
    for (grapheme_idx, grapheme) in run_text.grapheme_indices(true) {
        let abs = run_offset + grapheme_idx;
        let ch = grapheme.chars().next().unwrap_or('\0');
        let next_slot = pick_covering_slot(ch, span_slot, primary, fallback_chain, covers);
        if next_slot == span_slot {
            continue;
        }
        if abs > span_start {
            spans.push(RunSpan {
                start: span_start,
                end: abs,
                slot: span_slot,
                font_id: span_font_id,
            });
        }
        span_start = abs;
        span_slot = next_slot;
        span_font_id = slot_font_id(next_slot, primary, fallback_chain);
    }
    if span_start < run_end {
        spans.push(RunSpan {
            start: span_start,
            end: run_end,
            slot: span_slot,
            font_id: span_font_id,
        });
    }
    spans
}

fn slot_font_id(
    slot: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
) -> FontId {
    match slot {
        None => primary,
        Some(ix) => fallback_chain[ix].0,
    }
}

fn pick_covering_slot(
    ch: char,
    current: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> Option<usize> {
    if covers(primary, ch) {
        return None;
    }
    let current_id = slot_font_id(current, primary, fallback_chain);
    if covers(current_id, ch) {
        return current;
    }

    fallback_chain
        .iter()
        .position(|(fb_id, _)| covers(*fb_id, ch))
}

fn charmap_covers(loaded_fonts: &[LoadedFont], id: FontId, ch: char) -> bool {
    loaded_fonts
        .get(id.local_index())
        .is_some_and(|LoadedFont { font, charmap, .. }| {
            charmap.is_some_and(|charmap| charmap.map(font, ch).is_some())
        })
}

fn cosmic_font_features(features: &FontFeatures) -> CosmicFontFeatures {
    let mut result = CosmicFontFeatures::new();
    for &(tag, value) in features.tag_value_list() {
        result.set(cosmic_text::FeatureTag::new(&tag.to_bytes()), value);
    }
    result
}

#[cfg(feature = "font-kit")]
fn font_into_properties(font: &gpui::Font) -> font_kit::properties::Properties {
    font_kit::properties::Properties {
        style: match font.style {
            gpui::FontStyle::Normal => font_kit::properties::Style::Normal,
            gpui::FontStyle::Italic => font_kit::properties::Style::Italic,
            gpui::FontStyle::Oblique => font_kit::properties::Style::Oblique,
        },
        weight: font_kit::properties::Weight(font.weight.0),
        stretch: Default::default(),
    }
}

#[cfg(feature = "font-kit")]
fn face_info_into_properties(
    face_info: &cosmic_text::fontdb::FaceInfo,
) -> font_kit::properties::Properties {
    font_kit::properties::Properties {
        style: match face_info.style {
            cosmic_text::Style::Normal => font_kit::properties::Style::Normal,
            cosmic_text::Style::Italic => font_kit::properties::Style::Italic,
            cosmic_text::Style::Oblique => font_kit::properties::Style::Oblique,
        },
        weight: font_kit::properties::Weight(face_info.weight.0.into()),
        stretch: match face_info.stretch {
            cosmic_text::Stretch::Condensed => font_kit::properties::Stretch::CONDENSED,
            cosmic_text::Stretch::Expanded => font_kit::properties::Stretch::EXPANDED,
            cosmic_text::Stretch::ExtraCondensed => font_kit::properties::Stretch::EXTRA_CONDENSED,
            cosmic_text::Stretch::ExtraExpanded => font_kit::properties::Stretch::EXTRA_EXPANDED,
            cosmic_text::Stretch::Normal => font_kit::properties::Stretch::NORMAL,
            cosmic_text::Stretch::SemiCondensed => font_kit::properties::Stretch::SEMI_CONDENSED,
            cosmic_text::Stretch::SemiExpanded => font_kit::properties::Stretch::SEMI_EXPANDED,
            cosmic_text::Stretch::UltraCondensed => font_kit::properties::Stretch::ULTRA_CONDENSED,
            cosmic_text::Stretch::UltraExpanded => font_kit::properties::Stretch::ULTRA_EXPANDED,
        },
    }
}

fn svg_font_covers(font: &CosmicTextFont, index: u32, character: char) -> bool {
    use skrifa::MetadataProvider as _;
    skrifa::FontRef::from_index(font.data(), index)
        .is_ok_and(|font| font.charmap().map(character).is_some())
}

const COLOR_GLYPH_SUPPORT: ColorGlyphSupport = ColorGlyphSupport {
    colr: ColrSupport::Layers,
    bitmaps: ColorBitmapSupport::Drawn,
};

/// The `cmap` subtable a face maps characters to glyphs with: the one HarfRust shapes with.
///
/// Swash's charmap reads only formats 4 and 12, so it maps nothing in a face whose only
/// Unicode subtable is format 13, as in last-resort fonts that draw every character as one
/// glyph. See <https://github.com/dfrg/swash/issues/162>.
///
/// Skrifa's `Charmap` reads format 13 from version 0.50, but cosmic-text 0.19, and its main
/// branch, allow Skrifa 0.40 to 0.44. Once cosmic-text allows 0.50, replace this type with
/// Skrifa's `Charmap`.
#[derive(Clone, Copy, Debug)]
struct Charmap {
    face_index: u32,
    subtable_index: u16,
    encoding: CmapEncoding,
}

/// How a `cmap` subtable encodes characters.
#[derive(Clone, Copy, Debug)]
enum CmapEncoding {
    Unicode,
    /// A symbol font's subtable, which maps U+0000..=U+00FF at U+F000..=U+F0FF.
    Symbol,
}

impl Charmap {
    /// The subtable HarfRust picks for the face at `face_index` of `data`. Faces whose only
    /// subtable is a Mac Roman one map no characters.
    fn of(data: &[u8], face_index: u32) -> Option<Self> {
        let font = FontRef::from_index(data, face_index).ok()?;
        let (subtable_index, record, _) = font.cmap().ok()?.best_subtable()?;
        let encoding = match record.platform_id() {
            PlatformId::Macintosh => return None,
            _ if record.is_symbol() => CmapEncoding::Symbol,
            _ => CmapEncoding::Unicode,
        };
        Some(Self {
            face_index,
            subtable_index,
            encoding,
        })
    }

    /// The glyph `font` draws `character` with, if the subtable maps it.
    fn map(self, font: &CosmicTextFont, character: char) -> Option<GlyphId> {
        let Self {
            face_index,
            subtable_index,
            encoding,
        } = self;
        let font = FontRef::from_index(font.data(), face_index).ok()?;
        let cmap = font.cmap().ok()?;
        let subtable = cmap
            .encoding_records()
            .get(usize::from(subtable_index))?
            .subtable(cmap.offset_data())
            .ok()?;
        let code_point = u32::from(character);
        let glyph_id = subtable
            .map_codepoint(code_point)
            .or_else(|| match encoding {
                CmapEncoding::Symbol if code_point <= 0xFF => {
                    subtable.map_codepoint(0xF000 + code_point)
                }
                CmapEncoding::Symbol | CmapEncoding::Unicode => None,
            })?
            .to_u32();
        (glyph_id != 0).then_some(GlyphId(glyph_id))
    }
}

fn charmap_of(db: &cosmic_text::fontdb::Database, id: cosmic_text::fontdb::ID) -> Option<Charmap> {
    db.with_face_data(id, Charmap::of).flatten()
}

fn font_face_info(db: &cosmic_text::fontdb::Database, id: cosmic_text::fontdb::ID) -> FontFaceInfo {
    db.with_face_data(id, |data, face_index| {
        FontFaceInfo::from_font_data(data, face_index, COLOR_GLYPH_SUPPORT)
    })
    .unwrap_or_default()
}

/// cosmic-text 0.19 appends runs in source order even though each RTL run
/// is shaped in visual order. Repair this before layout assigns positions.
/// Remove this workaround once we use a version of cosmic-text that fixes
/// <https://github.com/pop-os/cosmic-text/issues/564>.
fn order_runs_in_rtl_words(line: &mut ShapeLine) {
    for span in &mut line.spans {
        if !span.level.is_rtl() {
            continue;
        }
        for word in &mut span.words {
            // ShapeSpan reverses each word on RTL lines. Restore that order
            // across runs, keeping glyphs with the same cluster start together.
            if line.rtl {
                word.glyphs.sort_by_key(|glyph| glyph.start);
            } else {
                word.glyphs
                    .sort_by_key(|glyph| std::cmp::Reverse(glyph.start));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    mod locale_epochs {
        use super::*;
        use std::{
            future::Future,
            path::PathBuf,
            sync::atomic::{AtomicUsize, Ordering},
            task::{Context, Poll, Wake, Waker},
        };

        fn wait<T>(future: impl Future<Output = T>) -> T {
            struct ThreadWake(std::thread::Thread);
            impl Wake for ThreadWake {
                fn wake(self: Arc<Self>) {
                    self.0.unpark();
                }
            }
            let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
            let mut context = Context::from_waker(&waker);
            let mut future = std::pin::pin!(future);
            loop {
                match future.as_mut().poll(&mut context) {
                    Poll::Ready(value) => return value,
                    Poll::Pending => std::thread::park(),
                }
            }
        }

        struct Fixture {
            root: PathBuf,
        }
        impl Fixture {
            fn new() -> Result<Self> {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let parent =
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".superpowers/i50-locale");
                std::fs::create_dir_all(&parent)?;
                let root = parent.join(format!(
                    "{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir(&root)?;
                std::fs::write(root.join(".flea-test-sandbox"), b"i50 locale fixture")?;
                std::fs::create_dir(root.join("fonts"))?;
                std::fs::create_dir(root.join("cache"))?;
                std::fs::write(
                    root.join("fonts/primary.ttf"),
                    font("Epoch Latin", false, 0, 0),
                )?;
                let families = ["JP", "KR", "SC", "TC", "HK"];
                let header_len = 12 + families.len() * 4;
                let mut collection = b"ttcf\0\x01\0\0".to_vec();
                collection.extend((families.len() as u32).to_be_bytes());
                let mut faces = Vec::new();
                let mut offset = header_len;
                for (index, family) in families.iter().enumerate() {
                    collection.extend((offset as u32).to_be_bytes());
                    let face = font(
                        &format!("Noto Sans CJK {family}"),
                        true,
                        index as u16,
                        offset,
                    );
                    offset += face.len();
                    faces.push(face);
                }
                for face in faces {
                    collection.extend(face);
                }
                std::fs::write(root.join("fonts/cjk.ttc"), collection)?;
                let fixture = Self { root };
                fixture.preference("default")?;
                Ok(fixture)
            }

            fn preference(&self, preference: &str) -> Result<()> {
                let mut rules = String::new();
                for (family, locale) in [
                    ("JP", "ja"),
                    ("KR", "ko"),
                    ("SC", "zh-cn"),
                    ("TC", "zh-tw"),
                    ("HK", "zh-hk"),
                ] {
                    rules.push_str(&format!("<match target=\"scan\"><test name=\"family\"><string>Noto Sans CJK {family}</string></test><edit name=\"lang\" mode=\"assign\"><string>{locale}</string></edit></match>"));
                }
                if preference != "default" {
                    rules.push_str(&format!("<alias><family>Epoch Latin</family><accept><family>Noto Sans CJK {}</family></accept></alias>", preference.to_uppercase()));
                }
                rules.push_str("<alias><family>Epoch Latin</family><default><family>Noto Sans CJK SC</family></default></alias>");
                std::fs::write(
                    self.root.join("fonts.conf"),
                    format!(
                        "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\"><fontconfig><dir>{}/fonts</dir><cachedir>{}/cache</cachedir>{rules}</fontconfig>",
                        self.root.display(),
                        self.root.display()
                    ),
                )?;
                Ok(())
            }

            fn config(&self, locale: &str) -> TextEpochConfig {
                TextEpochConfig {
                    locale: locale.into(),
                    fonts: vec![gpui::font("Epoch Latin")],
                    text: vec!["m骨".into()],
                    fontconfig_file: Some(self.root.join("fonts.conf")),
                }
            }

            fn prepare(
                &self,
                source: &gpui::TextSystem,
                locale: &str,
            ) -> Result<gpui::PreparedTextEpoch> {
                wait(source.prepare_text_epoch(self.config(locale))?.prepared())
            }
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let parent =
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".superpowers/i50-locale");
                if self.root.is_absolute()
                    && self.root.parent() == Some(parent.as_path())
                    && self.root.join(".flea-test-sandbox").is_file()
                {
                    let _ = std::fs::remove_dir_all(&self.root);
                }
            }
        }

        fn source() -> gpui::TextSystem {
            gpui::TextSystem::new(Arc::new(CosmicTextSystem::new_without_system_fonts(
                "Epoch Latin",
            )))
        }

        fn shape(system: Arc<gpui::TextSystem>) -> gpui::ShapedLine {
            let text: SharedString = "m骨".into();
            let run = gpui::TextRun {
                len: text.len(),
                font: gpui::font("Epoch Latin"),
                color: gpui::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            gpui::WindowTextSystem::new(system).shape_line(text, gpui::px(14.), &[run], None)
        }

        fn assert_face(
            prepared: &gpui::PreparedTextEpoch,
            expected: &str,
            width: f32,
        ) -> Result<()> {
            let line = shape(prepared.text_system().clone());
            assert!(prepared.text_system().accepts_layout(&line));
            assert_eq!(line.runs.len(), 2);
            let han = &line.runs[1];
            assert_eq!(han.glyphs.len(), 1);
            assert_ne!(han.glyphs[0].id.0, 0);
            let id = han.font_id;
            assert_eq!(id.text_epoch(), prepared.token().generation());
            assert_eq!(
                prepared.text_system().font_family_name(id).as_deref(),
                Some(format!("Noto Sans CJK {expected}").as_str())
            );
            let font = prepared.text_system().get_font_for_id(id);
            assert!(
                font.is_none(),
                "fallback identities must not alias the Latin primary"
            );
            let advance = prepared.text_system().advance(id, gpui::px(1000.), '骨')?;
            assert_eq!(
                advance.width,
                gpui::px(width),
                "wrong collection face: {expected}"
            );
            Ok(())
        }

        #[test]
        fn i50_locale_han_face_selection() -> Result<()> {
            let fixture = Fixture::new()?;
            let source = source();
            let lang_before = std::env::var_os("LANG");
            for preference in ["jp", "kr", "sc", "tc", "hk", "default"] {
                fixture.preference(preference)?;
                for (locale, expected, width) in [
                    ("ja_JP.UTF-8", "JP", 1000.),
                    ("ko_KR.UTF-8", "KR", 1100.),
                    ("zh_CN.UTF-8", "SC", 1200.),
                    ("zh_TW.UTF-8", "TC", 1300.),
                    ("zh_HK.UTF-8", "HK", 1400.),
                ] {
                    let prepared = fixture.prepare(&source, locale)?;
                    assert_face(&prepared, expected, width)?;
                }
            }
            assert_eq!(std::env::var_os("LANG"), lang_before);
            Ok(())
        }

        #[test]
        fn i50_locale_preference_reload() -> Result<()> {
            let fixture = Fixture::new()?;
            let source = source();
            for (preference, expected, width) in [
                ("jp", "JP", 1000.),
                ("kr", "KR", 1100.),
                ("sc", "SC", 1200.),
                ("tc", "TC", 1300.),
                ("hk", "HK", 1400.),
                ("default", "SC", 1200.),
            ] {
                fixture.preference(preference)?;
                assert_face(&fixture.prepare(&source, "en_US.UTF-8")?, expected, width)?;
            }
            Ok(())
        }

        #[test]
        fn i50_locale_same_language_font_change() -> Result<()> {
            let fixture = Fixture::new()?;
            fixture.preference("jp")?;
            let first = fixture.prepare(&source(), "en_US.UTF-8")?.commit()?;
            let old = shape(first.clone());
            fixture.preference("tc")?;
            let prepared = fixture.prepare(&first, "en_US.UTF-8")?;
            assert_face(&prepared, "TC", 1300.)?;
            assert!(!prepared.text_system().accepts_layout(&old));
            let window = gpui::WindowTextSystem::new(first.clone());
            let run = gpui::TextRun {
                len: "m骨".len(),
                font: gpui::font("Epoch Latin"),
                color: gpui::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let cached_old = window.shape_line(
                "m骨".into(),
                gpui::px(14.),
                std::slice::from_ref(&run),
                None,
            );
            let wrapper = first.line_wrapper(gpui::font("Epoch Latin"), gpui::px(14.));
            let generation = prepared.token().generation();
            first.install_text_epoch(&prepared)?;
            drop(wrapper);
            std::fs::write(fixture.root.join("fonts.conf"), "invalid after preparation")?;
            let installed = window.shape_line("m骨".into(), gpui::px(14.), &[run], None);
            assert_eq!(first.text_epoch(), generation);
            assert_eq!(
                first.font_family_name(installed.runs[1].font_id).as_deref(),
                Some("Noto Sans CJK TC")
            );
            assert!(!first.accepts_layout(&cached_old));
            assert_ne!(installed.width, cached_old.width);
            assert_eq!(cached_old.width, old.width);
            Ok(())
        }

        #[test]
        fn i50_locale_failure_keeps_complete_epoch() -> Result<()> {
            let fixture = Fixture::new()?;
            assert_busy_install_keeps_old_epoch(&fixture)?;
            let staged = fixture.prepare(&source(), "ja_JP.UTF-8")?;
            let weak = Arc::downgrade(staged.text_system());
            drop(
                staged
                    .text_system()
                    .line_wrapper(gpui::font("Epoch Latin"), gpui::px(14.)),
            );
            drop(staged);
            assert!(
                weak.upgrade().is_none(),
                "staged wrapper pool retained a retired epoch"
            );
            let current = fixture.prepare(&source(), "ja_JP.UTF-8")?.commit()?;
            let before = shape(current.clone());
            for failure in 0..3 {
                let mut config = fixture.config("ko_KR.UTF-8");
                match failure {
                    0 => config.locale = "".into(),
                    1 => config.fontconfig_file = Some(fixture.root.join("absent.conf")),
                    _ => config.fonts = vec![gpui::font("Absent primary")],
                }
                let error = match wait(current.prepare_text_epoch(config)?.prepared()) {
                    std::result::Result::Ok(_) => anyhow::bail!("failure case {failure} prepared"),
                    Err(error) => format!("{error:#}"),
                };
                let expected = [
                    "invalid text locale",
                    "fontconfig configuration could not be loaded",
                    "requested font family contains no font matching the other parameters",
                ][failure];
                assert!(error.contains(expected), "case {failure}: {error}");
                assert_eq!(shape(current.clone()).width, before.width);
                assert!(current.accepts_layout(&before));
            }
            Ok(())
        }

        #[test]
        fn i50_locale_uncovered_held_text_prepares() -> Result<()> {
            let fixture = Fixture::new()?;
            let mut config = fixture.config("ja_JP.UTF-8");
            config.text.push("\u{2068}m\u{2069}".into());
            config.text.push("\u{10ffff}".into());
            let prepared = wait(source().prepare_text_epoch(config)?.prepared())?;
            assert_face(&prepared, "JP", 1000.)?;
            Ok(())
        }

        #[test]
        fn i50_locale_epochs_follow_the_system_rendering_mode() -> Result<()> {
            let fixture = Fixture::new()?;
            let platform = CosmicTextSystem::new_without_system_fonts("Epoch Latin");
            let token = fixture.prepare(&source(), "ja_JP.UTF-8")?.token();
            let epoch = platform.prepare_text_epoch(&fixture.config("ja_JP.UTF-8"), &token)?;
            let font_id = epoch.font_id(&gpui::font("Epoch Latin"))?;
            let recommended = || epoch.recommended_rendering_mode(font_id, gpui::px(14.));

            assert_eq!(recommended(), TextRenderingMode::Subpixel);
            // The desktop's setting arrives at the platform's text system.
            assert!(platform.set_system_rendering_mode(SystemTextRenderingMode::Grayscale));
            assert_eq!(recommended(), TextRenderingMode::Grayscale);
            Ok(())
        }

        #[test]
        fn i50_locale_stale_font_id_fails_softly() -> Result<()> {
            let fixture = Fixture::new()?;
            let current = fixture.prepare(&source(), "ja_JP.UTF-8")?.commit()?;
            let stale = current.resolve_font(&gpui::font("Epoch Latin"));
            let next = fixture.prepare(&current, "ko_KR.UTF-8")?;
            current.install_text_epoch(&next)?;
            assert_ne!(stale.text_epoch(), current.text_epoch());
            assert_eq!(current.ascent(stale, gpui::px(14.)), gpui::px(0.));
            assert_eq!(current.descent(stale, gpui::px(14.)), gpui::px(0.));
            assert!(current.advance(stale, gpui::px(14.), 'm').is_err());
            assert!(
                next.text_system()
                    .advance(
                        current.resolve_font(&gpui::font("Epoch Latin")),
                        gpui::px(14.),
                        'm'
                    )
                    .is_ok()
            );
            Ok(())
        }

        #[test]
        fn i50_locale_fonts_added_during_preparation_rejected() -> Result<()> {
            let fixture = Fixture::new()?;
            let current = fixture.prepare(&source(), "ja_JP.UTF-8")?.commit()?;
            let generation = current.text_epoch();
            let raced = fixture.prepare(&current, "ko_KR.UTF-8")?;
            current.add_fonts(vec![font("Epoch Added", false, 0, 0).into()])?;
            let error = match current.install_text_epoch(&raced) {
                std::result::Result::Ok(()) => {
                    anyhow::bail!("installed an epoch missing added fonts")
                }
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("text fonts changed during preparation"),
                "{error}"
            );
            assert_eq!(current.text_epoch(), generation);
            let error = match raced.commit() {
                std::result::Result::Ok(_) => {
                    anyhow::bail!("committed an epoch missing added fonts")
                }
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("text fonts changed during preparation"),
                "{error}"
            );
            let next = fixture.prepare(&current, "ko_KR.UTF-8")?;
            current.install_text_epoch(&next)?;
            let added = current.resolve_font(&gpui::font("Epoch Added"));
            assert_eq!(
                current.font_family_name(added).as_deref(),
                Some("Epoch Added")
            );
            Ok(())
        }

        #[test]
        fn i50_locale_stale_missing_glyph_report() -> Result<()> {
            let system = CosmicTextSystem::new_without_system_fonts("Epoch Latin");
            system.add_fonts(vec![font("Epoch Latin", false, 0, 0).into()])?;
            let current = system.font_id(&gpui::font("Epoch Latin"))?;
            let stale = FontId::for_text_epoch(current.local_index(), current.text_epoch() + 7)?;
            assert!(system.advance(current, GlyphId(1)).is_ok());
            assert!(system.advance(stale, GlyphId(1)).is_err());
            let runs = [FontRun {
                len: "x".len(),
                font_id: stale,
            }];
            let missing = system.missing_glyphs("x", &runs, [0]);
            assert_eq!(missing.len(), 1);
            assert_eq!(missing[0].grapheme(), "x");
            Ok(())
        }

        #[test]
        fn i50_locale_fonts_added_while_preparing_rejected() -> Result<()> {
            let fixture = Fixture::new()?;
            let entered = Arc::new(std::sync::Barrier::new(2));
            let release = Arc::new(std::sync::Barrier::new(2));
            let source = Arc::new(gpui::TextSystem::new(Arc::new(GatedTextSystem {
                entered: entered.clone(),
                release: release.clone(),
                first: std::sync::atomic::AtomicBool::new(false),
                block_names: std::sync::atomic::AtomicBool::new(false),
                block_add: std::sync::atomic::AtomicBool::new(true),
                inner: CosmicTextSystem::new_without_system_fonts("Epoch Latin"),
            })));
            let adder = source.clone();
            let worker = std::thread::spawn(move || {
                adder.add_fonts(vec![font("Epoch Added", false, 0, 0).into()])
            });
            entered.wait();
            let raced = fixture.prepare(&source, "ja_JP.UTF-8");
            release.wait();
            worker.join().unwrap()?;
            let error = match source.install_text_epoch(&raced?) {
                std::result::Result::Ok(()) => {
                    anyhow::bail!("installed an epoch missing fonts added while preparing")
                }
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("text fonts changed during preparation"),
                "{error}"
            );
            Ok(())
        }

        #[test]
        fn i50_locale_commit_during_font_add_rejected() -> Result<()> {
            let fixture = Fixture::new()?;
            let entered = Arc::new(std::sync::Barrier::new(2));
            let release = Arc::new(std::sync::Barrier::new(2));
            let source = Arc::new(gpui::TextSystem::new(Arc::new(GatedTextSystem {
                entered: entered.clone(),
                release: release.clone(),
                first: std::sync::atomic::AtomicBool::new(false),
                block_names: std::sync::atomic::AtomicBool::new(false),
                block_add: std::sync::atomic::AtomicBool::new(true),
                inner: CosmicTextSystem::new_without_system_fonts("Epoch Latin"),
            })));
            let prepared = fixture.prepare(&source, "ja_JP.UTF-8")?;
            let adder = source;
            let worker = std::thread::spawn(move || {
                adder.add_fonts(vec![font("Epoch Added", false, 0, 0).into()])
            });
            entered.wait();
            let committed = prepared.commit();
            release.wait();
            worker.join().unwrap()?;
            let error = match committed {
                std::result::Result::Ok(_) => {
                    anyhow::bail!("committed an epoch while fonts were being added")
                }
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("text fonts changed during preparation"),
                "{error}"
            );
            Ok(())
        }

        struct GatedTextSystem {
            entered: Arc<std::sync::Barrier>,
            release: Arc<std::sync::Barrier>,
            first: std::sync::atomic::AtomicBool,
            block_names: std::sync::atomic::AtomicBool,
            block_add: std::sync::atomic::AtomicBool,
            inner: CosmicTextSystem,
        }

        impl PlatformTextSystem for GatedTextSystem {
            fn prepare_text_epoch(
                &self,
                config: &TextEpochConfig,
                token: &TextEpochToken,
            ) -> Result<Arc<dyn PlatformTextSystem>> {
                if self.first.swap(false, Ordering::AcqRel) {
                    self.entered.wait();
                    self.release.wait();
                }
                self.inner.prepare_text_epoch(config, token)
            }
            fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
                if self.block_add.swap(false, Ordering::AcqRel) {
                    self.entered.wait();
                    self.release.wait();
                }
                self.inner.add_fonts(fonts)
            }
            fn all_font_names(&self) -> Vec<String> {
                if self.block_names.swap(false, Ordering::AcqRel) {
                    self.entered.wait();
                    self.release.wait();
                }
                self.inner.all_font_names()
            }
            fn font_id(&self, font: &Font) -> Result<FontId> {
                self.inner.font_id(font)
            }
            fn font_metrics(&self, id: FontId) -> FontMetrics {
                self.inner.font_metrics(id)
            }
            fn typographic_bounds(&self, id: FontId, glyph: GlyphId) -> Result<Bounds<f32>> {
                self.inner.typographic_bounds(id, glyph)
            }
            fn advance(&self, id: FontId, glyph: GlyphId) -> Result<Size<f32>> {
                self.inner.advance(id, glyph)
            }
            fn glyph_for_char(&self, id: FontId, ch: char) -> Option<GlyphId> {
                self.inner.glyph_for_char(id, ch)
            }
            fn glyph_raster_bounds(
                &self,
                params: &RenderGlyphParams,
            ) -> Result<Bounds<DevicePixels>> {
                self.inner.glyph_raster_bounds(params)
            }
            fn rasterize_glyph(
                &self,
                params: &RenderGlyphParams,
                bounds: Bounds<DevicePixels>,
            ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
                self.inner.rasterize_glyph(params, bounds)
            }
            fn layout_line(&self, text: &str, size: Pixels, runs: &[FontRun]) -> LineLayout {
                self.inner.layout_line(text, size, runs)
            }
            fn recommended_rendering_mode(&self, id: FontId, size: Pixels) -> TextRenderingMode {
                self.inner.recommended_rendering_mode(id, size)
            }
        }

        fn assert_busy_install_keeps_old_epoch(fixture: &Fixture) -> Result<()> {
            let entered = Arc::new(std::sync::Barrier::new(2));
            let release = Arc::new(std::sync::Barrier::new(2));
            let platform = Arc::new(GatedTextSystem {
                entered: entered.clone(),
                release: release.clone(),
                first: std::sync::atomic::AtomicBool::new(false),
                block_names: std::sync::atomic::AtomicBool::new(false),
                block_add: std::sync::atomic::AtomicBool::new(false),
                inner: CosmicTextSystem::new_without_system_fonts("Epoch Latin"),
            });
            let source = Arc::new(gpui::TextSystem::new(platform.clone()));
            let prepared = fixture.prepare(&source, "ja_JP.UTF-8")?;
            platform.block_names.store(true, Ordering::Release);
            let reader = source.clone();
            let worker = std::thread::spawn(move || reader.all_font_names());
            entered.wait();
            let result = source.install_text_epoch(&prepared);
            let unchanged = source.text_epoch() == 0;
            release.wait();
            worker.join().unwrap();
            assert!(result.is_err() && unchanged);
            source.install_text_epoch(&prepared)?;
            assert_eq!(source.text_epoch(), prepared.token().generation());
            assert_face(&prepared, "JP", 1000.)?;
            Ok(())
        }

        fn assert_pending_work_cancelled(fixture: &Fixture) -> Result<()> {
            let entered = Arc::new(std::sync::Barrier::new(2));
            let release = Arc::new(std::sync::Barrier::new(2));
            let source = gpui::TextSystem::new(Arc::new(GatedTextSystem {
                entered: entered.clone(),
                release: release.clone(),
                first: std::sync::atomic::AtomicBool::new(true),
                block_names: std::sync::atomic::AtomicBool::new(false),
                block_add: std::sync::atomic::AtomicBool::new(false),
                inner: CosmicTextSystem::new_without_system_fonts("Epoch Latin"),
            }));
            let running = source.prepare_text_epoch(fixture.config("ja_JP.UTF-8"))?;
            entered.wait();
            let pending = source.prepare_text_epoch(fixture.config("zh_CN.UTF-8"))?;
            let newest = source.prepare_text_epoch(fixture.config("ko_KR.UTF-8"))?;
            let running_stale = !running.token().is_current();
            let pending_stale = !pending.token().is_current();
            release.wait();
            assert!(running_stale && pending_stale);
            assert!(wait(running.prepared()).is_err());
            assert!(wait(pending.prepared()).is_err());
            assert_face(&wait(newest.prepared())?, "KR", 1100.)?;
            Ok(())
        }

        #[test]
        fn i50_locale_epoch_stale_shape_rejected() -> Result<()> {
            use gpui::{AtlasKey, HeadlessAtlas, PlatformAtlas};
            let fixture = Fixture::new()?;
            assert_pending_work_cancelled(&fixture)?;
            let source = source();
            let old = fixture.prepare(&source, "ja_JP.UTF-8")?;
            let old_line = shape(old.text_system().clone());
            let next = fixture.prepare(&source, "ko_KR.UTF-8")?;
            assert!(!old.token().is_current());
            assert!(old.commit().is_err());
            assert!(!next.text_system().accepts_layout(&old_line));
            let new_line = shape(next.text_system().clone());
            let params = |id| RenderGlyphParams {
                font_id: id,
                glyph_id: GlyphId(2),
                font_size: gpui::px(14.),
                subpixel_variant: gpui::point(0, 0),
                scale_factor: 1.,
                is_emoji: false,
                subpixel_rendering: false,
                dilation: 0,
            };
            let atlas = HeadlessAtlas::default();
            let old_key = AtlasKey::Glyph(params(old_line.runs[1].font_id));
            let new_key = AtlasKey::Glyph(params(new_line.runs[1].font_id));
            let mut build = || {
                Ok(Some((
                    gpui::size(gpui::DevicePixels(1), gpui::DevicePixels(1)),
                    Cow::Borrowed(&[255u8][..]),
                )))
            };
            assert!(
                atlas
                    .get_or_insert_with(old_key.clone(), &mut build)?
                    .is_some()
            );
            let before = atlas.generation();
            assert!(atlas.get_or_insert_with(new_key, &mut build)?.is_some());
            assert_ne!(atlas.generation(), before);
            assert!(!atlas.contains(&old_key));
            assert!(atlas.get_or_insert_with(old_key, &mut build).is_err());
            let task = source.prepare_text_epoch(fixture.config("en_US.UTF-8"))?;
            let cancelled = task.token();
            drop(task);
            assert!(!cancelled.is_current());
            Ok(())
        }

        fn font(family: &str, han: bool, variant: u16, base: usize) -> Vec<u8> {
            fn u16_at(bytes: &mut [u8], offset: usize, value: u16) {
                bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
            }
            fn u32_at(bytes: &mut [u8], offset: usize, value: u32) {
                bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
            }
            let mut tables = std::collections::BTreeMap::<[u8; 4], Vec<u8>>::new();
            let mut head = vec![0; 54];
            u32_at(&mut head, 0, 0x10000);
            u32_at(&mut head, 12, 0x5f0f3cf5);
            u16_at(&mut head, 18, 1000);
            u16_at(&mut head, 40, 600);
            u16_at(&mut head, 42, 800);
            tables.insert(*b"head", head);
            let mut hhea = vec![0; 36];
            u32_at(&mut hhea, 0, 0x10000);
            u16_at(&mut hhea, 4, 800);
            u16_at(&mut hhea, 6, (-200i16) as u16);
            u16_at(&mut hhea, 10, 1400);
            u16_at(&mut hhea, 34, 3);
            tables.insert(*b"hhea", hhea);
            let mut maxp = vec![0; 6];
            u32_at(&mut maxp, 0, 0x5000);
            u16_at(&mut maxp, 4, 3);
            tables.insert(*b"maxp", maxp);
            let mut metrics = Vec::new();
            for advance in [500, 600, 1000 + variant * 100] {
                metrics.extend(advance.to_be_bytes());
                metrics.extend(0u16.to_be_bytes());
            }
            tables.insert(*b"hmtx", metrics);
            let groups = if han { 2 } else { 1 };
            let mut cmap = vec![0; 12 + 16 + groups * 12];
            u16_at(&mut cmap, 2, 1);
            u16_at(&mut cmap, 4, 3);
            u16_at(&mut cmap, 6, 10);
            u32_at(&mut cmap, 8, 12);
            u16_at(&mut cmap, 12, 12);
            u32_at(&mut cmap, 16, (16 + groups * 12) as u32);
            u32_at(&mut cmap, 24, groups as u32);
            for (index, cp) in [109, 0x9aa8].iter().take(groups).enumerate() {
                let start = 28 + index * 12;
                u32_at(&mut cmap, start, *cp);
                u32_at(&mut cmap, start + 4, *cp);
                u32_at(&mut cmap, start + 8, index as u32 + 1);
            }
            tables.insert(*b"cmap", cmap);
            let mut names = Vec::new();
            let mut records = Vec::new();
            for (id, value) in [
                (1, family.to_owned()),
                (2, "Regular".into()),
                (4, family.to_owned()),
                (6, family.replace(' ', "")),
                (16, family.to_owned()),
            ] {
                let start = names.len();
                for unit in value.encode_utf16() {
                    names.extend(unit.to_be_bytes());
                }
                for value in [
                    3u16,
                    1,
                    0x409,
                    id,
                    (names.len() - start) as u16,
                    start as u16,
                ] {
                    records.extend(value.to_be_bytes());
                }
            }
            let mut name = vec![0; 6];
            u16_at(&mut name, 2, 5);
            u16_at(&mut name, 4, 66);
            name.extend(records);
            name.extend(names);
            tables.insert(*b"name", name);
            let mut post = vec![0; 32];
            u32_at(&mut post, 0, 0x30000);
            tables.insert(*b"post", post);
            let mut os2 = vec![0; 96];
            u16_at(&mut os2, 0, 4);
            u16_at(&mut os2, 2, 600);
            u16_at(&mut os2, 4, 400);
            u16_at(&mut os2, 6, 5);
            u16_at(&mut os2, 62, 0x40);
            u16_at(&mut os2, 64, 109);
            u16_at(&mut os2, 66, if han { 0x9aa8 } else { 109 });
            u16_at(&mut os2, 68, 800);
            u16_at(&mut os2, 70, (-200i16) as u16);
            u16_at(&mut os2, 74, 800);
            u16_at(&mut os2, 76, 200);
            tables.insert(*b"OS/2", os2);
            let mut glyf = Vec::new();
            for _ in 0..3 {
                let mut glyph = vec![0; 36];
                u16_at(&mut glyph, 0, 1);
                u16_at(&mut glyph, 6, 500);
                u16_at(&mut glyph, 8, 700);
                u16_at(&mut glyph, 10, 3);
                glyph[14..18].fill(1);
                for (index, delta) in [0i16, 500, 0, -500, 0, 0, 700, 0].iter().enumerate() {
                    u16_at(&mut glyph, 18 + index * 2, *delta as u16);
                }
                glyf.extend(glyph);
            }
            tables.insert(*b"glyf", glyf);
            let mut loca = Vec::new();
            for offset in [0u16, 18, 36, 54] {
                loca.extend(offset.to_be_bytes());
            }
            tables.insert(*b"loca", loca);
            let count = tables.len();
            let mut output = vec![0; 12 + count * 16];
            u32_at(&mut output, 0, 0x10000);
            u16_at(&mut output, 4, count as u16);
            u16_at(&mut output, 6, 128);
            u16_at(&mut output, 8, 3);
            u16_at(&mut output, 10, count as u16 * 16 - 128);
            for (index, (tag, mut data)) in tables.into_iter().enumerate() {
                let length = data.len();
                while data.len() % 4 != 0 {
                    data.push(0);
                }
                let checksum = data
                    .chunks_exact(4)
                    .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()))
                    .fold(0u32, u32::wrapping_add);
                let record = 12 + index * 16;
                output[record..record + 4].copy_from_slice(&tag);
                u32_at(&mut output, record + 4, checksum);
                let offset = base + output.len();
                u32_at(&mut output, record + 8, offset as u32);
                u32_at(&mut output, record + 12, length as u32);
                output.extend(data);
            }
            output
        }
    }
    use super::*;

    #[cfg(feature = "test-support")]
    use std::{cell::RefCell, rc::Rc};
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn all_font_names_tracks_available_families() -> Result<()> {
        let text_system = gpui::TextSystem::new(Arc::new(
            CosmicTextSystem::new_without_system_fonts("IBM Plex Sans"),
        ));
        assert!(text_system.all_font_names().is_empty());

        text_system.add_fonts(vec![Cow::Borrowed(include_bytes!(
            "../../../assets/fonts/lilex/Lilex-Regular.ttf"
        ))])?;
        assert_eq!(text_system.all_font_names(), ["Lilex"]);

        text_system.add_fonts(vec![
            Cow::Borrowed(IBM_PLEX),
            Cow::Borrowed(include_bytes!("../../../assets/fonts/lilex/Lilex-Bold.ttf")),
        ])?;
        assert_eq!(text_system.all_font_names(), ["IBM Plex Sans", "Lilex"]);
        Ok(())
    }

    #[test]
    fn color_glyph_support_is_detected_from_tables() -> Result<()> {
        let platform_text_system = Arc::new(CosmicTextSystem::new_without_system_fonts("Lilex"));
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system.clone()));
        text_system.add_fonts(vec![
            Cow::Borrowed(LILEX),
            Cow::Borrowed(include_bytes!("../../gpui/test_fonts/GpuiTestColor.ttf")),
        ])?;

        let color_id = platform_text_system.font_id(&gpui::font("GpuiTestColor"))?;
        let layout = platform_text_system.layout_line(
            "Am",
            gpui::px(16.0),
            &[gpui::FontRun {
                font_id: color_id,
                len: 2,
            }],
        );
        let glyphs = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .collect::<Vec<_>>();
        // The fixture maps 'm' to glyph 3, not to a variation selector.
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.id.0).collect::<Vec<_>>(),
            [1, 3]
        );
        assert!(glyphs[0].is_emoji);
        assert!(!glyphs[1].is_emoji);

        let bounds = |glyph_id| {
            platform_text_system.glyph_raster_bounds(&RenderGlyphParams {
                font_id: color_id,
                glyph_id: GlyphId(glyph_id),
                font_size: gpui::px(16.0),
                subpixel_variant: Default::default(),
                scale_factor: 1.0,
                is_emoji: true,
                subpixel_rendering: false,
                dilation: 0,
            })
        };
        assert!(!bounds(1)?.is_zero());
        assert!(bounds(3)?.is_zero());

        Ok(())
    }

    fn fid(i: usize) -> FontId {
        FontId(i)
    }

    fn chain(ids: &[usize]) -> SmallVec<[(FontId, SharedString); 4]> {
        ids.iter()
            .map(|&i| (fid(i), SharedString::from(format!("fb{i}"))))
            .collect()
    }

    fn span(start: usize, end: usize, slot: Option<usize>, font_id: FontId) -> RunSpan {
        RunSpan {
            start,
            end,
            slot,
            font_id,
        }
    }

    const IBM_PLEX: &[u8] =
        include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
    const LILEX: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");

    /// Every code point of `Bidi_Class=B`, each of which starts a new bidi
    /// paragraph and so can split one line into mixed-direction paragraphs.
    const SEPARATORS: &[char] = &[
        '\u{000a}', '\u{000d}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}', '\u{2029}',
    ];

    fn text_system() -> Result<CosmicTextSystem> {
        let text_system = CosmicTextSystem::new_without_system_fonts("IBM Plex Sans");
        text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
        Ok(text_system)
    }

    #[test]
    fn system_rendering_mode_reports_changes() -> Result<()> {
        let text_system = text_system()?;
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let recommended = || text_system.recommended_rendering_mode(font_id, gpui::px(14.));

        assert_eq!(recommended(), TextRenderingMode::Subpixel);
        assert!(!text_system.set_system_rendering_mode(SystemTextRenderingMode::Subpixel));
        assert!(text_system.set_system_rendering_mode(SystemTextRenderingMode::Grayscale));
        assert_eq!(recommended(), TextRenderingMode::Grayscale);
        assert!(!text_system.set_system_rendering_mode(SystemTextRenderingMode::Grayscale));
        assert!(text_system.set_system_rendering_mode(SystemTextRenderingMode::Subpixel));
        assert_eq!(recommended(), TextRenderingMode::Subpixel);
        Ok(())
    }

    #[test]
    fn cached_font_resolution_does_not_wait_for_cold_lookups() -> Result<()> {
        for family in ["IBM Plex Sans", "Missing Font"] {
            let platform_text_system = Arc::new(text_system()?);
            let text_system = gpui::TextSystem::new(platform_text_system.clone());
            let cached = gpui::font(family);
            let expected = platform_text_system.font_id(&gpui::font("IBM Plex Sans"))?;
            assert_eq!(text_system.resolve_font(&cached), expected);
            let (sender, receiver) = mpsc::channel();

            thread::scope(|scope| {
                let backend = platform_text_system.0.read();
                let deadline = Instant::now() + Duration::from_secs(5);
                let cold = scope.spawn(|| text_system.resolve_font(&cached.clone().bold()));
                // A pending writer prevents new readers while the first guard is held.
                while platform_text_system.0.try_read().is_some() && Instant::now() < deadline {
                    thread::yield_now();
                }
                let cold_waiting = platform_text_system.0.try_read().is_none();
                let warm = scope.spawn(|| sender.send(text_system.resolve_font(&cached)));
                let result =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                drop(backend);
                let cold_result = cold.join();
                let warm_result = warm.join();

                assert!(cold_waiting);
                assert_eq!(result.expect("cached lookup blocked"), expected);
                assert_eq!(cold_result.expect("cold lookup panicked"), expected);
                warm_result
                    .expect("warm lookup panicked")
                    .expect("receiver dropped");
            });
        }
        Ok(())
    }

    #[test]
    fn adding_fonts_retries_cached_font_failures() -> Result<()> {
        let platform_text_system = Arc::new(CosmicTextSystem::new_without_system_fonts("Lilex"));
        let text_system = gpui::TextSystem::new(platform_text_system.clone());
        text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
        let original_fallback = platform_text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let requests = [
            gpui::Font::default(),
            gpui::font("Lilex"),
            gpui::font("Missing Font"),
        ];
        for requested in &requests {
            assert_eq!(text_system.resolve_font(requested), original_fallback);
        }
        assert_eq!(
            text_system.get_font_for_id(original_fallback),
            Some(gpui::font("IBM Plex Sans"))
        );

        text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;
        for (requested, resolved) in requests.iter().zip([".SystemUIFont", "Lilex", "Lilex"]) {
            let installed = platform_text_system.font_id(&gpui::font(resolved))?;
            assert_ne!(installed, original_fallback);
            assert_eq!(text_system.resolve_font(requested), installed);
        }
        Ok(())
    }

    #[test]
    fn jetbrains_mono_uses_opentype_substitutions_in_ascii_lines() -> Result<()> {
        let bytes = include_bytes!("../testdata/JetBrainsMono-Regular.ttf");
        let system = CosmicTextSystem::new_without_system_fonts("JetBrains Mono");
        system.add_fonts(vec![Cow::Borrowed(bytes)])?;
        let font_id = system.font_id(&gpui::font("JetBrains Mono"))?;
        let state = system.0.read();
        let charmap = state.loaded_font(font_id).font.as_swash().charmap();
        assert_eq!(charmap.map('`'), 1666);
        assert_eq!(charmap.map(':'), 811);
        drop(state);

        for (text, index, expected_id) in
            [("A`", 1, 1703), ("12:34", 2, 832), ("Dec 13 23:58", 9, 832)]
        {
            let layout = system.layout_line(
                text,
                gpui::px(14.),
                &[FontRun {
                    len: text.len(),
                    font_id,
                }],
            );
            let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
            assert_eq!(glyphs.len(), text.len(), "{text}");
            assert_eq!(glyphs[index].index, index, "{text}");
            assert_eq!(glyphs[index].id, GlyphId(expected_id), "{text}");
            if text == "A`" {
                assert_eq!(glyphs[0].id, GlyphId(1));
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "font-kit"))]
    #[test]
    fn slim_font_matching_prefers_normal_stretch_over_style_and_weight() -> Result<()> {
        let bytes = include_bytes!("../testdata/JetBrainsMono-Regular.ttf");
        let system = CosmicTextSystem::new_without_system_fonts("JetBrains Mono");
        system.add_fonts(vec![Cow::Borrowed(bytes)])?;
        let request = gpui::font("JetBrains Mono");
        let normal = system.font_id(&request)?;
        let mut state = system.0.write();
        let condensed = FontId::for_text_epoch(state.loaded_fonts.len(), state.generation)?;
        let normal_face = &state.loaded_fonts[normal.local_index()];
        let condensed_face = LoadedFont {
            font: normal_face.font.clone(),
            features: normal_face.features.clone(),
            face_info: normal_face.face_info.clone(),
            charmap: normal_face.charmap,
            requested_weight: Weight::NORMAL,
            weight_axis: None,
            coords: Vec::new(),
            primary_family_name: normal_face.primary_family_name.clone(),
            stretch: Stretch::Condensed,
            style: Style::Normal,
            weight: Weight::NORMAL,
            user_fallback_chain: normal_face.user_fallback_chain.clone(),
        };
        state.loaded_fonts.push(condensed_face);
        let normal_face = &mut state.loaded_fonts[normal.local_index()];
        normal_face.style = Style::Italic;
        normal_face.weight = Weight::BOLD;
        assert_eq!(find_best_match(&request, &[condensed, normal], &state)?, 1);
        Ok(())
    }

    #[test]
    fn font_data_shares_loaded_bytes_and_refuses_unknown_or_stale_faces() -> Result<()> {
        let bytes = include_bytes!("../testdata/JetBrainsMono-Regular.ttf");
        let system = CosmicTextSystem::new_without_system_fonts("JetBrains Mono");
        system.add_fonts(vec![Cow::Borrowed(bytes)])?;
        let id = system.font_id(&gpui::font("JetBrains Mono"))?;
        let before = system.0.read().loaded_fonts.len();
        let data = system.font_data(id).context("loaded face has data")?;
        {
            let state = system.0.read();
            let loaded = &state.loaded_fonts[id.local_index()].font;
            assert_eq!(data.as_ref().as_ref().as_ptr(), loaded.data().as_ptr());
        }
        assert!(system.font_data(FontId(usize::MAX)).is_none());
        assert!(
            system
                .font_data(FontId::for_text_epoch(before, id.text_epoch())?)
                .is_none()
        );
        assert!(
            system
                .font_data(FontId::for_text_epoch(id.local_index(), 1)?)
                .is_none()
        );
        assert_eq!(system.0.read().loaded_fonts.len(), before);
        drop(system);
        assert_eq!(data.as_ref().as_ref(), bytes);
        Ok(())
    }

    #[test]
    fn font_properties_describe_the_selected_face() -> Result<()> {
        let text_system = text_system()?;
        let regular = gpui::font("IBM Plex Sans");
        let regular_id = text_system.font_id(&regular)?;
        for (weight, style) in [
            (gpui::FontWeight::MEDIUM, gpui::FontStyle::Normal),
            (gpui::FontWeight::BOLD, gpui::FontStyle::Italic),
            (gpui::FontWeight::NORMAL, gpui::FontStyle::Oblique),
        ] {
            let requested = Font {
                weight,
                style,
                ..regular.clone()
            };
            let font_id = text_system.font_id(&requested)?;
            assert_eq!(font_id, regular_id);
            assert_eq!(
                text_system.font_weight_and_style(font_id)?,
                (gpui::FontWeight::NORMAL, gpui::FontStyle::Normal)
            );
        }
        Ok(())
    }

    fn layout_text(text_system: &CosmicTextSystem, text: &str) -> Result<LineLayout> {
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        Ok(text_system.layout_line(text, gpui::px(14.0), &runs))
    }

    #[test]
    fn combining_marks_are_positioned_over_their_base() -> Result<()> {
        let text_system = text_system()?;
        let layout = layout_text(&text_system, "v\u{0304}v")?;
        let glyphs = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .collect::<Vec<_>>();
        assert_eq!(glyphs.len(), 3);
        let base = glyphs[0].position;
        let mark = glyphs[1].position;
        let next = glyphs[2].position;
        assert!(mark.x > base.x);
        assert!(
            mark.x < next.x,
            "combining mark positioned after its base: mark.x={:?}, next.x={:?}",
            mark.x,
            next.x
        );
        Ok(())
    }

    /// Mirrors the original crash: mixed-direction text reaching the shaper
    /// through `shape_text`, which only splits lines on `\n`.
    #[test]
    fn shape_text_with_mixed_direction_paragraphs() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system));
        let window_text_system = gpui::WindowTextSystem::new(text_system);

        let text: SharedString = "first line\n\u{05d0}\u{001c}A".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font("IBM Plex Sans"),
            ..Default::default()
        }];

        let lines = window_text_system.shape_text(text, gpui::px(14.0), &runs, None, None)?;

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].len(), "\u{05d0}\u{001c}A".len());
        assert!(lines[1].width() > Pixels::ZERO);
        Ok(())
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn reports_graphemes_that_exhaust_font_fallback() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let dispatcher = gpui::TestDispatcher::new(0);
        let cx =
            gpui::TestAppContext::build_with_text_system(dispatcher, None, platform_text_system);
        let observed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let observed = observed.clone();
            cx.on_missing_glyphs(move |missing_glyphs, _| {
                observed.borrow_mut().extend_from_slice(missing_glyphs);
            })
        });
        let text: SharedString = "界".into();

        cx.update(|cx| {
            let text_system = gpui::WindowTextSystem::new(cx.text_system().clone());
            let runs = [gpui::TextRun {
                len: text.len(),
                font: gpui::font("IBM Plex Sans"),
                ..Default::default()
            }];
            text_system.shape_line(text, gpui::px(14.0), &runs, None);
        });
        cx.run_until_parked();

        let observed = observed.borrow();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].grapheme(), "界");
        assert_eq!(
            observed[0].font_class(),
            gpui::FallbackFontClass::Proportional
        );
        Ok(())
    }

    #[test]
    fn combines_missing_glyphs_from_one_grapheme() -> Result<()> {
        let text_system = text_system()?;
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let text = "x\u{0301}";
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];

        let missing_glyphs = text_system
            .0
            .read()
            .missing_glyphs(text, &runs, [0, "x".len()]);

        assert_eq!(missing_glyphs.len(), 1);
        assert_eq!(missing_glyphs[0].grapheme(), text);
        Ok(())
    }

    #[test]
    fn adding_fonts_invalidates_cached_line_layouts() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system.clone()));
        let window_text_system = gpui::WindowTextSystem::new(text_system.clone());
        let text: SharedString = "cached text".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font("IBM Plex Sans"),
            ..Default::default()
        }];

        let first_layout = window_text_system.shape_line(text.clone(), gpui::px(14.0), &runs, None);
        let cached_layout =
            window_text_system.shape_line(text.clone(), gpui::px(14.0), &runs, None);
        assert!(std::ptr::eq::<LineLayout>(
            &**first_layout,
            &**cached_layout
        ));
        let loaded_font_count = platform_text_system.0.read().loaded_fonts.len();

        text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;

        let refreshed_layout = window_text_system.shape_line(text, gpui::px(14.0), &runs, None);
        assert!(!std::ptr::eq::<LineLayout>(
            &**first_layout,
            &**refreshed_layout
        ));
        assert_eq!(
            platform_text_system.0.read().loaded_fonts.len(),
            loaded_font_count
        );
        Ok(())
    }

    #[test]
    fn layout_line_with_mixed_direction_paragraphs() -> Result<()> {
        let text_system = text_system()?;

        for separator in SEPARATORS {
            for text in [
                format!("\u{05d0}{separator}A"),
                format!("A{separator}\u{05d0}"),
            ] {
                let layout = layout_text(&text_system, &text)?;

                assert_eq!(layout.len, text.len(), "{text:?}");
                assert!(layout.width > Pixels::ZERO, "{text:?}");
                assert!(
                    layout.runs.iter().any(|run| !run.glyphs.is_empty()),
                    "{text:?}"
                );
            }
        }

        Ok(())
    }

    #[test]
    fn layout_line_with_separators_at_line_edges() -> Result<()> {
        let text_system = text_system()?;

        for text in [
            "\u{001c}",
            "\u{001c}\u{001c}",
            "\u{001c}\u{05d0}",
            "\u{05d0}\u{001c}",
            "\u{05d0}\u{001c}\u{001c}A",
            "\u{001c}\u{05d0}\u{001c}A\u{001c}",
        ] {
            let layout = layout_text(&text_system, text)?;
            assert_eq!(layout.len, text.len(), "{text:?}");
        }

        Ok(())
    }

    /// Glyph indices must stay absolute and positions ordered across segment
    /// boundaries, otherwise cursor placement and hit testing desync. Uses
    /// single-direction text so visual order matches logical order.
    #[test]
    fn layout_line_keeps_indices_and_positions_ordered_across_paragraphs() -> Result<()> {
        let text_system = text_system()?;
        let text = "ab\u{001c}cd\u{2029}ef";
        let layout = layout_text(&text_system, text)?;

        let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
        assert!(!glyphs.is_empty());

        for glyph in &glyphs {
            assert!(glyph.index < text.len(), "{:?}", glyph.index);
            assert!(text.is_char_boundary(glyph.index), "{:?}", glyph.index);
        }
        for pair in glyphs.windows(2) {
            assert!(pair[0].index < pair[1].index);
            assert!(pair[0].position.x <= pair[1].position.x);
        }

        // Every segment contributes width, so the whole line is wider than its
        // leading paragraph alone.
        assert!(layout.width > layout_text(&text_system, "ab")?.width);
        Ok(())
    }

    /// A font run boundary that does not line up with a paragraph boundary must
    /// still be clipped to the right segments.
    #[test]
    fn layout_line_with_font_run_straddling_a_separator() -> Result<()> {
        let text_system = text_system()?;
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let text = "ab\u{001c}\u{05d0}\u{05d1}";

        // The run boundary falls inside the trailing RTL paragraph.
        let runs = [
            FontRun {
                len: "ab\u{001c}\u{05d0}".len(),
                font_id,
            },
            FontRun {
                len: "\u{05d1}".len(),
                font_id,
            },
        ];
        let layout = text_system.layout_line(text, gpui::px(14.0), &runs);

        assert_eq!(layout.len, text.len());
        assert!(layout.width > Pixels::ZERO);
        Ok(())
    }

    /// Lines with no separator take the fast path and must be shaped exactly as
    /// they were before paragraph splitting existed.
    #[test]
    fn layout_line_without_separators_takes_fast_path() -> Result<()> {
        let text_system = text_system()?;

        for text in [
            "hello world",
            "\u{05d0}\u{05d1}\u{05d2}",
            "mixed \u{05d0}\u{05d1}",
        ] {
            assert!(!contains_paragraph_separator(text), "{text:?}");
            let layout = layout_text(&text_system, text)?;
            assert_eq!(layout.len, text.len(), "{text:?}");
            assert!(layout.width > Pixels::ZERO, "{text:?}");
        }

        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn rtl_leading_digits_keep_visual_positions_and_byte_indices() -> Result<()> {
        let platform = CosmicTextSystem::new("DejaVu Sans");
        let font_id = platform
            .font_id(&gpui::font("DejaVu Sans"))
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;

        for word in [
            "\u{05e9}\u{05dc}\u{05d5}\u{05dd}",
            "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
        ] {
            for text in [format!("2024 {word}"), format!("2024 {word} 1987")] {
                let layout = platform.layout_line(
                    &text,
                    gpui::px(20.),
                    &[FontRun {
                        len: text.len(),
                        font_id,
                    }],
                );
                let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
                assert_eq!(layout.len, text.len(), "{text}");
                assert!(
                    glyphs.iter().all(|glyph| {
                        glyph.id.0 != 0
                            && glyph.index < text.len()
                            && text.is_char_boundary(glyph.index)
                    }),
                    "{text}"
                );

                for (index, _) in text.char_indices().filter(|(_, ch)| ch.is_ascii_digit()) {
                    let glyph = glyphs
                        .iter()
                        .find(|glyph| glyph.index == index)
                        .unwrap_or_else(|| panic!("missing digit at {index} in {text}"));
                    assert_eq!(layout.x_for_index(index), glyph.position.x, "{text}");
                    let x = glyph.position.x + gpui::px(0.1);
                    assert_eq!(layout.index_for_x(x), Some(index), "{text}");
                }
                assert!(layout.x_for_index(0) < layout.x_for_index(3), "{text}");
                assert!(layout.x_for_index(5) < layout.x_for_index(0), "{text}");
                if let Some(trailing) = text.find("1987") {
                    assert!(
                        layout.x_for_index(trailing) < layout.x_for_index(trailing + 3),
                        "{text}"
                    );
                    assert!(
                        layout.x_for_index(trailing + 3) < layout.x_for_index(5),
                        "{text}"
                    );
                }
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn rtl_shape_text_digit_carets_use_the_row_origin() -> Result<()> {
        use gpui::{TextRun, TextSystem, WindowTextSystem, point, px};

        let platform = Arc::new(CosmicTextSystem::new("DejaVu Sans"));
        let font = gpui::font("DejaVu Sans");
        platform
            .font_id(&font)
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform)));
        let font_size = px(20.);
        let line_height = px(24.);
        let mut edge_misses = Vec::new();
        for (script, word) in [
            ("Hebrew", "\u{05e9}\u{05dc}\u{05d5}\u{05dd}"),
            ("Arabic", "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}"),
        ] {
            let text = format!("2024 {word} 1987");
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                ..Default::default()
            };
            let runs = std::slice::from_ref(&run);
            let layout = text_system.layout_line(text.as_str(), font_size, runs, None);
            let width = layout.width;
            let trailing = text.find("1987").unwrap();
            for wrap_width in [None, Some(width + px(1.)), Some(width - px(1.))] {
                let lines = text_system.shape_text(
                    text.clone().into(),
                    font_size,
                    runs,
                    wrap_width,
                    None,
                )?;
                let line = &lines[0];
                let wrapped = wrap_width.is_some_and(|wrap_width| wrap_width < width);
                assert_eq!(line.wrap_boundaries().len(), usize::from(wrapped));
                if let [boundary] = line.wrap_boundaries() {
                    assert_eq!(
                        line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index,
                        trailing
                    );
                }
                let leading = line.position_for_index(0, line_height).unwrap();
                let word_start = line.position_for_index(5, line_height).unwrap();
                assert!(
                    leading.x > word_start.x && leading.x > Pixels::ZERO,
                    "{text}"
                );

                if !wrapped {
                    use std::result::Result::Ok;

                    let left = line.position_for_index(trailing, line_height).unwrap();
                    let right = line.position_for_index(3, line_height).unwrap();
                    // The last leading digit has the rightmost directional caret.
                    for (position, expected_layout, expected_line) in [
                        (left, trailing, Ok(trailing)),
                        (point(Pixels::ZERO, left.y), trailing, Ok(trailing)),
                        (point(right.x + px(0.1), right.y), 3, Ok(3)),
                        (point(width - px(0.1), right.y), text.len(), Ok(3)),
                        (point(width, right.y), text.len(), Err(3)),
                        (point(width + px(0.1), right.y), text.len(), Err(3)),
                    ] {
                        let layout_hit = layout.closest_index_for_x(position.x);
                        let line_hit = line.closest_index_for_position(position, line_height);
                        if layout_hit != expected_layout || line_hit != expected_line {
                            edge_misses.push(format!(
                                "{script}, width {wrap_width:?}, x {:?}: layout {layout_hit}, expected {expected_layout}, line {line_hit:?}, expected {expected_line:?}",
                                position.x
                            ));
                        }
                    }
                }

                for index in [0, 5, trailing + usize::from(wrapped)] {
                    let caret = line.position_for_index(index, line_height).unwrap();
                    assert!(caret.x >= Pixels::ZERO && caret.x <= line.width(), "{text}");
                    let row_y = if wrapped && index > trailing {
                        line_height
                    } else {
                        Pixels::ZERO
                    };
                    assert_eq!(caret.y, row_y, "{text}");
                    // RTL carets sit on the right edge of their glyph.
                    let dx = if index == 5 {
                        assert_eq!(
                            line.closest_index_for_position(
                                point(caret.x + px(0.1), caret.y),
                                line_height
                            ),
                            std::result::Result::Ok(index)
                        );
                        px(-0.1)
                    } else {
                        px(0.1)
                    };
                    assert_eq!(
                        line.index_for_position(point(caret.x + dx, caret.y), line_height),
                        std::result::Result::Ok(index),
                        "{text}, width {wrap_width:?}"
                    );
                }
            }
        }
        assert!(edge_misses.is_empty(), "{}", edge_misses.join("\n"));
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn rtl_font_lookup_follows_logical_indices() -> Result<()> {
        let platform = CosmicTextSystem::new("DejaVu Sans");
        let first = platform.font_id(&gpui::font("DejaVu Sans"))?;
        let second = platform.font_id(&gpui::Font {
            weight: gpui::FontWeight::BOLD,
            ..gpui::font("DejaVu Sans")
        })?;
        assert_ne!(first, second);
        let shape = |text: &str, font_id| {
            platform.layout_line(
                text,
                gpui::px(20.),
                &[FontRun {
                    len: text.len(),
                    font_id,
                }],
            )
        };
        // Shape the two faces independently, then place the letters in RTL paint order.
        let mut layout = shape("\u{05d1}", second);
        let mut right = shape("\u{05d0}", first);
        layout.runs[0].glyphs.translate(right.len, Pixels::ZERO);
        right.runs[0].glyphs.translate(0, layout.width);
        layout.runs.append(&mut right.runs);
        layout.width += right.width;
        layout.len += right.len;
        let glyphs: Vec<_> = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| (glyph.index, run.font_id)))
            .collect();
        assert_eq!(glyphs, [(2, second), (0, first)], "{layout:?}");
        for (index, font_id) in [(0, first), (1, second), (2, second)] {
            assert_eq!(
                layout.font_id_for_index(index),
                Some(font_id),
                "byte {index}"
            );
            let run = layout
                .runs
                .iter()
                .find(|run| run.font_id == font_id)
                .unwrap();
            assert_eq!(layout.x_for_index(index), run.glyphs[0].position.x);
        }
        assert_eq!(layout.font_id_for_index(4), None);

        let layout = platform.layout_line(
            "\u{05d0} \u{05d1}",
            gpui::px(20.),
            &[
                FontRun {
                    len: 3,
                    font_id: first,
                },
                FontRun {
                    len: 2,
                    font_id: second,
                },
            ],
        );
        assert!(layout.x_for_index(0) > layout.x_for_index(3));
        assert_eq!(layout.font_id_for_index(0), Some(first));
        assert_eq!(layout.font_id_for_index(3), Some(second));
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn wrapped_rtl_rows_keep_digit_carets() -> Result<()> {
        use gpui::{TextRun, TextSystem, WindowTextSystem, point, px};

        let platform = Arc::new(CosmicTextSystem::new("DejaVu Sans"));
        let font = gpui::font("DejaVu Sans");
        platform
            .font_id(&font)
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform)));
        let font_size = px(20.);
        let line_height = px(24.);
        for (first, second) in [
            (
                "2024 \u{05e9}\u{05dc}\u{05d5}\u{05dd} ",
                "1987 \u{05e2}\u{05d5}\u{05dc}\u{05dd}",
            ),
            (
                "2024 \u{0645}\u{0631}\u{062d}\u{0628}\u{0627} ",
                "1987 \u{0628}\u{0643}\u{0645}",
            ),
        ] {
            let text = format!("{first}{second}");
            let run_for = |text: &str| TextRun {
                len: text.len(),
                font: font.clone(),
                ..Default::default()
            };
            let width_for = |text: &str| {
                text_system
                    .layout_line(text, font_size, &[run_for(text)], None)
                    .width
            };
            let width = width_for(first).max(width_for(second)) + px(0.1);
            let lines = text_system.shape_text(
                text.clone().into(),
                font_size,
                &[run_for(&text)],
                Some(width),
                None,
            )?;
            let line = &lines[0];
            let [boundary] = line.wrap_boundaries() else {
                panic!("expected two rows for {text}");
            };
            assert_eq!(
                line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index,
                first.len(),
                "{text}",
            );
            for (start, y) in [(0, Pixels::ZERO), (first.len(), line_height)] {
                // A wrap boundary itself has its caret on the preceding row.
                for index in start + 1..start + 4 {
                    let caret = line.position_for_index(index, line_height).unwrap();
                    assert_eq!(caret.y, y, "{text}");
                    let hit = point(caret.x + px(0.1), caret.y);
                    assert_eq!(
                        line.index_for_position(hit, line_height).ok(),
                        Some(index),
                        "{text}"
                    );
                }
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn wrapped_bidi_rows_keep_logical_order() -> Result<()> {
        use gpui::{TextRun, TextSystem, WindowTextSystem, point, px};

        let platform = Arc::new(CosmicTextSystem::new("DejaVu Sans"));
        let font = gpui::font("DejaVu Sans");
        // DejaVu Sans covers Arabic and Hebrew; a host without it fails here instead of skipping.
        platform
            .font_id(&font)
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform)));
        let font_size = px(20.);
        let line_height = px(24.);

        for (first, second, latin, rtl_word) in [
            ("مرحبا بكم ", "أهلا وسهلا", None, "أهلا"),
            ("שלום חברים ", "בוקר טוב", None, "בוקר"),
            ("مرحبا بالعالم ", "GPUI42 هنا", Some("GPUI42"), "هنا"),
        ] {
            let text = format!("{first}{second}");
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                ..Default::default()
            };
            let width_for = |text: &str| {
                text_system
                    .layout_line(
                        text,
                        font_size,
                        &[TextRun {
                            len: text.len(),
                            ..run.clone()
                        }],
                        None,
                    )
                    .width
            };
            let width = width_for(first).max(width_for(second)) + px(0.1);
            let layout = text_system.shape_text(
                text.clone().into(),
                font_size,
                std::slice::from_ref(&run),
                Some(width),
                None,
            )?;
            let line = &layout[0];
            assert_eq!(line.wrap_boundaries().len(), 1, "{text}");
            let position = |index| line.position_for_index(index, line_height).unwrap();
            let boundary = line.wrap_boundaries()[0];
            assert_eq!(
                line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index,
                first.len()
            );
            assert_eq!(position(0).y, px(0.), "{text}");
            // The boundary index draws at the end of the first row, as without bidi text.
            assert_eq!(position(first.len()).y, px(0.), "{text}");
            let second_start = first.len() + second.chars().next().unwrap().len_utf8();
            assert_eq!(position(second_start).y, line_height, "{text}");
            let last_char = text.char_indices().next_back().unwrap().0;
            assert_eq!(position(last_char).y, line_height, "{text}");
            assert!(
                position(0).x > position(first.find(' ').unwrap() + 1).x,
                "{text}"
            );
            let left = line
                .index_for_position(point(px(0.5), px(1.)), line_height)
                .unwrap();
            assert!(left > 0 && left < first.len(), "{text}");
            if let Some(latin) = latin {
                assert!(position(second_start).x < position(first.len() + latin.len() - 1).x);
                assert!(position(second_start).x > position(text.find(rtl_word).unwrap()).x);
            } else {
                assert!(position(second_start).x > position(last_char).x, "{text}");
            }

            let clamped = text_system.shape_text(
                text.into(),
                font_size,
                std::slice::from_ref(&run),
                Some(width),
                Some(1),
            )?;
            assert!(clamped[0].wrap_boundaries().is_empty());
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn wrapped_bidi_row_ends_follow_text_direction() -> Result<()> {
        use gpui::{TextRun, TextSystem, WindowTextSystem, point, px};

        let platform = Arc::new(CosmicTextSystem::new("DejaVu Sans"));
        let font = gpui::font("DejaVu Sans");
        platform
            .font_id(&font)
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform)));
        let font_size = px(20.);
        let line_height = px(24.);

        // The last row's direction decides its end caret and which index each edge hit returns.
        for (first, second, last_rtl) in [
            ("hello שלום ", "world", false),
            ("שלום hello ", "עולם", true),
            ("hello ", "שלום", true),
        ] {
            let text = format!("{first}{second}");
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                ..Default::default()
            };
            let width_for = |text: &str| {
                let runs = [TextRun {
                    len: text.len(),
                    ..run.clone()
                }];
                text_system.layout_line(text, font_size, &runs, None).width
            };
            let width = width_for(first).max(width_for(second)) + px(0.1);
            let layout = text_system.shape_text(
                text.clone().into(),
                font_size,
                &[run],
                Some(width),
                None,
            )?;
            let line = &layout[0];
            assert_eq!(line.wrap_boundaries().len(), 1, "{text}");
            let position = |index| line.position_for_index(index, line_height).unwrap();
            let last = text.char_indices().last().unwrap().0;
            let (end, before) = (position(text.len()), position(last));
            assert_eq!(end.y, line_height, "{text}");
            if last_rtl {
                assert!(end.x < before.x, "{text}");
            } else {
                assert!(end.x > before.x, "{text}");
            }

            let row = line_height + px(1.);
            let hit = |x| line.index_for_position(point(px(x), row), line_height);
            let (left, right) = if last_rtl {
                (text.len(), first.len())
            } else {
                (first.len(), text.len())
            };
            assert_eq!(hit(-1.), Err(left), "{text}");
            assert_eq!(hit(10_000.), Err(right), "{text}");
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "font-kit"))]
    #[test]
    fn trailing_zero_width_space_stays_on_the_last_row() -> Result<()> {
        let platform = Arc::new(CosmicTextSystem::new("DejaVu Sans"));
        let font = gpui::font("DejaVu Sans");
        platform
            .font_id(&font)
            .context("DejaVu Sans is required; install fonts-dejavu-core")?;
        let text_system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(platform)));
        let text: SharedString = "Warning: this will delete files\u{200b}".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font,
            ..Default::default()
        }];
        let lines = text_system.shape_text(text, gpui::px(14.), &runs, Some(gpui::px(4.)), None)?;
        let line = &lines[0];
        for boundary in line.wrap_boundaries() {
            let glyph = &line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix];
            assert_ne!(&line.text[glyph.index..], "\u{200b}");
        }
        let last_row = gpui::px(20.) * line.wrap_boundaries().len();
        assert!(
            line.index_for_position(gpui::point(gpui::px(100.), last_row), gpui::px(20.))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn paragraph_separator_detection() {
        for separator in SEPARATORS {
            assert!(is_paragraph_separator(*separator), "{separator:?}");
            assert!(contains_paragraph_separator(&format!("a{separator}b")));
        }

        for text in [
            "",
            "plain ascii",
            "\u{05d0}",
            "tab\there",
            "emoji \u{1f600}",
        ] {
            assert!(!contains_paragraph_separator(text), "{text:?}");
        }
    }

    #[test]
    fn font_runs_are_clipped_to_segment() {
        let runs = [
            FontRun {
                len: 3,
                font_id: fid(1),
            },
            FontRun {
                len: 4,
                font_id: fid(2),
            },
        ];

        assert_eq!(clip_font_runs(&runs, 0..7).as_slice(), &runs);
        assert_eq!(
            clip_font_runs(&runs, 2..5).as_slice(),
            &[
                FontRun {
                    len: 1,
                    font_id: fid(1)
                },
                FontRun {
                    len: 2,
                    font_id: fid(2)
                },
            ]
        );
        assert_eq!(
            clip_font_runs(&runs, 3..7).as_slice(),
            &[FontRun {
                len: 4,
                font_id: fid(2)
            }]
        );
        assert!(clip_font_runs(&runs, 5..5).is_empty());
    }

    #[test]
    fn primary_wins_over_current_fallback_when_primary_covers() {
        let primary = fid(0);
        let fb = chain(&[1, 2]);
        let covers = |id: FontId, _: char| id == fid(0) || id == fid(1);
        assert_eq!(
            pick_covering_slot('a', Some(0), primary, &fb, &covers),
            None
        );
    }

    #[test]
    fn primary_preferred_over_fallback_when_both_cover() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |_: FontId, _: char| true;
        assert_eq!(pick_covering_slot('a', None, primary, &fb, &covers), None);
    }

    #[test]
    fn falls_through_chain_in_order() {
        let primary = fid(0);
        let fb = chain(&[1, 2, 3]);
        // only fallback 2 at index 1 covers.
        let covers = |id: FontId, _: char| id == fid(2);
        assert_eq!(
            pick_covering_slot('字', None, primary, &fb, &covers),
            Some(1)
        );
    }

    #[test]
    fn no_coverage_returns_primary() {
        let primary = fid(0);
        let fb = chain(&[1, 2]);
        let covers = |_: FontId, _: char| false;
        // nothing covers. return `None` so the `cosmic-text` built in script
        // fallback can take over during shaping.
        assert_eq!(
            pick_covering_slot('\u{1F600}', Some(1), primary, &fb, &covers),
            None
        );
    }

    #[test]
    fn empty_chain_always_returns_primary() {
        let primary = fid(0);
        let fb: SmallVec<[(FontId, SharedString); 4]> = SmallVec::new();
        let covers = |_: FontId, _: char| false;
        assert_eq!(pick_covering_slot('a', None, primary, &fb, &covers), None);
    }

    #[test]
    fn slot_font_id_resolution() {
        let primary = fid(7);
        let fb = chain(&[10, 20]);
        assert_eq!(slot_font_id(None, primary, &fb), fid(7));
        assert_eq!(slot_font_id(Some(0), primary, &fb), fid(10));
        assert_eq!(slot_font_id(Some(1), primary, &fb), fid(20));
    }

    #[test]
    fn run_spans_with_no_chain_emit_one_primary_span() {
        let primary = fid(0);
        let fb: SmallVec<[(FontId, SharedString); 4]> = SmallVec::new();
        let covers = |_: FontId, _: char| false;
        let text = "hello";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), None, primary)]);
    }

    #[test]
    fn run_spans_use_byte_offsets_for_multibyte_chars() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // primary covers ascii. fallback covers cjk.
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        let text = "a字b";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        // '字' is 3 bytes so split is at 1 then 4.
        assert_eq!(
            spans.as_slice(),
            &[
                span(0, 1, None, primary),
                span(1, 4, Some(0), fid(1)),
                span(4, 5, None, primary),
            ]
        );
    }

    #[test]
    fn run_spans_respect_run_offset() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        // outer text has a prefix that is not part of this run.
        let text = "xx字y";
        let run_offset = 2;
        let run_len = text.len() - run_offset;
        let spans = compute_run_spans(text, run_offset, run_len, primary, &fb, &covers);
        assert_eq!(
            spans.as_slice(),
            &[span(2, 5, Some(0), fid(1)), span(5, 6, None, primary)]
        );
    }

    #[test]
    fn run_spans_keep_combining_marks_with_base_in_fallback() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // primary covers ascii only. fallback covers the base char.
        // combining mark must stay in the fallback span even when fallback
        // does not advertise coverage of it.
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                ch == '\u{0905}'
            }
        };
        // \u{0905} devanagari short a + \u{0902} candrabindu mark.
        let text = "\u{0905}\u{0902}";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_keep_zwj_inside_emoji_cluster() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // only fallback covers the emoji codepoints. zwj must not split.
        let covers = |id: FontId, ch: char| id == fid(1) && ch != '\u{200D}';
        // family zwj sequence woman zwj girl.
        let text = "\u{1F469}\u{200D}\u{1F467}";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_collapse_adjacent_same_slot() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        let text = "字字字";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_empty_run_returns_no_spans() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |_: FontId, _: char| true;
        let spans = compute_run_spans("anything", 3, 0, primary, &fb, &covers);
        assert!(spans.is_empty());
    }
}
