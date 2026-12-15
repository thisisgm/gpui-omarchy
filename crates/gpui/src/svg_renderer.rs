use crate::{
    AssetSource, DevicePixels, IsZero, RenderImage, Result, SharedString, Size,
    swap_rgba_pa_to_bgra,
};
use gpui_util::collections::FxHashMap;
use image::Frame;
use parking_lot::Mutex;
use resvg::tiny_skia::Pixmap;
use smallvec::SmallVec;
use std::{
    hash::Hash,
    path::Path,
    sync::{Arc, LazyLock, OnceLock},
};

#[cfg(target_os = "macos")]
const EMOJI_FONT_FAMILIES: &[&str] = &["Apple Color Emoji", ".AppleColorEmojiUI"];

#[cfg(target_os = "windows")]
const EMOJI_FONT_FAMILIES: &[&str] = &["Segoe UI Emoji", "Segoe UI Symbol"];

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const EMOJI_FONT_FAMILIES: &[&str] = &[
    "Noto Color Emoji",
    "Emoji One",
    "Twitter Color Emoji",
    "JoyPixels",
];

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
)))]
const EMOJI_FONT_FAMILIES: &[&str] = &[];

// Unicode 16.0 Emoji_Presentation as sorted inclusive ranges, as regex-syntax 0.8 tables it.
const EMOJI_PRESENTATION: &[(u32, u32)] = &[
    (0x231A, 0x231B),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x25FD, 0x25FE),
    (0x2614, 0x2615),
    (0x2648, 0x2653),
    (0x267F, 0x267F),
    (0x2693, 0x2693),
    (0x26A1, 0x26A1),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D4, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26FA, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x270A, 0x270B),
    (0x2728, 0x2728),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F1E6, 0x1F1FF),
    (0x1F201, 0x1F201),
    (0x1F21A, 0x1F21A),
    (0x1F22F, 0x1F22F),
    (0x1F232, 0x1F236),
    (0x1F238, 0x1F23A),
    (0x1F250, 0x1F251),
    (0x1F300, 0x1F320),
    (0x1F32D, 0x1F335),
    (0x1F337, 0x1F37C),
    (0x1F37E, 0x1F393),
    (0x1F3A0, 0x1F3CA),
    (0x1F3CF, 0x1F3D3),
    (0x1F3E0, 0x1F3F0),
    (0x1F3F4, 0x1F3F4),
    (0x1F3F8, 0x1F43E),
    (0x1F440, 0x1F440),
    (0x1F442, 0x1F4FC),
    (0x1F4FF, 0x1F53D),
    (0x1F54B, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F57A, 0x1F57A),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A4),
    (0x1F5FB, 0x1F64F),
    (0x1F680, 0x1F6C5),
    (0x1F6CC, 0x1F6CC),
    (0x1F6D0, 0x1F6D2),
    (0x1F6D5, 0x1F6D7),
    (0x1F6DC, 0x1F6DF),
    (0x1F6EB, 0x1F6EC),
    (0x1F6F4, 0x1F6FC),
    (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C),
    (0x1FA80, 0x1FA89),
    (0x1FA8F, 0x1FAC6),
    (0x1FACE, 0x1FADC),
    (0x1FADF, 0x1FAE9),
    (0x1FAF0, 0x1FAF8),
];

