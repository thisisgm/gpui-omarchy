use smallvec::SmallVec;

use super::{App, DispatchNodeId, ElementId, FocusHandle, FocusId, GlobalElementId, Window};

pub(super) struct ModalHost {
    pub(super) id: GlobalElementId,
    pub(super) node: DispatchNodeId,
    layers: SmallVec<[ModalLayer; 1]>,
}

impl ModalHost {
    pub(super) fn is_active(&self) -> bool {
        !self.layers.is_empty()
    }

    pub(super) fn replayed(&self, node: DispatchNodeId) -> Self {
        debug_assert!(!self.is_active());
        Self {
            id: self.id.clone(),
            node,
            layers: SmallVec::new(),
        }
    }
}

struct ModalLayer {
    id: ElementId,
    node: DispatchNodeId,
    initial_focus: FocusId,
    restore: Option<FocusId>,
}

impl Window {
    pub(crate) fn register_modal_host(&mut self, id: GlobalElementId) -> usize {
        let index = self.next_frame.modal_hosts.len();
        self.next_frame.modal_hosts.push(ModalHost {
            id,
            node: self.next_frame.dispatch_tree.active_node_id().unwrap(),
            layers: SmallVec::new(),
        });
        index
    }

    pub(crate) fn register_modal_layer(
        &mut self,
        host: usize,
        id: ElementId,
        node: DispatchNodeId,
        initial_focus: FocusId,
    ) {
        self.next_frame.modal_hosts[host].layers.push(ModalLayer {
            id,
            node,
            initial_focus,
            restore: None,
        });
    }

    pub(crate) fn push_modal_branch(&mut self, inert: bool, overlay: bool) -> DispatchNodeId {
        self.next_frame
            .dispatch_tree
            .push_modal_branch(inert, overlay)
    }

    pub(crate) fn modal_inert(&self) -> bool {
        let tree = &self.next_frame.dispatch_tree;
        tree.active_node_id()
            .is_some_and(|id| tree.node(id).modal_inert)
    }

    pub(crate) fn with_modal_a11y<T>(&mut self, f: impl FnOnce(&mut Window) -> T) -> T {
        let inert = self.modal_inert();
        let previous = std::mem::replace(&mut self.a11y.modal_inert, inert);
        let result = f(self);
        self.a11y.modal_inert = previous;
        result
    }

