//! A steady frame allocates nothing, and one that allocates is found.

use std::{hint::black_box, thread, time::Duration};

use crate::common::{Fixture, even_text, host};
use anyhow::Result;
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _,
    Render, Scene, StyleRefinement, Styled as _, Window, WindowVisibility, canvas, div, fill, px,
    rgb, size,
};
use gpui_devtools::{
    AllocScope, FrameStep, FrameTape, HeadlessBackend, Host, StepBudget, TapeFull, count_allocs,
};

#[test]
fn cached_svg_paint_allocates_nothing() -> Result<()> {
    use std::{cell::Cell, rc::Rc};

    let mut host = host(even_text(), HeadlessBackend::Noop);
    let count = Rc::new(Cell::new(None));
    let fixture = Fixture::new({
        let count = count.clone();
        let path = gpui::SharedString::from(String::from("cached-icon.svg"));
        move || {
            let count = count.clone();
            let path = path.clone();
            canvas(
                |_, _, _| (),
                move |_, (), window, cx| {
                    let (result, allocations) = count_allocs(|| -> Result<()> {
                        for index in 0..8 {
                            let bounds = Bounds::new(gpui::point(px(index as f32 * 30.), px(0.)), size(px(26.), px(13.)));
                            window.paint_svg(
                                bounds,
                                path.clone(),
                                Some(br#"<svg xmlns="http://www.w3.org/2000/svg" width="22" height="11"><rect width="22" height="11"/></svg>"#),
                                gpui::TransformationMatrix::unit(),
                                gpui::white(),
                                cx,
                            )?;
                        }
                        Ok(())
                    });
                    result.unwrap();
                    count.set(Some(allocations));
                },
            )
            .size_full()
        }
    });
    let window = host.open(size(px(260.), px(30.)), |_, cx| cx.new(|_| fixture))?;
    // Warm the atlas and both scene buffers before counting paint calls.
    for _ in 0..4 {
        host.update_window(window, |window, cx| window.draw(cx))?;
    }
    for _ in 0..3 {
        count.set(None);
        host.update_window(window, |window, cx| window.draw(cx))?;
        let allocations = count.take().expect("each frame must paint the SVGs");
        assert_eq!(allocations.allocs, 0);
        assert_eq!(allocations.bytes, 0);
    }
    Ok(())
}

struct Row(usize);

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x3355aa))
            .child(format!("Row {}", self.0))
    }
}

struct List {
    rows: [Entity<Row>; 3],
    /// Runs whenever the list renders.
    work: fn(),
    /// How many quads it paints besides its rows.
    quads: usize,
}

impl Render for List {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        (self.work)();
        let style = StyleRefinement::default().w(px(90.)).h(px(20.));
        let quads = self.quads;
        let spike = (quads > 0).then(|| {
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    for index in 0..quads {
                        let bounds = Bounds::from_corners(
                            gpui::point(px((index % 100) as f32), px(0.)),
                            gpui::point(px((index % 100) as f32 + 1.), px(1.)),
                        );
                        window.paint_quad(fill(bounds, rgb(0x3355aa)));
                    }
                },
            )
        });
        div()
            .size_full()
            .children(spike)
            .children(self.rows.clone().map(|row| row.cached(style.clone())))
    }
}

fn open(host: &mut Host) -> Result<(AnyWindowHandle, Entity<List>)> {
    let mut list = None;
    let window = host.open(size(px(100.), px(100.)), |_, cx| {
        let rows = [0, 1, 2].map(|index| cx.new(|_| Row(index)));
        let entity = cx.new(|_| List {
            rows,
            work: || (),
            quads: 0,
        });
        list = Some(entity.clone());
        entity
    })?;
    // Keep this allocation test focused on the paint lanes.
    host.set_inspected(false)?;
    Ok((window, list.expect("the window was built")))
}

