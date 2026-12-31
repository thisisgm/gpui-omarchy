use gpui::ClipboardKind;
use std::{fs::File, os::fd::OwnedFd};
#[path = "drag_icon.rs"]
mod drag_icon;
#[cfg(test)]
#[path = "external_drag_tests.rs"]
mod external_drag_tests;
#[path = "input_host.rs"]
mod input_host;
#[cfg(test)]
#[path = "seat_binding_tests.rs"]
mod seat_binding_tests;
#[path = "seat_host.rs"]
mod seat_host;
use drag_icon::DragIcon;

use std::{
    cell::{Cell, RefCell, RefMut},
    hash::Hash,
    os::{
        fd::{FromRawFd as _, RawFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use anyhow::Context as _;
#[cfg(feature = "xdg-portal")]
use ashpd::WindowIdentifier;
use calloop::{
    LoopHandle, RegistrationToken,
    ping::Ping,
    timer::{TimeoutAction, Timer},
};
use calloop_wayland_source::WaylandSource;
use gpui_util::{
    ResultExt as _,
    collections::{FxHashMap, FxHashSet as HashSet},
};
#[cfg(test)]
use http_client::Url;
use wayland_backend::client::ObjectId;
use wayland_backend::protocol::WEnum;
use wayland_client::event_created_child;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::{
    wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_output, wl_region,
};
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface, wl_touch,
    },
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1, ext_background_effect_surface_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1, zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::{
    self, ZwpPrimarySelectionOfferV1,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_source_v1,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ChangeCause, ContentHint, ContentPurpose,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1;
use wayland_protocols::{
    wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1},
    xdg::dialog::v1::client::xdg_wm_dialog_v1::{self, XdgWmDialogV1},
};
use wayland_protocols::{
    wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
};
use wayland_protocols_plasma::blur::client::{org_kde_kwin_blur, org_kde_kwin_blur_manager};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};
use xkbcommon::xkb::ffi::XKB_KEYMAP_FORMAT_TEXT_V1;
use xkbcommon::xkb::{self, KEYMAP_COMPILE_NO_FLAGS, Keycode};

use super::{
    click::ClickState,
    display::{WaylandDisplay, refresh_interval_from_millihertz},
    external_drag::{
        ActiveExternalDrag, DragEffects, DragSourceEvent, EXTERNAL_DRAG_FINISH_TIMEOUT,
        ExternalDragManager,
    },
    ime::{ImeCursorRectangle, ImeSession, TextInputRequests},
    ime_context::{Preedit, SurroundingText},
    ime_events::{self, ImeHost, ImeWindow},
    presentation::{FrameFeedback, FrameFeedbackData},
    scroll::ScrollFrame,
    touch::TouchState,
    touch_events,
    window::{ImeInput, WaylandWindowStatePtr},
};

#[cfg(feature = "xdg-portal")]
use crate::linux::xdg_desktop_portal::{Event as XDPEvent, XDPEventSource};
use crate::linux::{
    CancelledCompose, LinuxCommon, XkbKeyboardLayout, cancelled_compose, capslock_from_xkb,
    composes, cursor_style_to_icon_names, get_xkb_compose_state, keystroke_from_xkb,
    keystroke_underlying_dead_key, modifiers_from_xkb, new_xkb_context, open_uri_internal,
    prefers_character_input, reveal_path_internal,
    wayland::{
        clipboard::{Clipboard, DataOffer, DataSourceKind, ReadCompletion, SourceData},
        cursor::Cursor,
        serial::{ActivationContext, Serial, SerialKind, SerialTracker},
        to_shape,
        window::WaylandWindow,
    },
};
#[cfg(feature = "xdg-portal")]
use gpui::WindowButtonLayout;
use gpui::{
    AnyWindowHandle, Bounds, Capslock, CursorStyle, DevicePixels, ExternalDragPayload,
    FileDropEvent, ForegroundExecutor, GraphicalEnvironment, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MouseUpEvent, NavigationDirection, Pixels, PlatformDisplay, PlatformFrameSignal, PlatformInput,
    PlatformKeyboardLayout, PlatformWindow, Point, ScrollEvent, ScrollSource, Size, TouchPhase,
    WindowKind, WindowParams, point, px, size,
};
use gpui_renderer_wgpu::{CompositorGpuHint, GpuContext};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};

/// Used to convert evdev scancode to xkb scancode
const MIN_KEYCODE: u32 = 8;

const XDG_ACTIVATION_TOKEN_ENV_VAR: &str = "XDG_ACTIVATION_TOKEN";

/// Dispatches pending Wayland events and surfaces any stored backend error
/// (including `WaylandError::Protocol`) once the queue drains so `WaylandSource`
/// exits the event loop instead of spinning on a dead compositor socket.
fn dispatch_wayland_queue<D>(
    conn: &Connection,
    queue: &mut EventQueue<D>,
    state: &mut D,
) -> Result<usize, DispatchError> {
    let dispatched = queue.dispatch_pending(state)?;
    if dispatched == 0
        && let Some(err) = conn.backend().last_error()
    {
        return Err(DispatchError::Backend(err));
    }
    Ok(dispatched)
}

impl TextInputRequests for zwp_text_input_v3::ZwpTextInputV3 {
    fn request_enable(&self) {
        self.enable();
        self.set_content_type(ContentHint::None, ContentPurpose::Normal);
    }

    fn request_disable(&self) {
        self.disable();
    }

    fn request_surrounding_text(&self, text: String, cursor: i32, anchor: i32) {
        self.set_surrounding_text(text, cursor, anchor);
    }

    fn request_change_cause(&self, cause: ChangeCause) {
        self.set_text_change_cause(cause);
    }

    fn request_cursor_rectangle(&self, rectangle: ImeCursorRectangle) {
        self.set_cursor_rectangle(rectangle.x, rectangle.y, rectangle.width, rectangle.height);
    }

    fn request_commit(&self) {
        self.commit();
    }
}

impl super::drag_events::DropHost for WaylandClientStatePtr {
    type Offer = DataOffer<WlDataOffer>;
    type Window = WaylandWindowStatePtr;

    fn with_drag<R>(
        &self,
        f: impl FnOnce(&mut DragState, Modifiers, &Rc<RefCell<LinuxCommon>>) -> R,
    ) -> Option<R> {
        let client = self.0.upgrade()?;
        let mut state = client.borrow_mut();
        let common = state.common.clone();
        let modifiers = state.modifiers;
        Some(f(&mut state.drag, modifiers, &common))
    }

    fn handle(window: &Self::Window) -> AnyWindowHandle {
        window.handle()
    }

    fn input(window: &Self::Window, event: FileDropEvent) -> bool {
        window
            .handle_input(PlatformInput::FileDrop(event))
            .file_drop_accepted
    }
}

impl ImeHost for WaylandClientStatePtr {
    type Surface = ObjectId;
    type TextInput = zwp_text_input_v3::ZwpTextInputV3;
    type Window = WaylandWindowStatePtr;

    fn with_session<R>(
        &self,
        f: impl FnOnce(&mut ImeSession<ObjectId>, Option<&Self::TextInput>) -> R,
    ) -> R {
        let client = self.get_client();
        let mut state = client.borrow_mut();
        let state = &mut *state;
        f(&mut state.ime, state.text_input.as_ref())
    }

    fn window(&self, surface: &ObjectId) -> Option<WaylandWindowStatePtr> {
        get_window(&mut self.get_client().borrow_mut(), surface)
    }

    fn defer(&self, task: impl FnOnce(&Self) + 'static) {
        let this = self.clone();
        self.get_client()
            .borrow()
            .loop_handle
            .insert_idle(move |_| {
                if this.0.upgrade().is_some() {
                    task(&this);
                }
            });
    }
}

impl ImeWindow for WaylandWindowStatePtr {
    fn ime_input(&self, input: ImeInput) {
        self.handle_ime(input);
    }

    // IBus intercepts keys like `a`, which vim mode needs, so only ASCII reaches the keymap as a key.
    fn ime_key(&self, text: String) {
        self.handle_input(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::default(),
                key: text.clone(),
                key_char: Some(text),
                is_keypad: false,
                us_key: None,
            },
            is_held: false,
            prefer_character_input: false,
        }));
    }

    fn ime_area(&self) -> Option<Bounds<Pixels>> {
        self.get_ime_area()
    }

    fn ime_context(&self) -> Option<SurroundingText> {
        self.get_ime_context()
    }
}

/// Pacing for retry ticks: a fixed 60Hz interval. Retries only occur for throttled or
/// failed-present frames, so matching the output's actual refresh rate wouldn't be observable.
pub(super) const FRAME_RETRY_INTERVAL: Duration = Duration::from_micros(16_667);

pub(crate) fn take_startup_activation_token_from_environment() -> Option<String> {
    let token = std::env::var(XDG_ACTIVATION_TOKEN_ENV_VAR)
        .ok()
        .filter(|token| !token.is_empty());
    // Per the xdg-activation spec, so that programs we launch don't inherit the token.
    // SAFETY: only `StartupEnvironment::from_process` calls this, once, before `prewarm_gpu`, the platform or the app that asked for it starts a thread.
    unsafe { std::env::remove_var(XDG_ACTIVATION_TOKEN_ENV_VAR) };
    token
}

/// Takes the Wayland connection that `WAYLAND_SOCKET` hands to this process, as libwayland does.
pub(crate) fn take_wayland_socket_from_environment() -> Option<UnixStream> {
    const WAYLAND_SOCKET_ENV_VAR: &str = "WAYLAND_SOCKET";
    let value = std::env::var_os(WAYLAND_SOCKET_ENV_VAR)?;
    // Removed so that programs we launch don't inherit it, as libwayland does.
    // SAFETY: only `StartupEnvironment::from_process` calls this, once, before `prewarm_gpu`, the platform or the app that asked for it starts a thread.
    unsafe { std::env::remove_var(WAYLAND_SOCKET_ENV_VAR) };
    let Some(fd) = value
        .to_str()
        .and_then(|value| value.parse::<RawFd>().ok())
        .filter(|fd| *fd >= 0)
    else {
        log::error!("ignoring WAYLAND_SOCKET={value:?}, which is not a file descriptor");
        return None;
    };
    // SAFETY: the process that started us passes this descriptor for us to own. It is inherited
    // across exec, so mark it close-on-exec to keep it from programs we launch.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == -1 {
            log::error!(
                "ignoring WAYLAND_SOCKET={fd}: {}",
                std::io::Error::last_os_error()
            );
            return None;
        }
        Some(UnixStream::from_raw_fd(fd))
    }
}

#[derive(Clone)]
pub struct Globals {
    pub qh: QueueHandle<WaylandClientStatePtr>,
    pub activation: Option<xdg_activation_v1::XdgActivationV1>,
    pub compositor: wl_compositor::WlCompositor,
    pub cursor_shape_manager: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    pub data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub primary_selection_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    pub wm_base: xdg_wm_base::XdgWmBase,
    pub shm: wl_shm::WlShm,
    pub viewporter: Option<wp_viewporter::WpViewporter>,
    pub presentation: Option<wp_presentation::WpPresentation>,
    pub fractional_scale_manager:
        Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pub decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pub layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub kde_blur_manager: Option<org_kde_kwin_blur_manager::OrgKdeKwinBlurManager>,
    pub background_effects_manager:
        Option<ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>,
    pub text_input_manager: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    pub gesture_manager: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
    pub dialog: Option<xdg_wm_dialog_v1::XdgWmDialogV1>,
    pub system_bell: Option<xdg_system_bell_v1::XdgSystemBellV1>,
    pub executor: ForegroundExecutor,
    pub frame_ping: Ping,
}

impl Globals {
    fn new(
        globals: GlobalList,
        executor: ForegroundExecutor,
        qh: QueueHandle<WaylandClientStatePtr>,
        frame_ping: Ping,
    ) -> anyhow::Result<Self> {
        let dialog_v = XdgWmDialogV1::interface().version;
        Ok(Globals {
            activation: globals.bind(&qh, 1..=1, ()).ok(),
            compositor: globals
                .bind(
                    &qh,
                    wl_surface::REQ_SET_BUFFER_SCALE_SINCE
                        ..=wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE,
                    (),
                )
                .context("Wayland compositor does not provide a compatible wl_compositor")?,
            cursor_shape_manager: globals.bind(&qh, 1..=1, ()).ok(),
            data_device_manager: globals
                .bind(
                    &qh,
                    WL_DATA_DEVICE_MANAGER_VERSION..=WL_DATA_DEVICE_MANAGER_VERSION,
                    (),
                )
                .ok(),
            primary_selection_manager: globals.bind(&qh, 1..=1, ()).ok(),
            shm: globals
                .bind(&qh, 1..=1, ())
                .context("Wayland compositor does not provide wl_shm")?,
            // Accept any xdg_wm_base version up to 6, which added the `suspended`
            // toplevel state; older compositors bind at their own version.
            wm_base: globals
                .bind(&qh, 1..=6, ())
                .context("Wayland compositor does not provide xdg_wm_base")?,
            viewporter: globals.bind(&qh, 1..=1, ()).ok(),
            // Version 1 guarantees refresh == 0 on variable-refresh outputs.
            presentation: globals.bind(&qh, 1..=1, ()).ok(),
            fractional_scale_manager: globals.bind(&qh, 1..=1, ()).ok(),
            decoration_manager: globals.bind(&qh, 1..=1, ()).ok(),
            layer_shell: globals.bind(&qh, 1..=5, ()).ok(),
            kde_blur_manager: globals.bind(&qh, 1..=1, ()).ok(),
            background_effects_manager: globals.bind(&qh, 1..=1, ()).ok(),
            text_input_manager: globals.bind(&qh, 1..=1, ()).ok(),
            gesture_manager: globals.bind(&qh, 1..=3, ()).ok(),
            dialog: globals.bind(&qh, dialog_v..=dialog_v, ()).ok(),
            system_bell: globals.bind(&qh, 1..=1, ()).ok(),
            executor,
            qh,
            frame_ping,
        })
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Hash)]
pub struct InProgressOutput {
    name: Option<String>,
    scale: Option<i32>,
    position: Option<Point<DevicePixels>>,
    size: Option<Size<DevicePixels>>,
    subpixel: Option<wl_output::Subpixel>,
    refresh_interval: Option<Duration>,
}

