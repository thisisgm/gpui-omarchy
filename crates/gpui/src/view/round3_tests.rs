use super::*;
use crate::{
    Animation, AnimationExt as _, AppContext as _, DispatchPhase, Image, ImageFormat,
    InteractiveElement as _, InteractiveText, ListAlignment, ListState, MouseButton,
    MouseDownEvent, ParentElement as _, PlatformInput, StatefulInteractiveElement as _, StyledText,
    TestAppContext, UnderlineStyle, anchored, black, canvas, div, fill, img, list, point, px, size,
    white,
};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

type Build = Rc<dyn Fn() -> AnyElement>;

struct MemoFixture {
    build: Build,
    sibling_builds: Rc<Cell<usize>>,
    x: Rc<Cell<Pixels>>,
    group: bool,
    plain: bool,
}

impl Render for MemoFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let build = self.build.clone();
        let sibling_builds = self.sibling_builds.clone();
        let target = if self.plain {
            div().size_full().child(build()).into_any_element()
        } else {
            memo("target", (), move |_, _| build())
                .size_full()
                .into_any_element()
        };
        let mut host = div()
            .absolute()
            .left(self.x.get())
            .w(px(if self.group { 100. } else { 40. }))
            .h(px(40.))
            .child(div().size(px(40.)).child(target));
        if self.group {
            host = host.group("row");
        }
        div().relative().size_full().child(host).child(
            memo("sibling", (), move |_, _| {
                sibling_builds.set(sibling_builds.get() + 1);
                Empty
            })
            .absolute()
            .top(px(100.))
            .size(px(40.)),
        )
    }
}

fn open_memo(
    cx: &mut TestAppContext,
    build: Build,
    group: bool,
    plain: bool,
) -> (
    crate::WindowHandle<MemoFixture>,
    Rc<Cell<usize>>,
    Rc<Cell<Pixels>>,
) {
    let sibling_builds = Rc::new(Cell::new(0));
    let x = Rc::new(Cell::new(px(0.)));
    let handle = cx.add_window(|_, _| MemoFixture {
        build,
        sibling_builds: sibling_builds.clone(),
        x: x.clone(),
        group,
        plain,
    });
    (handle, sibling_builds, x)
}

fn white_at(window: &Window, x: f32) -> bool {
    let at = point(px(x), px(20.)).scale(window.scale_factor());
    window.rendered_frame.scene.quads.iter().any(|quad| {
        quad.background == white().into()
            && quad
                .bounds
                .intersect(&quad.content_mask.bounds)
                .contains(&at)
    })
}

fn list_scroll(cx: &mut TestAppContext, plain: bool) {
    let state = ListState::new(3, ListAlignment::Top, px(200.));
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(move || {
            list(state.clone(), |ix, _, _| {
                div()
                    .h(px(40.))
                    .w_full()
                    .bg(if ix == 1 { white() } else { black() })
                    .into_any_element()
            })
            .size(px(40.))
            .into_any_element()
        }),
        false,
        plain,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        let position = point(px(20.), px(20.));
        window.simulate_mouse_move(position, cx);
        window.draw(cx);
        assert!(!white_at(window, 20.));
        let before = sibling.get();
        window.dispatch_event(
            PlatformInput::Scroll(crate::ScrollEvent {
                position,
                delta: crate::ScrollDelta::Pixels(point(px(0.), px(-40.))),
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            white_at(window, 20.),
            "wheel movement must paint the second row"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round3_memo_list_wheel(cx: &mut TestAppContext) {
    list_scroll(cx, true);
    list_scroll(cx, false);
}

fn bmp(channel: u8) -> Vec<u8> {
    let mut bytes = b"BM".to_vec();
    for value in [58_u32, 0, 54, 40, 1, 1] {
        bytes.extend(value.to_le_bytes());
    }
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(24_u16.to_le_bytes());
    bytes.extend([0; 24]);
    bytes.extend([channel, 255, 255, 0]);
    bytes
}

fn image_load(cx: &mut TestAppContext, plain: bool) {
    let image = Arc::new(Image::from_bytes(ImageFormat::BMP, bmp(u8::from(plain))));
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(move || {
            img(image.clone())
                .id("image")
                .size(px(20.))
                .into_any_element()
        }),
        false,
        plain,
    );
    let before = sibling.get();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert_eq!(window.rendered_frame.scene.polychrome_sprites.len(), 1);
    })
    .unwrap();
}

#[gpui::test]
fn round3_memo_async_image(cx: &mut TestAppContext) {
    image_load(cx, true);
    image_load(cx, false);
}

fn animation(cx: &mut TestAppContext, plain: bool) {
    let ticks = Rc::new(Cell::new(0));
    let count = ticks.clone();
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(move || {
            let ticks = ticks.clone();
            div()
                .with_animation(
                    "animation",
                    Animation::new(Duration::from_secs(1)).repeat(),
                    move |d, _| {
                        ticks.set(ticks.get() + 1);
                        d
                    },
                )
                .into_any_element()
        }),
        false,
        plain,
    );
    cx.run_until_parked();
    let before = count.get();
    let sibling_before = sibling.get();
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.update_window(handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx)
        })
        .unwrap();
        cx.run_until_parked();
    }
    assert_eq!(sibling.get(), sibling_before);
    assert_eq!(count.get() - before, 5);
}