/// Encodes the scene of a window again, as GPUI does for a cached view, with `extra` work.
fn replay(scene: &mut Scene, window: &Window, tape: &mut FrameTape, extra: impl FnOnce()) {
    let ((), allocated) = count_allocs(|| {
        scene.clear();
        window.replay_rendered_paint(scene);
        scene.finish();
        extra();
    });
    tape.record(FrameStep {
        drew: true,
        allocs: allocated.allocs,
        alloc_bytes: allocated.bytes,
        quads: scene.quads.len(),
        sprites: scene.monochrome_sprites.len(),
        ..FrameStep::default()
    })
    .expect("the tape has room");
}

#[test]
fn a_steady_frame_allocates_nothing_and_an_injected_allocation_is_found() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let label = Fixture::new(|| div().size_full().bg(rgb(0x3355aa)).child("Steady"));
    let window = crate::common::open(&mut host, label, 1.)?;
    let (steady, faulty) = host.update_window(window, |window, _| {
        let mut scene = Scene::default();
        let mut steady = FrameTape::with_capacity(20);
        while !steady.is_full() {
            replay(&mut scene, window, &mut steady, || ());
        }
        let mut faulty = FrameTape::with_capacity(20);
        while !faulty.is_full() {
            let is_faulty = faulty.steps().len() == 12;
            replay(&mut scene, window, &mut faulty, || {
                if is_faulty {
                    drop(black_box(Box::new([0_u8; 48])));
                }
            });
        }
        (steady, faulty)
    })?;

    let last = steady.steps()[19];
    assert_eq!((last.quads, last.sprites), (1, 6));
    assert!(steady.steps()[0].allocs > 0, "the first frame has to grow");
    steady.assert_zero_alloc(2);
    println!("GREEN {last:?}");

    let message = faulty
        .check_steady(2, StepBudget::ZERO)
        .expect_err("a step allocated");
    assert!(
        message.contains("1 of 18") && message.contains("step 12 made 1 allocations of 48 bytes"),
        "{message}"
    );
    println!("RED   {message}");
    Ok(())
}

#[test]
fn an_idle_window_allocates_nothing() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let (window, _list) = open(&mut host)?;
    let mut tape = FrameTape::with_capacity(20);
    while !tape.is_full() {
        host.record(window, &mut tape, |_, _| {})?;
    }
    assert!(tape.steps().iter().all(|step| !step.drew));
    tape.assert_zero_alloc(2);

    tape.rewind();
    while !tape.is_full() {
        let is_faulty = tape.steps().len() == 7;
        host.record(window, &mut tape, |_, _| {
            if is_faulty {
                drop(black_box(Box::new(0_u8)));
            }
        })?;
    }
    let message = tape
        .check_steady(2, StepBudget::ZERO)
        .expect_err("a step allocated");
    assert!(message.contains("step 7 made 1 allocations of 1 bytes"));
    Ok(())
}

/// How many app updates `work` ends.
fn count_updates(host: &mut Host, work: impl FnOnce(&mut Host) -> Result<()>) -> Result<usize> {
    let before = host.read(|cx| cx.effect_flushes());
    work(host)?;
    Ok(host.read(|cx| cx.effect_flushes()) - before)
}

/// An idle step does the same number of app updates regardless of window count.
#[test]
fn an_idle_step_ends_as_many_updates_with_many_windows_as_with_one() -> Result<()> {
    let mut counts = Vec::new();
    for windows in [1, 8, 32] {
        let mut host = host(even_text(), HeadlessBackend::Noop);
        let (window, _list) = open(&mut host)?;
        for _ in 1..windows {
            open(&mut host)?;
        }
        let mut tape = FrameTape::with_capacity(2);
        // The first step makes room in the statistics of each window.
        host.record(window, &mut tape, |_, _| {})?;
        let mut allocs = 0;
        let updates = count_updates(&mut host, |host| {
            let (recorded, all) = count_allocs(|| host.record(window, &mut tape, |_, _| {}));
            allocs = all.allocs;
            recorded
        })?;
        assert!(!tape.steps()[1].drew);
        counts.push((windows, updates, allocs));
    }
    println!("updates of an idle step as (windows, updates, allocations): {counts:?}");
    // One reads the frame before the step, one is the step, and one reads the frame after it.
    assert_eq!(counts, [(1, 3, 0), (8, 3, 0), (32, 3, 0)]);
    Ok(())
}