impl InProgressOutput {
    fn complete(&self) -> Option<Output> {
        if let Some((position, size)) = self.position.zip(self.size) {
            let scale = self.scale.unwrap_or(1);
            Some(Output {
                name: self.name.clone(),
                scale,
                bounds: Bounds::new(position, size),
                subpixel: self.subpixel,
                refresh_interval: self.refresh_interval,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct Output {
    pub name: Option<String>,
    pub scale: i32,
    pub bounds: Bounds<DevicePixels>,
    pub subpixel: Option<wl_output::Subpixel>,
    pub refresh_interval: Option<Duration>,
}

#[derive(Default)]
struct HoverMotion(Option<MouseMoveEvent>);

impl HoverMotion {
    fn push(&mut self, event: MouseMoveEvent) {
        self.0 = Some(event);
    }

    fn take(&mut self) -> Option<MouseMoveEvent> {
        self.0.take()
    }
}

pub(crate) struct WaylandClientState {
    serial_tracker: SerialTracker,
    globals: Globals,
    pub gpu_context: GpuContext,
    pub compositor_gpu: Option<CompositorGpuHint>,
    wl_seat: wl_seat::WlSeat, // TODO: Multi seat support
    wl_seat_global: Option<u32>,
    wl_pointer: Option<wl_pointer::WlPointer>,
    wl_touch: Option<wl_touch::WlTouch>,
    touch: TouchState<ObjectId>,
    touch_cleared_hover: bool,
    pinch_gesture: Option<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1>,
    pinch_scale: f32,
    wl_keyboard: Option<wl_keyboard::WlKeyboard>,
    cursor_shape_device: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    data_device: Option<wl_data_device::WlDataDevice>,
    primary_selection: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    text_input: Option<zwp_text_input_v3::ZwpTextInputV3>,
    pre_edit_text: Option<String>,
    ime: ImeSession<ObjectId>,
    // Surface to Window mapping
    windows: FxHashMap<ObjectId, WaylandWindowStatePtr>,
    // Output to scale mapping
    outputs: FxHashMap<ObjectId, Output>,
    // Kept after each `done`, since outputs only resend the properties that
    // changed before the next one.
    in_progress_outputs: FxHashMap<ObjectId, InProgressOutput>,
    wl_outputs: FxHashMap<ObjectId, wl_output::WlOutput>,
    // Registry global names of the outputs, for `global_remove`.
    output_globals: FxHashMap<u32, ObjectId>,
    keyboard_layout: XkbKeyboardLayout,
    keymap_state: Option<xkb::State>,
    compose_state: Option<xkb::compose::State>,
    /// The compose table is read when the first key needs it, as compiling it would delay the first frame.
    compose_pending: bool,
    drag: DragState,
    external_drags: ExternalDragState,
    pending_drag_end: Rc<Cell<bool>>,
    retired_drag_icons: Vec<DragIcon>,
    click: ClickState,
    repeat: KeyRepeat,
    pub modifiers: Modifiers,
    pub capslock: Capslock,
    pub mouse_location: Option<Point<Pixels>>,
    vertical_modifier: f32,
    horizontal_modifier: f32,
    scroll_frame: ScrollFrame,
    enter_token: Option<()>,
    button_pressed: Option<MouseButton>,
    buttons_down: HashSet<u32>,
    hover_motion: HoverMotion,
    mouse_focused_window: Option<WaylandWindowStatePtr>,
    keyboard_focused_window: Option<WaylandWindowStatePtr>,
    loop_handle: LoopHandle<'static, ()>,
    cursor_style: Option<CursorStyle>,
    cursor_hidden_window: Option<WaylandWindowStatePtr>,
    clipboard: Clipboard,
    data_offers: Vec<DataOffer<WlDataOffer>>,
    primary_data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
    cursor: Cursor,
    startup_activation_token: Option<String>,
    /// The environment this connection was made in, without its activation token.
    graphical_environment: GraphicalEnvironment,
    /// Long-lived sources this client registered on the loop, removed when it drops.
    registrations: Vec<RegistrationToken>,
    pub common: Rc<RefCell<LinuxCommon>>,
    // The clockid_t of wp_presentation timestamps, sent once on bind.
    presentation_clock_id: Option<u32>,
}

type DragState = super::drag::DragState<DataOffer<WlDataOffer>, WaylandWindowStatePtr>;
type ExternalDragState = ExternalDragManager<
    wl_data_source::WlDataSource,
    DragIcon,
    WaylandWindowStatePtr,
    RegistrationToken,
>;

/// What lifted a native drag: a held left button, or a key with the pointer left where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragOrigin {
    Pointer,
    Keyboard,
}

/// A keyboard drag is Hyprland only: other compositors silently ignore a start_drag serial without a held button.
pub(crate) fn drag_serial(
    origin: DragOrigin,
    button: Option<MouseButton>,
    pointer_here: bool,
    keys_here: bool,
    busy: bool,
    hyprland: bool,
    serials: &SerialTracker,
) -> Option<u32> {
    if busy || !pointer_here {
        return None;
    }
    match origin {
        DragOrigin::Pointer => (button == Some(MouseButton::Left))
            .then(|| serials.get(SerialKind::MousePress).as_raw()),
        DragOrigin::Keyboard if hyprland && button.is_none() && keys_here => {
            serials.selection_serial().map(|serial| serial.as_raw())
        }
        DragOrigin::Keyboard => None,
    }
}

#[cfg(test)]
fn file_uri_list(paths: &gpui::FileDragPaths) -> String {
    paths
        .entries()
        .iter()
        .filter_map(|(path, _)| Url::from_file_path(path).ok())
        .fold(String::new(), |mut list, url| {
            list.push_str(url.as_str());
            list.push_str("\r\n");
            list
        })
}

pub(crate) struct KeyRepeat {
    characters_per_second: u32,
    delay: Duration,
    current_id: u64,
    current_keycode: Option<xkb::Keycode>,
}

impl KeyRepeat {
    /// Makes a pressed key the repeating one and returns the id its timer must match.
    ///
    /// A key the keymap doesn't repeat returns `None` and leaves the repeat of another held key
    /// alone, as the X server does.
    fn press(&mut self, keycode: xkb::Keycode, repeats: bool) -> Option<u64> {
        if !repeats {
            return None;
        }
        self.current_id += 1;
        self.current_keycode = Some(keycode);
        // The compositor sends a rate of zero to disable repeat.
        (self.characters_per_second > 0).then_some(self.current_id)
    }
}

pub(crate) enum PendingActivation {
    /// URI to open in the web browser.
    Uri(String),
    /// Path to open in the file explorer.
    Path(PathBuf),
    /// A window from ourselves to raise.
    Window(ObjectId),
}

impl WaylandClientState {
    fn bind_seat(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<WaylandClientStatePtr>,
    ) {
        let seat = registry.bind::<wl_seat::WlSeat, _, _>(name, version, qh, ());
        self.data_device = self
            .globals
            .data_device_manager
            .as_ref()
            .map(|manager| manager.get_data_device(&seat, qh, ()));
        self.primary_selection = self
            .globals
            .primary_selection_manager
            .as_ref()
            .map(|manager| manager.get_device(&seat, qh, ()));
        self.wl_seat = seat;
        self.wl_seat_global = Some(name);
    }

    fn load_pending_compose_table(&mut self) {
        if std::mem::take(&mut self.compose_pending) {
            self.compose_state = new_xkb_context()
                .log_err()
                .and_then(|context| get_xkb_compose_state(&context));
        }
    }

    fn clear_keyboard_composition(&mut self) {
        if let Some(compose) = self.compose_state.as_mut() {
            compose.reset();
        }
        self.pre_edit_text.take();
    }

    fn consume_startup_activation_token(&mut self, surface: &wl_surface::WlSurface) {
        let Some(startup_activation_token) = self.startup_activation_token.take() else {
            return;
        };
        let Some(activation) = self.globals.activation.as_ref() else {
            return;
        };
        activation.activate(startup_activation_token, surface);
    }
}

/// The scale every output has, or `None` when there is no output or they differ.
fn agreed_scale(scales: impl IntoIterator<Item = i32>) -> Option<i32> {
    let mut scales = scales.into_iter();
    let first = scales.next()?;
    scales.all(|scale| scale == first).then_some(first)
}

/// This struct is required to conform to Rust's orphan rules, so we can dispatch on the state but hand the
/// window to GPUI.
#[derive(Clone)]
pub struct WaylandClientStatePtr(Weak<RefCell<WaylandClientState>>);

impl WaylandClientStatePtr {
    #[cfg(test)]
    pub(super) fn disconnected() -> Self {
        Self(Weak::new())
    }

    pub fn get_client(&self) -> Rc<RefCell<WaylandClientState>> {
        self.0
            .upgrade()
            .expect("The pointer should always be valid when dispatching in wayland")
    }

    /// Reports that the outputs may have changed. The client state and
    /// `LinuxCommon` must not be borrowed, since GPUI reads the displays while
    /// handling it.
    fn report_displays_changed(&self) {
        let common = self.get_client().borrow().common.clone();
        let callback = common.borrow_mut().callbacks.displays_changed.take();
        if let Some(mut callback) = callback {
            callback();
            common
                .borrow_mut()
                .callbacks
                .displays_changed
                .get_or_insert(callback);
        }
    }

    /// Returns the client, or `None` if it was dropped, for example by a switch to headless mode.
    pub fn try_get_client(&self) -> Option<Rc<RefCell<WaylandClientState>>> {
        self.0.upgrade()
    }

    /// Returns the currently bound `wl_seat`, or `None` if it has been removed.
    pub fn current_seat(&self) -> Option<wl_seat::WlSeat> {
        let client = self.try_get_client()?;
        let state = client.try_borrow().ok()?;
        state.wl_seat_global.map(|_| state.wl_seat.clone())
    }

    /// The only output, when exactly one is connected.
    pub fn sole_output(&self) -> Option<(ObjectId, Output)> {
        let client = self.try_get_client()?;
        let state = client.try_borrow().ok()?;
        let mut outputs = state.outputs.iter();
        let (id, output) = outputs.next()?;
        if outputs.next().is_some() {
            return None;
        }
        Some((id.clone(), output.clone()))
    }

    pub(super) fn flush_hover_motion(&self) {
        let Some(client) = self.0.upgrade() else {
            return;
        };
        let pending = {
            let mut state = client.borrow_mut();
            state
                .hover_motion
                .take()
                .zip(state.mouse_focused_window.clone())
        };
        if let Some((event, window)) = pending {
            window.handle_input(PlatformInput::MouseMove(event));
        }
    }

    pub fn dispatch_scheduled_frames(&self) {
        let Some(client) = self.0.upgrade() else {
            return;
        };
        // Release the client borrow before ticking: the tick re-enters GPUI, which can
        // borrow the client again (e.g. IME updates).
        let windows = client
            .borrow()
            .windows
            .values()
            .cloned()
            .collect::<Vec<WaylandWindowStatePtr>>();
        for window in windows {
            window.scheduled_frame_fired();
        }
    }

    /// A present that succeeds after failures shows the device works, so the client's other windows retry sooner.
    pub fn retry_failed_presents_except(&self, presented: &ObjectId) {
        let client = self.get_client();
        let windows = client
            .borrow()
            .windows
            .iter()
            .filter(|(surface_id, _)| *surface_id != presented)
            .map(|(_, window)| window.clone())
            .collect::<Vec<WaylandWindowStatePtr>>();
        for window in windows {
            window.retry_failed_present_after_sibling();
        }
    }

    /// Queues a retry tick for `surface_id` after `delay`, at least one refresh interval; `token` names this wait.
    pub fn schedule_frame_retry(&self, surface_id: &ObjectId, delay: Duration, token: u64) {
        let client = self.get_client();
        let state = client.borrow();
        let surface_id = surface_id.clone();
        let this = self.clone();
        if let Err(err) = state.loop_handle.insert_source(
            Timer::from_duration(delay.max(FRAME_RETRY_INTERVAL)),
            move |deadline, _, _| {
                let Some(client) = this.0.upgrade() else {
                    return TimeoutAction::Drop;
                };
                let window = get_window(&mut client.borrow_mut(), &surface_id);
                if let Some(window) = window {
                    client.borrow().loop_handle.insert_idle(move |_| {
                        window.retry_timer_fired(deadline, token);
                    });
                }
                TimeoutAction::Drop
            },
        ) {
            log::error!("Failed to schedule frame retry: {err}");
        }
    }

    pub fn get_serial(&self, kind: SerialKind) -> Serial {
        self.0.upgrade().unwrap().borrow().serial_tracker.get(kind)
    }

    pub fn activation_context(&self) -> Option<ActivationContext> {
        self.0
            .upgrade()?
            .borrow()
            .serial_tracker
            .activation_context()
    }

    pub fn start_external_drag(
        &self,
        surface: &wl_surface::WlSurface,
        payload: &ExternalDragPayload,
    ) -> bool {
        self.start_drag_session(surface, payload, DragOrigin::Pointer)
    }

    pub fn can_start_external_drag(&self) -> bool {
        let client = self.get_client();
        let state = client.borrow();
        !state.external_drags.is_active() && !state.pending_drag_end.get()
    }

    /// Hyprland only (see drag_serial); a later compositor cancel arrives as the source's cancelled event.
    pub fn start_keyboard_external_drag(
        &self,
        surface: &wl_surface::WlSurface,
        payload: &ExternalDragPayload,
    ) -> bool {
        self.start_drag_session(surface, payload, DragOrigin::Keyboard)
    }

    /// Sends FileDropEvent::Ended from the event loop, because the caller runs inside an App update.
    pub fn cancel_external_drag(&self, surface: &wl_surface::WlSurface) -> bool {
        let client = self.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, &surface.id()) else {
            return false;
        };
        let (cancelled, effects) = state
            .external_drags
            .cancel_for_window(|drag_window| drag_window.ptr_eq(&window));
        if !cancelled {
            return false;
        }
        let ended_windows = state.apply_external_drag_effects(self, effects);
        if !ended_windows.is_empty() {
            let loop_handle = state.loop_handle.clone();
            let pending_drag_end = state.pending_drag_end.clone();
            let client_weak = self.clone();
            let ended_targets: Vec<_> = ended_windows
                .into_iter()
                .map(|window| (window.surface().id(), window.weak_state()))
                .collect();
            drop(state);
            dispatch_drag_ended(&loop_handle, pending_drag_end, move |input| {
                let Some(client) = client_weak.try_get_client() else {
                    return;
                };
                let live_windows: Vec<_> = {
                    let state = client.borrow();
                    ended_targets
                        .into_iter()
                        .filter_map(|(surface_id, weak_state)| {
                            let registered = state.windows.get(&surface_id)?;
                            registered
                                .matches_weak(&weak_state)
                                .then(|| registered.clone())
                        })
                        .collect()
                };
                for window in live_windows {
                    window.handle_input(input.clone());
                }
            });
        }
        true
    }

    fn start_drag_session(
        &self,
        surface: &wl_surface::WlSurface,
        payload: &ExternalDragPayload,
        origin: DragOrigin,
    ) -> bool {
        let client = self.get_client();
        let mut state = client.borrow_mut();

        let Some(window) = get_window(&mut state, &surface.id()) else {
            return false;
        };

        let (Some(data_device_manager), Some(_)) = (
            state.globals.data_device_manager.as_ref(),
            state.data_device.as_ref(),
        ) else {
            return false;
        };

        let pointer_here = state
            .mouse_focused_window
            .as_ref()
            .is_some_and(|focused| focused.ptr_eq(&window));
        let keys_here = state
            .keyboard_focused_window
            .as_ref()
            .is_some_and(|focused| focused.ptr_eq(&window));
        let Some(serial) = drag_serial(
            origin,
            state.button_pressed,
            pointer_here,
            keys_here,
            state.external_drags.is_active() || state.pending_drag_end.get(),
            state.drag.is_hyprland(),
            &state.serial_tracker,
        ) else {
            return false;
        };
        // An image never costs the drag: past the retired-icon cap the files go without one.
        let image = payload
            .image()
            .filter(|_| drag_icon::icon_allowed(state.retired_drag_icons.len()));
        let legacy = matches!(payload, ExternalDragPayload::Files(_));
        let (payload, actions, source_id) = match payload {
            ExternalDragPayload::Files(paths) => {
                let paths = paths
                    .entries()
                    .iter()
                    .filter(|(path, _)| path.is_absolute())
                    .map(|(path, _)| path.clone());
                let Ok(data) =
                    crate::linux::transfer::file_payload(paths, gpui::SelectionIntent::Copy)
                else {
                    return false;
                };
                if data
                    .get(crate::linux::transfer::URI_LIST)
                    .is_none_or(|bytes| bytes.is_empty())
                {
                    return false;
                }
                (
                    data,
                    gpui::NativeDragActions {
                        copy: true,
                        move_: true,
                        preferred: gpui::NativeDragAction::Copy,
                    },
                    0,
                )
            }
            ExternalDragPayload::Mime(payload) => {
                (payload.data.clone(), payload.actions, payload.source_id)
            }
        };
        if payload.representations().is_empty()
            || (!actions.copy && !actions.move_)
            || match actions.preferred {
                gpui::NativeDragAction::Copy => !actions.copy,
                gpui::NativeDragAction::Move => !actions.move_,
            }
        {
            return false;
        }
        if payload.representations().len() > crate::linux::transfer::TYPE_LIMIT
            || payload
                .representations()
                .iter()
                .any(|entry| entry.bytes().len() > crate::linux::transfer::BYTE_LIMIT)
        {
            return false;
        }
        let source = data_device_manager.create_data_source(
            &state.globals.qh,
            SourceData::new(
                DataSourceKind::Drag,
                source_id,
                payload.clone(),
                crate::linux::transfer::cancelled(),
            ),
        );
        for representation in payload.representations() {
            source.offer(representation.mime_type().to_owned());
        }
        let token = super::drag::DragToken::new();
        source.offer(token.mime());
        let mut offered = Vec::new();
        if source.version() >= 3 {
            let mut supported = DndAction::empty();
            if actions.copy {
                supported |= DndAction::Copy;
            }
            if actions.move_ {
                supported |= DndAction::Move;
            }
            if !legacy {
                supported = match super::drag::lift_action(actions, state.modifiers) {
                    Some(gpui::NativeDragAction::Copy) => DndAction::Copy,
                    Some(gpui::NativeDragAction::Move) => DndAction::Move,
                    None => {
                        source.destroy();
                        return false;
                    }
                };
            }
            source.set_actions(supported);
            offered = [
                (DndAction::Copy, gpui::NativeDragAction::Copy),
                (DndAction::Move, gpui::NativeDragAction::Move),
            ]
            .into_iter()
            .filter(|(bit, _)| supported.contains(*bit))
            .map(|(_, action)| action)
            .collect();
        } else if !actions.copy {
            source.destroy();
            return false;
        }
        let icon = match image
            .map(|image| DragIcon::new(&state.globals, image))
            .transpose()
        {
            Ok(icon) => icon,
            Err(error) => {
                log::error!("Unable to create native drag image: {error}");
                None
            }
        };
        let stale_effects = state.external_drags.retire_finishing_for_new_drag();
        let stale_ended = state.apply_external_drag_effects(self, stale_effects);
        debug_assert!(stale_ended.is_empty());
        let data_device = state.data_device.as_ref().unwrap();
        data_device.start_drag(
            Some(&source),
            surface,
            icon.as_ref().map(DragIcon::surface),
            serial,
        );
        if let Some(icon) = &icon {
            icon.surface().commit();
        }
        state.drag.native_started();
        state.external_drags.set_active(ActiveExternalDrag {
            source,
            token,
            icon,
            window,
            source_id,
            start_serial: serial,
            action: None,
            offered,
        });
        true
    }

    pub fn enable_ime(&self) {
        ime_events::enable(self);
    }

    pub fn disable_ime(&self) {
        let client = self.get_client();
        let mut state = client.borrow_mut();
        let state = &mut *state;
        state.ime.disable(state.text_input.as_ref());
    }

    pub fn ime_enabled(&self) -> Option<bool> {
        let client = self.get_client();
        client.borrow().ime.enabled()
    }

    pub fn update_ime_position(&self, surface: ObjectId, bounds: Bounds<Pixels>) {
        if self.get_client().borrow().pre_edit_text.is_none() {
            ime_events::caret_moved(self, surface, bounds);
        }
    }

    pub fn handle_keyboard_layout_change(&self) {
        let client = self.get_client();
        let mut state = client.borrow_mut();
        let layout = state.keyboard_layout.follow(state.keymap_state.as_ref());
        let changed = layout.is_some();
        if let Some(layout) = layout {
            state.keyboard_layout = layout;
        }

        let callback = changed
            .then(|| {
                state
                    .common
                    .borrow_mut()
                    .callbacks
                    .keyboard_layout_change
                    .take()
            })
            .flatten();
        if let Some(mut callback) = callback {
            drop(state);
            callback();
            state = client.borrow_mut();
            state.common.borrow_mut().callbacks.keyboard_layout_change = Some(callback);
        }
    }

    pub fn drop_window(&self, surface_id: &ObjectId) {
        super::touch_events::window_dropped(self, surface_id);
        ime_events::window_closed(self, surface_id);
        let client = self.get_client();
        let mut state = client.borrow_mut();
        let closed_window = state.windows.remove(surface_id).unwrap();
        let effects = state
            .external_drags
            .drop_window(|drag_window| drag_window.ptr_eq(&closed_window));
        let ended_windows = state.apply_external_drag_effects(self, effects);
        debug_assert!(ended_windows.is_empty());
        if let Some(window) = state.mouse_focused_window.take() {
            if window.ptr_eq(&closed_window) {
                state.hover_motion.take();
            } else {
                state.mouse_focused_window = Some(window);
            }
        }
        if let Some(window) = state.keyboard_focused_window.take()
            && !window.ptr_eq(&closed_window)
        {
            state.keyboard_focused_window = Some(window);
        }
        if let Some(window) = state.cursor_hidden_window.take()
            && !window.ptr_eq(&closed_window)
        {
            state.cursor_hidden_window = Some(window);
        }
    }

    pub(super) fn cancel_touch_for_surface(&self, surface: &ObjectId) {
        super::touch_events::focus_lost(self, surface);
    }
}

impl WaylandClientState {
    fn apply_external_drag_effects(
        &mut self,
        client_ptr: &WaylandClientStatePtr,
        effects: DragEffects<DragIcon, WaylandWindowStatePtr, RegistrationToken>,
    ) -> Vec<WaylandWindowStatePtr> {
        for event in effects.events {
            crate::linux::transfer::notify_drag(&self.common, event);
        }
        for icon in effects.retired_icons {
            self.retire_drag_icon(Some(icon));
        }
        for token in effects.cancel_timers {
            self.loop_handle.remove(token);
        }
        if let Some(finish_id) = effects.schedule_finish_timer {
            let this = client_ptr.clone();
            match self.loop_handle.insert_source(
                Timer::from_duration(EXTERNAL_DRAG_FINISH_TIMEOUT),
                move |_, _, _| {
                    let Some(client) = this.0.upgrade() else {
                        return TimeoutAction::Drop;
                    };
                    let ended_windows = {
                        let mut state = client.borrow_mut();
                        let effects = state.external_drags.expire_finishing(finish_id);
                        state.apply_external_drag_effects(&this, effects)
                    };
                    dispatch_ended_windows(ended_windows);
                    TimeoutAction::Drop
                },
            ) {
                Ok(token) => {
                    if let Some(unused) = self.external_drags.set_finish_timer(finish_id, token) {
                        self.loop_handle.remove(unused);
                    }
                }
                Err(error) => {
                    log::error!("Failed to schedule external drag finish timeout: {error}");
                }
            }
        }
        if effects.flush_connection {
            let _ = self.clipboard.connection.flush();
        }
        effects.ended_windows
    }

    fn retire_drag_icon(&mut self, icon: Option<DragIcon>) {
        if let Some(mut icon) = icon {
            icon.finish();
            if !icon.done() {
                self.retired_drag_icons.push(icon);
            }
        }
    }

    fn hide_cursor_until_mouse_moves(&mut self) {
        if self.cursor_hidden_window.is_some() {
            return;
        }
        let Some(focused_window) = self.mouse_focused_window.clone() else {
            // No surface to apply the hidden cursor to.
            return;
        };
        let Some(wl_pointer) = self.wl_pointer.clone() else {
            // Seat lost its pointer capability; nothing to hide.
            return;
        };
        let serial = self.serial_tracker.get(SerialKind::MouseEnter);
        wl_pointer.set_cursor(serial.as_raw(), None, 0, 0);
        self.cursor_hidden_window = Some(focused_window);
    }

    fn restore_cursor_after_hide(&mut self) {
        if self.cursor_hidden_window.take().is_none() {
            return;
        }
        let Some(style) = self.cursor_style else {
            return;
        };
        let serial = self.serial_tracker.get(SerialKind::MouseEnter);
        if let Some(cursor_shape_device) = &self.cursor_shape_device {
            cursor_shape_device.set_shape(serial.as_raw(), to_shape(style));
            return;
        }
        let Some(focused_window) = self.mouse_focused_window.clone() else {
            log::warn!(
                "wayland: no focused surface to restore cursor style {:?} after hide; cursor may stay invisible",
                style
            );
            return;
        };
        let Some(wl_pointer) = self.wl_pointer.clone() else {
            log::warn!(
                "wayland: no wl_pointer to restore cursor style {:?} after hide; cursor may stay invisible",
                style
            );
            return;
        };
        let scale = focused_window.primary_output_scale();
        self.cursor.set_icon(
            &wl_pointer,
            serial.as_raw(),
            cursor_style_to_icon_names(style),
            scale,
        );
    }
}

/// A connection to the Wayland compositor.
///
/// Not `Clone`: dropping it tears down the connection and its event-loop sources.
pub struct WaylandConnection(Rc<RefCell<WaylandClientState>>);

impl Drop for WaylandConnection {
    fn drop(&mut self) {
        let (loop_handle, registrations, drag_timers) = {
            let mut state = self.0.borrow_mut();
            let (icons, drag_timers, destroyed_any) = state.external_drags.shutdown();
            for icon in icons {
                state.retire_drag_icon(Some(icon));
            }
            if destroyed_any {
                let _ = state.clipboard.connection.flush();
            }
            (
                state.loop_handle.clone(),
                std::mem::take(&mut state.registrations),
                drag_timers,
            )
        };
        for token in registrations.into_iter().chain(drag_timers) {
            loop_handle.remove(token);
        }

        let mut state = self.0.borrow_mut();
        state.retired_drag_icons.clear();
        state.windows.clear();

        if let Some(wl_pointer) = &state.wl_pointer {
            wl_pointer.release();
        }
        if let Some(touch) = state.wl_touch.take() {
            touch.release();
        }
        if let Some(cursor_shape_device) = &state.cursor_shape_device {
            cursor_shape_device.destroy();
        }
        if let Some(data_device) = &state.data_device {
            data_device.release();
        }
        if let Some(text_input) = &state.text_input {
            text_input.destroy();
        }
    }
}

const WL_DATA_DEVICE_MANAGER_VERSION: u32 = 3;

/// Returns the path of the socket that `WAYLAND_DISPLAY` names, as libwayland resolves it.
fn wayland_socket_path(environment: &GraphicalEnvironment) -> anyhow::Result<PathBuf> {
    let display = environment
        .wayland_display
        .as_ref()
        .filter(|display| !display.is_empty())
        .context("WAYLAND_DISPLAY is not set")?;
    let display = PathBuf::from(display);
    let socket_path = if display.is_absolute() {
        display
    } else {
        let runtime_directory = environment
            .xdg_runtime_dir
            .as_ref()
            .filter(|directory| !directory.is_empty())
            .context("XDG_RUNTIME_DIR is not set")?;
        PathBuf::from(runtime_directory).join(display)
    };
    Ok(socket_path)
}

fn wl_seat_version(version: u32) -> anyhow::Result<u32> {
    // We rely on the wl_pointer.frame event
    const WL_SEAT_MIN_VERSION: u32 = 5;
    const WL_SEAT_MAX_VERSION: u32 = 9;

    if version < WL_SEAT_MIN_VERSION {
        anyhow::bail!(
            "wl_seat below required version: {} < {}",
            version,
            WL_SEAT_MIN_VERSION
        );
    }

    Ok(version.clamp(WL_SEAT_MIN_VERSION, WL_SEAT_MAX_VERSION))
}

fn wl_output_version(version: u32) -> anyhow::Result<u32> {
    const WL_OUTPUT_MIN_VERSION: u32 = 2;
    const WL_OUTPUT_MAX_VERSION: u32 = 4;

    if version < WL_OUTPUT_MIN_VERSION {
        anyhow::bail!(
            "wl_output below required version: {} < {}",
            version,
            WL_OUTPUT_MIN_VERSION
        );
    }

    Ok(version.clamp(WL_OUTPUT_MIN_VERSION, WL_OUTPUT_MAX_VERSION))
}

impl WaylandConnection {
    /// Connects to the Wayland compositor `environment` names, or through `inherited_socket` when
    /// given, and registers its event sources on `handle`.
    ///
    /// Dropping the connection removes its sources, leaving the loop and `common` usable without
    /// Wayland.
    pub(crate) fn attach(
        handle: LoopHandle<'static, ()>,
        common: Rc<RefCell<LinuxCommon>>,
        environment: &GraphicalEnvironment,
        inherited_socket: Option<UnixStream>,
        activation_token: Option<String>,
    ) -> anyhow::Result<Self> {
        let stream = match inherited_socket {
            Some(stream) => stream,
            None => {
                let socket_path = wayland_socket_path(environment)?;
                UnixStream::connect(&socket_path).with_context(|| {
                    format!(
                        "failed to connect to Wayland compositor at {}",
                        socket_path.display()
                    )
                })?
            }
        };
        let conn =
            Connection::from_socket(stream).context("failed to connect to Wayland compositor")?;
        let (globals, mut event_queue) = registry_queue_init::<WaylandClientStatePtr>(&conn)
            .context("failed to initialize Wayland registry")?;
        let qh = event_queue.handle();

        let mut seat: Option<(u32, wl_seat::WlSeat)> = None;
        let mut seat_version_error: Option<anyhow::Error> = None;
        #[allow(clippy::mutable_key_type)]
        let mut in_progress_outputs = FxHashMap::default();
        #[allow(clippy::mutable_key_type)]
        let mut wl_outputs: FxHashMap<ObjectId, wl_output::WlOutput> = FxHashMap::default();
        let mut output_globals: FxHashMap<u32, ObjectId> = FxHashMap::default();
        let mut hyprland = false;
        globals.contents().with_list(|list| -> anyhow::Result<()> {
            for global in list {
                match &global.interface[..] {
                    "wl_seat" => {
                        if let Some((bound_name, _)) = &seat {
                            log::debug!(
                                "ignoring additional wl_seat global {} (version {}) while bound to global {}",
                                global.name,
                                global.version,
                                bound_name
                            );
                        } else {
                            match wl_seat_version(global.version) {
                                Ok(version) => {
                                    seat = Some((
                                        global.name,
                                        globals.registry().bind::<wl_seat::WlSeat, _, _>(
                                            global.name,
                                            version,
                                            &qh,
                                            (),
                                        ),
                                    ));
                                }
                                Err(error) => {
                                    log::warn!("ignoring wl_seat global {}: {error}", global.name);
                                    seat_version_error.get_or_insert(error);
                                }
                            }
                        }
                    }
                    "wl_output" => {
                        let output = globals.registry().bind::<wl_output::WlOutput, _, _>(
                            global.name,
                            wl_output_version(global.version)?,
                            &qh,
                            (),
                        );
                        in_progress_outputs.insert(output.id(), InProgressOutput::default());
                        output_globals.insert(global.name, output.id());
                        wl_outputs.insert(output.id(), output);
                    }
                    interface if super::drag::hyprland_data_device(interface) => hyprland = true,
                    _ => {}
                }
            }
            Ok(())
        })?;

        let compositor_gpu = take_or_detect_compositor_gpu();
        let gpu_context = Rc::new(RefCell::new(None));

        let (frame_ping, frame_ping_source) =
            calloop::ping::make_ping().context("failed to create Wayland frame ping")?;
        let (seat_global, seat) = match seat {
            Some(seat) => seat,
            None => match seat_version_error {
                Some(error) => return Err(error),
                None => anyhow::bail!("Wayland compositor does not provide wl_seat"),
            },
        };
        let foreground_executor = common.borrow().foreground_executor.clone();
        #[cfg(feature = "xdg-portal")]
        let background_executor = common.borrow().background_executor.clone();
        let globals = Globals::new(globals, foreground_executor, qh.clone(), frame_ping)
            .context("failed to bind required Wayland globals")?;

        let data_device = globals
            .data_device_manager
            .as_ref()
            .map(|data_device_manager| data_device_manager.get_data_device(&seat, &qh, ()));

        let primary_selection = globals
            .primary_selection_manager
            .as_ref()
            .map(|primary_selection_manager| primary_selection_manager.get_device(&seat, &qh, ()));

        let cursor = Cursor::new(&conn, &globals, 24);

        let state = Rc::new(RefCell::new(WaylandClientState {
            serial_tracker: SerialTracker::new(),
            globals,
            gpu_context,
            compositor_gpu,
            wl_seat: seat,
            wl_seat_global: Some(seat_global),
            wl_pointer: None,
            wl_touch: None,
            touch: TouchState::default(),
            touch_cleared_hover: false,
            wl_keyboard: None,
            pinch_gesture: None,
            pinch_scale: 1.0,
            cursor_shape_device: None,
            data_device,
            primary_selection,
            text_input: None,
            pre_edit_text: None,
            ime: ImeSession::default(),
            outputs: FxHashMap::default(),
            in_progress_outputs,
            output_globals,
            wl_outputs,
            windows: FxHashMap::default(),
            common,
            keyboard_layout: XkbKeyboardLayout::unknown(),
            keymap_state: None,
            compose_state: None,
            compose_pending: false,
            drag: DragState::new(hyprland),
            external_drags: ExternalDragState::default(),
            pending_drag_end: Rc::new(Cell::new(false)),
            retired_drag_icons: Vec::new(),
            click: ClickState::default(),
            repeat: KeyRepeat {
                characters_per_second: 16,
                delay: Duration::from_millis(500),
                current_id: 0,
                current_keycode: None,
            },
            modifiers: Modifiers {
                shift: false,
                control: false,
                alt: false,
                function: false,
                platform: false,
            },
            capslock: Capslock { on: false },
            scroll_frame: ScrollFrame::default(),
            mouse_location: None,
            vertical_modifier: -1.0,
            horizontal_modifier: -1.0,
            button_pressed: None,
            buttons_down: HashSet::default(),
            hover_motion: HoverMotion::default(),
            mouse_focused_window: None,
            keyboard_focused_window: None,
            loop_handle: handle.clone(),
            enter_token: None,
            cursor_style: None,
            cursor_hidden_window: None,
            clipboard: Clipboard::new(conn.clone()),
            data_offers: Vec::new(),
            primary_data_offer: None,
            cursor,
            startup_activation_token: activation_token,
            graphical_environment: GraphicalEnvironment {
                activation_token: None,
                ..environment.clone()
            },
            registrations: Vec::new(),
            presentation_clock_id: None,
        }));

        // From here on, `Drop` removes whatever was registered if a later step fails.
        let client = Self(state);
        let pointer = WaylandClientStatePtr(Rc::downgrade(&client.0));

        client.register_source(
            handle.insert_source(frame_ping_source, {
                let client = pointer.clone();
                let handle = handle.clone();
                move |_, _, _| {
                    let client = client.clone();
                    // Idles run after the Wayland source dispatches this poll's input.
                    handle.insert_idle(move |_| client.dispatch_scheduled_frames());
                }
            }),
            "failed to register Wayland frame source",
        )?;

        #[cfg(feature = "xdg-portal")]
        client.register_source(
            handle.insert_source(XDPEventSource::new(&background_executor), {
                let client = pointer.clone();
                move |event, _, _| match event {
                    XDPEvent::WindowAppearance(appearance) => {
                        if let Some(client) = client.0.upgrade() {
                            let mut client = client.borrow_mut();

                            client.common.borrow_mut().appearance = appearance;

                            for window in client.windows.values_mut() {
                                window.set_appearance(appearance);
                            }
                        }
                    }
                    XDPEvent::ButtonLayout(layout_str) => {
                        if let Some(client) = client.0.upgrade() {
                            let layout = WindowButtonLayout::parse(&layout_str)
                                .log_err()
                                .unwrap_or_else(WindowButtonLayout::linux_default);
                            let mut client = client.borrow_mut();
                            client.common.borrow_mut().button_layout = layout;

                            for window in client.windows.values_mut() {
                                window.set_button_layout();
                            }
                        }
                    }
                    XDPEvent::CursorTheme(theme) => {
                        if let Some(client) = client.0.upgrade() {
                            let mut client = client.borrow_mut();
                            client.cursor.set_theme(theme);
                        }
                    }
                    XDPEvent::CursorSize(size) => {
                        if let Some(client) = client.0.upgrade() {
                            let mut client = client.borrow_mut();
                            client.cursor.set_size(size);
                        }
                    }
                    XDPEvent::TextRenderingMode(mode) => {
                        if let Some(client) = client.0.upgrade() {
                            let client = client.borrow();
                            let text_system = client.common.borrow().text_system.clone();
                            if text_system.set_system_rendering_mode(mode) {
                                for window in client.windows.values() {
                                    window.request_redraw();
                                }
                            }
                        }
                    }
                    XDPEvent::TextScaleFactor(scale) => {
                        if let Some(client) = client.0.upgrade() {
                            let common = client.borrow().common.clone();
                            let callback = {
                                let mut common = common.borrow_mut();
                                if common.text_scale_factor == scale {
                                    None
                                } else {
                                    common.text_scale_factor = scale;
                                    common.callbacks.text_scale_factor_change.take()
                                }
                            };
                            if let Some(mut callback) = callback {
                                callback();
                                let mut common = common.borrow_mut();
                                if common.callbacks.text_scale_factor_change.is_none() {
                                    common.callbacks.text_scale_factor_change = Some(callback);
                                }
                            }
                        }
                    }
                }
            }),
            "failed to register desktop portal source",
        )?;

        // Receive the outputs' descriptions now, so displays are known before
        // the app's first windows open.
        let mut pointer = pointer;
        event_queue
            .roundtrip(&mut pointer)
            .context("failed to receive initial Wayland state")
            .log_err();

        let conn_for_dispatch = conn.clone();
        client.register_source(
            handle.insert_source(WaylandSource::new(conn, event_queue), {
                let mut client = pointer;
                move |_, queue, _| dispatch_wayland_queue(&conn_for_dispatch, queue, &mut client)
            }),
            "failed to register Wayland connection source",
        )?;

        Ok(client)
    }

    fn register_source<E: std::fmt::Display>(
        &self,
        result: Result<RegistrationToken, E>,
        description: &str,
    ) -> anyhow::Result<()> {
        let token = result.map_err(|error| anyhow::anyhow!("{description}: {error}"))?;
        self.0.borrow_mut().registrations.push(token);
        Ok(())
    }

    pub(crate) fn has_windows(&self) -> bool {
        !self.0.borrow().windows.is_empty()
    }

    pub(crate) fn graphical_environment(&self) -> GraphicalEnvironment {
        self.0.borrow().graphical_environment.clone()
    }
}

impl WaylandConnection {
    pub(crate) fn startup_activation_token(&self) -> Option<String> {
        self.0.borrow().startup_activation_token.clone()
    }

    pub(crate) fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(self.0.borrow().keyboard_layout.clone())
    }

    pub(crate) fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.0
            .borrow()
            .outputs
            .iter()
            .map(|(id, output)| {
                Rc::new(WaylandDisplay {
                    id: id.clone(),
                    name: output.name.clone(),
                    bounds: output.bounds.to_pixels(output.scale as f32),
                    refresh_interval: output.refresh_interval,
                }) as Rc<dyn PlatformDisplay>
            })
            .collect()
    }

    pub(crate) fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    pub(crate) fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> anyhow::Result<Box<dyn PlatformWindow>> {
        let mut state = self.0.borrow_mut();

        // Popups name their parent explicitly. Other kinds are parented to the focused window.
        let (parent, popup_grab) = match &params.kind {
            WindowKind::AnchoredPopup(options) => {
                let parent = state
                    .windows
                    .values()
                    .find(|window| window.handle() == options.parent)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("popup parent window not found"))?;
                // A popup grab must reference a press event or the compositor declines it and
                // immediately dismisses the popup, so use the most recent press serial, or no
                // grab before any press.
                let popup_grab = options.grab.then(|| {
                    let serial = state
                        .serial_tracker
                        .get(SerialKind::MousePress)
                        .as_raw()
                        .max(state.serial_tracker.get(SerialKind::KeyPress).as_raw());
                    (serial != 0)
                        .then(|| {
                            state
                                .wl_seat_global
                                .map(|_| (serial, state.wl_seat.clone()))
                        })
                        .flatten()
                });
                (Some(parent), popup_grab.flatten())
            }
            _ => (state.keyboard_focused_window.clone(), None),
        };

        let target_output = params.display_id.and_then(|display_id| {
            let target_protocol_id: u64 = display_id.into();
            state
                .wl_outputs
                .iter()
                .find(|(id, _)| id.protocol_id() as u64 == target_protocol_id)
                .map(|(_, output)| output.clone())
        });
        // An output that is still being described could have any scale.
        let output_scale = (state.outputs.len() == state.wl_outputs.len())
            .then(|| agreed_scale(state.outputs.values().map(|output| output.scale)))
            .flatten();

        let appearance = state.common.borrow().appearance;
        let compositor_gpu = state.compositor_gpu.take();

        let (window, surface_id) = WaylandWindow::new(
            handle,
            state.globals.clone(),
            state.gpu_context.clone(),
            compositor_gpu,
            WaylandClientStatePtr(Rc::downgrade(&self.0)),
            params,
            appearance,
            parent,
            popup_grab,
            target_output,
            output_scale,
        )?;

        if window.0.toplevel().is_some() {
            state.consume_startup_activation_token(&window.0.surface());
        }
        state.windows.insert(surface_id, window.0.clone());

        Ok(Box::new(window))
    }

