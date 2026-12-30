use crate::{
    App, AppContext as _, Bounds, Context, Entity, FrameCacheStats, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Role, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, TestAppContext, TextAlign, VisualTestContext, Window, div, point,
    px, red, size,
};

struct Leaf(&'static str);

impl Render for Leaf {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(self.0)
            .role(Role::Button)
            .aria_label(self.0)
            .debug_selector(|| self.0.into())
            .size_full()
            .bg(red())
            .on_click(|_, _, _| {})
    }
}

struct Root {
    leaves: [Entity<Leaf>; 2],
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let [first, second] = self.leaves.clone();
        let style = StyleRefinement::default().w(px(30.)).h(px(20.));
        div()
            .size_full()
            .flex()
            .child(first.cached(style.clone()))
            .child(second.cached(style))
    }
}

fn open(cx: &mut TestAppContext) -> (Entity<Root>, VisualTestContext) {
    cx.add_window_view(|_, cx| Root {
        leaves: ["first", "second"].map(|name| cx.new(|_| Leaf(name))),
    })
}

fn stats(cx: &mut VisualTestContext) -> FrameCacheStats {
    cx.update(|window, _| window.frame_cache_stats())
}

fn draw(cx: &mut VisualTestContext, change: impl FnOnce(&mut Window, &mut App)) {
    cx.update(change);
    cx.run_until_parked_with_frame();
}

#[crate::test]
fn each_frame_counts_the_cached_views_it_reused(cx: &mut TestAppContext) {
    let (root, mut cx) = open(cx);
    draw(&mut cx, |window, _| window.refresh());
    assert_eq!(stats(&mut cx), FrameCacheStats { hits: 0, misses: 2 });

    let first = cx.read_entity(&root, |root, _| root.leaves[0].clone());
    draw(&mut cx, |_, cx| first.update(cx, |_, cx| cx.notify()));
    assert_eq!(stats(&mut cx), FrameCacheStats { hits: 1, misses: 1 });

    draw(&mut cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    assert_eq!(stats(&mut cx), FrameCacheStats { hits: 2, misses: 0 });

    draw(&mut cx, |window, _| window.set_a11y_inspected(true));
    draw(&mut cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    assert_eq!(
        stats(&mut cx),
        FrameCacheStats { hits: 2, misses: 0 },
        "inspection reuses the accessibility nodes of cached views"
    );
}

#[crate::test]
fn a_rolled_back_prepaint_counts_no_views(cx: &mut TestAppContext) {
    let (root, mut cx) = open(cx);
    let leaf = cx.read_entity(&root, |root, _| root.leaves[0].clone());
    cx.draw(point(px(0.), px(0.)), size(px(50.), px(50.)), |_, _| {
        crate::canvas(
            move |bounds: Bounds<Pixels>, window, cx| {
                let before = window.next_frame.cache_stats;
                let result = window.transact(|window| {
                    let style = StyleRefinement::default().size_full();
                    let mut element = leaf.cached(style).into_any_element();
                    element.layout_as_root(bounds.size.into(), window, cx);
                    element.prepaint(window, cx);
                    assert_eq!(window.next_frame.cache_stats.misses, before.misses + 1);
                    Err::<(), ()>(())
                });
                assert!(result.is_err());
                assert_eq!(window.next_frame.cache_stats, before);
            },
            |_, _, _, _| {},
        )
        .size_full()
    });
}

#[crate::test]
fn the_rendered_frame_can_be_inspected(cx: &mut TestAppContext) {
    let (root, mut cx) = open(cx);
    let first = Bounds::new(point(px(0.), px(0.)), size(px(30.), px(20.)));
    let second = Bounds::new(point(px(30.), px(0.)), size(px(30.), px(20.)));
    // The second frame is replayed from the view cache.
    for _ in 0..2 {
        cx.update(|window, _| {
            let hitboxes: Vec<_> = window
                .rendered_hitboxes()
                .iter()
                .map(|h| h.bounds)
                .collect();
            assert_eq!(hitboxes, [first, second]);
            let selectors: Vec<_> = window.rendered_debug_bounds().collect();
            assert_eq!(selectors, [("first", first), ("second", second)]);
            let quads = &window.rendered_scene().quads;
            assert_eq!(quads.len(), 2);
            assert!(quads.iter().all(|quad| quad.background == red().into()));
        });
        draw(&mut cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    }
}

#[crate::test]
fn the_accessibility_tree_is_built_for_inspection_only_on_request(cx: &mut TestAppContext) {
    let (_, mut cx) = open(cx);
    let window = cx.update(|window, _| window.window_handle());
    draw(&mut cx, |window, _| {
        assert!(!window.is_a11y_active());
        assert!(window.last_a11y_update().is_none());
        window.set_a11y_inspected(true);
    });
    cx.update(|window, _| {
        assert!(window.is_a11y_active());
        let update = window.last_a11y_update().expect("the tree was built");
        let buttons: Vec<_> = update
            .tree
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == Role::Button)
            .collect();
        assert_eq!(buttons.len(), 2);
        for ((id, node), name) in buttons.into_iter().zip(["first", "second"]) {
            assert_eq!(node.label(), Some(name));
            let info = update.node_info(*id).expect("an element made the node");
            assert!(!info.synthetic);
            assert!(info.element_id.as_ref().is_some_and(|id| id.contains(name)));
            assert!(info.view.is_some_and(|view| view.ends_with("Leaf")));
            #[cfg(debug_assertions)]
            assert_eq!(info.source_location.map(|at| at.file()), Some(file!()));
        }
        assert!(update.node_info(super::a11y::ROOT_NODE_ID).is_none());
    });
    assert_eq!(cx.platform().expect_window(window).a11y_tree_updates(), 0);

    cx.update(|window, _| window.a11y.set_active_for_test(true));
    draw(&mut cx, |window, _| window.refresh());
    assert_eq!(
        cx.platform().expect_window(window).a11y_tree_updates(),
        1,
        "the platform asked for the tree"
    );

    cx.update(|window, _| window.a11y.set_active_for_test(false));
    draw(&mut cx, |window, _| window.set_a11y_inspected(false));
    cx.update(|window, _| assert!(!window.is_a11y_active()));
}

struct Parent {
    child: Entity<Leaf>,
}

impl Render for Parent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.child.clone())
    }
}