    pub(super) fn reconcile_modal_focus(&mut self, cx: &mut App) {
        let old = &self.rendered_frame;
        let new = &mut self.next_frame;
        if !old
            .modal_hosts
            .iter()
            .chain(&new.modal_hosts)
            .any(ModalHost::is_active)
        {
            return;
        }

        let original_focus = self.focus;
        let old_node = old
            .focus
            .and_then(|id| old.dispatch_tree.focusable_node_id(id));
        let new_node = original_focus.and_then(|id| new.dispatch_tree.focusable_node_id(id));
        let old_contains =
            |parent| old_node.is_some_and(|node| old.dispatch_tree.contains_node(parent, node));
        let new_contains =
            |parent| new_node.is_some_and(|node| new.dispatch_tree.contains_node(parent, node));
        let mut desired = original_focus;
        let mounted = |id| {
            let node = new.dispatch_tree.focusable_node_id(id)?;
            if new.dispatch_tree.node(node).modal_inert {
                return None;
            }
            FocusHandle::for_id(id, &cx.focus_handles)
        };

        for host in new.modal_hosts.iter_mut().filter(|host| host.is_active()) {
            let previous = old.modal_hosts.iter().find(|old| old.id == host.id);
            let owns_focus =
                previous.is_some_and(|host| old_contains(host.node)) || new_contains(host.node);
            let focused_new_layer = host.layers.iter().any(|layer| {
                new_contains(layer.node)
                    && previous.is_none_or(|host| host.layers.iter().all(|old| old.id != layer.id))
            });
            let mut underlying_focus = if focused_new_layer {
                old.focus
            } else {
                original_focus.filter(|_| owns_focus)
            };
            // Rewrite restore links before throwing away a covered layer's focus history.
            let surviving_ids: SmallVec<[ElementId; 1]> =
                host.layers.iter().map(|layer| layer.id.clone()).collect();
            let old_layers = previous.map_or(&[][..], |host| host.layers.as_slice());
            let restore_through_removed =
                |mut restore, layers: &[ModalLayer], replacement: Option<DispatchNodeId>| {
                    for removed in layers
                        .iter()
                        .rev()
                        .filter(|layer| !surviving_ids.contains(&layer.id))
                    {
                        if let Some(id) = restore
                            && new.dispatch_tree.focusable_node_id(id).is_none_or(|node| {
                                replacement.is_some_and(|parent| {
                                    new.dispatch_tree.contains_node(parent, node)
                                })
                            })
                            && old.dispatch_tree.focusable_node_id(id).is_some_and(|node| {
                                old.dispatch_tree.contains_node(removed.node, node)
                            })
                        {
                            restore = removed.restore;
                        }
                    }
                    restore
                };
            for layer in &mut host.layers {
                let previous_layer = old_layers.iter().position(|old| old.id == layer.id);
                layer.restore = if let Some(index) = previous_layer {
                    restore_through_removed(old_layers[index].restore, &old_layers[..index], None)
                } else {
                    // A replacement can keep the field focused and still inherit its opener.
                    restore_through_removed(underlying_focus, old_layers, Some(layer.node))
                };
                let focused_in_layer = if previous_layer
                    .is_some_and(|index| old_contains(old_layers[index].node))
                {
                    old.focus
                } else {
                    underlying_focus.filter(|id| {
                        new.dispatch_tree
                            .focusable_node_id(*id)
                            .is_some_and(|node| new.dispatch_tree.contains_node(layer.node, node))
                    })
                };
                underlying_focus = focused_in_layer.or(Some(layer.initial_focus));
            }
        }

        // An explicit focus request can arrive before its target mounts.
        if original_focus != old.focus
            && new_node.is_none()
            && original_focus.is_some_and(|id| old.dispatch_tree.focusable_node_id(id).is_none())
        {
            return;
        }

        // Restore down the old stack when multiple layers disappeared in one
        // frame. A sibling that currently owns focus always keeps it.
        let explicit_focus =
            original_focus != old.focus && original_focus.and_then(mounted).is_some();
        for host in old.modal_hosts.iter().rev() {
            let current = new.modal_hosts.iter().find(|new| new.id == host.id);
            for (index, layer) in host.layers.iter().enumerate().rev() {
                let survives =
                    current.is_some_and(|host| host.layers.iter().any(|new| new.id == layer.id));
                let owned_focus = old_contains(layer.node);
                if !survives && !explicit_focus && (owned_focus || original_focus.is_none()) {
                    let top = current.and_then(|host| host.layers.last());
                    desired = host.layers[..=index]
                        .iter()
                        .rev()
                        .filter_map(|other| other.restore)
                        .find(|id| {
                            mounted(*id).is_some()
                                && top.is_none_or(|layer| {
                                    new.dispatch_tree
                                        .focusable_node_id(*id)
                                        .is_some_and(|node| {
                                            new.dispatch_tree.contains_node(layer.node, node)
                                        })
                                })
                        });
                    break;
                }
            }
        }

        // A newly exposed top layer takes focus if the previous focus was
        // in this host or if no other mounted element owns focus.
        for host in &new.modal_hosts {
            let Some(top) = host.layers.last() else {
                continue;
            };
            if new.dispatch_tree.node(top.node).modal_inert {
                continue;
            }
            let prior_host = old.modal_hosts.iter().find(|old| old.id == host.id);
            let in_host =
                new_contains(host.node) || prior_host.is_some_and(|host| old_contains(host.node));
            if (in_host || original_focus.is_none()) && desired.and_then(mounted).is_none() {
                desired = [old.focus, Some(top.initial_focus)]
                    .into_iter()
                    .flatten()
                    .find(|id| {
                        mounted(*id).is_some()
                            && new
                                .dispatch_tree
                                .focusable_node_id(*id)
                                .is_some_and(|node| new.dispatch_tree.contains_node(top.node, node))
                    });
            }
        }

        let focus_vanished = desired.is_some_and(|id| mounted(id).is_none());
        let belongs_to_modal_host = old
            .modal_hosts
            .iter()
            .any(|host| host.is_active() && old_contains(host.node))
            || new
                .modal_hosts
                .iter()
                .any(|host| host.is_active() && new_contains(host.node));
        if focus_vanished && belongs_to_modal_host {
            desired = None;
        }
        if self.focus_enabled && desired != original_focus {
            if let Some(handle) = desired.and_then(mounted) {
                self.set_focused_handle(&handle, cx);
            } else {
                self.blur(cx);
            }
            self.next_frame.focus = self.focus;
            self.a11y.reconcile_modal_focus(self.focus);
            self.invalidator.set_dirty(true);
        }
    }

    pub(super) fn modal_key_fallback(&self) -> Option<DispatchNodeId> {
        let frame = &self.rendered_frame;
        frame.modal_hosts.iter().rev().find_map(|host| {
            let top = host.layers.last()?.node;
            (!frame.dispatch_tree.node(top).modal_inert).then_some(top)
        })
    }