fn is_emoji_presentation(c: char) -> bool {
    let c = u32::from(c);
    EMOJI_PRESENTATION
        .binary_search_by(|&(start, end)| {
            if end < c {
                std::cmp::Ordering::Less
            } else if start > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn font_has_char(db: &usvg::fontdb::Database, id: usvg::fontdb::ID, ch: char) -> bool {
    db.with_face_data(id, |font_data, face_index| {
        ttf_parser::Face::parse(font_data, face_index)
            .ok()
            .and_then(|face| face.glyph_index(ch))
            .is_some()
    })
    .unwrap_or(false)
}

fn select_emoji_font(
    ch: char,
    fonts: &[usvg::fontdb::ID],
    db: &usvg::fontdb::Database,
    families: &[&str],
) -> Option<usvg::fontdb::ID> {
    for family_name in families {
        let query = usvg::fontdb::Query {
            families: &[usvg::fontdb::Family::Name(family_name)],
            weight: usvg::fontdb::Weight(400),
            stretch: usvg::fontdb::Stretch::Normal,
            style: usvg::fontdb::Style::Normal,
        };

        let Some(id) = db.query(&query) else {
            continue;
        };

        if fonts.contains(&id) || !font_has_char(db, id, ch) {
            continue;
        }

        return Some(id);
    }

    None
}

/// When rendering SVGs, we render them at twice the size to get a higher-quality result.
pub const SMOOTH_SVG_SCALE_FACTOR: f32 = 2.;

#[derive(Clone, PartialEq, Hash, Eq)]
#[expect(missing_docs)]
pub struct RenderSvgParams {
    pub path: SharedString,
    pub size: Size<DevicePixels>,
}

#[derive(Clone)]
/// A struct holding everything necessary to render SVGs.
pub struct SvgRenderer {
    asset_source: Arc<dyn AssetSource>,
    usvg_options: Arc<usvg::Options<'static>>,
    untrusted_options: Arc<usvg::Options<'static>>,
}

/// A parsed SVG document that can be rasterized at any scale.
///
/// Produced by [`SvgRenderer::parse_svg`] and rasterized by
/// [`SvgRenderer::render_parsed`]. Parsing resolves fonts and converts text
/// to paths, so callers that need to rasterize the same SVG at multiple
/// scales should retain this value to avoid re-paying the parse cost.
pub struct ParsedSvg(usvg::Tree);

/// The font of an SVG `<text>` element, as the values of its presentation attributes.
#[derive(Clone, Copy, Debug)]
pub struct SvgTextFont<'a> {
    /// The `font-family` list.
    pub family: &'a str,
    /// The `font-size`, in pixels.
    pub size: f32,
    /// The `font-weight`.
    pub weight: &'a str,
    /// The `font-style`.
    pub style: &'a str,
}

/// The size in which to rasterize the SVG.
#[derive(Clone, Copy)]
pub enum SvgSize {
    /// A width in device pixels. The SVG retains its aspect ratio.
    Size(Size<DevicePixels>),
    /// An exact width and height in device pixels.
    ExactSize(Size<DevicePixels>),
    /// A logical scaling factor to apply to the size provided by the SVG.
    ScaleFactor(f32),
}

impl From<f32> for SvgSize {
    fn from(scale_factor: f32) -> Self {
        Self::ScaleFactor(scale_factor)
    }
}

/// Biggest encoded image an untrusted SVG may pull in; the header bound below is what bites.
pub const UNTRUSTED_IMAGE_MAX_BYTES: u64 = 16_777_216 * 4;

/// Longest edge, in pixels, an untrusted data: image may name: the preview raster's own edge bound.
pub const UNTRUSTED_IMAGE_MAX_EDGE: usize = 8192;

/// Most pixels an untrusted data: image may name: the preview raster's own pixel bound.
pub const UNTRUSTED_IMAGE_MAX_PIXELS: usize = 16_777_216;

static SYSTEM_FONT_DB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    #[cfg(any(test, feature = "test-support"))]
    SYSTEM_FONT_DB_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

#[cfg(any(test, feature = "test-support"))]
static SYSTEM_FONT_DB_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Preview font resolver: bundled fonts over the system database, with owned faces.
fn preview_font_resolver(
    asset_source: Arc<dyn AssetSource>,
    enriched_fontdb: Arc<OnceLock<Mutex<FontDatabase>>>,
) -> usvg::FontResolver<'static> {
    let default_font_resolver = usvg::FontResolver::default_font_selector();
    let font_resolver = Box::new({
        let enriched_fontdb = enriched_fontdb.clone();
        move |font: &usvg::Font, db: &mut Arc<usvg::fontdb::Database>| {
            let fontdb = enriched_fontdb.get_or_init(|| {
                let mut db = (**SYSTEM_FONT_DB).clone();
                load_bundled_fonts(&*asset_source, &mut db);
                fix_generic_font_families(&mut db);
                Mutex::new(FontDatabase {
                    database: Arc::new(db),
                    owned_faces: FxHashMap::default(),
                    remaining_owned_bytes: MAX_OWNED_FONT_BYTES,
                    fallback_faces: FxHashMap::default(),
                })
            });
            if db.is_empty() {
                *db = fontdb.lock().database.clone();
            }
            let id = default_font_resolver(font, db).or_else(|| sans_serif_or_any_face(db))?;
            Some(fontdb.lock().owned_face(db, id))
        }
    });
    let default_fallback_selection = usvg::FontResolver::default_fallback_selector();
    let fallback_selection = Box::new(
        move |ch: char, fonts: &[usvg::fontdb::ID], db: &mut Arc<usvg::fontdb::Database>| {
            let mut select = |fonts: &[usvg::fontdb::ID]| {
                if is_emoji_presentation(ch) {
                    if let Some(id) = select_emoji_font(ch, fonts, db.as_ref(), EMOJI_FONT_FAMILIES)
                    {
                        return Some(id);
                    }
                }

                default_fallback_selection(ch, fonts, db)
            };
            let Some(fontdb) = enriched_fontdb.get() else {
                return select(fonts);
            };
            let face = cached_fallback_face(fontdb, ch, fonts, select)?;
            let owned_face = fontdb.lock().owned_face(db, face);
            Some(if fonts.contains(&owned_face) {
                face
            } else {
                owned_face
            })
        },
    );
    usvg::FontResolver {
        select_font: font_resolver,
        select_fallback: fallback_selection,
    }
}

/// Font resolver over only the database it is given, with no font discovery.
fn supplied_font_resolver() -> usvg::FontResolver<'static> {
    let default_font_resolver = usvg::FontResolver::default_font_selector();
    let default_fallback_selection = usvg::FontResolver::default_fallback_selector();
    usvg::FontResolver {
        select_font: Box::new(
            move |font: &usvg::Font, db: &mut Arc<usvg::fontdb::Database>| {
                default_font_resolver(font, db).or_else(|| sans_serif_or_any_face(db))
            },
        ),
        select_fallback: Box::new(
            move |ch: char, fonts: &[usvg::fontdb::ID], db: &mut Arc<usvg::fontdb::Database>| {
                if is_emoji_presentation(ch)
                    && let Some(id) = select_emoji_font(ch, fonts, db.as_ref(), EMOJI_FONT_FAMILIES)
                {
                    return Some(id);
                }
                default_fallback_selection(ch, fonts, db)
            },
        ),
    }
}

// fontdb doesn't recognize CSS system font keywords like "system-ui"
// or "ui-sans-serif", so fall back to sans-serif before any face.
fn sans_serif_or_any_face(db: &usvg::fontdb::Database) -> Option<usvg::fontdb::ID> {
    let sans_query = usvg::fontdb::Query {
        families: &[usvg::fontdb::Family::SansSerif],
        ..Default::default()
    };
    db.query(&sans_query)
        .or_else(|| db.faces().next().map(|f| f.id))
}

/// An image resolver for SVG from untrusted files: no file path loads, and an oversize data: image is refused.
fn untrusted_image_href_resolver() -> usvg::ImageHrefResolver<'static> {
    usvg::ImageHrefResolver {
        resolve_data: Box::new(|mime, data, _| {
            if data.len() as u64 > UNTRUSTED_IMAGE_MAX_BYTES {
                return None;
            }
            match mime {
                "image/jpg" | "image/jpeg" => Some(usvg::ImageKind::JPEG(data)),
                "image/png" => Some(usvg::ImageKind::PNG(data)),
                "image/gif" => Some(usvg::ImageKind::GIF(data)),
                "image/webp" => Some(usvg::ImageKind::WEBP(data)),
                _ => None,
            }
            .filter(|kind| {
                let (w, h) = match kind {
                    usvg::ImageKind::JPEG(data)
                    | usvg::ImageKind::PNG(data)
                    | usvg::ImageKind::GIF(data)
                    | usvg::ImageKind::WEBP(data) => match imagesize::blob_size(data) {
                        Ok(size) => (size.width, size.height),
                        Err(_) => return false,
                    },
                    usvg::ImageKind::SVG(_) => return false,
                };
                if let usvg::ImageKind::GIF(data) = kind
                    && !gif_frames_within_bounds(data)
                {
                    return false;
                }
                w <= UNTRUSTED_IMAGE_MAX_EDGE
                    && h <= UNTRUSTED_IMAGE_MAX_EDGE
                    && w.saturating_mul(h) <= UNTRUSTED_IMAGE_MAX_PIXELS
            })
        }),
        resolve_string: Box::new(|_, _| None),
    }
}