    pub(crate) fn set_cursor_style(&self, style: CursorStyle) {
        let mut state = self.0.borrow_mut();

        let need_update = state.cursor_style != Some(style)
            && (state.mouse_focused_window.is_none()
                || state
                    .mouse_focused_window
                    .as_ref()
                    .is_some_and(|w| !w.is_blocked()));

        if !need_update {
            return;
        }

        state.cursor_style = Some(style);

        // Don't clobber the invisible cursor; restore reads back from `cursor_style`.
        if state.cursor_hidden_window.is_some() {
            return;
        }

        let serial = state.serial_tracker.get(SerialKind::MouseEnter);
        if let Some(cursor_shape_device) = &state.cursor_shape_device {
            cursor_shape_device.set_shape(serial.as_raw(), to_shape(style));
        } else if let Some(focused_window) = &state.mouse_focused_window {
            // cursor-shape-v1 isn't supported, set the cursor using a surface.
            let wl_pointer = state
                .wl_pointer
                .clone()
                .expect("window is focused by pointer");
            let scale = focused_window.primary_output_scale();
            state.cursor.set_icon(
                &wl_pointer,
                serial.as_raw(),
                cursor_style_to_icon_names(style),
                scale,
            );
        }
    }

    pub(crate) fn hide_cursor_until_mouse_moves(&self) {
        self.0.borrow_mut().hide_cursor_until_mouse_moves();
    }

