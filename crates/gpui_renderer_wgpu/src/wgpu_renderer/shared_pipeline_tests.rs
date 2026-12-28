//! Windows on one device share their pipelines.

use super::tests::{assert_pixel, device_size, renderer_with_own_pipelines, solid_quad};
use super::*;
use gpui::PlatformHeadlessRenderer as _;
use wgpu::{CompositeAlphaMode, TextureFormat};

fn core(
    context: &WgpuContext,
    format: TextureFormat,
    alpha: CompositeAlphaMode,
) -> WgpuRendererCore {
    let atlas = Arc::new(WgpuAtlas::from_context(context));
    WgpuRendererCore::new(context, atlas, format, alpha)
}

#[test]
fn windows_of_one_kind_share_one_set_of_pipelines() -> anyhow::Result<()> {
    let mut first = renderer_with_own_pipelines()?;
    let context = first.context.clone();
    let format = first.core.target_format;
    let mut second = WgpuHeadlessRenderer::from_context(context.clone(), format)?;
    let built = || context.pipelines().built.lock().len();
    assert!(Arc::ptr_eq(
        &first.core.resources.pipelines,
        &second.core.resources.pipelines
    ));
    assert_eq!(built(), 1, "two windows, one build");

    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., 16., 16., gpui::red()));
    scene.finish();
    let image = first.render_scene_to_image(&scene, device_size(16, 16))?;
    assert_pixel(&image, 8, 8, [255, 0, 0, 255]);
    drop(first);
    assert!(second.render_scene_to_image(&scene, device_size(16, 16))? == image);

    let transparent = core(&context, format, CompositeAlphaMode::PreMultiplied);
    let other_format = match format {
        TextureFormat::Bgra8Unorm => TextureFormat::Rgba8Unorm,
        _ => TextureFormat::Bgra8Unorm,
    };
    let other = core(&context, other_format, CompositeAlphaMode::Opaque);
    assert_eq!(built(), 3, "one more for each other kind of window");
    let opaque = &second.core.resources.pipelines;
    for pipelines in [&transparent.resources.pipelines, &other.resources.pipelines] {
        assert!(!Arc::ptr_eq(opaque, pipelines));
    }
    // Subpixel text blends the same way whatever the alpha mode is.
    assert!(Arc::ptr_eq(
        &opaque.subpixel_sprites,
        &transparent.resources.pipelines.subpixel_sprites
    ));
    assert!(!Arc::ptr_eq(
        &opaque.subpixel_sprites,
        &other.resources.pipelines.subpixel_sprites
    ));
    Ok(())
}

#[test]
fn a_window_that_becomes_transparent_and_back_builds_nothing_new() -> anyhow::Result<()> {
    let mut renderer = renderer_with_own_pipelines()?;
    let context = renderer.context.clone();
    let format = renderer.core.target_format;
    let first = Arc::clone(&renderer.core.resources.pipelines);
    for alpha in [
        CompositeAlphaMode::PreMultiplied,
        CompositeAlphaMode::Opaque,
    ]
    .repeat(3)
    {
        renderer.core.switch_pipelines(format, alpha);
        assert_eq!(renderer.core.resources.pipelines.key.alpha_mode, alpha);
    }
    assert!(Arc::ptr_eq(&first, &renderer.core.resources.pipelines));
    assert_eq!(context.pipelines().built.lock().len(), 2);
    Ok(())
}

#[test]
fn threads_that_ask_at_once_get_the_same_pipelines() -> anyhow::Result<()> {
    let renderer = renderer_with_own_pipelines()?;
    let shared = renderer.context.pipelines();
    let format = renderer.core.target_format;
    let key = PipelineKey::new(format, CompositeAlphaMode::PreMultiplied, false);
    let sets: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let pipelines = shared.get(key);
                    if renderer.core.dual_source_blending {
                        shared.ensure_subpixel_pipeline(&pipelines);
                    }
                    pipelines
                })
            })
            .collect();
        let sets = threads.into_iter().map(|thread| thread.join());
        sets.map(|set| set.expect("the thread builds")).collect()
    });
    assert!(sets.iter().all(|set| Arc::ptr_eq(set, &sets[0])));
    assert_eq!(shared.built.lock().len(), 2, "the renderer's and this one");
    Ok(())
}

#[test]
fn pipelines_go_with_the_last_window_and_context_that_use_them() -> anyhow::Result<()> {
    let renderer = renderer_with_own_pipelines()?;
    let replacement = renderer_with_own_pipelines()?;
    assert!(
        !Arc::ptr_eq(
            &renderer.core.resources.pipelines,
            &replacement.core.resources.pipelines
        ),
        "a context that replaces another one starts over"
    );

    let shared = Arc::downgrade(renderer.context.pipelines());
    let pipelines = Arc::downgrade(&renderer.core.resources.pipelines);
    let context = renderer.context.clone();
    drop(renderer);
    assert!(pipelines.upgrade().is_some(), "kept for the next window");
    drop(context);
    assert!(pipelines.upgrade().is_none() && shared.upgrade().is_none());
    Ok(())
}
