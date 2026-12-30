use std::{
    cell::{Cell, Ref, RefCell, RefMut},
    ffi::c_void,
    ops::Range,
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use calloop::ping::Ping;
use futures::channel::oneshot::Receiver;
use gpui_util::collections::FxHashMap;

use raw_window_handle as rwh;
use wayland_backend::client::ObjectId;
use wayland_client::WEnum;
use wayland_client::{
    Proxy,
    protocol::{wl_callback, wl_output, wl_seat, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1;
use wayland_protocols::wp::viewporter::client::wp_viewport;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1;
use wayland_protocols::xdg::shell::client::xdg_popup;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols::xdg::shell::client::xdg_surface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self};
use wayland_protocols::{
    wp::fractional_scale::v1::client::wp_fractional_scale_v1,
    xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
};
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1;

use crate::linux::wayland::{
    display::WaylandDisplay,
    opaque_region,
    presentation::{FrameFeedback, FrameFeedbackData, WindowFrameCounter, frame_target},
    serial::SerialKind,
};
use crate::linux::{
    Globals, Output, PendingActivation, WaylandClientStatePtr, get_window, update_visibility,
};
use gpui::{
    AnyWindowHandle, Bounds, Capslock, Corners, Decorations, ExternalDragPayload, FileDropEvent,
    FrameRequestSource, FrameSubmission, FrameTerminal, GpuCompletion, GpuSpecs, HeadlessAtlas,
    Modifiers, Pixels, PlatformAtlas, PlatformDisplay, PlatformFrameSignal, PlatformInput,
    PlatformInputHandler, PlatformWindow, Point, PresentedFrames, PromptButton, PromptLevel,
    RequestFrameOptions, ResizeEdge, Scene, Size, Tiling, TrimLevel, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControls, WindowDecorations, WindowKind,
    WindowParams, WindowVisibility,
    layer_shell::{Anchor, LayerShellNotSupportedError},
    popup::PopupOptions,
    px, size,
};
use gpui_renderer_wgpu::{CompositorGpuHint, FenceClock, WgpuRenderer, WgpuSurfaceConfig, wgpu};

#[derive(Default)]
pub(crate) struct Callbacks {
    request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    input: Option<Box<gpui::TimestampedInputCallback>>,
    active_status_change: Option<Box<dyn FnMut(bool)>>,
    visibility_change: Option<Box<dyn FnMut(WindowVisibility)>>,
    hover_status_change: Option<Box<dyn FnMut(gpui::PointerHoverChange)>>,
    resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    moved: Option<Box<dyn FnMut()>>,
    display_changed: Option<Box<dyn FnMut()>>,
    should_close: Option<Box<dyn FnMut() -> bool>>,
    close: Option<Box<dyn FnOnce()>>,
    appearance_changed: Option<Box<dyn FnMut()>>,
    button_layout_changed: Option<Box<dyn FnMut()>>,
    frame_presented: Option<Box<dyn FnMut()>>,
    frame_terminal: Option<Rc<RefCell<Box<dyn FnMut(FrameTerminal)>>>>,
    first_draw_needed: Option<Box<dyn FnMut()>>,
}

#[derive(Default)]
struct GpuCompletionCallback {
    callback: RefCell<Option<Rc<RefCell<Box<dyn FnMut(GpuCompletion)>>>>>,
    enabled: Cell<bool>,
}

/// CLOCK_MONOTONIC now, the clock presentation feedback and GPU completion share.
fn monotonic() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime fills the struct it is given; CLOCK_MONOTONIC always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

#[derive(Debug, Clone, Copy)]
struct RawWindow {
    window: *mut c_void,
    display: *mut c_void,
}

// Safety: The raw pointers in RawWindow point to Wayland surface/display
// which are valid for the window's lifetime. These are used only for
// passing to wgpu which needs Send+Sync for surface creation.
unsafe impl Send for RawWindow {}
unsafe impl Sync for RawWindow {}

impl rwh::HasWindowHandle for RawWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let window = NonNull::new(self.window).unwrap();
        let handle = rwh::WaylandWindowHandle::new(window);
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}
impl rwh::HasDisplayHandle for RawWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let display = NonNull::new(self.display).unwrap();
        let handle = rwh::WaylandDisplayHandle::new(display);
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(handle.into()) })
    }
}

fn layer_shell_protocol_size(size: Size<Pixels>) -> Size<u32> {
    size.map(|dimension| f32::from(dimension) as u32)
}

fn layer_shell_drawable_size(size: Size<Pixels>) -> Size<Pixels> {
    size.map(|dimension| px(f32::from(dimension).max(1.0)))
}

#[derive(Debug)]
struct InProgressConfigure {
    size: Option<Size<Pixels>>,
    fullscreen: bool,
    maximized: bool,
    resizing: bool,
    visibility: WindowVisibility,
    tiling: Tiling,
}

pub struct WaylandWindowState {
    surface_state: WaylandSurfaceState,
    parent: Option<WaylandWindowStatePtr>,
    /// Child surfaces mapped to whether they block this window's input (dialogs
    /// block, popups don't). Children are closed before this window closes.
    children: FxHashMap<ObjectId, bool>,
    pub surface: wl_surface::WlSurface,
    title: String,
    app_id: Option<String>,
    appearance: WindowAppearance,
    kde_blur: Option<org_kde_kwin_blur::OrgKdeKwinBlur>,
    background_effects: Option<ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>,
    viewport: Option<wp_viewport::WpViewport>,
    outputs: FxHashMap<ObjectId, Output>,
    display: Option<(ObjectId, Output)>,
    globals: Globals,
    /// Taken when the window is dropped. Its GPU objects use the Wayland connection, so they
    /// mustn't outlive the window, which a display mode switch relies on.
    renderer: Option<WgpuRenderer>,
    renderer_setup: RendererSetup,
    /// The kind most applications open. Dialogs and floating children keep drawing before their
    /// first configure, since they often take their size from that draw.
    is_normal: bool,
    bounds: Bounds<Pixels>,
    scale: f32,
    input_handler: Option<PlatformInputHandler>,
    decorations: WindowDecorations,
    background_appearance: WindowBackgroundAppearance,
    fullscreen: bool,
    maximized: bool,
    /// `Hidden` while the `xdg_toplevel` `suspended` state (xdg-shell v6) is set.
    visibility: WindowVisibility,
    tiling: Tiling,
    window_bounds: Bounds<Pixels>,
    client: WaylandClientStatePtr,
    handle: AnyWindowHandle,
    active: bool,
    hovered: bool,
    redraw_requested: bool,
    presentation: PresentationState,
    present_failures: PresentFailures,
    last_present_failure: Option<Instant>,
    pending_frame_callback: Option<PendingFrameCallback>,
    /// The opaque region last sent for `surface`.
    opaque_region: Option<Bounds<i32>>,
    presented_frames: WindowFrameCounter,
    in_progress_configure: Option<InProgressConfigure>,
    resize_throttle: ResizeThrottle,
    /// The target time of the frame being requested, `None` between frames.
    frame_time: Option<Instant>,
    /// The latest target time, which the next one must not precede.
    last_frame_time: Option<Instant>,
    in_progress_window_controls: Option<WindowControls>,
    window_controls: WindowControls,
    client_inset: Option<Pixels>,
    client_corner_radii: Corners<Pixels>,
    accesskit_adapter: Option<accesskit_unix::Adapter>,
}

/// Creating the renderer waits for the GPU prewarm thread, so a window opens without one and
/// `finish_opening` creates it, after the application has built the root view.
#[derive(Default)]
enum RendererSetup {
    #[default]
    Done,
    Pending {
        gpu_context: gpui_renderer_wgpu::GpuContext,
        compositor_gpu: Option<CompositorGpuHint>,
    },
    /// Kept for `finish_opening` when something else asked for the renderer first.
    Failed(anyhow::Error),
}

/// A requested frame callback that has not fired.
struct PendingFrameCallback {
    callback: wl_callback::WlCallback,
    /// A commit carried it, so it fires for that commit and says nothing about a later present.
    committed: bool,
}

#[derive(Default)]
struct ResizeThrottle {
    resizing: bool,
    pending: Option<Size<Pixels>>,
    // Latest deferred configure, acked by the frame that applies its size.
    pending_serial: Option<u32>,
}

// A configure the next frame applies and acks together.
#[derive(Debug, Default, PartialEq)]
struct DeferredConfigure {
    size: Option<Size<Pixels>>,
    serial: Option<u32>,
}

#[derive(Debug, PartialEq)]
enum ConfigureResize {
    Deferred,
    Apply(Option<Size<Pixels>>),
}

impl ResizeThrottle {
    fn configure(
        &mut self,
        serial: u32,
        resizing: bool,
        size: Option<Size<Pixels>>,
    ) -> ConfigureResize {
        if resizing && self.resizing {
            self.pending = size.or(self.pending);
            // The newest serial acks every earlier configure.
            self.pending_serial = Some(serial);
            ConfigureResize::Deferred
        } else {
            self.resizing = resizing;
            // The caller acks this serial now, which covers a deferred one.
            self.pending_serial = None;
            let pending = self.pending.take();
            ConfigureResize::Apply(size.or(pending))
        }
    }

    fn begin_frame(&mut self) -> DeferredConfigure {
        self.resizing = false;
        DeferredConfigure {
            size: self.pending.take(),
            serial: self.pending_serial.take(),
        }
    }
}

pub enum WaylandSurfaceState {
    Xdg(WaylandXdgSurfaceState),
    LayerShell(WaylandLayerSurfaceState),
    Popup(WaylandPopupSurfaceState),
}

impl WaylandSurfaceState {
    fn new(
        surface: &wl_surface::WlSurface,
        globals: &Globals,
        params: &WindowParams,
        parent: Option<WaylandWindowStatePtr>,
        popup_grab: Option<(u32, wl_seat::WlSeat)>,
        target_output: Option<wl_output::WlOutput>,
    ) -> anyhow::Result<Self> {
        // For layer_shell windows, create a layer surface instead of an xdg surface
        if let WindowKind::LayerShell(options) = &params.kind {
            let Some(layer_shell) = globals.layer_shell.as_ref() else {
                return Err(LayerShellNotSupportedError.into());
            };

            let layer_surface = layer_shell.get_layer_surface(
                &surface,
                target_output.as_ref(),
                super::layer_shell::wayland_layer(options.layer),
                options.namespace.clone(),
                &globals.qh,
                surface.id(),
            );

            let requested_size = layer_shell_protocol_size(params.window_bounds.get_bounds().size);
            layer_surface.set_size(requested_size.width, requested_size.height);

            layer_surface.set_anchor(super::layer_shell::wayland_anchor(options.anchor));
            layer_surface.set_keyboard_interactivity(
                super::layer_shell::wayland_keyboard_interactivity(options.keyboard_interactivity),
            );

            if let Some(margin) = options.margin {
                layer_surface.set_margin(
                    f32::from(margin.0) as i32,
                    f32::from(margin.1) as i32,
                    f32::from(margin.2) as i32,
                    f32::from(margin.3) as i32,
                )
            }

            if let Some(exclusive_zone) = options.exclusive_zone {
                layer_surface.set_exclusive_zone(f32::from(exclusive_zone) as i32);
            }

            if let Some(exclusive_edge) = options.exclusive_edge {
                Self::apply_exclusive_edge(&layer_surface, options.anchor, exclusive_edge);
            }

            return Ok(WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState {
                layer_surface,
                anchor: options.anchor,
            }));
        }

        if let WindowKind::AnchoredPopup(options) = &params.kind {
            let Some(parent) = parent.as_ref() else {
                return Err(anyhow::anyhow!("popup parent window not found"));
            };

            let positioner = build_popup_positioner(
                globals,
                options,
                params.window_bounds.get_bounds().size,
                parent.window_geometry(),
            );

            let xdg_surface = globals
                .wm_base
                .get_xdg_surface(&surface, &globals.qh, surface.id());

            // A layer-shell parent takes a null xdg parent and is attached via the layer
            // surface. Every other surface kind has an xdg_surface to parent to directly.
            let xdg_popup = if let Some(parent_layer_surface) = parent.layer_surface() {
                let xdg_popup = xdg_surface.get_popup(None, &positioner, &globals.qh, surface.id());
                parent_layer_surface.get_popup(&xdg_popup);
                xdg_popup
            } else {
                xdg_surface.get_popup(
                    parent.xdg_surface().as_ref(),
                    &positioner,
                    &globals.qh,
                    surface.id(),
                )
            };
            positioner.destroy();

            if let Some((serial, seat)) = popup_grab {
                xdg_popup.grab(&seat, serial);
            }

            // Non-blocking: the parent keeps its input so it can dismiss the popup on
            // clicks in its own window.
            parent.add_child(surface.id(), false);

            return Ok(WaylandSurfaceState::Popup(WaylandPopupSurfaceState {
                xdg_surface,
                xdg_popup,
                options: options.clone(),
                next_reposition_token: Cell::new(0),
            }));
        }

        // All other WindowKinds result in a regular xdg surface
        let xdg_surface = globals
            .wm_base
            .get_xdg_surface(&surface, &globals.qh, surface.id());

        let toplevel = xdg_surface.get_toplevel(&globals.qh, surface.id());

        // Compositors match the window to its application as soon as the toplevel
        // exists, so the app ID must be set before the slow renderer creation.
        if let Some(title) = params
            .titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.as_ref())
        {
            toplevel.set_title(title.to_string());
        }
        if let Some(app_id) = params.app_id.as_ref() {
            toplevel.set_app_id(app_id.clone());
        }

        let xdg_parent = parent.as_ref().and_then(|w| w.toplevel());

        if params.kind == WindowKind::Floating || params.kind == WindowKind::Dialog {
            toplevel.set_parent(xdg_parent.as_ref());
        }

        let dialog = if params.kind == WindowKind::Dialog {
            let dialog = globals.dialog.as_ref().map(|dialog| {
                let xdg_dialog = dialog.get_xdg_dialog(&toplevel, &globals.qh, ());
                xdg_dialog.set_modal();
                xdg_dialog
            });

            if let Some(parent) = parent.as_ref() {
                parent.add_child(surface.id(), true);
            }

            dialog
        } else {
            None
        };

        if let Some(size) = params.window_min_size {
            toplevel.set_min_size(f32::from(size.width) as i32, f32::from(size.height) as i32);
        }

        // Attempt to set up window decorations based on the requested configuration
        let decoration = globals
            .decoration_manager
            .as_ref()
            .map(|decoration_manager| {
                decoration_manager.get_toplevel_decoration(&toplevel, &globals.qh, surface.id())
            });

        Ok(WaylandSurfaceState::Xdg(WaylandXdgSurfaceState {
            xdg_surface,
            toplevel,
            decoration,
            dialog,
            #[cfg(test)]
            acked_serials: RefCell::new(Vec::new()),
        }))
    }
}

pub struct WaylandXdgSurfaceState {
    xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    dialog: Option<XdgDialogV1>,
    #[cfg(test)]
    acked_serials: RefCell<Vec<u32>>,
}

pub struct WaylandLayerSurfaceState {
    layer_surface: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    anchor: Anchor,
}

pub struct WaylandPopupSurfaceState {
    xdg_surface: xdg_surface::XdgSurface,
    xdg_popup: xdg_popup::XdgPopup,
    // Kept so the popup can be re-anchored via `xdg_popup.reposition` when resized.
    options: PopupOptions,
    next_reposition_token: Cell<u32>,
}

fn build_popup_positioner(
    globals: &Globals,
    options: &PopupOptions,
    size: Size<Pixels>,
    parent_geometry: Bounds<Pixels>,
) -> xdg_positioner::XdgPositioner {
    let positioner = globals.wm_base.create_positioner(&globals.qh, ());
    // A zero or negative size is a protocol error.
    positioner.set_size(
        f32::from(size.width).max(1.0) as i32,
        f32::from(size.height).max(1.0) as i32,
    );

    // The protocol wants the anchor rect relative to the parent's window geometry, while
    // `options.anchor_rect` is in gpui window coordinates (surface-local). A rect extending
    // outside the geometry or with a zero size is a protocol error, so translate, then clamp
    // to at least one pixel inside the geometry, pulling the origin inward at the edges.
    let anchor_rect = Bounds {
        origin: options.anchor_rect.origin - parent_geometry.origin,
        size: options.anchor_rect.size,
    };
    let one = Point::new(px(1.0), px(1.0));
    let geometry_bottom_right: Point<Pixels> = parent_geometry.size.into();
    let top_left = anchor_rect
        .origin
        .min(&(geometry_bottom_right - one))
        .max(&Point::default());
    let bottom_right = anchor_rect
        .bottom_right()
        .min(&geometry_bottom_right)
        .max(&(top_left + one));
    let anchor_rect = Bounds::from_corners(top_left, bottom_right);
    positioner.set_anchor_rect(
        f32::from(anchor_rect.origin.x) as i32,
        f32::from(anchor_rect.origin.y) as i32,
        f32::from(anchor_rect.size.width) as i32,
        f32::from(anchor_rect.size.height) as i32,
    );

    positioner.set_anchor(super::popup::wayland_anchor(options.anchor));
    positioner.set_gravity(super::popup::wayland_gravity(options.gravity));
    positioner.set_constraint_adjustment(super::popup::wayland_constraint_adjustment(
        options.constraint_adjustment,
    ));
    positioner.set_offset(
        f32::from(options.offset.x) as i32,
        f32::from(options.offset.y) as i32,
    );
    positioner
}

