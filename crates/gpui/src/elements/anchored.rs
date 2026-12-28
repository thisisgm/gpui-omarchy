use std::cmp::Ordering;

use smallvec::SmallVec;

use crate::{
    Along, Anchor, AnyElement, App, Axis, Bounds, ContentMask, Display, Edges, Element,
    GlobalElementId, InspectorElementId, LayoutId, ParentElement, Pixels, Point, Position, Size,
    Style, Window, point, px,
};

/// The state that the anchored element element uses to track its children.
pub struct AnchoredState {
    layout_id: LayoutId,
    child_layout_ids: SmallVec<[LayoutId; 4]>,
}

/// An anchored element that can be used to display UI that
/// will avoid overflowing the window bounds.
pub struct Anchored {
    children: SmallVec<[AnyElement; 2]>,
    anchor: Anchor,
    fit_mode: AnchoredFitMode,
    placement: Placement,
    position_mode: AnchoredPositionMode,
    offset: Option<Point<Pixels>>,
}

#[derive(Clone, Copy)]
enum Placement {
    InPlace,
    At(Point<Pixels>),
    Attached {
        target: Bounds<Pixels>,
        corner: Anchor,
    },
}

/// anchored gives you an element that will avoid overflowing the window bounds.
/// Its children should have no margin to avoid measurement issues.
pub fn anchored() -> Anchored {
    Anchored {
        children: SmallVec::new(),
        anchor: Anchor::TopLeft,
        fit_mode: AnchoredFitMode::SwitchAnchor,
        placement: Placement::InPlace,
        position_mode: AnchoredPositionMode::Window,
        offset: None,
    }
}

impl Anchored {
    /// Sets which corner of the anchored element should be anchored to the current position.
    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    /// Sets the position in window coordinates
    /// (otherwise the location the anchored element is rendered is used)
    pub fn position(mut self, anchor: Point<Pixels>) -> Self {
        self.placement = Placement::At(anchor);
        self
    }

    /// Places the element next to `target`, with the element's [`Anchored::anchor`] corner
    /// on `corner` of `target`. For example, a submenu puts its top-left corner on its row's
    /// top-right corner. Use this instead of [`Anchored::position`].
    ///
    /// If the element doesn't fit in the window, it moves to the other side of `target`, as
    /// long as that side fits better. A submenu moves from the right of its row to the left,
    /// and a dropdown moves from below its button to above. The offset flips with it.
    /// [`AnchoredFitMode::SwitchAnchor`] has no effect here.
    pub fn attach(mut self, target: Bounds<Pixels>, corner: Anchor) -> Self {
        self.placement = Placement::Attached { target, corner };
        self
    }

    /// Offset the final position by this amount.
    /// Useful when you want to anchor to an element but offset from it, such as in PopoverMenu.
    pub fn offset(mut self, offset: Point<Pixels>) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Sets the position mode for this anchored element. Local will have this
    /// interpret its [`Anchored::position`] or [`Anchored::attach`] target as
    /// relative to the parent element. While Window will have it interpret the
    /// position as relative to the window.
    pub fn position_mode(mut self, mode: AnchoredPositionMode) -> Self {
        self.position_mode = mode;
        self
    }

    /// Snap to window edge instead of switching anchor corner when an overflow would occur.
    pub fn snap_to_window(mut self) -> Self {
        self.fit_mode = AnchoredFitMode::SnapToWindow;
        self
    }

    /// Shrinks the overlay to the room on the preferred side, switching to the
    /// opposite side if the overlay overflows and that side has more room.
    ///
    /// Margins and anchors are logical, so the whole placement mirrors in RTL.
    /// Use a scrollable immediate child to keep oversized contents reachable.
    pub fn fit_to_window(mut self, margin: impl Into<Edges<Pixels>>) -> Self {
        self.fit_mode = AnchoredFitMode::Constrain(margin.into());
        self
    }

    /// Snap to window edge and leave some margins.
    pub fn snap_to_window_with_margin(mut self, edges: impl Into<Edges<Pixels>>) -> Self {
        self.fit_mode = AnchoredFitMode::SnapToWindowWithMargin(edges.into());
        self
    }
}

