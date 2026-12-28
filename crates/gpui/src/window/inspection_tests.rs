use crate::{
    App, AppContext as _, Bounds, Context, Entity, FrameCacheStats, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Role, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, red,
    size,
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

fn open(cx: &mut TestAppContext) -> (Entity<Root>, &mut VisualTestContext) {
    cx.add_window_view(|_, cx| Root {
        leaves: ["first", "second"].map(|name| cx.new(|_| Leaf(name))),
    })
}

fn stats(cx: &mut VisualTestContext) -> FrameCacheStats {
    cx.update(|window, _| window.frame_cache_stats())
}

fn draw(cx: &mut VisualTestContext, change: impl FnOnce(&mut Window, &mut App)) {
    cx.update(change);
    cx.run_until_parked();
}

#[crate::test]
fn each_frame_counts_the_cached_views_it_reused(cx: &mut TestAppContext) {
    let (root, cx) = open(cx);
    draw(cx, |window, _| window.refresh());
    assert_eq!(stats(cx), FrameCacheStats { hits: 0, misses: 2 });

    let first = cx.read_entity(&root, |root, _| root.leaves[0].clone());
    draw(cx, |_, cx| first.update(cx, |_, cx| cx.notify()));
    assert_eq!(stats(cx), FrameCacheStats { hits: 1, misses: 1 });

    draw(cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    assert_eq!(stats(cx), FrameCacheStats { hits: 2, misses: 0 });

    draw(cx, |window, _| window.set_a11y_inspected(true));
    draw(cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    assert_eq!(
        stats(cx),
        FrameCacheStats { hits: 0, misses: 2 },
        "an accessibility tree needs every view"
    );
}

#[crate::test]
fn a_rolled_back_prepaint_counts_no_views(cx: &mut TestAppContext) {
    let (root, cx) = open(cx);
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
    let (root, cx) = open(cx);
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
        draw(cx, |_, cx| root.update(cx, |_, cx| cx.notify()));
    }
}

#[crate::test]
fn the_accessibility_tree_is_built_for_inspection_only_on_request(cx: &mut TestAppContext) {
    let (_, cx) = open(cx);
    let window = cx.update(|window, _| window.window_handle());
    draw(cx, |window, _| {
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
    assert_eq!(cx.test_window(window).a11y_tree_updates(), 0);

    cx.update(|window, _| window.a11y.set_active_for_test(true));
    draw(cx, |window, _| window.refresh());
    assert_eq!(
        cx.test_window(window).a11y_tree_updates(),
        1,
        "the platform asked for the tree"
    );

    cx.update(|window, _| window.a11y.set_active_for_test(false));
    draw(cx, |window, _| window.set_a11y_inspected(false));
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
    let (parent, cx) = cx.add_window_view(|_, cx| Parent {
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
        names_after_replacing_the_child(cx),
        0,
        "no tree needs the names"
    );
    for _ in 0..2 {
        draw(cx, |window, _| window.set_a11y_inspected(true));
        assert_eq!(
            names_after_replacing_the_child(cx),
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

        draw(cx, |window, _| window.set_a11y_inspected(false));
        assert_eq!(
            names_after_replacing_the_child(cx),
            2,
            "nothing is added without a tree"
        );
    }
}