    pub(crate) fn is_cursor_visible(&self) -> bool {
        self.0.borrow().cursor_hidden_window.is_none()
    }

    pub(crate) fn open_uri(&self, uri: &str) {
        let state = self.0.borrow();
        if let (Some(activation), Some(context), Some(_)) = (
            state.globals.activation.clone(),
            state.serial_tracker.activation_context(),
            state.wl_seat_global,
        ) {
            let token = activation
                .get_activation_token(&state.globals.qh, PendingActivation::Uri(uri.to_string()));
            token.set_serial(context.serial.as_raw(), &state.wl_seat);
            token.set_surface(&context.requesting_surface);
            token.commit();
        } else {
            let executor = state
                .common
                .borrow()
                .foreground_executor
                .background_executor();
            open_uri_internal(executor, uri, None, state.graphical_environment.clone());
        }
    }

    pub(crate) fn reveal_path(&self, path: PathBuf) {
        let state = self.0.borrow();
        if let (Some(activation), Some(context), Some(_)) = (
            state.globals.activation.clone(),
            state.serial_tracker.activation_context(),
            state.wl_seat_global,
        ) {
            let token =
                activation.get_activation_token(&state.globals.qh, PendingActivation::Path(path));
            token.set_serial(context.serial.as_raw(), &state.wl_seat);
            token.set_surface(&context.requesting_surface);
            token.commit();
        } else {
            let executor = state
                .common
                .borrow()
                .foreground_executor
                .background_executor();
            reveal_path_internal(executor, path, None, state.graphical_environment.clone());
        }
    }

    pub(crate) fn clear_clipboard_if_owned(&self) -> bool {
        let mut state = self.0.borrow_mut();
        if state.clipboard.selection.contents.is_none() {
            return false;
        }
        let (Some(device), Some(serial)) = (
            state.data_device.clone(),
            state.serial_tracker.selection_serial(),
        ) else {
            return false;
        };
        device.set_selection(None, serial.as_raw());
        state.clipboard.selection.set_offer(None);
        crate::linux::transfer::notify_clipboard(
            &state.common,
            gpui::ClipboardChange {
                primary: false,
                generation: state.clipboard.selection.generation,
                owned: false,
                error: None,
            },
        );
        true
    }

    pub(crate) fn write_clipboard(&self, kind: ClipboardKind, item: gpui::ClipboardItem) {
        match kind {
            ClipboardKind::Standard => self.write_to_clipboard(item),
            ClipboardKind::Primary => self.write_to_primary(item),
        }
    }

    fn write_to_primary(&self, item: gpui::ClipboardItem) {
        use crate::linux::transfer;
        let mut state = self.0.borrow_mut();
        let (Some(manager), Some(device), Some(serial)) = (
            state.globals.primary_selection_manager.clone(),
            state.primary_selection.clone(),
            state.serial_tracker.selection_serial(),
        ) else {
            return;
        };
        let payload = match transfer::snapshot(&item) {
            Ok(payload) => payload,
            Err(error) => {
                transfer::notify_clipboard(
                    &state.common,
                    gpui::ClipboardChange {
                        primary: true,
                        generation: state.clipboard.primary.generation,
                        owned: false,
                        error: Some(error),
                    },
                );
                return;
            }
        };
        let generation = state.clipboard.primary.set(item);
        let source = manager.create_source(
            &state.globals.qh,
            SourceData::new(
                DataSourceKind::Primary,
                generation,
                payload.clone(),
                transfer::cancelled(),
            ),
        );
        for representation in payload.representations() {
            source.offer(representation.mime_type().to_owned());
        }
        source.offer(state.clipboard.primary.marker.clone());
        device.set_selection(Some(&source), serial.as_raw());
        transfer::notify_clipboard(
            &state.common,
            gpui::ClipboardChange {
                primary: true,
                generation,
                owned: true,
                error: None,
            },
        );
    }

    fn write_to_clipboard(&self, item: gpui::ClipboardItem) {
        use crate::linux::transfer;
        let mut state = self.0.borrow_mut();
        let (Some(manager), Some(device), Some(serial)) = (
            state.globals.data_device_manager.clone(),
            state.data_device.clone(),
            state.serial_tracker.selection_serial(),
        ) else {
            return;
        };
        let payload = match transfer::snapshot(&item) {
            Ok(payload) => payload,
            Err(error) => {
                transfer::notify_clipboard(
                    &state.common,
                    gpui::ClipboardChange {
                        primary: false,
                        generation: state.clipboard.selection.generation,
                        owned: false,
                        error: Some(error),
                    },
                );
                return;
            }
        };
        let generation = state.clipboard.selection.set(item);
        let source = manager.create_data_source(
            &state.globals.qh,
            SourceData::new(
                DataSourceKind::Clipboard,
                generation,
                payload.clone(),
                transfer::cancelled(),
            ),
        );
        for representation in payload.representations() {
            source.offer(representation.mime_type().to_owned());
        }
        source.offer(state.clipboard.selection.marker.clone());
        device.set_selection(Some(&source), serial.as_raw());
        transfer::notify_clipboard(
            &state.common,
            gpui::ClipboardChange {
                primary: false,
                generation,
                owned: true,
                error: None,
            },
        );
    }

    pub(crate) fn read_clipboard(&self, kind: ClipboardKind) -> Option<gpui::ClipboardItem> {
        let primary = kind == ClipboardKind::Primary;
        let item = {
            let state = self.0.borrow();
            if primary {
                state.clipboard.read_primary()
            } else {
                state.clipboard.read()
            }
        };
        if item.is_none() {
            WaylandClientStatePtr(Rc::downgrade(&self.0)).prefetch(primary);
        }
        item
    }

    pub(crate) fn read_clipboard_async(
        &self,
        kind: ClipboardKind,
    ) -> gpui::Task<Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>> {
        let primary = kind == ClipboardKind::Primary;
        let mut state = self.0.borrow_mut();
        let receiver = if primary {
            state.clipboard.primary.subscribe()
        } else {
            state.clipboard.selection.subscribe()
        };
        let foreground = state.common.borrow().foreground_executor.clone();
        drop(state);
        WaylandClientStatePtr(Rc::downgrade(&self.0)).prefetch(primary);
        foreground.spawn(async move {
            receiver
                .await
                .unwrap_or(Err(gpui::ClipboardReadError::Cancelled))
        })
    }

    pub(crate) fn active_window(&self) -> Option<AnyWindowHandle> {
        self.0
            .borrow_mut()
            .keyboard_focused_window
            .as_ref()
            .map(|window| window.handle())
    }

    pub(crate) fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        None
    }

    pub(crate) fn compositor_name(&self) -> &'static str {
        "Wayland"
    }

    #[cfg(feature = "xdg-portal")]
    pub(crate) fn window_identifier(
        &self,
    ) -> impl Future<Output = Option<WindowIdentifier>> + Send + 'static {
        async fn inner(surface: Option<wl_surface::WlSurface>) -> Option<WindowIdentifier> {
            if let Some(surface) = surface {
                ashpd::WindowIdentifier::from_wayland(&surface).await
            } else {
                None
            }
        }

        let client_state = self.0.borrow();
        let active_window = client_state.keyboard_focused_window.as_ref();
        inner(active_window.map(|aw| aw.surface()))
    }
}

struct DmabufProbeState {
    device: Option<u64>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for DmabufProbeState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for DmabufProbeState {
    fn event(
        _: &mut Self,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        _: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for DmabufProbeState {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } = event {
            if let Ok(bytes) = <[u8; 8]>::try_from(device.as_slice()) {
                state.device = Some(u64::from_ne_bytes(bytes));
            }
        }
    }
}

static PREWARMED_COMPOSITOR_GPU: parking_lot::Mutex<
    Option<std::thread::JoinHandle<Option<CompositorGpuHint>>>,
> = parking_lot::Mutex::new(None);

pub(crate) fn prewarm_compositor_gpu() {
    let mut slot = PREWARMED_COMPOSITOR_GPU.lock();
    if slot.is_none() {
        *slot = std::thread::Builder::new()
            .name("wayland-dmabuf-probe".into())
            .spawn(detect_compositor_gpu)
            .ok();
    }
}

fn take_or_detect_compositor_gpu() -> Option<CompositorGpuHint> {
    let pending = PREWARMED_COMPOSITOR_GPU.lock().take();
    match pending {
        Some(handle) => handle.join().ok().flatten(),
        None => detect_compositor_gpu(),
    }
}

pub(crate) fn detect_compositor_gpu() -> Option<CompositorGpuHint> {
    // Not `Connection::connect_to_env`, which takes `WAYLAND_SOCKET` out of the environment.
    let socket_path = wayland_socket_path(&GraphicalEnvironment::detect()).ok()?;
    let connection = Connection::from_socket(UnixStream::connect(socket_path).ok()?).ok()?;
    let (globals, mut event_queue) = registry_queue_init::<DmabufProbeState>(&connection).ok()?;
    let queue_handle = event_queue.handle();

    let dmabuf: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
        globals.bind(&queue_handle, 4..=4, ()).ok()?;
    let feedback = dmabuf.get_default_feedback(&queue_handle, ());

    let mut state = DmabufProbeState { device: None };

    event_queue.roundtrip(&mut state).ok()?;

    feedback.destroy();
    dmabuf.destroy();

    crate::linux::compositor_gpu_hint_from_dev_t(state.device?)
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        contents: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match &interface[..] {
                "wl_seat" => {
                    if let Some(bound_name) = state.wl_seat_global {
                        log::debug!(
                            "ignoring additional wl_seat global {} (version {}) while bound to global {}",
                            name,
                            version,
                            bound_name
                        );
                        return;
                    }
                    let Ok(version) = wl_seat_version(version) else {
                        log::error!("ignoring wl_seat below the required version");
                        return;
                    };
                    state.bind_seat(registry, name, version, qh);
                }
                "wl_output" => {
                    let Ok(version) = wl_output_version(version) else {
                        log::error!("ignoring wl_output below the required version");
                        return;
                    };
                    let output = registry.bind::<wl_output::WlOutput, _, _>(name, version, qh, ());

                    state
                        .in_progress_outputs
                        .insert(output.id(), InProgressOutput::default());
                    state.output_globals.insert(name, output.id());
                    state.wl_outputs.insert(output.id(), output);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if state.wl_seat_global == Some(name) {
                    let removed_seat = state.wl_seat.clone();
                    drop(state);
                    super::seat_events::capabilities(
                        this,
                        &removed_seat,
                        qh,
                        wl_seat::Capability::empty(),
                    );
                    let mut state = client.borrow_mut();
                    if state.wl_seat_global == Some(name) && state.wl_seat == removed_seat {
                        state.wl_seat_global = None;
                        state.serial_tracker = SerialTracker::new();
                        if let Some(data_device) = state.data_device.take() {
                            data_device.release();
                        }
                        if let Some(primary_selection) = state.primary_selection.take() {
                            primary_selection.destroy();
                        }
                        state.wl_seat.release();
                        state.data_offers.clear();
                        state.primary_data_offer = None;
                        state.clipboard.selection.invalidate();
                        state.clipboard.primary.invalidate();
                        for (primary, generation) in [
                            (false, state.clipboard.selection.generation),
                            (true, state.clipboard.primary.generation),
                        ] {
                            crate::linux::transfer::notify_clipboard(
                                &state.common,
                                gpui::ClipboardChange {
                                    primary,
                                    generation,
                                    owned: false,
                                    error: None,
                                },
                            );
                        }

                        let drag_window = state.drag.window.take().filter(|_| state.drag.entered);
                        state.drag.clear();

                        // The registry list is updated before this event is dispatched.
                        let survivor = contents.with_list(|globals| {
                            globals
                                .iter()
                                .filter(|global| global.interface == "wl_seat")
                                .find_map(|global| {
                                    wl_seat_version(global.version)
                                        .ok()
                                        .map(|version| (global.name, version))
                                })
                        });
                        if let Some((name, version)) = survivor {
                            state.bind_seat(registry, name, version, qh);
                        }
                        drop(state);
                        if let Some(window) = drag_window {
                            window.handle_input(PlatformInput::FileDrop(FileDropEvent::Exited));
                        }
                    }
                    return;
                }
                let Some(id) = state.output_globals.remove(&name) else {
                    return;
                };
                let was_complete = state.outputs.remove(&id).is_some();
                state.in_progress_outputs.remove(&id);
                if let Some(output) = state.wl_outputs.remove(&id)
                    && output.version() >= wl_output::REQ_RELEASE_SINCE
                {
                    output.release();
                }
                if was_complete {
                    drop(state);
                    this.report_displays_changed();
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(WaylandClientStatePtr: ignore xdg_activation_v1::XdgActivationV1);
delegate_noop!(WaylandClientStatePtr: ignore xdg_system_bell_v1::XdgSystemBellV1);
delegate_noop!(WaylandClientStatePtr: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandClientStatePtr: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);
delegate_noop!(WaylandClientStatePtr: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(WaylandClientStatePtr: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(WaylandClientStatePtr: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);
delegate_noop!(WaylandClientStatePtr: ignore wl_shm::WlShm);
delegate_noop!(WaylandClientStatePtr: ignore wl_shm_pool::WlShmPool);
impl Dispatch<wl_buffer::WlBuffer, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_buffer::Event::Release) {
            return;
        }
        let client = this.get_client();
        let mut state = client.borrow_mut();
        if let Some(icon) = state.external_drags.active_icon_mut() {
            icon.release(buffer);
        }
        for icon in &mut state.retired_drag_icons {
            icon.release(buffer);
        }
        state.retired_drag_icons.retain(|icon| !icon.done());
    }
}
delegate_noop!(WaylandClientStatePtr: ignore wl_region::WlRegion);
delegate_noop!(WaylandClientStatePtr: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(WaylandClientStatePtr: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(WaylandClientStatePtr: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(WaylandClientStatePtr: ignore xdg_positioner::XdgPositioner);
delegate_noop!(WaylandClientStatePtr: ignore org_kde_kwin_blur_manager::OrgKdeKwinBlurManager);
delegate_noop!(WaylandClientStatePtr: ignore ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1);
delegate_noop!(WaylandClientStatePtr: ignore ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1);
delegate_noop!(WaylandClientStatePtr: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);
delegate_noop!(WaylandClientStatePtr: ignore org_kde_kwin_blur::OrgKdeKwinBlur);
delegate_noop!(WaylandClientStatePtr: ignore wp_viewporter::WpViewporter);
delegate_noop!(WaylandClientStatePtr: ignore wp_viewport::WpViewport);

impl Dispatch<wp_presentation::WpPresentation, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            this.get_client().borrow_mut().presentation_clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, FrameFeedbackData>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        data: &FrameFeedbackData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let feedback = match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => FrameFeedback::presented(tv_sec_hi, tv_sec_lo, tv_nsec, refresh),
            wp_presentation_feedback::Event::Discarded => FrameFeedback::Discarded,
            _ => return,
        };
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let clock_id = state.presentation_clock_id;
        let Some(window) = get_window(&mut state, &data.surface_id) else {
            return;
        };
        drop(state);

        window.frame_feedback(data, feedback, clock_id);
    }
}

impl Dispatch<WlCallback, ObjectId> for WaylandClientStatePtr {
    fn event(
        state: &mut WaylandClientStatePtr,
        callback: &wl_callback::WlCallback,
        event: wl_callback::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = state.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };
        drop(state);

        // The callback's timestamp uses a clock the protocol leaves unspecified,
        // so frame timing measures from receipt, as the other platforms do.
        if let wl_callback::Event::Done { .. } = event {
            window.frame_callback_done(callback, PlatformFrameSignal::capture(Instant::now));
        }
    }
}

pub(crate) fn get_window(
    state: &mut RefMut<WaylandClientState>,
    surface_id: &ObjectId,
) -> Option<WaylandWindowStatePtr> {
    state.windows.get(surface_id).cloned()
}

impl Dispatch<wl_surface::WlSurface, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        surface: &wl_surface::WlSurface,
        event: <wl_surface::WlSurface as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        let Some(window) = get_window(&mut state, &surface.id()) else {
            return;
        };
        #[allow(clippy::mutable_key_type)]
        let outputs = state.outputs.clone();
        drop(state);

        window.handle_surface_event(event, outputs);
    }
}

impl Dispatch<wl_output::WlOutput, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        output: &wl_output::WlOutput,
        event: <wl_output::WlOutput as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        let Some(in_progress_output) = state.in_progress_outputs.get_mut(&output.id()) else {
            return;
        };

