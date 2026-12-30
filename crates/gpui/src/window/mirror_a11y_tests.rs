use super::*;
use crate::{AccessibleAction, Background, Role, StatefulInteractiveElement as _, blue, green};
use accesskit::{ActionRequest, NodeId, Rect, TreeId};

fn quad_rect(quad: &crate::Quad) -> Rect {
    Rect {
        x0: quad.bounds.origin.x.0 as f64,
        y0: quad.bounds.origin.y.0 as f64,
        x1: quad.bounds.right().0 as f64,
        y1: quad.bounds.bottom().0 as f64,
    }
}

fn find_a11y_node(window: &Window, label: &str) -> (NodeId, Rect) {
    let update = window
        .a11y
        .last_tree_update()
        .expect("a11y tree update should be captured");
    let (id, node) = update
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .unwrap_or_else(|| panic!("a11y node with label {label:?} not found"));
    (*id, node.bounds().expect("a11y node should have bounds"))
}

fn find_quad_by_color(window: &Window, color: crate::Hsla) -> Rect {
    let target = Background::from(color);
    let quad = window
        .rendered_frame
        .scene
        .quads
        .iter()
        .find(|quad| quad.background == target)
        .unwrap_or_else(|| panic!("quad with color {color:?} not found"));
    quad_rect(quad)
}

fn dispatch_a11y_click(node: NodeId, window: &mut Window, cx: &mut App) {
    window.handle_a11y_action(
        ActionRequest {
            action: AccessibleAction::Click,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        },
        cx,
    );
}

#[gpui::test]
fn mirrored_element_a11y_bounds_match_painted_quads(cx: &mut TestAppContext) {
    struct MirroredElements;

    impl Render for MirroredElements {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("primary-btn")
                        .role(Role::Button)
                        .aria_label("Primary")
                        .absolute()
                        .left(px(0.))
                        .top(px(10.))
                        .w(px(100.))
                        .h(px(40.))
                        .bg(red()),
                )
                .child(
                    div()
                        .id("items-list")
                        .role(Role::List)
                        .aria_label("Items")
                        .absolute()
                        .left(px(20.))
                        .top(px(80.))
                        .w(px(200.))
                        .h(px(100.))
                        .bg(blue())
                        .child(
                            div()
                                .id("first-item")
                                .role(Role::ListItem)
                                .aria_label("First")
                                .absolute()
                                .left(px(10.))
                                .top(px(10.))
                                .w(px(100.))
                                .h(px(30.))
                                .bg(green()),
                        ),
                )
        }
    }

    for scale in [1.0_f32, 1.5, 2.0] {
        let handle = cx.open_window(size(px(1000.), px(300.)), |_, _| MirroredElements);
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        let scale_f64 = scale as f64;
        for mirrored in [false, true, false] {
            cx.update_window(handle.into(), |_, window, cx| {
                window.a11y.set_active_for_test(true);
                window.set_layout_mirrored(mirrored);
                window.refresh();
                window.draw(cx);

                let (_, btn_rect) = find_a11y_node(window, "Primary");
                let (_, list_rect) = find_a11y_node(window, "Items");
                let (_, item_rect) = find_a11y_node(window, "First");

                let btn_quad = find_quad_by_color(window, red());
                let list_quad = find_quad_by_color(window, blue());
                let item_quad = find_quad_by_color(window, green());

                assert_eq!(btn_rect, btn_quad, "mirrored={mirrored} scale={scale}");
                assert_eq!(list_rect, list_quad, "mirrored={mirrored} scale={scale}");
                assert_eq!(item_rect, item_quad, "mirrored={mirrored} scale={scale}");

                let (expected_btn_x0, expected_btn_x1) = if mirrored {
                    (900.0 * scale_f64, 1000.0 * scale_f64)
                } else {
                    (0.0, 100.0 * scale_f64)
                };
                assert_eq!(
                    btn_rect,
                    Rect {
                        x0: expected_btn_x0,
                        y0: 10.0 * scale_f64,
                        x1: expected_btn_x1,
                        y1: 50.0 * scale_f64,
                    },
                    "mirrored={mirrored} scale={scale}"
                );

                let (expected_list_x0, expected_list_x1) = if mirrored {
                    (780.0 * scale_f64, 980.0 * scale_f64)
                } else {
                    (20.0 * scale_f64, 220.0 * scale_f64)
                };
                assert_eq!(
                    list_rect,
                    Rect {
                        x0: expected_list_x0,
                        y0: 80.0 * scale_f64,
                        x1: expected_list_x1,
                        y1: 180.0 * scale_f64,
                    },
                    "mirrored={mirrored} scale={scale}"
                );

                let (expected_item_x0, expected_item_x1) = if mirrored {
                    (870.0 * scale_f64, 970.0 * scale_f64)
                } else {
                    (30.0 * scale_f64, 130.0 * scale_f64)
                };
                assert_eq!(
                    item_rect,
                    Rect {
                        x0: expected_item_x0,
                        y0: 90.0 * scale_f64,
                        x1: expected_item_x1,
                        y1: 120.0 * scale_f64,
                    },
                    "mirrored={mirrored} scale={scale}"
                );
            })
            .unwrap();
        }
    }
}

