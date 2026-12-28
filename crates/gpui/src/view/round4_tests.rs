use super::*;
use crate::{
    AppContext as _, InteractiveElement as _, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement as _, PlatformInput, StatefulInteractiveElement as _, TestAppContext, black, div,
    point, px, white,
};
use std::{cell::Cell, rc::Rc};

struct CachedRoot<V>(Entity<V>);

impl<V: Render> Render for CachedRoot<V> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(cached(&self.0))
    }
}

fn cached<V: Render>(view: &Entity<V>) -> ViewElement<Entity<V>> {
    view.clone()
        .cached(StyleRefinement::default().size(px(40.)))
}

fn white_at_pointer(window: &Window) -> bool {
    let at = point(px(20.), px(20.)).scale(window.scale_factor());
    window
        .rendered_frame
        .scene
        .quads
        .iter()
        .filter(|quad| {
            quad.bounds
                .intersect(&quad.content_mask.bounds)
                .contains(&at)
        })
        .max_by_key(|quad| quad.order)
        .is_some_and(|quad| quad.background == white().into())
}

fn mouse_down(x: f32) -> PlatformInput {
    PlatformInput::MouseDown(MouseDownEvent {
        position: point(px(x), px(20.)),
        button: MouseButton::Left,
        ..Default::default()
    })
}

struct RedrawState {
    parent: Cell<Option<EntityId>>,
    mounted: Cell<bool>,
    unmount_on_click: bool,
    clicks: Cell<usize>,
    replacement_clicks: Cell<usize>,
}

struct RedrawChild(Rc<RedrawState>);

impl Render for RedrawChild {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let state = self.0.clone();
        div()
            .size_full()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                let clicks = state.clicks.get() + 1;
                state.clicks.set(clicks);
                if clicks == 1 {
                    state.mounted.set(!state.unmount_on_click);
                    cx.notify(state.parent.get().unwrap());
                    window.draw(cx).clear(cx);
                }
            })
    }
}

struct RedrawParent {
    child: Entity<RedrawChild>,
    state: Rc<RedrawState>,
}

impl Render for RedrawParent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.state.mounted.get() {
            div().size_full().child(cached(&self.child))
        } else {
            let state = self.state.clone();
            div().size_full().child(div().size_full().on_mouse_down(
                MouseButton::Left,
                move |_, _, _| {
                    state
                        .replacement_clicks
                        .set(state.replacement_clicks.get() + 1);
                },
            ))
        }
    }
}

fn redraw_in_mouse_callback(cx: &mut TestAppContext, unmount: bool) {
    let state = Rc::new(RedrawState {
        parent: Cell::new(None),
        mounted: Cell::new(true),
        unmount_on_click: unmount,
        clicks: Cell::new(0),
        replacement_clicks: Cell::new(0),
    });
    let handle = cx.add_window(|_, cx| {
        let child = cx.new(|_| RedrawChild(state.clone()));
        let parent = cx.new(|_| RedrawParent {
            child,
            state: state.clone(),
        });
        state.parent.set(Some(parent.entity_id()));
        CachedRoot(parent)
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(20.), px(20.)), cx);
        window.refresh();
        window.draw(cx).clear(cx);
        window.dispatch_event(mouse_down(20.), cx);
        assert_eq!(
            state.clicks.get(),
            1,
            "first click must redraw synchronously"
        );

        window.dispatch_event(mouse_down(20.), cx);
        if unmount {
            assert_eq!(state.clicks.get(), 1, "removed listener must stay removed");
            assert_eq!(
                state.replacement_clicks.get(),
                1,
                "the new frame must keep its replacement listener"
            );
        } else {
            assert_eq!(state.clicks.get(), 2, "mounted listener must still fire");
        }
    })
    .unwrap();
}

#[gpui::test]
fn round4_mouse_redraw_keeps_mounted_listener(cx: &mut TestAppContext) {
    redraw_in_mouse_callback(cx, false);
}

#[gpui::test]
fn round4_mouse_redraw_keeps_replacement_listener(cx: &mut TestAppContext) {
    redraw_in_mouse_callback(cx, true);
}

struct NotifiedChild {
    light: bool,
}

impl Render for NotifiedChild {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(if self.light { white() } else { black() })
    }
}

struct NotifyingParent {
    child: Entity<NotifiedChild>,
    light: Rc<Cell<bool>>,
}

impl Render for NotifyingParent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let light = self.light.get();
        self.child.update(cx, |child, cx| {
            if child.light != light {
                child.light = light;
                cx.notify();
            }
        });
        div().size_full().child(cached(&self.child))
    }
}