        match event {
            wl_output::Event::Name { name } => {
                in_progress_output.name = Some(name);
            }
            wl_output::Event::Scale { factor } => {
                in_progress_output.scale = Some(factor);
            }
            wl_output::Event::Geometry { x, y, subpixel, .. } => {
                in_progress_output.position = Some(point(DevicePixels(x), DevicePixels(y)));
                if let WEnum::Value(subpixel) = subpixel {
                    in_progress_output.subpixel = Some(subpixel);
                }
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                // Compositors before wl_output v4 may also list modes the
                // output isn't using.
                if let WEnum::Value(flags) = flags
                    && flags.contains(wl_output::Mode::Current)
                {
                    in_progress_output.size = Some(size(DevicePixels(width), DevicePixels(height)));
                    in_progress_output.refresh_interval = refresh_interval_from_millihertz(refresh);
                }
            }
            wl_output::Event::Done => {
                let Some(complete) = in_progress_output.complete() else {
                    return;
                };
                let id = output.id();
                state.outputs.insert(id.clone(), complete.clone());
                let windows = state.windows.values().cloned().collect::<Vec<_>>();
                drop(state);
                for window in windows {
                    window.handle_output_changed(&id, &complete);
                }
                this.report_displays_changed();
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ObjectId> for WaylandClientStatePtr {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = state.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };
        drop(state);
        window.handle_xdg_surface_event(event);
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ObjectId> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: <xdg_toplevel::XdgToplevel as Proxy>::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };

        drop(state);
        let should_close = window.handle_toplevel_event(event);

        if should_close {
            // The close logic will be handled in drop_window()
            window.close();
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ObjectId> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: <zwlr_layer_surface_v1::ZwlrLayerSurfaceV1 as Proxy>::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };

        drop(state);
        let should_close = window.handle_layersurface_event(event);

        if should_close {
            // Close logic will be handled in drop_window()
            window.close();
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ObjectId> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: <xdg_popup::XdgPopup as Proxy>::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };

        drop(state);
        let should_close = window.handle_popup_event(event);

        if should_close {
            // The close logic will be handled in drop_window()
            window.close();
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: <xdg_wm_base::XdgWmBase as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, PendingActivation>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        token: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: <xdg_activation_token_v1::XdgActivationTokenV1 as Proxy>::Event,
        pending_activation: &PendingActivation,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        if let xdg_activation_token_v1::Event::Done { token } = event {
            let executor = state
                .common
                .borrow()
                .foreground_executor
                .background_executor();
            let environment = state.graphical_environment.clone();
            match pending_activation {
                PendingActivation::Uri(uri) => {
                    open_uri_internal(executor, uri, Some(token), environment)
                }
                PendingActivation::Path(path) => {
                    reveal_path_internal(executor, path.clone(), Some(token), environment)
                }
                PendingActivation::Window(window) => {
                    let activation = state.globals.activation.clone();
                    if let (Some(window), Some(activation)) =
                        (get_window(&mut state, window), activation)
                    {
                        activation.activate(token, &window.surface());
                    }
                }
            }
        }

        token.destroy();
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            super::seat_events::capabilities(this, seat, qh, capabilities);
        }
    }
}

// wlroots sends modifiers and keys before any keymap once a virtual keyboard exits; None drops them.
fn keyboard_modifiers(
    keymap_state: Option<&mut xkb::State>,
    mods_depressed: u32,
    mods_latched: u32,
    mods_locked: u32,
    group: u32,
) -> Option<(xkb::LayoutIndex, Modifiers, Capslock)> {
    let keymap_state = keymap_state?;
    let old_layout = keymap_state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
    keymap_state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
    Some((
        old_layout,
        modifiers_from_xkb(keymap_state),
        capslock_from_xkb(keymap_state),
    ))
}

// A wl_keyboard key read through the keymap, or None before the seat has sent one.
fn keyboard_key(
    keymap_state: Option<&xkb::State>,
    key: u32,
) -> Option<(&xkb::State, Keycode, xkb::Keysym)> {
    let keymap_state = keymap_state?;
    let keycode = Keycode::from(key + MIN_KEYCODE);
    Some((keymap_state, keycode, keymap_state.key_get_one_sym(keycode)))
}

fn next_key_repeat(deadline: Instant, now: Instant, interval: Duration) -> Instant {
    let next = deadline + interval;
    if next > now { next } else { now + interval }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        let client = this.get_client();
        let mut state = client.borrow_mut();
        if state.wl_keyboard.as_ref() != Some(keyboard) {
            return;
        }
        match event {
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat.characters_per_second = rate as u32;
                state.repeat.delay = Duration::from_millis(delay as u64);
            }
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(format),
                fd,
                size,
                ..
            } => {
                if format != wl_keyboard::KeymapFormat::XkbV1 {
                    log::error!("Received keymap format {:?}, expected XkbV1", format);
                    return;
                }
                let xkb_context = match new_xkb_context() {
                    Ok(context) => context,
                    Err(error) => {
                        log::error!("Failed to process Wayland keymap: {error:#}");
                        return;
                    }
                };
                let Some(keymap) = keymap_from_fd(&xkb_context, fd, size as usize).log_err() else {
                    return;
                };
                state.keymap_state = Some(xkb::State::new(&keymap));
                state.compose_state = None;
                state.compose_pending = true;
                drop(state);

                this.handle_keyboard_layout_change();
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                state.keyboard_focused_window = get_window(&mut state, &surface.id());
                state.enter_token = Some(());
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                let keyboard_focused_window = get_window(&mut state, &surface.id());
                state.keyboard_focused_window = None;
                state.enter_token.take();
                // Prevent keyboard events from repeating after opening e.g. a file chooser and closing it quickly
                state.repeat.current_id += 1;
                state.restore_cursor_after_hide();

                state.clear_keyboard_composition();
                drop(state);
                ime_events::keyboard_left(&*this, &surface.id());
                if let Some(window) = keyboard_focused_window {
                    window.set_focused(false);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let focused_window = state.keyboard_focused_window.clone();

                let Some((old_layout, modifiers, capslock)) = keyboard_modifiers(
                    state.keymap_state.as_mut(),
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    group,
                ) else {
                    drop(state);
                    if let Some(focused_window) = focused_window {
                        focused_window.set_focused(true);
                    }
                    return;
                };
                state.modifiers = modifiers;
                state.capslock = capslock;

                let input = PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: state.modifiers,
                    capslock: state.capslock,
                });
                drop(state);

                if let Some(focused_window) = focused_window {
                    // wl_keyboard.enter is followed by a modifiers snapshot. Activate with
                    // that state so already-held modifiers aren't mistaken for new presses.
                    focused_window.set_focused(true);
                    focused_window.handle_input(input);
                }

                if group != old_layout {
                    this.handle_keyboard_layout_change();
                }
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                if key_state == wl_keyboard::KeyState::Pressed {
                    let focused_surface = state
                        .keyboard_focused_window
                        .as_ref()
                        .map(|window| window.surface());
                    state.serial_tracker.update_with_focused_surface(
                        SerialKind::KeyPress,
                        serial,
                        focused_surface,
                    );
                }

                let focused_window = state.keyboard_focused_window.clone();
                let Some(focused_window) = focused_window else {
                    return;
                };

                let Some((keymap_state, keycode, keysym)) =
                    keyboard_key(state.keymap_state.as_ref(), key)
                else {
                    return;
                };

                match key_state {
                    wl_keyboard::KeyState::Pressed if !keysym.is_modifier_key() => {
                        let mut keystroke =
                            keystroke_from_xkb(keymap_state, state.modifiers, keycode);
                        let mut prefer_character_input = prefers_character_input(keymap_state);
                        let repeats = keymap_state.get_keymap().key_repeats(keycode);
                        state.load_pending_compose_table();
                        if composes(state.modifiers)
                            && let Some(mut compose) = state.compose_state.take()
                        {
                            compose.feed(keysym);
                            match compose.status() {
                                xkb::Status::Composing => {
                                    prefer_character_input = true;
                                    keystroke.key_char = None;
                                    state.pre_edit_text =
                                        compose.utf8().or(keystroke_underlying_dead_key(keysym));
                                    let pre_edit =
                                        state.pre_edit_text.clone().unwrap_or(String::default());
                                    drop(state);
                                    focused_window
                                        .handle_ime(ImeInput::SetMarkedText(pre_edit, None));
                                    state = client.borrow_mut();
                                }

                                xkb::Status::Composed => {
                                    prefer_character_input = true;
                                    state.pre_edit_text.take();
                                    keystroke.key_char = compose.utf8();
                                    if let Some(keysym) = compose.keysym() {
                                        keystroke.key = xkb::keysym_get_name(keysym);
                                    }
                                }
                                xkb::Status::Cancelled => {
                                    let pre_edit = state.pre_edit_text.take();
                                    match cancelled_compose(&mut compose, keysym, pre_edit) {
                                        CancelledCompose::Discarded => {
                                            state.compose_state = Some(compose);
                                            // Like any press, Escape ends the repeat of the key before it.
                                            state.repeat.current_id += 1;
                                            state.repeat.current_keycode = None;
                                            drop(state);
                                            focused_window.handle_ime(ImeInput::DeleteText);
                                            return;
                                        }
                                        CancelledCompose::Committed { commit, preedit } => {
                                            state.pre_edit_text = preedit.clone();
                                            drop(state);
                                            if let Some(commit) = commit {
                                                focused_window
                                                    .handle_ime(ImeInput::InsertText(commit));
                                            }
                                            if let Some(preedit) = preedit {
                                                focused_window.handle_ime(ImeInput::SetMarkedText(
                                                    preedit, None,
                                                ));
                                            }
                                            state = client.borrow_mut();
                                        }
                                    }
                                }
                                _ => {}
                            }
                            state.compose_state = Some(compose);
                        } else if let Some(pre_edit) = state.pre_edit_text.take() {
                            // A shortcut ends a pending composition the way an unmatched key does: its text is committed.
                            if let Some(compose) = state.compose_state.as_mut() {
                                compose.reset();
                            }
                            drop(state);
                            focused_window.handle_ime(ImeInput::InsertText(pre_edit));
                            state = client.borrow_mut();
                        }
                        let input = PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: keystroke.clone(),
                            is_held: false,
                            prefer_character_input,
                        });

                        let Some(id) = state.repeat.press(keycode, repeats) else {
                            drop(state);
                            focused_window.handle_input(input);
                            return;
                        };
                        let rate = state.repeat.characters_per_second;
                        let repeat_interval = Duration::from_secs(1) / rate;
                        state
                            .loop_handle
                            .insert_source(Timer::from_duration(state.repeat.delay), {
                                let input = PlatformInput::KeyDown(KeyDownEvent {
                                    keystroke,
                                    is_held: true,
                                    prefer_character_input,
                                });
                                let this = this.clone();
                                move |event_timestamp, _metadata, _| {
                                    this.flush_hover_motion();
                                    let Some(client) = this.0.upgrade() else {
                                        return TimeoutAction::Drop;
                                    };
                                    let state = client.borrow();
                                    let is_repeating = id == state.repeat.current_id
                                        && state.repeat.current_keycode.is_some()
                                        && state.keyboard_focused_window.is_some();

                                    if !is_repeating {
                                        return TimeoutAction::Drop;
                                    }

                                    let focused_window =
                                        state.keyboard_focused_window.as_ref().unwrap().clone();

                                    drop(state);
                                    focused_window.handle_input(input.clone());

                                    TimeoutAction::ToInstant(next_key_repeat(
                                        event_timestamp,
                                        Instant::now(),
                                        repeat_interval,
                                    ))
                                }
                            })
                            .unwrap();

                        drop(state);
                        focused_window.handle_input(input);
                    }
                    wl_keyboard::KeyState::Released if !keysym.is_modifier_key() => {
                        let input = PlatformInput::KeyUp(KeyUpEvent {
                            keystroke: keystroke_from_xkb(keymap_state, state.modifiers, keycode),
                        });

                        if state.repeat.current_keycode == Some(keycode) {
                            state.repeat.current_keycode = None;
                        }

                        drop(state);
                        focused_window.handle_input(input);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn keymap_from_fd(context: &xkb::Context, fd: OwnedFd, size: usize) -> anyhow::Result<xkb::Keymap> {
    // SAFETY: The compositor doesn't modify the keymap after sending it, and the mapping is
    // private and read-only.
    let mapped_keymap = unsafe {
        memmap2::MmapOptions::new()
            .len(size)
            .map_copy_read_only(&File::from(fd))
    }
    .context("mapping the keymap")?;
    let keymap_text = mapped_keymap
        .split(|byte| *byte == 0)
        .next()
        .unwrap_or_default();
    // SAFETY: The context is valid, and libxkbcommon reads only `keymap_text.len()` bytes of
    // `keymap_text`, which outlives the call.
    let keymap = unsafe {
        xkb::ffi::xkb_keymap_new_from_buffer(
            context.get_raw_ptr(),
            keymap_text.as_ptr().cast(),
            keymap_text.len(),
            XKB_KEYMAP_FORMAT_TEXT_V1,
            KEYMAP_COMPILE_NO_FLAGS,
        )
    };
    anyhow::ensure!(
        !keymap.is_null(),
        "libxkbcommon could not compile the keymap"
    );
    // SAFETY: The keymap is non-null, and `Keymap` takes over the one reference that
    // `xkb_keymap_new_from_buffer` returned.
    Ok(unsafe { xkb::Keymap::from_raw_ptr(keymap) })
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        text_input: &zwp_text_input_v3::ZwpTextInputV3,
        event: <zwp_text_input_v3::ZwpTextInputV3 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        let client = this.get_client();
        let mut state = client.borrow_mut();
        if state.text_input.as_ref() != Some(text_input) {
            return;
        }
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                drop(state);
                ime_events::enter(&*this, surface.id());
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                drop(state);
                ime_events::leave(&*this, &surface.id());
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.ime.set_commit(text);
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state
                    .ime
                    .set_preedit(text.map(|text| Preedit::new(text, cursor_begin, cursor_end)));
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state.ime.set_delete(before_length, after_length);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                state.serial_tracker.update(SerialKind::InputMethod, serial);
                drop(state);
                ime_events::done(&*this, serial);
            }
            _ => {}
        }
    }
}