// Walks, never decodes: `GIF89a 0A00 0A00 00 00 00 | 21 F9 04 00 00 00 00 00 | 2C 0000 0000 0A00 0A00 00 02 01 00 00 | 3B`, a header with screen descriptor, an extension, an image and the trailer.
fn gif_frames_within_bounds(mut data: &[u8]) -> bool {
    fn take<'a>(data: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
        let (head, tail) = data.split_at_checked(count)?;
        *data = tail;
        Some(head)
    }
    fn table(data: &mut &[u8], flags: u8) -> Option<()> {
        if flags & 0x80 != 0 {
            take(data, 3 * (2usize << (flags & 7)))?;
        }
        Some(())
    }
    fn blocks(data: &mut &[u8]) -> Option<()> {
        loop {
            let count = take(data, 1)?[0] as usize;
            if count == 0 {
                return Some(());
            }
            take(data, count)?;
        }
    }
    let valid = |data: &mut &[u8]| -> Option<()> {
        let header = take(data, 13)?;
        if !matches!(&header[..6], b"GIF87a" | b"GIF89a") {
            return None;
        }
        table(data, header[10])?;
        let mut frames = 0;
        loop {
            match take(data, 1)?[0] {
                0x3b => return (frames > 0).then_some(()),
                0x21 => {
                    take(data, 1)?;
                    blocks(data)?;
                }
                0x2c => {
                    let descriptor = take(data, 9)?;
                    let word =
                        |at| u16::from_le_bytes([descriptor[at], descriptor[at + 1]]) as usize;
                    let (x, y, w, h) = (word(0), word(2), word(4), word(6));
                    if w == 0
                        || h == 0
                        || x + w > UNTRUSTED_IMAGE_MAX_EDGE
                        || y + h > UNTRUSTED_IMAGE_MAX_EDGE
                        || w * h > UNTRUSTED_IMAGE_MAX_PIXELS
                    {
                        return None;
                    }
                    table(data, descriptor[8])?;
                    take(data, 1)?;
                    blocks(data)?;
                    frames += 1;
                }
                _ => return None,
            }
        }
    };
    valid(&mut data).is_some()
}

impl SvgRenderer {
    /// Creates a new SVG renderer with the provided asset source.
    pub fn new(asset_source: Arc<dyn AssetSource>) -> Self {
        // Build the enriched font DB lazily on first SVG render rather than
        // eagerly at construction time. This avoids the expensive deep-clone
        // of the system font database for code paths that never render SVGs
        // (e.g. tests).
        let enriched_fontdb = Arc::new(OnceLock::<Mutex<FontDatabase>>::new());

        let options = usvg::Options {
            font_resolver: preview_font_resolver(asset_source.clone(), enriched_fontdb.clone()),
            ..Default::default()
        };
        let untrusted = usvg::Options {
            font_resolver: preview_font_resolver(asset_source.clone(), enriched_fontdb),
            image_href_resolver: untrusted_image_href_resolver(),
            ..Default::default()
        };
        Self {
            asset_source,
            usvg_options: Arc::new(options),
            untrusted_options: Arc::new(untrusted),
        }
    }

    /// Parses SVG data into a [`ParsedSvg`] that can be rasterized at any scale.
    pub fn parse_svg(&self, bytes: &[u8]) -> Result<ParsedSvg, usvg::Error> {
        usvg::Tree::from_data(bytes, &self.usvg_options).map(ParsedSvg)
    }

    /// Parses generated SVG with only the supplied faces, never the system font database.
    pub fn parse_svg_with_fonts(
        &self,
        bytes: &[u8],
        fonts: impl IntoIterator<Item = crate::SharedFontData>,
    ) -> Result<ParsedSvg, usvg::Error> {
        let mut db = usvg::fontdb::Database::new();
        for font in fonts {
            db.load_font_source(usvg::fontdb::Source::Binary(font));
        }
        fix_generic_font_families(&mut db);
        let options = usvg::Options {
            fontdb: Arc::new(db),
            font_resolver: supplied_font_resolver(),
            ..Default::default()
        };
        usvg::Tree::from_data(bytes, &options).map(ParsedSvg)
    }

