use crate::file_system::{FileSystem, ReadLimit};
use crate::{
    AssetSource, DevicePixels, IsZero, RenderImage, Result, SharedString, Size, size,
    swap_rgba_pa_to_bgra,
};
use gpui_util::collections::FxHashMap;
use image::Frame;
use parking_lot::Mutex;
use resvg::tiny_skia::Pixmap;
use skrifa::{FontRef, MetadataProvider};
use smallvec::SmallVec;
use std::{
    hash::Hash,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use usvg::{FontData, FontKey, FontResolver, fontdb};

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
        FontRef::from_index(font_data, face_index)
            .ok()
            .and_then(|face| face.charmap().map(ch))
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
    fonts: Arc<OnceLock<FontDatabase>>,
    text_system: Option<Arc<crate::TextSystem>>,
}

/// A parsed SVG document that can be rasterized at any scale.
///
/// Produced by [`SvgRenderer::parse_svg`] and rasterized by
/// [`SvgRenderer::render_parsed`]. Parsing resolves fonts and converts text
/// to paths, so callers that need to rasterize the same SVG at multiple
/// scales should retain this value to avoid re-paying the parse cost.
pub struct ParsedSvg(usvg::Tree, bool);

#[derive(Clone, Copy)]
pub(crate) enum SvgContent<'a> {
    Embedded,
    Bytes(&'a [u8]),
    Parsed(&'a ParsedSvg),
}

impl ParsedSvg {
    /// Dimensions of the SVG document before it is scaled or rasterized.
    pub fn intrinsic_size(&self) -> Size<f32> {
        let size = self.0.size();
        Size::new(size.width(), size.height())
    }

    pub(crate) fn render_alpha_mask(
        &self,
        requested_size: Size<DevicePixels>,
        limit: DevicePixels,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        anyhow::ensure!(!requested_size.is_zero(), "can't render at a zero size");
        let pixmap = rasterize_tree(&self.0, SvgSize::Size(requested_size), limit)?;
        let size = Size::new(
            DevicePixels(pixmap.width() as i32),
            DevicePixels(pixmap.height() as i32),
        );
        let bytes = pixmap.pixels().iter().map(|pixel| pixel.alpha()).collect();
        Ok((size, bytes))
    }

    /// Dimensions of the atlas tile, limited to 64 MiB and both pixmap and atlas side limits.
    pub(crate) fn paint_raster_size(
        requested_size: Size<DevicePixels>,
        max_dimension: DevicePixels,
    ) -> Size<DevicePixels> {
        const MAX_PAINT_PIXELS: f64 = 4096.0 * 4096.0;
        let pixels = f64::from(requested_size.width.0) * f64::from(requested_size.height.0);
        let requested_size = if pixels > MAX_PAINT_PIXELS {
            let scale = (MAX_PAINT_PIXELS / pixels).sqrt();
            requested_size.map(|length| DevicePixels((f64::from(length.0) * scale).max(1.0) as i32))
        } else {
            requested_size
        };
        let (width, height) = cap_pixmap_sides(
            requested_size.width.0 as f32,
            requested_size.height.0 as f32,
            max_dimension,
        );
        size(DevicePixels(width as i32), DevicePixels(height as i32))
    }

    /// Rasterizes in straight BGRA for the image atlas.
    pub(crate) fn rasterize_for_paint(
        &self,
        requested_size: Size<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>), usvg::Error> {
        const MAX_SUPERSAMPLED_PIXELS: i64 = 256 * 256;
        let pixels = i64::from(requested_size.width.0) * i64::from(requested_size.height.0);
        let factor = SMOOTH_SVG_SCALE_FACTOR as i32;
        let supersample = pixels <= MAX_SUPERSAMPLED_PIXELS
            && requested_size.width.0.max(requested_size.height.0) <= MAX_SIZE.0 / factor;
        let sample_size = if supersample {
            requested_size.map(|length| DevicePixels(length.0 * factor))
        } else {
            requested_size
        };
        let pixmap = rasterize_tree(&self.0, SvgSize::ExactSize(sample_size), MAX_SIZE)?;
        let mut bytes = if supersample {
            downsample_premultiplied(pixmap.data(), pixmap.width() as usize)
        } else {
            pixmap.take()
        };
        for pixel in bytes.chunks_exact_mut(4) {
            swap_rgba_pa_to_bgra(pixel);
        }
        Ok((requested_size, bytes))
    }
}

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

static SYSTEM_FONT_DB: LazyLock<usvg::fontdb::Database> = LazyLock::new(|| {
    #[cfg(any(test, feature = "test-support"))]
    SYSTEM_FONT_DB_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    db
});

#[cfg(any(test, feature = "test-support"))]
static SYSTEM_FONT_DB_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// An image resolver for SVG from untrusted files: no file path loads, and an oversize data: image is refused.
fn untrusted_image_href_resolver() -> usvg::ImageHrefResolver<'static> {
    usvg::ImageHrefResolver {
        resolve_data: Box::new(|mime, data, _, _| {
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
        resolve_string: Box::new(|_, _, _| None),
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
        Self {
            asset_source,
            fonts: Arc::new(OnceLock::new()),
            text_system: None,
        }
    }

    pub(crate) fn with_text_system(
        asset_source: Arc<dyn AssetSource>,
        text_system: Arc<crate::TextSystem>,
    ) -> Self {
        Self {
            text_system: Some(text_system),
            ..Self::new(asset_source)
        }
    }

    fn fonts(&self) -> &FontDatabase {
        self.fonts.get_or_init(|| {
            let mut db = SYSTEM_FONT_DB.clone();
            load_bundled_fonts(&*self.asset_source, &mut db);
            fix_generic_font_families(&mut db);
            FontDatabase::new(db)
        })
    }

    /// Parses SVG data into a [`ParsedSvg`] that can be rasterized at any scale.
    pub fn parse_svg(&self, bytes: &[u8]) -> Result<ParsedSvg, usvg::Error> {
        self.parse_with_image_paths(bytes, Box::new(|_, _, _| None))
    }

    fn parse_with_image_paths(
        &self,
        bytes: &[u8],
        resolve_string: usvg::ImageHrefStringResolverFn<'_>,
    ) -> Result<ParsedSvg, usvg::Error> {
        Self::parse_with(
            bytes,
            &PreviewFonts::new(self),
            usvg::ImageHrefResolver {
                resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                resolve_string,
            },
        )
    }

    /// Loads an SVG and its directly referenced images through `fs`. Relative
    /// paths are resolved against the document's directory. Up to 64 distinct
    /// paths are read, with a combined limit of 128 MiB. Missing, denied and
    /// oversized images are omitted. Nested SVGs cannot request further files.
    ///
    /// Paths may be absolute or contain `..`. Use [`Self::parse_svg`] for
    /// untrusted bytes that should not be able to request files.
    pub(crate) async fn load_svg(&self, path: &Path, fs: &dyn FileSystem) -> Result<ParsedSvg> {
        let bytes = fs.read(path, ReadLimit::Bytes(128 * 1024 * 1024)).await?;
        Ok(self.prepare_svg(&bytes, path, fs).await?)
    }

    pub(crate) async fn prepare_svg(
        &self,
        bytes: &[u8],
        path: &Path,
        fs: &dyn FileSystem,
    ) -> Result<ParsedSvg, usvg::Error> {
        const MAX_REFERENCES: usize = 64;
        const MAX_REFERENCED_BYTES: u64 = 128 * 1024 * 1024;

        let directory = path.parent().unwrap_or(Path::new(""));
        let paths = Mutex::new(Vec::new());
        let parsed = self.parse_with_image_paths(
            bytes,
            Box::new(|href, _, _| {
                let mut paths = paths.lock();
                if paths.len() >= MAX_REFERENCES || href.is_empty() || href.starts_with('#') {
                    return None;
                }
                if !Path::new(href).is_absolute() && url::Url::parse(href).is_ok() {
                    return None;
                }
                let path = directory.join(href);
                if !paths.contains(&path) {
                    paths.push(path);
                }
                None
            }),
        )?;
        let paths = paths.into_inner();
        if paths.is_empty() {
            return Ok(parsed);
        }
        drop(parsed);

        // Read in document order so each request can enforce the remaining budget.
        let mut remaining = MAX_REFERENCED_BYTES;
        let mut images = FxHashMap::default();
        for path in paths {
            if remaining == 0 {
                break;
            }
            let Ok(data) = fs.read(&path, ReadLimit::Bytes(remaining)).await else {
                continue;
            };
            let Some(left) = remaining.checked_sub(data.len() as u64) else {
                break;
            };
            remaining = left;
            images.insert(path, Arc::new(data));
        }

        self.parse_with_image_paths(
            bytes,
            Box::new(|href, options, resolvers| {
                let data = images.get(&directory.join(href))?;
                // usvg's text/plain resolver sniffs raster formats and otherwise
                // parses a nested SVG with external references disabled.
                (resolvers.image_href.resolve_data)("text/plain", data.clone(), options, resolvers)
            }),
        )
    }

    fn parse_with(
        bytes: &[u8],
        font: &dyn FontResolver,
        image_href: usvg::ImageHrefResolver<'_>,
    ) -> Result<ParsedSvg, usvg::Error> {
        static OPTIONS: LazyLock<usvg::Options> = LazyLock::new(usvg::Options::default);
        let contains_raster_image = AtomicBool::new(false);
        let usvg::ImageHrefResolver {
            resolve_data,
            resolve_string,
        } = image_href;
        let remember = |image: usvg::ImageKind| {
            if !matches!(image, usvg::ImageKind::SVG(_)) {
                contains_raster_image.store(true, Ordering::Relaxed);
            }
            image
        };
        let resolvers = usvg::Resolvers {
            font,
            image_href: usvg::ImageHrefResolver {
                resolve_data: Box::new(|mime, data, options, resolvers| {
                    resolve_data(mime, data, options, resolvers).map(remember)
                }),
                resolve_string: Box::new(|href, options, resolvers| {
                    resolve_string(href, options, resolvers).map(remember)
                }),
            },
        };
        let tree = usvg::Tree::from_data(bytes, &OPTIONS, &resolvers)?;
        Ok(ParsedSvg(
            tree,
            contains_raster_image.load(Ordering::Relaxed),
        ))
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
        let fonts = FontDatabase::new(db);
        let image_href = usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _, _| None),
            ..Default::default()
        };
        Self::parse_with(bytes, &fonts, image_href)
    }

    /// Counts full SVG system font database loads in this process.
    #[cfg(any(test, feature = "test-support"))]
    pub fn system_font_database_load_count(&self) -> usize {
        SYSTEM_FONT_DB_LOADS.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Parses SVG from an untrusted file: an `<image href>` to a file loads nothing.
    pub fn parse_svg_untrusted(&self, bytes: &[u8]) -> Result<ParsedSvg, usvg::Error> {
        Self::parse_with(
            bytes,
            &PreviewFonts::new(self),
            untrusted_image_href_resolver(),
        )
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

        let ParsedSvg(tree, _) = self.parse_svg(svg.as_bytes())?;
        Ok(underline_width(tree.root()))
    }

    /// Rasterizes a previously parsed SVG into an image buffer.
    pub fn render_parsed(
        &self,
        svg: &ParsedSvg,
        size: impl Into<SvgSize>,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let requested = size.into();
        let raster_size = match requested {
            SvgSize::ScaleFactor(scale) => SvgSize::ScaleFactor(scale * SMOOTH_SVG_SCALE_FACTOR),
            size => size,
        };
        let pixmap = rasterize_tree(&svg.0, raster_size, MAX_SIZE)?;
        let mut buffer =
            image::ImageBuffer::from_raw(pixmap.width(), pixmap.height(), pixmap.take()).unwrap();

        for pixel in buffer.chunks_exact_mut(4) {
            swap_rgba_pa_to_bgra(pixel);
        }

        let mut image = RenderImage::new(SmallVec::from_const([Frame::new(buffer)]));
        image.svg_display_size = Some(requested.resolve(svg.intrinsic_size()).map(crate::px));
        Ok(Arc::new(image))
    }

    pub(crate) fn render_svg_image(
        &self,
        svg: ParsedSvg,
        scale_factor: f32,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        let mut image = self.render_parsed(&svg, scale_factor)?;
        if !svg.1 {
            Arc::get_mut(&mut image).unwrap().svg = Some(Arc::new(svg));
        }
        Ok(image)
    }

    /// Renders the given bytes into an image buffer.
    pub fn render_single_frame(
        &self,
        bytes: &[u8],
        scale_factor: f32,
    ) -> Result<Arc<RenderImage>, usvg::Error> {
        self.render_svg_image(self.parse_svg(bytes)?, scale_factor)
    }

    pub(crate) fn with_svg<T>(
        &self,
        path: &str,
        content: SvgContent<'_>,
        f: impl FnOnce(&ParsedSvg) -> Result<T>,
    ) -> Result<Option<T>> {
        let parsed;
        let svg = match content {
            SvgContent::Embedded => {
                let Some(bytes) = self.asset_source.load(path)? else {
                    return Ok(None);
                };
                parsed = self.parse_svg(&bytes)?;
                &parsed
            }
            SvgContent::Bytes(bytes) => {
                parsed = self.parse_svg(bytes)?;
                &parsed
            }
            SvgContent::Parsed(svg) => svg,
        };
        f(svg).map(Some)
    }

    #[cfg(test)]
    fn render_pixmap(&self, bytes: &[u8], size: SvgSize) -> Result<Pixmap, usvg::Error> {
        let ParsedSvg(tree, _) = self.parse_svg(bytes)?;
        rasterize_tree(&tree, size, MAX_SIZE)
    }
}

/// Averages each 2x2 block of premultiplied RGBA pixels into one pixel.
///
/// Averaging premultiplied values weighs each color by its coverage, so transparent pixels
/// don't darken the edge and two colors separated by a gap don't muddy each other.
fn downsample_premultiplied(rgba: &[u8], width: usize) -> Vec<u8> {
    const { assert!(SMOOTH_SVG_SCALE_FACTOR == 2.) }
    let row = width * 4;
    let mut out = vec![0; rgba.len() / 4];
    for (rows, out_row) in rgba
        .chunks_exact(row * 2)
        .zip(out.chunks_exact_mut(row / 2))
    {
        let (top, bottom) = rows.split_at(row);
        for ((top, bottom), pixel) in top
            .chunks_exact(8)
            .zip(bottom.chunks_exact(8))
            .zip(out_row.chunks_exact_mut(4))
        {
            for channel in 0..4 {
                let sum = u16::from(top[channel])
                    + u16::from(top[channel + 4])
                    + u16::from(bottom[channel])
                    + u16::from(bottom[channel + 4]);
                pixel[channel] = ((sum + 2) / 4) as u8;
            }
        }
    }
    out
}

impl SvgSize {
    fn resolve(self, intrinsic: Size<f32>) -> Size<f32> {
        match self {
            Self::Size(size) => {
                let scale = size.width.0 as f32 / intrinsic.width;
                intrinsic.map(|side| side * scale)
            }
            Self::ExactSize(size) => size.map(|side| side.0 as f32),
            Self::ScaleFactor(scale) => intrinsic.map(|side| side * scale),
        }
    }
}

/// Limit pixmap dimensions to avoid texture allocation panics (#56466).
const MAX_SIZE: DevicePixels = DevicePixels(8192);

fn cap_pixmap_sides(width: f32, height: f32, max_dimension: DevicePixels) -> (f32, f32) {
    let limit = MAX_SIZE.min(max_dimension).0 as f32;
    if width.max(height) <= limit || width <= 0.0 || height <= 0.0 {
        return (width, height);
    }
    if width >= height {
        (limit, (height / width * limit).floor().max(1.0))
    } else {
        ((width / height * limit).floor().max(1.0), limit)
    }
}

fn rasterize_tree(
    tree: &usvg::Tree,
    size: SvgSize,
    max_dimension: DevicePixels,
) -> Result<Pixmap, usvg::Error> {
    let svg_size = tree.size();
    let Size { width, height } = size.resolve(Size::new(svg_size.width(), svg_size.height()));

    if width > MAX_SIZE.0 as f32 {
        log::warn!("Attempted to render pixmap where width ({width}) > MAX_SIZE ({MAX_SIZE:?})");
    }
    if height > MAX_SIZE.0 as f32 {
        log::warn!("Attempted to render pixmap where height ({height}) > MAX_SIZE ({MAX_SIZE:?})");
    }
    let (width, height) = cap_pixmap_sides(width, height, max_dimension);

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
    database: fontdb::Database,
    // The database is immutable after initialization, so face indices are stable keys.
    ids: Vec<fontdb::ID>,
    files: Mutex<FontFiles>,
    fallback_faces: Mutex<FxHashMap<(FontKey, char), Option<FontKey>>>,
}

struct FontFiles {
    data: FxHashMap<PathBuf, Arc<Vec<u8>>>,
    remaining_owned_bytes: u64,
}

impl FontDatabase {
    fn new(database: fontdb::Database) -> Self {
        Self {
            ids: database.faces().map(|face| face.id).collect(),
            database,
            files: Mutex::new(FontFiles {
                data: FxHashMap::default(),
                remaining_owned_bytes: MAX_OWNED_FONT_BYTES,
            }),
            fallback_faces: Mutex::default(),
        }
    }

    fn key(&self, id: fontdb::ID) -> Option<FontKey> {
        self.ids
            .iter()
            .position(|&face| face == id)
            .map(|i| FontKey(i as u64))
    }

    fn id(&self, key: FontKey) -> Option<fontdb::ID> {
        self.ids.get(usize::try_from(key.0).ok()?).copied()
    }
}

impl FontResolver for FontDatabase {
    fn select_font(&self, font: &usvg::Font) -> Option<FontKey> {
        use fontdb::Family;
        let fonts = self;
        let mut families = SmallVec::<[Family; 4]>::new();
        for family in font.families() {
            families.push(match family {
                usvg::FontFamily::Named(name) => Family::Name(name),
                usvg::FontFamily::Serif => Family::Serif,
                usvg::FontFamily::SansSerif => Family::SansSerif,
                usvg::FontFamily::Monospace => Family::Monospace,
                usvg::FontFamily::Cursive => Family::Cursive,
                usvg::FontFamily::Fantasy => Family::Fantasy,
            });
        }
        // Keep usvg's default serif fallback, then try sans-serif for system-ui.
        families.extend([Family::Serif, Family::SansSerif]);
        let id = fonts
            .database
            .query(&fontdb::Query {
                families: &families,
                weight: fontdb::Weight(font.weight()),
                stretch: font.stretch().into(),
                style: font.style().into(),
            })
            .or_else(|| fonts.ids.first().copied())?;
        fonts.key(id)
    }

    fn select_fallback(&self, ch: char, _: &usvg::Font, used: &[FontKey]) -> Option<FontKey> {
        self.select_fallback_impl(ch, used, EMOJI_FONT_FAMILIES)
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        let fonts = self;
        let (source, index) = fonts.database.face_source(fonts.id(key)?)?;
        let data = match source {
            fontdb::Source::Binary(data) | fontdb::Source::SharedFile(_, data) => data,
            fontdb::Source::File(path) => {
                // Cache by file so all faces of a collection share the same bytes.
                let mut files = fonts.files.lock();
                if let Some(data) = files.data.get(&path) {
                    return Some(FontData {
                        data: data.clone(),
                        index,
                    });
                }
                if std::fs::metadata(&path).ok()?.len() > files.remaining_owned_bytes {
                    // Keep uncached fonts available without holding the shared cache lock
                    // across a read that cannot populate it.
                    drop(files);
                    return Some(FontData::new(std::fs::read(&path).ok()?, index));
                }
                let data = Arc::new(std::fs::read(&path).ok()?);
                let size = data.len() as u64;
                if size <= files.remaining_owned_bytes {
                    files.remaining_owned_bytes -= size;
                    files.data.insert(path, data.clone());
                }
                data
            }
        };
        Some(FontData { data, index })
    }
}

impl FontDatabase {
    fn select_fallback_impl(
        &self,
        ch: char,
        used: &[FontKey],
        emoji_families: &[&str],
    ) -> Option<FontKey> {
        let fonts = self;
        let db = &fonts.database;
        cached_fallback_face(fonts, ch, used, |excluded| {
            let excluded = excluded
                .iter()
                .map(|&key| fonts.id(key))
                .collect::<Option<SmallVec<[_; 4]>>>()?;
            if !emoji_families.is_empty()
                && is_emoji_presentation(ch)
                && let Some(id) = select_emoji_font(ch, &excluded, db, emoji_families)
            {
                return fonts.key(id);
            }
            // Match usvg's FontdbResolver: retain at least one style attribute.
            let base = db.face(*excluded.first()?)?;
            db.faces()
                .find(|face| {
                    !excluded.contains(&face.id)
                        && (face.style == base.style
                            || face.weight == base.weight
                            || face.stretch == base.stretch)
                        && font_has_char(db, face.id, ch)
                })
                .and_then(|face| fonts.key(face.id))
        })
    }
}

/// Generic font families that a platform can resolve for SVG text.
#[derive(Clone, Copy)]
pub enum SvgFontFamily {
    /// Fonts with serifs.
    Serif,
    /// Fonts without serifs.
    SansSerif,
    /// Fonts with fixed glyph advances.
    Monospace,
    /// Handwritten-style fonts.
    Cursive,
    /// Decorative fonts.
    Fantasy,
}

struct PreviewFonts<'a> {
    renderer: &'a SvgRenderer,
    system: Option<Arc<dyn crate::PlatformTextSystem>>,
    faces: Mutex<SmallVec<[crate::FontId; 4]>>,
}

