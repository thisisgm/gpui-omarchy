use super::*;
use crate::{HeadlessWindows, RenderSvgParams, TestAppContext, WindowHandle, red};

const SECOND: Duration = Duration::from_secs(1);
const SPIKE: usize = 5_000;

/// Shows as many elements as it is told to, each with a background.
struct Quads(usize);

impl Render for Quads {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::div().children((0..self.0).map(|index| {
            crate::div()
                .absolute()
                .left(px((index % 100) as f32))
                .top(px((index / 100) as f32))
                .size(px(1.))
                .bg(red())
        }))
    }
}

fn draw(cx: &mut TestAppContext, window: WindowHandle<Quads>, quads: usize) {
    window
        .update(cx, |view, _, cx| {
            view.0 = quads;
            cx.notify();
        })
        .unwrap();
    if let Some(native) = cx.platform().window(window.into()) {
        native.simulate_scheduled_frame();
    } else {
        cx.update_window(window.into(), |_, window, cx| window.draw(cx))
            .unwrap();
    }
    cx.run_until_parked();
}

/// Draws a large frame into both of the window's frames, then a single small one, so the frame that
/// is off screen last held a large one.
fn draw_spike(cx: &mut TestAppContext, window: WindowHandle<Quads>) {
    for quads in [SPIKE, SPIKE, 1] {
        draw(cx, window, quads);
    }
    let before = capacity(cx, window);
    assert!(before.is_spiked(), "{before:?}");
}

fn spike(cx: &mut TestAppContext) -> WindowHandle<Quads> {
    let window = cx.add_window(|_, _| Quads(1));
    draw_spike(cx, window);
    window
}

/// Tells the app that memory is low, as the platform does.
fn warn(cx: &TestAppContext) {
    let callback = &cx.platform().memory_warning_callback;
    let mut warn = callback.take().expect("the app listens for warnings");
    warn();
    callback.replace(Some(warn));
}

/// Moves the clock and runs what is due.
fn pass(cx: &TestAppContext, time: Duration) {
    cx.advance_clock(time);
    cx.run_until_parked();
}

#[derive(Debug, PartialEq)]
struct Capacity {
    /// Of the frame on screen and the next one.
    quads: [usize; 2],
    nodes: [usize; 2],
    arena_bytes: usize,
}

impl Capacity {
    fn is_spiked(&self) -> bool {
        self.quads.iter().all(|quads| *quads >= SPIKE)
    }

    fn is_small(&self) -> bool {
        self.quads.iter().all(|quads| *quads <= 64)
            && self.nodes.iter().all(|nodes| *nodes <= 64)
            && self.arena_bytes == 1024 * 1024
    }
}

fn capacity(cx: &mut TestAppContext, window: WindowHandle<Quads>) -> Capacity {
    window
        .update(cx, |_, window, cx| {
            let frames = [&window.rendered_frame, &window.next_frame];
            Capacity {
                quads: frames.map(|frame| frame.scene.quads.capacity()),
                nodes: frames.map(|frame| frame.dispatch_tree.nodes.capacity()),
                arena_bytes: cx.element_arena.borrow().capacity(),
            }
        })
        .unwrap()
}

#[gpui::test]
fn a_hidden_window_gives_a_spike_back_after_a_second(cx: &mut TestAppContext) {
    let window = spike(cx);
    let before = capacity(cx, window);
    assert!(before.is_spiked(), "{before:?}");

    let platform_window = cx.platform().expect_window(window.into());
    platform_window.simulate_visibility_change(WindowVisibility::Hidden);
    pass(cx, SECOND / 2);
    platform_window.simulate_visibility_change(WindowVisibility::Visible);
    pass(cx, SECOND);
    assert_eq!(
        capacity(cx, window),
        before,
        "it was only gone for a moment"
    );

    platform_window.simulate_visibility_change(WindowVisibility::Hidden);
    pass(cx, SECOND);
    let after = capacity(cx, window);
    assert!(after.is_small(), "{after:?}");
    println!("before {before:?}, after {after:?}");
}

#[gpui::test]
fn an_idle_window_keeps_what_recent_frames_needed(cx: &mut TestAppContext) {
    let window = spike(cx);
    let before = capacity(cx, window);
    pass(cx, SECOND * 11);
    let idle = capacity(cx, window);
    assert!(idle.is_spiked(), "the spike was two frames ago: {idle:?}");

    // Each of the two frames sees every other draw.
    for _ in 0..400 {
        draw(cx, window, 1);
    }
    pass(cx, SECOND * 9);
    assert!(capacity(cx, window).is_spiked());
    pass(cx, SECOND * 40);
    let after = capacity(cx, window);
    assert!(after.is_small(), "before {before:?}, after {after:?}");
}

#[gpui::test]
fn a_window_that_draws_keeps_its_buffers(cx: &mut TestAppContext) {
    let window = spike(cx);
    let before = capacity(cx, window);
    for _ in 0..60 {
        draw(cx, window, 1);
        pass(cx, SECOND * 9);
    }
    assert_eq!(capacity(cx, window), before);
}