#[crate::test]
fn view_names_are_kept_only_for_the_tree_drawn_last(cx: &mut TestAppContext) {
    let (parent, mut cx) = cx.add_window_view(|_, cx| Parent {
        child: cx.new(|_| Leaf("child")),
    });
    let names_after_replacing_the_child = |cx: &mut VisualTestContext| {
        for _ in 0..8 {
            draw(cx, |_, cx| {
                parent.update(cx, |parent, cx| {
                    parent.child = cx.new(|_| Leaf("child"));
                    cx.notify();
                })
            });
        }
        cx.update(|window, _| window.a11y.view_type_names.len())
    };
    assert_eq!(
        names_after_replacing_the_child(&mut cx),
        0,
        "no tree needs the names"
    );
    for _ in 0..2 {
        draw(&mut cx, |window, _| window.set_a11y_inspected(true));
        assert_eq!(
            names_after_replacing_the_child(&mut cx),
            2,
            "the parent and its child"
        );
        cx.update(|window, _| {
            let update = window.last_a11y_update().expect("the tree was built");
            let (button, _) = update
                .tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button)
                .expect("the child has a node");
            let view = update.node_info(*button).and_then(|info| info.view);
            assert!(view.is_some_and(|view| view.ends_with("Leaf")), "{view:?}");
        });

        draw(&mut cx, |window, _| window.set_a11y_inspected(false));
        assert_eq!(
            names_after_replacing_the_child(&mut cx),
            2,
            "nothing is added without a tree"
        );
    }
}

/// Text that wraps in a window that may be mirrored.
struct Label;

impl Render for Label {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .w(px(60.))
                .h(px(100.))
                .overflow_hidden()
                .child("aa bbbb cc"),
        )
    }
}

fn painted_texts(cx: &mut VisualTestContext) -> Vec<crate::PaintedText> {
    cx.update(|window, _| window.rendered_texts().to_vec())
}

#[crate::test]
fn painted_text_is_recorded_only_for_inspection(cx: &mut TestAppContext) {
    let (_, mut cx) = cx.add_window_view(|_, _| Label);
    draw(&mut cx, |window, _| window.refresh());
    assert!(painted_texts(&mut cx).is_empty());

    draw(&mut cx, |window, _| window.set_a11y_inspected(true));
    let texts = painted_texts(&mut cx);
    let [text] = texts.as_slice() else {
        panic!("one text was painted, not {texts:?}");
    };
    assert_eq!(text.text, "aa bbbb cc");
    assert!(text.rows.len() > 1, "{text:?}");
    for rows in text.rows.windows(2) {
        assert_eq!(rows[1].top(), rows[0].bottom());
    }
    assert!(
        text.rows
            .iter()
            .all(|row| row.left() == px(0.) && row.size.width <= px(60.))
    );
    assert_eq!(
        text.clip,
        Bounds::new(point(px(0.), px(0.)), size(px(60.), px(100.)))
    );

    draw(&mut cx, |window, _| window.set_a11y_inspected(false));
    assert!(painted_texts(&mut cx).is_empty());
}

/// A line with its string and a bare layout, which has none.
struct Lines {
    bare_first: bool,
}

