//! Compact sprites look like full ones and take up less.

use super::damage_tests::{mono_glyph, turned};
use super::tests::{device_size, solid_quad};
use super::*;
use crate::test_allocator::{Allocated, allocated_by};
use gpui::{
    ContentMask, Hsla, PlatformHeadlessRenderer as _, Quad, SpriteAnimationId,
    TransformationMatrix, hsla,
};

const SIZE: (i32, i32) = (1000, 1000);

fn sprite(atlas: &WgpuAtlas, id: u32, x: f32, y: f32, color: Hsla) -> MonochromeSprite {
    let tile = mono_glyph(atlas, id);
    let size = tile.bounds.size;
    let (width, height) = (size.width.0 as f32, size.height.0 as f32);
    let window = solid_quad(0., 0., SIZE.0 as f32, SIZE.1 as f32, color).bounds;
    MonochromeSprite {
        edge_fade: [0.; 4],
        order: 0,
        animation: SpriteAnimationId::NONE,
        tile,
        bounds: solid_quad(x, y, width, height, color).bounds,
        content_mask: ContentMask { bounds: window },
        color,
        transformation: TransformationMatrix::unit(),
    }
}

/// An editor: 50 lines of 100 glyphs, with a color for each kind of word and a line highlight.
fn editor(atlas: &WgpuAtlas) -> Scene {
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., 1000., 1000., hsla(0.6, 0.2, 0.1, 1.)));
    scene.insert_primitive(solid_quad(0., 200., 1000., 20., hsla(0.6, 0.2, 0.2, 1.)));
    for index in 0..5_000_u32 {
        let (column, line) = (index % 100, index / 100);
        let color = hsla(((column / 7 + line) % 8) as f32 / 8., 0.6, 0.7, 1.);
        let (x, y) = (column as f32 * 9.5 + 10., line as f32 * 20. + 4.);
        let mut sprite = sprite(atlas, (index * 7 + line) % 90, x, y, color);
        sprite.bounds.origin = sprite.bounds.origin.map(|value| value.floor());
        scene.insert_primitive(sprite);
    }
    scene.finish();
    scene
}

/// Batches that can be packed between ones that can't, for each reason there is.
fn mixed(atlas: &WgpuAtlas) -> Scene {
    let mut scene = Scene::default();
    for band in 0..12_u32 {
        let y = band as f32 * 80.;
        // Covering the previous band a little keeps its sprites in a batch of their own.
        scene.insert_primitive(solid_quad(
            0.,
            y - 60.,
            900.,
            140.,
            hsla(0.1, 0.5, 0.2, 0.9),
        ));
        for index in 0..200_u32 {
            let colors = if band % 4 == 1 { 200 } else { 60 };
            let color = hsla((index % colors) as f32 / 200., 0.8, 0.6, 0.8);
            let (x, y) = (
                (index % 80) as f32 * 11.3,
                y + (index / 80) as f32 * 13.7 - 3.,
            );
            let mut sprite = sprite(atlas, index % 90, x, y, color);
            match band % 4 {
                2 if index % 50 == 3 => {
                    sprite.transformation = turned(sprite.bounds, index as f32);
                }
                3 if index == 100 => sprite.bounds.size.width.0 = 20.5,
                _ if index % 3 == 0 => {
                    sprite.content_mask.bounds.size.width.0 = 400.5;
                }
                _ => {}
            }
            scene.insert_primitive(sprite);
        }
    }
    scene.finish();
    scene
}

struct Drawn {
    image: image::RgbaImage,
    /// All instance data of the frame.
    bytes: u64,
    kinds: Vec<bool>,
}

fn draw(
    renderer: &mut WgpuHeadlessRenderer,
    scene: &Scene,
    compact: bool,
) -> anyhow::Result<Drawn> {
    let storage = !renderer.core.uses_texture_instance_data;
    renderer.core.compact_sprites = CompactSprites::new(compact && storage);
    let image = renderer.render_scene_to_image(scene, device_size(SIZE.0, SIZE.1))?;
    let runs = renderer.core.compact_sprites.runs.iter();
    Ok(Drawn {
        image,
        bytes: renderer.core.frame_instances.offset,
        kinds: runs.map(|run| run.first_compact.is_some()).collect(),
    })
}

#[test]
fn compact_sprites_look_exactly_like_full_ones() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let atlas = renderer.core.atlas.clone();
    let storage = !renderer.core.uses_texture_instance_data;
    let backend = renderer.core.adapter_info.backend;
    for (name, scene) in [("editor", editor(&atlas)), ("mixed", mixed(&atlas))] {
        let full = draw(&mut renderer, &scene, false)?;
        let compact = draw(&mut renderer, &scene, true)?;
        assert_eq!(full.kinds, [false]);
        let differing = full.image.pixels().zip(compact.image.pixels());
        let differing = differing.filter(|(full, compact)| full != compact).count();
        println!(
            "{backend:?}, storage buffers: {storage}, {name}: {differing} pixels differ, \
             runs (compact or not): {:?}",
            compact.kinds
        );
        assert_eq!(differing, 0, "{name}");
        let colors: std::collections::HashSet<_> = full.image.pixels().collect();
        assert!(colors.len() > 100, "{name} shows its glyphs");
        if name == "mixed" && storage {
            assert_eq!(compact.kinds, [true, false].repeat(3), "{name}");
        }
    }
    Ok(())
}

#[test]
fn a_frame_of_5000_glyphs_uploads_less_than_a_quarter() -> anyhow::Result<()> {
    let mut renderer = WgpuHeadlessRenderer::new()?;
    let atlas = renderer.core.atlas.clone();
    let scene = editor(&atlas);
    assert_eq!(scene.monochrome_sprites.len(), 5_000);
    let backend = renderer.core.adapter_info.backend;
    if renderer.core.uses_texture_instance_data {
        println!("{backend:?} has no storage buffers, so its sprites stay as they are");
        return Ok(());
    }

    let full = draw(&mut renderer, &scene, false)?;
    let compact = draw(&mut renderer, &scene, true)?;
    let saved = 100. * (1. - compact.bytes as f64 / full.bytes as f64);
    println!(
        "{backend:?}: 5,000 glyphs upload {} bytes a frame as full sprites and {} as compact ones, \
         {saved:.1}% less",
        full.bytes, compact.bytes
    );
    let quads = 2 * size_of::<Quad>() as u64;
    // Each array starts on a multiple of its stride.
    let takes_up = |bytes: u64, expected: u64| (expected..expected + 256).contains(&bytes);
    let full_stride = size_of::<MonochromeSprite>() as u64;
    assert!(takes_up(full.bytes, quads + 5_000 * full_stride));
    assert!(takes_up(compact.bytes, quads + 5_000 * 24 + 8 * 32));

    let mut written = Ok(());
    let allocated = allocated_by(|| {
        written = renderer
            .core
            .write_monochrome_sprites(&scene, &mut u64::default());
    });
    written?;
    renderer.core.instance_staging.clear();
    println!("packing and staging 5,000 glyphs again allocates {allocated:?}");
    assert_eq!(allocated, Allocated::default());

    // wgpu allocates for itself, and more while other tests draw. That stays far below the size of
    // the instance data, which has to be reused.
    let mut result = Ok(());
    let size = device_size(SIZE.0, SIZE.1);
    let whole = allocated_by(|| result = renderer.render_scene(&scene, size));
    result?;
    println!("a whole frame, with wgpu, allocates {whole:?}");
    assert!((whole.bytes as u64) < compact.bytes / 2, "{whole:?}");
    Ok(())
}