#[gpui::test]
fn a_memory_warning_trims_a_window_that_draws(cx: &mut TestAppContext) {
    let window = spike(cx);
    warn(cx);
    draw(cx, window, 1);
    pass(cx, SECOND / 2);
    assert!(
        capacity(cx, window).is_spiked(),
        "a short warning is ignored"
    );
    draw(cx, window, 1);
    pass(cx, SECOND / 2);
    let after = capacity(cx, window);
    assert!(after.is_small(), "{after:?}");

    // The next one has to wait, however often the system warns.
    draw_spike(cx, window);
    for _ in 0..29 {
        warn(cx);
        draw(cx, window, 1);
        pass(cx, SECOND);
        assert!(capacity(cx, window).is_spiked());
    }
    pass(cx, SECOND);
    assert!(capacity(cx, window).is_small());
}

#[gpui::test]
fn one_small_frame_is_enough_to_give_both_frames_back(cx: &mut TestAppContext) {
    let hidden = spike(cx);
    cx.platform()
        .expect_window(hidden.into())
        .simulate_visibility_change(WindowVisibility::Hidden);
    pass(cx, SECOND);
    let after = capacity(cx, hidden);
    assert!(after.is_small(), "hidden: {after:?}");

    let pressured = spike(cx);
    warn(cx);
    pass(cx, SECOND);
    let after = capacity(cx, pressured);
    assert!(after.is_small(), "low on memory: {after:?}");
}

#[gpui::test]
fn a_window_that_opens_hidden_gives_a_spike_back_after_a_second(cx: &mut TestAppContext) {
    let windows = HeadlessWindows::new(cx.foreground_executor().clone(), cx.executor());
    cx.platform().headless_windows.replace(Some(windows));
    let window = spike(cx);
    let visibility = window.update(cx, |_, window, _| window.visibility());
    assert_eq!(visibility.unwrap(), WindowVisibility::Hidden);
    pass(cx, SECOND / 2);
    assert!(capacity(cx, window).is_spiked());
    pass(cx, SECOND / 2);
    let after = capacity(cx, window);
    assert!(after.is_small(), "{after:?}");
}

#[gpui::test]
fn a_timer_that_finds_the_app_in_use_tries_again(cx: &mut TestAppContext) {
    let window = spike(cx);
    // Runs the tasks that are due while the app is borrowed, for longer than any retry waits.
    let scheduler = cx.scheduler().clone();
    cx.update(|_| scheduler.advance_clock(SECOND * 15));
    assert!(capacity(cx, window).is_spiked(), "nothing could trim it");

    draw_spike(cx, window);
    cx.platform()
        .expect_window(window.into())
        .simulate_visibility_change(WindowVisibility::Hidden);
    pass(cx, SECOND);
    let after = capacity(cx, window);
    assert!(after.is_small(), "{after:?}");
}

/// The end of an app update visits every window, so one update for each window would take quadratic
/// time.
#[gpui::test]
fn many_windows_trim_in_as_many_updates_as_one(cx: &mut TestAppContext) {
    let flushes = |cx: &TestAppContext| cx.read(|cx| cx.effect_flushes());
    let mut counts = Vec::new();
    let mut all_small = true;
    for count in [1, 8, 32] {
        let mut cx = cx.new_app();
        let windows: Vec<_> = (0..count).map(|_| spike(&mut cx)).collect();
        let before = flushes(&cx);
        warn(&cx);
        let warned = flushes(&cx);
        pass(&cx, SECOND);
        let trimmed = flushes(&cx);
        for window in windows {
            all_small &= capacity(&mut cx, window).is_small();
        }
        counts.push((count, warned - before, trimmed - warned));
        cx.quit();
    }
    println!("updates as (windows, for the warning, for the trims): {counts:?}");
    assert_eq!(counts, [(1, 1, 1), (8, 1, 1), (32, 1, 1)]);
    assert!(all_small);
}

#[gpui::test]
fn windows_that_hide_one_after_another_share_a_pass(cx: &mut TestAppContext) {
    let windows: Vec<_> = (0..32).map(|_| spike(cx)).collect();
    for window in &windows {
        cx.platform()
            .expect_window((*window).into())
            .simulate_visibility_change(WindowVisibility::Hidden);
        pass(cx, Duration::from_millis(1));
    }
    let before = cx.read(|cx| cx.effect_flushes());
    pass(cx, SECOND * 2);
    let passes = cx.read(|cx| cx.effect_flushes()) - before;
    assert_eq!(passes, 2, "the first window, then all others");
    for window in windows {
        assert!(capacity(cx, window).is_small());
    }
}