#[test]
fn refreshing_every_window_visits_windows_linearly() -> Result<()> {
    use std::{cell::Cell, rc::Rc};

    let mut counts = Vec::new();
    for windows in [1, 8, 32] {
        let mut host = host(even_text(), HeadlessBackend::Noop);
        let mut fixtures = Vec::new();
        for _ in 0..windows {
            let draws = Rc::new(Cell::new(0));
            let view = Fixture::new({
                let draws = draws.clone();
                move || {
                    draws.set(draws.get() + 1);
                    div().size_full()
                }
            });
            fixtures.push((crate::common::open(&mut host, view, 1.)?, draws));
        }
        for (_, draws) in &fixtures {
            draws.set(0);
        }

        let before = host.read(|cx| cx.window_maintenance_visits());
        let mut tape = FrameTape::with_capacity(1);
        host.record(fixtures[0].0, &mut tape, |_, cx| cx.refresh_windows())?;
        assert!(tape.steps()[0].drew);
        assert!(fixtures.iter().all(|(_, draws)| draws.get() == 1));
        let visits = host.read(|cx| cx.window_maintenance_visits()) - before;
        counts.push((windows, visits));
    }
    println!("window maintenance visits by window count: {counts:?}");
    assert_eq!(counts, [(1, 4), (8, 32), (32, 128)]);
    Ok(())
}

/// A window that drew 400 frames, one every half second, and what that cost.
struct Minutes {
    // Dropped before the host, which reports entities that outlive it.
    list: Entity<List>,
    host: Host,
    window: AnyWindowHandle,
    frames: FrameTape,
    /// How often the timer that trims windows ran in between, and all that was allocated then.
    wakes: usize,
    allocs_between: u64,
}

fn draw_for_minutes(reclaims_memory: bool) -> Result<Minutes> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    host.update(|cx| cx.set_reclaims_memory(reclaims_memory))?;
    // Tasks that are due run while the clock moves, so the app must not be in use then.
    let (window, list) = open(&mut host)?;
    let mut frames = FrameTape::with_capacity(400);
    let (mut wakes, mut allocs_between) = (0, 0);
    while !frames.is_full() {
        host.record(window, &mut frames, |_, cx| {
            list.update(cx, |_, cx| cx.notify())
        })?;
        // Never the 10 seconds after which a window counts as idle.
        wakes += count_updates(&mut host, |host| {
            let ((), allocated) = count_allocs(|| host.advance_clock(Duration::from_millis(500)));
            allocs_between += allocated.allocs;
            Ok(())
        })?;
    }
    Ok(Minutes {
        list,
        host,
        window,
        frames,
        wakes,
        allocs_between,
    })
}

/// Watching for a chance to give memory back adds no allocation to the frames of a window that
/// keeps drawing. Its timer allocates between them, once in about 10 seconds, and still runs after
/// minutes of that.
#[test]
fn a_window_that_draws_for_minutes_allocates_as_much_as_without_reclaim() -> Result<()> {
    // The profiler keeps draw times in a list that grows until its 256th draw.
    const WARMUP: usize = 300;
    const SPIKE: usize = 5_000;
    let without = draw_for_minutes(false)?;
    let mut with = draw_for_minutes(true)?;
    let costs = |minutes: &Minutes| {
        let costs = minutes.frames.steps().iter().skip(WARMUP);
        costs
            .map(|step| (step.allocs, step.alloc_bytes))
            .collect::<Vec<_>>()
    };
    assert_eq!(costs(&with), costs(&without));
    assert!(with.frames.steps().iter().all(|step| step.drew));
    println!(
        "each frame: {:?}; between all frames: {} wakes and {} allocations, without reclaim {} and {}",
        costs(&with)[0],
        with.wakes,
        with.allocs_between,
        without.wakes,
        without.allocs_between
    );
    assert_eq!(without.wakes, 0);
    assert!((19..=21).contains(&with.wakes), "{}", with.wakes);

    // The same timer still gives back what a later spike leaves behind.
    let Minutes {
        list, host, window, ..
    } = &mut with;
    let room = |host: &mut Host| {
        host.update_window(*window, |window, _| {
            window.rendered_scene().quads.capacity()
        })
    };
    for quads in [SPIKE, SPIKE, 0] {
        host.update(|cx| {
            list.update(cx, |list, cx| {
                list.quads = quads;
                cx.notify();
            })
        })?;
    }
    assert!(room(host)? >= SPIKE);
    host.set_visibility(*window, WindowVisibility::Hidden)?;
    host.advance_clock(Duration::from_millis(999));
    assert!(room(host)? >= SPIKE);
    host.advance_clock(Duration::from_millis(1));
    assert!(room(host)? < 100);
    Ok(())
}