fn linux_button_to_gpui(button: u32) -> Option<MouseButton> {
    // These values are coming from <linux/input-event-codes.h>.
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;
    const BTN_SIDE: u32 = 0x113;
    const BTN_EXTRA: u32 = 0x114;
    const BTN_FORWARD: u32 = 0x115;
    const BTN_BACK: u32 = 0x116;

    Some(match button {
        BTN_LEFT => MouseButton::Left,
        BTN_RIGHT => MouseButton::Right,
        BTN_MIDDLE => MouseButton::Middle,
        BTN_BACK | BTN_SIDE => MouseButton::Navigate(NavigationDirection::Back),
        BTN_FORWARD | BTN_EXTRA => MouseButton::Navigate(NavigationDirection::Forward),
        _ => return None,
    })
}

fn dispatch_pointer_event(
    event: wl_pointer::Event,
    flush_hover: impl FnOnce(),
    dispatch: impl FnOnce(wl_pointer::Event),
) {
    if !matches!(
        event,
        wl_pointer::Event::Motion { .. } | wl_pointer::Event::Frame
    ) {
        flush_hover();
    }
    dispatch(event);
}

pub(super) fn dispatch_pointer_motion(
    window: &WaylandWindowStatePtr,
    immediate_motion: Option<MouseMoveEvent>,
) {
    if let Some(motion) = immediate_motion {
        window.handle_input(PlatformInput::MouseMove(motion));
    } else {
        // Queued hover still wakes parked windows and backed-off presents.
        window.schedule_frame_for_demand();
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        wl_pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        dispatch_pointer_event(
            event,
            || this.flush_hover_motion(),
            |event| this.handle_pointer_event(wl_pointer, event),
        );
    }
}