/// Each window that is shown again after 10 seconds without a frame is due at once, while the timer
/// waits for the hidden ones.
#[gpui::test]
fn staggered_reveal_after_idle_deadline(cx: &mut TestAppContext) {
    let ms = Duration::from_millis;
    let flushes = |cx: &TestAppContext| cx.read(|cx| cx.effect_flushes());
    let mut counts = Vec::new();
    for count in [1, 8, 32] {
        let mut cx = cx.new_app();
        let windows: Vec<_> = (0..count).map(|_| cx.add_window(|_, _| Quads(1))).collect();
        pass(&cx, ms(9500));
        for window in &windows {
            cx.platform()
                .expect_window((*window).into())
                .simulate_visibility_change(WindowVisibility::Hidden);
        }
        pass(&cx, ms(700));
        // Leaves out the updates of the visibility callbacks themselves.
        let mut timer_updates = 0;
        for window in &windows {
            cx.platform()
                .expect_window((*window).into())
                .simulate_visibility_change(WindowVisibility::Visible);
            let before = flushes(&cx);
            pass(&cx, ms(1));
            timer_updates += flushes(&cx) - before;
        }
        let before = flushes(&cx);
        pass(&cx, ms(200));
        timer_updates += flushes(&cx) - before;
        counts.push((count, timer_updates));
        cx.quit();
    }
    println!("reveals as (windows, updates of the timer): {counts:?}");
    assert_eq!(counts, [(1, 1), (8, 2), (32, 2)]);
}

#[gpui::test]
fn a_window_at_rest_leaves_no_timer_behind(cx: &mut TestAppContext) {
    spike(cx);
    let has_timers = || cx.scheduler().has_pending_tasks();
    assert!(has_timers());
    pass(cx, SECOND * 10);
    pass(cx, SECOND * 2);
    assert!(!has_timers(), "an idle app must not wake up");
}

#[gpui::test]
fn the_kill_switch_keeps_every_buffer(cx: &mut TestAppContext) {
    cx.update(|cx| cx.reclaims_memory = false);
    let window = spike(cx);
    let before = capacity(cx, window);
    cx.platform()
        .expect_window(window.into())
        .simulate_visibility_change(WindowVisibility::Hidden);
    cx.update(|cx| cx.reclaim_under_pressure());
    pass(cx, SECOND * 100);
    assert_eq!(capacity(cx, window), before);
}

fn svg(id: usize) -> AtlasKey {
    AtlasKey::Svg(RenderSvgParams {
        path: format!("{id}.svg").into(),
        size: size(DevicePixels(16), DevicePixels(16)),
    })
}

fn insert(atlas: &dyn PlatformAtlas, key: AtlasKey) -> AtlasTile {
    atlas
        .get_or_insert_with(key, &mut || {
            let extent = size(DevicePixels(16), DevicePixels(16));
            Ok(Some((extent, Cow::Owned(vec![0; 256]))))
        })
        .unwrap()
        .unwrap()
}

#[test]
fn an_atlas_evicts_what_was_not_marked_lately_except_images() {
    let atlas = crate::HeadlessAtlas::default();
    let glyph = |id| {
        AtlasKey::Glyph(RenderGlyphParams {
            font_id: FontId(1),
            glyph_id: GlyphId(id),
            font_size: px(14.),
            subpixel_variant: Point::default(),
            scale_factor: 1.,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        })
    };
    let image = AtlasKey::Image(RenderImageParams {
        image_id: crate::ImageId(1),
        frame_index: 0,
    });
    let tiles = [glyph(1), glyph(2), svg(1), svg(2), image.clone()].map(|key| insert(&atlas, key));
    atlas.mark_used(10, &mut [tiles[0], tiles[2]].into_iter());
    let generation = atlas.generation();

    assert_eq!(atlas.evict_unused(0), 0);
    assert_eq!(atlas.generation(), generation);
    assert!(!atlas.take_glyphs_invalidated());

    assert_eq!(atlas.evict_unused(10), 2);
    assert_ne!(
        atlas.generation(),
        generation,
        "glyph runs look tiles up again"
    );
    assert!(atlas.take_glyphs_invalidated());
    assert!(
        [glyph(1), svg(1), image]
            .iter()
            .all(|key| atlas.contains(key))
    );
    assert!(![glyph(2), svg(2)].iter().any(|key| atlas.contains(key)));

    // A tile made after the last mark is as recent as that.
    insert(&atlas, glyph(3));
    assert_eq!(atlas.evict_unused(10), 0);
    assert_eq!(atlas.evict_unused(11), 3);
}

#[gpui::test]
fn a_trim_evicts_tiles_that_are_off_screen(cx: &mut TestAppContext) {
    let window = spike(cx);
    let (atlas, generation) = window
        .update(cx, |_, window, _| {
            insert(window.sprite_atlas.as_ref(), svg(1));
            (
                window.sprite_atlas.clone(),
                window.sprite_atlas.generation(),
            )
        })
        .unwrap();
    pass(cx, SECOND * 10);
    assert!(atlas.contains(&svg(1)), "it was made a moment ago");

    cx.platform()
        .expect_window(window.into())
        .simulate_visibility_change(WindowVisibility::Hidden);
    pass(cx, SECOND);
    assert!(!atlas.contains(&svg(1)));
    assert_eq!(atlas.generation(), generation, "no glyph went");
}