#[gpui::test]
fn mirrored_a11y_edges_are_whole_device_pixels_at_fractional_scale(cx: &mut TestAppContext) {
    // The logical edge scales back to just below device pixel 786.
    const LOGICAL: f32 = 786.0 / 2.625;

    struct FractionalButton;

    impl Render for FractionalButton {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().relative().size_full().child(
                div()
                    .id("fractional")
                    .role(Role::Button)
                    .aria_label("Fractional")
                    .absolute()
                    .left(px(LOGICAL))
                    .top(px(0.))
                    .w(px(LOGICAL))
                    .h(px(LOGICAL))
                    .bg(red()),
            )
        }
    }

    let handle = cx.open_window(size(px(1000.), px(400.)), |_, _| FractionalButton);
    cx.platform()
        .expect_window(handle.into())
        .simulate_scale_factor_change(2.625);
    for (mirrored, x0, x1) in [(false, 786., 1572.), (true, 1053., 1839.)] {
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(mirrored);
            window.refresh();
            window.draw(cx);

            let (_, rect) = find_a11y_node(window, "Fractional");
            let expected = Rect {
                x0,
                y0: 0.,
                x1,
                y1: 786.,
            };
            assert_eq!(rect, expected, "mirrored={mirrored}");
            assert_eq!(
                find_quad_by_color(window, red()),
                expected,
                "mirrored={mirrored}"
            );
        })
        .unwrap();
    }
}