#[test]
fn a_tape_tells_what_each_frame_drew() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let (window, list) = open(&mut host)?;
    let mut tape = FrameTape::with_capacity(4);
    let row = host.update(|cx| list.read(cx).rows[1].clone())?;

    host.record(window, &mut tape, |window, _| window.refresh())?;
    host.record(window, &mut tape, |_, cx| {
        list.update(cx, |_, cx| cx.notify())
    })?;
    host.record(window, &mut tape, |_, cx| {
        row.update(cx, |row, cx| {
            row.0 = 10;
            cx.notify();
        });
    })?;
    host.record(window, &mut tape, |_, _| {})?;

    let [all, reused, one, idle] = tape.steps() else {
        panic!("the tape has {} steps", tape.steps().len());
    };
    assert_eq!((all.cached_hits, all.cached_misses), (0, 3));
    assert_eq!((reused.cached_hits, reused.cached_misses), (3, 0));
    assert_eq!((one.cached_hits, one.cached_misses), (2, 1));
    assert!(all.drew && reused.drew && one.drew && !idle.drew);
    assert_eq!(all.quads, 3);
    // "Row 0" has four characters that show, and "Row 10" five.
    assert_eq!((all.sprites, one.sprites), (12, 13));
    assert_eq!(all.a11y_nodes, 0);
    assert!(all.allocs > reused.allocs, "{all:?} {reused:?}");
    println!("{}", serde_json::to_string(&tape)?);

    host.set_inspected(true)?;
    tape.rewind();
    host.record(window, &mut tape, |window, _| window.refresh())?;
    assert!(tape.steps()[0].a11y_nodes > 0);
    Ok(())
}

#[test]
fn redrawing_cached_views_stays_within_its_budget() -> Result<()> {
    let mut host = host(even_text(), HeadlessBackend::Noop);
    let (window, list) = open(&mut host)?;
    let mut tape = FrameTape::with_capacity(40);
    while !tape.is_full() {
        host.record(window, &mut tape, |_, cx| {
            list.update(cx, |_, cx| cx.notify())
        })?;
    }
    let steps = tape.steps();
    assert!(steps.iter().all(|step| step.drew && step.cached_hits == 3));
    // Mostly 11 allocations of 920 bytes, and more when a table grows.
    tape.assert_steady(
        5,
        StepBudget {
            allocs: 20,
            alloc_bytes: 4096,
        },
    );
    Ok(())
}

/// How long a draw takes must not count, although GPUI's profiler keeps tables that would grow
/// with the slowest one.
#[test]
fn a_slow_draw_costs_no_more_than_a_fast_one() -> Result<()> {
    check_a_slow_draw(1)
}

/// A step counts what every window allocates, and each has a profiler of its own.
#[test]
fn a_slow_draw_of_another_window_costs_no_more_than_a_fast_one() -> Result<()> {
    check_a_slow_draw(2)
}