    /// Counts full SVG system font database loads in this process.
    #[cfg(any(test, feature = "test-support"))]
    pub fn system_font_database_load_count(&self) -> usize {
        SYSTEM_FONT_DB_LOADS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Parses SVG from an untrusted file: an `<image href>` to a file loads nothing.
    pub fn parse_svg_untrusted(&self, bytes: &[u8]) -> Result<ParsedSvg, usvg::Error> {
        usvg::Tree::from_data(bytes, &self.untrusted_options).map(ParsedSvg)
    }

    /// Returns the advance of `text` drawn by this renderer as a single line of SVG `<text>`.
    pub fn measure_text_width(
        &self,
        text: &str,
        font: &SvgTextFont<'_>,
    ) -> Result<f32, usvg::Error> {
        let mut svg = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text xml:space="preserve" text-decoration="underline" font-family=""#,
        );
        push_xml_escaped(&mut svg, font.family);
        svg.push_str(r#"" font-weight=""#);
        push_xml_escaped(&mut svg, font.weight);
        svg.push_str(r#"" font-style=""#);
        push_xml_escaped(&mut svg, font.style);
        let size = font.size;
        svg.push_str(&format!(r#"" font-size="{size}">"#));
        push_xml_escaped(&mut svg, text);
        svg.push_str("</text></svg>");

        let tree = usvg::Tree::from_str(&svg, &self.usvg_options)?;
        Ok(underline_width(tree.root()))
    }

    /// Rasterizes a previously parsed SVG into an image buffer.
    pub fn render_parsed(
        &self,
        svg: &ParsedSvg,
        size: impl Into<SvgSize>,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let (size, image_scale_factor) = match size.into() {
            SvgSize::Size(size) => (SvgSize::Size(size), 1.0),
            SvgSize::ExactSize(size) => (SvgSize::ExactSize(size), 1.0),
            SvgSize::ScaleFactor(scale_factor) => (
                SvgSize::ScaleFactor(scale_factor * SMOOTH_SVG_SCALE_FACTOR),
                SMOOTH_SVG_SCALE_FACTOR,
            ),
        };
        let pixmap = rasterize_tree(&svg.0, size)?;
        let mut buffer =
            image::ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take()).unwrap();

        for pixel in buffer.chunks_exact_mut(4) {
            swap_rgba_pa_to_bgra(pixel);
        }

        let mut image = RenderImage::new(SmallVec::from_const([Frame::new(buffer)]));
        image.scale_factor = image_scale_factor;
        Ok(Arc::new(image))
    }

    /// Renders the given bytes into an image buffer.
    pub fn render_single_frame(
        &self,
        bytes: &[u8],
        scale_factor: f32,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let svg = self.parse_svg(bytes)?;
        self.render_parsed(&svg, scale_factor)
    }

    pub(crate) fn render_alpha_mask(
        &self,
        params: &RenderSvgParams,
        bytes: Option<&[u8]>,
    ) -> Result<Option<(Size<DevicePixels>, Vec<u8>)>> {
        anyhow::ensure!(!params.size.is_zero(), "can't render at a zero size");

        let render_pixmap = |bytes| {
            let pixmap = self.render_pixmap(bytes, SvgSize::Size(params.size))?;

            // Convert the pixmap's pixels into an alpha mask.
            let size = Size::new(
                DevicePixels(pixmap.width() as i32),
                DevicePixels(pixmap.height() as i32),
            );
            let alpha_mask = pixmap
                .pixels()
                .iter()
                .map(|p| p.alpha())
                .collect::<Vec<_>>();

            Ok(Some((size, alpha_mask)))
        };

        if let Some(bytes) = bytes {
            render_pixmap(bytes)
        } else if let Some(bytes) = self.asset_source.load(&params.path)? {
            render_pixmap(&bytes)
        } else {
            Ok(None)
        }
    }

    fn render_pixmap(&self, bytes: &[u8], size: SvgSize) -> Result<Pixmap, usvg::Error> {
        let tree = usvg::Tree::from_data(bytes, &self.usvg_options)?;
        rasterize_tree(&tree, size)
    }
}

fn rasterize_tree(tree: &usvg::Tree, size: SvgSize) -> Result<Pixmap, usvg::Error> {
    // Cap the size of the rendered pixmap to avoid texture allocation panics
    // Related issue: #56466
    const MAX_SIZE: f32 = 8192.0;

    let svg_size = tree.size();
    let (mut width, mut height) = match size {
        SvgSize::Size(size) => {
            let scale = i32::from(size.width) as f32 / svg_size.width();
            (svg_size.width() * scale, svg_size.height() * scale)
        }
        SvgSize::ExactSize(size) => (i32::from(size.width) as f32, i32::from(size.height) as f32),
        SvgSize::ScaleFactor(scale) => (svg_size.width() * scale, svg_size.height() * scale),
    };

    if width > MAX_SIZE {
        log::warn!("Attempted to render pixmap where width ({width}) > MAX_SIZE ({MAX_SIZE})");
    }
    if height > MAX_SIZE {
        log::warn!("Attempted to render pixmap where height ({height}) > MAX_SIZE ({MAX_SIZE})");
    }
    let scale = (MAX_SIZE / width).min(MAX_SIZE / height).min(1.0);
    width *= scale;
    height *= scale;

    // Render the SVG to a pixmap with the specified width and height.
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width as u32, height as u32)
        .ok_or(usvg::Error::InvalidSize)?;

    let transform = resvg::tiny_skia::Transform::from_scale(
        width / svg_size.width(),
        height / svg_size.height(),
    );

    resvg::render(tree, transform, &mut pixmap.as_mut());

    Ok(pixmap)
}

const MAX_OWNED_FONT_BYTES: u64 = 64 * 1024 * 1024;

struct FontDatabase {
    database: Arc<usvg::fontdb::Database>,
    owned_faces: FxHashMap<usvg::fontdb::ID, usvg::fontdb::ID>,
    remaining_owned_bytes: u64,
    fallback_faces: FxHashMap<(usvg::fontdb::ID, char), Option<usvg::fontdb::ID>>,
}

impl FontDatabase {
    fn owned_face(
        &mut self,
        db: &mut Arc<usvg::fontdb::Database>,
        id: usvg::fontdb::ID,
    ) -> usvg::fontdb::ID {
        let Some(usvg::fontdb::Source::File(path)) = db.face(id).map(|face| face.source.clone())
        else {
            return id;
        };
        if !self.owned_faces.contains_key(&id) {
            self.own_font_file(&path);
        }
        *db = self.database.clone();
        self.owned_faces.get(&id).copied().unwrap_or(id)
    }

    fn own_font_file(&mut self, path: &Path) {
        let file_faces = self
            .database
            .faces()
            .filter(|face| {
                matches!(&face.source, usvg::fontdb::Source::File(face_path) if face_path == path)
            })
            .map(|face| (face.id, face.index))
            .collect::<Vec<_>>();
        let remaining_owned_bytes = self.remaining_owned_bytes;
        let data = std::fs::metadata(path).and_then(|metadata| {
            (metadata.len() <= remaining_owned_bytes)
                .then(|| std::fs::read(path))
                .transpose()
        });
        let owned_ids = match data {
            Ok(Some(data)) if data.len() as u64 <= remaining_owned_bytes => {
                let size = data.len() as u64;
                let owned_ids = Arc::make_mut(&mut self.database)
                    .load_font_source(usvg::fontdb::Source::Binary(Arc::new(data)));
                if !owned_ids.is_empty() {
                    self.remaining_owned_bytes -= size;
                }
                owned_ids
            }
            Ok(_) => Default::default(),
            Err(error) => {
                log::warn!("Failed to read font {path:?}: {error}");
                Default::default()
            }
        };
        for (id, index) in file_faces {
            let owned_id = owned_ids
                .iter()
                .copied()
                .find(|owned_id| {
                    self.database
                        .face(*owned_id)
                        .is_some_and(|face| face.index == index)
                })
                .unwrap_or(id);
            self.owned_faces.insert(id, owned_id);
        }
    }
}

const MAX_CACHED_FALLBACK_FACES: usize = 16 * 1024;

fn cached_fallback_face(
    fontdb: &Mutex<FontDatabase>,
    ch: char,
    fonts: &[usvg::fontdb::ID],
    mut select: impl FnMut(&[usvg::fontdb::ID]) -> Option<usvg::fontdb::ID>,
) -> Option<usvg::fontdb::ID> {
    let Some(base) = fonts.first() else {
        return select(fonts);
    };
    let key = (*base, ch);
    let cached_face = fontdb.lock().fallback_faces.get(&key).copied();
    let face = match cached_face {
        Some(face) => face,
        None => {
            let face = select(&fonts[..1]);
            let fallback_faces = &mut fontdb.lock().fallback_faces;
            if fallback_faces.len() < MAX_CACHED_FALLBACK_FACES {
                fallback_faces.insert(key, face);
            }
            face
        }
    };
    match face {
        Some(face) if fonts.contains(&face) => select(fonts),
        face => face,
    }
}

fn underline_width(group: &usvg::Group) -> f32 {
    group.children().iter().fold(0., |width, node| {
        width
            + match node {
                usvg::Node::Text(text) => text
                    .layouted()
                    .iter()
                    .filter_map(|span| span.underline.as_ref())
                    .fold(0., |width, underline| {
                        width + underline.data().bounds().width()
                    }),
                usvg::Node::Group(group) => underline_width(group),
                usvg::Node::Path(_) | usvg::Node::Image(_) => 0.,
            }
    })
}

fn push_xml_escaped(xml: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '>' => xml.push_str("&gt;"),
            '"' => xml.push_str("&quot;"),
            '\t' | '\n' | '\r' => xml.push(character),
            '\u{0}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            _ => xml.push(character),
        }
    }
}

fn load_bundled_fonts(asset_source: &dyn AssetSource, db: &mut usvg::fontdb::Database) {
    let font_paths = [
        "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf",
        "fonts/lilex/Lilex-Regular.ttf",
    ];
    for path in font_paths {
        match asset_source.load(path) {
            Ok(Some(data)) => db.load_font_data(data.into_owned()),
            Ok(None) => log::warn!("Bundled font not found: {path}"),
            Err(error) => log::warn!("Failed to load bundled font {path}: {error}"),
        }
    }
}