#[gpui::test]
fn unmirrored_region_a11y_bounds_keep_ltr_order_and_match_painted_quads(cx: &mut TestAppContext) {
    struct UnmirroredButtons(Log);

    impl Render for UnmirroredButtons {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log_a = self.0.clone();
            let log_b = self.0.clone();
            let log_nested = self.0.clone();

            let btn_a = div()
                .id("btn-a")
                .role(Role::Button)
                .aria_label("Button A")
                .w(px(50.))
                .h(px(40.))
                .bg(red())
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    log_a.borrow_mut().push("A".into());
                });
            let btn_b = div()
                .id("btn-b")
                .role(Role::Button)
                .aria_label("Button B")
                .w(px(70.))
                .h(px(40.))
                .bg(blue())
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    log_b.borrow_mut().push("B".into());
                });
            let nested = Region(
                div()
                    .id("btn-nested")
                    .role(Role::Button)
                    .aria_label("Nested")
                    .w(px(40.))
                    .h(px(40.))
                    .bg(green())
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        log_nested.borrow_mut().push("Nested".into());
                    })
                    .into_any_element(),
            );

            let toolbar = div()
                .id("toolbar")
                .role(Role::Group)
                .aria_label("Toolbar")
                .flex()
                .w(px(200.))
                .h(px(40.))
                .child(btn_a)
                .child(div().w(px(20.)))
                .child(btn_b)
                .child(div().w(px(20.)))
                .child(nested);

            div().relative().size_full().child(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(20.))
                    .child(Region(toolbar.into_any_element())),
            )
        }
    }

    for scale in [1.0_f32, 1.5, 2.0] {
        let log = Log::default();
        let handle = cx.open_window(size(px(1000.), px(300.)), {
            let log = log.clone();
            move |_, _| UnmirroredButtons(log)
        });
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        let scale_f64 = scale as f64;
        // Region logical x: 10..210 in 1000 px window -> shift delta = 1000 - 10 - 10 - 200 = 780.
        // Physical region: x: 790..990.
        // Button A logical x: 10..60  -> physical x: 790..840.
        // Button B logical x: 80..150 -> physical x: 860..930.
        // Nested   logical x: 170..210 -> physical x: 950..990 (follows outermost region).
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(true);
            window.refresh();
            window.draw(cx);

            let (_, toolbar_rect) = find_a11y_node(window, "Toolbar");
            let (id_a, rect_a) = find_a11y_node(window, "Button A");
            let (id_b, rect_b) = find_a11y_node(window, "Button B");
            let (id_nested, rect_nested) = find_a11y_node(window, "Nested");

            let quad_a = find_quad_by_color(window, red());
            let quad_b = find_quad_by_color(window, blue());
            let quad_nested = find_quad_by_color(window, green());

            assert_eq!(rect_a, quad_a, "scale={scale}");
            assert_eq!(rect_b, quad_b, "scale={scale}");
            assert_eq!(rect_nested, quad_nested, "scale={scale}");

            assert_eq!(
                toolbar_rect,
                Rect {
                    x0: 790.0 * scale_f64,
                    y0: 20.0 * scale_f64,
                    x1: 990.0 * scale_f64,
                    y1: 60.0 * scale_f64,
                },
                "scale={scale}"
            );
            assert_eq!(
                rect_a,
                Rect {
                    x0: 790.0 * scale_f64,
                    y0: 20.0 * scale_f64,
                    x1: 840.0 * scale_f64,
                    y1: 60.0 * scale_f64,
                },
                "scale={scale}"
            );
            assert_eq!(
                rect_b,
                Rect {
                    x0: 860.0 * scale_f64,
                    y0: 20.0 * scale_f64,
                    x1: 930.0 * scale_f64,
                    y1: 60.0 * scale_f64,
                },
                "scale={scale}"
            );
            assert_eq!(
                rect_nested,
                Rect {
                    x0: 950.0 * scale_f64,
                    y0: 20.0 * scale_f64,
                    x1: 990.0 * scale_f64,
                    y1: 60.0 * scale_f64,
                },
                "scale={scale}"
            );
            assert!(
                rect_a.x1 < rect_b.x0 && rect_b.x1 < rect_nested.x0,
                "LTR order preserved inside shifted unmirrored region"
            );

            dispatch_a11y_click(id_a, window, cx);
            dispatch_a11y_click(id_b, window, cx);
            dispatch_a11y_click(id_nested, window, cx);
        })
        .unwrap();

        assert_eq!(*log.borrow(), ["A", "B", "Nested"], "scale={scale}");
    }
}