impl WaylandSurfaceState {
    fn ack_configure(&self, serial: u32) {
        match self {
            WaylandSurfaceState::Xdg(WaylandXdgSurfaceState {
                xdg_surface,
                #[cfg(test)]
                acked_serials,
                ..
            }) => {
                #[cfg(test)]
                acked_serials.borrow_mut().push(serial);
                xdg_surface.ack_configure(serial);
            }
            WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState { layer_surface, .. }) => {
                layer_surface.ack_configure(serial);
            }
            WaylandSurfaceState::Popup(WaylandPopupSurfaceState { xdg_surface, .. }) => {
                xdg_surface.ack_configure(serial);
            }
        }
    }

    fn decoration(&self) -> Option<&zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1> {
        if let WaylandSurfaceState::Xdg(WaylandXdgSurfaceState { decoration, .. }) = self {
            decoration.as_ref()
        } else {
            None
        }
    }

    fn toplevel(&self) -> Option<&xdg_toplevel::XdgToplevel> {
        if let WaylandSurfaceState::Xdg(WaylandXdgSurfaceState { toplevel, .. }) = self {
            Some(toplevel)
        } else {
            None
        }
    }

    fn xdg_surface(&self) -> Option<&xdg_surface::XdgSurface> {
        match self {
            WaylandSurfaceState::Xdg(WaylandXdgSurfaceState { xdg_surface, .. }) => {
                Some(xdg_surface)
            }
            WaylandSurfaceState::Popup(WaylandPopupSurfaceState { xdg_surface, .. }) => {
                Some(xdg_surface)
            }
            WaylandSurfaceState::LayerShell(_) => None,
        }
    }

    fn layer_surface(&self) -> Option<&zwlr_layer_surface_v1::ZwlrLayerSurfaceV1> {
        if let WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState { layer_surface, .. }) =
            self
        {
            Some(layer_surface)
        } else {
            None
        }
    }

    fn set_geometry(&self, x: i32, y: i32, width: i32, height: i32) {
        match self {
            WaylandSurfaceState::Xdg(WaylandXdgSurfaceState { xdg_surface, .. }) => {
                xdg_surface.set_window_geometry(x, y, width, height);
            }
            // The layer-shell requested size is independent of the configured drawable size.
            WaylandSurfaceState::LayerShell(_) => {}
            WaylandSurfaceState::Popup(WaylandPopupSurfaceState { xdg_surface, .. }) => {
                xdg_surface.set_window_geometry(x, y, width, height);
            }
        }
    }

    // Re-anchors a mapped popup at a new size via `xdg_popup.reposition`. Repositioning an
    // unmapped popup (before the first configure) is a protocol error.
    fn reposition_popup(
        &self,
        globals: &Globals,
        size: Size<Pixels>,
        parent_geometry: Bounds<Pixels>,
    ) {
        if let WaylandSurfaceState::Popup(WaylandPopupSurfaceState {
            xdg_popup,
            options,
            next_reposition_token,
            ..
        }) = self
            && xdg_popup.version() >= xdg_popup::REQ_REPOSITION_SINCE
        {
            let token = next_reposition_token.get();
            next_reposition_token.set(token.wrapping_add(1));

            let positioner = build_popup_positioner(globals, options, size, parent_geometry);
            xdg_popup.reposition(&positioner, token);
            positioner.destroy();
        }
    }

    fn set_exclusive_zone(&self, zone: i32) -> bool {
        if let WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState { layer_surface, .. }) =
            self
        {
            layer_surface.set_exclusive_zone(zone);
            true
        } else {
            false
        }
    }

    /// An exclusive edge must be a single edge that the surface is anchored to,
    /// otherwise the compositor raises a fatal `invalid_exclusive_edge` protocol
    /// error. An invalid edge is logged and ignored. Returns whether it applied.
    fn apply_exclusive_edge(
        layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        anchor: Anchor,
        edge: Anchor,
    ) -> bool {
        if edge.bits().count_ones() == 1 && anchor.contains(edge) {
            layer_surface.set_exclusive_edge(super::layer_shell::wayland_anchor(edge));
            true
        } else {
            log::warn!(
                "ignoring exclusive edge {edge:?}: must be a single edge of the surface anchor {anchor:?}"
            );
            false
        }
    }

    fn set_exclusive_edge(&self, edge: Anchor) -> bool {
        if let WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState {
            layer_surface,
            anchor,
            ..
        }) = self
        {
            Self::apply_exclusive_edge(layer_surface, *anchor, edge)
        } else {
            false
        }
    }

    fn destroy(&mut self) {
        match self {
            WaylandSurfaceState::Xdg(WaylandXdgSurfaceState {
                xdg_surface,
                toplevel,
                decoration: _decoration,
                dialog,
                ..
            }) => {
                // drop the dialog before toplevel so compositor can explicitly unapply it's effects
                if let Some(dialog) = dialog {
                    dialog.destroy();
                }

                // The role object (toplevel) must always be destroyed before the xdg_surface.
                // See https://wayland.app/protocols/xdg-shell#xdg_surface:request:destroy
                toplevel.destroy();
                xdg_surface.destroy();
            }
            WaylandSurfaceState::LayerShell(WaylandLayerSurfaceState { layer_surface, .. }) => {
                layer_surface.destroy();
            }
            WaylandSurfaceState::Popup(WaylandPopupSurfaceState {
                xdg_surface,
                xdg_popup,
                ..
            }) => {
                // Role object before its xdg_surface, as with the toplevel above.
                xdg_popup.destroy();
                xdg_surface.destroy();
            }
        }
    }
}

#[derive(Clone)]
pub struct WaylandWindowStatePtr {
    state: Rc<RefCell<WaylandWindowState>>,
    callbacks: Rc<RefCell<Callbacks>>,
    // Frame requests hold callbacks mutably through registration and draw.
    gpu_completion: Rc<GpuCompletionCallback>,
    frame_loop: Rc<Cell<FrameLoop>>,
    frame_ping: Ping,
    scheduled_frame_at: Rc<Cell<Option<Instant>>>,
    // Names the retry wait the loop expects; a timer carrying an older token was replaced.
    retry_token: Rc<Cell<u64>>,
    // The armed retry's wait, counted from the failure it follows.
    retry_wait: Rc<Cell<Duration>>,
}

impl WaylandWindowState {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        surface: wl_surface::WlSurface,
        surface_state: WaylandSurfaceState,
        appearance: WindowAppearance,
        viewport: Option<wp_viewport::WpViewport>,
        client: WaylandClientStatePtr,
        globals: Globals,
        gpu_context: gpui_renderer_wgpu::GpuContext,
        compositor_gpu: Option<CompositorGpuHint>,
        options: WindowParams,
        parent: Option<WaylandWindowStatePtr>,
        output_scale: Option<i32>,
    ) -> Self {
        let mut bounds = options.window_bounds.get_bounds();
        bounds.size = layer_shell_drawable_size(bounds.size);
        let initial_scale = initial_scale(
            output_scale,
            globals.fractional_scale_manager.is_some(),
            viewport.is_some(),
        );
        if initial_scale != 1.0 {
            // The first configure may keep the size, which then sends neither of these again.
            if let Some(viewport) = &viewport {
                let size = bounds.size.map(|value| (f32::from(value) as i32).max(1));
                viewport.set_destination(size.width, size.height);
            }
            if globals.fractional_scale_manager.is_none() {
                surface.set_buffer_scale(initial_scale as i32);
            }
        }
        let title = surface_state
            .toplevel()
            .and(options.titlebar)
            .and_then(|titlebar| titlebar.title);
        // Send title, app_id, decoration mode and the initial empty commit before the renderer is
        // created and the application builds its root view, so the compositor computes and delivers
        // xdg_surface.configure in parallel with both, with all pre-map window metadata committed
        // atomically in one shot.
        let initial_decorations = if let WaylandSurfaceState::Xdg(ref xdg_state) = surface_state {
            if let Some(decoration) = xdg_state.decoration.as_ref() {
                decoration.set_mode(options.window_decorations.to_xdg());
            }

            match options.window_bounds {
                gpui::WindowBounds::Maximized(_) => xdg_state.toplevel.set_maximized(),
                gpui::WindowBounds::Fullscreen(_) => xdg_state.toplevel.set_fullscreen(None),
                gpui::WindowBounds::Windowed(_) => {}
            }
            settled_decorations(xdg_state.decoration.is_some(), options.window_decorations)
        } else {
            WindowDecorations::Client
        };
        surface.commit();
        if let Some(backend) = surface.backend().upgrade() {
            let _ = wayland_client::Connection::from_backend(backend).flush();
        }

        let presented_frames = WindowFrameCounter::new(globals.presentation.is_some());
        Self {
            surface_state,
            parent,
            children: FxHashMap::default(),
            surface,
            title: title.unwrap_or_default().to_string(),
            app_id: options.app_id,
            kde_blur: None,
            background_effects: None,
            viewport,
            globals,
            outputs: FxHashMap::default(),
            display: None,
            renderer: None,
            renderer_setup: RendererSetup::Pending {
                gpu_context,
                compositor_gpu,
            },
            is_normal: options.kind == WindowKind::Normal,
            bounds,
            scale: initial_scale,
            input_handler: None,
            decorations: initial_decorations,
            background_appearance: options.window_background,
            fullscreen: false,
            maximized: false,
            visibility: WindowVisibility::Visible,
            tiling: Tiling::default(),
            window_bounds: bounds,
            in_progress_configure: None,
            resize_throttle: ResizeThrottle::default(),
            frame_time: None,
            last_frame_time: None,
            client,
            appearance,
            handle,
            active: false,
            hovered: false,
            redraw_requested: false,
            presentation: PresentationState::Unpresented,
            present_failures: PresentFailures::default(),
            last_present_failure: None,
            pending_frame_callback: None,
            opaque_region: None,
            presented_frames,
            in_progress_window_controls: None,
            window_controls: WindowControls::default(),
            client_inset: None,
            client_corner_radii: Corners::default(),
            accesskit_adapter: None,
        }
    }

    /// Creates the renderer if that is still to be done, in the state the window has by now.
    fn finish_renderer(&mut self) -> anyhow::Result<()> {
        let (gpu_context, compositor_gpu) = match std::mem::take(&mut self.renderer_setup) {
            RendererSetup::Done => return Ok(()),
            RendererSetup::Failed(error) => return Err(error),
            RendererSetup::Pending {
                gpu_context,
                compositor_gpu,
            } => (gpu_context, compositor_gpu),
        };
        let raw_window = RawWindow {
            window: self.surface.id().as_ptr().cast::<c_void>(),
            display: self
                .surface
                .backend()
                .upgrade()
                .unwrap()
                .display_ptr()
                .cast::<c_void>(),
        };
        let config = WgpuSurfaceConfig {
            size: self.bounds.to_device_pixels(self.scale).size,
            // The decorations and background requested on opening are applied already, so the
            // pipelines are built for the alpha mode the window settles in.
            transparent: self.is_transparent(),
            // Mailbox makes Mesa allocate one more window-sized image, for frames this window never
            // draws: every draw waits for the frame callback of the present before it. That also keeps
            // FIFO from blocking while the window is occluded, as Mesa waits on the same commit.
            preferred_present_mode: Some(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 1,
        };
        let renderer = WgpuRenderer::new(gpu_context, &raw_window, config, compositor_gpu)?;

        if let WaylandSurfaceState::Xdg(xdg_state) = &self.surface_state {
            // Set max window size based on the GPU's maximum texture dimension.
            // This prevents the window from being resized larger than what the GPU can render.
            let max_texture_size = renderer.max_texture_size() as i32;
            xdg_state
                .toplevel
                .set_max_size(max_texture_size, max_texture_size);
        }
        self.renderer = Some(renderer);
        Ok(())
    }

    /// As [`Self::finish_renderer`], for callers with no error to return: `finish_opening` reports it.
    fn renderer_for_query(&mut self) -> Option<&WgpuRenderer> {
        if let Err(error) = self.finish_renderer() {
            self.renderer_setup = RendererSetup::Failed(error);
        }
        self.renderer.as_ref()
    }

    /// Whether a frame drawn before the first configure would only be thrown away.
    ///
    /// Everything but a server-decorated toplevel keeps that draw. A window that draws its own
    /// decorations sets its inset there, which the first configure adds to the size it is given.
    fn first_draw_can_wait(&self) -> bool {
        self.is_normal
            && self.surface_state.toplevel().is_some()
            && self.decorations == WindowDecorations::Server
    }

    /// Commits without a present; feedback a failed present kept rides this commit as frame 0.
    fn commit_surface(&mut self) {
        self.surface.commit();
        self.frame_callback_committed();
        self.presented_frames.surface_committed();
    }

    fn frame_callback_committed(&mut self) {
        if let Some(pending) = &mut self.pending_frame_callback {
            pending.committed = true;
        }
    }

    /// Makes the next present carry a frame callback of its own.
    ///
    /// A callback some earlier commit carried can fire while the present is still queued. The draw it
    /// starts would then block in a FIFO present for as long as the window stays occluded.
    fn request_frame_callback(&mut self) {
        if self
            .pending_frame_callback
            .as_ref()
            .is_none_or(|pending| pending.committed)
        {
            self.pending_frame_callback = Some(PendingFrameCallback {
                callback: self.surface.frame(&self.globals.qh, self.surface.id()),
                committed: false,
            });
        }
    }

    pub fn is_transparent(&self) -> bool {
        draws_transparent(self.decorations, self.background_appearance)
    }

    fn update_subpixel_layout(&mut self) {
        use wayland_client::protocol::wl_output::Subpixel;
        let is_bgr = self
            .display
            .as_ref()
            .and_then(|(_, output)| output.subpixel)
            .is_some_and(|s| s == Subpixel::HorizontalBgr);
        if let Some(renderer) = &mut self.renderer {
            renderer.set_subpixel_layout(is_bgr);
        }
    }

    pub fn primary_output_scale(&mut self) -> i32 {
        let mut scale = 1;
        // Keep the display the surface last left only while it is on no
        // other output.
        let mut current_output = self
            .display
            .take()
            .filter(|(id, _)| self.outputs.is_empty() || self.outputs.contains_key(id));
        for (id, output) in self.outputs.iter() {
            if let Some((_, output_data)) = &current_output {
                if output.scale > output_data.scale {
                    current_output = Some((id.clone(), output.clone()));
                }
            } else {
                current_output = Some((id.clone(), output.clone()));
            }
            scale = scale.max(output.scale);
        }
        self.display = current_output;
        scale
    }

    pub fn inset(&self) -> Pixels {
        match self.decorations {
            WindowDecorations::Server => px(0.0),
            WindowDecorations::Client => self.client_inset.unwrap_or(px(0.0)),
        }
    }

    fn refresh_opaque_region(&mut self) {
        opaque_region::refresh(
            &mut self.opaque_region,
            &self.surface,
            &self.globals.compositor,
            &self.globals.qh,
            self.bounds.size,
            self.background_appearance,
            self.decorations,
        );
    }
}

// Runs the frame-presented callback outside the borrow, so it may register other callbacks.
fn run_frame_presented(callbacks: &RefCell<Callbacks>) {
    let callback = callbacks.borrow_mut().frame_presented.take();
    if let Some(mut frame_presented) = callback {
        frame_presented();
        callbacks.borrow_mut().frame_presented = Some(frame_presented);
    }
}

// Clone the callback slot before invocation; replacement during delivery remains installed.
fn run_frame_terminal(callbacks: &RefCell<Callbacks>, event: FrameTerminal) {
    let callback = callbacks.borrow().frame_terminal.clone();
    if let Some(callback) = callback {
        callback.borrow_mut()(event);
    }
}

// Server-side decorations need the xdg decoration protocol; without it the window draws its own.
fn settled_decorations(protocol: bool, requested: WindowDecorations) -> WindowDecorations {
    if protocol {
        requested
    } else {
        WindowDecorations::Client
    }
}

/// The scale a window draws at until the compositor names one, so its first frame is not redrawn at another scale.
///
/// `output_scale` is what every connected output reports. That is a fractional scale rounded up, so
/// the first frame of a fractionally scaled window is drawn larger and shrunk, never blurred.
fn initial_scale(output_scale: Option<i32>, fractional: bool, viewport: bool) -> f32 {
    match output_scale {
        // Only a viewport can shrink the buffer when the fractional protocol fixes its scale at 1.
        Some(scale) if scale > 1 && (viewport || !fractional) => scale as f32,
        _ => 1.0,
    }
}

fn draws_transparent(
    decorations: WindowDecorations,
    background: WindowBackgroundAppearance,
) -> bool {
    decorations == WindowDecorations::Client || background != WindowBackgroundAppearance::Opaque
}

#[cfg(test)]
mod layer_shell_size_tests {
    use super::{layer_shell_drawable_size, layer_shell_protocol_size};
    use gpui::{px, size};

    #[test]
    fn layer_shell_protocol_size_preserves_compositor_dimensions() {
        assert_eq!(
            layer_shell_protocol_size(size(px(0.), px(128.))),
            size(0, 128)
        );
        assert_eq!(
            layer_shell_protocol_size(size(px(128.), px(0.))),
            size(128, 0)
        );
        assert_eq!(layer_shell_protocol_size(size(px(0.), px(0.))), size(0, 0));
    }

    #[test]
    fn layer_shell_drawable_size_has_a_positive_minimum() {
        assert_eq!(
            layer_shell_drawable_size(size(px(0.), px(128.))),
            size(px(1.), px(128.))
        );
        assert_eq!(
            layer_shell_drawable_size(size(px(0.), px(0.))),
            size(px(1.), px(1.))
        );
    }
}

#[cfg(test)]
mod initial_alpha_mode_tests {
    use super::{draws_transparent, settled_decorations};
    use gpui::{WindowBackgroundAppearance, WindowDecorations};

    #[test]
    fn the_renderer_starts_in_the_alpha_mode_the_window_settles_in() {
        let opaque = WindowBackgroundAppearance::Opaque;
        let server = WindowDecorations::Server;
        assert!(!draws_transparent(
            settled_decorations(true, server),
            opaque
        ));
        assert!(draws_transparent(
            settled_decorations(false, server),
            opaque
        ));
        assert!(draws_transparent(
            settled_decorations(true, WindowDecorations::Client),
            opaque
        ));
        for background in [
            WindowBackgroundAppearance::Transparent,
            WindowBackgroundAppearance::Blurred,
        ] {
            assert!(draws_transparent(
                settled_decorations(true, server),
                background
            ));
        }
    }
}

#[cfg(test)]
#[path = "first_frame_tests.rs"]
mod first_frame_tests;

#[cfg(test)]
#[path = "gpu_completion_tests.rs"]
mod frame_presented_callback_gpu_fence_tests;