#[gpui::test]
fn round3_memo_animation(cx: &mut TestAppContext) {
    animation(cx, true);
    animation(cx, false);
}

#[gpui::test]
fn round3_memo_interactive_text(cx: &mut TestAppContext) {
    let hovered = Rc::new(Cell::new(false));
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(move || {
            let bg = if hovered.get() { white() } else { black() };
            let hovered = hovered.clone();
            div()
                .size_full()
                .bg(bg)
                .child(
                    InteractiveText::new("text", StyledText::new("text"))
                        .on_hover(move |index, _, _, _| hovered.set(index.is_some())),
                )
                .into_any_element()
        }),
        false,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(150.), px(100.)), cx);
        window.draw(cx);
        assert!(!white_at(window, 20.));
        let before = sibling.get();
        window.simulate_mouse_move(point(px(3.), px(3.)), cx);
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            white_at(window, 20.),
            "text hover must rebuild the enclosing memo"
        );
    })
    .unwrap();
}

struct NotifyElement {
    light: Rc<Cell<bool>>,
    defer: bool,
}

impl Element for NotifyElement {
    type RequestLayoutState = EntityId;
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, EntityId) {
        (
            window.request_layout(
                Style {
                    size: size(px(40.).into(), px(40.).into()),
                    ..Default::default()
                },
                [],
                cx,
            ),
            window.current_view(),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        view: &mut EntityId,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        assert_eq!(window.current_view(), *view);
        if self.defer {
            let mut child = Self {
                light: self.light.clone(),
                defer: false,
            }
            .into_any_element();
            child.layout_as_root(bounds.size.into(), window, cx);
            window.defer_draw(child, bounds.origin, 0, None);
        }
        self.light.get()
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        view: &mut EntityId,
        light: &mut bool,
        window: &mut Window,
        _: &mut App,
    ) {
        assert_eq!(window.current_view(), *view);
        if self.defer {
            return;
        }
        window.paint_quad(fill(bounds, if *light { white() } else { black() }));
        let light = self.light.clone();
        let view = *view;
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && bounds.contains(&event.position) {
                light.set(true);
                cx.notify(view);
            }
        });
    }
}

fn custom_notify(cx: &mut TestAppContext, defer: bool) {
    let light = Rc::new(Cell::new(false));
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(move || {
            NotifyElement {
                light: light.clone(),
                defer,
            }
            .into_any_element()
        }),
        false,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx);
        assert_eq!(window.frame_cache_stats().hits, 2);
        assert!(!white_at(window, 20.));
        let before = sibling.get();
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position: point(px(20.), px(20.)),
                button: MouseButton::Left,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            white_at(window, 20.),
            "notifying current_view must rebuild the memo"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round3_memo_custom_notification(cx: &mut TestAppContext) {
    custom_notify(cx, false);
}

#[gpui::test]
fn round3_memo_deferred_notification(cx: &mut TestAppContext) {
    custom_notify(cx, true);
}