impl<'a> PreviewFonts<'a> {
    fn new(renderer: &'a SvgRenderer) -> Self {
        Self {
            renderer,
            system: renderer
                .text_system
                .as_ref()
                .map(|system| system.svg_platform()),
            faces: Mutex::default(),
        }
    }

    // Odd keys index the platform snapshot. Even keys index the discovery database.
    fn platform_key(&self, id: crate::FontId) -> FontKey {
        let mut faces = self.faces.lock();
        let index = if let Some(index) = faces.iter().position(|face| *face == id) {
            index
        } else {
            let index = faces.len();
            faces.push(id);
            index
        };
        FontKey(index as u64 * 2 + 1)
    }

    fn select_platform_font(&self, font: &usvg::Font) -> Option<FontKey> {
        let system = self.system.as_ref()?;
        let generic = |family| system.generic_svg_font_family(family);
        let mut families = font
            .families()
            .iter()
            .filter_map(|family| match family {
                usvg::FontFamily::Named(name) => Some(name.clone().into()),
                usvg::FontFamily::Serif => generic(SvgFontFamily::Serif),
                usvg::FontFamily::SansSerif => generic(SvgFontFamily::SansSerif),
                usvg::FontFamily::Monospace => generic(SvgFontFamily::Monospace),
                usvg::FontFamily::Cursive => generic(SvgFontFamily::Cursive),
                usvg::FontFamily::Fantasy => generic(SvgFontFamily::Fantasy),
            })
            .collect::<SmallVec<[_; 4]>>()
            .into_iter();
        let mut descriptor = crate::Font {
            weight: crate::FontWeight(f32::from(font.weight())),
            style: match font.style() {
                usvg::FontStyle::Normal => crate::FontStyle::Normal,
                usvg::FontStyle::Italic => crate::FontStyle::Italic,
                usvg::FontStyle::Oblique => crate::FontStyle::Oblique,
            },
            ..crate::Font::default()
        };
        while let Some(family) = families.next() {
            descriptor.family = family;
            if let Ok(id) = system.font_id(&descriptor)
                && system.font_data(id).is_some()
            {
                let fallbacks = families
                    .map(|family| family.to_string())
                    .collect::<Vec<_>>();
                if !fallbacks.is_empty() {
                    descriptor.fallbacks = Some(crate::FontFallbacks::from_fonts(fallbacks));
                    if let Ok(id) = system.font_id(&descriptor) {
                        return Some(self.platform_key(id));
                    }
                }
                return Some(self.platform_key(id));
            }
        }
        descriptor.family = generic(SvgFontFamily::SansSerif)?;
        let id = system.font_id(&descriptor).ok()?;
        system.font_data(id)?;
        Some(self.platform_key(id))
    }
}