#[gpui::test]
fn synthetic_a11y_children_bounds_are_not_double_mirrored(cx: &mut TestAppContext) {
    const SYNTH_MIRRORED_RECT: Rect = Rect {
        x0: 123.0,
        y0: 45.0,
        x1: 456.0,
        y1: 89.0,
    };
    const SYNTH_UNMIRRORED_RECT: Rect = Rect {
        x0: 210.0,
        y0: 130.0,
        x1: 310.0,
        y1: 160.0,
    };

    struct SyntheticHost;

    impl Render for SyntheticHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mirrored_host = div()
                .id("mirrored-host")
                .role(Role::List)
                .aria_label("Mirrored Host")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .w(px(200.))
                .h(px(100.))
                .bg(red())
                .a11y_synthetic_children(|builder| {
                    let id = builder.synthetic_node_id("row-0");
                    let mut child = accesskit::Node::new(Role::ListItem);
                    child.set_label("Synthetic Mirrored");
                    child.set_bounds(SYNTH_MIRRORED_RECT);
                    builder.push_child(id, child);
                });

            let unmirrored_host = Region(
                div()
                    .id("unmirrored-host")
                    .role(Role::List)
                    .aria_label("Unmirrored Host")
                    .w(px(120.))
                    .h(px(60.))
                    .bg(blue())
                    .a11y_synthetic_children(|builder| {
                        let id = builder.synthetic_node_id("row-1");
                        let mut child = accesskit::Node::new(Role::ListItem);
                        child.set_label("Synthetic Unmirrored");
                        child.set_bounds(SYNTH_UNMIRRORED_RECT);
                        builder.push_child(id, child);
                    })
                    .into_any_element(),
            );

            div().relative().size_full().child(mirrored_host).child(
                div()
                    .absolute()
                    .left(px(40.))
                    .top(px(120.))
                    .child(unmirrored_host),
            )
        }
    }

    for scale in [1.0_f32, 1.5] {
        let handle = cx.open_window(size(px(1000.), px(300.)), |_, _| SyntheticHost);
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(true);
            window.refresh();
            window.draw(cx);

            let (_, mirrored_host_rect) = find_a11y_node(window, "Mirrored Host");
            let (_, unmirrored_host_rect) = find_a11y_node(window, "Unmirrored Host");
            let (_, synth_mirrored_rect) = find_a11y_node(window, "Synthetic Mirrored");
            let (_, synth_unmirrored_rect) = find_a11y_node(window, "Synthetic Unmirrored");

            assert_eq!(mirrored_host_rect, find_quad_by_color(window, red()));
            assert_eq!(unmirrored_host_rect, find_quad_by_color(window, blue()));
            assert_eq!(
                synth_mirrored_rect, SYNTH_MIRRORED_RECT,
                "synthetic child bounds must not be re-mirrored"
            );
            assert_eq!(
                synth_unmirrored_rect, SYNTH_UNMIRRORED_RECT,
                "synthetic child bounds inside unmirrored region must not be shifted"
            );
        })
        .unwrap();
    }
}

#[gpui::test]
fn a11y_click_action_on_mirrored_overlay_over_unmirrored_region_hits_overlay(
    cx: &mut TestAppContext,
) {
    struct OverlayOverRegion(Log);

    impl Render for OverlayOverRegion {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let target = |name: &'static str, color| {
                let log = self.0.clone();
                div()
                    .id(name)
                    .role(Role::Button)
                    .aria_label(name)
                    .w(px(20.))
                    .h(px(20.))
                    .bg(color)
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        log.borrow_mut().push(name.into());
                    })
            };
            let region = div()
                .flex()
                .w(px(50.))
                .h(px(20.))
                .child(target("a", red()))
                .child(div().w(px(10.)))
                .child(target("b", blue()));
            let card = target("card", green())
                .absolute()
                .left(px(30.))
                .top_0()
                .occlude();
            div()
                .size_full()
                .child(Region(region.into_any_element()))
                .child(deferred(card))
        }
    }

    for scale in [1.0_f32, 2.0] {
        let log = Log::default();
        let handle = cx.open_window(size(px(1000.), px(300.)), {
            let log = log.clone();
            move |_, _| OverlayOverRegion(log)
        });
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        let scale_f64 = scale as f64;
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(true);
            window.refresh();
            window.draw(cx);

            let (card_id, card_rect) = find_a11y_node(window, "card");
            let (b_id, b_rect) = find_a11y_node(window, "b");
            assert_eq!(card_rect, find_quad_by_color(window, green()));
            assert_eq!(b_rect, find_quad_by_color(window, blue()));
            assert_eq!(
                card_rect,
                Rect {
                    x0: 950.0 * scale_f64,
                    y0: 0.0,
                    x1: 970.0 * scale_f64,
                    y1: 20.0 * scale_f64,
                },
                "scale={scale}"
            );
            assert_eq!(
                b_rect,
                Rect {
                    x0: 980.0 * scale_f64,
                    y0: 0.0,
                    x1: 1000.0 * scale_f64,
                    y1: 20.0 * scale_f64,
                },
                "scale={scale}"
            );

            dispatch_a11y_click(card_id, window, cx);
            dispatch_a11y_click(b_id, window, cx);
        })
        .unwrap();

        assert_eq!(*log.borrow(), ["card", "b"], "scale={scale}");
    }
}