#[gpui::test]
fn round3_memo_external_group(cx: &mut TestAppContext) {
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(|| {
            div()
                .id("group-target")
                .size_full()
                .bg(black())
                .group_hover("row", |s| s.bg(white()))
                .into_any_element()
        }),
        true,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(150.), px(100.)), cx);
        window.refresh();
        window.draw(cx);
        window.draw(cx);
        assert_eq!(window.frame_cache_stats().hits, 2);
        assert!(!white_at(window, 20.));
        let before = sibling.get();
        window.simulate_mouse_move(point(px(70.), px(20.)), cx);
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            white_at(window, 20.),
            "the new outer hitbox must drive group hover"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round3_memo_external_group_active(cx: &mut TestAppContext) {
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(|| {
            div()
                .id("group-target")
                .size_full()
                .bg(black())
                .group_active("row", |s| s.bg(white()))
                .into_any_element()
        }),
        true,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        let position = point(px(70.), px(20.));
        let outer_hitbox = |window: &Window| {
            window
                .rendered_frame
                .pointer
                .hitboxes
                .iter()
                .find(|hitbox| hitbox.bounds.size.width == px(100.))
                .unwrap()
                .id
        };
        window.draw(cx);
        let old_group = outer_hitbox(window);
        let before = sibling.get();
        window.draw(cx);
        assert_eq!(window.frame_cache_stats().hits, 2);
        assert_ne!(outer_hitbox(window), old_group);
        assert!(!white_at(window, 20.));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button: MouseButton::Left,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx);
        assert!(
            white_at(window, 20.),
            "the new outer hitbox must drive group active"
        );
        assert_eq!(window.frame_cache_stats().hits, 1);
        assert_eq!(sibling.get(), before);

        window.dispatch_event(
            PlatformInput::MouseUp(crate::MouseUpEvent {
                position,
                button: MouseButton::Left,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx);
        assert!(!white_at(window, 20.), "mouse up must clear group active");
        assert_eq!(window.frame_cache_stats().hits, 1);
        assert_eq!(sibling.get(), before);
    })
    .unwrap();
}

struct NestedGroup {
    stamp: Rc<Cell<u8>>,
    active: bool,
}

impl Render for NestedGroup {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let active = self.active;
        div().relative().size_full().child(
            div()
                .absolute()
                .left(px(120.))
                .size(px(40.))
                .group("row")
                .child(
                    memo("group", self.stamp.get(), move |_, _| {
                        div()
                            .size_full()
                            .group("row")
                            .child(
                                memo("target", (), move |_, _| {
                                    let target = div().id("target").size_full().bg(black());
                                    if active {
                                        target.group_active("row", |style| style.bg(white()))
                                    } else {
                                        target.group_hover("row", |style| style.bg(white()))
                                    }
                                    .into_any_element()
                                })
                                .size(px(40.)),
                            )
                            .into_any_element()
                    })
                    .absolute()
                    .left(px(-120.))
                    .w(px(100.))
                    .h(px(40.)),
                ),
        )
    }
}

fn nested_memo_group(cx: &mut TestAppContext, active: bool) {
    for refreshing in [true, false] {
        let stamp = Rc::new(Cell::new(0));
        let handle = cx.add_window(|_, _| NestedGroup {
            stamp: stamp.clone(),
            active,
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.simulate_mouse_move(point(px(170.), px(100.)), cx);
            window.refresh();
            window.draw(cx);
            assert_eq!(window.frame_cache_stats().misses, 2);

            stamp.set(1);
            if refreshing {
                window.refresh();
            }
            window.draw(cx);
            if !refreshing {
                assert_eq!(
                    window.frame_cache_stats().hits,
                    1,
                    "only the target replays"
                );
                assert_eq!(window.frame_cache_stats().misses, 1);
            }

            if refreshing {
                window.refresh();
            }
            window.draw(cx);
            if !refreshing {
                assert_eq!(
                    window.frame_cache_stats().hits,
                    1,
                    "the whole group replays"
                );
                assert_eq!(window.frame_cache_stats().misses, 0);
            }
            assert!(!white_at(window, 20.));

            let position = point(px(70.), px(20.));
            if active {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: MouseButton::Left,
                        ..Default::default()
                    }),
                    cx,
                );
            } else {
                window.simulate_mouse_move(position, cx);
            }
            if refreshing {
                window.refresh();
            }
            window.draw(cx);
            assert!(
                white_at(window, 20.),
                "row styling after rebuild and replay (refreshing: {refreshing})"
            );
        })
        .unwrap();
    }
}

#[gpui::test]
fn nested_memo_group_hover_survives_parent_rebuild(cx: &mut TestAppContext) {
    nested_memo_group(cx, false);
}

#[gpui::test]
fn nested_memo_group_active_survives_parent_rebuild(cx: &mut TestAppContext) {
    nested_memo_group(cx, true);
}