#[cfg(test)]
mod frame_presented_callback_tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::{Callbacks, run_frame_presented};

    #[test]
    fn terminal_feedback_callback_replacement_and_snapshot_coexist() {
        use super::{FrameTerminal, run_frame_terminal};
        use gpui::FrameOutcome;
        let callbacks = Rc::new(RefCell::new(Callbacks::default()));
        let terminals = Rc::new(Cell::new(0));
        let snapshots = Rc::new(Cell::new(0));
        callbacks.borrow_mut().frame_presented = Some(Box::new({
            let snapshots = snapshots.clone();
            move || snapshots.set(snapshots.get() + 1)
        }));
        callbacks.borrow_mut().frame_terminal = Some(Rc::new(RefCell::new(Box::new({
            let weak = Rc::downgrade(&callbacks);
            let terminals = terminals.clone();
            move |_| {
                terminals.set(terminals.get() + 1);
                let replacement = terminals.clone();
                weak.upgrade().unwrap().borrow_mut().frame_terminal =
                    Some(Rc::new(RefCell::new(Box::new(move |_| {
                        replacement.set(replacement.get() + 10);
                    }))));
            }
        }))));
        let event = FrameTerminal {
            frame_id: 1,
            outcome: FrameOutcome::Discarded,
        };
        run_frame_terminal(&callbacks, event);
        run_frame_presented(&callbacks);
        run_frame_terminal(&callbacks, event);
        assert_eq!(terminals.get(), 11, "replacement must remain installed");
        assert_eq!(snapshots.get(), 1);
        callbacks.borrow_mut().frame_terminal = None;
        run_frame_terminal(&callbacks, event);
        assert_eq!(
            terminals.get(),
            11,
            "removed callback must not be resurrected"
        );
    }

    #[test]
    fn frame_presented_observer_may_register_another_callback() {
        let callbacks = Rc::new(RefCell::new(Callbacks::default()));
        let runs = Rc::new(Cell::new(0));
        callbacks.borrow_mut().frame_presented = Some(Box::new({
            let callbacks = Rc::downgrade(&callbacks);
            let runs = runs.clone();
            move || {
                runs.set(runs.get() + 1);
                // As WaylandWindow::on_should_close does for an observer's on_window_should_close.
                callbacks.upgrade().unwrap().borrow_mut().should_close = Some(Box::new(|| true));
            }
        }));

        run_frame_presented(&callbacks);
        run_frame_presented(&callbacks);

        assert_eq!(runs.get(), 2);
        let mut callbacks = callbacks.borrow_mut();
        assert!(callbacks.frame_presented.is_some());
        assert!(
            callbacks
                .should_close
                .as_mut()
                .is_some_and(|should_close| should_close())
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentationState {
    Unpresented,
    Presented,
    RetryBeforeFirstPresent,
    RetryAfterPresent,
}

impl PresentationState {
    fn requires_presentation(self) -> bool {
        matches!(
            self,
            Self::RetryBeforeFirstPresent | Self::RetryAfterPresent
        )
    }

    fn failed(self) -> Self {
        match self {
            Self::Unpresented | Self::RetryBeforeFirstPresent => Self::RetryBeforeFirstPresent,
            Self::Presented | Self::RetryAfterPresent => Self::RetryAfterPresent,
        }
    }
}

/// Failed presents the compositor still paces before retries move to a timer that backs off.
const COMPOSITOR_PACED_FAILURES: u32 = 2;
/// The longest wait between retries: a retry can cost driver memory, so their number stays small over days.
const PRESENT_RETRY_CAP: Duration = Duration::from_secs(24 * 60 * 60);
/// Input, an application redraw or a sibling's recovery retries a failing present once its last attempt is this old.
const DEMAND_RETRY_AFTER: Duration = Duration::from_secs(30);

/// Presents that failed in a row; each retry redraws and may rebuild the swapchain, so none runs at frame rate.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PresentFailures(u32);

impl PresentFailures {
    fn failed(&mut self) {
        self.0 = self.0.saturating_add(1);
    }

    /// Clears the count; true when this present follows failures.
    fn presented(&mut self) -> bool {
        std::mem::take(&mut self.0) != 0
    }

    /// `None` while the loop's ordinary pacing still applies, then a wait that doubles up to the cap.
    fn backoff(self) -> Option<Duration> {
        let doublings = self
            .0
            .checked_sub(COMPOSITOR_PACED_FAILURES)?
            .checked_sub(1)?;
        let factor = 2u32.saturating_pow(doublings.saturating_add(1));
        Some(
            super::client::FRAME_RETRY_INTERVAL
                .saturating_mul(factor)
                .min(PRESENT_RETRY_CAP),
        )
    }
}

/// What can end a failing present before its retry timer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryWake {
    /// The compositor changed the surface.
    Surface,
    /// Input, or a redraw the application asked for.
    Demand,
    /// Another window of this client presented again after failing.
    Sibling,
}

/// What a wake changes for a backed-off present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeRetry {
    /// The next attempt runs now, counted from these failures.
    Now(PresentFailures),
    /// A frame is already on its way; it counts from these failures.
    Recount(PresentFailures),
    /// The retry timer moves up to this long after the last failure; the count is kept.
    At(Duration),
}

/// What `wake` does to a present that backed off, or `None` to keep waiting; `armed` is the timer's wait.
fn retry_on_wake(
    wake: RetryWake,
    frame_loop: FrameLoop,
    failures: PresentFailures,
    since_failure: Duration,
    armed: Duration,
) -> Option<WakeRetry> {
    failures.backoff()?;
    match (wake, frame_loop) {
        // One failure stays counted, so the present that follows still reports the recovery.
        (RetryWake::Surface, FrameLoop::RetryScheduled) => Some(WakeRetry::Now(PresentFailures(1))),
        (RetryWake::Surface, FrameLoop::Scheduled) => Some(WakeRetry::Recount(PresentFailures(1))),
        // These outrun frames, so they keep the wait's length and retry this often at most.
        (RetryWake::Demand | RetryWake::Sibling, FrameLoop::RetryScheduled) => {
            if since_failure >= DEMAND_RETRY_AFTER {
                Some(WakeRetry::Now(failures))
            } else {
                (DEMAND_RETRY_AFTER < armed).then_some(WakeRetry::At(DEMAND_RETRY_AFTER))
            }
        }
        _ => None,
    }
}

/// Whether a retry timer that fired is the one the loop still waits on, not one a later wait replaced.
fn retry_timer_is_current(frame_loop: FrameLoop, armed: u64, fired: u64) -> bool {
    frame_loop == FrameLoop::RetryScheduled && armed == fired
}

/// The wait before a redraw no present is owed for; a device that stays lost asks for one on every attempt.
fn redraw_retry_wait(failures: PresentFailures) -> Duration {
    failures
        .backoff()
        .unwrap_or(super::client::FRAME_RETRY_INTERVAL)
}

/// What retries a present that is still owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentRetry {
    /// The compositor's next frame callback, requested on a commit without a buffer.
    Callback,
    /// A timer, after this wait. It sends the compositor nothing.
    Timer(Duration),
}

/// How an owed present is retried: the compositor paces the first failures after a present, a timer all others.
fn present_retry(
    frame_loop: FrameLoop,
    presentation: PresentationState,
    failures: PresentFailures,
) -> PresentRetry {
    match failures.backoff() {
        Some(wait) => PresentRetry::Timer(wait),
        None if frame_loop == FrameLoop::PresentationFailed
            && presentation == PresentationState::RetryAfterPresent =>
        {
            PresentRetry::Callback
        }
        None => PresentRetry::Timer(super::client::FRAME_RETRY_INTERVAL),
    }
}

#[cfg(test)]
mod present_retry_tests {
    use super::super::client::FRAME_RETRY_INTERVAL;
    use super::{
        COMPOSITOR_PACED_FAILURES, DEMAND_RETRY_AFTER, FrameLoop, PRESENT_RETRY_CAP,
        PresentFailures, PresentRetry, PresentationState, RetryWake, WakeRetry, present_retry,
        redraw_retry_wait, retry_on_wake, retry_timer_is_current,
    };
    use std::time::Duration;

    // A visible window is handed a frame callback every refresh; 144 Hz is a common output.
    const REFRESH: Duration = Duration::from_micros(6_944);
    const UNATTENDED: Duration = Duration::from_secs(23 * 60 * 60);
    // A wait that doubles from two frames passes 23 hours on its 22nd step.
    const DOUBLINGS: u64 = 22;

    /// Retries of a present that never succeeds, over `span` of simulated time: (callback retries, timer retries).
    fn retries_while_failing(span: Duration, presentation: PresentationState) -> (u64, u64) {
        let mut failures = PresentFailures::default();
        let (mut elapsed, mut callbacks, mut timers) = (Duration::ZERO, 0u64, 0u64);
        while elapsed < span {
            failures.failed();
            match present_retry(FrameLoop::PresentationFailed, presentation, failures) {
                PresentRetry::Callback => {
                    callbacks += 1;
                    elapsed += REFRESH;
                }
                PresentRetry::Timer(wait) => {
                    timers += 1;
                    elapsed += wait;
                }
            }
        }
        (callbacks, timers)
    }

    #[test]
    fn a_present_that_keeps_failing_is_retried_a_bounded_number_of_times() {
        let (callbacks, timers) =
            retries_while_failing(UNATTENDED, PresentationState::RetryAfterPresent);
        // Each callback retry costs the compositor a commit and a feedback object; only the first failures may.
        assert_eq!(callbacks, u64::from(COMPOSITOR_PACED_FAILURES));
        // Each timer retry redraws and may rebuild the swapchain or the device, which can cost driver memory.
        assert_eq!(timers, DOUBLINGS, "timer retries in 23 hours");
    }

    #[test]
    fn a_surface_that_never_presented_backs_off_too() {
        let (callbacks, timers) =
            retries_while_failing(UNATTENDED, PresentationState::RetryBeforeFirstPresent);
        assert_eq!(callbacks, 0);
        // Its first failures retry after one frame each, where a presented surface waits for the compositor.
        assert_eq!(timers, u64::from(COMPOSITOR_PACED_FAILURES) + DOUBLINGS);
    }

    const LONG_AGO: Duration = Duration::from_secs(60 * 60);

    const DEMANDS: [RetryWake; 2] = [RetryWake::Demand, RetryWake::Sibling];

    /// What `wake` does to a window that waits on the timer its `count` failures armed.
    fn on_timer(wake: RetryWake, count: u32, since_failure: Duration) -> Option<WakeRetry> {
        let failures = PresentFailures(count);
        let armed = failures.backoff().unwrap_or_default();
        retry_on_wake(
            wake,
            FrameLoop::RetryScheduled,
            failures,
            since_failure,
            armed,
        )
    }

    #[test]
    fn a_surface_change_restarts_a_backed_off_present_and_keeps_it_failing() {
        // Two failures are still paced by the compositor: nothing has backed off yet.
        for count in 0..=2 {
            assert_eq!(on_timer(RetryWake::Surface, count, LONG_AGO), None);
        }
        for count in [3, 13, 40] {
            assert_eq!(
                on_timer(RetryWake::Surface, count, Duration::ZERO),
                Some(WakeRetry::Now(PresentFailures(1)))
            );
        }
        // From one failure the compositor paces the retry again, and its present tells the other windows.
        let mut restarted = PresentFailures(1);
        assert_eq!(restarted.backoff(), None);
        assert!(restarted.presented());
    }

    #[test]
    fn a_demand_retries_an_old_failure_now_and_keeps_the_wait() {
        for wake in DEMANDS {
            for count in 0..=2 {
                assert_eq!(on_timer(wake, count, LONG_AGO), None);
            }
            for count in [3, 13, 40] {
                assert_eq!(
                    on_timer(wake, count, DEMAND_RETRY_AFTER),
                    Some(WakeRetry::Now(PresentFailures(count)))
                );
            }
        }
    }

    #[test]
    fn a_demand_inside_thirty_seconds_moves_the_retry_to_the_thirty_second_mark() {
        let moved = Some(WakeRetry::At(DEMAND_RETRY_AFTER));
        for wake in DEMANDS {
            // 13 failures wait 34.1 s and 40 wait a day; the count is kept, so the next wait is no shorter.
            for count in [13, 40] {
                assert_eq!(on_timer(wake, count, Duration::from_secs(10)), moved);
                assert_eq!(on_timer(wake, count, Duration::from_millis(29_999)), moved);
                // Later asks leave the moved timer alone.
                assert_eq!(
                    retry_on_wake(
                        wake,
                        FrameLoop::RetryScheduled,
                        PresentFailures(count),
                        Duration::from_secs(11),
                        DEMAND_RETRY_AFTER,
                    ),
                    None
                );
            }
            // 12 failures wait 17.1 s, which ends before the mark.
            assert_eq!(on_timer(wake, 12, Duration::from_secs(10)), None);
        }
    }

    #[test]
    fn a_surface_change_resets_the_count_of_a_demand_frame_still_pending() {
        // Pointer motion restarts a present that failed 15 times and keeps the count; its frame is on its way.
        assert_eq!(
            on_timer(RetryWake::Demand, 15, LONG_AGO),
            Some(WakeRetry::Now(PresentFailures(15)))
        );
        let woken = |wake, frame_loop| {
            retry_on_wake(
                wake,
                frame_loop,
                PresentFailures(15),
                LONG_AGO,
                PRESENT_RETRY_CAP,
            )
        };
        // A configure before that frame still restarts the count, and schedules nothing more.
        assert_eq!(
            woken(RetryWake::Surface, FrameLoop::Scheduled),
            Some(WakeRetry::Recount(PresentFailures(1)))
        );
        for wake in DEMANDS {
            assert_eq!(woken(wake, FrameLoop::Scheduled), None);
        }
        for frame_loop in [
            FrameLoop::Parked,
            FrameLoop::Ticking,
            FrameLoop::RescheduleRequested,
            FrameLoop::PresentationFailed,
            FrameLoop::AwaitingCallback,
        ] {
            assert_eq!(woken(RetryWake::Surface, frame_loop), None);
        }
    }

    /// Attempts in `span` at a present that never succeeds while `wake` arrives at each of `wakes`.
    fn attempts_while_woken(
        span: Duration,
        wake: RetryWake,
        wakes: impl Iterator<Item = Duration>,
    ) -> u64 {
        let mut wakes = wakes.peekable();
        let mut failures = PresentFailures::default();
        let (mut now, mut attempts) = (Duration::ZERO, 0u64);
        while now < span {
            failures.failed();
            attempts += 1;
            let failed_at = now;
            let retry = present_retry(
                FrameLoop::PresentationFailed,
                PresentationState::RetryAfterPresent,
                failures,
            );
            let mut armed = match retry {
                PresentRetry::Callback => REFRESH,
                PresentRetry::Timer(wait) => wait,
            };
            now = failed_at + armed;
            loop {
                let due = now;
                let Some(woken_at) = wakes.next_if(|&at| at < due) else {
                    break;
                };
                let since_failure = woken_at.saturating_sub(failed_at);
                let frame_loop = FrameLoop::RetryScheduled;
                match retry_on_wake(wake, frame_loop, failures, since_failure, armed) {
                    Some(WakeRetry::Now(restarted)) => {
                        failures = restarted;
                        now = woken_at;
                        break;
                    }
                    Some(WakeRetry::At(after_failure)) => {
                        armed = after_failure;
                        now = failed_at + after_failure;
                    }
                    Some(WakeRetry::Recount(_)) | None => {}
                }
            }
        }
        attempts
    }

    fn every(period: Duration) -> impl Iterator<Item = Duration> {
        (1u32..).map(move |nth| period * nth)
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    #[test]
    fn a_window_asked_to_redraw_all_day_retries_once_per_thirty_seconds() {
        // 13 attempts until the wait passes 30 s (at 34.1 s), then one every 30 s from 64.1 s on.
        for ask in [Duration::from_secs(1), FRAME_RETRY_INTERVAL] {
            assert_eq!(
                attempts_while_woken(DAY, RetryWake::Demand, every(ask)),
                2_891
            );
        }
    }

    #[test]
    fn one_ask_after_the_thirteenth_failure_is_answered_at_thirty_seconds() {
        // The 13th attempt fails at 34.1 s and arms a 34.1 s wait; the one ask comes 10.9 s later.
        let attempts_by = |seconds, asks: usize| {
            let wakes = every(Duration::from_secs(45)).take(asks);
            attempts_while_woken(Duration::from_secs(seconds), RetryWake::Demand, wakes)
        };
        assert_eq!(attempts_by(64, 1), 13);
        assert_eq!(attempts_by(65, 1), 14);
        assert_eq!(attempts_by(65, 0), 13);
    }

    /// When a window that fails every other present recovers; each recovery wakes the client's other windows.
    fn recoveries_of_a_flapping_window() -> impl Iterator<Item = Duration> {
        let mut failures = PresentFailures::default();
        let mut now = Duration::ZERO;
        std::iter::from_fn(move || {
            failures.failed();
            // The compositor paces the one retry, and it presents.
            now += 2 * REFRESH;
            failures.presented().then_some(now)
        })
    }

    #[test]
    fn a_sibling_that_flaps_all_day_costs_a_dead_window_one_attempt_per_thirty_seconds() {
        let flaps = recoveries_of_a_flapping_window();
        assert_eq!(attempts_while_woken(DAY, RetryWake::Sibling, flaps), 2_891);
    }

    #[test]
    fn only_the_retry_timer_the_loop_waits_on_runs_a_frame() {
        assert!(retry_timer_is_current(FrameLoop::RetryScheduled, 7, 7));
        // A wake replaced that wait: its timer still fires, and must not run a second frame.
        assert!(!retry_timer_is_current(FrameLoop::RetryScheduled, 8, 7));
        for frame_loop in [
            FrameLoop::Parked,
            FrameLoop::Scheduled,
            FrameLoop::AwaitingCallback,
        ] {
            assert!(!retry_timer_is_current(frame_loop, 7, 7));
        }
    }

    #[test]
    fn a_redraw_with_no_present_owed_backs_off_with_the_failures() {
        assert_eq!(redraw_retry_wait(PresentFailures(0)), FRAME_RETRY_INTERVAL);
        assert_eq!(redraw_retry_wait(PresentFailures(2)), FRAME_RETRY_INTERVAL);
        assert_eq!(
            redraw_retry_wait(PresentFailures(3)),
            Duration::from_micros(33_334)
        );
        assert_eq!(
            redraw_retry_wait(PresentFailures(13)),
            Duration::from_micros(34_134_016)
        );
        assert_eq!(redraw_retry_wait(PresentFailures(60)), PRESENT_RETRY_CAP);
    }

    #[test]
    fn only_a_present_after_failures_reports_a_recovery() {
        let mut failures = PresentFailures(4);
        assert!(failures.presented());
        assert_eq!(failures, PresentFailures(0));
        assert!(!failures.presented());
    }

    #[test]
    fn the_wait_doubles_from_two_frames_to_the_cap_and_a_present_clears_it() {
        let mut failures = PresentFailures::default();
        for _ in 0..COMPOSITOR_PACED_FAILURES {
            failures.failed();
            assert_eq!(failures.backoff(), None);
        }
        let mut last = FRAME_RETRY_INTERVAL;
        let mut reached_cap = false;
        for _ in 0..40 {
            failures.failed();
            let wait = failures.backoff().unwrap();
            assert!(
                wait == PRESENT_RETRY_CAP || wait == last * 2,
                "{wait:?} after {last:?}"
            );
            reached_cap |= wait == PRESENT_RETRY_CAP;
            last = wait;
        }
        assert!(reached_cap);
        failures.presented();
        assert_eq!(failures.backoff(), None);
        assert_eq!(
            present_retry(
                FrameLoop::PresentationFailed,
                PresentationState::RetryAfterPresent,
                failures
            ),
            PresentRetry::Callback
        );
    }

    #[test]
    fn a_throttled_tick_still_retries_on_the_timer() {
        assert_eq!(
            present_retry(
                FrameLoop::Ticking,
                PresentationState::RetryAfterPresent,
                PresentFailures::default()
            ),
            PresentRetry::Timer(FRAME_RETRY_INTERVAL)
        );
    }
}

#[cfg(test)]
mod presentation_state_tests {
    use super::PresentationState;