fn check_a_slow_draw(windows: usize) -> Result<()> {
    // GPUI keeps the last draw times of each window in a list that grows with its 33rd draw.
    const WARMUP: usize = 32;
    const SLOW: usize = 35;
    fn pause() {
        thread::sleep(Duration::from_millis(20));
    }
    fn pause_and_allocate() {
        pause();
        drop(black_box(Box::new([0_u8; 48])));
    }

    // Each tape has its own windows, whose profilers saw no slow draw yet. Every step draws all of
    // them, and the last one opened is slow once.
    let record = |work: fn()| -> Result<(FrameTape, FrameStep)> {
        let mut host = host(even_text(), HeadlessBackend::Noop);
        let (window, list) = open(&mut host)?;
        let mut lists = vec![list];
        while lists.len() < windows {
            lists.push(open(&mut host)?.1);
        }
        let mut tape = FrameTape::with_capacity(40);
        while !tape.is_full() {
            let is_slow = tape.steps().len() == SLOW;
            host.record(window, &mut tape, |_, cx| {
                for (index, list) in lists.iter().enumerate() {
                    list.update(cx, |list, cx| {
                        let is_slow = is_slow && index + 1 == windows;
                        list.work = if is_slow { work } else { || () };
                        cx.notify();
                    });
                }
            })?;
        }
        let fast = tape.steps()[SLOW - 1];
        Ok((tape, fast))
    };
    let budget = |fast: FrameStep| StepBudget {
        allocs: fast.allocs,
        alloc_bytes: fast.alloc_bytes,
    };

    let (tape, fast) = record(pause)?;
    tape.assert_steady(WARMUP, budget(fast));
    println!("GREEN {:?}", tape.steps()[SLOW]);

    let (tape, fast) = record(pause_and_allocate)?;
    let message = tape
        .check_steady(WARMUP, budget(fast))
        .expect_err("a step allocated");
    let expected = format!(
        "step {SLOW} made {} allocations of {} bytes",
        fast.allocs + 1,
        fast.alloc_bytes + 48
    );
    assert!(
        message.starts_with("1 of 8 ") && message.contains(&expected),
        "{message}"
    );
    println!("RED   {message}");
    Ok(())
}

#[test]
fn recording_allocates_nothing_until_the_tape_is_full() {
    let mut tape = FrameTape::with_capacity(3);
    let capacity = {
        let (count, allocated) = count_allocs(|| {
            let mut count = 0;
            while tape.record(FrameStep::default()).is_ok() {
                count += 1;
            }
            count
        });
        assert_eq!(allocated.allocs, 0);
        count
    };
    assert!(capacity >= 3);
    assert_eq!(tape.record(FrameStep::default()), Err(TapeFull));
    tape.rewind();
    assert!(tape.steps().is_empty() && !tape.is_full());
}

#[test]
fn a_tape_without_steady_steps_proves_nothing() {
    let mut tape = FrameTape::with_capacity(2);
    assert!(tape.check_steady(0, StepBudget::ZERO).is_err());
    assert_eq!(tape.record(FrameStep::default()), Ok(()));
    assert!(tape.check_steady(1, StepBudget::ZERO).is_err());
    tape.assert_zero_alloc(0);
}

#[test]
fn scopes_nest_and_count_only_their_thread() {
    let outer = AllocScope::start();
    let (_, inner) = count_allocs(|| black_box(Vec::<u8>::with_capacity(100)));
    assert_eq!((inner.allocs, inner.bytes), (1, 100));
    let total = outer.finish();
    assert_eq!((total.allocs, total.bytes), (1, 100));

    let (allocs_of_thread, _) = count_allocs(|| {
        thread::spawn(|| count_allocs(|| black_box(vec![0_u8; 10])).1.allocs)
            .join()
            .ok()
    });
    assert_eq!(allocs_of_thread, Some(1));

    let (_, grown) = count_allocs(|| {
        let mut bytes = Vec::<u8>::with_capacity(8);
        bytes.reserve_exact(16);
        black_box(bytes);
    });
    assert_eq!((grown.allocs, grown.bytes), (2, 24));
}