#[gpui::test]
fn round3_memo_stationary_hover_then_leave(cx: &mut TestAppContext) {
    let (handle, sibling, x) = open_memo(
        cx,
        Rc::new(|| {
            div()
                .id("hover-target")
                .size_full()
                .bg(black())
                .hover(|s| s.bg(white()))
                .into_any_element()
        }),
        false,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(100.), px(20.)), cx);
        window.draw(cx);
        let before = sibling.get();
        x.set(px(80.));
        window.draw(cx);
        assert!(white_at(window, 100.));
        window.simulate_mouse_move(point(px(150.), px(100.)), cx);
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            !white_at(window, 100.),
            "leaving a painted hover must clear it"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round3_memo_unidentified_hover(cx: &mut TestAppContext) {
    let (handle, sibling, _) = open_memo(
        cx,
        Rc::new(|| {
            div()
                .size_full()
                .bg(black())
                .hover(|s| s.bg(white()))
                .into_any_element()
        }),
        false,
        false,
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(150.), px(100.)), cx);
        window.refresh();
        window.draw(cx);
        assert!(!white_at(window, 20.));
        let before = sibling.get();
        window.simulate_mouse_move(point(px(20.), px(20.)), cx);
        window.draw(cx);
        assert_eq!(sibling.get(), before);
        assert!(
            white_at(window, 20.),
            "hover must work without an element ID"
        );
    })
    .unwrap();
}

struct Leaf(Build);

impl Render for Leaf {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        (self.0)()
    }
}

struct ReaderRoot {
    reader: Entity<ParentReadingLeaf>,
    sibling: Entity<EmptyView>,
    memo: bool,
}

impl Render for ReaderRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = StyleRefinement::default().size(px(20.));
        let parent = cx.weak_entity();
        let builds = self.reader.read(cx).builds.clone();
        div()
            .size_full()
            .child(if self.memo {
                memo("reader", (), move |_, cx| {
                    let _ = parent.upgrade().unwrap().read(cx).memo;
                    builds.set(builds.get() + 1);
                    Empty
                })
                .size(px(20.))
                .into_any_element()
            } else {
                self.reader.clone().cached(style).into_any_element()
            })
            .child(self.sibling.clone())
    }
}

struct ParentReadingLeaf {
    parent: crate::WeakEntity<ReaderRoot>,
    builds: Rc<Cell<usize>>,
}

impl Render for ParentReadingLeaf {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = self.parent.upgrade().unwrap().read(cx).memo;
        self.builds.set(self.builds.get() + 1);
        Empty
    }
}

fn check_reader(cx: &mut TestAppContext, use_memo: bool) {
    let renders = Rc::new(Cell::new(0));
    let handle = cx.add_window(|_, cx| {
        let parent = cx.weak_entity();
        ReaderRoot {
            reader: cx.new(|_| ParentReadingLeaf {
                parent,
                builds: renders.clone(),
            }),
            sibling: cx.new(|_| EmptyView),
            memo: use_memo,
        }
    });
    cx.update_window(handle.into(), |root, window, cx| {
        let root = root.downcast::<ReaderRoot>().unwrap();
        let sibling = root.read(cx).sibling.clone();
        window.draw(cx);
        let before = renders.get();
        for _ in 0..5 {
            sibling.update(cx, |_, cx| cx.notify());
            window.draw(cx);
        }
        assert_eq!(
            renders.get() - before,
            0,
            "a sibling is not a parent notification"
        );
        root.update(cx, |_, cx| cx.notify());
        window.draw(cx);
        assert_eq!(
            renders.get() - before,
            1,
            "a direct parent notification invalidates the read"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round3_cached_view_reads_direct_notification(cx: &mut TestAppContext) {
    check_reader(cx, false);
}

#[gpui::test]
fn round3_memo_reads_direct_notification(cx: &mut TestAppContext) {
    check_reader(cx, true);
}

struct Mover {
    x: Rc<Cell<Pixels>>,
    child: Entity<Leaf>,
}

impl Render for Mover {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let style = div()
            .absolute()
            .left(self.x.get())
            .top(px(20.))
            .w(px(100.))
            .h(px(60.))
            .style()
            .clone();
        div()
            .relative()
            .size_full()
            .child(self.child.clone().cached(style))
    }
}

fn check_move<T: PartialEq + fmt::Debug>(
    cx: &mut TestAppContext,
    build: Build,
    read: impl Fn(&mut Window, &mut App) -> T,
    should_hit: bool,
) {
    let x = Rc::new(Cell::new(px(20.)));
    let handle = cx.add_window(|_, cx| Mover {
        x: x.clone(),
        child: cx.new(|_| Leaf(build)),
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(10.), px(200.)), cx);
        window.draw(cx);
        assert_eq!(
            window.frame_cache_stats().hits,
            1,
            "same-origin replay must work"
        );
        x.set(px(100.));
        window.draw(cx);
        let hits = window.frame_cache_stats().hits;
        let moved = read(window, cx);
        window.simulate_mouse_move(point(px(10.), px(200.)), cx);
        window.refresh();
        window.draw(cx);
        let fresh = read(window, cx);
        assert_eq!(moved, fresh, "moved cached view differs from a fresh draw");
        assert_eq!(hits, usize::from(should_hit), "wrong replay decision");
    })
    .unwrap();
}

#[gpui::test]
fn round3_shift_canvas_bounds(cx: &mut TestAppContext) {
    let seen = Rc::new(Cell::new(Bounds::default()));
    let out = seen.clone();
    check_move(
        cx,
        Rc::new(move || {
            let seen = seen.clone();
            canvas(move |bounds, _, _| seen.set(bounds), |_, _, _, _| {})
                .size_full()
                .into_any_element()
        }),
        move |_, _| out.get(),
        false,
    );
}

#[gpui::test]
fn round3_shift_text_layout_click(cx: &mut TestAppContext) {
    let hit = Rc::new(Cell::new(None));
    let out = hit.clone();
    check_move(
        cx,
        Rc::new(move || {
            let hit = hit.clone();
            let text = StyledText::new("abcdefghijkl");
            let layout = text.layout().clone();
            div()
                .size_full()
                .on_mouse_down(MouseButton::Left, move |event, _, _| {
                    hit.set(Some((
                        layout.bounds(),
                        layout.index_for_position(event.position),
                    )));
                })
                .child(text)
                .into_any_element()
        }),
        move |window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(125.), px(25.)),
                    ..Default::default()
                }),
                cx,
            );
            out.take().expect("click reaches the moved text")
        },
        false,
    );
}

