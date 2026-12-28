use crate::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, PresentTransform, Window,
};

/// Scale a subtree for presentation without changing its layout size or position.
pub fn present_transform(transform: PresentTransform, child: impl IntoElement) -> AnyElement {
    let child = child.into_any_element();
    if transform.scale == 1. {
        child
    } else {
        PresentElement { transform, child }.into_any()
    }
}

struct PresentElement {
    transform: PresentTransform,
    child: AnyElement,
}

impl Element for PresentElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn is_translation_safe(&self) -> bool {
        true
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_present_transform(self.transform, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_present_transform(self.transform, |window| self.child.paint(window, cx));
    }
}