struct CustomBoundsButton {
    id: crate::ElementId,
    label: &'static str,
    custom_rect: Rect,
    width: Pixels,
    height: Pixels,
    color: crate::Hsla,
    log: Log,
}

impl Element for CustomBoundsButton {
    type RequestLayoutState = ();
    type PrepaintState = crate::Hitbox;

    fn id(&self) -> Option<crate::ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = crate::Style::default();
        style.size.width = self.width.into();
        style.size.height = self.height.into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) -> crate::Hitbox {
        window.insert_hitbox(bounds, crate::HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut crate::Hitbox,
        window: &mut Window,
        _: &mut App,
    ) {
        window.paint_quad(fill(bounds, self.color));
        let hitbox = hitbox.clone();
        let log = self.log.clone();
        let label = self.label;
        window.on_mouse_event(move |event: &crate::MouseDownEvent, phase, window, _| {
            if phase == crate::DispatchPhase::Bubble
                && event.button == MouseButton::Left
                && hitbox.is_hovered(window)
            {
                log.borrow_mut().push(label.into());
            }
        });
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Button)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_label(self.label);
        node.set_bounds(self.custom_rect);
    }
}

#[gpui::test]
fn custom_a11y_bounds_in_unmirrored_region_clicks_painted_element_and_preserves_rect(
    cx: &mut TestAppContext,
) {
    const CUSTOM_RECT: Rect = Rect {
        x0: 111.0,
        y0: 222.0,
        x1: 333.0,
        y1: 444.0,
    };

    struct CustomBoundsRegion(Log);

    impl Render for CustomBoundsRegion {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log_nested = self.0.clone();

            let custom_a = CustomBoundsButton {
                id: "custom-a".into(),
                label: "Custom A",
                custom_rect: CUSTOM_RECT,
                width: px(50.),
                height: px(40.),
                color: red(),
                log: self.0.clone(),
            };
            let nested = Region(
                div()
                    .id("btn-nested")
                    .role(Role::Button)
                    .aria_label("Nested")
                    .w(px(40.))
                    .h(px(40.))
                    .bg(green())
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        log_nested.borrow_mut().push("Nested".into());
                    })
                    .into_any_element(),
            );

            let toolbar = div()
                .flex()
                .w(px(200.))
                .h(px(40.))
                .child(custom_a)
                .child(div().w(px(110.)))
                .child(nested);

            div().relative().size_full().child(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(20.))
                    .child(Region(toolbar.into_any_element())),
            )
        }
    }

    for scale in [1.0_f32, 1.5, 2.0] {
        let log = Log::default();
        let handle = cx.open_window(size(px(1000.), px(300.)), {
            let log = log.clone();
            move |_, _| CustomBoundsRegion(log)
        });
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        // Region logical x: 10..210 -> shifted to 790..990 (delta 780).
        // Custom A logical x: 10..60 -> painted at 790..840 (frame reflection would be 940..990,
        // overlapping Nested at 950..990).
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(true);
            window.refresh();
            window.draw(cx);

            let (custom_id, custom_rect) = find_a11y_node(window, "Custom A");
            let (nested_id, _) = find_a11y_node(window, "Nested");

            assert_eq!(
                custom_rect, CUSTOM_RECT,
                "explicit AccessKit bounds from write_a11y_info must stay untouched (scale={scale})"
            );
            assert_eq!(
                window.a11y.node_bounds[&custom_id],
                Bounds::new(point(px(790.), px(20.)), size(px(50.), px(40.))),
                "click bounds must follow the painted element inside with_unmirrored (scale={scale})"
            );

            dispatch_a11y_click(custom_id, window, cx);
            dispatch_a11y_click(nested_id, window, cx);
        })
        .unwrap();

        assert_eq!(*log.borrow(), ["Custom A", "Nested"], "scale={scale}");
    }
}