#[gpui::test]
fn round3_shift_anchored_window_position(cx: &mut TestAppContext) {
    check_move(
        cx,
        Rc::new(|| {
            div()
                .size_full()
                .child(
                    anchored()
                        .position(point(px(40.), px(30.)))
                        .child(div().size(px(10.)).bg(white())),
                )
                .into_any_element()
        }),
        |window, _| {
            window
                .rendered_frame
                .scene
                .quads
                .iter()
                .map(|quad| quad.bounds)
                .collect::<Vec<_>>()
        },
        false,
    );
}

struct CustomBounds(Rc<Cell<Bounds<Pixels>>>);

impl Element for CustomBounds {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.0.set(bounds);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[gpui::test]
fn round3_shift_unknown_element_bounds(cx: &mut TestAppContext) {
    let seen = Rc::new(Cell::new(Bounds::default()));
    let out = seen.clone();
    check_move(
        cx,
        Rc::new(move || CustomBounds(seen.clone()).into_any_element()),
        move |_, _| out.get(),
        false,
    );
}

#[gpui::test]
fn round3_shift_plain_text_replays(cx: &mut TestAppContext) {
    check_move(
        cx,
        Rc::new(|| {
            div()
                .id("card")
                .size_full()
                .bg(white())
                .child("Cached card")
                .into_any_element()
        }),
        |window, _| window.rendered_frame.scene.quads[0].bounds,
        true,
    );
}

#[gpui::test]
fn round3_underline_records_fully_excluded_visible_slice(cx: &mut TestAppContext) {
    let observed = Rc::new(Cell::new(None));
    let painted = observed.clone();
    cx.add_window(move |_, _| {
        Leaf(Rc::new(move || {
            let painted = painted.clone();
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let origin = point(px(20.), px(26.));
                    let width = px(50.);
                    let style = UnderlineStyle {
                        thickness: px(2.),
                        color: Some(white()),
                        wavy: false,
                    };
                    let clip = ContentMask {
                        bounds: Bounds::new(origin, size(px(12.), px(10.))),
                    };
                    let full = window.underline_bounds(origin, width, &style);
                    let scene = &mut window.next_frame.scene;
                    let outer = scene.begin_replay_bounds();
                    let spans = std::iter::once(
                        full.left()..full.left() + px(12.).scale(window.scale_factor()),
                    )
                    .collect::<Vec<_>>();
                    window.with_content_mask(Some(clip), |window| {
                        window.paint_underline_with_exclusions(origin, width, &style, &spans);
                    });
                    let scene = &mut window.next_frame.scene;
                    assert!(scene.underlines.is_empty());
                    painted.set(Some((scene.end_replay_bounds(outer), full)));
                },
            )
            .size_full()
            .into_any_element()
        }))
    });
    let (coverage, full) = observed.get().unwrap();
    assert_eq!(coverage, full);
}