    #[test]
    fn failure_tracks_whether_the_surface_has_presented() {
        assert_eq!(
            PresentationState::Unpresented.failed(),
            PresentationState::RetryBeforeFirstPresent
        );
        assert_eq!(
            PresentationState::RetryBeforeFirstPresent.failed(),
            PresentationState::RetryBeforeFirstPresent
        );
        assert_eq!(
            PresentationState::Presented.failed(),
            PresentationState::RetryAfterPresent
        );
        assert_eq!(
            PresentationState::RetryAfterPresent.failed(),
            PresentationState::RetryAfterPresent
        );
    }

    #[test]
    fn only_retry_states_require_presentation() {
        assert!(!PresentationState::Unpresented.requires_presentation());
        assert!(!PresentationState::Presented.requires_presentation());
        assert!(PresentationState::RetryBeforeFirstPresent.requires_presentation());
        assert!(PresentationState::RetryAfterPresent.requires_presentation());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameLoop {
    Unconfigured,
    Ticking,
    RescheduleRequested,
    PresentationFailed,
    AwaitingCallback,
    NativeScheduled,
    Scheduled,
    RetryScheduled,
    Parked,
}

impl FrameLoop {
    fn schedule_native(self) -> Self {
        match self {
            Self::Unconfigured | Self::AwaitingCallback => Self::NativeScheduled,
            state => state,
        }
    }

    fn scheduled_source(self) -> Option<FrameRequestSource> {
        match self {
            Self::NativeScheduled => Some(FrameRequestSource::NativeCallback),
            Self::Scheduled => Some(FrameRequestSource::LocalSchedule),
            _ => None,
        }
    }
}

#[cfg(test)]
mod deferred_frame_tests {
    use super::*;
    use crate::linux::wayland::client::dispatch_pointer_motion;

    fn frame_test_window(
        cx: &mut gpui::TestAppContext,
    ) -> (WaylandWindowStatePtr, calloop::ping::PingSource) {
        use std::os::unix::net::UnixStream;
        use wayland_client::{
            Connection,
            protocol::{wl_compositor, wl_shm},
        };
        use wayland_protocols::xdg::shell::client::xdg_wm_base;

        let (socket, _peer) = UnixStream::pair().unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue::<WaylandClientStatePtr>();
        let qh = queue.handle();
        let backend = connection.backend().downgrade();
        let (frame_ping, source) = calloop::ping::make_ping().unwrap();
        let globals = Globals {
            qh,
            activation: None,
            compositor: wl_compositor::WlCompositor::inert(backend.clone()),
            cursor_shape_manager: None,
            data_device_manager: None,
            primary_selection_manager: None,
            wm_base: xdg_wm_base::XdgWmBase::inert(backend.clone()),
            shm: wl_shm::WlShm::inert(backend.clone()),
            viewporter: None,
            presentation: None,
            fractional_scale_manager: None,
            decoration_manager: None,
            layer_shell: None,
            kde_blur_manager: None,
            background_effects_manager: None,
            text_input_manager: None,
            gesture_manager: None,
            dialog: None,
            system_bell: None,
            executor: cx.foreground_executor().clone(),
            frame_ping: frame_ping.clone(),
        };
        let bounds = Bounds::default();
        let window = WaylandWindowStatePtr {
            state: Rc::new(RefCell::new(WaylandWindowState {
                surface_state: WaylandSurfaceState::Xdg(WaylandXdgSurfaceState {
                    xdg_surface: xdg_surface::XdgSurface::inert(backend.clone()),
                    toplevel: xdg_toplevel::XdgToplevel::inert(backend.clone()),
                    decoration: None,
                    dialog: None,
                    acked_serials: RefCell::new(Vec::new()),
                }),
                parent: None,
                children: FxHashMap::default(),
                surface: wl_surface::WlSurface::inert(backend.clone()),
                title: String::new(),
                app_id: None,
                appearance: WindowAppearance::Light,
                kde_blur: None,
                background_effects: None,
                client_corner_radii: Corners::default(),
                viewport: None,
                outputs: FxHashMap::default(),
                display: None,
                globals,
                renderer: None,
                renderer_setup: RendererSetup::Done,
                is_normal: true,
                bounds,
                scale: 1.0,
                input_handler: None,
                decorations: WindowDecorations::Client,
                background_appearance: WindowBackgroundAppearance::Opaque,
                fullscreen: false,
                maximized: false,
                visibility: WindowVisibility::Visible,
                tiling: Tiling::default(),
                window_bounds: bounds,
                client: WaylandClientStatePtr::disconnected(),
                handle: cx.add_window(|_, _| gpui::Empty).into(),
                active: false,
                hovered: false,
                redraw_requested: false,
                presentation: PresentationState::Unpresented,
                present_failures: PresentFailures::default(),
                last_present_failure: None,
                pending_frame_callback: Some(PendingFrameCallback {
                    callback: wl_callback::WlCallback::inert(backend),
                    committed: true,
                }),
                opaque_region: None,
                presented_frames: WindowFrameCounter::new(false),
                in_progress_configure: None,
                resize_throttle: ResizeThrottle::default(),
                frame_time: None,
                last_frame_time: None,
                in_progress_window_controls: None,
                window_controls: WindowControls::default(),
                client_inset: None,
                accesskit_adapter: None,
            })),
            callbacks: Rc::new(RefCell::new(Callbacks::default())),
            gpu_completion: Rc::new(GpuCompletionCallback::default()),
            frame_loop: Rc::new(Cell::new(FrameLoop::AwaitingCallback)),
            frame_ping,
            scheduled_frame_at: Rc::new(Cell::new(None)),
            retry_token: Rc::new(Cell::new(0)),
            retry_wait: Rc::new(Cell::new(Duration::ZERO)),
        };
        (window, source)
    }

    /// The platform window GPUI would hold. It is never dropped, since dropping it needs a client.
    fn platform_window(
        window: &WaylandWindowStatePtr,
    ) -> Rc<std::mem::ManuallyDrop<WaylandWindow>> {
        Rc::new(std::mem::ManuallyDrop::new(WaylandWindow(window.clone())))
    }

    #[gpui::test]
    fn compositor_callback_leaves_one_draw_for_dispatch_after_input(cx: &mut gpui::TestAppContext) {
        let (window, source) = frame_test_window(cx);
        let platform = platform_window(&window);
        let mut event_loop = calloop::EventLoop::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(source, {
                let window = window.clone();
                move |_, _, _| window.scheduled_frame_fired()
            })
            .unwrap();
        let input_dispatched = Rc::new(Cell::new(false));
        let frame_times = Rc::new(RefCell::new(Vec::new()));
        window.callbacks.borrow_mut().request_frame = Some(Box::new({
            let input_dispatched = input_dispatched.clone();
            let frame_times = frame_times.clone();
            let platform = platform.clone();
            move |options| {
                assert!(input_dispatched.get(), "frame ran before input dispatch");
                assert_eq!(options.signal_source, FrameRequestSource::NativeCallback);
                frame_times.borrow_mut().push(platform.frame_time());
            }
        }));

        let signal_at = Instant::now();
        window.frame_callback_fired(Some(signal_at));
        assert!(window.state.borrow().pending_frame_callback.is_none());
        assert_eq!(window.frame_loop.get(), FrameLoop::NativeScheduled);
        window.frame_callback_fired(None);
        assert_eq!(window.scheduled_frame_at.get(), Some(signal_at));
        assert!(frame_times.borrow().is_empty());

        input_dispatched.set(true);
        event_loop.dispatch(Duration::ZERO, &mut ()).unwrap();
        assert_eq!(*frame_times.borrow(), [Some(signal_at)]);
        assert_eq!(window.scheduled_frame_at.get(), None);
        assert_eq!(window.frame_loop.get(), FrameLoop::Parked);
        assert_eq!(
            platform.frame_time(),
            None,
            "a parked window still reports the last frame's time"
        );

        // The next frame's time still never precedes the last one.
        window.frame_loop.set(FrameLoop::AwaitingCallback);
        window.frame_callback_fired(signal_at.checked_sub(Duration::from_millis(5)));
        window.scheduled_frame_fired();
        assert_eq!(*frame_times.borrow(), [Some(signal_at); 2]);
        assert_eq!(platform.frame_time(), None);
    }

    /// Mounts a one-shot animation and a spring once the keyboard is in use.
    struct KeyboardMotion {
        one_shot: Rc<RefCell<Vec<f32>>>,
        spring: Rc<RefCell<Vec<Pixels>>>,
    }

    impl gpui::Render for KeyboardMotion {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{AnimationExt as _, ParentElement as _, Styled as _};

            if !window.last_input_was_keyboard() {
                return gpui::div();
            }
            let one_shot = self.one_shot.clone();
            let spring = self.spring.clone();
            gpui::div()
                .child(gpui::div().with_animation(
                    "one-shot",
                    gpui::Animation::new(Duration::from_millis(200)),
                    move |this, progress| {
                        one_shot.borrow_mut().push(progress);
                        this
                    },
                ))
                .child(
                    gpui::div().with_spring(
                        "spring",
                        gpui::SpringAnimation::new(gpui::SpringConfig::new(100.0, 10.0, 1.0))
                            .to(px(100.0))
                            .from(px(0.0)),
                        move |this, position| {
                            spring.borrow_mut().push(position);
                            this.left(position)
                        },
                    ),
                )
        }
    }

    #[gpui::test]
    fn motion_mounted_by_input_after_an_idle_second_starts_at_the_input(
        cx: &mut gpui::TestAppContext,
    ) {
        let (window, _source) = frame_test_window(cx);
        let platform = platform_window(&window);
        let one_shot = Rc::new(RefCell::new(Vec::new()));
        let spring = Rc::new(RefCell::new(Vec::new()));
        let view = cx.add_window(|_, _| KeyboardMotion {
            one_shot: one_shot.clone(),
            spring: spring.clone(),
        });

        // Deliver this Wayland window's frames, input and frame time to the GPUI window.
        window.callbacks.borrow_mut().request_frame = Some(Box::new({
            let gpui_window = cx
                .platform()
                .window(view.into())
                .expect("open simulated window");
            let platform = platform.clone();
            move |options| {
                gpui_window.set_frame_time(platform.frame_time());
                gpui_window.simulate_frame_request(RequestFrameOptions {
                    // Exempt from the inactive window throttle, which runs on real time.
                    require_presentation: true,
                    ..options
                });
            }
        }));
        window.callbacks.borrow_mut().input = Some(Box::new({
            let gpui_window = cx
                .platform()
                .window(view.into())
                .expect("open simulated window");
            move |input, _| {
                gpui_window.set_frame_time(platform.frame_time());
                gpui::DispatchEventResult {
                    propagate: !gpui_window.simulate_input(input),
                    ..Default::default()
                }
            }
        }));
        let run_frame = |at| {
            window.frame_loop.set(FrameLoop::AwaitingCallback);
            window.frame_callback_fired(Some(at));
            window.scheduled_frame_fired();
            assert_eq!(window.frame_loop.get(), FrameLoop::Parked);
        };

        window.handle_input(PlatformInput::MouseMove(gpui::MouseMoveEvent::default()));
        run_frame(cx.executor().now());
        assert!(one_shot.borrow().is_empty());

        cx.advance_clock(Duration::from_secs(1));
        window.handle_input(PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("down").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }));
        assert_eq!(one_shot.borrow().last(), Some(&0.0));
        assert_eq!(spring.borrow().last(), Some(&px(0.0)));

        cx.advance_clock(Duration::from_millis(16));
        run_frame(cx.executor().now());
        let progress = *one_shot.borrow().last().unwrap();
        let position = *spring.borrow().last().unwrap();
        assert!(
            progress > 0.0 && progress < 0.1 && position > px(0.0) && position < px(5.0),
            "16 ms after the input the one-shot is at {progress} and the spring at {position:?}"
        );
    }

    #[gpui::test]
    fn a_present_never_waits_on_a_callback_an_earlier_commit_carried(
        cx: &mut gpui::TestAppContext,
    ) {
        let (window, _source) = frame_test_window(cx);
        let mut state = window.state.borrow_mut();
        let committed = |state: &WaylandWindowState| {
            state
                .pending_frame_callback
                .as_ref()
                .map(|pending| pending.committed)
        };

        state.pending_frame_callback = None;
        state.request_frame_callback();
        assert_eq!(committed(&state), Some(false));
        // A failed present commits nothing, so its callback still rides the next present.
        state.request_frame_callback();
        assert_eq!(committed(&state), Some(false));

        // An input region commits the surface in between and takes the callback with it.
        state.commit_surface();
        assert_eq!(committed(&state), Some(true));
        state.request_frame_callback();
        assert_eq!(committed(&state), Some(false));
    }

    #[test]
    fn a_window_starts_at_the_scale_its_outputs_agree_on() {
        assert_eq!(initial_scale(Some(2), true, true), 2.0);
        assert_eq!(initial_scale(Some(2), false, false), 2.0);
        assert_eq!(initial_scale(Some(1), true, true), 1.0);
        assert_eq!(initial_scale(None, true, true), 1.0);
        assert_eq!(
            initial_scale(Some(2), true, false),
            1.0,
            "nothing would shrink the buffer"
        );
    }

    #[gpui::test]
    fn a_repeated_decoration_configure_changes_nothing(cx: &mut gpui::TestAppContext) {
        let (window, _source) = frame_test_window(cx);
        let changes = Rc::new(Cell::new(0));
        window.callbacks.borrow_mut().appearance_changed = Some(Box::new({
            let changes = changes.clone();
            move || changes.set(changes.get() + 1)
        }));
        let configure = |mode| {
            window.handle_toplevel_decoration_event(
                zxdg_toplevel_decoration_v1::Event::Configure {
                    mode: WEnum::Value(mode),
                },
            );
            changes.get()
        };
        assert_eq!(configure(zxdg_toplevel_decoration_v1::Mode::ClientSide), 0);
        assert!(!window.state.borrow().redraw_requested);
        assert_eq!(configure(zxdg_toplevel_decoration_v1::Mode::ServerSide), 1);
        assert!(window.state.borrow().redraw_requested);
        assert_eq!(configure(zxdg_toplevel_decoration_v1::Mode::ServerSide), 1);
        assert_eq!(configure(zxdg_toplevel_decoration_v1::Mode::ClientSide), 2);
    }

    #[gpui::test]
    fn parked_hover_wakes_failed_present_retry(cx: &mut gpui::TestAppContext) {
        let (window, _source) = frame_test_window(cx);
        let failures = PresentFailures(COMPOSITOR_PACED_FAILURES + 1);
        window.frame_loop.set(FrameLoop::RetryScheduled);
        window.retry_wait.set(PRESENT_RETRY_CAP);
        {
            let mut state = window.state.borrow_mut();
            state.presentation = PresentationState::RetryAfterPresent;
            state.present_failures = failures;
            state.last_present_failure = Some(Instant::now() - DEMAND_RETRY_AFTER);
        }

        window.frame_callback_fired(None);
        assert_eq!(window.frame_loop.get(), FrameLoop::RetryScheduled);
        dispatch_pointer_motion(&window, None);

        assert_eq!(window.frame_loop.get(), FrameLoop::Scheduled);
        assert_eq!(window.state.borrow().present_failures, failures);
        assert!(!retry_timer_is_current(
            window.frame_loop.get(),
            window.retry_token.get(),
            0,
        ));
        assert_eq!(window.retry_token.get(), 1);
    }

    fn deferred(size: Option<Size<Pixels>>, serial: Option<u32>) -> DeferredConfigure {
        DeferredConfigure { size, serial }
    }

    #[test]
    fn frame_applies_the_last_throttled_resize_once() {
        let mut throttle = ResizeThrottle::default();
        let first = size(px(640.0), px(480.0));
        let second = size(px(700.0), px(500.0));
        let last = size(px(720.0), px(550.0));
        assert_eq!(
            throttle.configure(1, true, Some(first)),
            ConfigureResize::Apply(Some(first))
        );
        assert_eq!(
            throttle.configure(2, true, Some(second)),
            ConfigureResize::Deferred
        );
        assert_eq!(
            throttle.configure(3, true, Some(last)),
            ConfigureResize::Deferred
        );
        assert_eq!(throttle.begin_frame(), deferred(Some(last), Some(3)));
        assert_eq!(throttle.begin_frame(), DeferredConfigure::default());
        assert_eq!(
            throttle.configure(4, true, Some(second)),
            ConfigureResize::Apply(Some(second))
        );
        assert_eq!(
            throttle.configure(5, true, Some(last)),
            ConfigureResize::Deferred
        );
        assert_eq!(
            throttle.configure(6, false, None),
            ConfigureResize::Apply(Some(last))
        );
        assert_eq!(throttle.begin_frame(), DeferredConfigure::default());
    }