impl FontResolver for PreviewFonts<'_> {
    fn select_font(&self, font: &usvg::Font) -> Option<FontKey> {
        self.select_platform_font(font).or_else(|| {
            self.renderer
                .fonts()
                .select_font(font)
                .map(|key| FontKey(key.0 * 2))
        })
    }

    fn select_fallback(&self, ch: char, font: &usvg::Font, used: &[FontKey]) -> Option<FontKey> {
        let ids = {
            let faces = self.faces.lock();
            used.iter()
                .filter(|key| !key.0.is_multiple_of(2))
                .filter_map(|key| faces.get((key.0 / 2) as usize).copied())
                .collect::<SmallVec<[_; 4]>>()
        };
        if let (Some(system), Some(primary)) = (&self.system, ids.first())
            && let Some(id) = system.svg_fallback_font(*primary, ch, &ids)
        {
            return Some(self.platform_key(id));
        }
        let fonts = self.renderer.fonts();
        let mut used = used
            .iter()
            .filter(|key| key.0.is_multiple_of(2))
            .map(|key| FontKey(key.0 / 2))
            .collect::<SmallVec<[_; 4]>>();
        if used.is_empty()
            && let Some(base) = fonts.select_font(font)
        {
            let id = fonts.id(base)?;
            if font_has_char(&fonts.database, id, ch) {
                return Some(FontKey(base.0 * 2));
            }
            used.push(base);
        }
        fonts
            .select_fallback_impl(ch, &used, EMOJI_FONT_FAMILIES)
            .map(|key| FontKey(key.0 * 2))
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        if key.0.is_multiple_of(2) {
            return self.renderer.fonts().load(FontKey(key.0 / 2));
        }
        let id = *self.faces.lock().get((key.0 / 2) as usize)?;
        let system = self.system.as_ref()?;
        Some(FontData {
            data: system.font_data(id)?,
            index: system.svg_font_index(id),
        })
    }
}

