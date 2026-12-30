//! A window that drew far more than usual gives the memory back and looks the same afterwards.

use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Context, IntoElement, ParentElement as _,
    PlatformHeadlessRenderer, Render, Styled as _, TestAppContext, Window, WindowVisibility,
    canvas, div, fill, point, px, rgb, size,
};
use gpui_devtools::HeadlessBackend;
use gpui_renderer_wgpu::WgpuHeadlessRenderer;

use crate::contrast::text_system;

const QUADS: usize = 100_000;

/// A short text, or 100,000 quads under text in 60 sizes.
struct Page {
    is_large: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let page = div()
            .size_full()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x1f5fbf));
        if !self.is_large {
            return page.child("Thin strokes, il. 0123456789");
        }
        let quads = canvas(
            |_, _, _| (),
            |_, (), window, _| {
                for index in 0..QUADS {
                    let origin = point(px((index % 400) as f32), px((index / 400) as f32));
                    let bounds = Bounds::new(origin, size(px(1.), px(1.)));
                    window.paint_quad(fill(bounds, rgb(index as u32)));
                }
            },
        );
        page.child(quads).children((8..68).map(|font_size| {
            div()
                .absolute()
                .text_size(px(font_size as f32))
                .child("The quick brown fox jumps over the lazy dog, 0123456789")
        }))
    }
}

/// What the process holds in memory, in MiB, as the kernel counts it.
fn resident_mib() -> Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .context("the kernel tells the resident size")?;
    let kib: u64 = line.trim().trim_end_matches(" kB").parse()?;
    Ok(kib / 1024)
}

fn quad_capacity(cx: &mut TestAppContext, window: AnyWindowHandle) -> Result<usize> {
    cx.update_window(window, |_, window, _| {
        window.rendered_scene().quads.capacity()
    })
}

#[test]
fn a_hidden_window_gives_a_spike_back_and_looks_the_same_when_it_returns() -> Result<()> {
    let mut cx = TestAppContext::builder()
        .with_text_system(text_system()?)
        .with_renderer_factory(|| {
            let renderer = WgpuHeadlessRenderer::with_backend(HeadlessBackend::Software)?;
            Ok(Some(Box::new(renderer) as Box<dyn PlatformHeadlessRenderer>))
        })
        .build();
    let window = cx.open_headless_window(size(px(400.), px(250.)), |_, cx| {
        cx.new(|_| Page { is_large: false })
    })?;
    let handle = AnyWindowHandle::from(window);
    let show = |cx: &mut TestAppContext, is_large| {
        cx.update(|cx| {
            window.update(cx, |page, _, cx| {
                page.is_large = is_large;
                cx.notify();
            })
        })?;
        cx.capture_screenshot(handle)
    };

    let small = show(&mut cx, false)?;
    let base = resident_mib()?;
    let large = show(&mut cx, true)?;
    assert!(small != large);
    show(&mut cx, true)?;
    // Once, so the frame that is off screen last held the spike.
    assert!(show(&mut cx, false)? == small);
    let spiked_quads = quad_capacity(&mut cx, handle)?;
    let spiked = resident_mib()?;

    cx.platform()
        .window(handle)
        .expect("open simulated window")
        .simulate_visibility_change(WindowVisibility::Hidden);
    cx.advance_clock(Duration::from_secs(1));
    cx.run_until_parked_with_frame();
    let trimmed_quads = quad_capacity(&mut cx, handle)?;
    // The heap follows 2 seconds later, once the GPU's buffers are gone too.
    std::thread::sleep(Duration::from_millis(200));
    cx.advance_clock(Duration::from_secs(2));
    cx.run_until_parked_with_frame();
    let trimmed = resident_mib()?;
    println!(
        "resident MiB: before {base}, spiked {spiked}, trimmed {trimmed}; \
         room for quads: spiked {spiked_quads}, trimmed {trimmed_quads}"
    );
    assert!(spiked_quads >= QUADS);
    assert!(trimmed_quads < 100);

    cx.platform()
        .window(handle)
        .expect("open simulated window")
        .simulate_visibility_change(WindowVisibility::Visible);
    assert!(show(&mut cx, false)? == small);
    assert!(show(&mut cx, true)? == large);
    assert!(show(&mut cx, false)? == small);
    Ok(())
}