// fontdb defaults generic families to Microsoft fonts ("Arial", "Times New Roman")
// which aren't installed on most Linux systems. fontconfig normally overrides these,
// but when it fails the defaults remain and all generic family queries return None.
fn fix_generic_font_families(db: &mut usvg::fontdb::Database) {
    use usvg::fontdb::{Family, Query};

    let families_and_fallbacks: &[(Family<'_>, &str)] = &[
        (Family::SansSerif, "IBM Plex Sans"),
        // No serif font bundled; use sans-serif as best available fallback.
        (Family::Serif, "IBM Plex Sans"),
        (Family::Monospace, "Lilex"),
        (Family::Cursive, "IBM Plex Sans"),
        (Family::Fantasy, "IBM Plex Sans"),
    ];

    for (family, fallback_name) in families_and_fallbacks {
        let query = Query {
            families: &[*family],
            ..Default::default()
        };
        if db.query(&query).is_none() {
            match family {
                Family::SansSerif => db.set_sans_serif_family(*fallback_name),
                Family::Serif => db.set_serif_family(*fallback_name),
                Family::Monospace => db.set_monospace_family(*fallback_name),
                Family::Cursive => db.set_cursive_family(*fallback_name),
                Family::Fantasy => db.set_fantasy_family(*fallback_name),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{borrow::Cow, cell::Cell};
    use usvg::fontdb::{Database, Family, Query};

    const IBM_PLEX_REGULAR: &[u8] =
        include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
    const LILEX_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf");

    #[test]
    fn renders_parsed_svg_at_requested_size() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24pt" height="12pt"></svg>"#,
        )?;
        let requested_size = Size::new(DevicePixels(24), DevicePixels(12));
        let image = renderer.render_parsed(&svg, SvgSize::ExactSize(requested_size))?;

        assert_eq!(image.size(0), requested_size);
        Ok(())
    }

    #[test]
    fn preserves_aspect_ratio_for_width_constrained_size() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="24pt" height="12pt"></svg>"#,
        )?;
        let image = renderer.render_parsed(
            &svg,
            SvgSize::Size(Size::new(DevicePixels(24), DevicePixels(24))),
        )?;

        assert_eq!(image.size(0), Size::new(DevicePixels(24), DevicePixels(12)));
        Ok(())
    }

    #[test]
    fn displacement_map_with_layer_wider_than_filter_region_does_not_panic() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let image = renderer.render_single_frame(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="533.333"><filter id="f" x="-5" y="-5" width="100%" height="100%" filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB"><feFlood flood-color="#808080" result="map"/><feDisplacementMap in="SourceGraphic" in2="map" scale="5" xChannelSelector="R" yChannelSelector="G"/></filter><rect width="8" height="8" transform="translate(557.05 436.333)" filter="url(#f)"/></svg>"##,
            1.,
        )?;

        let size = image.size(0);
        assert_eq!(size, Size::new(DevicePixels(1600), DevicePixels(1066)));
        let rect_center_alpha = (880 * size.width.0 as usize + 1122) * 4 + 3;
        assert_eq!(
            image.as_bytes(0).map(|bytes| bytes[rect_center_alpha]),
            Some(255)
        );
        Ok(())
    }

    #[test]
    fn renders_gzip_compressed_svg() -> Result<()> {
        let svgz = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xb3, 0x29, 0x2e, 0x4b,
            0x57, 0xa8, 0xc8, 0xcd, 0xc9, 0x2b, 0xb6, 0x55, 0xca, 0x28, 0x29, 0x29, 0xb0, 0xd2,
            0xd7, 0x2f, 0x2f, 0x2f, 0xd7, 0x2b, 0x37, 0xd6, 0xcb, 0x2f, 0x4a, 0xd7, 0x37, 0x32,
            0x30, 0x30, 0xd0, 0x07, 0xaa, 0x50, 0x52, 0x28, 0xcf, 0x4c, 0x29, 0xc9, 0xb0, 0x55,
            0x32, 0x56, 0x52, 0xc8, 0x48, 0xcd, 0x4c, 0xcf, 0x28, 0xb1, 0x55, 0x32, 0x52, 0xd2,
            0xb7, 0x03, 0x00, 0x25, 0x08, 0xdc, 0x66, 0x3e, 0x00, 0x00, 0x00,
        ];
        let image = SvgRenderer::new(Arc::new(())).render_single_frame(&svgz, 1.)?;

        assert_eq!(image.size(0), Size::new(DevicePixels(6), DevicePixels(4)));
        Ok(())
    }

    #[test]
    fn measured_text_width_matches_rasterized_advance() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(BundledFonts));
        let font = SvgTextFont {
            family: "IBM Plex Sans",
            size: 40.,
            weight: "normal",
            style: "normal",
        };
        let frame_width = rasterized_text_width(&renderer, "MM")?;
        assert!(frame_width > 0.);

        for text in ["MMMM", " ", "   ", "\u{a0}", "\u{200b}", "M\u{200b}"] {
            let measured = renderer.measure_text_width(text, &font)?;
            let rasterized = rasterized_text_width(&renderer, &format!("M{text}M"))? - frame_width;
            assert!(
                (measured - rasterized).abs() <= 1.,
                "{text:?} measured {measured}px, rasterized {rasterized}px"
            );
        }
        assert_eq!(
            renderer.measure_text_width("M\u{200b}", &font)?,
            renderer.measure_text_width("M", &font)?
        );
        assert!(renderer.measure_text_width("<&\"\u{1}>", &font)? > 0.);
        Ok(())
    }

    #[test]
    fn owns_font_bytes_within_budget() -> Result<()> {
        let font_path = |name| {
            std::env::temp_dir().join(format!(
                "gpui-svg-renderer-{}-{name}.ttf",
                std::process::id()
            ))
        };
        let (plex_path, lilex_path) = (font_path("plex"), font_path("lilex"));
        std::fs::write(&plex_path, IBM_PLEX_REGULAR)?;
        std::fs::write(&lilex_path, LILEX_REGULAR)?;
        let mut database = Database::new();
        database.load_font_file(&plex_path)?;
        database.load_font_file(&lilex_path)?;
        let mut fonts = FontDatabase {
            database: Arc::new(database),
            owned_faces: FxHashMap::default(),
            remaining_owned_bytes: IBM_PLEX_REGULAR.len() as u64,
            fallback_faces: FxHashMap::default(),
        };
        let mut db = fonts.database.clone();
        let face_ids = db.faces().map(|face| face.id).collect::<Vec<_>>();
        let (plex_id, lilex_id) = (face_ids[0], face_ids[1]);

        let owned_plex_id = fonts.owned_face(&mut db, plex_id);
        let owned_lilex_id = fonts.owned_face(&mut db, lilex_id);
        std::fs::write(&plex_path, b"changed")?;
        let data_len = |id| db.with_face_data(id, |data, _| data.len());
        let data_lens = (data_len(plex_id), data_len(owned_plex_id));
        std::fs::remove_file(&plex_path)?;
        std::fs::remove_file(&lilex_path)?;

        assert_eq!(data_lens, (Some(7), Some(IBM_PLEX_REGULAR.len())));
        assert_eq!(owned_lilex_id, lilex_id);
        assert_eq!(fonts.remaining_owned_bytes, 0);
        assert_eq!(fonts.owned_face(&mut db, plex_id), owned_plex_id);
        Ok(())
    }

    #[test]
    fn fallback_faces_are_remembered_until_excluded() {
        let database = db_with_bundled_fonts();
        let face_ids = database.faces().map(|face| face.id).collect::<Vec<_>>();
        let (base, fallback) = (face_ids[0], face_ids[1]);
        let fontdb = Mutex::new(FontDatabase {
            database: Arc::new(database),
            owned_faces: FxHashMap::default(),
            remaining_owned_bytes: 0,
            fallback_faces: FxHashMap::default(),
        });
        let selections = Cell::new(0);
        let fallback_face = |ch, fonts: &[usvg::fontdb::ID]| {
            cached_fallback_face(&fontdb, ch, fonts, |excluded| {
                selections.set(selections.get() + 1);
                (!excluded.contains(&fallback)).then_some(fallback)
            })
        };

        assert_eq!(fallback_face('x', &[base]), Some(fallback));
        assert_eq!(fallback_face('x', &[base]), Some(fallback));
        assert_eq!(selections.get(), 1);
        assert_eq!(fallback_face('x', &[base, fallback]), None);
        assert_eq!(selections.get(), 2);
        assert_eq!(fallback_face('y', &[base, fallback]), None);
        assert_eq!(selections.get(), 4);
        assert_eq!(fallback_face('y', &[base]), Some(fallback));
        assert_eq!(selections.get(), 4);
    }

    fn db_with_bundled_fonts() -> Database {
        let mut db = Database::new();
        db.load_font_data(IBM_PLEX_REGULAR.to_vec());
        db.load_font_data(LILEX_REGULAR.to_vec());
        db
    }

    #[test]
    fn text_with_split_glyph_clusters_in_mixed_fonts_does_not_panic() {
        let mut db = Database::new();
        db.load_font_data(IBM_PLEX_REGULAR.to_vec());
        db.load_font_data(LILEX_REGULAR.to_vec());
        let options = usvg::Options {
            fontdb: std::sync::Arc::new(db),
            ..Default::default()
        };

        // A base letter followed by a stack of combining marks. Under HarfBuzz's
        // default cluster merging every mark glyph shares the base's byte index,
        // which is the "glyph splitting" condition that triggered the panic. The
        // chunk must use two different fonts so the buggy merge path runs.
        let zalgo = "e\u{0301}\u{0302}\u{0303}\u{0304}\u{0306}\u{0307}\u{0308}\u{030a}";
        let svg = format!(
            r#"<svg viewBox="0 0 200 200" xmlns="http://www.w3.org/2000/svg"><text font-family="Lilex" font-size="32">{zalgo}<tspan font-family="IBM Plex Sans">{zalgo}</tspan></text></svg>"#
        );

        // Before the fix this aborts via panic with a message like
        // "removal index (is 5) should be < len (is 5)".
        usvg::Tree::from_data(svg.as_bytes(), &options)
            .expect("SVG with mixed-font text should parse");
    }

    #[test]
    fn test_is_emoji_presentation() {
        let cases = [
            ("a", false),
            ("Z", false),
            ("1", false),
            ("#", false),
            ("*", false),
            ("漢", false),
            ("中", false),
            ("カ", false),
            ("©", false),
            ("♥", false),
            ("😀", true),
            ("✅", true),
            ("🇺🇸", true),
            // SVG fallback is not cluster-aware yet
            ("©️", false),
            ("♥️", false),
            ("1️⃣", false),
        ];
        for (s, expected) in cases {
            assert_eq!(
                is_emoji_presentation(s.chars().next().unwrap()),
                expected,
                "for char {:?}",
                s
            );
        }
    }

    #[test]
    fn test_is_emoji_presentation_matches_the_unicode_property_for_every_char() {
        let regex = regex::Regex::new(r"\p{Emoji_Presentation}").unwrap();
        let mut buf = [0u8; 4];
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        for c in '\0'..=char::MAX {
            checked += 1;
            if is_emoji_presentation(c) != regex.is_match(c.encode_utf8(&mut buf)) {
                mismatches.push(c);
            }
        }
        assert_eq!(checked, 1_112_064);
        assert!(mismatches.is_empty(), "mismatched chars: {mismatches:?}");
    }

    #[test]
    fn fix_generic_font_families_sets_all_families() {
        let mut db = db_with_bundled_fonts();
        fix_generic_font_families(&mut db);

        let families = [
            Family::SansSerif,
            Family::Serif,
            Family::Monospace,
            Family::Cursive,
            Family::Fantasy,
        ];

        for family in families {
            let query = Query {
                families: &[family],
                ..Default::default()
            };
            assert!(
                db.query(&query).is_some(),
                "Expected generic family {family:?} to resolve after fix_generic_font_families"
            );
        }
    }

    #[test]
    fn test_select_emoji_font_skips_family_without_glyph() {
        let db = db_with_bundled_fonts();

        let ibm_plex_sans = db
            .query(&usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::Name("IBM Plex Sans")],
                weight: usvg::fontdb::Weight(400),
                stretch: usvg::fontdb::Stretch::Normal,
                style: usvg::fontdb::Style::Normal,
            })
            .unwrap();
        let lilex = db
            .query(&usvg::fontdb::Query {
                families: &[usvg::fontdb::Family::Name("Lilex")],
                weight: usvg::fontdb::Weight(400),
                stretch: usvg::fontdb::Stretch::Normal,
                style: usvg::fontdb::Style::Normal,
            })
            .unwrap();
        let selected = select_emoji_font('│', &[], &db, &["IBM Plex Sans", "Lilex"]).unwrap();

        assert_eq!(selected, lilex);
        assert!(!font_has_char(&db, ibm_plex_sans, '│'));
        assert!(font_has_char(&db, selected, '│'));
    }

    #[test]
    fn fix_generic_font_families_monospace_resolves_to_lilex() {
        let mut db = db_with_bundled_fonts();
        fix_generic_font_families(&mut db);

        let query = Query {
            families: &[Family::Monospace],
            ..Default::default()
        };
        let id = db.query(&query).expect("Monospace should resolve");
        let face = db.face(id).expect("Face should exist");
        assert!(
            face.families.iter().any(|(name, _)| name.contains("Lilex")),
            "Monospace should map to Lilex, got {:?}",
            face.families
        );
    }

    struct BundledFonts;

    impl AssetSource for BundledFonts {
        fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
            Ok(match path {
                "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf" => {
                    Some(Cow::Borrowed(IBM_PLEX_REGULAR))
                }
                "fonts/lilex/Lilex-Regular.ttf" => Some(Cow::Borrowed(LILEX_REGULAR)),
                _ => None,
            })
        }

        fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
            Ok(Vec::new())
        }
    }

    fn rasterized_text_width(renderer: &SvgRenderer, text: &str) -> Result<f32> {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="60"><text xml:space="preserve" x="10" y="45" font-family="IBM Plex Sans" font-size="40">{text}</text></svg>"#
        );
        let pixmap = renderer.render_pixmap(svg.as_bytes(), SvgSize::ScaleFactor(1.))?;
        let width = pixmap.width() as usize;
        let inked_columns = (0..width)
            .filter(|column| {
                pixmap
                    .pixels()
                    .iter()
                    .skip(*column)
                    .step_by(width)
                    .any(|pixel| pixel.alpha() > 0)
            })
            .collect::<Vec<_>>();
        Ok(match (inked_columns.first(), inked_columns.last()) {
            (Some(first), Some(last)) => (last - first + 1) as f32,
            _ => 0.,
        })
    }

    #[test]
    fn supplied_fonts_render_the_same_pixels_without_the_preview_font_resolver() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let data = include_bytes!("../../gpui_renderer_wgpu/testdata/JetBrainsMono-Regular.ttf");
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="40"><text x="4" y="24" font-family="JetBrains Mono" font-size="14">alpha.txt</text></svg>"#;
        let fonts: Vec<crate::SharedFontData> = vec![Arc::new(data.to_vec())];
        let supplied = renderer.parse_svg_with_fonts(bytes, fonts)?;
        let mut db = usvg::fontdb::Database::new();
        db.load_font_data(data.to_vec());
        let expected = ParsedSvg(usvg::Tree::from_data(
            bytes,
            &usvg::Options {
                fontdb: Arc::new(db),
                ..Default::default()
            },
        )?);
        let size = SvgSize::ExactSize(Size::new(DevicePixels(160), DevicePixels(40)));
        let actual = renderer.render_parsed(&supplied, size)?;
        let expected = renderer.render_parsed(&expected, size)?;
        assert_eq!(actual.as_bytes(0), expected.as_bytes(0));
        let unknown_family = br#"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="40"><text x="4" y="24" font-family="'No Such Family', monospace" font-size="14">alpha.txt</text></svg>"#;
        let fonts: Vec<crate::SharedFontData> = vec![Arc::new(data.to_vec())];
        let fallback = renderer.parse_svg_with_fonts(unknown_family, fonts)?;
        assert_eq!(
            renderer.render_parsed(&fallback, size)?.as_bytes(0),
            expected.as_bytes(0)
        );
        assert!(
            actual
                .as_bytes(0)
                .unwrap()
                .chunks_exact(4)
                .any(|pixel| pixel[3] != 0)
        );
        Ok(())
    }

    #[test]
    fn untrusted_string_hrefs_load_nothing() {
        let resolver = untrusted_image_href_resolver();
        let options = usvg::Options::default();
        assert!((resolver.resolve_string)("/dev/zero", &options).is_none());
        assert!((resolver.resolve_string)("/etc/hostname", &options).is_none());
        assert!((resolver.resolve_string)("https://example.com/a.png", &options).is_none());
    }

    #[test]
    fn untrusted_data_images_stay_within_the_byte_bound() {
        let resolver = untrusted_image_href_resolver();
        let options = usvg::Options::default();
        let small = Arc::new(png_with_size(1, 1));
        let kept = (resolver.resolve_data)("image/png", small.clone(), &options);
        assert!(matches!(kept, Some(usvg::ImageKind::PNG(data)) if Arc::ptr_eq(&data, &small)));
        let mut oversized = decodable_png();
        oversized.resize((UNTRUSTED_IMAGE_MAX_BYTES + 1) as usize, 0);
        assert!(image::load_from_memory_with_format(&oversized, image::ImageFormat::Png).is_ok());
        let big = Arc::new(oversized);
        assert!((resolver.resolve_data)("image/png", big, &options).is_none());
        assert!((resolver.resolve_data)("image/svg+xml", small, &options).is_none());
    }

    #[test]
    fn untrusted_parse_ignores_a_device_href() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\" fill=\"#3366cc\"/><image x=\"0\" y=\"0\" width=\"10\" height=\"10\" xlink:href=\"/dev/zero\"/></svg>".to_vec();
        let (parsed, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = parsed.send(renderer.parse_svg_untrusted(&svg).is_ok());
        });
        // Opening /dev/zero for reading never ends; returning at all proves nothing opened it.
        assert_eq!(
            waiting.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true)
        );
    }

    fn decodable_png() -> Vec<u8> {
        use image::ImageEncoder;
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&[255, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        encoded
    }

    #[test]
    fn untrusted_parse_keeps_a_small_data_image() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let encoded = decodable_png();
        let data = Arc::new(encoded.clone());
        let resolver = untrusted_image_href_resolver();
        assert!(matches!(
            (resolver.resolve_data)("image/png", data, &usvg::Options::default()),
            Some(usvg::ImageKind::PNG(_))
        ));
        let url: String = encoded.iter().map(|b| format!("%{b:02X}")).collect();
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><image width=\"10\" height=\"10\" href=\"data:image/png,{url}\"/></svg>"
        );
        let parsed = renderer.parse_svg_untrusted(svg.as_bytes()).unwrap();
        let rendered = renderer
            .render_parsed(
                &parsed,
                SvgSize::ExactSize(Size::new(DevicePixels(10), DevicePixels(10))),
            )
            .unwrap();
        let bytes = rendered.as_bytes(0).unwrap();
        assert_eq!(&bytes[(5 * 10 + 5) * 4..][..4], &[0, 0, 255, 255]);
    }

    fn png_with_size(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82];
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0]);
        bytes
    }

    fn gif_with_size(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0x70, 0, 0]);
        bytes.push(0x2c);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0, 2, 0, 0x3b]);
        bytes
    }

    fn jpeg_with_size(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        bytes
    }

    fn webp_with_size(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&100u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8 ");
        bytes.extend_from_slice(&20u32.to_le_bytes());
        bytes.extend_from_slice(&[0x10, 0x6D, 0xD2, 0x9D, 0x01, 0x2A]);
        bytes.extend_from_slice(&(width & 0x3FFF).to_le_bytes());
        bytes.extend_from_slice(&(height & 0x3FFF).to_le_bytes());
        bytes
    }

    #[test]
    fn untrusted_liar_dimensions_are_refused() {
        let resolver = untrusted_image_href_resolver();
        let options = usvg::Options::default();
        let resolve = |mime: &str, data: Vec<u8>| {
            (resolver.resolve_data)(mime, Arc::new(data), &options).is_some()
        };
        assert!(!resolve("image/png", png_with_size(8193, 1)));
        assert!(!resolve("image/png", png_with_size(4097, 4097)));
        assert!(resolve("image/png", png_with_size(4096, 4096)));
        assert!(resolve("image/png", png_with_size(256, 256)));
        assert!(!resolve("image/gif", gif_with_size(8193, 1)));
        assert!(resolve("image/gif", gif_with_size(10, 10)));
        assert!(!resolve("image/jpeg", jpeg_with_size(8193, 1)));
        assert!(resolve("image/jpeg", jpeg_with_size(10, 10)));
        assert!(!resolve("image/webp", webp_with_size(9000, 9000)));
        assert!(!resolve("image/png", vec![0, 1, 2, 3]));
    }

    fn images(group: &usvg::Group) -> usize {
        group
            .children()
            .iter()
            .map(|node| match node {
                usvg::Node::Image(_) => 1,
                usvg::Node::Group(group) => images(group),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn untrusted_liar_header_never_reaches_the_decoder() {
        // A hand-built 30000 by 30000 header with an empty zlib stream and PNG's CRC-32 (reflected IEEE, from all ones): the gate must refuse it before any decode.
        const CRC32_REFLECTED_POLYNOMIAL: u32 = 0xEDB8_8320;
        const CRC32_INITIAL: u32 = u32::MAX;
        let chunk = |kind: &[u8; 4], body: &[u8]| {
            let mut crc = CRC32_INITIAL;
            for byte in kind.iter().chain(body) {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (CRC32_REFLECTED_POLYNOMIAL & 0u32.wrapping_sub(crc & 1));
                }
            }
            let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(kind);
            bytes.extend_from_slice(body);
            bytes.extend_from_slice(&(!crc).to_be_bytes());
            bytes
        };
        let mut header = 30000u32.to_be_bytes().to_vec();
        header.extend_from_slice(&30000u32.to_be_bytes());
        header.extend_from_slice(&[8, 0, 0, 0, 0]);
        let mut encoded = b"\x89PNG\r\n\x1a\n".to_vec();
        encoded.extend(chunk(b"IHDR", &header));
        encoded.extend(chunk(
            b"IDAT",
            &[0x78, 0x01, 0x01, 0, 0, 0xFF, 0xFF, 0, 0, 0, 1],
        ));
        encoded.extend(chunk(b"IEND", &[]));
        let url: String = encoded.iter().map(|b| format!("%{b:02X}")).collect();
        let svg = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><rect width=\"10\" height=\"10\" fill=\"#3366cc\"/><image x=\"0\" y=\"0\" width=\"10\" height=\"10\" href=\"data:image/png,{url}\"/></svg>").into_bytes();
        let renderer = SvgRenderer::new(Arc::new(()));
        let (done, waiting) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        std::thread::spawn(move || {
            let outcome = (|| {
                let parsed = renderer.parse_svg_untrusted(&svg).ok()?;
                let kept = images(parsed.0.root());
                let image = renderer
                    .render_parsed(
                        &parsed,
                        SvgSize::ExactSize(Size::new(DevicePixels(10), DevicePixels(10))),
                    )
                    .ok()?;
                let bytes = image.as_bytes(0)?;
                let center = (5 * 10 + 5) * 4;
                Some((kept, bytes[center..center + 4].to_vec()))
            })();
            let _ = done.send((start.elapsed(), outcome));
        });
        match waiting.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok((elapsed, Some((kept, pixel)))) => {
                eprintln!("liar header decoded nothing in {elapsed:?}; center pixel {pixel:?}");
                assert_eq!(kept, 0, "the refused image never became a node");
                assert!(elapsed < std::time::Duration::from_secs(10));
                assert_eq!(pixel, vec![0xCC, 0x66, 0x33, 0xFF]);
            }
            Ok((elapsed, None)) => panic!("liar header rendered nothing after {elapsed:?}"),
            Err(_) => panic!("liar header render never returned"),
        }
    }

    #[test]
    fn untrusted_small_data_image_still_draws() {
        use image::ImageEncoder;
        let mut pixels = Vec::with_capacity(256 * 256 * 3);
        for _ in 0..256 * 256 {
            pixels.extend_from_slice(&[255, 0, 0]);
        }
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&pixels, 256, 256, image::ExtendedColorType::Rgb8)
            .expect("a solid test image encodes");
        let url: String = encoded.iter().map(|b| format!("%{b:02X}")).collect();
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"256\" height=\"256\"><image x=\"0\" y=\"0\" width=\"256\" height=\"256\" href=\"data:image/png,{url}\"/></svg>"
        );
        let renderer = SvgRenderer::new(Arc::new(()));
        let parsed = renderer
            .parse_svg_untrusted(svg.as_bytes())
            .expect("a kept image parses");
        let image = renderer
            .render_parsed(
                &parsed,
                SvgSize::ExactSize(Size::new(DevicePixels(256), DevicePixels(256))),
            )
            .expect("a kept image renders");
        let bytes = image.as_bytes(0).expect("a rendered frame");
        let center = (128 * 256 + 128) * 4;
        assert_eq!(&bytes[center..center + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn fix1_d5_gif_frame_bounds_override_a_small_logical_screen() {
        let mut encoded = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut encoded);
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    8193,
                    1,
                    image::Rgba([255, 0, 0, 255]),
                )))
                .unwrap();
        }
        encoded[6..10].copy_from_slice(&[1, 0, 1, 0]);
        let dimensions = imagesize::blob_size(&encoded).unwrap();
        assert_eq!((dimensions.width, dimensions.height), (1, 1));
        let resolver = untrusted_image_href_resolver();
        assert!(
            (resolver.resolve_data)("image/gif", Arc::new(encoded), &usvg::Options::default())
                .is_none()
        );
        let mut valid = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut valid);
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    2,
                    1,
                    image::Rgba([255, 0, 0, 255]),
                )))
                .unwrap();
        }
        assert!(
            (resolver.resolve_data)("image/gif", Arc::new(valid), &usvg::Options::default())
                .is_some()
        );
    }

    #[test]
    fn fix1_d5_gif_checks_later_frame_offsets_area_and_truncation() {
        let first = gif_with_size(1, 1);
        let mut later = first[..first.len() - 1].to_vec();
        let frame = gif_with_size(8193, 1);
        later.extend_from_slice(&frame[13..]);
        assert!(!gif_frames_within_bounds(&later));
        for (at, value) in [(18, 4097u16), (16, 8192u16)] {
            let mut bad = gif_with_size(4097, 1);
            if at == 18 {
                bad[20..22].copy_from_slice(&4097u16.to_le_bytes());
            }
            bad[at..at + 2].copy_from_slice(&value.to_le_bytes());
            assert!(!gif_frames_within_bounds(&bad));
        }
        assert!(gif_frames_within_bounds(&first));
        for end in 0..first.len() {
            assert!(!gif_frames_within_bounds(&first[..end]));
        }
    }
}