#[gpui::test]
fn round4_nested_cached_view_sees_notify_during_parent_render(cx: &mut TestAppContext) {
    let light = Rc::new(Cell::new(false));
    let handle = cx.add_window(|_, cx| {
        let child = cx.new(|_| NotifiedChild { light: false });
        CachedRoot(cx.new(|_| NotifyingParent {
            child,
            light: light.clone(),
        }))
    });
    let parent = handle.update(cx, |root, _, _| root.0.entity_id()).unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(!white_at_pointer(window));

        cx.notify(parent);
        window.draw(cx).clear(cx);
        assert_eq!(
            window.frame_cache_stats().hits,
            1,
            "clean child must replay"
        );

        light.set(true);
        cx.notify(parent);
        window.draw(cx).clear(cx);
        assert!(white_at_pointer(window), "parent render notified the child");
    })
    .unwrap();
}

#[derive(Clone, Copy)]
enum DeferredContent {
    CachedChild,
    PaintOnly,
}

struct DeferredNotificationWrapper {
    child: Entity<NotifiedChild>,
    content: DeferredContent,
}

impl Render for DeferredNotificationWrapper {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let content = match self.content {
            DeferredContent::CachedChild => crate::deferred(cached(&self.child)).into_any_element(),
            DeferredContent::PaintOnly => {
                let child = self.child.clone();
                let canvas = crate::canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        let color = if child.read(cx).light {
                            white()
                        } else {
                            black()
                        };
                        window.paint_quad(crate::fill(bounds, color));
                    },
                )
                .size_full();
                // Only the inner deferred draw reads the child, and only in paint.
                crate::deferred(div().size_full().child(crate::deferred(canvas))).into_any_element()
            }
        };
        div().size_full().child(content)
    }
}

struct DeferredNotifyingParent {
    child: Entity<NotifiedChild>,
    wrapper: Entity<DeferredNotificationWrapper>,
    sibling: Entity<DeferredNotificationWrapper>,
    light: Rc<Cell<bool>>,
    notify_parent: bool,
}

impl Render for DeferredNotifyingParent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.light.replace(false) {
            assert_eq!(window.directly_notified.is_empty(), !self.notify_parent);
            self.child.update(cx, |child, cx| {
                child.light = true;
                cx.notify();
            });
        }
        div()
            .size_full()
            .flex()
            .child(cached(&self.wrapper))
            .child(cached(&self.sibling))
    }
}

fn deferred_notification_during_render(
    cx: &mut TestAppContext,
    content: DeferredContent,
    notify_parent: bool,
) {
    let light = Rc::new(Cell::new(false));
    let handle = cx.add_window(|_, cx| {
        let child = cx.new(|_| NotifiedChild { light: false });
        let unrelated = cx.new(|_| NotifiedChild { light: false });
        DeferredNotifyingParent {
            wrapper: cx.new(|_| DeferredNotificationWrapper {
                child: child.clone(),
                content,
            }),
            sibling: cx.new(|_| DeferredNotificationWrapper {
                child: unrelated,
                content,
            }),
            child,
            light: light.clone(),
            notify_parent,
        }
    });
    cx.update_window(handle.into(), |root, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(!white_at_pointer(window));

        if notify_parent {
            cx.notify(root.entity_id());
        }
        window.draw(cx).clear(cx);
        assert_eq!(
            window.frame_cache_stats().hits,
            2,
            "both clean wrappers must replay"
        );

        light.set(true);
        if notify_parent {
            cx.notify(root.entity_id());
        }
        window.draw(cx).clear(cx);
        assert!(
            white_at_pointer(window),
            "deferred paint must see the notification on the same draw"
        );
        assert_eq!(
            window.frame_cache_stats().hits,
            1,
            "only the unrelated deferred wrapper must replay"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round5_deferred_cached_child_sees_pending_notify(cx: &mut TestAppContext) {
    deferred_notification_during_render(cx, DeferredContent::CachedChild, true);
}

#[gpui::test]
fn round5_deferred_cached_child_sees_pending_notify_without_draw_start_ids(
    cx: &mut TestAppContext,
) {
    deferred_notification_during_render(cx, DeferredContent::CachedChild, false);
}

#[gpui::test]
fn round5_nested_deferred_canvas_sees_pending_paint_only_notify(cx: &mut TestAppContext) {
    deferred_notification_during_render(cx, DeferredContent::PaintOnly, false);
}

struct LayoutHover {
    group: bool,
}

impl Render for LayoutHover {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let target = div().id("lift").size(px(40.)).bg(black());
        div().size_full().child(if self.group {
            target
                .group("lift")
                .group_hover("lift", |style| style.mt(px(30.)).bg(white()))
        } else {
            target.hover(|style| style.mt(px(30.)).bg(white()))
        })
    }
}

fn layout_hover_stays_put(cx: &mut TestAppContext, group: bool) {
    let handle = cx.add_window(|_, _| LayoutHover { group });
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(80.), px(80.)), cx);
        window.draw(cx).clear(cx);
        window.simulate_mouse_move(point(px(20.), px(10.)), cx);
        let tops: Vec<_> = (0..8)
            .map(|_| {
                window.refresh();
                window.draw(cx).clear(cx);
                window
                    .rendered_frame
                    .pointer
                    .hitboxes
                    .iter()
                    .find(|hitbox| hitbox.bounds.size.width == px(40.))
                    .unwrap()
                    .bounds
                    .top()
            })
            .collect();
        assert_eq!(
            tops,
            [px(30.); 8],
            "hover layout must stay put without a move"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round4_layout_shifting_hover_does_not_flip_on_redraw(cx: &mut TestAppContext) {
    layout_hover_stays_put(cx, false);
}

#[gpui::test]
fn round4_layout_shifting_group_hover_does_not_flip_on_redraw(cx: &mut TestAppContext) {
    layout_hover_stays_put(cx, true);
}

struct HoverChild;

impl Render for HoverChild {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("hover")
            .size_full()
            .bg(black())
            .hover(|style| style.bg(white()))
    }
}

struct OverlayParent {
    child: Entity<HoverChild>,
    covered: Rc<Cell<bool>>,
}

impl Render for OverlayParent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div().relative().size_full().child(cached(&self.child));
        if self.covered.get() {
            root.child(
                div()
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .size(px(40.))
                    .occlude(),
            )
        } else {
            root
        }
    }
}