impl WaylandClientStatePtr {
    fn handle_pointer_event(&self, wl_pointer: &wl_pointer::WlPointer, event: wl_pointer::Event) {
        let client = self.get_client();
        let mut state = client.borrow_mut();
        if state.wl_pointer.as_ref() != Some(wl_pointer) {
            return;
        }

        // Axis events are read whole at the frame; ScrollFrame alone decides which events are axis events.
        let shift = state.modifiers.shift;
        let (vertical, horizontal) = (state.vertical_modifier, state.horizontal_modifier);
        if state
            .scroll_frame
            .event(&event, shift, vertical, horizontal)
        {
            return;
        }

        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let stale_effects = state.external_drags.on_pointer_enter();
                let ended_windows = state.apply_external_drag_effects(self, stale_effects);
                let position = point(px(surface_x as f32), px(surface_y as f32));
                state.serial_tracker.update(SerialKind::MouseEnter, serial);
                state.mouse_location = Some(position);
                state.button_pressed = None;
                state.buttons_down.clear();
                state.touch_cleared_hover = false;

                if let Some(window) = get_window(&mut state, &surface.id()) {
                    state.mouse_focused_window = Some(window.clone());

                    state.enter_token = None;
                    state.restore_cursor_after_hide();
                    if let Some(style) = state.cursor_style {
                        if let Some(cursor_shape_device) = &state.cursor_shape_device {
                            cursor_shape_device.set_shape(serial, to_shape(style));
                        } else {
                            let scale = window.primary_output_scale();
                            state.cursor.set_icon(
                                wl_pointer,
                                serial,
                                cursor_style_to_icon_names(style),
                                scale,
                            );
                        }
                    }
                    let modifiers = state.modifiers;
                    drop(state);
                    dispatch_ended_windows(ended_windows);
                    window.set_hovered(gpui::PointerHoverChange::Entered(Some(position)));
                    // No Motion follows Enter unless the pointer keeps moving, so synthesize
                    // a MouseMove to establish hover at the entry position.
                    window.handle_input(PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers,
                    }));
                } else if !ended_windows.is_empty() {
                    drop(state);
                    dispatch_ended_windows(ended_windows);
                }
            }
            wl_pointer::Event::Leave { .. } => {
                if let Some(focused_window) = state.mouse_focused_window.clone() {
                    let input = PlatformInput::MouseExited(MouseExitEvent {
                        position: state.mouse_location.unwrap(),
                        pressed_button: state.button_pressed,
                        modifiers: state.modifiers,
                    });
                    state.mouse_focused_window = None;
                    state.mouse_location = None;
                    state.button_pressed = None;
                    state.buttons_down.clear();
                    state.cursor_hidden_window = None;

                    drop(state);
                    focused_window.handle_input(input);
                    focused_window.set_hovered(gpui::PointerHoverChange::Exited);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if state.mouse_focused_window.is_none() {
                    return;
                }
                state.mouse_location = Some(point(px(surface_x as f32), px(surface_y as f32)));
                state.restore_cursor_after_hide();

                if let Some(window) = state.mouse_focused_window.clone() {
                    if window.is_blocked() {
                        let default_style = CursorStyle::Arrow;
                        if state.cursor_style != Some(default_style) {
                            let serial = state.serial_tracker.get(SerialKind::MouseEnter);
                            state.cursor_style = Some(default_style);

                            if let Some(cursor_shape_device) = &state.cursor_shape_device {
                                cursor_shape_device
                                    .set_shape(serial.as_raw(), to_shape(default_style));
                            } else {
                                // cursor-shape-v1 isn't supported, set the cursor using a surface.
                                let wl_pointer = state
                                    .wl_pointer
                                    .clone()
                                    .expect("window is focused by pointer");
                                let scale = window.primary_output_scale();
                                state.cursor.set_icon(
                                    &wl_pointer,
                                    serial.as_raw(),
                                    cursor_style_to_icon_names(default_style),
                                    scale,
                                );
                            }
                        }
                    }
                    if state
                        .keyboard_focused_window
                        .as_ref()
                        .is_some_and(|keyboard_window| window.ptr_eq(keyboard_window))
                    {
                        state.enter_token = None;
                    }
                    let motion = MouseMoveEvent {
                        position: state.mouse_location.unwrap(),
                        pressed_button: state.button_pressed,
                        modifiers: state.modifiers,
                    };
                    let immediate =
                        if state.buttons_down.is_empty() && !state.external_drags.is_active() {
                            state.hover_motion.push(motion);
                            None
                        } else {
                            Some(motion)
                        };
                    drop(state);
                    touch_events::pointer_motion(self, &window);
                    dispatch_pointer_motion(&window, immediate);
                }
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(button_state),
                ..
            } => {
                // Record presses only. Requests referencing this serial (popup grabs,
                // interactive moves) are declined when given a release serial.
                let mut ended_windows = Vec::new();
                match button_state {
                    wl_pointer::ButtonState::Pressed => {
                        let stale_effects = state.external_drags.on_pointer_button_pressed(serial);
                        ended_windows = state.apply_external_drag_effects(self, stale_effects);
                        let focused_surface = state
                            .mouse_focused_window
                            .as_ref()
                            .map(|window| window.surface());
                        state.serial_tracker.update_with_focused_surface(
                            SerialKind::MousePress,
                            serial,
                            focused_surface,
                        );
                        state.buttons_down.insert(button);
                    }
                    wl_pointer::ButtonState::Released => {
                        state.buttons_down.remove(&button);
                    }
                    _ => {}
                }
                if !ended_windows.is_empty() {
                    drop(state);
                    dispatch_ended_windows(ended_windows);
                    state = client.borrow_mut();
                }
                let button = linux_button_to_gpui(button);
                let Some(button) = button else { return };
                if state.mouse_focused_window.is_none() {
                    return;
                }
                if let Some(window) = state.mouse_focused_window.clone() {
                    drop(state);
                    touch_events::pointer_button(self, &window);
                    state = client.borrow_mut();
                }
                match button_state {
                    wl_pointer::ButtonState::Pressed => {
                        let position = state.mouse_location.unwrap();
                        drop(state);
                        touch_events::pointer_pressed(self, button, position, Instant::now());
                        state = client.borrow_mut();

                        state.button_pressed = Some(button);

                        if let Some(window) = state.mouse_focused_window.clone() {
                            let input = PlatformInput::MouseDown(MouseDownEvent {
                                button,
                                position: state.mouse_location.unwrap(),
                                modifiers: state.modifiers,
                                click_count: state.click.count(),
                                first_mouse: state.enter_token.take().is_some(),
                            });
                            drop(state);
                            window.handle_input(input);
                        }
                    }
                    wl_pointer::ButtonState::Released => {
                        state.button_pressed = None;

                        if let Some(window) = state.mouse_focused_window.clone() {
                            let input = PlatformInput::MouseUp(MouseUpEvent {
                                button,
                                position: state.mouse_location.unwrap(),
                                modifiers: state.modifiers,
                                click_count: state.click.count(),
                            });
                            drop(state);
                            window.handle_input(input);
                        }
                    }
                    _ => {}
                }
            }

            wl_pointer::Event::Frame => {
                let scrolls = state.scroll_frame.frame();
                if !scrolls.is_empty()
                    && let Some(window) = state.mouse_focused_window.clone()
                {
                    let position = state.mouse_location.unwrap();
                    let modifiers = state.modifiers;
                    drop(state);
                    self.flush_hover_motion();
                    for (touch_phase, delta, timestamp_ms) in scrolls {
                        window.handle_input_with_timestamp(
                            PlatformInput::Scroll(ScrollEvent {
                                position,
                                delta,
                                modifiers,
                                touch_phase,
                                source: ScrollSource::Pointer,
                            }),
                            timestamp_ms,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        let client = this.get_client();
        let mut state = client.borrow_mut();
        if state.wl_touch.as_ref() != Some(touch) {
            return;
        }
        match event {
            wl_touch::Event::Down {
                serial,
                surface,
                id,
                x,
                y,
                ..
            } => {
                let surface = get_window(&mut state, &surface.id()).map(|_| surface.id());
                drop(state);
                touch_events::down(
                    this,
                    id,
                    surface,
                    point(px(x as f32), px(y as f32)),
                    Instant::now(),
                    serial,
                );
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                drop(state);
                touch_events::motion(this, id, point(px(x as f32), px(y as f32)));
            }
            wl_touch::Event::Up { id, .. } => {
                drop(state);
                touch_events::up(this, id);
            }
            wl_touch::Event::Cancel => {
                drop(state);
                touch_events::cancel(this);
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_pointer_gestures_v1::ZwpPointerGesturesV1, ()> for WaylandClientStatePtr {
    fn event(
        _this: &mut Self,
        _: &zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        _: <zwp_pointer_gestures_v1::ZwpPointerGesturesV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The gesture manager doesn't generate events
    }
}

impl Dispatch<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1, ()>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        _: &zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
        event: <zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        use gpui::PinchEvent;

        let client = this.get_client();
        let mut state = client.borrow_mut();

        let Some(window) = state.mouse_focused_window.clone() else {
            return;
        };

        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin {
                serial: _,
                time: _,
                surface: _,
                fingers: _,
            } => {
                state.pinch_scale = 1.0;
                let input = PlatformInput::Pinch(PinchEvent {
                    position: state.mouse_location.unwrap_or(point(px(0.0), px(0.0))),
                    delta: 0.0,
                    modifiers: state.modifiers,
                    phase: TouchPhase::Started,
                });
                drop(state);
                window.handle_input(input);
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { time: _, scale, .. } => {
                let new_absolute_scale = scale as f32;
                let previous_scale = state.pinch_scale;
                let zoom_delta = new_absolute_scale - previous_scale;
                state.pinch_scale = new_absolute_scale;

                let input = PlatformInput::Pinch(PinchEvent {
                    position: state.mouse_location.unwrap_or(point(px(0.0), px(0.0))),
                    delta: zoom_delta,
                    modifiers: state.modifiers,
                    phase: TouchPhase::Moved,
                });
                drop(state);
                window.handle_input(input);
            }
            zwp_pointer_gesture_pinch_v1::Event::End {
                serial: _,
                time: _,
                cancelled: _,
            } => {
                state.pinch_scale = 1.0;
                let input = PlatformInput::Pinch(PinchEvent {
                    position: state.mouse_location.unwrap_or(point(px(0.0), px(0.0))),
                    delta: 0.0,
                    modifiers: state.modifiers,
                    phase: TouchPhase::Ended,
                });
                drop(state);
                window.handle_input(input);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ObjectId> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: <wp_fractional_scale_v1::WpFractionalScaleV1 as Proxy>::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };

        drop(state);
        window.handle_fractional_scale_event(event);
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ObjectId>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        surface_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();
        let Some(window) = get_window(&mut state, surface_id) else {
            return;
        };

        drop(state);
        window.handle_toplevel_decoration_event(event);
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        device: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        this.flush_hover_motion();
        let client = this.get_client();
        let mut state = client.borrow_mut();

        if state.data_device.as_ref() != Some(device) {
            if let wl_data_device::Event::DataOffer { id } = event {
                id.destroy();
            }
            return;
        }

        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.data_offers.push(DataOffer::new(id));
                if state.data_offers.len() > crate::linux::transfer::TYPE_LIMIT {
                    state.data_offers.remove(0);
                }
            }
            wl_data_device::Event::Selection { id } => {
                let offer = id.and_then(|id| {
                    state
                        .data_offers
                        .iter()
                        .position(|offer| offer.inner.id() == id.id())
                        .map(|index| state.data_offers.remove(index))
                });
                state.clipboard.selection.set_offer(offer);
                crate::linux::transfer::notify_clipboard(
                    &state.common,
                    gpui::ClipboardChange {
                        primary: false,
                        generation: state.clipboard.selection.generation,
                        owned: state.clipboard.selection.contents.is_some(),
                        error: None,
                    },
                );
                drop(state);
                this.prefetch(false);
            }

            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                state.serial_tracker.update(SerialKind::DataDevice, serial);
                state.drag.clear();
                let Some(id) = id else {
                    return;
                };
                let Some(index) = state
                    .data_offers
                    .iter()
                    .position(|offer| offer.inner.id() == id.id())
                else {
                    return;
                };
                let offer = state.data_offers.remove(index);
                let window = get_window(&mut state, &surface.id());
                let Some((offer, window)) = state.drag.target(offer, window) else {
                    return;
                };
                let common = state.common.clone();
                let arbitrary = common.borrow().callbacks.native_drop.is_some();
                let generation = state.drag.generation;
                let event = gpui::NativeDragOffer {
                    window: window.handle(),
                    position: Point::new(x.into(), y.into()),
                    offered_types: offer.mime_types.clone().into(),
                    modifiers: state.modifiers,
                };
                drop(state);
                let actions = crate::linux::transfer::destination_actions(&common, event);
                let mut state = client.borrow_mut();
                let Some(offer) = state.drag.resume(generation, offer) else {
                    return;
                };
                let own = state.external_drags.own_offer(&offer);
                let selection = super::drag::accept_offer_with_actions(
                    &offer.inner,
                    serial,
                    &offer.mime_types,
                    arbitrary,
                    actions,
                );
                let state = &mut *state;
                let connection = &state.clipboard.connection;
                let Some(request) = state.drag.enter(
                    offer,
                    window,
                    Point::new(x.into(), y.into()),
                    serial,
                    selection,
                    || {
                        connection
                            .flush()
                            .map_err(crate::linux::transfer::transport)
                    },
                ) else {
                    return;
                };
                state.drag.own = own;
                let generation = request.generation;
                let task = state
                    .common
                    .borrow()
                    .background_executor
                    .spawn(async move { request.run() });
                let this = this.clone();
                state
                    .common
                    .borrow()
                    .foreground_executor
                    .spawn(async move {
                        let result = task.await;
                        let Some(client) = this.0.upgrade() else {
                            return;
                        };
                        if !client.borrow_mut().drag.publish(generation, result) {
                            return;
                        }
                        this.dispatch_native_drop();
                    })
                    .detach();
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                drop(state);
                super::drag_events::motion(this, Point::new(x.into(), y.into()));
            }
            wl_data_device::Event::Leave => {
                let window = state.drag.window.clone();
                let entered = state.drag.entered;
                let left = state.drag.leave();
                drop(state);
                if left
                    && entered
                    && let Some(window) = window
                {
                    window.handle_input(PlatformInput::FileDrop(FileDropEvent::Exited));
                }
            }
            wl_data_device::Event::Drop => {
                state.drag.drop_pending();
                drop(state);
                this.dispatch_native_drop();
            }
            _ => {}
        }
    }

    event_created_child!(WaylandClientStatePtr, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        data_offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                if let Some(offer) = state
                    .data_offers
                    .iter_mut()
                    .find(|offer| offer.inner.id() == data_offer.id())
                {
                    offer.add_mime_type(mime_type);
                }
            }
            wl_data_offer::Event::SourceActions { source_actions } => {
                if let Some(offer) = state
                    .data_offers
                    .iter_mut()
                    .find(|offer| offer.inner.id() == data_offer.id())
                {
                    offer.source_actions = Some(match source_actions {
                        WEnum::Value(actions) => actions,
                        WEnum::Unknown(bits) => DndAction::from_bits_truncate(bits),
                    });
                }
            }
            wl_data_offer::Event::Action { dnd_action } => {
                drop(state);
                super::drag_events::action(
                    this,
                    |offer| offer.inner.id() == data_offer.id(),
                    dnd_action,
                );
            }
            _ => (),
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, SourceData> for WaylandClientStatePtr {
    fn event(
        this: &mut Self,
        data_source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        source: &SourceData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        match (source.kind, event) {
            (DataSourceKind::Clipboard, wl_data_source::Event::Send { mime_type, fd }) => {
                source.send(&mime_type, fd, &state.common.borrow().background_executor);
            }
            (DataSourceKind::Clipboard, wl_data_source::Event::Cancelled) => {
                if state.clipboard.selection.cancel_source(source) {
                    crate::linux::transfer::notify_clipboard(
                        &state.common,
                        gpui::ClipboardChange {
                            primary: false,
                            generation: state.clipboard.selection.generation,
                            owned: false,
                            error: None,
                        },
                    );
                }
                data_source.destroy();
            }
            (DataSourceKind::Drag, wl_data_source::Event::Send { mime_type, fd }) => {
                source.send(&mime_type, fd, &state.common.borrow().background_executor);
            }
            (DataSourceKind::Drag, event) => {
                let event = match event {
                    wl_data_source::Event::Action { dnd_action } => {
                        DragSourceEvent::Action(match dnd_action {
                            WEnum::Value(DndAction::Copy) => Some(gpui::NativeDragAction::Copy),
                            WEnum::Value(DndAction::Move) => Some(gpui::NativeDragAction::Move),
                            _ => None,
                        })
                    }
                    wl_data_source::Event::DndDropPerformed => DragSourceEvent::DropPerformed,
                    wl_data_source::Event::DndFinished => DragSourceEvent::Finished,
                    wl_data_source::Event::Cancelled => DragSourceEvent::Cancelled,
                    _ => return,
                };
                let defer_ended = state.drag.offer.is_some()
                    && state.drag.own
                    && state
                        .external_drags
                        .active_window()
                        .is_some_and(|active_window| {
                            state
                                .drag
                                .window
                                .as_ref()
                                .is_some_and(|drop_window| drop_window.ptr_eq(active_window))
                        });
                let effects =
                    state
                        .external_drags
                        .on_source_event(&data_source.id(), event, defer_ended);
                let ended_windows = state.apply_external_drag_effects(this, effects);
                drop(state);
                dispatch_ended_windows(ended_windows);
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        device: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        if state.primary_selection.as_ref() != Some(device) {
            if let zwp_primary_selection_device_v1::Event::DataOffer { offer } = event {
                offer.destroy();
            }
            return;
        }

        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                state.primary_data_offer = Some(DataOffer::new(offer));
            }
            zwp_primary_selection_device_v1::Event::Selection { id: data_offer } => {
                let offer = data_offer.and_then(|id| {
                    state
                        .primary_data_offer
                        .take()
                        .filter(|offer| offer.inner.id() == id.id())
                });
                state.clipboard.primary.set_offer(offer);
                crate::linux::transfer::notify_clipboard(
                    &state.common,
                    gpui::ClipboardChange {
                        primary: true,
                        generation: state.clipboard.primary.generation,
                        owned: state.clipboard.primary.contents.is_some(),
                        error: None,
                    },
                );
                drop(state);
                this.prefetch(true);
            }
            _ => {}
        }
    }

    event_created_child!(WaylandClientStatePtr, zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        data_offer: &zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event
            && let Some(offer) = state.primary_data_offer.as_mut()
            && offer.inner.id() == data_offer.id()
        {
            offer.add_mime_type(mime_type);
        }
    }
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, SourceData>
    for WaylandClientStatePtr
{
    fn event(
        this: &mut Self,
        selection_source: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        source: &SourceData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let client = this.get_client();
        let mut state = client.borrow_mut();

        match event {
            zwp_primary_selection_source_v1::Event::Send { mime_type, fd } => {
                source.send(&mime_type, fd, &state.common.borrow().background_executor);
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                if state.clipboard.primary.cancel_source(source) {
                    crate::linux::transfer::notify_clipboard(
                        &state.common,
                        gpui::ClipboardChange {
                            primary: true,
                            generation: state.clipboard.primary.generation,
                            owned: false,
                            error: None,
                        },
                    );
                }
                selection_source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmDialogV1, ()> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &XdgWmDialogV1,
        _: <XdgWmDialogV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgDialogV1, ()> for WaylandClientStatePtr {
    fn event(
        _state: &mut Self,
        _proxy: &XdgDialogV1,
        _event: <XdgDialogV1 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_agree_on_a_scale_only_when_all_have_it() {
        assert_eq!(agreed_scale([2]), Some(2));
        assert_eq!(agreed_scale([2, 2, 2]), Some(2));
        assert_eq!(agreed_scale([2, 1]), None);
        assert_eq!(agreed_scale([]), None);
    }

    #[test]
    fn latest_hover_motion_is_dispatched_before_button_input() {
        let hover = RefCell::new(HoverMotion::default());
        let delivered = RefCell::new(Vec::new());
        let dispatch = |event| {
            dispatch_pointer_event(
                event,
                || {
                    if let Some(motion) = hover.borrow_mut().take() {
                        delivered
                            .borrow_mut()
                            .push(PlatformInput::MouseMove(motion));
                    }
                },
                |event| match event {
                    wl_pointer::Event::Motion {
                        surface_x,
                        surface_y,
                        ..
                    } => hover.borrow_mut().push(MouseMoveEvent {
                        position: point(px(surface_x as f32), px(surface_y as f32)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    wl_pointer::Event::Button { button, .. } => {
                        let input = PlatformInput::MouseDown(MouseDownEvent {
                            button: linux_button_to_gpui(button).unwrap(),
                            position: point(px(5.0), px(1.0)),
                            modifiers: Modifiers::default(),
                            click_count: 1,
                            first_mouse: false,
                        });
                        delivered.borrow_mut().push(input);
                    }
                    wl_pointer::Event::Frame => {}
                    _ => unreachable!(),
                },
            );
        };
        for x in 1..=5 {
            dispatch(wl_pointer::Event::Motion {
                time: x,
                surface_x: f64::from(x),
                surface_y: 1.0,
            });
            dispatch(wl_pointer::Event::Frame);
        }
        assert!(delivered.borrow().is_empty());

        dispatch(wl_pointer::Event::Button {
            serial: 1,
            time: 6,
            button: 0x110,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
        });
        assert!(matches!(
            delivered.borrow().as_slice(),
            [PlatformInput::MouseMove(motion), PlatformInput::MouseDown(button)]
                if motion.position == point(px(5.0), px(1.0))
                    && button.button == MouseButton::Left
        ));
        assert!(hover.borrow_mut().take().is_none());
    }

    #[test]
    fn key_repeat_keeps_cadence_with_dispatch_jitter() {
        let deadline = Instant::now();
        let interval = Duration::from_millis(20);
        for now in [deadline, deadline + Duration::from_millis(2)] {
            assert_eq!(
                next_key_repeat(deadline, now, interval),
                deadline + interval
            );
        }
    }

    #[test]
    fn key_repeat_drops_ticks_missed_during_a_stall() {
        let deadline = Instant::now();
        let interval = Duration::from_millis(20);
        for now in [deadline + interval, deadline + Duration::from_millis(200)] {
            assert_eq!(next_key_repeat(deadline, now, interval), now + interval);
        }
    }

    #[test]
    fn rejects_required_globals_below_supported_versions() {
        assert!(wl_seat_version(4).is_err());
        assert!(wl_output_version(1).is_err());
        assert_eq!(wl_seat_version(5).expect("minimum seat version"), 5);
        assert_eq!(wl_output_version(2).expect("minimum output version"), 2);
    }

    #[test]
    fn only_keys_the_keymap_repeats_start_a_repeat() {
        let keymap = us_keymap();
        let key = |name| keymap.key_by_name(name).expect("key in the us keymap");
        let (letter, caps_lock) = (key("AC01"), key("CAPS"));
        let mut repeat = KeyRepeat {
            characters_per_second: 25,
            delay: Duration::from_millis(500),
            current_id: 0,
            current_keycode: None,
        };
        assert_eq!(repeat.press(caps_lock, keymap.key_repeats(caps_lock)), None);
        assert_eq!(repeat.current_keycode, None);

        let first = repeat.press(letter, keymap.key_repeats(letter));
        assert!(first.is_some());
        assert_eq!(repeat.current_keycode, Some(letter));
        // The letter is still held, so its timer goes on.
        assert_eq!(repeat.press(caps_lock, keymap.key_repeats(caps_lock)), None);
        assert_eq!(Some(repeat.current_id), first);
        assert_eq!(repeat.current_keycode, Some(letter));
    }

    #[test]
    fn a_repeat_rate_of_zero_starts_no_repeat() {
        let mut repeat = KeyRepeat {
            characters_per_second: 0,
            delay: Duration::from_millis(500),
            current_id: 0,
            current_keycode: None,
        };
        assert_eq!(repeat.press(xkb::Keycode::new(38), true), None);
    }

    // A compositor sends a compiled keymap, so compile one and reload its text as the client does.
    fn us_keymap() -> xkb::Keymap {
        let names_context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let compiled = xkb::Keymap::new_from_names(
            &names_context,
            "",
            "pc105",
            "us",
            "",
            None,
            KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("test keymap should compile");
        let context = new_xkb_context().expect("xkb context");
        xkb::Keymap::new_from_string(
            &context,
            compiled.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("compositor keymap text should load")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_keymap_up_to_its_nul_terminator() {
        use std::io::Write as _;
        let context = new_xkb_context().unwrap();
        let expected = us_keymap().get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        for trailing_nul_bytes in [0, 1, 3] {
            // SAFETY: memfd_create returns a new owned descriptor on success.
            let fd = unsafe { libc::memfd_create(c"gpui-keymap".as_ptr(), libc::MFD_CLOEXEC) };
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            let mut keymap_file = unsafe { File::from_raw_fd(fd) };
            keymap_file.write_all(expected.as_bytes()).unwrap();
            keymap_file
                .write_all(&[0; 3][..trailing_nul_bytes])
                .unwrap();
            let parsed = keymap_from_fd(
                &context,
                keymap_file.into(),
                expected.len() + trailing_nul_bytes,
            )
            .unwrap();
            assert_eq!(parsed.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1), expected);
        }
    }

    #[test]
    fn keyboard_input_before_a_keymap_is_dropped_until_one_arrives() {
        // Linux evdev code of A, as wl_keyboard.key sends it.
        let key_a = 30;
        let keymap = us_keymap();
        let control = 1 << keymap.mod_get_index(xkb::MOD_NAME_CTRL);
        let caps_lock = 1 << keymap.mod_get_index(xkb::MOD_NAME_CAPS);

        assert!(keyboard_modifiers(None, control, 0, caps_lock, 0).is_none());
        assert!(keyboard_key(None, key_a).is_none());

        let mut keymap_state = xkb::State::new(&keymap);
        let (_, keycode, keysym) =
            keyboard_key(Some(&keymap_state), key_a).expect("key read after the keymap");
        assert_eq!(keycode, Keycode::from(key_a + MIN_KEYCODE));
        assert_eq!(keysym, xkb::Keysym::a);
        let (old_layout, modifiers, capslock) =
            keyboard_modifiers(Some(&mut keymap_state), control, 0, caps_lock, 0)
                .expect("modifiers read after the keymap");
        assert_eq!(old_layout, 0);
        assert!(modifiers.control && !modifiers.shift && !modifiers.alt);
        assert!(capslock.on);
    }

    #[test]
    fn keypad_keys_carry_keypad_identity_without_changing_key() {
        let keymap = us_keymap();
        let num_lock = 1 << keymap.mod_get_index(xkb::MOD_NAME_NUM);
        // Linux evdev codes, as wl_keyboard.key sends them.
        let (key_kp1, key_1, key_kpenter) = (79, 2, 96);
        let mut num_lock_state = xkb::State::new(&keymap);
        num_lock_state.update_mask(0, 0, num_lock, 0, 0, 0);
        let no_lock_state = xkb::State::new(&keymap);
        let keystroke_for = |state: &xkb::State, key: u32| {
            keystroke_from_xkb(
                state,
                modifiers_from_xkb(state),
                Keycode::from(key + MIN_KEYCODE),
            )
        };

        // NumLock on: KP_1 keeps key "1" and key_char "1", flagged as keypad.
        let keystroke = keystroke_for(&num_lock_state, key_kp1);
        assert_eq!(keystroke.key, "1");
        assert_eq!(keystroke.key_char.as_deref(), Some("1"));
        assert!(keystroke.is_keypad);
        // The main-row 1 is never keypad, with or without NumLock.
        for state in [&num_lock_state, &no_lock_state] {
            let keystroke = keystroke_for(state, key_1);
            assert_eq!(keystroke.key, "1");
            assert_eq!(keystroke.key_char.as_deref(), Some("1"));
            assert!(!keystroke.is_keypad);
        }
        // NumLock off: the same key is KP_End, still keypad.
        let keystroke = keystroke_for(&no_lock_state, key_kp1);
        assert_eq!(keystroke.key, "end");
        assert_eq!(keystroke.key_char, None);
        assert!(keystroke.is_keypad);
        // KP_Enter keeps the key name of Return.
        let keystroke = keystroke_for(&no_lock_state, key_kpenter);
        assert_eq!(keystroke.key, "enter");
        assert!(keystroke.is_keypad);
    }

    #[test]
    fn builds_terminated_uri_list_for_each_dragged_path() {
        let paths = gpui::FileDragPaths::new([
            (PathBuf::from("/tmp/first"), false),
            (PathBuf::from("/tmp/nested directory"), true),
        ]);

        assert_eq!(
            file_uri_list(&paths),
            "file:///tmp/first\r\nfile:///tmp/nested%20directory\r\n"
        );
    }

    #[test]
    fn skips_paths_that_have_no_file_url() {
        let paths = gpui::FileDragPaths::new([
            (PathBuf::from("relative/path"), false),
            (PathBuf::from("/tmp/absolute"), false),
        ]);

        assert_eq!(file_uri_list(&paths), "file:///tmp/absolute\r\n");
    }

    #[test]
    fn builds_empty_uri_list_without_convertible_paths() {
        assert!(file_uri_list(&gpui::FileDragPaths::default()).is_empty());
        assert!(
            file_uri_list(&gpui::FileDragPaths::new([(
                PathBuf::from("relative"),
                false
            )]))
            .is_empty()
        );
    }
}

impl WaylandClientStatePtr {
    fn prefetch(&self, primary: bool) {
        let Some(client) = self.0.upgrade() else {
            return;
        };
        let mut state = client.borrow_mut();
        let connection = state.clipboard.connection.clone();
        let image_preferences = state.common.borrow().clipboard_images.borrow().clone();
        let background = state.common.borrow().background_executor.clone();
        let foreground = state.common.borrow().foreground_executor.clone();
        let request = if primary {
            state
                .clipboard
                .primary
                .prepare(&connection, image_preferences)
                .map(|request| {
                    request.map(|request| {
                        (
                            request.generation,
                            background.spawn(async move { request.run() }),
                        )
                    })
                })
        } else {
            state
                .clipboard
                .selection
                .prepare(&connection, image_preferences)
                .map(|request| {
                    request.map(|request| {
                        (
                            request.generation,
                            background.spawn(async move { request.run() }),
                        )
                    })
                })
        };
        let (generation, task) = match request {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(error) => {
                let generation = if primary {
                    state.clipboard.primary.generation
                } else {
                    state.clipboard.selection.generation
                };
                if primary {
                    state
                        .clipboard
                        .primary
                        .complete_read(generation, Err(error.clone()));
                } else {
                    state
                        .clipboard
                        .selection
                        .complete_read(generation, Err(error.clone()));
                }
                crate::linux::transfer::notify_clipboard(
                    &state.common,
                    gpui::ClipboardChange {
                        primary,
                        generation,
                        owned: false,
                        error: Some(error),
                    },
                );
                return;
            }
        };
        let this = self.clone();
        foreground
            .spawn(async move {
                let result = task.await;
                let Some(client) = this.0.upgrade() else {
                    return;
                };
                let mut state = client.borrow_mut();
                ReadCompletion::publish(result, |result| {
                    let error = result.as_ref().err().cloned();
                    let current = if primary {
                        state.clipboard.primary.complete_read(generation, result)
                    } else {
                        state.clipboard.selection.complete_read(generation, result)
                    };
                    if current && let Some(error) = error {
                        crate::linux::transfer::notify_clipboard(
                            &state.common,
                            gpui::ClipboardChange {
                                primary,
                                generation,
                                owned: false,
                                error: Some(error),
                            },
                        );
                    }
                });
            })
            .detach();
    }

    fn dispatch_native_drop(&self) {
        super::drag_events::dispatch(self);
    }
}

fn dispatch_ended_windows(windows: Vec<WaylandWindowStatePtr>) {
    for window in windows {
        window.handle_input(PlatformInput::FileDrop(FileDropEvent::Ended));
    }
}

fn dispatch_drag_ended(
    loop_handle: &LoopHandle<'static, ()>,
    pending: Rc<Cell<bool>>,
    dispatch: impl FnOnce(PlatformInput) + 'static,
) {
    // App-driven cancellation still holds the App and Window until this dispatch returns.
    pending.set(true);
    loop_handle.insert_idle(move |_| {
        dispatch(PlatformInput::FileDrop(FileDropEvent::Ended));
        pending.set(false);
    });
}

#[cfg(test)]
mod drag_origin_tests {
    use super::{DragOrigin, MouseButton, SerialKind, SerialTracker, drag_serial};

    #[gpui::test]
    fn keyboard_drag_cancel_delivers_ended_after_app_update(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, CursorStyle, Empty, ExternalDragPayload, FileDragPaths};
        use std::cell::Cell;

        let window = cx.add_window(|_, _| Empty);
        let native = cx
            .platform()
            .window(window.into())
            .expect("open simulated window");
        native.set_start_external_drag_result(true);
        let mut event_loop = calloop::EventLoop::try_new().unwrap();
        let loop_handle = event_loop.handle();
        let delivered = super::Rc::new(Cell::new(0));
        let pending = super::Rc::new(Cell::new(false));
        let resolved = super::Rc::new(Cell::new(0));
        native.set_external_drag_ready_handler({
            let pending = pending.clone();
            move || !pending.get()
        });
        native.set_cancel_external_drag_handler({
            let mut live = true;
            let delivered = delivered.clone();
            let app = cx.to_async();
            let pending = pending.clone();
            move |native| {
                if !std::mem::take(&mut live) {
                    return false;
                }
                let native = native.clone();
                let delivered = delivered.clone();
                let app = app.clone();
                super::dispatch_drag_ended(&loop_handle, pending.clone(), move |input| {
                    assert!(matches!(
                        input,
                        super::PlatformInput::FileDrop(super::FileDropEvent::Ended)
                    ));
                    native.simulate_input(input);
                    assert!(
                        app.try_update(|_| ()).is_ok(),
                        "Ended re-entered the input callback while the App was borrowed"
                    );
                    delivered.set(delivered.get() + 1);
                });
                true
            }
        });
        cx.update_window(window.into(), |_, window, cx| {
            let view = cx.new(|_| Empty);
            cx.start_drag(
                (),
                view,
                gpui::point(gpui::px(0.), gpui::px(0.)),
                Some(Box::new(|_, _| {
                    Some(ExternalDragPayload::Files(FileDragPaths::new([(
                        std::path::PathBuf::from("/tmp/keyboard-drag-cancel"),
                        false,
                    )])))
                })),
            );
            assert!(window.start_keyboard_external_drag(cx));
            assert!(!cx.has_active_drag());
            assert!(window.cancel_drag(cx));
            assert!(
                !window.cancel_drag(cx),
                "the native session is consumed once"
            );
            assert_eq!(delivered.get(), 0, "Ended must not re-enter the App update");
            assert!(pending.get(), "native hand-off must wait for the old Ended");
            let view = cx.new(|_| Empty);
            let resolver_calls = resolved.clone();
            cx.start_drag(
                "replacement",
                view,
                gpui::point(gpui::px(0.), gpui::px(0.)),
                Some(Box::new(move |_, _| {
                    resolver_calls.set(resolver_calls.get() + 1);
                    Some(ExternalDragPayload::Files(FileDragPaths::new([(
                        std::path::PathBuf::from("/tmp/replacement-drag"),
                        false,
                    )])))
                })),
            );
            assert!(cx.set_active_drag_cursor_style(CursorStyle::Crosshair, window));
            window.dispatch_event(
                super::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: gpui::point(gpui::px(-1.), gpui::px(-1.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Default::default(),
                }),
                cx,
            );
            assert_eq!(
                resolved.get(),
                0,
                "pending Ended must not consume a pointer resolver"
            );
            assert!(!window.start_keyboard_external_drag(cx));
            assert!(
                cx.has_active_drag(),
                "the replacement remains available for retry"
            );
        })
        .unwrap();
        event_loop
            .dispatch(std::time::Duration::ZERO, &mut ())
            .unwrap();
        assert_eq!(delivered.get(), 1);
        assert!(
            !pending.get(),
            "native hand-off resumes after Ended dispatch"
        );
        cx.update_window(window.into(), |_, window, cx| {
            assert!(
                cx.has_active_drag(),
                "old Ended must preserve the replacement drag"
            );
            assert!(window.start_keyboard_external_drag(cx));
        })
        .unwrap();
        native.simulate_input(super::PlatformInput::FileDrop(
            super::FileDropEvent::OwnDragEntered {
                position: gpui::point(gpui::px(10.), gpui::px(10.)),
                paths: gpui::ExternalPaths(
                    [std::path::PathBuf::from("/tmp/replacement-drag")]
                        .into_iter()
                        .collect(),
                ),
            },
        ));
        cx.update(|cx| {
            assert_eq!(cx.active_drag_cursor_style(), Some(CursorStyle::Crosshair));
        });
        assert_eq!(
            resolved.get(),
            1,
            "the refused hand-off keeps its resolved payload"
        );
        event_loop
            .dispatch(std::time::Duration::ZERO, &mut ())
            .unwrap();
        assert_eq!(delivered.get(), 1, "Ended must be delivered only once");
    }

    fn tracker(mouse: Option<u32>, key: Option<u32>) -> SerialTracker {
        let mut serials = SerialTracker::new();
        if let Some(mouse) = mouse {
            serials.update(SerialKind::MousePress, mouse);
        }
        if let Some(key) = key {
            serials.update(SerialKind::KeyPress, key);
        }
        serials
    }

    #[test]
    fn pointer_drag_keeps_the_held_button_rule_and_press_serial() {
        let serials = tracker(Some(7), Some(9));
        let left = Some(MouseButton::Left);
        for hyprland in [true, false] {
            assert_eq!(
                drag_serial(
                    DragOrigin::Pointer,
                    left,
                    true,
                    true,
                    false,
                    hyprland,
                    &serials
                ),
                Some(7)
            );
            assert_eq!(
                drag_serial(
                    DragOrigin::Pointer,
                    None,
                    true,
                    true,
                    false,
                    hyprland,
                    &serials
                ),
                None
            );
            assert_eq!(
                drag_serial(
                    DragOrigin::Pointer,
                    left,
                    false,
                    true,
                    false,
                    hyprland,
                    &serials
                ),
                None
            );
            assert_eq!(
                drag_serial(
                    DragOrigin::Pointer,
                    left,
                    true,
                    true,
                    true,
                    hyprland,
                    &serials
                ),
                None
            );
        }
    }

    #[test]
    fn keyboard_drag_needs_no_button_and_uses_the_newest_press_serial() {
        let key_last = tracker(Some(7), Some(9));
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                true,
                false,
                true,
                &key_last
            ),
            Some(9)
        );
        let mut mouse_last = tracker(Some(7), Some(9));
        mouse_last.update(SerialKind::MousePress, 11);
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                true,
                false,
                true,
                &mouse_last
            ),
            Some(11)
        );
        let left = Some(MouseButton::Left);
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                left,
                true,
                true,
                false,
                true,
                &key_last
            ),
            None
        );
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                false,
                false,
                true,
                &key_last
            ),
            None
        );
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                false,
                true,
                false,
                true,
                &key_last
            ),
            None
        );
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                true,
                true,
                true,
                &key_last
            ),
            None
        );
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                true,
                false,
                true,
                &tracker(None, None)
            ),
            None
        );
    }

    #[test]
    fn keyboard_drag_is_refused_off_hyprland() {
        let key_last = tracker(Some(7), Some(9));
        assert_eq!(
            drag_serial(
                DragOrigin::Keyboard,
                None,
                true,
                true,
                false,
                false,
                &key_last
            ),
            None
        );
    }
}