    #[test]
    fn first_and_non_interactive_configures_ack_at_once() {
        let mut throttle = ResizeThrottle::default();
        let mapped = size(px(800.0), px(600.0));
        assert_eq!(
            throttle.configure(1, false, Some(mapped)),
            ConfigureResize::Apply(Some(mapped))
        );
        assert_eq!(throttle.pending_serial, None);
        // A state-only change outside a drag carries no size and still applies now.
        assert_eq!(
            throttle.configure(2, false, None),
            ConfigureResize::Apply(None)
        );
        assert_eq!(throttle.pending_serial, None);
        assert_eq!(throttle.begin_frame(), DeferredConfigure::default());
    }

    #[test]
    fn deferred_configures_hold_the_newest_serial_for_the_frame() {
        let mut throttle = ResizeThrottle::default();
        let start = size(px(640.0), px(480.0));
        let next = size(px(660.0), px(490.0));
        assert_eq!(
            throttle.configure(10, true, Some(start)),
            ConfigureResize::Apply(Some(start))
        );
        assert_eq!(throttle.pending_serial, None);
        assert_eq!(
            throttle.configure(11, true, Some(next)),
            ConfigureResize::Deferred
        );
        assert_eq!(throttle.pending_serial, Some(11));
        // A sizeless state change mid drag keeps the size and supersedes the serial.
        assert_eq!(
            throttle.configure(12, true, None),
            ConfigureResize::Deferred
        );
        assert_eq!(throttle.pending_serial, Some(12));
        assert_eq!(throttle.begin_frame(), deferred(Some(next), Some(12)));
        assert_eq!(throttle.pending_serial, None);
        assert_eq!(throttle.begin_frame(), DeferredConfigure::default());
    }

    #[test]
    fn deferred_serial_without_a_size_is_kept_for_begin_frame() {
        let mut throttle = ResizeThrottle::default();
        assert_eq!(
            throttle.configure(20, true, None),
            ConfigureResize::Apply(None)
        );
        assert_eq!(
            throttle.configure(21, true, None),
            ConfigureResize::Deferred
        );
        assert_eq!(throttle.begin_frame(), deferred(None, Some(21)));
    }

    #[gpui::test]
    fn frame_applies_and_acks_deferred_configure(cx: &mut gpui::TestAppContext) {
        let (window, _source) = frame_test_window(cx);
        let resizing_states = (xdg_toplevel::State::Resizing as u32)
            .to_ne_bytes()
            .to_vec();
        let acked = |window: &WaylandWindowStatePtr| -> Vec<u32> {
            match &window.state.borrow().surface_state {
                WaylandSurfaceState::Xdg(xdg) => xdg.acked_serials.borrow().clone(),
                _ => Vec::new(),
            }
        };
        let resize_log = Rc::new(RefCell::new(Vec::<(Size<Pixels>, Vec<u32>)>::new()));
        window.callbacks.borrow_mut().resize = Some(Box::new({
            let window = window.clone();
            let resize_log = resize_log.clone();
            move |size, _| {
                resize_log.borrow_mut().push((size, acked(&window)));
            }
        }));

        // First interactive configure applies and acks immediately.
        window.handle_toplevel_event(xdg_toplevel::Event::Configure {
            width: 640,
            height: 480,
            states: resizing_states.clone(),
        });
        window.handle_xdg_surface_event(xdg_surface::Event::Configure { serial: 10 });
        assert_eq!(
            window.state.borrow().bounds.size,
            size(px(640.0), px(480.0))
        );
        assert_eq!(window.state.borrow().resize_throttle.pending_serial, None);
        assert_eq!(acked(&window), vec![10]);

        // Second configure during the same drag is deferred until frame().
        window.handle_toplevel_event(xdg_toplevel::Event::Configure {
            width: 720,
            height: 540,
            states: resizing_states.clone(),
        });
        window.handle_xdg_surface_event(xdg_surface::Event::Configure { serial: 11 });
        assert_eq!(
            window.state.borrow().bounds.size,
            size(px(640.0), px(480.0))
        );
        assert_eq!(
            window.state.borrow().resize_throttle.pending_serial,
            Some(11)
        );
        assert_eq!(acked(&window), vec![10]);

        // Running frame() applies the deferred size before acking serial 11.
        window.frame(None, FrameRequestSource::LocalSchedule);
        assert_eq!(
            window.state.borrow().bounds.size,
            size(px(720.0), px(540.0))
        );
        assert_eq!(window.state.borrow().resize_throttle.pending_serial, None);
        assert_eq!(acked(&window), vec![10, 11]);
        assert_eq!(
            resize_log.borrow().as_slice(),
            &[
                (size(px(640.0), px(480.0)), vec![]),
                (size(px(720.0), px(540.0)), vec![10]),
            ]
        );

        // Next configure opens a new drag slot; a second sizeless configure defers until frame().
        window.handle_toplevel_event(xdg_toplevel::Event::Configure {
            width: 740,
            height: 560,
            states: resizing_states.clone(),
        });
        window.handle_xdg_surface_event(xdg_surface::Event::Configure { serial: 12 });
        assert_eq!(acked(&window), vec![10, 11, 12]);

        window.handle_toplevel_event(xdg_toplevel::Event::Configure {
            width: 0,
            height: 0,
            states: resizing_states,
        });
        window.handle_xdg_surface_event(xdg_surface::Event::Configure { serial: 13 });
        assert_eq!(
            window.state.borrow().resize_throttle.pending_serial,
            Some(13)
        );
        assert_eq!(acked(&window), vec![10, 11, 12]);

        window.frame(None, FrameRequestSource::LocalSchedule);
        assert_eq!(window.state.borrow().resize_throttle.pending_serial, None);
        assert_eq!(acked(&window), vec![10, 11, 12, 13]);
    }

    #[test]
    fn an_applied_configure_drops_the_superseded_deferred_serial() {
        let mut throttle = ResizeThrottle::default();
        let start = size(px(640.0), px(480.0));
        let held = size(px(650.0), px(485.0));
        let end = size(px(700.0), px(520.0));
        assert_eq!(
            throttle.configure(30, true, Some(start)),
            ConfigureResize::Apply(Some(start))
        );
        assert_eq!(
            throttle.configure(31, true, Some(held)),
            ConfigureResize::Deferred
        );
        // The drag ends before a frame: serial 32 is acked now and covers 31.
        assert_eq!(
            throttle.configure(32, false, Some(end)),
            ConfigureResize::Apply(Some(end))
        );
        assert_eq!(throttle.pending_serial, None);
        assert_eq!(throttle.begin_frame(), DeferredConfigure::default());
    }
}

pub(crate) struct WaylandWindow(pub WaylandWindowStatePtr);
pub(crate) enum ImeInput {
    Apply(super::ime::ImeBatch),
    InsertText(String),
    CommitOnPointerPress(String),
    SetMarkedText(String, Option<Range<usize>>),
    UnmarkText,
    DeleteText,
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        self.0.frame_loop.set(FrameLoop::Parked);

        let mut state = self.0.state.borrow_mut();
        let surface_id = state.surface.id();

        if let Some(parent) = state.parent.as_ref() {
            parent.state.borrow_mut().children.remove(&surface_id);
        }

        let client = state.client.clone();

        state.renderer.take();

        // Destroy blur first, this has no dependencies.
        if let Some(blur) = &state.kde_blur {
            blur.release();
        }

        // Destroy background effects, this has no dependencies.
        if let Some(background_effects) = &state.background_effects {
            background_effects.destroy();
        }

        // Decorations must be destroyed before the xdg state.
        // See https://wayland.app/protocols/xdg-decoration-unstable-v1#zxdg_toplevel_decoration_v1
        if let Some(decoration) = &state.surface_state.decoration() {
            decoration.destroy();
        }

        // Surface state might contain xdg_toplevel/xdg_surface which can be destroyed now that
        // decorations are gone. layer_surface has no dependencies.
        state.surface_state.destroy();

        // Viewport must be destroyed before the wl_surface.
        // See https://wayland.app/protocols/viewporter#wp_viewport
        if let Some(viewport) = &state.viewport {
            viewport.destroy();
        }

        // The wl_surface itself should always be destroyed last.
        state.surface.destroy();

        client.drop_window(&surface_id);
        let state_ptr = self.0.clone();
        state
            .globals
            .executor
            .spawn(async move {
                state_ptr.close();
            })
            .detach();
        drop(state);
    }
}

impl WaylandWindow {
    fn borrow(&self) -> Ref<'_, WaylandWindowState> {
        self.0.state.borrow()
    }

    fn borrow_mut(&self) -> RefMut<'_, WaylandWindowState> {
        self.0.state.borrow_mut()
    }

    pub fn new(
        handle: AnyWindowHandle,
        globals: Globals,
        gpu_context: gpui_renderer_wgpu::GpuContext,
        compositor_gpu: Option<CompositorGpuHint>,
        client: WaylandClientStatePtr,
        params: WindowParams,
        appearance: WindowAppearance,
        parent: Option<WaylandWindowStatePtr>,
        popup_grab: Option<(u32, wl_seat::WlSeat)>,
        target_output: Option<wl_output::WlOutput>,
        output_scale: Option<i32>,
    ) -> anyhow::Result<(Self, ObjectId)> {
        let surface = globals.compositor.create_surface(&globals.qh, ());
        let surface_state = WaylandSurfaceState::new(
            &surface,
            &globals,
            &params,
            parent.clone(),
            popup_grab,
            target_output,
        )?;

        if let Some(fractional_scale_manager) = globals.fractional_scale_manager.as_ref() {
            fractional_scale_manager.get_fractional_scale(&surface, &globals.qh, surface.id());
        }

        let viewport = globals
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, &globals.qh, ()));

        let frame_ping = globals.frame_ping.clone();
        let this = Self(WaylandWindowStatePtr {
            state: Rc::new(RefCell::new(WaylandWindowState::new(
                handle,
                surface.clone(),
                surface_state,
                appearance,
                viewport,
                client,
                globals,
                gpu_context,
                compositor_gpu,
                params,
                parent,
                output_scale,
            ))),
            callbacks: Rc::new(RefCell::new(Callbacks::default())),
            gpu_completion: Rc::new(GpuCompletionCallback::default()),
            frame_loop: Rc::new(Cell::new(FrameLoop::Unconfigured)),
            frame_ping,
            scheduled_frame_at: Rc::new(Cell::new(None)),
            retry_token: Rc::new(Cell::new(0)),
            retry_wait: Rc::new(Cell::new(Duration::ZERO)),
        });

        // WaylandWindowState::new already flushed the initial empty commit.

        Ok((this, surface.id()))
    }
}

impl WaylandWindowStatePtr {
    pub fn handle(&self) -> AnyWindowHandle {
        self.state.borrow().handle
    }

    pub fn surface(&self) -> wl_surface::WlSurface {
        self.state.borrow().surface.clone()
    }

    pub fn toplevel(&self) -> Option<xdg_toplevel::XdgToplevel> {
        self.state.borrow().surface_state.toplevel().cloned()
    }

    /// The `xdg_surface` backing this window, if it has one. Used to anchor child popups.
    pub fn xdg_surface(&self) -> Option<xdg_surface::XdgSurface> {
        self.state.borrow().surface_state.xdg_surface().cloned()
    }

    /// The layer-shell surface backing this window, if it is one. Used to anchor child popups.
    pub fn layer_surface(&self) -> Option<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1> {
        self.state.borrow().surface_state.layer_surface().cloned()
    }