fn change_overlay(cx: &mut TestAppContext, initially_covered: bool) {
    let covered = Rc::new(Cell::new(initially_covered));
    let handle = cx.add_window(|_, cx| {
        let child = cx.new(|_| HoverChild);
        CachedRoot(cx.new(|_| OverlayParent {
            child,
            covered: covered.clone(),
        }))
    });
    let parent = handle.update(cx, |root, _, _| root.0.entity_id()).unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.simulate_mouse_move(point(px(20.), px(20.)), cx);
        window.refresh();
        window.draw(cx).clear(cx);
        assert_eq!(white_at_pointer(window), !initially_covered);

        covered.set(!initially_covered);
        cx.notify(parent);
        window.draw(cx).clear(cx);
        assert_eq!(
            white_at_pointer(window),
            initially_covered,
            "one draw must update hover after the overlay changes"
        );
    })
    .unwrap();
}

#[gpui::test]
fn round4_plain_hover_updates_when_overlay_is_removed(cx: &mut TestAppContext) {
    change_overlay(cx, true);
}

#[gpui::test]
fn round4_plain_hover_updates_when_overlay_is_added(cx: &mut TestAppContext) {
    change_overlay(cx, false);
}

struct IdGroupHost(Rc<Cell<usize>>);

impl Render for IdGroupHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sibling_builds = self.0.clone();
        div()
            .size_full()
            .child(
                div().id("host").group("row").w(px(100.)).h(px(40.)).child(
                    memo("target", (), |_, _| {
                        div()
                            .id("target")
                            .size_full()
                            .bg(black())
                            .group_active("row", |style| style.bg(white()))
                    })
                    .size(px(40.)),
                ),
            )
            .child(
                memo("sibling", (), move |_, _| {
                    sibling_builds.set(sibling_builds.get() + 1);
                    Empty
                })
                .size(px(40.)),
            )
    }
}

#[gpui::test]
fn round4_id_group_active_preserves_sibling_replay(cx: &mut TestAppContext) {
    let sibling_builds = Rc::new(Cell::new(0));
    let handle = cx.add_window(|_, _| IdGroupHost(sibling_builds.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        window.draw(cx).clear(cx);
        assert_eq!(window.frame_cache_stats().hits, 2);
        let before = sibling_builds.get();
        assert!(!white_at_pointer(window));

        window.dispatch_event(mouse_down(70.), cx);
        window.draw(cx).clear(cx);
        assert!(
            white_at_pointer(window),
            "press must paint the group active"
        );
        let press_hits = window.frame_cache_stats().hits;
        let press_builds = sibling_builds.get() - before;

        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position: point(px(70.), px(20.)),
                button: MouseButton::Left,
                ..Default::default()
            }),
            cx,
        );
        window.draw(cx).clear(cx);
        assert!(!white_at_pointer(window), "release must clear group active");
        assert_eq!(
            (press_hits, window.frame_cache_stats().hits),
            (1, 1),
            "the unrelated memo must hit on press and release"
        );
        assert_eq!((press_builds, sibling_builds.get() - before), (0, 0));
    })
    .unwrap();
}