    pub(super) fn tab_target(&mut self, reverse: bool) -> Option<FocusHandle> {
        let node_id = self
            .focus
            .and_then(|id| self.rendered_frame.dispatch_tree.focusable_node_id(id))
            .or_else(|| self.modal_key_fallback());
        let frame = &mut self.rendered_frame;
        let tree = &frame.dispatch_tree;
        let scope = node_id.and_then(|id| tree.node(id).modal_root);
        let accepts = |id| {
            !frame.modal_hosts.iter().any(ModalHost::is_active)
                || tree.focusable_node_id(id).is_some_and(|id| {
                    let node = tree.node(id);
                    !node.modal_inert && scope.is_none_or(|root| node.modal_root == Some(root))
                })
        };
        if reverse {
            frame.tab_stops.prev_matching(self.focus.as_ref(), accepts)
        } else {
            frame.tab_stops.next_matching(self.focus.as_ref(), accepts)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        Context, FocusHandle, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, PlatformInput, Point, Render, StatefulInteractiveElement,
        Styled, TestAppContext, Window, WindowHandle, deferred, div, memo, modal_scope, point,
        prelude::*, px, size,
    };

    crate::actions!(modal_scope_tests, [GlobalShortcut]);

    type Events = Rc<RefCell<Vec<(&'static str, &'static str)>>>;

    struct Pane {
        depth: usize,
        background: Option<FocusHandle>,
        first: FocusHandle,
        second_stop: FocusHandle,
        second: FocusHandle,
        sibling: FocusHandle,
        events: Events,
    }

    fn control(id: &'static str, focus: &FocusHandle, events: &Events) -> impl IntoElement {
        let hover = events.clone();
        let keys = events.clone();
        let clicks = events.clone();
        div()
            .id(id)
            .size(px(80.))
            .role(accesskit::Role::Button)
            .aria_label(id)
            .track_focus(focus)
            .on_hover(move |hovered, _, _| {
                if *hovered {
                    hover.borrow_mut().push(("hover", id));
                }
            })
            .on_key_down(move |_, _, _| keys.borrow_mut().push(("key", id)))
            .on_click(move |_, _, _| clicks.borrow_mut().push(("click", id)))
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let depth = self.depth;
            let background = self.background.clone();
            let first = self.first.clone();
            let second_stop = self.second_stop.clone();
            let second = self.second.clone();
            let events = self.events.clone();
            let host = memo("host-cache", (depth, background.is_some()), move |_, _| {
                let mut host = modal_scope("pane").w(px(200.)).h(px(120.));
                if let Some(background) = &background {
                    host = host.child(control("background", background, &events));
                }
                if depth > 0 {
                    host = host.overlay(
                        "first",
                        &first,
                        deferred(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .flex()
                                .child(control("first", &first, &events))
                                .child(control("second-stop", &second_stop, &events)),
                        ),
                    );
                }
                if depth > 1 {
                    host = host.overlay(
                        "second",
                        &second,
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .child(control("second", &second, &events)),
                    );
                }
                host
            })
            .w(px(200.))
            .h(px(120.));
            div()
                .flex()
                .size_full()
                .on_key_down({
                    let events = self.events.clone();
                    move |_, _, _| events.borrow_mut().push(("key", "root"))
                })
                .child(host)
                .child(control("sibling", &self.sibling, &self.events))
        }
    }

    fn setup(cx: &mut TestAppContext, events: Events) -> WindowHandle<Pane> {
        cx.open_window(size(px(320.), px(120.)), |window, cx| {
            window.set_a11y_inspected(true);
            Pane {
                depth: 0,
                background: Some(cx.focus_handle().tab_stop(true)),
                first: cx.focus_handle().tab_stop(true),
                second_stop: cx.focus_handle().tab_stop(true),
                second: cx.focus_handle().tab_stop(true),
                sibling: cx.focus_handle().tab_stop(true),
                events,
            }
        })
    }

    fn draw(cx: &mut TestAppContext, handle: WindowHandle<Pane>) {
        cx.update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }

    fn depth(cx: &mut TestAppContext, handle: WindowHandle<Pane>, depth: usize) {
        handle.update(cx, |pane, _, _| pane.depth = depth).unwrap();
        draw(cx, handle);
    }