    /// This window's xdg window geometry in surface-local coordinates. Child popup anchor
    /// rectangles are relative to it, while gpui coordinates are surface-local.
    pub fn window_geometry(&self) -> Bounds<Pixels> {
        let state = self.state.borrow();
        inset_by_tiling(
            state.bounds.map_origin(|_| px(0.0)),
            state.inset(),
            state.tiling,
        )
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.state, &other.state)
    }

    pub(super) fn weak_state(&self) -> std::rc::Weak<RefCell<WaylandWindowState>> {
        Rc::downgrade(&self.state)
    }

    pub(super) fn matches_weak(&self, weak: &std::rc::Weak<RefCell<WaylandWindowState>>) -> bool {
        weak.upgrade()
            .is_some_and(|expected| Rc::ptr_eq(&self.state, &expected))
    }

    pub fn add_child(&self, child: ObjectId, blocking: bool) {
        let mut state = self.state.borrow_mut();
        state.children.insert(child, blocking);
    }

    pub fn is_blocked(&self) -> bool {
        let state = self.state.borrow();
        state.children.values().any(|&blocking| blocking)
    }

    fn frame(&self, signal_at: Option<Instant>, signal_source: FrameRequestSource) {
        let scheduled = self.frame_loop.get();
        let client = self.state.borrow().client.clone();
        client.flush_hover_motion();
        // A hover listener can close this window or replace a failed present's retry.
        if self.frame_loop.get() != scheduled {
            return;
        }
        self.frame_loop.set(FrameLoop::Ticking);
        let mut state = self.state.borrow_mut();
        let timing = state.presented_frames.frame_timing();
        let clock_now = timing.map_or(Duration::ZERO, |_| monotonic());
        let callback_at = match signal_source {
            FrameRequestSource::NativeCallback => signal_at,
            FrameRequestSource::LocalSchedule => None,
        };
        let target = frame_target(
            timing,
            clock_now,
            Instant::now(),
            callback_at,
            state.last_frame_time,
        );
        state.last_frame_time = Some(target);
        state.frame_time = Some(target);
        // Resize can notify GPUI and re-enter the platform.
        let deferred = state.resize_throttle.begin_frame();
        if deferred != DeferredConfigure::default() {
            drop(state);
            if let Some(size) = deferred.size {
                self.apply_configure_size(size);
            }
            // Ack with the size and geometry this frame commits, never before them.
            if let Some(serial) = deferred.serial {
                self.state.borrow().surface_state.ack_configure(serial);
            }
            self.update_window_geometry();
            state = self.state.borrow_mut();
        }
        // GPUI may throttle this tick without calling draw, so leave the request
        // latched until a draw actually reaches the renderer.
        let force_render = state.redraw_requested;
        let require_presentation = state.presentation.requires_presentation();
        drop(state);

        let Some(mut request_frame_callback) = self.callbacks.borrow_mut().request_frame.take()
        else {
            self.state.borrow_mut().frame_time = None;
            self.frame_loop.set(FrameLoop::Parked);
            return;
        };
        request_frame_callback(RequestFrameOptions {
            bypass_inactive_throttling: false,
            force_render,
            require_presentation,
            signal_at: signal_at.and_then(|at| PlatformFrameSignal::capture(|| at)),
            signal_source,
        });
        self.callbacks
            .borrow_mut()
            .request_frame
            .get_or_insert(request_frame_callback);
        self.update_ime_enabled();

        self.complete_frame();
        // Input can draw before the next frame, and must not see this frame's time.
        self.state.borrow_mut().frame_time = None;
    }

    fn complete_frame(&self) {
        let mut state = self.state.borrow_mut();

        let frame_loop = self.frame_loop.get();
        if frame_loop == FrameLoop::AwaitingCallback {
            return;
        }

        if state.presentation.requires_presentation() {
            match present_retry(frame_loop, state.presentation, state.present_failures) {
                PresentRetry::Callback => {
                    if state.pending_frame_callback.is_none() {
                        state.request_frame_callback();
                    }
                    state.commit_surface();
                    self.frame_loop.set(FrameLoop::AwaitingCallback);
                }
                PresentRetry::Timer(wait) => self.schedule_retry(state, wait),
            }
            return;
        }

        if frame_loop == FrameLoop::RescheduleRequested || state.redraw_requested {
            let wait = redraw_retry_wait(state.present_failures);
            self.schedule_retry(state, wait);
            return;
        }

        self.frame_loop.set(FrameLoop::Parked);
    }

    /// Arms the one retry timer the loop waits on; an earlier one still pending no longer counts.
    fn schedule_retry(&self, state: RefMut<'_, WaylandWindowState>, wait: Duration) {
        self.frame_loop.set(FrameLoop::RetryScheduled);
        self.retry_wait.set(wait);
        let token = self.retry_token.get().wrapping_add(1);
        self.retry_token.set(token);
        let surface_id = state.surface.id();
        let client = state.client.clone();
        drop(state);
        client.schedule_frame_retry(&surface_id, wait, token);
    }

    /// The surface changed in a way that can end a failing present, so the next attempt runs now.
    pub fn retry_failed_present_now(&self) {
        self.restart_failed_present(RetryWake::Surface);
    }

    /// Another window of this client presented again after failing, which shows the device works.
    pub fn retry_failed_present_after_sibling(&self) {
        self.restart_failed_present(RetryWake::Sibling);
    }

    fn restart_failed_present(&self, wake: RetryWake) {
        let frame_loop = self.frame_loop.get();
        // Only these two states can hold a count that backed off, and no frame holds the state in either.
        if !matches!(frame_loop, FrameLoop::RetryScheduled | FrameLoop::Scheduled) {
            return;
        }
        let mut state = self.state.borrow_mut();
        let since_failure = state
            .last_present_failure
            .map_or(Duration::MAX, |at| at.elapsed());
        let armed = self.retry_wait.get();
        match retry_on_wake(
            wake,
            frame_loop,
            state.present_failures,
            since_failure,
            armed,
        ) {
            Some(WakeRetry::Now(failures)) => {
                state.present_failures = failures;
                drop(state);
                self.retry_token.set(self.retry_token.get().wrapping_add(1));
                self.frame_loop.set(FrameLoop::Parked);
                self.schedule_frame();
            }
            Some(WakeRetry::Recount(failures)) => state.present_failures = failures,
            Some(WakeRetry::At(after_failure)) => {
                self.schedule_retry(state, after_failure.saturating_sub(since_failure));
                self.retry_wait.set(after_failure);
            }
            None => {}
        }
    }

    /// Handles `callback` firing, unless a later present already asked for a callback of its own.
    pub fn frame_callback_done(
        &self,
        callback: &wl_callback::WlCallback,
        signal_at: Option<Instant>,
    ) {
        let superseded = self
            .state
            .borrow()
            .pending_frame_callback
            .as_ref()
            .is_some_and(|pending| pending.callback != *callback);
        if !superseded {
            self.frame_callback_fired(signal_at);
        }
    }

    fn frame_callback_fired(&self, signal_at: Option<Instant>) {
        // A surface commit can carry this callback while a retry timer owns the wakeup.
        self.state.borrow_mut().pending_frame_callback = None;
        if self.frame_loop.get() == FrameLoop::AwaitingCallback {
            self.schedule_native_frame(signal_at);
        }
    }

    fn schedule_native_frame(&self, signal_at: Option<Instant>) {
        self.frame_loop.set(self.frame_loop.get().schedule_native());
        self.scheduled_frame_at.set(signal_at);
        self.frame_ping.ping();
    }

    pub fn frame_feedback(
        &self,
        data: &FrameFeedbackData,
        feedback: FrameFeedback,
        clock_id: Option<u32>,
    ) {
        let (terminal, advanced) = {
            let mut state = self.state.borrow_mut();
            let terminal = state.presented_frames.terminal(data, feedback, clock_id);
            let advanced = terminal.is_some()
                && state
                    .presented_frames
                    .feedback(data.frame(), feedback, clock_id);
            (terminal, advanced)
        };
        if let Some(terminal) = terminal {
            run_frame_terminal(&self.callbacks, terminal);
        }
        if advanced {
            run_frame_presented(&self.callbacks);
        }
    }

    /// Delivers GPU completions the fence watcher queued; its ping lands here.
    fn deliver_gpu_completions(&self) {
        let (completions, lost) = match &self.state.borrow().renderer {
            Some(renderer) => renderer.drain_gpu_completions(),
            None => return,
        };
        if lost > 0 {
            log::debug!("dropped {lost} unretained GPU completions");
        }
        let callback = self.gpu_completion.callback.borrow().clone();
        if let Some(callback) = callback {
            for completion in completions {
                callback.borrow_mut()(completion);
            }
        }
    }

    pub fn scheduled_frame_fired(&self) {
        self.deliver_gpu_completions();
        if let Some(source) = self.frame_loop.get().scheduled_source() {
            let signal_at = self.scheduled_frame_at.take();
            // A local schedule is stamped when the frame turn starts, as display-driven signals are
            // on other platforms; a compositor callback keeps the time it fired.
            let signal_at = match source {
                FrameRequestSource::LocalSchedule => PlatformFrameSignal::capture(Instant::now),
                _ => signal_at,
            };
            self.frame(signal_at, source);
        }
    }

    pub fn retry_timer_fired(&self, signal_at: Instant, token: u64) {
        if retry_timer_is_current(self.frame_loop.get(), self.retry_token.get(), token) {
            self.frame(
                PlatformFrameSignal::capture(|| signal_at),
                FrameRequestSource::LocalSchedule,
            );
        }
    }

    pub fn is_configured(&self) -> bool {
        self.frame_loop.get() != FrameLoop::Unconfigured
    }

    pub fn schedule_frame(&self) {
        match self.frame_loop.get() {
            FrameLoop::Parked => {
                self.frame_loop.set(FrameLoop::Scheduled);
                self.frame_ping.ping();
            }
            FrameLoop::Ticking => {
                self.frame_loop.set(FrameLoop::RescheduleRequested);
            }
            // A wake is already armed: a ping or retry timer is in flight, or a
            // presented buffer guarantees a compositor frame callback.
            _ => {}
        }
    }

    pub(super) fn schedule_frame_for_demand(&self) {
        self.restart_failed_present(RetryWake::Demand);
        self.schedule_frame();
    }

    pub(super) fn request_redraw(&self) {
        self.state.borrow_mut().redraw_requested = true;
        self.schedule_frame();
    }

    fn update_ime_enabled(&self) {
        let mut state = self.state.borrow_mut();
        if !state.active {
            return;
        }
        let client = state.client.clone();
        let ime_enabled = if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            let accepts_text_input = input_handler.query_accepts_text_input();
            self.state.borrow_mut().input_handler = Some(input_handler);
            accepts_text_input
        } else {
            drop(state);
            false
        };
        if Some(ime_enabled) == client.ime_enabled() {
            return;
        }

        if ime_enabled {
            client.enable_ime();
        } else {
            client.disable_ime();
        }
    }

    pub fn handle_xdg_surface_event(&self, event: xdg_surface::Event) {
        if let xdg_surface::Event::Configure { serial } = event {
            {
                let mut state = self.state.borrow_mut();
                if let Some(window_controls) = state.in_progress_window_controls.take() {
                    state.window_controls = window_controls;

                    drop(state);
                    let mut callbacks = self.callbacks.borrow_mut();
                    if let Some(appearance_changed) = callbacks.appearance_changed.as_mut() {
                        appearance_changed();
                    }
                }
            }
            {
                let mut state = self.state.borrow_mut();

                if let Some(mut configure) = state.in_progress_configure.take() {
                    let was_maximized = state.maximized;
                    let fullscreen_changed = state.fullscreen != configure.fullscreen;
                    let mode_changed = fullscreen_changed || state.maximized != configure.maximized;
                    state.fullscreen = configure.fullscreen;
                    state.maximized = configure.maximized;
                    state.tiling = configure.tiling;
                    let visibility_changed = {
                        let state = &mut *state;
                        update_visibility(&mut state.visibility, configure.visibility, || {
                            // Not left to what the compositor kept while it was suspended.
                            if let Some(renderer) = &mut state.renderer {
                                renderer.invalidate_damage();
                            }
                        })
                    };
                    if !configure.fullscreen && !configure.maximized {
                        // Fall back to the saved outer size only when the compositor gave no
                        // complete geometry.
                        configure.size =
                            compute_outer_size(state.inset(), configure.size, state.tiling)
                                .or_else(|| was_maximized.then_some(state.window_bounds.size));
                    }
                    if configure.maximized || configure.fullscreen {
                        state.resize_throttle.pending = None;
                    }
                    // Limit interactive resizes to once per frame and keep the latest size.
                    let resize =
                        state
                            .resize_throttle
                            .configure(serial, configure.resizing, configure.size);
                    let resized = configure.size.is_some_and(|size| size != state.bounds.size);
                    drop(state);
                    if visibility_changed {
                        self.report_visibility(configure.visibility);
                    }
                    match resize {
                        ConfigureResize::Deferred => {
                            if fullscreen_changed {
                                self.notify_resize();
                            }
                            self.request_redraw();
                            return;
                        }
                        ConfigureResize::Apply(Some(size)) => self.apply_configure_size(size),
                        ConfigureResize::Apply(None) => {}
                    }
                    if fullscreen_changed {
                        self.notify_resize();
                    }
                    // Same-size mode changes skip the resize callback, so report them as a move.
                    if mode_changed && !resized && !fullscreen_changed {
                        let callback = self.callbacks.borrow_mut().moved.take();
                        if let Some(mut fun) = callback {
                            fun();
                            self.callbacks.borrow_mut().moved = Some(fun);
                        }
                    }
                }
            }
            {
                let mut state = self.state.borrow_mut();
                // Acking this serial covers any deferred one; a later ack of it would go backwards.
                state.resize_throttle.pending_serial = None;
                state.surface_state.ack_configure(serial);
            }
            self.update_window_geometry();

            update_window(self.state.borrow_mut());
            if self.frame_loop.get() == FrameLoop::Unconfigured {
                self.schedule_native_frame(None);
            } else {
                self.retry_failed_present_now();
                self.request_redraw();
            }
        }
    }

    fn apply_configure_size(&self, size: Size<Pixels>) {
        let mut state = self.state.borrow_mut();
        if !state.fullscreen && !state.maximized {
            state.window_bounds = Bounds {
                origin: Point::default(),
                size,
            };
        }
        drop(state);
        self.resize(size);
    }

    fn update_window_geometry(&self) {
        let geometry = self
            .window_geometry()
            .map(|v| f32::from(v) as i32)
            .map_size(|v| if v <= 0 { 1 } else { v });
        self.state.borrow().surface_state.set_geometry(
            geometry.origin.x,
            geometry.origin.y,
            geometry.size.width,
            geometry.size.height,
        );
    }

    pub fn handle_toplevel_decoration_event(&self, event: zxdg_toplevel_decoration_v1::Event) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            let decorations = match mode {
                WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ServerSide) => {
                    WindowDecorations::Server
                }
                WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ClientSide) => {
                    WindowDecorations::Client
                }
                WEnum::Value(_) => {
                    log::warn!("Unknown decoration mode");
                    return;
                }
                WEnum::Unknown(v) => {
                    log::warn!("Unknown decoration mode: {}", v);
                    return;
                }
            };
            // The compositor confirms the mode the window asked for, which it was opened with.
            if self.state.borrow().decorations == decorations {
                return;
            }
            let first_draw_waits =
                !self.is_configured() && self.state.borrow().first_draw_can_wait();
            self.state.borrow_mut().decorations = decorations;
            if first_draw_waits {
                // The first configure needs the inset that draw sets, now that it isn't zero.
                let callback = self.callbacks.borrow_mut().first_draw_needed.take();
                if let Some(mut fun) = callback {
                    fun();
                    self.callbacks.borrow_mut().first_draw_needed = Some(fun);
                }
            }
            let callback = self.callbacks.borrow_mut().appearance_changed.take();
            if let Some(mut fun) = callback {
                fun();
                self.callbacks.borrow_mut().appearance_changed = Some(fun);
            }
            update_window(self.state.borrow_mut());
            self.request_redraw();
        }
    }

    pub fn handle_fractional_scale_event(&self, event: wp_fractional_scale_v1::Event) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            self.rescale(scale as f32 / 120.0);
            self.request_redraw();
        }
    }

    pub fn handle_toplevel_event(&self, event: xdg_toplevel::Event) -> bool {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let size = if width == 0 || height == 0 {
                    None
                } else {
                    Some(size(px(width as f32), px(height as f32)))
                };

                let states = extract_states::<xdg_toplevel::State>(&states);

                let mut tiling = Tiling::default();
                let mut fullscreen = false;
                let mut maximized = false;
                let mut resizing = false;
                let mut visibility = WindowVisibility::Visible;

                for state in states {
                    match state {
                        xdg_toplevel::State::Maximized => {
                            maximized = true;
                        }
                        xdg_toplevel::State::Fullscreen => {
                            fullscreen = true;
                        }
                        xdg_toplevel::State::Resizing => resizing = true,
                        xdg_toplevel::State::Suspended => visibility = WindowVisibility::Hidden,
                        xdg_toplevel::State::TiledTop => {
                            tiling.top = true;
                        }
                        xdg_toplevel::State::TiledLeft => {
                            tiling.left = true;
                        }
                        xdg_toplevel::State::TiledRight => {
                            tiling.right = true;
                        }
                        xdg_toplevel::State::TiledBottom => {
                            tiling.bottom = true;
                        }
                        _ => {
                            // noop
                        }
                    }
                }

                if fullscreen || maximized {
                    tiling = Tiling::tiled();
                }

                let mut state = self.state.borrow_mut();
                state.in_progress_configure = Some(InProgressConfigure {
                    size,
                    fullscreen,
                    maximized,
                    resizing,
                    visibility,
                    tiling,
                });

                false
            }
            xdg_toplevel::Event::Close => {
                let mut cb = self.callbacks.borrow_mut();
                if let Some(mut should_close) = cb.should_close.take() {
                    let result = (should_close)();
                    cb.should_close = Some(should_close);
                    if result {
                        drop(cb);
                        self.close();
                    }
                    result
                } else {
                    true
                }
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                let mut window_controls = WindowControls {
                    maximize: false,
                    minimize: false,
                    fullscreen: false,
                    window_menu: false,
                };

                let states = extract_states::<xdg_toplevel::WmCapabilities>(&capabilities);

                for state in states {
                    match state {
                        xdg_toplevel::WmCapabilities::Maximize => {
                            window_controls.maximize = true;
                        }
                        xdg_toplevel::WmCapabilities::Minimize => {
                            window_controls.minimize = true;
                        }
                        xdg_toplevel::WmCapabilities::Fullscreen => {
                            window_controls.fullscreen = true;
                        }
                        xdg_toplevel::WmCapabilities::WindowMenu => {
                            window_controls.window_menu = true;
                        }
                        _ => {}
                    }
                }

                let mut state = self.state.borrow_mut();
                state.in_progress_window_controls = Some(window_controls);
                false
            }
            _ => false,
        }
    }

    pub fn handle_layersurface_event(&self, event: zwlr_layer_surface_v1::Event) -> bool {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                width,
                height,
                serial,
            } => {
                let size = if width == 0 || height == 0 {
                    None
                } else {
                    Some(size(px(width as f32), px(height as f32)))
                };

                let mut state = self.state.borrow_mut();
                state.in_progress_configure = Some(InProgressConfigure {
                    size,
                    fullscreen: false,
                    maximized: false,
                    resizing: false,
                    visibility: WindowVisibility::Visible,
                    tiling: Tiling::default(),
                });
                drop(state);

                // just do the same thing we'd do as an xdg_surface
                self.handle_xdg_surface_event(xdg_surface::Event::Configure { serial });

                false
            }
            zwlr_layer_surface_v1::Event::Closed => {
                // unlike xdg, we don't have a choice here: the surface is closing.
                true
            }
            _ => false,
        }
    }

    // Returns `true` if the popup should be closed.
    pub fn handle_popup_event(&self, event: xdg_popup::Event) -> bool {
        match event {
            // Only the size is needed, the position is the compositor's. The following
            // xdg_surface.configure applies the change.
            xdg_popup::Event::Configure { width, height, .. } => {
                let size = if width <= 0 || height <= 0 {
                    None
                } else {
                    Some(size(px(width as f32), px(height as f32)))
                };

                self.state.borrow_mut().in_progress_configure = Some(InProgressConfigure {
                    size,
                    fullscreen: false,
                    maximized: false,
                    resizing: false,
                    visibility: WindowVisibility::Visible,
                    tiling: Tiling::default(),
                });

                false
            }
            xdg_popup::Event::PopupDone => true,
            // Precedes the reposition's Configure, which does the work. The token is not needed.
            xdg_popup::Event::Repositioned { .. } => false,
            _ => false,
        }
    }

    #[allow(clippy::mutable_key_type)]
    pub fn handle_surface_event(
        &self,
        event: wl_surface::Event,
        outputs: FxHashMap<ObjectId, Output>,
    ) {
        let mut state = self.state.borrow_mut();

        match event {
            wl_surface::Event::Enter { output } => {
                let id = output.id();

                let Some(output) = outputs.get(&id) else {
                    return;
                };

                state.outputs.insert(id, output.clone());

                let previous_display = state.display.as_ref().map(|(id, _)| id.clone());
                let scale = state.primary_output_scale();
                let display_changed =
                    state.display.as_ref().map(|(id, _)| id) != previous_display.as_ref();
                state.update_subpixel_layout();

                // We use `PreferredBufferScale` instead to set the scale if it's available
                if state.surface.version() < wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE {
                    state.surface.set_buffer_scale(scale);
                    drop(state);
                    self.rescale(scale as f32);
                } else {
                    drop(state);
                }
                if display_changed {
                    self.report_display_changed();
                }
                self.retry_failed_present_now();
                self.request_redraw();
            }
            wl_surface::Event::Leave { output } => {
                state.outputs.remove(&output.id());

                let previous_display = state.display.as_ref().map(|(id, _)| id.clone());
                let scale = state.primary_output_scale();
                let display_changed =
                    state.display.as_ref().map(|(id, _)| id) != previous_display.as_ref();
                state.update_subpixel_layout();

                // We use `PreferredBufferScale` instead to set the scale if it's available
                if state.surface.version() < wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE {
                    state.surface.set_buffer_scale(scale);
                    drop(state);
                    self.rescale(scale as f32);
                } else {
                    drop(state);
                }
                if display_changed {
                    self.report_display_changed();
                }
                self.retry_failed_present_now();
                self.request_redraw();
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                // We use `WpFractionalScale` instead to set the scale if it's available
                if state.globals.fractional_scale_manager.is_none() {
                    state.surface.set_buffer_scale(factor);
                    drop(state);
                    self.rescale(factor as f32);
                    self.request_redraw();
                }
            }
            _ => {}
        }
    }

    pub fn handle_ime(&self, ime: ImeInput) {
        if self.is_blocked() {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            super::ime_context::handle(&mut input_handler, ime);
            self.state.borrow_mut().input_handler = Some(input_handler);
        }
    }

    pub fn get_ime_area(&self) -> Option<Bounds<Pixels>> {
        let mut state = self.state.borrow_mut();
        let mut bounds: Option<Bounds<Pixels>> = None;
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            bounds = input_handler.ime_candidate_bounds();
            self.state.borrow_mut().input_handler = Some(input_handler);
        }
        bounds
    }

    pub fn get_ime_context(&self) -> Option<super::ime_context::SurroundingText> {
        let mut state = self.state.borrow_mut();
        let mut handler = state.input_handler.take()?;
        drop(state);
        let context = super::ime_context::surrounding(&mut handler);
        self.state.borrow_mut().input_handler = Some(handler);
        context
    }

    pub fn set_size_and_scale(&self, size: Option<Size<Pixels>>, scale: Option<f32>) {
        let size = size.map(layer_shell_drawable_size);
        let (size, scale) = {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            if !opaque_region::update_size_and_scale(
                &mut state.bounds,
                &mut state.scale,
                size,
                scale,
                |surface_size| {
                    opaque_region::refresh(
                        &mut state.opaque_region,
                        &state.surface,
                        &state.globals.compositor,
                        &state.globals.qh,
                        surface_size,
                        state.background_appearance,
                        state.decorations,
                    );
                },
            ) {
                return;
            }
            let device_bounds = state.bounds.to_device_pixels(state.scale);
            if let Some(renderer) = &mut state.renderer {
                renderer.update_drawable_size(device_bounds.size);
            }
            (state.bounds.size, state.scale)
        };
        self.retry_failed_present_now();

        let callback = self.callbacks.borrow_mut().resize.take();
        if let Some(mut fun) = callback {
            fun(size, scale);
            self.callbacks.borrow_mut().resize = Some(fun);
        }

        let state = self.state.borrow_mut();
        if let Some(viewport) = &state.viewport {
            viewport.set_destination(f32::from(size.width) as i32, f32::from(size.height) as i32);
        }
        update_window(state);
    }

    fn notify_resize(&self) {
        let (size, scale) = {
            let state = self.state.borrow();
            (state.bounds.size, state.scale)
        };
        let callback = self.callbacks.borrow_mut().resize.take();
        if let Some(mut fun) = callback {
            fun(size, scale);
            self.callbacks.borrow_mut().resize = Some(fun);
        }
    }

    pub fn resize(&self, size: Size<Pixels>) {
        self.set_size_and_scale(Some(size), None);
    }

    pub fn rescale(&self, scale: f32) {
        self.set_size_and_scale(None, Some(scale));
    }

    pub fn close(&self) {
        let state = self.state.borrow();
        // Closing is deferred to a task, which can run after the client is dropped by a switch to
        // headless mode. The client's window map, and so any child window, is gone with it.
        let client = state.client.try_get_client();
        let children = state.children.keys().cloned().collect::<Vec<_>>();
        drop(state);

        if let Some(client) = client {
            for child in children {
                let mut client_state = client.borrow_mut();
                let window = get_window(&mut client_state, &child);
                drop(client_state);

                if let Some(child) = window {
                    child.close();
                }
            }
        }
        let mut callbacks = self.callbacks.borrow_mut();
        if let Some(fun) = callbacks.close.take() {
            fun()
        }
    }

    pub fn handle_input(&self, input: PlatformInput) -> gpui::DispatchEventResult {
        self.handle_input_with_timestamp(input, None)
    }

    pub fn handle_input_with_timestamp(
        &self,
        input: PlatformInput,
        timestamp_ms: Option<u32>,
    ) -> gpui::DispatchEventResult {
        self.restart_failed_present(RetryWake::Demand);
        let mut result = gpui::DispatchEventResult::default();
        // `FileDropEvent::Ended` is outbound drag lifecycle cleanup, not user interaction;
        // dropping it while a modal child blocks the source window would leak GPUI's platform drag.
        if self.is_blocked() && !matches!(input, PlatformInput::FileDrop(FileDropEvent::Ended)) {
            return result;
        }
        let callback = self.callbacks.borrow_mut().input.take();
        if let Some(mut fun) = callback {
            result = fun(input.clone(), timestamp_ms);
            self.callbacks.borrow_mut().input = Some(fun);
            if !result.propagate {
                return result;
            }
        }
        if let PlatformInput::KeyDown(event) = input
            && event.keystroke.modifiers.is_subset_of(&Modifiers::shift())
            && let Some(key_char) = &event.keystroke.key_char
        {
            let mut state = self.state.borrow_mut();
            if let Some(mut input_handler) = state.input_handler.take() {
                drop(state);
                input_handler.replace_text_in_range(None, key_char);
                self.state.borrow_mut().input_handler = Some(input_handler);
            }
        }
        result
    }

    pub fn set_focused(&self, focus: bool) {
        if !focus {
            let (client, surface) = {
                let state = self.state.borrow();
                (state.client.clone(), state.surface.id())
            };
            if client.try_get_client().is_some() {
                client.cancel_touch_for_surface(&surface);
            }
        }
        if self.state.borrow().active == focus {
            return;
        }
        self.state.borrow_mut().active = focus;
        self.retry_failed_present_now();
        let callback = self.callbacks.borrow_mut().active_status_change.take();
        if let Some(mut fun) = callback {
            fun(focus);
            self.callbacks.borrow_mut().active_status_change = Some(fun);
        }
        if let Some(adapter) = self.state.borrow_mut().accesskit_adapter.as_mut() {
            adapter.update_window_focus_state(focus);
        }
    }

    pub fn set_hovered(&self, change: gpui::PointerHoverChange) {
        let callback = self.callbacks.borrow_mut().hover_status_change.take();
        if let Some(mut fun) = callback {
            fun(change);
            self.callbacks.borrow_mut().hover_status_change = Some(fun);
        }
    }

    fn report_display_changed(&self) {
        let callback = self.callbacks.borrow_mut().display_changed.take();
        if let Some(mut callback) = callback {
            callback();
            self.callbacks.borrow_mut().display_changed = Some(callback);
        }
    }

    /// Updates the window's copy of an output it is on after the compositor
    /// changes the output's properties, such as its mode.
    pub fn handle_output_changed(&self, id: &ObjectId, output: &Output) {
        let mut state = self.state.borrow_mut();
        let Some(entered) = state.outputs.get_mut(id) else {
            return;
        };
        *entered = output.clone();
        if let Some((display_id, display)) = &mut state.display
            && display_id == id
        {
            *display = output.clone();
        }
    }

    fn report_visibility(&self, visibility: WindowVisibility) {
        let callback = self.callbacks.borrow_mut().visibility_change.take();
        if let Some(mut callback) = callback {
            callback(visibility);
            self.callbacks.borrow_mut().visibility_change = Some(callback);
        }
    }

    #[cfg_attr(not(feature = "xdg-portal"), allow(dead_code))]
    pub fn set_appearance(&mut self, appearance: WindowAppearance) {
        self.state.borrow_mut().appearance = appearance;

        let callback = self.callbacks.borrow_mut().appearance_changed.take();
        if let Some(mut fun) = callback {
            fun();
            self.callbacks.borrow_mut().appearance_changed = Some(fun);
        }
    }

    #[cfg_attr(not(feature = "xdg-portal"), allow(dead_code))]
    pub fn set_button_layout(&self) {
        let callback = self.callbacks.borrow_mut().button_layout_changed.take();
        if let Some(mut fun) = callback {
            fun();
            self.callbacks.borrow_mut().button_layout_changed = Some(fun);
        }
    }

    pub fn primary_output_scale(&self) -> i32 {
        self.state.borrow_mut().primary_output_scale()
    }
}