impl Anchored {
    fn prepaint_constrained(
        &mut self,
        bounds: Bounds<Pixels>,
        natural: Bounds<Pixels>,
        layout: &AnchoredState,
        margin: Edges<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> ContentMask<Pixels> {
        let inset = window.client_inset.unwrap_or_default();
        let start = point(margin.left + inset, margin.top + inset);
        let viewport = window.viewport_size();
        let end = point(
            (viewport.width - margin.right - inset).max(start.x),
            (viewport.height - margin.bottom - inset).max(start.y),
        );
        let mut anchor = self.anchor;
        let mut offset = self.offset.unwrap_or_default();
        let empty = Size::default();
        let (target, mut corner, attached) = match self.placement {
            Placement::InPlace => (Bounds::new(Point::default(), empty), anchor, false),
            Placement::At(position) => (Bounds::new(position, empty), anchor, false),
            Placement::Attached { target, corner } => (target, corner, true),
        };
        let origin = if matches!(self.placement, Placement::InPlace)
            || self.position_mode == AnchoredPositionMode::Local
        {
            bounds.origin
        } else {
            Point::default()
        };
        let mut maximum = Size::from(end - start);
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let side = side_along(anchor, axis);
            if side == Ordering::Equal || (attached && side_along(corner, axis) != side.reverse()) {
                continue;
            }
            let low = start.along(axis);
            let high = end.along(axis);
            let edge = |corner: Anchor, offset: Point<Pixels>| {
                (origin + target.corner(corner) + offset)
                    .along(axis)
                    .clamp(low, high)
            };
            let boundary = edge(corner, offset);
            let positive = side == Ordering::Less;
            let preferred = if positive {
                high - boundary
            } else {
                boundary - low
            };
            let flipped_corner = corner.other_side_along(axis);
            let flipped_offset = offset.apply_along(axis, |value| -value);
            let opposite_edge = edge(flipped_corner, flipped_offset);
            let opposite = if positive {
                opposite_edge - low
            } else {
                high - opposite_edge
            };
            let available = if natural.size.along(axis) > preferred && opposite > preferred {
                corner = flipped_corner;
                offset = flipped_offset;
                anchor = anchor.other_side_along(axis);
                opposite
            } else {
                preferred
            };
            maximum = maximum.apply_along(axis, |_| available);
        }

        let mut measured = natural;
        if natural.size.width > maximum.width || natural.size.height > maximum.height {
            window.constrain_anchored_layout(
                layout.layout_id,
                &layout.child_layout_ids,
                maximum,
                cx,
            );
            measured = children_bounds(&layout.child_layout_ids, window);
        }
        let size = measured.size.min(&maximum);
        let anchor_position = origin + target.corner(corner) + offset;
        let desired = Bounds::from_anchor_and_size(anchor, anchor_position, size);
        let latest_origin = (end - Point::from(size)).max(&start);
        let position = point(
            desired.origin.x.clamp(start.x, latest_origin.x),
            desired.origin.y.clamp(start.y, latest_origin.y),
        );
        let mask = ContentMask {
            bounds: Bounds::from_corners(start, end),
        };
        window.with_content_mask(Some(mask), |window| {
            window.with_element_offset(position - measured.origin, |window| {
                for child in &mut self.children {
                    child.prepaint(window, cx);
                }
            });
        });
        mask
    }
}

fn children_bounds(ids: &[LayoutId], window: &mut Window) -> Bounds<Pixels> {
    ids.iter()
        .map(|id| window.layout_bounds(*id))
        .reduce(|acc, bounds| acc.union(&bounds))
        .expect("anchored overlay has children")
}

impl ParentElement for Anchored {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl Element for Anchored {
    type RequestLayoutState = AnchoredState;
    type PrepaintState = Option<ContentMask<Pixels>>;