#[gpui::test]
fn list_autoscroll_retry_updates_a11y_click_bounds_to_painted_position(cx: &mut TestAppContext) {
    struct AutoscrollListView {
        state: crate::ListState,
        log: Log,
        item1_prepaints: Rc<Cell<usize>>,
    }

    impl Render for AutoscrollListView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log = self.log.clone();
            let item1_prepaints = self.item1_prepaints.clone();
            div().relative().size_full().child(
                div()
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(200.))
                    .h(px(120.))
                    .child(
                        crate::list(self.state.clone(), move |ix, _, _| {
                            let log = log.clone();
                            match ix {
                                0 => div()
                                    .id("list-item-0")
                                    .role(Role::Button)
                                    .aria_label("Item 0")
                                    .w_full()
                                    .h(px(40.))
                                    .bg(red())
                                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                        log.borrow_mut().push("Item 0".into());
                                    })
                                    .into_any_element(),
                                1 => {
                                    let prepaints = item1_prepaints.clone();
                                    div()
                                        .id("list-item-1")
                                        .role(Role::Button)
                                        .aria_label("Item 1")
                                        .w_full()
                                        .h(px(40.))
                                        .bg(blue())
                                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                            log.borrow_mut().push("Item 1".into());
                                        })
                                        .child(
                                            canvas(
                                                move |_, _, _| {
                                                    prepaints.set(prepaints.get() + 1);
                                                },
                                                |_, _, _, _| {},
                                            )
                                            .size_full(),
                                        )
                                        .into_any_element()
                                }
                                2 => div()
                                    .id("list-item-2")
                                    .role(Role::Button)
                                    .aria_label("Item 2")
                                    .w_full()
                                    .h(px(80.))
                                    .bg(green())
                                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                        log.borrow_mut().push("Item 2".into());
                                    })
                                    .child(
                                        canvas(
                                            |bounds, window, _| {
                                                if window.is_a11y_active()
                                                    && bounds.bottom() > px(120.)
                                                {
                                                    window.request_autoscroll(bounds);
                                                }
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .size_full(),
                                    )
                                    .into_any_element(),
                                _ => unreachable!(),
                            }
                        })
                        .size_full(),
                    ),
            )
        }
    }

    for mirrored in [false, true] {
        let log = Log::default();
        let item1_prepaints = Rc::new(Cell::new(0));
        let state = crate::ListState::new(3, crate::ListAlignment::Top, px(0.));
        let handle = cx.open_window(size(px(1000.), px(300.)), {
            let log = log.clone();
            let item1_prepaints = item1_prepaints.clone();
            move |_, _| AutoscrollListView {
                state,
                log,
                item1_prepaints,
            }
        });

        // Pre-scroll attempt: Item 0 at y=0..40, Item 1 at y=40..80, Item 2 at y=80..160 (triggers
        // autoscroll retry). Post-scroll painted pass: Item 1 at y=0..40, Item 2 at y=40..120.
        // Item 1's stale pre-scroll center (y=60) now falls inside Item 2.
        cx.update_window(handle.into(), |_, window, cx| {
            item1_prepaints.set(0);
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(mirrored);
            window.refresh();
            window.draw(cx);

            assert_eq!(
                item1_prepaints.get(),
                2,
                "list autoscroll must prepaint Item 1 twice (mirrored={mirrored})"
            );

            let (id_1, rect_1) = find_a11y_node(window, "Item 1");
            let (id_2, rect_2) = find_a11y_node(window, "Item 2");
            assert_eq!(rect_1, find_quad_by_color(window, blue()));
            assert_eq!(rect_2, find_quad_by_color(window, green()));

            let expected_x = if mirrored { px(800.) } else { px(0.) };
            assert_eq!(
                window.a11y.node_bounds[&id_1],
                Bounds::new(point(expected_x, px(0.)), size(px(200.), px(40.))),
                "mirrored={mirrored}"
            );
            assert_eq!(
                window.a11y.node_bounds[&id_2],
                Bounds::new(point(expected_x, px(40.)), size(px(200.), px(80.))),
                "mirrored={mirrored}"
            );

            dispatch_a11y_click(id_1, window, cx);
            dispatch_a11y_click(id_2, window, cx);
        })
        .unwrap();

        assert_eq!(*log.borrow(), ["Item 1", "Item 2"], "mirrored={mirrored}");
    }
}