fn extract_states<'a, S: TryFrom<u32> + 'a>(states: &'a [u8]) -> impl Iterator<Item = S> + 'a
where
    <S as TryFrom<u32>>::Error: 'a,
{
    states
        .chunks_exact(4)
        .flat_map(TryInto::<[u8; 4]>::try_into)
        .map(u32::from_ne_bytes)
        .flat_map(S::try_from)
}

impl rwh::HasWindowHandle for WaylandWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let surface = self.0.surface().id().as_ptr() as *mut libc::c_void;
        let c_ptr = NonNull::new(surface).ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandWindowHandle::new(c_ptr);
        let raw_handle = rwh::RawWindowHandle::Wayland(handle);
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw_handle) })
    }
}

impl rwh::HasDisplayHandle for WaylandWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let display = self
            .0
            .surface()
            .backend()
            .upgrade()
            .ok_or(rwh::HandleError::Unavailable)?
            .display_ptr() as *mut libc::c_void;

        let c_ptr = NonNull::new(display).ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandDisplayHandle::new(c_ptr);
        let raw_handle = rwh::RawDisplayHandle::Wayland(handle);
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(raw_handle) })
    }
}

impl PlatformWindow for WaylandWindow {
    gpui::if_x11! {
        fn map_window(&mut self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.borrow().bounds
    }

    fn is_maximized(&self) -> bool {
        self.borrow().maximized
    }

    fn window_bounds(&self) -> WindowBounds {
        let state = self.borrow();
        if state.fullscreen {
            WindowBounds::Fullscreen(state.window_bounds)
        } else if state.maximized {
            WindowBounds::Maximized(state.window_bounds)
        } else {
            drop(state);
            WindowBounds::Windowed(self.bounds())
        }
    }

    fn inner_window_bounds(&self) -> WindowBounds {
        let state = self.borrow();
        if state.fullscreen {
            WindowBounds::Fullscreen(state.window_bounds)
        } else if state.maximized {
            WindowBounds::Maximized(state.window_bounds)
        } else {
            let inset = state.inset();
            drop(state);
            WindowBounds::Windowed(self.bounds().inset(inset))
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.borrow().bounds.size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        {
            let mut state = self.borrow_mut();
            if let Some(layer_surface) = state.surface_state.layer_surface() {
                let requested_size = layer_shell_protocol_size(size);
                layer_surface.set_size(requested_size.width, requested_size.height);
                // Wait for configure before changing the drawable size.
                state.commit_surface();
                return;
            }
        }

        let state = self.borrow();
        let state_ptr = self.0.clone();

        // A popup's placement is the compositor's, so a resize re-runs the positioner and the
        // configure reply drives the buffer resize. Before the first configure the popup is
        // unmapped and cannot reposition, but the initial positioner already carries the size.
        if matches!(state.surface_state, WaylandSurfaceState::Popup(_)) {
            if self.0.is_configured() {
                let parent_geometry = state
                    .parent
                    .as_ref()
                    .map(|parent| parent.window_geometry())
                    .unwrap_or_default();
                state
                    .surface_state
                    .reposition_popup(&state.globals, size, parent_geometry);
            }
            return;
        }

        // Keep window geometry consistent with configure handling. On Wayland, window geometry is
        // surface-local: resizing should not attempt to translate the window; the compositor
        // controls placement. We also account for client-side decoration insets and tiling.
        let window_geometry = inset_by_tiling(
            Bounds {
                origin: Point::default(),
                size,
            },
            state.inset(),
            state.tiling,
        )
        .map(|v| f32::from(v) as i32)
        .map_size(|v| if v <= 0 { 1 } else { v });

        state.surface_state.set_geometry(
            window_geometry.origin.x,
            window_geometry.origin.y,
            window_geometry.size.width,
            window_geometry.size.height,
        );

        state
            .globals
            .executor
            .spawn(async move { state_ptr.resize(size) })
            .detach();
    }

    fn scale_factor(&self) -> f32 {
        self.borrow().scale
    }

    fn appearance(&self) -> WindowAppearance {
        self.borrow().appearance
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let state = self.borrow();
        // The compositor only names the window's output after mapping it. With
        // one output the window can only be there, so don't wait for `enter`.
        let (id, display) = state
            .display
            .clone()
            .or_else(|| state.client.sole_output())?;
        Some(Rc::new(WaylandDisplay {
            id,
            name: display.name.clone(),
            bounds: display.bounds.to_pixels(state.scale),
            refresh_interval: display.refresh_interval,
        }))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.borrow()
            .client
            .get_client()
            .borrow()
            .mouse_location
            .unwrap_or_default()
    }

    fn modifiers(&self) -> Modifiers {
        self.borrow().client.get_client().borrow().modifiers
    }

    fn capslock(&self) -> Capslock {
        self.borrow().client.get_client().borrow().capslock
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.borrow_mut().input_handler.take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<Receiver<usize>> {
        None
    }

    fn activate(&self) {
        let state = self.borrow();
        if let (Some(activation), Some(app_id)) = (&state.globals.activation, state.app_id.clone())
        {
            let token = activation.get_activation_token(
                &state.globals.qh,
                PendingActivation::Window(state.surface.id()),
            );
            token.set_app_id(app_id);
            // Without a recent press the compositor won't grant focus, but still request a
            // token: KWin and Mutter mark the window as demanding attention and end their
            // launch feedback once the token is passed to `activate`.
            if let (Some(context), Some(seat)) = (
                state.client.activation_context(),
                state.client.current_seat(),
            ) {
                token.set_serial(context.serial.as_raw(), &seat);
                token.set_surface(&context.requesting_surface);
            } else {
                token.set_surface(&state.surface);
            }
            token.commit();
        }
    }

    fn request_attention(&self) {
        let state = self.borrow();
        if state.active {
            return;
        }
        // A token asked for with no press's serial, as `activate` does when there was
        // none: KWin and Mutter then mark the window as demanding attention instead of
        // giving it focus. A serial from a recent press could let it take focus away from
        // where the user is typing.
        if let Some(activation) = &state.globals.activation {
            let token = activation.get_activation_token(
                &state.globals.qh,
                PendingActivation::Window(state.surface.id()),
            );
            if let Some(app_id) = state.app_id.clone() {
                token.set_app_id(app_id);
            }
            token.set_surface(&state.surface);
            token.commit();
        }
    }

    fn is_active(&self) -> bool {
        self.borrow().active
    }

    fn visibility(&self) -> WindowVisibility {
        self.borrow().visibility
    }

    fn is_hovered(&self) -> bool {
        self.borrow().hovered
    }

    fn get_title(&self) -> String {
        self.borrow().title.clone()
    }

    fn set_title(&mut self, title: &str) {
        let mut state = self.borrow_mut();
        if let Some(toplevel) = state.surface_state.toplevel() {
            toplevel.set_title(title.to_string());
            title.clone_into(&mut state.title);
        }
    }

    fn set_app_id(&mut self, app_id: &str) {
        let mut state = self.borrow_mut();
        // GPUI repeats the ID the window was opened with, which the first commit already carried.
        if state.app_id.as_deref() == Some(app_id) {
            return;
        }
        if let Some(toplevel) = state.surface_state.toplevel() {
            toplevel.set_app_id(app_id.to_owned());
        }
        state.app_id = Some(app_id.to_owned());
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let mut state = self.borrow_mut();
        if state.background_appearance == background_appearance {
            return;
        }
        state.background_appearance = background_appearance;
        update_window(state);
        self.0.request_redraw();
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.borrow().background_appearance
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        let client = self.borrow().client.get_client();
        let state = client.borrow();
        state
            .gpu_context
            .borrow()
            .as_ref()
            .is_some_and(|ctx| ctx.supports_dual_source_blending())
    }

    fn minimize(&self) {
        if let Some(toplevel) = self.borrow().surface_state.toplevel() {
            toplevel.set_minimized();
        }
    }

    fn zoom(&self) {
        let state = self.borrow();
        if let Some(toplevel) = state.surface_state.toplevel() {
            if !state.maximized {
                toplevel.set_maximized();
            } else {
                toplevel.unset_maximized();
            }
        }
    }

    fn toggle_fullscreen(&self) {
        let state = self.borrow();
        if let Some(toplevel) = state.surface_state.toplevel() {
            if !state.fullscreen {
                toplevel.set_fullscreen(None);
            } else {
                toplevel.unset_fullscreen();
            }
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.borrow().fullscreen
    }

    fn applies_initial_window_bounds(&self) -> bool {
        matches!(self.borrow().surface_state, WaylandSurfaceState::Xdg(_))
    }

    fn finish_opening(&self) -> anyhow::Result<()> {
        self.borrow_mut().finish_renderer()
    }

    fn defers_first_draw(&self) -> bool {
        !self.0.is_configured() && self.borrow().first_draw_can_wait()
    }

    fn on_first_draw_needed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().first_draw_needed = Some(callback);
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, mut callback: Box<dyn FnMut(PlatformInput) -> gpui::DispatchEventResult>) {
        self.on_input_with_timestamp(Box::new(move |input, _| callback(input)));
    }

    fn on_input_with_timestamp(&self, callback: Box<gpui::TimestampedInputCallback>) {
        self.0.callbacks.borrow_mut().input = Some(callback);
    }

    fn frame_time(&self) -> Option<Instant> {
        self.borrow().frame_time
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.callbacks.borrow_mut().visibility_change = Some(callback);
    }

    fn on_hover_status_change(&self, mut callback: Box<dyn FnMut(bool)>) {
        self.on_pointer_hover_change(Box::new(move |change| {
            callback(matches!(change, gpui::PointerHoverChange::Entered(_)));
        }));
    }

    fn on_pointer_hover_change(&self, callback: Box<dyn FnMut(gpui::PointerHoverChange)>) {
        self.0.callbacks.borrow_mut().hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().moved = Some(callback);
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().display_changed = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.callbacks.borrow_mut().should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.callbacks.borrow_mut().close = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().appearance_changed = Some(callback);
    }

    fn on_button_layout_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().button_layout_changed = Some(callback);
    }

    fn draw(&self, scene: &Scene) -> gpui::DrawOutcome {
        self.submit_frame(scene).outcome()
    }

    fn trim_memory(&self, level: TrimLevel) {
        if let Some(renderer) = &mut self.borrow_mut().renderer {
            renderer.trim_memory(level);
        }
    }

    #[cfg(feature = "test-support")]
    fn render_to_image(&self, scene: &Scene) -> anyhow::Result<gpui::BgraImage> {
        use anyhow::Context as _;

        let mut state = self.borrow_mut();
        let background = state.background_appearance;
        state
            .renderer
            .as_mut()
            .context("the window's renderer was dropped")?
            .render_to_image(scene, background)
    }

    fn frame_feedback_supported(&self) -> bool {
        self.borrow().globals.presentation.is_some()
    }

    fn on_frame_terminal(&self, callback: Box<dyn FnMut(FrameTerminal)>) {
        self.0.callbacks.borrow_mut().frame_terminal = Some(Rc::new(RefCell::new(callback)));
    }

    fn gpu_completion_supported(&self) -> bool {
        self.frame_feedback_supported()
    }

    fn on_gpu_completion(&self, callback: Option<Box<dyn FnMut(GpuCompletion)>>) {
        let enabled = callback.is_some();
        *self.0.gpu_completion.callback.borrow_mut() =
            callback.map(|callback| Rc::new(RefCell::new(callback)));
        self.0.gpu_completion.enabled.set(enabled);
    }

    fn draw_with_feedback(&self, scene: &Scene) -> Option<u64> {
        self.submit_frame(scene).receipt()
    }

    fn submit_frame(&self, scene: &Scene) -> FrameSubmission {
        let mut guard = self.borrow_mut();
        let state = &mut *guard;
        let Some(renderer) = &mut state.renderer else {
            return FrameSubmission::Failed;
        };

        if renderer.device_lost() {
            let raw_window = RawWindow {
                window: state.surface.id().as_ptr().cast::<std::ffi::c_void>(),
                display: state
                    .surface
                    .backend()
                    .upgrade()
                    .unwrap()
                    .display_ptr()
                    .cast::<std::ffi::c_void>(),
            };
            match renderer.recover(&raw_window) {
                Ok(()) => {}
                Err(err) => {
                    log::warn!("GPU recovery failed, will retry on next frame: {err}");
                }
            }

            // The recovered device is only known good once it presents.
            state.present_failures.failed();
            state.last_present_failure = Some(Instant::now());
            state.redraw_requested = true;
            return FrameSubmission::Failed;
        }

        // Surface state changed during this GPUI tick is included in this presentation.
        state.redraw_requested = false;
        state.request_frame_callback();
        let Some(renderer) = &mut state.renderer else {
            return FrameSubmission::Failed;
        };
        // The present's commit carries this feedback; it counts only if the present succeeds.
        let frame_feedback = state.globals.presentation.as_ref().map(|presentation| {
            state.presented_frames.feedback_for_present(|| {
                presentation.feedback(
                    &state.surface,
                    &state.globals.qh,
                    FrameFeedbackData::new(state.surface.id()),
                )
            })
        });
        let presented = renderer.draw(scene);
        let receipt = state
            .presented_frames
            .finish_present(presented, frame_feedback);
        if let (true, Some(frame_id)) = (presented, receipt)
            && self.0.gpu_completion.enabled.get()
        {
            let ping = self.0.frame_ping.clone();
            renderer.track_gpu_completion(
                frame_id,
                monotonic(),
                FenceClock {
                    now: monotonic,
                    clock_id: libc::CLOCK_MONOTONIC as u32,
                },
                Arc::new(move || ping.ping()),
            );
        }
        let needs_redraw = renderer.needs_redraw();
        let mut recovered = None;
        if presented {
            state.frame_callback_committed();
            state.presentation = PresentationState::Presented;
            if state.present_failures.presented() {
                recovered = Some((state.client.clone(), state.surface.id()));
            }
            state.last_present_failure = None;
            self.0.frame_loop.set(FrameLoop::AwaitingCallback);
        } else {
            state.presentation = state.presentation.failed();
            state.present_failures.failed();
            state.last_present_failure = Some(Instant::now());
            self.0.frame_loop.set(FrameLoop::PresentationFailed);
        }

        if needs_redraw {
            state.redraw_requested = true;
        }
        drop(guard);
        if let Some((client, surface_id)) = recovered {
            client.retry_failed_presents_except(&surface_id);
        }
        if presented {
            FrameSubmission::Presented(receipt)
        } else {
            FrameSubmission::Failed
        }
    }

    fn schedule_frame(&self) {
        self.0.schedule_frame_for_demand();
    }

    fn presented_frames(&self) -> Option<PresentedFrames> {
        self.borrow().presented_frames.snapshot()
    }

    fn on_frame_presented(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().frame_presented = Some(callback);
    }

    fn sprite_atlas(&self) -> Rc<dyn PlatformAtlas> {
        match &self.borrow().renderer {
            Some(renderer) => renderer.sprite_atlas().clone(),
            // GPUI asks again after `finish_opening`, and paints nothing before it.
            None => Rc::new(HeadlessAtlas::default()),
        }
    }

    fn show_window_menu(&self, position: Point<Pixels>) {
        let state = self.borrow();
        let serial = state.client.get_serial(SerialKind::MousePress);
        if let (Some(toplevel), Some(seat)) =
            (state.surface_state.toplevel(), state.client.current_seat())
        {
            toplevel.show_window_menu(
                &seat,
                serial.as_raw(),
                f32::from(position.x) as i32,
                f32::from(position.y) as i32,
            );
        }
    }

    fn start_window_move(&self) {
        let state = self.borrow();
        let serial = state.client.get_serial(SerialKind::MousePress);
        if let (Some(toplevel), Some(seat)) =
            (state.surface_state.toplevel(), state.client.current_seat())
        {
            toplevel._move(&seat, serial.as_raw());
        }
    }

    fn can_start_external_drag(&self) -> bool {
        self.borrow().client.can_start_external_drag()
    }

    fn start_external_drag(&self, payload: &ExternalDragPayload) -> bool {
        let state = self.borrow();
        state.client.start_external_drag(&state.surface, payload)
    }

    fn start_keyboard_external_drag(&self, payload: &ExternalDragPayload) -> bool {
        let state = self.borrow();
        state
            .client
            .start_keyboard_external_drag(&state.surface, payload)
    }

    fn cancel_external_drag(&self) -> bool {
        let state = self.borrow();
        state.client.cancel_external_drag(&state.surface)
    }

    fn start_window_resize(&self, edge: gpui::ResizeEdge) {
        let state = self.borrow();
        if let (Some(toplevel), Some(seat)) =
            (state.surface_state.toplevel(), state.client.current_seat())
        {
            toplevel.resize(
                &seat,
                state.client.get_serial(SerialKind::MousePress).as_raw(),
                edge.to_xdg(),
            )
        }
    }

    fn set_exclusive_zone(&self, zone: Pixels) {
        let mut state = self.borrow_mut();
        if state
            .surface_state
            .set_exclusive_zone(f32::from(zone) as i32)
        {
            // Commit to apply it immediately, otherwise it only takes effect
            // on the next frame.
            state.commit_surface();
        }
    }

    fn set_exclusive_edge(&self, edge: Anchor) {
        let mut state = self.borrow_mut();
        if state.surface_state.set_exclusive_edge(edge) {
            // Commit to apply it immediately, otherwise it only takes effect
            // on the next frame.
            state.commit_surface();
        }
    }

    fn set_input_region(&self, region: Option<&[Bounds<Pixels>]>) {
        let mut state = self.borrow_mut();
        match region {
            // No region means the whole surface receives input.
            None => state.surface.set_input_region(None),
            // A region restricts input to its rectangles. An empty region
            // receives no input at all.
            Some(rects) => {
                let wl_region = state
                    .globals
                    .compositor
                    .create_region(&state.globals.qh, ());
                for rect in rects {
                    let rect = rect.map(|pixels| f32::from(pixels) as i32);
                    wl_region.add(
                        rect.origin.x,
                        rect.origin.y,
                        rect.size.width,
                        rect.size.height,
                    );
                }
                state.surface.set_input_region(Some(&wl_region));
                wl_region.destroy();
            }
        }

        // Commit so the new input region applies immediately. Otherwise it
        // waits for the next frame, which could be the very click we want to
        // allow passing through.
        state.commit_surface();
    }

    fn window_decorations(&self) -> Decorations {
        let state = self.borrow();
        match state.decorations {
            WindowDecorations::Server => Decorations::Server,
            WindowDecorations::Client => Decorations::Client {
                tiling: state.tiling,
            },
        }
    }

    fn request_decorations(&self, decorations: WindowDecorations) {
        let mut state = self.borrow_mut();
        let protocol = state.surface_state.decoration().is_some();
        let target = settled_decorations(protocol, decorations);
        if state.decorations == target {
            if !protocol && matches!(decorations, WindowDecorations::Server) {
                log::info!(
                    "Server-side decorations requested, but the Wayland server does not support them. Falling back to client-side decorations."
                );
            }
            return;
        }
        if let Some(decoration) = state.surface_state.decoration() {
            decoration.set_mode(decorations.to_xdg());
        } else if matches!(decorations, WindowDecorations::Server) {
            log::info!(
                "Server-side decorations requested, but the Wayland server does not support them. Falling back to client-side decorations."
            );
        }
        state.decorations = target;
        update_window(state);
        self.0.request_redraw();
    }

    fn window_controls(&self) -> WindowControls {
        self.borrow().window_controls
    }

    fn set_client_inset(&self, inset: Pixels) {
        let mut state = self.borrow_mut();
        if Some(inset) != state.client_inset {
            state.client_inset = Some(inset);
            update_window(state);
            self.0.request_redraw();
        }
    }

    fn set_client_corner_radii(&self, radii: Corners<Pixels>) {
        let mut state = self.borrow_mut();
        if radii != state.client_corner_radii {
            state.client_corner_radii = radii;
            update_window(state);
            self.0.request_redraw();
        }
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let (client, surface) = {
            let state = self.borrow();
            if !state.active {
                return;
            }
            (state.client.clone(), state.surface.id())
        };
        client.update_ime_position(surface, bounds);
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.borrow_mut().renderer_for_query()?.gpu_specs()
    }

    fn play_system_bell(&self) {
        let state = self.borrow();
        let surface = if state.surface_state.toplevel().is_some() {
            Some(&state.surface)
        } else {
            None
        };
        if let Some(bell) = state.globals.system_bell.as_ref() {
            bell.ring(surface);
        }
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let activation_handler = TrivialActivationHandler {
            callback: callbacks.activation,
        };
        let action_handler = TrivialActionHandler(callbacks.action);
        let deactivation_handler = TrivialDeactivationHandler {
            callback: callbacks.deactivation,
        };

        let adapter =
            accesskit_unix::Adapter::new(activation_handler, action_handler, deactivation_handler);

        self.borrow_mut().accesskit_adapter = Some(adapter);
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        let mut state = self.borrow_mut();
        if let Some(adapter) = state.accesskit_adapter.as_mut() {
            adapter.update_if_active(|| tree_update);
        }
    }

    fn a11y_update_window_bounds(&self) {
        // Wayland doesn't expose window position, so this is a no-op
    }
}

struct TrivialActivationHandler {
    callback: Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>,
}

impl accesskit::ActivationHandler for TrivialActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.callback)()
    }
}