#[cfg(test)]
mod wayland_dispatch_tests {
    use super::{
        Connection, Dispatch, DispatchError, Proxy, QueueHandle, Rc, RefCell, UnixStream,
        WaylandSource, WlCallback, dispatch_wayland_queue, wl_callback,
    };
    use std::io::{Read as _, Write as _};
    use std::time::Duration;
    use wayland_backend::client::WaylandError;
    use wayland_backend::protocol::ProtocolError;

    struct WaylandDispatchTestState {
        callback_data: Vec<u32>,
        on_done: Option<Box<dyn FnMut(u32, &Connection)>>,
    }

    impl WaylandDispatchTestState {
        fn new() -> Self {
            Self {
                callback_data: Vec::new(),
                on_done: None,
            }
        }
    }

    impl Dispatch<WlCallback, ()> for WaylandDispatchTestState {
        fn event(
            state: &mut Self,
            _: &WlCallback,
            event: wl_callback::Event,
            _: &(),
            conn: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_callback::Event::Done { callback_data } = event {
                state.callback_data.push(callback_data);
                if let Some(mut on_done) = state.on_done.take() {
                    on_done(callback_data, conn);
                }
            }
        }
    }

    fn encode_wl_display_error(object_id: u32, code: u32, message: &str) -> Vec<u8> {
        let mut message_bytes = message.as_bytes().to_vec();
        message_bytes.push(0);
        let str_len = message_bytes.len() as u32;
        while !message_bytes.len().is_multiple_of(4) {
            message_bytes.push(0);
        }
        let total_size = (8 + 4 + 4 + 4 + message_bytes.len()) as u32;
        let mut buf = Vec::with_capacity(total_size as usize);
        buf.extend_from_slice(&1u32.to_ne_bytes());
        buf.extend_from_slice(&(total_size << 16).to_ne_bytes());
        buf.extend_from_slice(&object_id.to_ne_bytes());
        buf.extend_from_slice(&code.to_ne_bytes());
        buf.extend_from_slice(&str_len.to_ne_bytes());
        buf.extend_from_slice(&message_bytes);
        buf
    }

    fn encode_wl_callback_done(callback_id: u32, callback_data: u32) -> [u8; 12] {
        let mut buf = [0u8; 12];
        buf[0..4].copy_from_slice(&callback_id.to_ne_bytes());
        buf[4..8].copy_from_slice(&(12u32 << 16).to_ne_bytes());
        buf[8..12].copy_from_slice(&callback_data.to_ne_bytes());
        buf
    }

    fn encode_wl_display_delete_id(object_id: u32) -> [u8; 12] {
        let mut buf = [0u8; 12];
        buf[0..4].copy_from_slice(&1u32.to_ne_bytes());
        buf[4..8].copy_from_slice(&((12u32 << 16) | 1u32).to_ne_bytes());
        buf[8..12].copy_from_slice(&object_id.to_ne_bytes());
        buf
    }

    fn unwrap_source_error(err: calloop::Error) -> calloop::Error {
        match err {
            calloop::Error::OtherError(inner) => match inner.downcast::<calloop::Error>() {
                Ok(inner_calloop) => *inner_calloop,
                Err(other) => calloop::Error::OtherError(other),
            },
            other => other,
        }
    }

    fn assert_eproto_error(err: calloop::Error) {
        match unwrap_source_error(err) {
            calloop::Error::IoError(io_err) => {
                assert_eq!(
                    io_err.raw_os_error(),
                    Some(libc::EPROTO),
                    "expected EPROTO from WaylandSource, got {io_err:?}"
                );
            }
            other => panic!("expected calloop::Error::IoError(EPROTO), got {other:?}"),
        }
    }

    fn assert_protocol_exit_error(err: calloop::Error) {
        match unwrap_source_error(err) {
            calloop::Error::IoError(io_err) => {
                assert_eq!(
                    io_err.raw_os_error(),
                    Some(libc::EPROTO),
                    "expected EPROTO from WaylandSource, got {io_err:?}"
                );
            }
            calloop::Error::OtherError(inner) => {
                assert!(
                    inner.is::<ProtocolError>(),
                    "expected ProtocolError from WaylandSource, got {inner:?}"
                );
            }
            other => panic!("expected protocol error from WaylandSource, got {other:?}"),
        }
    }

    #[test]
    fn dispatch_wayland_queue_propagates_stored_protocol_error() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client_stream).unwrap();
        let mut event_queue = conn.new_event_queue::<WaylandDispatchTestState>();
        let qh = event_queue.handle();
        let sync_cb = conn.display().sync(&qh, ());
        let object_id = sync_cb.id().protocol_id();
        conn.flush().unwrap();

        let mut req = [0u8; 12];
        server_stream.read_exact(&mut req).unwrap();
        server_stream
            .write_all(&encode_wl_display_error(
                object_id,
                0,
                "Surface already has a fifo",
            ))
            .unwrap();
        drop(server_stream);

        let read_res = conn.prepare_read().unwrap().read();
        assert!(
            matches!(read_res, Err(WaylandError::Protocol(_))),
            "expected WaylandError::Protocol from read, got {read_res:?}"
        );

        let mut state = WaylandDispatchTestState::new();
        let dispatch_res = dispatch_wayland_queue(&conn, &mut event_queue, &mut state);
        assert!(
            matches!(
                dispatch_res,
                Err(DispatchError::Backend(WaylandError::Protocol(_)))
            ),
            "expected DispatchError::Backend(WaylandError::Protocol), got {dispatch_res:?}"
        );
    }

    #[test]
    fn wayland_source_exits_on_protocol_error() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client_stream).unwrap();
        let event_queue = conn.new_event_queue::<WaylandDispatchTestState>();
        let qh = event_queue.handle();
        let sync_cb = conn.display().sync(&qh, ());
        let object_id = sync_cb.id().protocol_id();
        conn.flush().unwrap();

        let mut req = [0u8; 12];
        server_stream.read_exact(&mut req).unwrap();

        let mut event_loop: calloop::EventLoop<'_, ()> = calloop::EventLoop::try_new().unwrap();
        let conn_check = conn.clone();
        let conn_for_dispatch = conn.clone();
        let mut state = WaylandDispatchTestState::new();
        event_loop
            .handle()
            .insert_source(WaylandSource::new(conn, event_queue), move |_, queue, _| {
                dispatch_wayland_queue(&conn_for_dispatch, queue, &mut state)
            })
            .unwrap();

        let wire_error = encode_wl_display_error(object_id, 0, "Surface already has a fifo");
        server_stream.write_all(&wire_error).unwrap();
        drop(server_stream);

        let mut iterations = 0usize;
        let mut exit_err = None;
        for _ in 0..20 {
            iterations += 1;
            if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()) {
                exit_err = Some(err);
                break;
            }
        }

        let err = exit_err.expect(
            "WaylandSource spun through 20 dispatches without returning Err on wl_display.error",
        );
        assert_eq!(
            iterations, 1,
            "expected protocol error exit on first dispatch, took {iterations} iterations"
        );
        assert_protocol_exit_error(err);
        assert!(
            matches!(
                conn_check.backend().last_error(),
                Some(WaylandError::Protocol(_))
            ),
            "expected WaylandError::Protocol in backend last_error"
        );
    }

    #[test]
    fn wayland_source_delivers_healthy_events_without_false_disconnect() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client_stream).unwrap();
        let event_queue = conn.new_event_queue::<WaylandDispatchTestState>();
        let qh = event_queue.handle();
        let _sync_cb = conn.display().sync(&qh, ());

        let mut event_loop: calloop::EventLoop<'_, ()> = calloop::EventLoop::try_new().unwrap();
        let conn_check = conn.clone();
        let conn_for_dispatch = conn.clone();
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let delivered_in_cb = delivered.clone();
        let mut state = WaylandDispatchTestState::new();
        event_loop
            .handle()
            .insert_source(WaylandSource::new(conn, event_queue), move |_, queue, _| {
                let result = dispatch_wayland_queue(&conn_for_dispatch, queue, &mut state);
                *delivered_in_cb.borrow_mut() = state.callback_data.clone();
                result
            })
            .unwrap();

        // Idle dispatch flushes the sync request and must not disconnect.
        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert!(conn_check.backend().last_error().is_none());
        assert!(delivered.borrow().is_empty());

        let mut req = [0u8; 12];
        server_stream.read_exact(&mut req).unwrap();
        let callback_id = u32::from_ne_bytes(req[8..12].try_into().unwrap());

        server_stream
            .write_all(&encode_wl_callback_done(callback_id, 42))
            .unwrap();
        server_stream
            .write_all(&encode_wl_display_delete_id(callback_id))
            .unwrap();

        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut ())
            .unwrap();
        assert!(conn_check.backend().last_error().is_none());
        assert_eq!(*delivered.borrow(), vec![42]);

        // Subsequent idle dispatch after healthy event delivery must remain healthy.
        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert!(conn_check.backend().last_error().is_none());
    }

    #[test]
    fn wayland_source_exits_on_peer_abrupt_eof() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client_stream).unwrap();
        let event_queue = conn.new_event_queue::<WaylandDispatchTestState>();

        let mut event_loop: calloop::EventLoop<'_, ()> = calloop::EventLoop::try_new().unwrap();
        let conn_for_dispatch = conn.clone();
        let mut state = WaylandDispatchTestState::new();
        event_loop
            .handle()
            .insert_source(WaylandSource::new(conn, event_queue), move |_, queue, _| {
                dispatch_wayland_queue(&conn_for_dispatch, queue, &mut state)
            })
            .unwrap();

        drop(server_stream);

        let mut exit_err = None;
        for _ in 0..20 {
            if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()) {
                exit_err = Some(err);
                break;
            }
        }
        assert!(
            exit_err.is_some(),
            "WaylandSource did not exit on abrupt peer EOF"
        );
    }

    #[test]
    fn wayland_source_exits_when_protocol_error_arrives_during_dispatch() {
        let (client_stream, mut server_stream) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client_stream).unwrap();
        let event_queue = conn.new_event_queue::<WaylandDispatchTestState>();
        let qh = event_queue.handle();
        let sync_cb = conn.display().sync(&qh, ());
        let callback_id = sync_cb.id().protocol_id();
        conn.flush().unwrap();

        let mut req = [0u8; 12];
        server_stream.read_exact(&mut req).unwrap();

        server_stream
            .write_all(&encode_wl_callback_done(callback_id, 7))
            .unwrap();

        let server_slot = Rc::new(RefCell::new(Some(server_stream)));

        let mut event_loop: calloop::EventLoop<'_, ()> = calloop::EventLoop::try_new().unwrap();
        let conn_check = conn.clone();
        let conn_for_dispatch = conn.clone();
        let mut state = WaylandDispatchTestState::new();
        state.on_done = Some(Box::new(move |_, conn| {
            // Simulate a protocol error arriving on the Wayland socket while a
            // callback is being dispatched (for example via Vulkan WSI present).
            if let Some(mut server) = server_slot.borrow_mut().take() {
                server
                    .write_all(&encode_wl_display_error(
                        callback_id,
                        0,
                        "Surface already has a fifo",
                    ))
                    .unwrap();
                drop(server);
            }
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
        }));
        event_loop
            .handle()
            .insert_source(WaylandSource::new(conn, event_queue), move |_, queue, _| {
                dispatch_wayland_queue(&conn_for_dispatch, queue, &mut state)
            })
            .unwrap();

        let mut iterations = 0usize;
        let mut exit_err = None;
        for _ in 0..20 {
            iterations += 1;
            if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()) {
                exit_err = Some(err);
                break;
            }
        }
        let err = exit_err.expect("WaylandSource spun after an event followed by wl_display.error");
        assert_eq!(iterations, 1);
        assert_eproto_error(err);
        assert!(
            matches!(
                conn_check.backend().last_error(),
                Some(WaylandError::Protocol(_))
            ),
            "expected WaylandError::Protocol in backend last_error"
        );
    }
}