impl Render for Lines {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let bare_first = self.bare_first;
        crate::canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                let style = window.text_style();
                let text_system = window.text_system().clone();
                let label =
                    text_system.shape_line("Label".into(), px(10.), &[style.to_run(5)], None);
                let bare = text_system.layout_line("Layout", px(30.), &[style.to_run(6)], None);
                for is_bare in [bare_first, !bare_first] {
                    if is_bare {
                        let origin = point(px(50.), px(60.));
                        bare.paint(origin, px(40.), TextAlign::Left, None, &[], window, cx)
                    } else {
                        let origin = point(px(5.), px(6.));
                        label.paint(origin, px(20.), TextAlign::Left, None, window, cx)
                    }
                    .expect("the line can be painted");
                }
            },
        )
        .size_full()
    }
}

#[crate::test]
fn a_layout_without_its_string_changes_no_other_text(cx: &mut TestAppContext) {
    for bare_first in [true, false] {
        let (_, mut cx) = cx.add_window_view(|_, _| Lines { bare_first });
        draw(&mut cx, |window, _| window.set_a11y_inspected(true));
        let texts = painted_texts(&mut cx);
        let [label] = texts.as_slice() else {
            panic!("one text has a string, not {texts:?}");
        };
        assert_eq!((label.text.as_ref(), label.font_size), ("Label", px(10.)));
        let [row] = label.rows.as_slice() else {
            panic!("the label has one row, bare first: {bare_first}, {label:?}");
        };
        assert_eq!(row.origin, point(px(5.), px(6.)));
        assert_eq!(row.size.height, px(20.));
    }
}

#[crate::test]
fn painted_text_is_where_a_mirrored_window_paints_it(cx: &mut TestAppContext) {
    let (_, mut cx) = cx.add_window_view(|_, _| Label);
    draw(&mut cx, |window, _| window.set_a11y_inspected(true));
    let plain = painted_texts(&mut cx).remove(0);
    draw(&mut cx, |window, _| window.set_layout_mirrored(true));
    let mirrored = painted_texts(&mut cx).remove(0);

    let width = cx.update(|window, _| window.viewport_size().width);
    let reflect = |bounds: Bounds<Pixels>| {
        Bounds::new(point(width - bounds.right(), bounds.top()), bounds.size)
    };
    assert_eq!(mirrored.clip, reflect(plain.clip));
    assert_eq!(mirrored.rows.len(), plain.rows.len());
    for (mirrored, plain) in mirrored.rows.iter().zip(&plain.rows) {
        let expected = reflect(*plain);
        assert_eq!(mirrored.size, expected.size);
        assert_eq!(mirrored.top(), expected.top());
        // A mirrored window moves each row to a whole device pixel.
        assert!(
            (mirrored.left() - expected.left()).abs() <= px(0.5),
            "{mirrored:?}, not {expected:?}"
        );
    }
}

#[crate::test]
fn an_accessibility_action_reaches_its_node(cx: &mut TestAppContext) {
    struct Counter(usize);
    impl Render for Counter {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("count")
                .role(Role::Button)
                .aria_label("Count")
                .size(px(30.))
                .on_click(cx.listener(|this, _, _, _| this.0 += 1))
        }
    }

    let (counter, mut cx) = cx.add_window_view(|_, _| Counter(0));
    draw(&mut cx, |window, _| window.set_a11y_inspected(true));
    let node = cx.update(|window, _| {
        let update = window.last_a11y_update().expect("the tree was built");
        let button = update
            .tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button);
        button.expect("the tree has the button").0
    });
    for (target_node, count) in [(node, 1), (accesskit::NodeId(node.0 ^ 1), 1), (node, 2)] {
        draw(&mut cx, |window, cx| {
            window.perform_a11y_action(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node,
                    data: None,
                },
                cx,
            );
        });
        assert_eq!(cx.read_entity(&counter, |counter, _| counter.0), count);
    }
}

#[crate::test]
fn each_frame_has_its_own_id(cx: &mut TestAppContext) {
    let (_, mut cx) = open(cx);
    let first = cx.update(|window, _| window.rendered_frame_id());
    draw(&mut cx, |_, _| {});
    assert_eq!(cx.update(|window, _| window.rendered_frame_id()), first);
    draw(&mut cx, |window, _| window.refresh());
    assert!(cx.update(|window, _| window.rendered_frame_id()) > first);
}

#[crate::test]
fn primitives_without_a_finite_place_are_recorded(cx: &mut TestAppContext) {
    let (_, mut cx) = open(cx);
    let paint = |cx: &mut VisualTestContext, x: f32| {
        cx.draw(
            point(px(0.), px(0.)),
            size(px(50.), px(50.)),
            move |_, _| {
                crate::canvas(
                    |_, _, _| (),
                    move |_, (), window, _| {
                        let bounds = Bounds::new(point(px(x), px(0.)), size(px(5.), px(5.)));
                        window.paint_quad(crate::fill(bounds, red()));
                        assert_eq!(
                            window.next_frame.scene.non_finite_bounds().len(),
                            usize::from(!x.is_finite())
                        );
                    },
                )
            },
        );
    };
    paint(&mut cx, 1.);
    paint(&mut cx, f32::NAN);
}