const MAX_CACHED_FALLBACK_FACES: usize = 16 * 1024;

fn cached_fallback_face(
    fontdb: &FontDatabase,
    ch: char,
    fonts: &[FontKey],
    mut select: impl FnMut(&[FontKey]) -> Option<FontKey>,
) -> Option<FontKey> {
    let Some(base) = fonts.first() else {
        return select(fonts);
    };
    let key = (*base, ch);
    let cached_face = fontdb.fallback_faces.lock().get(&key).copied();
    let face = match cached_face {
        Some(face) => face,
        None => {
            let face = select(&fonts[..1]);
            let mut fallback_faces = fontdb.fallback_faces.lock();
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

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn svg_supplied_fonts_prefer_the_emoji_face() -> Result<()> {
        // Both synthetic fallback faces cover U+2705. Load the monochrome face first.
        let mut fonts: Vec<crate::SharedFontData> = vec![Arc::new(IBM_PLEX_REGULAR)];
        for hex in include_str!("../test_fonts/svg-emoji-fallback.hex").lines() {
            let font = hex
                .as_bytes()
                .chunks_exact(2)
                .map(|byte| u8::from_str_radix(std::str::from_utf8(byte).unwrap(), 16).unwrap())
                .collect::<Vec<_>>();
            fonts.push(Arc::new(font));
        }
        let emoji = fonts.last().unwrap().clone();
        let renderer = SvgRenderer::new(Arc::new(()));
        let ParsedSvg(tree, _) = renderer.parse_svg_with_fonts(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
                <text id="line" y="25" font-family="IBM Plex Sans">&#x2705;</text>
            </svg>"#,
            fonts,
        )?;
        let Some(usvg::Node::Text(line)) = tree.node_by_id("line") else {
            panic!("expected SVG text");
        };
        let glyph = &line.layouted()[0].positioned_glyphs[0];
        assert_ne!(glyph.id.0, 0);
        assert!(
            tree.font(glyph.font).unwrap().as_bytes() == emoji.as_ref().as_ref(),
            "expected Noto Color Emoji to win over the earlier monochrome face"
        );
        Ok(())
    }

    #[test]
    fn svg_text_falls_back_to_format_13_glyphs() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let fallback = include_bytes!("../test_fonts/GpuiTestFormat13.ttf");
        let fonts: Vec<crate::SharedFontData> =
            vec![Arc::new(IBM_PLEX_REGULAR), Arc::new(&fallback[..])];
        let ParsedSvg(tree, _) = renderer.parse_svg_with_fonts(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
                <text id="line" y="25" font-family="IBM Plex Sans">&#xC5;&#xE000;</text>
            </svg>"#,
            fonts,
        )?;
        let Some(usvg::Node::Text(line)) = tree.node_by_id("line") else {
            panic!("expected SVG text");
        };
        let mut glyphs = line
            .layouted()
            .iter()
            .flat_map(|span| &span.positioned_glyphs);
        let primary = glyphs.next().unwrap();
        let replacement = glyphs.next().unwrap();
        assert_eq!(
            tree.font(primary.font).unwrap().as_bytes(),
            IBM_PLEX_REGULAR
        );
        assert_eq!(tree.font(replacement.font).unwrap().as_bytes(), fallback);
        assert_ne!(replacement.id.0, 0);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn svg_reads_relative_images_through_the_resource_filesystem() {
        use futures::future::BoxFuture;

        #[derive(Default)]
        struct Files(Mutex<Vec<PathBuf>>);

        impl FileSystem for Files {
            fn read<'a>(
                &'a self,
                path: &'a Path,
                _: ReadLimit,
            ) -> BoxFuture<'a, std::io::Result<Vec<u8>>> {
                Box::pin(async move {
                    self.0.lock().push(path.to_owned());
                    assert_eq!(path, Path::new("assets/tile.svg"));
                    Ok(
                        br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                      <rect width="4" height="8" fill="white"/>
                      <image href="nested.svg" x="4" width="4" height="8"/>
                    </svg>"#
                            .to_vec(),
                    )
                })
            }
        }

        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image href="tile.svg" width="8" height="8"/>
        </svg>"#;
        let files = Files::default();
        let renderer = SvgRenderer::new(Arc::new(()));
        let document =
            pollster::block_on(renderer.prepare_svg(bytes, Path::new("assets/main.svg"), &files))
                .unwrap();
        assert_eq!(files.0.into_inner(), [PathBuf::from("assets/tile.svg")]);

        let size = SvgSize::ExactSize(Size::new(DevicePixels(8), DevicePixels(8)));
        let image = renderer.render_parsed(&document, size).unwrap();
        let pixels = image.as_bytes(0).unwrap();
        assert_eq!((pixels[3], pixels[7 * 4 + 3]), (255, 0));
    }

    #[test]
    fn capping_svg_rasters_preserves_thin_sides_and_far_edges() -> Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="1">
                <rect x="300" width="20" height="1"/>
            </svg>"#,
        )?;
        let (size, alpha) = svg.render_alpha_mask(
            Size::new(DevicePixels(320), DevicePixels(1)),
            DevicePixels(32),
        )?;
        assert_eq!(size, Size::new(DevicePixels(32), DevicePixels(1)));
        assert_eq!(&alpha[29..], &[0, 255, 255]);
        Ok(())
    }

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
        let fonts = FontDatabase::new(database);
        fonts.files.lock().remaining_owned_bytes = IBM_PLEX_REGULAR.len() as u64;
        let (plex, lilex) = (FontKey(0), FontKey(1));

        assert_eq!(
            fonts.load(plex).unwrap().data.as_ref().as_ref(),
            IBM_PLEX_REGULAR
        );
        assert_eq!(
            fonts.load(lilex).unwrap().data.as_ref().as_ref(),
            LILEX_REGULAR
        );
        std::fs::write(&plex_path, b"changed")?;
        assert_eq!(
            fonts.load(plex).unwrap().data.as_ref().as_ref(),
            IBM_PLEX_REGULAR
        );
        assert_eq!(fonts.files.lock().remaining_owned_bytes, 0);
        assert_eq!(fonts.files.lock().data.len(), 1);
        std::fs::remove_file(&plex_path)?;
        std::fs::remove_file(&lilex_path)?;
        Ok(())
    }

    #[test]
    fn fallback_faces_are_remembered_until_excluded() {
        let database = db_with_bundled_fonts();
        let (base, fallback) = (FontKey(0), FontKey(1));
        let fontdb = FontDatabase::new(database);
        let selections = Cell::new(0);
        let fallback_face = |ch, fonts: &[FontKey]| {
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
        let fonts = FontDatabase::new(db);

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
        SvgRenderer::parse_with(svg.as_bytes(), &fonts, usvg::ImageHrefResolver::default())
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
        let expected = SvgRenderer::parse_with(
            bytes,
            &usvg::FontdbResolver::new(move || db),
            usvg::ImageHrefResolver::default(),
        )?;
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
        assert!(
            (resolver.resolve_string)("/dev/zero", &options, &usvg::Resolvers::default()).is_none()
        );
        assert!(
            (resolver.resolve_string)("/etc/hostname", &options, &usvg::Resolvers::default())
                .is_none()
        );
        assert!(
            (resolver.resolve_string)(
                "https://example.com/a.png",
                &options,
                &usvg::Resolvers::default()
            )
            .is_none()
        );
    }

    #[test]
    fn untrusted_data_images_stay_within_the_byte_bound() {
        let resolver = untrusted_image_href_resolver();
        let options = usvg::Options::default();
        let small = Arc::new(png_with_size(1, 1));
        let kept = (resolver.resolve_data)(
            "image/png",
            small.clone(),
            &options,
            &usvg::Resolvers::default(),
        );
        assert!(matches!(kept, Some(usvg::ImageKind::PNG(data)) if Arc::ptr_eq(&data, &small)));
        let mut oversized = decodable_png();
        oversized.resize((UNTRUSTED_IMAGE_MAX_BYTES + 1) as usize, 0);
        assert!(image::load_from_memory_with_format(&oversized, image::ImageFormat::Png).is_ok());
        let big = Arc::new(oversized);
        assert!(
            (resolver.resolve_data)("image/png", big, &options, &usvg::Resolvers::default())
                .is_none()
        );
        assert!(
            (resolver.resolve_data)(
                "image/svg+xml",
                small,
                &options,
                &usvg::Resolvers::default()
            )
            .is_none()
        );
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
            (resolver.resolve_data)(
                "image/png",
                data,
                &usvg::Options::default(),
                &usvg::Resolvers::default()
            ),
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
            (resolver.resolve_data)(mime, Arc::new(data), &options, &usvg::Resolvers::default())
                .is_some()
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
            (resolver.resolve_data)(
                "image/gif",
                Arc::new(encoded),
                &usvg::Options::default(),
                &usvg::Resolvers::default()
            )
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
            (resolver.resolve_data)(
                "image/gif",
                Arc::new(valid),
                &usvg::Options::default(),
                &usvg::Resolvers::default()
            )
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