struct TrivialActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for TrivialActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

struct TrivialDeactivationHandler {
    callback: Box<dyn Fn() + Send + 'static>,
}

impl accesskit::DeactivationHandler for TrivialDeactivationHandler {
    fn deactivate_accessibility(&mut self) {
        (self.callback)();
    }
}

fn add_rounded_rect(
    area: Bounds<i32>,
    radii: Corners<Pixels>,
    mut add_rectangle: impl FnMut(i32, i32, i32, i32),
) {
    if area.size.width <= 0 || area.size.height <= 0 {
        return;
    }

    let clamp_radius = |radius: Pixels| {
        radius
            .to_i32()
            .max(0)
            .min(area.size.width / 2)
            .min(area.size.height / 2)
    };
    let top_left = clamp_radius(radii.top_left);
    let top_right = clamp_radius(radii.top_right);
    let bottom_left = clamp_radius(radii.bottom_left);
    let bottom_right = clamp_radius(radii.bottom_right);

    let corner_inset = |radius: i32, row: i32| {
        if row >= radius {
            return 0;
        }
        let y = f64::from(radius) - (f64::from(row) + 0.5);
        let x = (f64::from(radius).powi(2) - y * y).sqrt();
        (f64::from(radius) - x - 0.5).ceil() as i32
    };

    for (left_radius, right_radius, bottom) in [
        (top_left, top_right, false),
        (bottom_left, bottom_right, true),
    ] {
        for row in 0..left_radius.max(right_radius) {
            let left_inset = corner_inset(left_radius, row);
            let right_inset = corner_inset(right_radius, row);
            let width = area.size.width - left_inset - right_inset;
            if width <= 0 {
                continue;
            }
            let y = if bottom {
                area.origin.y + area.size.height - row - 1
            } else {
                area.origin.y + row
            };
            add_rectangle(area.origin.x + left_inset, y, width, 1);
        }
    }

    let top_height = top_left.max(top_right);
    let bottom_height = bottom_left.max(bottom_right);
    let height = area.size.height - top_height - bottom_height;
    if height > 0 {
        add_rectangle(
            area.origin.x,
            area.origin.y + top_height,
            area.size.width,
            height,
        );
    }
}

#[cfg(test)]
mod rounded_rect_tests {
    use super::add_rounded_rect;
    use gpui::{Bounds, Corners, Pixels, point, px, size};

    fn rectangles(area: Bounds<i32>, radii: Corners<Pixels>) -> Vec<(i32, i32, i32, i32)> {
        let mut rectangles = Vec::new();
        add_rounded_rect(area, radii, |x, y, width, height| {
            rectangles.push((x, y, width, height));
        });
        rectangles
    }

    #[test]
    fn square_corners() {
        let area = Bounds::new(point(10, 20), size(8, 8));
        assert_eq!(rectangles(area, Corners::default()), vec![(10, 20, 8, 8)]);
    }

    #[test]
    fn independent_corners() {
        let area = Bounds::new(point(10, 20), size(8, 8));
        let radii = Corners {
            top_left: px(4.0),
            top_right: px(0.0),
            bottom_left: px(0.0),
            bottom_right: px(4.0),
        };
        assert_eq!(
            rectangles(area, radii),
            vec![
                (12, 20, 6, 1),
                (11, 21, 7, 1),
                (10, 22, 8, 1),
                (10, 23, 8, 1),
                (10, 27, 6, 1),
                (10, 26, 7, 1),
                (10, 25, 8, 1),
                (10, 24, 8, 1),
            ]
        );
    }

    #[test]
    fn clamps_radii() {
        let area = Bounds::new(point(10, 20), size(10, 6));
        assert_eq!(
            rectangles(area, Corners::all(px(100.0))),
            rectangles(area, Corners::all(px(3.0)))
        );
        assert_eq!(
            rectangles(area, Corners::all(px(-1.0))),
            rectangles(area, Corners::default())
        );
    }

    #[test]
    fn empty_area() {
        for dimensions in [size(0, 10), size(10, 0), size(-1, 10), size(10, -1)] {
            let area = Bounds::new(point(10, 20), dimensions);
            assert!(rectangles(area, Corners::all(px(4.0))).is_empty());
        }
    }
}

fn update_window(mut state: RefMut<WaylandWindowState>) {
    let opaque = !state.is_transparent();

    if let Some(renderer) = &mut state.renderer {
        renderer.update_transparency(!opaque);
    }

    // Client decorations include transparent shadows and antialiased corners, so only an opaque
    // window with server decorations promises the compositor an opaque region.
    state.refresh_opaque_region();

    // Prefer the ext-background-effect protocol, as it is DE agnostic and
    // replaces the deprecated kde-blur protocol, which is no longer supported
    // since KDE Plasma 6.7.
    // https://invent.kde.org/plasma/kwin/-/commit/7f9e0aa1cd2c2ab4fea1097800893b6f780089eb
    if let Some(ref background_effects_manager) = state.globals.background_effects_manager {
        if state.background_appearance == WindowBackgroundAppearance::Blurred {
            if state.background_effects.is_none() {
                log::debug!("Using ext-background-effect protocol");
                let background_effects = background_effects_manager.get_background_effect(
                    &state.surface,
                    &state.globals.qh,
                    (),
                );
                state.background_effects = Some(background_effects);
            }

            let area = inset_by_tiling(
                state.bounds.map_origin(|_| px(0.0)),
                state.inset(),
                state.tiling,
            )
            .map(|value| value.to_i32())
            .map_size(|value| value.max(0));
            let region = state
                .globals
                .compositor
                .create_region(&state.globals.qh, ());
            add_rounded_rect(area, state.client_corner_radii, |x, y, width, height| {
                region.add(x, y, width, height);
            });

            state
                .background_effects
                .as_ref()
                .unwrap()
                .set_blur_region(Some(&region));
            region.destroy();
        } else if let Some(background_effects) = state.background_effects.take() {
            background_effects.destroy();
        }
    } else if let Some(ref blur_manager) = state.globals.kde_blur_manager {
        if state.background_appearance == WindowBackgroundAppearance::Blurred {
            if state.kde_blur.is_none() {
                log::debug!("Using kde-blur protocol");
                let blur = blur_manager.create(&state.surface, &state.globals.qh, ());
                state.kde_blur = Some(blur);
            }
            state.kde_blur.as_ref().unwrap().commit();
        } else {
            blur_manager.unset(&state.surface);
            if let Some(b) = state.kde_blur.take() {
                b.release()
            }
        }
    }
}

pub(crate) trait WindowDecorationsExt {
    fn to_xdg(self) -> zxdg_toplevel_decoration_v1::Mode;
}

impl WindowDecorationsExt for WindowDecorations {
    fn to_xdg(self) -> zxdg_toplevel_decoration_v1::Mode {
        match self {
            WindowDecorations::Client => zxdg_toplevel_decoration_v1::Mode::ClientSide,
            WindowDecorations::Server => zxdg_toplevel_decoration_v1::Mode::ServerSide,
        }
    }
}

pub(crate) trait ResizeEdgeWaylandExt {
    fn to_xdg(self) -> xdg_toplevel::ResizeEdge;
}

impl ResizeEdgeWaylandExt for ResizeEdge {
    fn to_xdg(self) -> xdg_toplevel::ResizeEdge {
        match self {
            ResizeEdge::Top => xdg_toplevel::ResizeEdge::Top,
            ResizeEdge::TopRight => xdg_toplevel::ResizeEdge::TopRight,
            ResizeEdge::Right => xdg_toplevel::ResizeEdge::Right,
            ResizeEdge::BottomRight => xdg_toplevel::ResizeEdge::BottomRight,
            ResizeEdge::Bottom => xdg_toplevel::ResizeEdge::Bottom,
            ResizeEdge::BottomLeft => xdg_toplevel::ResizeEdge::BottomLeft,
            ResizeEdge::Left => xdg_toplevel::ResizeEdge::Left,
            ResizeEdge::TopLeft => xdg_toplevel::ResizeEdge::TopLeft,
        }
    }
}

/// The configuration event is in terms of the window geometry, which we are constantly
/// updating to account for the client decorations. But that's not the area we want to render
/// to, due to our intrusize CSD. So, here we calculate the 'actual' size, by adding back in the insets
fn compute_outer_size(
    inset: Pixels,
    new_size: Option<Size<Pixels>>,
    tiling: Tiling,
) -> Option<Size<Pixels>> {
    new_size.map(|mut new_size| {
        if !tiling.top {
            new_size.height += inset;
        }
        if !tiling.bottom {
            new_size.height += inset;
        }
        if !tiling.left {
            new_size.width += inset;
        }
        if !tiling.right {
            new_size.width += inset;
        }

        new_size
    })
}

fn inset_by_tiling(mut bounds: Bounds<Pixels>, inset: Pixels, tiling: Tiling) -> Bounds<Pixels> {
    if !tiling.top {
        bounds.origin.y += inset;
        bounds.size.height -= inset;
    }
    if !tiling.bottom {
        bounds.size.height -= inset;
    }
    if !tiling.left {
        bounds.origin.x += inset;
        bounds.size.width -= inset;
    }
    if !tiling.right {
        bounds.size.width -= inset;
    }

    bounds
}