    fn id(&self) -> Option<crate::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (crate::LayoutId, Self::RequestLayoutState) {
        let child_layout_ids = self
            .children
            .iter_mut()
            .map(|child| child.request_layout(window, cx))
            .collect::<SmallVec<_>>();

        let anchored_style = Style {
            position: Position::Absolute,
            display: Display::Flex,
            ..Style::default()
        };

        let layout_id = window.request_layout(anchored_style, child_layout_ids.iter().copied(), cx);

        (
            layout_id,
            AnchoredState {
                layout_id,
                child_layout_ids,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if request_layout.child_layout_ids.is_empty() {
            return None;
        }

        let children_bounds = children_bounds(&request_layout.child_layout_ids, window);
        if let AnchoredFitMode::Constrain(margin) = self.fit_mode {
            return Some(self.prepaint_constrained(
                bounds,
                children_bounds,
                request_layout,
                margin,
                window,
                cx,
            ));
        }

        let anchor_position = match self.placement {
            Placement::InPlace => None,
            Placement::At(position) => Some(position),
            Placement::Attached { target, corner } => Some(target.corner(corner)),
        };
        let (origin, mut desired) = self.position_mode.get_position_and_bounds(
            anchor_position,
            self.anchor,
            children_bounds.size,
            bounds,
            self.offset,
        );

        let limits = Bounds {
            origin: Point::default(),
            size: window.viewport_size(),
        };

        if let Placement::Attached { target, mut corner } = self.placement {
            // Compare against the window edges, not the snap margin, so an element that
            // already fits doesn't move. The client inset doesn't count as room either,
            // since on Linux it's the window's transparent shadow.
            let visible = limits.inset(window.client_inset.unwrap_or(px(0.)));
            let overflow_along = |bounds: Bounds<Pixels>, axis: Axis| match axis {
                Axis::Horizontal => {
                    (visible.left() - bounds.left()).max(px(0.))
                        + (bounds.right() - visible.right()).max(px(0.))
                }
                Axis::Vertical => {
                    (visible.top() - bounds.top()).max(px(0.))
                        + (bounds.bottom() - visible.bottom()).max(px(0.))
                }
            };
            let mut anchor = self.anchor;
            let mut offset = self.offset.unwrap_or_default();
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let corner_side = side_along(corner, axis);
                let is_outside_target = corner_side != Ordering::Equal
                    && side_along(anchor, axis) == corner_side.reverse();
                let overflow = overflow_along(desired, axis);
                if !is_outside_target || overflow == px(0.) {
                    continue;
                }

                let flipped_corner = corner.other_side_along(axis);
                let flipped_anchor = anchor.other_side_along(axis);
                let flipped_offset = match axis {
                    Axis::Horizontal => point(-offset.x, offset.y),
                    Axis::Vertical => point(offset.x, -offset.y),
                };
                let (_, flipped) = self.position_mode.get_position_and_bounds(
                    Some(target.corner(flipped_corner)),
                    flipped_anchor,
                    children_bounds.size,
                    bounds,
                    Some(flipped_offset),
                );
                if overflow_along(flipped, axis) < overflow {
                    corner = flipped_corner;
                    anchor = flipped_anchor;
                    offset = flipped_offset;
                    desired = flipped;
                }
            }
        } else if self.fit_mode == AnchoredFitMode::SwitchAnchor {
            let mut anchor = self.anchor;

            if desired.left() < limits.left() || desired.right() > limits.right() {
                let switched = Bounds::from_anchor_and_size(
                    anchor.other_side_along(Axis::Horizontal),
                    origin,
                    children_bounds.size,
                );
                if !(switched.left() < limits.left() || switched.right() > limits.right()) {
                    anchor = anchor.other_side_along(Axis::Horizontal);
                    desired = switched
                }
            }

            if desired.top() < limits.top() || desired.bottom() > limits.bottom() {
                let switched = Bounds::from_anchor_and_size(
                    anchor.other_side_along(Axis::Vertical),
                    origin,
                    children_bounds.size,
                );
                if !(switched.top() < limits.top() || switched.bottom() > limits.bottom()) {
                    desired = switched;
                }
            }
        }

        let client_inset = window.client_inset.unwrap_or(px(0.));
        let edges = match self.fit_mode {
            AnchoredFitMode::SnapToWindowWithMargin(edges) => edges,
            _ => Edges::default(),
        }
        .map(|edge| *edge + client_inset);

        // Snap the horizontal edges of the anchored element to the horizontal edges of the window if
        // its horizontal bounds overflow, aligning to the left if it is wider than the limits.
        if desired.right() > limits.right() {
            desired.origin.x -= desired.right() - limits.right() + edges.right;
        }
        if desired.left() < limits.left() {
            desired.origin.x = limits.origin.x + edges.left;
        }

        // Snap the vertical edges of the anchored element to the vertical edges of the window if
        // its vertical bounds overflow, aligning to the top if it is taller than the limits.
        if desired.bottom() > limits.bottom() {
            desired.origin.y -= desired.bottom() - limits.bottom() + edges.bottom;
        }
        if desired.top() < limits.top() {
            desired.origin.y = limits.origin.y + edges.top;
        }

        let offset = desired.origin - bounds.origin;
        let offset = point(offset.x.round(), offset.y.round());

        window.with_element_offset(offset, |window| {
            for child in &mut self.children {
                child.prepaint(window, cx);
            }
        });
        None
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: crate::Bounds<crate::Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(*prepaint, |window| {
            for child in &mut self.children {
                child.paint(window, cx);
            }
        });
    }
}

/// Which side of a box `anchor` is on along `axis`. `Less` is left or top, `Equal` is the
/// center, and `Greater` is right or bottom.
fn side_along(anchor: Anchor, axis: Axis) -> Ordering {
    match axis {
        Axis::Horizontal => match anchor {
            Anchor::TopLeft | Anchor::BottomLeft | Anchor::LeftCenter => Ordering::Less,
            Anchor::TopCenter | Anchor::BottomCenter => Ordering::Equal,
            Anchor::TopRight | Anchor::BottomRight | Anchor::RightCenter => Ordering::Greater,
        },
        Axis::Vertical => match anchor {
            Anchor::TopLeft | Anchor::TopRight | Anchor::TopCenter => Ordering::Less,
            Anchor::LeftCenter | Anchor::RightCenter => Ordering::Equal,
            Anchor::BottomLeft | Anchor::BottomRight | Anchor::BottomCenter => Ordering::Greater,
        },
    }
}

/// Which algorithm to use when fitting the anchored element to be inside the window.
#[derive(Copy, Clone, PartialEq)]
pub enum AnchoredFitMode {
    /// Snap the anchored element to the window edge.
    SnapToWindow,
    /// Snap to window edge and leave some margins.
    SnapToWindowWithMargin(Edges<Pixels>),
    /// Size to the space on the roomier side, with logical viewport margins.
    Constrain(Edges<Pixels>),
    /// Switch which corner anchor this anchored element is attached to.
    SwitchAnchor,
}

/// Which algorithm to use when positioning the anchored element.
#[derive(Copy, Clone, PartialEq)]
pub enum AnchoredPositionMode {
    /// Position the anchored element relative to the window.
    Window,
    /// Position the anchored element relative to its parent.
    Local,
}

impl AnchoredPositionMode {
    fn get_position_and_bounds(
        &self,
        anchor_position: Option<Point<Pixels>>,
        anchor: Anchor,
        size: Size<Pixels>,
        bounds: Bounds<Pixels>,
        offset: Option<Point<Pixels>>,
    ) -> (Point<Pixels>, Bounds<Pixels>) {
        let offset = offset.unwrap_or_default();

        match self {
            AnchoredPositionMode::Window => {
                let anchor_position = anchor_position.unwrap_or(bounds.origin);
                let bounds = Bounds::from_anchor_and_size(anchor, anchor_position + offset, size);
                (anchor_position, bounds)
            }
            AnchoredPositionMode::Local => {
                let anchor_position = bounds.origin + anchor_position.unwrap_or_default();
                let bounds = Bounds::from_anchor_and_size(anchor, anchor_position + offset, size);
                (anchor_position, bounds)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Anchor, AppContext, Bounds, Context, Pixels, PlatformInput, Point, TestAppContext, Window,
        deferred, div, point, prelude::*, px, size,
    };

    struct FitView {
        horizontal: bool,
        mirrored: bool,
        fit: bool,
        oversized: bool,
    }

    impl Render for FitView {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            window.set_layout_mirrored(self.mirrored);
            let overlay = if self.horizontal {
                super::anchored().attach(
                    Bounds::new(point(px(170.), px(85.)), size(px(90.), px(20.))),
                    Anchor::TopRight,
                )
            } else {
                super::anchored().attach(
                    Bounds::new(point(px(80.), px(150.)), size(px(80.), px(20.))),
                    Anchor::BottomLeft,
                )
            };
            let overlay = if self.fit {
                overlay.fit_to_window(px(10.))
            } else {
                overlay
            };
            let width = if self.oversized { px(360.) } else { px(20.) };
            let height = if self.oversized { px(300.) } else { px(20.) };
            let scrollable = div()
                .id("fitted")
                .debug_selector(|| "FITTED".into())
                .w(width)
                .h(height)
                .overflow_scroll()
                .bg(crate::rgb(0xff0000))
                .child(div().w(px(400.)).h(px(400.)).flex_none());
            div().size_full().child(deferred(overlay.child(scrollable)))
        }
    }

    #[gpui::test]
    fn anchored_fit_chooses_room_and_remeasures_once(cx: &mut TestAppContext) {
        let origin = point(px(10.), px(10.));
        let vertical = Bounds::new(origin, size(px(280.), px(140.)));
        let horizontal = Bounds::new(origin, size(px(160.), px(180.)));
        for (horizontal, mirrored, expected) in [
            (false, false, vertical),
            (true, false, horizontal),
            (true, true, horizontal),
        ] {
            let handle = cx.open_window(size(px(300.), px(200.)), |_, _| FitView {
                horizontal,
                mirrored,
                fit: true,
                oversized: true,
            });
            for _ in 0..3 {
                cx.update_window(handle.into(), |_, window, cx| {
                    window.draw(cx).clear(cx);
                    assert_eq!(window.anchored_remeasurements, 1);
                    assert_eq!(window.rendered_frame.debug_bounds["FITTED"], expected);
                    let quad = window.painted_quads().into_iter().next().unwrap();
                    let physical_x = if mirrored {
                        300. - expected.right().0
                    } else {
                        expected.left().0
                    };
                    assert_eq!(quad.bounds.origin.x.0, physical_x * window.scale_factor());
                })
                .unwrap();
            }
        }
    }

    #[gpui::test]
    fn anchored_fit_preserves_preferred_side_when_it_fits(cx: &mut TestAppContext) {
        for fit in [false, true] {
            let handle = cx.open_window(size(px(300.), px(200.)), |_, _| FitView {
                horizontal: false,
                mirrored: false,
                fit,
                oversized: false,
            });
            cx.update_window(handle.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                assert_eq!(window.anchored_remeasurements, 0);
                assert_eq!(
                    window.rendered_frame.debug_bounds["FITTED"],
                    Bounds::new(point(px(80.), px(170.)), size(px(20.), px(20.))),
                );
            })
            .unwrap();
        }
    }

