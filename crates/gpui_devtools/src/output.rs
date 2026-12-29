//! Files the tools write.

use std::{
    fs::{File, OpenOptions},
    io::Write as _,
    path::Path,
};

use anyhow::{Context as _, Result};
use gpui::BgraImage;
use image::{ImageFormat, RgbaImage};
use serde::Serialize;

/// Opens a file to replace it, unless the path is a symbolic link.
fn create(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options
        .open(path)
        .with_context(|| format!("writing {}", path.display()))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut json = serde_json::to_vec_pretty(value)?;
    json.push(b'\n');
    create(path)?
        .write_all(&json)
        .with_context(|| format!("writing {}", path.display()))
}

pub(crate) fn encode_png(image: BgraImage) -> Result<Vec<u8>> {
    let mut png = std::io::Cursor::new(Vec::new());
    let size = image.size();
    let rgba = RgbaImage::from_raw_bgra(size.width.into(), size.height.into(), image.into_bytes())
        .context("converting screenshot for PNG output")?;
    rgba.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
}

pub(crate) fn write_png(path: &Path, image: BgraImage) -> Result<()> {
    create(path)?
        .write_all(&encode_png(image)?)
        .with_context(|| format!("writing {}", path.display()))
}
