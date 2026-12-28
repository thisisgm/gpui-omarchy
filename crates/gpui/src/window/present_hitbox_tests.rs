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
        window.mouse_position = at;
        window.draw(cx).clear(cx);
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

    cx.skip_next_present(handle.into());
    handle.update(cx, |view, _, _| view.empty = true).unwrap();
    draw_and_present(cx, handle.into(), at_left);
    cx.update_window(handle.into(), |_, window, _| {
        assert!(window.rendered_frame.hitboxes.is_empty());
        assert_eq!(window.mouse_hit_test.ids.as_slice(), &[original]);
    })
    .unwrap();

    cx.skip_next_present(handle.into());
    handle
        .update(cx, |view, _, _| {
            view.empty = false;
            view.left = 100.;
        })
        .unwrap();
    draw_and_present(cx, handle.into(), at_right);
    cx.update_window(handle.into(), |_, window, cx| {
        assert!(window.mouse_hit_test.ids.is_empty());
        let frozen = window
            .presented_hitboxes
            .hit_test(&window.rendered_frame, at_left);
        assert_eq!(frozen.ids[0], original);
        window.present(cx);
        assert_eq!(window.mouse_hit_test.ids.len(), 1);
        assert_ne!(window.mouse_hit_test.ids[0], original);
        let updated = window
            .presented_hitboxes
            .hit_test(&window.rendered_frame, at_left);
        assert!(updated.ids.is_empty());
    })
    .unwrap();
}
