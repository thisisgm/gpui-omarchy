use refineable::Refineable;
use smallvec::SmallVec;

use crate::{
    AnyElement, App, Bounds, Element, ElementId, FocusHandle, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, ParentElement, Pixels, Style, StyleRefinement, Styled, Visibility,
    Window, key_dispatch::DispatchNodeId,
};

/// Creates an interaction host. Mount overlays in stack order and remove them
/// by omitting them on the next render.
///
/// Isolation applies to descendants of this host. Put the pane's focusable
/// root inside the scope so its focus and input are suspended with the pane.
pub fn modal_scope(id: impl Into<ElementId>) -> ModalScope {
    ModalScope {
        id: id.into(),
        style: StyleRefinement::default(),
        children: SmallVec::new(),
        overlays: SmallVec::new(),
    }
}

/// A layout container whose top overlay owns interaction within the container.
/// Layout and clipping use the container style.
/// Give overlays that overlap ordinary content absolute positioning.
pub struct ModalScope {
    id: ElementId,
    style: StyleRefinement,
    children: SmallVec<[AnyElement; 2]>,
    overlays: SmallVec<[Overlay; 1]>,
}

struct Overlay {
    id: ElementId,
    initial_focus: FocusHandle,
    element: AnyElement,
}

impl ModalScope {
    /// Mounts one overlay. Its ID must be unique within the host. The initial
    /// focus handle should be tracked by an element inside this overlay.
    pub fn overlay(
        mut self,
        id: impl Into<ElementId>,
        initial_focus: &FocusHandle,
        element: impl IntoElement,
    ) -> Self {
        let id = id.into();
        assert!(
            self.overlays.iter().all(|overlay| overlay.id != id),
            "duplicate modal overlay ID"
        );
        self.overlays.push(Overlay {
            id,
            initial_focus: initial_focus.clone(),
            element: element.into_any_element(),
        });
        self
    }
}

impl ParentElement for ModalScope {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Styled for ModalScope {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

/// Dispatch nodes retained from the host's prepaint pass.
#[doc(hidden)]
pub struct ModalPrepaintState(SmallVec<[DispatchNodeId; 4]>);

impl Element for ModalScope {
    type RequestLayoutState = Style;
    type PrepaintState = ModalPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn is_translation_safe(&self) -> bool {
        self.overlays.is_empty()
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout = window.with_text_style(style.text_style().cloned(), |window| {
            let mut children = SmallVec::<[LayoutId; 4]>::new();
            for child in &mut self.children {
                children.push(child.request_layout(window, cx));
            }
            for overlay in &mut self.overlays {
                window.element_id_stack.push(overlay.id.clone());
                children.push(overlay.element.request_layout(window, cx));
                window.element_id_stack.pop();
            }
            window.request_layout(style.clone(), children, cx)
        });
        (layout, style)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let mask = style.overflow_mask(bounds, window.rem_size());
        window.with_text_style(style.text_style().cloned(), |window| {
            window.with_content_mask(mask, |window| self.prepaint_children(id, window, cx))
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut Self::RequestLayoutState,
        nodes: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if style.visibility == Visibility::Hidden {
            return;
        }

        let mask = style.overflow_mask(bounds, window.rem_size());
        window.with_element_opacity(style.opacity, |window| {
            style.paint(bounds, window, cx, |window, cx| {
                window.with_text_style(style.text_style().cloned(), |window| {
                    window.with_content_mask(mask, |window| {
                        self.paint_children(nodes, window, cx);
                    });
                });
            });
        });
    }
}

impl ModalScope {
    fn prepaint_children(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> ModalPrepaintState {
        let mut nodes = SmallVec::new();
        // Idle hosts keep ancestry so opening a modal can restore an unmounted opener.
        let host = window.register_modal_host(id.expect("modal host has an ID").clone());
        if self.overlays.is_empty() {
            for child in &mut self.children {
                child.prepaint(window, cx);
            }
            return ModalPrepaintState(nodes);
        }

        let content = window.push_modal_branch(true, false);
        window.with_modal_a11y(|window| {
            for child in &mut self.children {
                child.prepaint(window, cx);
            }
        });
        window.next_frame.dispatch_tree.pop_node();
        nodes.push(content);

        let top = self.overlays.len() - 1;
        for (index, overlay) in self.overlays.iter_mut().enumerate() {
            let node = window.push_modal_branch(index != top, true);
            window.register_modal_layer(host, overlay.id.clone(), node, overlay.initial_focus.id);
            window.element_id_stack.push(overlay.id.clone());
            window.with_modal_a11y(|window| overlay.element.prepaint(window, cx));
            window.element_id_stack.pop();
            window.next_frame.dispatch_tree.pop_node();
            nodes.push(node);
        }
        ModalPrepaintState(nodes)
    }

    fn paint_children(&mut self, nodes: &ModalPrepaintState, window: &mut Window, cx: &mut App) {
        let Some((&content, overlays)) = nodes.0.split_first() else {
            for child in &mut self.children {
                child.paint(window, cx);
            }
            return;
        };

        window.next_frame.dispatch_tree.set_active_node(content);
        window.with_modal_a11y(|window| {
            for child in &mut self.children {
                child.paint(window, cx);
            }
        });
        for (overlay, node) in self.overlays.iter_mut().zip(overlays) {
            window.next_frame.dispatch_tree.set_active_node(*node);
            window.element_id_stack.push(overlay.id.clone());
            window.with_modal_a11y(|window| overlay.element.paint(window, cx));
            window.element_id_stack.pop();
        }
    }
}