#[gpui::test]
fn unpainted_descendant_in_hidden_wrapper_has_no_a11y_click_bounds(cx: &mut TestAppContext) {
    struct HiddenDescendantInRegion(Log);

    impl Render for HiddenDescendantInRegion {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let log_hidden = self.0.clone();
            let log_nested = self.0.clone();

            let hidden_wrapper = div().invisible().w(px(50.)).h(px(40.)).child(
                div()
                    .id("hidden-btn-a")
                    .role(Role::Button)
                    .aria_label("Hidden A")
                    .w(px(50.))
                    .h(px(40.))
                    .bg(red())
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        log_hidden.borrow_mut().push("Hidden A".into());
                    }),
            );
            let nested = Region(
                div()
                    .id("btn-nested")
                    .role(Role::Button)
                    .aria_label("Nested")
                    .w(px(40.))
                    .h(px(40.))
                    .bg(green())
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        log_nested.borrow_mut().push("Nested".into());
                    })
                    .into_any_element(),
            );

            let toolbar = div()
                .flex()
                .w(px(200.))
                .h(px(40.))
                .child(hidden_wrapper)
                .child(div().w(px(110.)))
                .child(nested);

            div().relative().size_full().child(
                div()
                    .absolute()
                    .left(px(10.))
                    .top(px(20.))
                    .child(Region(toolbar.into_any_element())),
            )
        }
    }

    for scale in [1.0_f32, 1.5, 2.0] {
        let log = Log::default();
        let handle = cx.open_window(size(px(1000.), px(300.)), {
            let log = log.clone();
            move |_, _| HiddenDescendantInRegion(log)
        });
        cx.platform()
            .expect_window(handle.into())
            .simulate_scale_factor_change(scale);

        // Hidden A is prepainted at logical x=10..60 (frame reflection 940..990, overlapping
        // Nested at 950..990) but never reaches Drawable::paint because its wrapper is invisible.
        cx.update_window(handle.into(), |_, window, cx| {
            window.a11y.set_active_for_test(true);
            window.set_layout_mirrored(true);
            window.refresh();
            window.draw(cx);

            let (hidden_id, _) = find_a11y_node(window, "Hidden A");
            let (nested_id, _) = find_a11y_node(window, "Nested");

            assert!(
                !window.a11y.node_bounds.contains_key(&hidden_id),
                "unpainted descendant must have no node_bounds entry (scale={scale})"
            );

            dispatch_a11y_click(hidden_id, window, cx);
            assert!(
                log.borrow().is_empty(),
                "clicking unpainted descendant must not activate sibling (scale={scale})"
            );

            dispatch_a11y_click(nested_id, window, cx);
        })
        .unwrap();

        assert_eq!(*log.borrow(), ["Nested"], "scale={scale}");
    }
}
