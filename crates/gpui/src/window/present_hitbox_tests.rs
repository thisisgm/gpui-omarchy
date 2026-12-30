use crate::{
    AnyWindowHandle, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Pixels,
    Point, Render, Styled, TestAppContext, Window, div, point, px, size,
};

struct Surface {
    left: f32,
    empty: bool,
}

impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().size_full();
        if !self.empty {
            root = root.child(div().absolute().left(px(self.left)).size(px(40.)).occlude());
        }
        root
    }
}

fn draw_and_present(cx: &mut TestAppContext, handle: AnyWindowHandle, at: Point<Pixels>) {
    cx.update_window(handle, |_, window, cx| {
        window.pointer.move_to(at);
        window.draw(cx);
        window.present(cx);
    })
    .unwrap();
}

#[gpui::test]
fn failed_present_freezes_hitboxes_until_success(cx: &mut TestAppContext) {
    let handle = cx.open_window(size(px(200.), px(80.)), |_, _| Surface {
        left: 0.,
        empty: false,
    });
    let at_left = point(px(10.), px(10.));
    let at_right = point(px(110.), px(10.));
    draw_and_present(cx, handle.into(), at_left);
    let original = cx
        .update_window(handle.into(), |_, window, _| window.mouse_hit_test.ids[0])
        .unwrap();

    cx.platform()
        .expect_window(handle.into())
        .skip_next_present();
    handle.update(cx, |view, _, _| view.empty = true).unwrap();
    draw_and_present(cx, handle.into(), at_left);
    cx.update_window(handle.into(), |_, window, _| {
        assert!(window.rendered_frame.pointer.hitboxes.is_empty());
        assert_eq!(window.mouse_hit_test.ids.as_slice(), &[original]);
    })
    .unwrap();

    cx.platform()
        .expect_window(handle.into())
        .skip_next_present();
    handle
        .update(cx, |view, _, _| {
            view.empty = false;
            view.left = 100.;
        })
        .unwrap();
    draw_and_present(cx, handle.into(), at_right);
    cx.update_window(handle.into(), |_, window, cx| {
        assert!(window.mouse_hit_test.ids.is_empty());
        assert!(window.needs_present.get() == super::PendingPresentation::Deferred);
        let pending_draw = window.rendered_frame.frame_id;
        let frozen = window.pointer_frame().hit_test(at_left);
        assert_eq!(frozen.ids[0], original);
        window.present(cx);
        assert!(!window.needs_present.get().is_pending());
        assert_eq!(window.rendered_frame.frame_id, pending_draw);
        assert_eq!(window.mouse_hit_test.ids.len(), 1);
        assert_ne!(window.mouse_hit_test.ids[0], original);
        let updated = window.pointer_frame().hit_test(at_left);
        assert!(updated.ids.is_empty());
    })
    .unwrap();
}

struct PresentedInput {
    focus: crate::FocusHandle,
    scale: f32,
    mirrored: bool,
}

impl crate::EntityInputHandler for PresentedInput {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<crate::UTF16Selection> {
        Some(crate::UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        bounds: crate::Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<crate::Bounds<Pixels>> {
        Some(crate::Bounds::new(bounds.origin, size(px(2.), px(20.))))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for PresentedInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_layout_mirrored(self.mirrored);
        let entity = cx.entity();
        let focus = self.focus.clone();
        let field = div()
            .absolute()
            .left(px(100.))
            .top(px(100.))
            .w(px(60.))
            .h(px(20.))
            .track_focus(&self.focus)
            .child(
                crate::canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus,
                            crate::ElementInputHandler::new(bounds, entity),
                            cx,
                        );
                    },
                )
                .size_full(),
            );
        let transform = crate::PresentTransform {
            scale: self.scale,
            origin: Point::default(),
        };
        div()
            .size_full()
            .child(crate::present_transform(transform, field))
    }
}

#[gpui::test]
fn presented_ime_reports_painted_caret(cx: &mut TestAppContext) {
    let caret = |cx: &mut TestAppContext, mirrored, scale| {
        let handle = cx.open_window(size(px(240.), px(200.)), |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            PresentedInput {
                focus,
                scale,
                mirrored,
            }
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx);
            let mut input = window.platform_window.take_input_handler().unwrap();
            let caret = input.selected_bounds(window, cx).unwrap();
            window.platform_window.set_input_handler(input);
            window.remove_window();
            caret
        })
        .unwrap()
    };

    for mirrored in [false, true] {
        let control = caret(cx, mirrored, 1.);
        let scaled = caret(cx, mirrored, 0.5);
        assert_eq!(
            scaled.origin,
            control.origin * 0.5,
            "IME caret origin, mirrored={mirrored}"
        );
        assert_eq!(scaled.size, size(px(1.), px(10.)), "IME caret extent");
    }
}
