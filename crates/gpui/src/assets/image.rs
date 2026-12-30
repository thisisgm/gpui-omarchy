use crate::{App, Global, ImageFormat, ImageSource, RenderImage, SvgRenderer, Window, hash};
use anyhow::{Context as _, Result};
use gpui_util::collections::FxHashMap;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

/// An image, with a format and certain bytes
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The image format the bytes represent (e.g. PNG)
    pub format: ImageFormat,
    /// The raw image bytes
    pub bytes: Vec<u8>,
    /// The unique ID for the image
    pub id: u64,
}

#[derive(Default)]
struct ImageAssetClaims(FxHashMap<u64, usize>);

impl Global for ImageAssetClaims {}

impl Hash for Image {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.id);
    }
}

impl Image {
    /// An empty image containing no data
    pub fn empty() -> Self {
        Self::from_bytes(ImageFormat::PNG, Vec::new())
    }

    /// Create an image from a format and bytes
    pub fn from_bytes(format: ImageFormat, bytes: Vec<u8>) -> Self {
        Self {
            id: hash(&(&format, &bytes)),
            format,
            bytes,
        }
    }

    /// Get this image's ID
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Use the GPUI `use_asset` API to make this image renderable
    pub fn use_render_image(
        self: Arc<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        ImageSource::Image(self)
            .use_data(None, window, cx)
            .and_then(|result| result.ok())
    }

    /// Use the GPUI `get_asset` API to make this image renderable
    pub fn get_render_image(
        self: Arc<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<RenderImage>> {
        ImageSource::Image(self)
            .get_data(None, window, cx)
            .and_then(|result| result.ok())
    }

    /// Use the GPUI `remove_asset` API to drop this image, if possible.
    pub fn remove_asset(self: Arc<Self>, cx: &mut App) {
        ImageSource::Image(self).remove_asset(cx);
    }

    /// Records a user of this image's decoded asset, so that [`Self::release_asset`] keeps
    /// the asset cached until every claim is released.
    pub fn claim_asset(&self, cx: &mut App) {
        *cx.default_global::<ImageAssetClaims>()
            .0
            .entry(self.id)
            .or_default() += 1;
    }

    /// Releases a claim from [`Self::claim_asset`], and removes the decoded asset once no
    /// claims remain.
    pub fn release_asset(self: Arc<Self>, cx: &mut App) {
        let claims = &mut cx.default_global::<ImageAssetClaims>().0;
        match claims.get_mut(&self.id) {
            Some(count) if *count > 1 => *count -= 1,
            _ => {
                claims.remove(&self.id);
                self.remove_asset(cx);
            }
        }
    }

    /// Check whether this image is present in GPUI's asset cache (loading or
    /// loaded), without fetching it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_asset_cached(self: &Arc<Self>, cx: &App) -> bool {
        ImageSource::Image(self.clone()).is_asset_cached(cx)
    }

    /// Convert the clipboard image to an `ImageData` object.
    pub fn to_image_data(&self, svg_renderer: SvgRenderer) -> Result<Arc<RenderImage>> {
        self.to_image_data_with(svg_renderer, &crate::DefaultImageDecoder)
    }

    /// Decode an encoded clipboard image with the supplied raster decoder.
    pub fn to_image_data_with(
        &self,
        svg_renderer: SvgRenderer,
        decoder: &dyn crate::ImageDecoder,
    ) -> Result<Arc<RenderImage>> {
        if self.format == ImageFormat::SVG {
            return svg_renderer
                .render_single_frame(&self.bytes, 1.0)
                .map_err(Into::into);
        }
        decoder
            .decode(
                &self.bytes,
                Some(&self.format),
                crate::ImageDecodeLimits::default(),
            )?
            .map(Arc::new)
            .with_context(|| format!("no decoder for {}", self.format.mime_type()))
    }

    /// Get the format of the clipboard image
    pub fn format(&self) -> ImageFormat {
        self.format.clone()
    }

    /// Get the raw bytes of the clipboard image
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::size;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn test_image_to_image_data_applies_exif_orientation() {
        let image = Image::from_bytes(
            ImageFormat::JPEG,
            include_bytes!("../../examples/image/exif-orientation-rotate-180.jpg").to_vec(),
        );

        let render_image = image.to_image_data(SvgRenderer::new(Arc::new(()))).unwrap();

        assert_eq!(render_image.size(0), size(16.into(), 32.into()));

        let bytes = render_image.as_bytes(0).unwrap();
        assert_eq!(&bytes[..4], &[255, 255, 255, 255]);
        assert_eq!(&bytes[(16 * 32 - 1) * 4..], &[0, 0, 0, 255]);
    }

    #[test]
    fn test_svg_image_to_image_data_converts_to_bgra() {
        let image = Image::from_bytes(
            ImageFormat::SVG,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">
<rect width="1" height="1" fill="#38BDF8"/>
</svg>"##
                .to_vec(),
        );

        let render_image = image.to_image_data(SvgRenderer::new(Arc::new(()))).unwrap();
        let bytes = render_image.as_bytes(0).unwrap();

        for pixel in bytes.chunks_exact(4) {
            assert_eq!(pixel, &[0xF8, 0xBD, 0x38, 0xFF]);
        }
    }

    #[test]
    fn test_animated_webp_image_to_image_data_decodes_frames() {
        // 1x1 2-frame animated WebP (frame 0: red, frame 1: blue, 100ms delay each).
        const ANIMATED_WEBP: &[u8] = &[
            82, 73, 70, 70, 192, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 255, 255, 255, 255, 0, 0, 65, 78, 77, 70,
            72, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0, 2, 86, 80, 56, 32, 48, 0,
            0, 0, 208, 1, 0, 157, 1, 42, 1, 0, 1, 0, 2, 0, 52, 37, 160, 2, 116, 186, 1, 248, 0, 3,
            176, 0, 254, 240, 196, 11, 255, 32, 185, 97, 117, 200, 215, 255, 32, 63, 228, 7, 252,
            128, 255, 248, 242, 0, 0, 0, 65, 78, 77, 70, 68, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 100, 0, 0, 0, 86, 80, 56, 32, 44, 0, 0, 0, 148, 1, 0, 157, 1, 42, 1, 0, 1, 0, 0,
            0, 52, 37, 160, 2, 116, 186, 0, 3, 152, 0, 254, 249, 147, 111, 255, 144, 31, 255, 144,
            31, 255, 144, 31, 255, 32, 63, 226, 23, 123, 32, 48, 0,
        ];

        let image = Image::from_bytes(ImageFormat::WEBP, ANIMATED_WEBP.to_vec());
        let render_image = image.to_image_data(SvgRenderer::new(Arc::new(()))).unwrap();

        assert_eq!(render_image.frame_count(), 2);
        assert_eq!(render_image.size(0), size(1.into(), 1.into()));
        assert_eq!(render_image.frame_duration(0), Duration::from_millis(100));
        assert_eq!(render_image.frame_duration(1), Duration::from_millis(100));
    }
}