    fn click(cx: &mut TestAppContext, handle: WindowHandle<Pane>, position: Point<crate::Pixels>) {
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        })
        .unwrap();
    }

    fn focused(cx: &mut TestAppContext, handle: WindowHandle<Pane>) -> Option<FocusHandle> {
        cx.update_window(handle.into(), |_, window, cx| window.focused(cx))
            .unwrap()
    }

    #[gpui::test]
    fn modal_scope_host_input_and_accessibility(cx: &mut TestAppContext) {
        let events = Events::default();
        let handle = setup(cx, events.clone());
        cx.update(|cx| {
            cx.bind_keys([crate::KeyBinding::new("f8", GlobalShortcut, None)]);
            let events = events.clone();
            cx.on_action(move |_: &GlobalShortcut, _| events.borrow_mut().push(("key", "global")));
        });
        let (background, first, second_stop, sibling) = handle
            .update(cx, |pane, window, cx| {
                let background = pane.background.clone().unwrap();
                background.focus(window, cx);
                (
                    background,
                    pane.first.clone(),
                    pane.second_stop.clone(),
                    pane.sibling.clone(),
                )
            })
            .unwrap();
        draw(cx, handle);
        depth(cx, handle, 1);
        assert_eq!(focused(cx, handle), Some(first.clone()));
        cx.update_window(handle.into(), |_, window, _| {
            let update = window.a11y.last_tree_update().unwrap();
            let labels = update
                .nodes
                .iter()
                .filter_map(|(_, node)| node.label())
                .collect::<Vec<_>>();
            let frame = &window.rendered_frame;
            let hit = frame.hit_test(point(px(12.), px(12.)));
            let inert_hitboxes = &frame.pointer.inert_hitboxes;
            assert!(hit.ids.iter().all(|id| !inert_hitboxes.contains(id)));
            assert!(labels.contains(&"first"));
            assert!(labels.contains(&"sibling"));
            assert!(!labels.contains(&"background"));
            let (_, focus) = update
                .nodes
                .iter()
                .find(|(id, _)| *id == update.focus)
                .unwrap();
            assert_eq!(focus.label(), Some("first"));
        })
        .unwrap();

        click(cx, handle, point(px(180.), px(100.)));
        events.borrow_mut().clear();
        click(cx, handle, point(px(12.), px(12.)));
        cx.simulate_keystrokes(handle.into(), "x f8");
        assert!(events.borrow().contains(&("click", "first")));
        assert!(events.borrow().contains(&("hover", "first")));
        assert!(events.borrow().contains(&("key", "first")));
        let blocked = events
            .borrow()
            .iter()
            .any(|(_, id)| matches!(*id, "background" | "root" | "global"));
        assert!(!blocked, "{:?}", events.borrow());

        cx.simulate_keystrokes(handle.into(), "tab");
        assert_eq!(focused(cx, handle), Some(second_stop.clone()));
        cx.simulate_keystrokes(handle.into(), "tab");
        assert_eq!(focused(cx, handle), Some(first));
        cx.simulate_keystrokes(handle.into(), "shift-tab");
        assert_eq!(focused(cx, handle), Some(second_stop));

        click(cx, handle, point(px(220.), px(12.)));
        cx.simulate_keystrokes(handle.into(), "x f8");
        assert_eq!(focused(cx, handle), Some(sibling.clone()));
        assert!(events.borrow().contains(&("click", "sibling")));
        assert!(events.borrow().contains(&("hover", "sibling")));
        assert!(events.borrow().contains(&("key", "sibling")));
        assert!(events.borrow().contains(&("key", "global")));
        depth(cx, handle, 0);
        assert_eq!(focused(cx, handle), Some(sibling));
        click(cx, handle, point(px(12.), px(12.)));
        assert_eq!(focused(cx, handle), Some(background));
        assert!(events.borrow().contains(&("click", "background")));
    }

    #[gpui::test]
    fn modal_scope_nested_restore_and_removed_handles(cx: &mut TestAppContext) {
        let events = Events::default();
        let handle = setup(cx, events.clone());
        let (background, second_stop, second) = handle
            .update(cx, |pane, window, cx| {
                let background = pane.background.clone().unwrap();
                background.focus(window, cx);
                (background, pane.second_stop.clone(), pane.second.clone())
            })
            .unwrap();
        draw(cx, handle);
        depth(cx, handle, 1);
        cx.simulate_keystrokes(handle.into(), "tab");
        assert_eq!(focused(cx, handle), Some(second_stop.clone()));
        depth(cx, handle, 2);
        assert_eq!(focused(cx, handle), Some(second.clone()));
        cx.simulate_keystrokes(handle.into(), "shift-tab");
        assert_eq!(focused(cx, handle), Some(second));
        click(cx, handle, point(px(100.), px(12.)));
        assert!(!events.borrow().contains(&("click", "second-stop")));
        depth(cx, handle, 1);
        assert_eq!(focused(cx, handle), Some(second_stop));
        depth(cx, handle, 0);
        assert_eq!(focused(cx, handle), Some(background.clone()));

        depth(cx, handle, 2);
        handle
            .update(cx, |pane, _, _| pane.background = None)
            .unwrap();
        depth(cx, handle, 0);
        assert_eq!(focused(cx, handle), None);
        cx.update_window(handle.into(), |_, window, _| {
            for host in &window.rendered_frame.modal_hosts {
                assert!(host.layers.is_empty());
            }
        })
        .unwrap();
        let weak = background.downgrade();
        drop(background);
        assert!(weak.upgrade().is_none());
    }
}