    struct AnchoredTestView {
        position: Point<Pixels>,
    }

    impl Render for AnchoredTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("scroll-container")
                    .overflow_y_scroll()
                    .size_full()
                    .child(div().h(px(2000.)).w_full())
                    .child(
                        deferred(
                            super::anchored()
                                .snap_to_window()
                                .position(self.position)
                                .child(
                                    div()
                                        .id("menu")
                                        .debug_selector(|| "MENU".into())
                                        .w(px(200.))
                                        .h(px(300.)),
                                ),
                        )
                        .with_priority(1),
                    ),
            )
        }
    }

    #[gpui::test]
    fn test_anchored_position_without_scroll(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(800.), px(600.)), |_, _| AnchoredTestView {
            position: point(px(100.), px(100.)),
        });

        cx.run_until_parked();

        let menu_bounds = window
            .update(cx, |_, window, _| {
                window.rendered_frame.debug_bounds.get("MENU").copied()
            })
            .unwrap()
            .expect("MENU debug bounds not found");

        assert_eq!(menu_bounds.origin, point(px(100.), px(100.)));
        assert_eq!(menu_bounds.size, size(px(200.), px(300.)));
    }

    #[gpui::test]
    fn test_anchored_position_when_scrolled(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(800.), px(600.)), |_, _| AnchoredTestView {
            position: point(px(100.), px(100.)),
        });

        cx.run_until_parked();

        window
            .update(cx, |_, window, cx| {
                let event = gpui::ScrollEvent {
                    position: point(px(400.), px(300.)),
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-1000.))),
                    ..Default::default()
                };
                window.dispatch_event(PlatformInput::Scroll(event), cx);
            })
            .unwrap();

        cx.run_until_parked();

        let menu_bounds = window
            .update(cx, |_, window, _| {
                window.rendered_frame.debug_bounds.get("MENU").copied()
            })
            .unwrap()
            .expect("MENU debug bounds not found");

        assert_eq!(menu_bounds.origin, point(px(100.), px(100.)));
        assert_eq!(menu_bounds.size, size(px(200.), px(300.)));
    }

    #[gpui::test]
    fn test_anchored_snaps_to_window(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(800.), px(600.)), |_, _| AnchoredTestView {
            position: point(px(100.), px(500.)),
        });

        cx.run_until_parked();

        let menu_bounds = window
            .update(cx, |_, window, _| {
                window.rendered_frame.debug_bounds.get("MENU").copied()
            })
            .unwrap()
            .expect("MENU debug bounds not found");

        assert_eq!(menu_bounds.origin, point(px(100.), px(300.)));
        assert_eq!(menu_bounds.size, size(px(200.), px(300.)));
    }

    struct LocalTestView {
        parent_origin: Point<Pixels>,
    }

    impl Render for LocalTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .absolute()
                    .left(self.parent_origin.x)
                    .top(self.parent_origin.y)
                    .child(deferred(
                        super::anchored()
                            .position_mode(super::AnchoredPositionMode::Local)
                            .position(point(px(20.), px(20.)))
                            .anchor(Anchor::TopRight)
                            .child(
                                div()
                                    .debug_selector(|| "MENU".into())
                                    .w(px(200.))
                                    .h(px(100.)),
                            ),
                    )),
            )
        }
    }

    #[gpui::test]
    fn test_anchored_local_position_switches_anchor_in_place(cx: &mut TestAppContext) {
        for (parent_origin, expected_origin) in [
            (point(px(500.), px(100.)), point(px(320.), px(120.))),
            // The menu would stick out past the left edge, so it opens to the right of the
            // same point instead.
            (point(px(100.), px(100.)), point(px(120.), px(120.))),
        ] {
            let window = cx.open_window(size(px(800.), px(600.)), |_, _| LocalTestView {
                parent_origin,
            });

            cx.run_until_parked();

            let menu_bounds = window
                .update(cx, |_, window, _| {
                    window.rendered_frame.debug_bounds.get("MENU").copied()
                })
                .unwrap()
                .expect("MENU debug bounds not found");

            assert_eq!(
                menu_bounds.origin, expected_origin,
                "parent_origin: {parent_origin:?}"
            );
        }
    }

    struct AttachedTestView {
        target: Bounds<Pixels>,
        corner: Anchor,
        anchor: Anchor,
    }

    impl Render for AttachedTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                deferred(
                    super::anchored()
                        .attach(self.target, self.corner)
                        .anchor(self.anchor)
                        .offset(point(px(-2.), px(4.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div()
                                .debug_selector(|| "MENU".into())
                                .w(px(200.))
                                .h(px(300.)),
                        ),
                )
                .with_priority(1),
            )
        }
    }

    #[gpui::test]
    fn test_anchored_attach_moves_to_the_side_with_room(cx: &mut TestAppContext) {
        let trigger = |x: f32, y: f32| Bounds::new(point(px(x), px(y)), size(px(100.), px(20.)));
        // A submenu sits to the right of its trigger, with their top edges lined up.
        let submenu = (Anchor::TopRight, Anchor::TopLeft);
        // A dropdown sits below its button, with their left edges lined up.
        let dropdown = (Anchor::BottomLeft, Anchor::TopLeft);
        for (target, (corner, anchor), expected_origin) in [
            (trigger(100., 100.), submenu, point(px(198.), px(104.))),
            (trigger(550., 100.), submenu, point(px(352.), px(104.))),
            (trigger(100., 400.), dropdown, point(px(98.), px(96.))),
            // Ends 4px from the window edge. That's inside the snap margin but still fits,
            // so it stays.
            (trigger(498., 100.), submenu, point(px(596.), px(104.))),
            // Doesn't fit on either side. The left sticks out less, so it goes left and
            // slides back into the window.
            (
                Bounds::new(point(px(180.), px(100.)), size(px(500.), px(20.))),
                submenu,
                point(px(8.), px(104.)),
            ),
            // Doesn't fit on either side, but the right sticks out less, so it stays right
            // and slides back into the window.
            (
                Bounds::new(point(px(50.), px(100.)), size(px(650.), px(20.))),
                submenu,
                point(px(592.), px(104.)),
            ),
            // A dropdown that runs off the right edge slides left. It never moves beside its
            // button.
            (trigger(700., 100.), dropdown, point(px(592.), px(124.))),
            // Centered under its button, so it can move above it but never sideways.
            (
                trigger(100., 400.),
                (Anchor::BottomCenter, Anchor::TopCenter),
                point(px(48.), px(96.)),
            ),
        ] {
            let window = cx.open_window(size(px(800.), px(600.)), |_, _| AttachedTestView {
                target,
                corner,
                anchor,
            });

            cx.run_until_parked();

            let menu_bounds = window
                .update(cx, |_, window, _| {
                    window.rendered_frame.debug_bounds.get("MENU").copied()
                })
                .unwrap()
                .expect("MENU debug bounds not found");

            assert_eq!(
                menu_bounds.origin, expected_origin,
                "target: {target:?}, corner: {corner:?}, anchor: {anchor:?}"
            );
        }
    }
}
