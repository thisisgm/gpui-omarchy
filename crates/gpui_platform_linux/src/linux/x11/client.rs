use crate::linux::ImeInput;
use anyhow::{Context as _, anyhow};
#[cfg(feature = "xdg-portal")]
use ashpd::WindowIdentifier;
use calloop::{
    LoopHandle, RegistrationToken,
    generic::{FdWrapper, Generic},
};
use core::str;
use gpui::{Capslock, ClipboardKind, GraphicalEnvironment};
use gpui_util::{
    ResultExt as _,
    collections::{FxHashMap, FxHashSet},
};
use log::Level;
use std::{
    cell::{RefCell, RefMut},
    collections::BTreeMap,
    ops::Deref,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};

use x11rb::{
    connection::{Connection, RequestConnection},
    cursor,
    errors::ConnectionError,
    protocol::randr::ConnectionExt as _,
    protocol::xinput::ConnectionExt,
    protocol::xkb::ConnectionExt as _,
    protocol::xproto::{
        AtomEnum, ChangeWindowAttributesAux, ClientMessageData, ClientMessageEvent,
        ConnectionExt as _, EventMask, Visibility,
    },
    protocol::{Event, dri3, randr, render, xinput, xkb, xproto},
    resource_manager::Database,
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};
use xim::{AttributeName, Client, InputStyle, x11rb::X11rbClient};
use xkbc::x11::ffi::{XKB_X11_MIN_MAJOR_XKB_VERSION, XKB_X11_MIN_MINOR_XKB_VERSION};
use xkbcommon::xkb::{self as xkbc, STATE_LAYOUT_EFFECTIVE};

use super::{
    ButtonOrScroll, ScrollDirection, X11Display, X11WindowStatePtr, XcbAtoms, XimCallbackEvent,
    XimHandler, button_or_scroll_from_event_detail, check_reply,
    dnd::{Xdnd, answered_paths},
    get_reply, get_valuator_axis_index, handle_connection_error,
    key_repeat::KeyRepeat,
    modifiers_from_state, pressed_button_from_mask,
    selection::Clipboard,
    xcb_flush,
};

#[cfg(feature = "xdg-portal")]
use crate::linux::xdg_desktop_portal::{Event as XDPEvent, XDPEventSource};
use crate::linux::{
    CancelledCompose, DEFAULT_CURSOR_ICON_NAME, XkbKeyboardLayout, cancelled_compose,
    capslock_from_xkb, composes, cursor_style_to_icon_names, get_xkb_compose_state,
    is_within_click_distance, keystroke_from_xkb, keystroke_underlying_dead_key,
    log_cursor_icon_warning, modifiers_from_xkb, new_xkb_context, open_uri_internal,
    platform::{DOUBLE_CLICK_INTERVAL, SCROLL_LINES},
    prefers_character_input, reveal_path_internal,
    transfer::{BYTE_LIMIT, TRANSFER_TIMEOUT},
};
use crate::linux::{LinuxCommon, X11Window, modifiers_from_xinput_info};
#[cfg(feature = "xdg-portal")]
use gpui::WindowButtonLayout;
use gpui::{
    AnyWindowHandle, Bounds, CursorStyle, ExternalPaths, FileDropEvent, FrameRequestSource,
    Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, Pixels, PlatformDisplay,
    PlatformFrameSignal, PlatformInput, PlatformKeyboardLayout, PlatformWindow, Point,
    RequestFrameOptions, ScrollDelta, Size, TouchPhase, WindowParams, WindowVisibility, point, px,
};
use gpui_renderer_wgpu::{CompositorGpuHint, GpuContext};

/// Value for DeviceId parameters which selects all devices.
pub(crate) const XINPUT_ALL_DEVICES: xinput::DeviceId = 0;

/// Value for DeviceId parameters which selects all device groups. Events that
/// occur within the group are emitted by the group itself.
///
/// In XInput 2's interface, these are referred to as "master devices", but that
/// terminology is both archaic and unclear.
pub(crate) const XINPUT_ALL_DEVICE_GROUPS: xinput::DeviceId = 1;

const GPUI_X11_SCALE_FACTOR_ENV: &str = "GPUI_X11_SCALE_FACTOR";

pub(crate) struct WindowRef {
    window: X11WindowStatePtr,
    refresh_state: Option<RefreshState>,
    refresh_demand: RefreshDemand,
    last_visibility: Visibility,
    is_mapped: bool,
}

impl WindowRef {
    pub fn handle(&self) -> AnyWindowHandle {
        self.window.state.borrow().handle
    }

    /// Compositing window managers can minimize a window without unmapping
    /// it or sending a `VisibilityNotify`.
    fn visibility(&self) -> WindowVisibility {
        if self.is_mapped
            && !self.is_hidden_by_wm()
            && !matches!(self.last_visibility, Visibility::FULLY_OBSCURED)
        {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }
}

impl Deref for WindowRef {
    type Target = X11WindowStatePtr;

    fn deref(&self) -> &Self::Target {
        &self.window
    }
}

enum RefreshState {
    Hidden {
        refresh_rate: Duration,
    },
    PeriodicRefresh {
        refresh_rate: Duration,
        // `None` while the timer is parked on an idle window.
        event_loop_token: Option<RegistrationToken>,
    },
}

// Frame demand for a window's refresh timer, which ticks only while frames are owed.
#[derive(Debug, Default, PartialEq)]
struct RefreshDemand {
    // Id of the live timer; a superseded timer sees another id and drops itself.
    timer: Option<u64>,
    requested: bool,
    retry_only: bool,
    next_timer: u64,
}

impl RefreshDemand {
    // Arms a new timer and returns its id, superseding any earlier one.
    fn start(&mut self) -> u64 {
        let id = self.next_timer;
        self.next_timer = self.next_timer.wrapping_add(1);
        self.timer = Some(id);
        self.requested = false;
        self.retry_only = false;
        id
    }

    // Records demand; returns an id only when a parked window needs a new timer.
    fn request(&mut self) -> Option<u64> {
        if self.timer.is_some() && !self.retry_only {
            self.requested = true;
            None
        } else {
            Some(self.start())
        }
    }

    fn request_retry(&mut self) -> Option<u64> {
        if self.timer.is_some() {
            return None;
        }
        let timer = self.start();
        self.retry_only = true;
        Some(timer)
    }

    // Returns false when the ticking timer is no longer the live one.
    fn begin_tick(&mut self, id: u64) -> bool {
        if self.timer != Some(id) {
            return false;
        }
        self.requested = false;
        self.retry_only = false;
        true
    }

    // Returns whether the timer ticks again; it parks once a tick owes nothing.
    fn end_tick(&mut self, id: u64, frame_owed: bool, retry_pending: bool) -> bool {
        if self.timer != Some(id) {
            return false;
        }
        let regular_demand = self.requested || frame_owed;
        self.retry_only = retry_pending && !regular_demand;
        let again = regular_demand || self.retry_only;
        self.requested = false;
        if !again {
            self.timer = None;
        }
        again
    }

    fn park(&mut self) {
        self.timer = None;
        self.requested = false;
        self.retry_only = false;
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum EventHandlerError {
    XCBConnectionError(ConnectionError),
    XIMClientError(xim::ClientError),
}

impl std::error::Error for EventHandlerError {}

impl std::fmt::Display for EventHandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EventHandlerError::XCBConnectionError(err) => err.fmt(f),
            EventHandlerError::XIMClientError(err) => err.fmt(f),
        }
    }
}

impl From<ConnectionError> for EventHandlerError {
    fn from(err: ConnectionError) -> Self {
        EventHandlerError::XCBConnectionError(err)
    }
}

impl From<xim::ClientError> for EventHandlerError {
    fn from(err: xim::ClientError) -> Self {
        EventHandlerError::XIMClientError(err)
    }
}

#[derive(Debug)]
struct PointerDeviceState {
    horizontal: ScrollAxisState,
    vertical: ScrollAxisState,
}

#[derive(Debug, Default)]
struct ScrollAxisState {
    /// Valuator number for looking up this axis's scroll value.
    valuator_number: Option<u16>,
    /// Conversion factor from raw 32.32 units to lines.
    multiplier: f32,
    /// Last scroll value for calculating scroll delta.
    ///
    /// This gets set to `None` whenever it might be invalid - when devices change or when window focus changes.
    /// The logic errs on the side of invalidating this, since the consequence is just skipping the delta of one scroll event.
    /// The consequence of not invalidating it can be large invalid deltas, which are much more user visible.
    scroll_value: Option<i64>,
}

pub struct X11ClientState {
    /// A weak pointer to this state, for event-loop callbacks registered by its methods.
    this: X11ClientStatePtr,
    pub(crate) loop_handle: LoopHandle<'static, ()>,
    /// Long-lived sources this client registered on the loop, removed when its
    /// [`X11Connection`] drops.
    registrations: Vec<RegistrationToken>,
    /// The environment this connection was made in, without its activation token.
    graphical_environment: GraphicalEnvironment,

    pub(crate) last_click: Instant,
    pub(crate) last_mouse_button: Option<MouseButton>,
    pub(crate) last_location: Point<Pixels>,
    pub(crate) current_count: usize,
    pub(crate) pinch_scale: f32,

    pub(crate) gpu_context: GpuContext,
    pub(crate) compositor_gpu: Option<CompositorGpuHint>,

    pub(crate) scale_factor: f32,

    xkb_context: xkbc::Context,
    pub(crate) xcb_connection: Arc<XCBConnection>,
    pub(crate) xkb_device_id: i32,
    client_side_decorations_supported: bool,
    /// Whether each X screen's window manager supports `_NET_MOVERESIZE_WINDOW`,
    /// indexed by screen. Each screen can have its own window manager.
    net_moveresize_supported_by_screen: Rc<[bool]>,
    pub(crate) x_root_index: usize,
    pub(crate) resource_database: Database,
    pub(crate) atoms: XcbAtoms,
    pub(crate) windows: FxHashMap<xproto::Window, WindowRef>,
    pub(crate) mouse_focused_window: Option<xproto::Window>,
    pub(crate) keyboard_focused_window: Option<xproto::Window>,
    pub(crate) xkb: xkbc::State,
    keyboard_layout: XkbKeyboardLayout,
    key_repeat: Option<KeyRepeat>,
    pub(crate) ximc: Option<X11rbClient<Arc<XCBConnection>>>,
    pub(crate) xim_handler: Option<XimHandler>,
    pub modifiers: Modifiers,
    pub capslock: Capslock,
    // TODO: Can the other updates to `modifiers` be removed so that this is unnecessary?
    // capslock logic was done analog to modifiers
    pub last_modifiers_changed_event: Modifiers,
    pub last_capslock_changed_event: Capslock,

    pub(crate) compose_state: Option<xkbc::compose::State>,
    pub(crate) pre_edit_text: Option<String>,
    pub(crate) composing: bool,
    pub(crate) pre_key_char_down: Option<Keystroke>,
    pub(crate) cursor_handle: cursor::Handle,
    pub(crate) cursor_styles: FxHashMap<xproto::Window, CursorStyle>,
    pub(crate) cursor_cache: FxHashMap<CursorStyle, Option<xproto::Cursor>>,
    pub(crate) invisible_cursor_cache: Option<xproto::Cursor>,
    pub(crate) cursor_hidden_window: Option<xproto::Window>,

    pointer_device_states: BTreeMap<xinput::DeviceId, PointerDeviceState>,

    pub(crate) supports_xinput_gestures: bool,

    pub(crate) common: Rc<RefCell<LinuxCommon>>,
    pub(crate) clipboard: Clipboard,
    clipboard_timer: Option<RegistrationToken>,
    pub(crate) xdnd_state: Xdnd,
}

#[derive(Clone)]
pub struct X11ClientStatePtr(pub Weak<RefCell<X11ClientState>>);

impl X11ClientStatePtr {
    pub fn get_client(&self) -> Option<X11Client> {
        self.0.upgrade().map(X11Client)
    }

    pub fn drop_window(&self, x_window: u32) {
        let Some(client) = self.get_client() else {
            return;
        };
        let mut state = client.0.borrow_mut();

        if let Some(window_ref) = state.windows.remove(&x_window)
            && let Some(RefreshState::PeriodicRefresh {
                event_loop_token: Some(event_loop_token),
                ..
            }) = window_ref.refresh_state
        {
            state.loop_handle.remove(event_loop_token);
        }
        if state.mouse_focused_window == Some(x_window) {
            state.mouse_focused_window = None;
        }
        if state.keyboard_focused_window == Some(x_window) {
            state.keyboard_focused_window = None;
        }
        if state.cursor_hidden_window == Some(x_window) {
            state.cursor_hidden_window = None;
        }
        state.cursor_styles.remove(&x_window);
        if state.xdnd_state.target == x_window {
            // GPUI forgets the files itself when it closes the window.
            state.abandon_xdnd();
        }
    }

    pub fn schedule_frame(&self, x_window: xproto::Window) {
        let Some(client) = self.get_client() else {
            return;
        };
        client.0.borrow_mut().schedule_frame(x_window);
    }

    pub(super) fn schedule_present_retry(&self, x_window: xproto::Window, deadline: Instant) {
        if let Some(client) = self.get_client() {
            client
                .0
                .borrow_mut()
                .arm_refresh_loop(x_window, Some(deadline));
        }
    }

    pub fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let Some(client) = self.get_client() else {
            return;
        };
        let mut state = client.0.borrow_mut();
        if state.composing || state.ximc.is_none() {
            return;
        }

        let Some(mut ximc) = state.ximc.take() else {
            log::error!("bug: xim connection not set");
            return;
        };
        let Some(xim_handler) = state.xim_handler.take() else {
            log::error!("bug: xim handler not set");
            state.ximc = Some(ximc);
            return;
        };
        let scaled_bounds = bounds.scale(state.scale_factor);
        let ic_attributes = ximc
            .build_ic_attributes()
            .push(
                xim::AttributeName::InputStyle,
                xim::InputStyle::PREEDIT_CALLBACKS,
            )
            .push(xim::AttributeName::ClientWindow, xim_handler.window)
            .push(xim::AttributeName::FocusWindow, xim_handler.window)
            .nested_list(xim::AttributeName::PreeditAttributes, |b| {
                b.push(
                    xim::AttributeName::SpotLocation,
                    xim::Point {
                        x: u32::from(scaled_bounds.origin.x + scaled_bounds.size.width) as i16,
                        y: u32::from(scaled_bounds.origin.y + scaled_bounds.size.height) as i16,
                    },
                );
            })
            .build();
        let _ = ximc
            .set_ic_values(xim_handler.im_id, xim_handler.ic_id, ic_attributes)
            .log_err();
        state.ximc = Some(ximc);
        state.xim_handler = Some(xim_handler);
    }
}

/// A connection to an X server.
///
/// Not `Clone`: dropping it removes the connection's event-loop sources and forgets its windows.
/// The X connection itself closes once the last [`X11Client`] handle is gone.
pub(crate) struct X11Connection(X11Client);

impl std::ops::Deref for X11Connection {
    type Target = X11Client;

    fn deref(&self) -> &X11Client {
        &self.0
    }
}

impl Drop for X11Connection {
    fn drop(&mut self) {
        let mut state = self.0.0.borrow_mut();
        state.common.borrow_mut().after_runnable = None;
        if let Some(token) = state.clipboard_timer.take() {
            state.loop_handle.remove(token);
        }
        for token in std::mem::take(&mut state.registrations) {
            state.loop_handle.remove(token);
        }
        let refresh_tokens = state
            .windows
            .values_mut()
            .filter_map(|window| match window.refresh_state.take() {
                Some(RefreshState::PeriodicRefresh {
                    event_loop_token, ..
                }) => event_loop_token,
                _ => None,
            })
            .collect::<Vec<_>>();
        for token in refresh_tokens {
            state.loop_handle.remove(token);
        }
        let windows = std::mem::take(&mut state.windows);
        drop(state);
        drop(windows);
    }
}

impl X11Connection {
    /// Connects to the X server `environment` names and registers its event sources on
    /// `handle`.
    ///
    /// Dropping the connection removes those sources, leaving the loop and `common` usable
    /// without X11.
    pub(crate) fn attach(
        handle: LoopHandle<'static, ()>,
        common: Rc<RefCell<LinuxCommon>>,
        environment: &GraphicalEnvironment,
    ) -> anyhow::Result<Self> {
        let display = environment
            .x11_display
            .as_ref()
            .filter(|display| !display.is_empty())
            .context("DISPLAY is not set")?
            .to_str()
            .context("DISPLAY is not valid UTF-8")?;
        let display_name =
            std::ffi::CString::new(display).context("X display name contains a NUL byte")?;
        let (xcb_connection, x_root_index) = XCBConnection::connect(Some(&display_name))
            .with_context(|| format!("failed to connect to X server {display:?}"))?;
        xcb_connection
            .prefetch_extension_information(x11rb::protocol::xfixes::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(xkb::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(randr::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(render::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(xinput::X11_EXTENSION_NAME)?;

        // Announce to X server that XInput up to 2.4 is supported.
        // Version 2.4 is needed for gesture events (GesturePinchBegin/Update/End).
        // The server responds with the highest version it supports; if < 2.4,
        // we must not request gesture event masks in XISelectEvents.
        let xinput_version = get_reply(
            || "XInput XiQueryVersion failed",
            xcb_connection.xinput_xi_query_version(2, 4),
        )?;
        anyhow::ensure!(
            xinput_version.major_version >= 2,
            "XInput version >= 2 required."
        );
        let supports_xinput_gestures = xinput_version.major_version > 2
            || (xinput_version.major_version == 2 && xinput_version.minor_version >= 4);
        log::info!(
            "XInput version: {}.{}, gesture support: {}",
            xinput_version.major_version,
            xinput_version.minor_version,
            supports_xinput_gestures,
        );

        let pointer_device_states =
            current_pointer_device_states(&xcb_connection, &BTreeMap::new()).unwrap_or_default();

        let atoms = XcbAtoms::new(&xcb_connection)
            .context("Failed to get XCB atoms")?
            .reply()
            .context("Failed to get XCB atoms")?;

        let root = xcb_connection.setup().roots[0].root;
        let compositor_present = check_compositor_present(&xcb_connection, root);
        let supported_atoms = read_net_supported(&xcb_connection, &atoms, root);
        let gtk_frame_extents_supported = supported_atoms.contains(&atoms._GTK_FRAME_EXTENTS);
        let net_moveresize_supported_by_screen: Rc<[bool]> = xcb_connection
            .setup()
            .roots
            .iter()
            .enumerate()
            .map(|(index, screen)| {
                // Screen 0's list was already read above; avoid a second round trip.
                if index == 0 {
                    supported_atoms.contains(&atoms._NET_MOVERESIZE_WINDOW)
                } else {
                    read_net_supported(&xcb_connection, &atoms, screen.root)
                        .contains(&atoms._NET_MOVERESIZE_WINDOW)
                }
            })
            .collect();
        let client_side_decorations_supported = compositor_present && gtk_frame_extents_supported;
        log::info!(
            "x11: compositor present: {}, gtk_frame_extents_supported: {}",
            compositor_present,
            gtk_frame_extents_supported
        );

        let xkb = get_reply(
            || "Failed to initialize XKB extension",
            xcb_connection
                .xkb_use_extension(XKB_X11_MIN_MAJOR_XKB_VERSION, XKB_X11_MIN_MINOR_XKB_VERSION),
        )?;
        anyhow::ensure!(xkb.supported, "X server does not support XKB");

        let events = xkb::EventType::STATE_NOTIFY
            | xkb::EventType::MAP_NOTIFY
            | xkb::EventType::NEW_KEYBOARD_NOTIFY;
        let map_notify_parts = xkb::MapPart::KEY_TYPES
            | xkb::MapPart::KEY_SYMS
            | xkb::MapPart::MODIFIER_MAP
            | xkb::MapPart::EXPLICIT_COMPONENTS
            | xkb::MapPart::KEY_ACTIONS
            | xkb::MapPart::KEY_BEHAVIORS
            | xkb::MapPart::VIRTUAL_MODS
            | xkb::MapPart::VIRTUAL_MOD_MAP;
        check_reply(
            || "Failed to select XKB events",
            xcb_connection.xkb_select_events(
                xkb::ID::USE_CORE_KBD.into(),
                0u8.into(),
                events,
                map_notify_parts,
                map_notify_parts,
                &xkb::SelectEventsAux::new(),
            ),
        )?;

        let detectable_repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let flags = get_reply(
            || "Failed to request XKB detectable auto-repeat",
            xcb_connection.xkb_per_client_flags(
                xkb::ID::USE_CORE_KBD.into(),
                detectable_repeat,
                detectable_repeat,
                0u8.into(),
                0u8.into(),
                0u8.into(),
            ),
        )?;
        let detectable_repeat_enabled =
            flags.supported & flags.value & detectable_repeat == detectable_repeat;
        if !detectable_repeat_enabled {
            log::warn!(
                "X11: Detectable auto-repeat is unavailable; repeats will be reported as fresh presses"
            );
        }

        let xkb_context = new_xkb_context()?;
        let xkb_device_id = xkbc::x11::get_core_keyboard_device_id(&xcb_connection);
        let xkb_state = read_xkb_state(&xkb_context, &xcb_connection, xkb_device_id)?;
        let compose_state = get_xkb_compose_state(&xkb_context);
        let keyboard_layout = XkbKeyboardLayout::unknown()
            .follow(Some(&xkb_state))
            .unwrap_or_else(XkbKeyboardLayout::unknown);

        let resource_database = x11rb::resource_manager::new_from_default(&xcb_connection)
            .context("Failed to create resource database")?;
        let scale_factor = get_scale_factor(&xcb_connection, &resource_database, x_root_index);
        let cursor_handle = cursor::Handle::new(&xcb_connection, x_root_index, &resource_database)
            .context("Failed to initialize cursor theme handler")?
            .reply()
            .context("Failed to initialize cursor theme handler")?;

        let screen = &xcb_connection.setup().roots[x_root_index];
        let compositor_gpu = detect_compositor_gpu(&xcb_connection, screen);

        let xcb_connection = Arc::new(xcb_connection);

        let clipboard = Clipboard::new(
            xcb_connection.clone(),
            xcb_connection.setup().roots[x_root_index].root,
            common.borrow().clipboard_images.clone(),
        )
        .context("Failed to initialize clipboard")?;

        let ximc = X11rbClient::init(Arc::clone(&xcb_connection), x_root_index, None).ok();
        let xim_handler = if ximc.is_some() {
            Some(XimHandler::new())
        } else {
            None
        };

        let background_executor = common.borrow().foreground_executor.background_executor();
        let connection = X11Connection(X11Client(Rc::new_cyclic(|this| {
            RefCell::new(X11ClientState {
                this: X11ClientStatePtr(this.clone()),
                registrations: Vec::new(),
                graphical_environment: GraphicalEnvironment {
                    activation_token: None,
                    ..environment.clone()
                },
                modifiers: Modifiers::default(),
                capslock: Capslock::default(),
                last_modifiers_changed_event: Modifiers::default(),
                last_capslock_changed_event: Capslock::default(),
                loop_handle: handle.clone(),
                common,
                last_click: Instant::now(),
                last_mouse_button: None,
                last_location: Point::new(px(0.0), px(0.0)),
                current_count: 0,
                pinch_scale: 1.0,
                gpu_context: Rc::new(RefCell::new(None)),
                compositor_gpu,
                scale_factor,

                xkb_context,
                xcb_connection,
                xkb_device_id,
                client_side_decorations_supported,
                net_moveresize_supported_by_screen,
                x_root_index,
                resource_database,
                atoms,
                windows: FxHashMap::default(),
                mouse_focused_window: None,
                keyboard_focused_window: None,
                xkb: xkb_state,
                keyboard_layout,
                key_repeat: detectable_repeat_enabled.then(KeyRepeat::default),
                ximc,
                xim_handler,

                compose_state,
                pre_edit_text: None,
                pre_key_char_down: None,
                composing: false,

                cursor_handle,
                cursor_styles: FxHashMap::default(),
                cursor_cache: FxHashMap::default(),
                cursor_hidden_window: None,
                invisible_cursor_cache: None,

                pointer_device_states,

                supports_xinput_gestures,

                clipboard,
                clipboard_timer: None,
                xdnd_state: Xdnd::default(),
            })
        })));
        // From here on, `Drop` removes whatever was registered if a later step fails.
        connection.register_sources(&handle, background_executor)?;
        connection.0.clipboard_progress();
        let xcb_connection = connection.0.0.borrow().xcb_connection.clone();
        xcb_flush(&xcb_connection);
        Ok(connection)
    }
}

#[derive(Clone)]
pub(crate) struct X11Client(pub(crate) Rc<RefCell<X11ClientState>>);

impl X11Client {
    fn register_sources(
        &self,
        handle: &LoopHandle<'static, ()>,
        background_executor: gpui::BackgroundExecutor,
    ) -> anyhow::Result<()> {
        let this = self.0.borrow().this.clone();
        let xcb_connection = self.0.borrow().xcb_connection.clone();

        let token = self
            .0
            .borrow_mut()
            .clipboard
            .register_event_wakeup(handle, {
                let this = this.clone();
                let xcb_connection = xcb_connection.clone();
                move || {
                    if let Some(client) = this.get_client() {
                        client.process_x11_events(&xcb_connection).log_err();
                    }
                }
            })?;
        self.0.borrow_mut().registrations.push(token);

        // Safety: Safe if xcb::Connection always returns a valid fd
        let fd = unsafe { FdWrapper::new(Arc::clone(&xcb_connection)) };
        let token = handle
            .insert_source(
                Generic::new_with_error::<EventHandlerError>(
                    fd,
                    calloop::Interest::READ,
                    calloop::Mode::Level,
                ),
                {
                    let this = this.clone();
                    let xcb_connection = xcb_connection.clone();
                    move |_readiness, _, _| {
                        if let Some(client) = this.get_client() {
                            client.process_x11_events(&xcb_connection)?;
                        }
                        Ok(calloop::PostAction::Continue)
                    }
                },
            )
            .map_err(|err| anyhow!("Failed to initialize X11 event source: {err:?}"))?;
        self.0.borrow_mut().registrations.push(token);

        #[cfg(not(feature = "xdg-portal"))]
        let _ = background_executor;
        #[cfg(feature = "xdg-portal")]
        let token = handle
            .insert_source(XDPEventSource::new(&background_executor), {
                let this = this.clone();
                move |event, _, _| {
                    let Some(client) = this.get_client() else {
                        return;
                    };
                    match event {
                        XDPEvent::WindowAppearance(appearance) => {
                            client.with_common(|common| common.appearance = appearance);
                            for window in client.0.borrow_mut().windows.values_mut() {
                                window.window.set_appearance(appearance);
                            }
                        }
                        XDPEvent::ButtonLayout(layout_str) => {
                            let layout = WindowButtonLayout::parse(&layout_str)
                                .log_err()
                                .unwrap_or_else(WindowButtonLayout::linux_default);
                            client.with_common(|common| common.button_layout = layout);
                            for window in client.0.borrow_mut().windows.values_mut() {
                                window.window.set_button_layout();
                            }
                        }
                        XDPEvent::CursorTheme(_) | XDPEvent::CursorSize(_) => {
                            // noop, X11 manages this for us.
                        }
                        XDPEvent::TextRenderingMode(mode) => {
                            if client.with_common(|common| {
                                common.text_system.set_system_rendering_mode(mode)
                            }) {
                                let mut state = client.0.borrow_mut();
                                let windows: Vec<_> = state.windows.keys().copied().collect();
                                for x_window in windows {
                                    state.request_redraw(x_window);
                                }
                            }
                        }
                        XDPEvent::TextScaleFactor(_) => {
                            // noop, the desktop already folds this into `Xft.dpi`, which
                            // the scale factor comes from.
                        }
                    }
                }
            })
            .map_err(|err| anyhow!("Failed to initialize XDP event source: {err:?}"))?;
        #[cfg(feature = "xdg-portal")]
        self.0.borrow_mut().registrations.push(token);

        // Runnables' requests can read events into xcb's queue, where they don't wake the loop.
        let common = self.0.borrow().common.clone();
        common.borrow_mut().after_runnable = Some(Rc::new(move || {
            if let Some(client) = this.get_client() {
                client.process_x11_events(&xcb_connection).log_err();
            }
        }));
        Ok(())
    }

    pub(crate) fn has_windows(&self) -> bool {
        !self.0.borrow().windows.is_empty()
    }

    pub(crate) fn graphical_environment(&self) -> GraphicalEnvironment {
        self.0.borrow().graphical_environment.clone()
    }

    pub fn process_x11_events(
        &self,
        xcb_connection: &XCBConnection,
    ) -> Result<(), EventHandlerError> {
        loop {
            let mut events = Vec::new();
            let mut windows_to_refresh = FxHashSet::default();

            // Both notifications refresh the keyboard state without using the event details.
            let mut last_keymap_change_event = None;

            loop {
                match xcb_connection.poll_for_event() {
                    Ok(Some(event)) => match event {
                        Event::Expose(event) => {
                            windows_to_refresh.insert(event.window);
                        }
                        Event::KeyPress(_) | Event::KeyRelease(_) => {
                            events.extend(last_keymap_change_event.take());
                            events.push(event);
                        }
                        Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                            last_keymap_change_event = Some(event);
                        }
                        _ => events.push(event),
                    },
                    Ok(None) => {
                        break;
                    }
                    Err(err @ ConnectionError::IoError(..)) => {
                        return Err(EventHandlerError::from(err));
                    }
                    Err(err) => {
                        let err = handle_connection_error(err);
                        log::warn!("error while polling for X11 events: {err:?}");
                        break;
                    }
                }
            }

            events.extend(last_keymap_change_event);

            if events.is_empty() && windows_to_refresh.is_empty() {
                break;
            }

            for event in events {
                let mut state = self.0.borrow_mut();
                let is_held = state
                    .key_repeat
                    .as_mut()
                    .is_some_and(|key_repeat| key_repeat.observe(&event));
                if !state.has_xim() {
                    drop(state);
                    self.handle_event(event, is_held);
                    continue;
                }

                let Some((mut ximc, mut xim_handler)) = state.take_xim() else {
                    continue;
                };
                let xim_connected = xim_handler.connected;
                drop(state);

                let xim_filtered = ximc.filter_event(&event, &mut xim_handler);
                let xim_callback_event = xim_handler.last_callback_event.take();

                let mut state = self.0.borrow_mut();
                state.restore_xim(ximc, xim_handler);
                drop(state);

                if let Some(event) = xim_callback_event {
                    self.handle_xim_callback_event(event);
                }

                match xim_filtered {
                    Ok(handled) => {
                        if handled {
                            continue;
                        }
                        if xim_connected {
                            self.xim_handle_event(event, is_held);
                        } else {
                            self.handle_event(event, is_held);
                        }
                    }
                    Err(err) => {
                        // this might happen when xim server crashes on one of the events
                        // we do lose 1-2 keys when crash happens since there is no reliable way to get that info
                        // luckily, x11 sends us window not found error when xim server crashes upon further key press
                        // hence we fall back to handle_event
                        log::error!("XIMClientError: {}", err);
                        let mut state = self.0.borrow_mut();
                        state.take_xim();
                        drop(state);
                        self.handle_event(event, is_held);
                    }
                }
            }

            for x_window in windows_to_refresh {
                if let Some(window) = self.get_window(x_window) {
                    window.expose(RequestFrameOptions {
                        bypass_inactive_throttling: false,
                        require_presentation: true,
                        force_render: false,
                        signal_at: PlatformFrameSignal::capture(Instant::now),
                        signal_source: FrameRequestSource::NativeCallback,
                    });
                }
            }
        }
        Ok(())
    }

    pub fn enable_ime(&self) {
        let mut state = self.0.borrow_mut();
        if !state.has_xim() {
            return;
        }

        let Some((mut ximc, xim_handler)) = state.take_xim() else {
            return;
        };
        let mut ic_attributes = ximc
            .build_ic_attributes()
            .push(AttributeName::InputStyle, InputStyle::PREEDIT_CALLBACKS)
            .push(AttributeName::ClientWindow, xim_handler.window)
            .push(AttributeName::FocusWindow, xim_handler.window);

        let window_id = state.keyboard_focused_window;
        drop(state);
        if let Some(window_id) = window_id {
            let Some(window) = self.get_window(window_id) else {
                log::error!("Failed to get window for IME positioning");
                let mut state = self.0.borrow_mut();
                state.ximc = Some(ximc);
                state.xim_handler = Some(xim_handler);
                return;
            };
            if let Some(scaled_area) = window.get_ime_area() {
                ic_attributes =
                    ic_attributes.nested_list(xim::AttributeName::PreeditAttributes, |b| {
                        b.push(
                            xim::AttributeName::SpotLocation,
                            xim::Point {
                                x: u32::from(scaled_area.origin.x + scaled_area.size.width) as i16,
                                y: u32::from(scaled_area.origin.y + scaled_area.size.height) as i16,
                            },
                        );
                    });
            }
        }
        ximc.create_ic(xim_handler.im_id, ic_attributes.build())
            .ok();
        let mut state = self.0.borrow_mut();
        state.restore_xim(ximc, xim_handler);
    }

    pub fn reset_ime(&self) {
        let mut state = self.0.borrow_mut();
        state.composing = false;
        if let Some(mut ximc) = state.ximc.take() {
            if let Some(xim_handler) = state.xim_handler.as_ref() {
                ximc.reset_ic(xim_handler.im_id, xim_handler.ic_id).ok();
            } else {
                log::error!("bug: xim handler not set in reset_ime");
            }
            state.ximc = Some(ximc);
        }
    }

    pub(crate) fn get_window(&self, win: xproto::Window) -> Option<X11WindowStatePtr> {
        let state = self.0.borrow();
        state
            .windows
            .get(&win)
            .map(|window_reference| window_reference.window.clone())
    }

    /// Delivers a drop whose data has been read, then tells the source how it ended.
    fn finish_xdnd_drop(&self, window: &X11WindowStatePtr) {
        let mut state = self.0.borrow_mut();
        if !state.xdnd_state.dropped {
            // The window closed while it took the files, which already ended the drag.
            return;
        }
        let drag = state.take_xdnd();
        drop(state);
        let position = drag.position;
        let accepted = if drag.accepts() && !window.is_blocked() {
            // The app declines the drop if it no longer has these files.
            window
                .handle_input(PlatformInput::FileDrop(FileDropEvent::Submit { position }))
                .file_drop_accepted
        } else {
            end_file_drag(window);
            false
        };
        let state = self.0.borrow();
        xdnd_send(&state.xcb_connection, drag.finished(&state.atoms, accepted));
    }

    /// Ends the read of the dragged data, and with it a drop that waited for the data.
    fn finish_xdnd_read(&self, paths: ExternalPaths) {
        let mut state = self.0.borrow_mut();
        let Some(window) = state
            .windows
            .get(&state.xdnd_state.target)
            .map(|window| window.window.clone())
        else {
            return;
        };
        let accepted = !paths.paths().is_empty() && !window.is_blocked();
        state.end_xdnd_read(accepted);
        let position = state.xdnd_state.position;
        let dropped = state.xdnd_state.dropped;
        if !accepted && !dropped {
            // The last status promised the source that a drop would be taken.
            let status = state.xdnd_state.status(&state.atoms, false);
            xdnd_send(&state.xcb_connection, status);
        }
        drop(state);
        if accepted {
            window.handle_input(PlatformInput::FileDrop(FileDropEvent::Entered {
                position,
                paths,
            }));
        }
        if dropped {
            self.finish_xdnd_drop(&window);
        }
    }

    /// Ends a drag that left its target, or that a new drag replaces.
    fn abandon_xdnd(&self) {
        let window = self.0.borrow_mut().abandon_xdnd();
        if let Some(window) = window {
            end_file_drag(&window);
        }
    }

    fn handle_event(&self, event: Event, is_held: bool) -> Option<()> {
        let selection_event = self.0.borrow_mut().clipboard.handle_event(&event);
        self.clipboard_progress();
        match selection_event {
            Ok(true) => return Some(()),
            Err(error) => {
                log::debug!("native clipboard event: {error}");
                return Some(());
            }
            Ok(false) => (),
        }

        match event {
            Event::UnmapNotify(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(window_ref) = state.windows.get_mut(&event.window) {
                    window_ref.is_mapped = false;
                }
                handle_visibility_changed(state, event.window);
            }
            Event::MapNotify(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(window_ref) = state.windows.get_mut(&event.window) {
                    window_ref.is_mapped = true;
                }
                handle_visibility_changed(state, event.window);
            }
            Event::VisibilityNotify(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(window_ref) = state.windows.get_mut(&event.window) {
                    window_ref.last_visibility = event.state;
                }
                handle_visibility_changed(state, event.window);
            }
            Event::ClientMessage(event) => {
                let window = self.get_window(event.window)?;
                let [atom, _, arg2, arg3, _] = event.data.as_data32();
                let delete_window_atom = self.0.borrow().atoms.WM_DELETE_WINDOW;

                if atom == delete_window_atom {
                    if window.should_close() {
                        // window "x" button clicked by user
                        // Rest of the close logic is handled in drop_window()
                        window.close();
                    }
                    return Some(());
                }

                let mut state = self.0.borrow_mut();
                if atom == state.atoms._NET_WM_SYNC_REQUEST {
                    window.state.borrow_mut().last_sync_counter =
                        Some(x11rb::protocol::sync::Int64 {
                            lo: arg2,
                            hi: arg3 as i32,
                        })
                }

                if event.type_ == state.atoms.XdndEnter {
                    drop(state);
                    self.abandon_xdnd();
                    state = self.0.borrow_mut();
                    let atoms = &state.atoms;
                    let supported_text = [
                        atoms.TEXT_PLAIN_UTF8,
                        atoms.TEXT_PLAIN,
                        atoms.UTF8_STRING,
                        atoms.TEXT,
                        atoms.STRING,
                    ];
                    let drag_type =
                        xdnd_enter_atom(event.data, atoms.TextUriList, &supported_text, |source| {
                            get_reply(
                                || "Failed to get XDnD supported atoms",
                                state.xcb_connection.get_property(
                                    false,
                                    source,
                                    atoms.XdndTypeList,
                                    AtomEnum::ANY,
                                    0,
                                    1024,
                                ),
                            )
                            .log_with_level(Level::Warn)
                        });
                    state.xdnd_state = Xdnd::enter(atom, event.window, drag_type);
                } else if event.type_ == state.atoms.XdndLeave {
                    if !state.xdnd_state.is_from(atom, event.window) {
                        return Some(());
                    }
                    let position = state.xdnd_state.position;
                    drop(state);
                    window
                        .handle_input(PlatformInput::FileDrop(FileDropEvent::Pending { position }));
                    self.abandon_xdnd();
                } else if event.type_ == state.atoms.XdndPosition {
                    if !state.xdnd_state.is_from(atom, event.window) {
                        return Some(());
                    }
                    // XdndPosition carries the root coordinates reported by the source.
                    // The pointer may have moved by the time we process this message.
                    let root = state.xcb_connection.setup().roots[state.x_root_index].root;
                    if let Ok(pos) = get_reply(
                        || "Failed to translate XDnD position",
                        state.xcb_connection.translate_coordinates(
                            root,
                            event.window,
                            (arg2 >> 16) as i16,
                            arg2 as i16,
                        ),
                    ) {
                        state.xdnd_state.position = Point::new(
                            px(pos.dst_x as f32 / state.scale_factor),
                            px(pos.dst_y as f32 / state.scale_factor),
                        );
                    }
                    let blocked = window.is_blocked();
                    if !blocked {
                        state.request_xdnd_data(arg3);
                    }
                    let accepted = !blocked && state.xdnd_state.accepts();
                    let status = state.xdnd_state.status(&state.atoms, accepted);
                    xdnd_send(&state.xcb_connection, status);
                    let position = state.xdnd_state.position;
                    drop(state);
                    if accepted {
                        window.handle_input(PlatformInput::FileDrop(FileDropEvent::Pending {
                            position,
                        }));
                    }
                } else if event.type_ == state.atoms.XdndDrop {
                    if !state.xdnd_state.is_from(atom, event.window) || state.xdnd_state.dropped {
                        return Some(());
                    }
                    state.xdnd_state.dropped = true;
                    if !window.is_blocked() {
                        state.request_xdnd_data(arg2);
                        if !state.xdnd_state.is_read() {
                            // The source waits for XdndFinished, which follows the data.
                            return Some(());
                        }
                    }
                    drop(state);
                    self.finish_xdnd_drop(&window);
                }
            }
            Event::SelectionNotify(event) => {
                let state = self.0.borrow();
                if !state.xdnd_state.awaits(&event, &state.atoms) {
                    return Some(());
                }
                // Without a property the source could not convert its data.
                let paths = if event.property == x11rb::NONE {
                    ExternalPaths::default()
                } else {
                    state.xdnd_paths(event.requestor)
                };
                drop(state);
                self.finish_xdnd_read(paths);
            }
            Event::ConfigureNotify(event) => {
                let bounds = Bounds {
                    origin: Point {
                        x: event.x.into(),
                        y: event.y.into(),
                    },
                    size: Size {
                        width: event.width.into(),
                        height: event.height.into(),
                    },
                };
                let window = self.get_window(event.window)?;
                let is_synthetic = (event.response_type & 0x80) != 0;
                window
                    .set_bounds(bounds, is_synthetic)
                    .context("X11: Failed to set window bounds")
                    .log_err();
            }
            Event::PropertyNotify(event) => {
                let window = self.get_window(event.window)?;
                window
                    .property_notify(event)
                    .context("X11: Failed to handle property notify")
                    .log_err();
                let state = self.0.borrow_mut();
                if event.atom == state.atoms._NET_WM_STATE {
                    handle_visibility_changed(state, event.window);
                }
            }
            Event::FocusIn(event) => {
                let window = self.get_window(event.event)?;
                window.set_active(true);
                let mut state = self.0.borrow_mut();
                state.keyboard_focused_window = Some(event.event);
                if let Some(handler) = state.xim_handler.as_mut() {
                    handler.window = event.event;
                }
                drop(state);
                self.enable_ime();
            }
            Event::FocusOut(event) => {
                let window = self.get_window(event.event)?;
                window.set_active(false);
                let mut state = self.0.borrow_mut();
                // Set last scroll values to `None` so that a large delta isn't created if scrolling is done outside the window (the valuator is global)
                reset_all_pointer_device_scroll_positions(&mut state.pointer_device_states);
                state.keyboard_focused_window = None;
                if let Some(compose_state) = state.compose_state.as_mut() {
                    compose_state.reset();
                }
                state.pre_edit_text.take();
                state.restore_cursor_after_hide();
                drop(state);
                self.reset_ime();
                window.handle_ime(ImeInput::DeleteText);
            }
            Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                let mut state = self.0.borrow_mut();
                // Reading fails if another program changes the keymap at the same time. Keep the old
                // one until the event for that change arrives.
                state.xkb = read_xkb_state(
                    &state.xkb_context,
                    &state.xcb_connection,
                    state.xkb_device_id,
                )
                .log_err()?;
                drop(state);
                self.handle_keyboard_layout_change();
            }
            Event::XkbStateNotify(event) => {
                let mut state = self.0.borrow_mut();
                let old_layout = state.xkb.serialize_layout(STATE_LAYOUT_EFFECTIVE);
                let new_layout = u32::from(event.group);
                state.xkb.update_mask(
                    event.base_mods.into(),
                    event.latched_mods.into(),
                    event.locked_mods.into(),
                    event.base_group as u32,
                    event.latched_group as u32,
                    event.locked_group.into(),
                );
                let modifiers = modifiers_from_xkb(&state.xkb);
                let capslock = capslock_from_xkb(&state.xkb);
                if state.last_modifiers_changed_event == modifiers
                    && state.last_capslock_changed_event == capslock
                {
                    drop(state);
                } else {
                    let focused_window_id = state.keyboard_focused_window?;
                    state.modifiers = modifiers;
                    state.last_modifiers_changed_event = modifiers;
                    state.capslock = capslock;
                    state.last_capslock_changed_event = capslock;
                    drop(state);

                    let focused_window = self.get_window(focused_window_id)?;
                    focused_window.handle_input(PlatformInput::ModifiersChanged(
                        ModifiersChangedEvent {
                            modifiers,
                            capslock,
                        },
                    ));
                }

                if new_layout != old_layout {
                    self.handle_keyboard_layout_change();
                }
            }
            Event::KeyPress(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_state(event.state);
                state.modifiers = modifiers;
                state.pre_key_char_down.take();
                let key_event_state = xkb_state_for_key_event(&state.xkb, event.state);

                let mut prefer_character_input = prefers_character_input(&key_event_state);
                let keystroke = {
                    let code = event.detail.into();
                    let mut keystroke = keystroke_from_xkb(&key_event_state, modifiers, code);
                    let keysym = key_event_state.key_get_one_sym(code);

                    if keysym.is_modifier_key() {
                        return Some(());
                    }

                    if composes(modifiers)
                        && let Some(mut compose_state) = state.compose_state.take()
                    {
                        compose_state.feed(keysym);
                        match compose_state.status() {
                            xkbc::Status::Composed => {
                                prefer_character_input = true;
                                state.pre_edit_text.take();
                                keystroke.key_char = compose_state.utf8();
                                if let Some(keysym) = compose_state.keysym() {
                                    keystroke.key = xkbc::keysym_get_name(keysym);
                                }
                            }
                            xkbc::Status::Composing => {
                                prefer_character_input = true;
                                keystroke.key_char = None;
                                state.pre_edit_text = compose_state
                                    .utf8()
                                    .or(keystroke_underlying_dead_key(keysym));
                                let pre_edit =
                                    state.pre_edit_text.clone().unwrap_or(String::default());
                                drop(state);
                                window.handle_ime(ImeInput::SetMarkedText(pre_edit, None));
                                state = self.0.borrow_mut();
                            }
                            xkbc::Status::Cancelled => {
                                let pre_edit = state.pre_edit_text.take();
                                match cancelled_compose(&mut compose_state, keysym, pre_edit) {
                                    CancelledCompose::Discarded => {
                                        state.compose_state = Some(compose_state);
                                        drop(state);
                                        window.handle_ime(ImeInput::DeleteText);
                                        return Some(());
                                    }
                                    CancelledCompose::Committed { commit, preedit } => {
                                        state.pre_edit_text = preedit.clone();
                                        drop(state);
                                        if let Some(commit) = commit {
                                            window.handle_ime(ImeInput::InsertText(commit));
                                        }
                                        if let Some(preedit) = preedit {
                                            window
                                                .handle_ime(ImeInput::SetMarkedText(preedit, None));
                                        }
                                        state = self.0.borrow_mut();
                                    }
                                }
                            }
                            _ => {}
                        }
                        state.compose_state = Some(compose_state);
                    } else if let Some(pre_edit) = state.pre_edit_text.take() {
                        // A shortcut ends a pending composition the way an unmatched key does: its text is committed.
                        if let Some(compose_state) = state.compose_state.as_mut() {
                            compose_state.reset();
                        }
                        drop(state);
                        window.handle_ime(ImeInput::InsertText(pre_edit));
                        state = self.0.borrow_mut();
                    }
                    keystroke
                };
                drop(state);
                window.handle_input(PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke,
                    is_held,
                    prefer_character_input,
                }));
            }
            Event::KeyRelease(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_state(event.state);
                state.modifiers = modifiers;
                let key_event_state = xkb_state_for_key_event(&state.xkb, event.state);

                let keystroke = {
                    let code = event.detail.into();
                    let keystroke = keystroke_from_xkb(&key_event_state, modifiers, code);
                    let keysym = key_event_state.key_get_one_sym(code);

                    if keysym.is_modifier_key() {
                        return Some(());
                    }

                    keystroke
                };
                drop(state);
                window.handle_input(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }));
            }
            Event::XinputButtonPress(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;

                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);

                if state.composing && state.ximc.is_some() {
                    drop(state);
                    self.reset_ime();
                    window.handle_ime(ImeInput::UnmarkText);
                    state = self.0.borrow_mut();
                } else if let Some(text) = state.pre_edit_text.take() {
                    if let Some(compose_state) = state.compose_state.as_mut() {
                        compose_state.reset();
                    }
                    drop(state);
                    window.handle_ime(ImeInput::CommitOnPointerPress(text));
                    state = self.0.borrow_mut();
                }
                match button_or_scroll_from_event_detail(event.detail) {
                    Some(ButtonOrScroll::Button(button)) => {
                        let click_elapsed = state.last_click.elapsed();
                        if click_elapsed < DOUBLE_CLICK_INTERVAL
                            && state
                                .last_mouse_button
                                .is_some_and(|prev_button| prev_button == button)
                            && is_within_click_distance(state.last_location, position)
                        {
                            state.current_count += 1;
                        } else {
                            state.current_count = 1;
                        }

                        state.last_click = Instant::now();
                        state.last_mouse_button = Some(button);
                        state.last_location = position;
                        let current_count = state.current_count;

                        drop(state);
                        window.handle_input(PlatformInput::MouseDown(gpui::MouseDownEvent {
                            button,
                            position,
                            modifiers,
                            click_count: current_count,
                            first_mouse: false,
                        }));
                    }
                    Some(ButtonOrScroll::Scroll(direction)) => {
                        drop(state);
                        // Emulated scroll button presses are sent simultaneously with smooth scrolling XinputMotion events.
                        // Since handling those events does the scrolling, they are skipped here.
                        if !event
                            .flags
                            .contains(xinput::PointerEventFlags::POINTER_EMULATED)
                        {
                            let scroll_delta = match direction {
                                ScrollDirection::Up => Point::new(0.0, SCROLL_LINES),
                                ScrollDirection::Down => Point::new(0.0, -SCROLL_LINES),
                                ScrollDirection::Left => Point::new(SCROLL_LINES, 0.0),
                                ScrollDirection::Right => Point::new(-SCROLL_LINES, 0.0),
                            };
                            window.handle_input(PlatformInput::Scroll(make_scroll_wheel_event(
                                position,
                                scroll_delta,
                                modifiers,
                            )));
                        }
                    }
                    None => {
                        log::error!("Unknown x11 button: {}", event.detail);
                    }
                }
            }
            Event::XinputButtonRelease(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;

                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                match button_or_scroll_from_event_detail(event.detail) {
                    Some(ButtonOrScroll::Button(button)) => {
                        let click_count = state.current_count;
                        drop(state);
                        window.handle_input(PlatformInput::MouseUp(gpui::MouseUpEvent {
                            button,
                            position,
                            modifiers,
                            click_count,
                        }));
                    }
                    Some(ButtonOrScroll::Scroll(_)) => {}
                    None => {}
                }
            }
            Event::XinputMotion(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.restore_cursor_after_hide();
                if window.is_blocked() {
                    // We want to set the cursor to the default arrow
                    // when the window is blocked
                    let style = CursorStyle::Arrow;

                    let current_style = state
                        .cursor_styles
                        .get(&window.x_window)
                        .unwrap_or(&CursorStyle::Arrow);
                    if *current_style != style
                        && let Some(cursor) = state.get_cursor_icon(style)
                    {
                        state.cursor_styles.insert(window.x_window, style);
                        check_reply(
                            || "Failed to set cursor style",
                            state.xcb_connection.change_window_attributes(
                                window.x_window,
                                &ChangeWindowAttributesAux {
                                    cursor: Some(cursor),
                                    ..Default::default()
                                },
                            ),
                        )
                        .log_err();
                        state.xcb_connection.flush().log_err();
                    };
                }
                let pressed_button = pressed_button_from_mask(event.button_mask[0]);
                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                drop(state);

                if event.valuator_mask[0] & 3 != 0 {
                    window.handle_input(PlatformInput::MouseMove(gpui::MouseMoveEvent {
                        position,
                        pressed_button,
                        modifiers,
                    }));
                }

                state = self.0.borrow_mut();
                if let Some(pointer) = state.pointer_device_states.get_mut(&event.sourceid) {
                    let scroll_delta = get_scroll_delta_and_update_state(pointer, &event);
                    drop(state);
                    if let Some(scroll_delta) = scroll_delta {
                        window.handle_input(PlatformInput::Scroll(make_scroll_wheel_event(
                            position,
                            scroll_delta,
                            modifiers,
                        )));
                    }
                }
            }
            Event::XinputEnter(event) if event.mode == xinput::NotifyMode::NORMAL => {
                let window = self.get_window(event.event)?;
                let position =
                    xi2_position(event.event_x, event.event_y, self.0.borrow().scale_factor);
                window.set_hovered(gpui::PointerHoverChange::Entered(Some(position)));
                let mut state = self.0.borrow_mut();
                state.mouse_focused_window = Some(event.event);
                state.restore_cursor_after_hide();
            }
            Event::XinputLeave(event) if event.mode == xinput::NotifyMode::NORMAL => {
                let mut state = self.0.borrow_mut();

                // Set last scroll values to `None` so that a large delta isn't created if scrolling is done outside the window (the valuator is global)
                reset_all_pointer_device_scroll_positions(&mut state.pointer_device_states);
                state.mouse_focused_window = None;
                let pressed_button = pressed_button_from_mask(event.buttons[0]);
                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                drop(state);

                let window = self.get_window(event.event)?;
                window.handle_input(PlatformInput::MouseExited(gpui::MouseExitEvent {
                    pressed_button,
                    position,
                    modifiers,
                }));
                window.set_hovered(gpui::PointerHoverChange::Exited);
            }
            Event::XinputHierarchy(event) => {
                let mut state = self.0.borrow_mut();
                // Temporarily use `state.pointer_device_states` to only store pointers that still have valid scroll values.
                // Any change to a device invalidates its scroll values.
                for info in event.infos {
                    if is_pointer_device(info.type_) {
                        state.pointer_device_states.remove(&info.deviceid);
                    }
                }
                if let Some(pointer_device_states) = current_pointer_device_states(
                    &state.xcb_connection,
                    &state.pointer_device_states,
                ) {
                    state.pointer_device_states = pointer_device_states;
                }
            }
            Event::XinputDeviceChanged(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(pointer) = state.pointer_device_states.get_mut(&event.sourceid) {
                    reset_pointer_device_scroll_positions(pointer);
                }
            }
            Event::XinputGesturePinchBegin(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.pinch_scale = 1.0;
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: 0.0,
                    modifiers,
                    phase: gpui::TouchPhase::Started,
                }));
            }
            Event::XinputGesturePinchUpdate(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                // scale is in FP16.16 format: divide by 65536 to get the float value
                let new_absolute_scale = event.scale as f32 / 65536.0;
                let previous_scale = state.pinch_scale;
                let zoom_delta = new_absolute_scale - previous_scale;
                state.pinch_scale = new_absolute_scale;
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: zoom_delta,
                    modifiers,
                    phase: gpui::TouchPhase::Moved,
                }));
            }
            Event::XinputGesturePinchEnd(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.pinch_scale = 1.0;
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = xi2_position(event.event_x, event.event_y, state.scale_factor);
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: 0.0,
                    modifiers,
                    phase: gpui::TouchPhase::Ended,
                }));
            }
            _ => {}
        };

        Some(())
    }

    fn handle_xim_callback_event(&self, event: XimCallbackEvent) {
        match event {
            XimCallbackEvent::XimXEvent(event, is_held) => {
                self.handle_event(event, is_held);
            }
            XimCallbackEvent::XimCommitEvent(window, text) => {
                self.xim_handle_commit(window, text);
            }
            XimCallbackEvent::XimPreeditEvent(window, text) => {
                self.xim_handle_preedit(window, text);
            }
        };
    }

    fn xim_handle_event(&self, event: Event, is_held: bool) -> Option<()> {
        match event {
            Event::KeyPress(key) | Event::KeyRelease(key) => {
                let mut state = self.0.borrow_mut();
                state.pre_key_char_down = Some(keystroke_from_xkb(
                    &state.xkb,
                    state.modifiers,
                    key.detail.into(),
                ));
                let (mut ximc, mut xim_handler) = state.take_xim()?;
                drop(state);
                xim_handler.window = key.event;
                let forwarded = ximc
                    .forward_event(
                        xim_handler.im_id,
                        xim_handler.ic_id,
                        xim::ForwardEventFlag::empty(),
                        &key,
                    )
                    .context("X11: Failed to forward XIM event")
                    .log_err();
                if forwarded.is_some() && matches!(event, Event::KeyPress(_)) {
                    xim_handler.remember_key_press(key, is_held);
                }
                let mut state = self.0.borrow_mut();
                state.restore_xim(ximc, xim_handler);
                drop(state);
            }
            event => {
                self.handle_event(event, is_held);
            }
        }
        Some(())
    }

    fn xim_handle_commit(&self, window: xproto::Window, text: String) -> Option<()> {
        let Some(window) = self.get_window(window) else {
            log::error!("bug: Failed to get window for XIM commit");
            return None;
        };
        let mut state = self.0.borrow_mut();
        state.composing = false;
        drop(state);
        window.handle_ime(ImeInput::InsertText(text));
        Some(())
    }

    fn xim_handle_preedit(&self, window: xproto::Window, text: String) -> Option<()> {
        let Some(window) = self.get_window(window) else {
            log::error!("bug: Failed to get window for XIM preedit");
            return None;
        };

        let mut state = self.0.borrow_mut();
        let (mut ximc, xim_handler) = state.take_xim()?;
        state.composing = !text.is_empty();
        drop(state);
        window.handle_xim_preedit(text);

        if let Some(scaled_area) = window.get_ime_area() {
            let ic_attributes = ximc
                .build_ic_attributes()
                .push(
                    xim::AttributeName::InputStyle,
                    xim::InputStyle::PREEDIT_CALLBACKS,
                )
                .push(xim::AttributeName::ClientWindow, xim_handler.window)
                .push(xim::AttributeName::FocusWindow, xim_handler.window)
                .nested_list(xim::AttributeName::PreeditAttributes, |b| {
                    b.push(
                        xim::AttributeName::SpotLocation,
                        xim::Point {
                            x: u32::from(scaled_area.origin.x + scaled_area.size.width) as i16,
                            y: u32::from(scaled_area.origin.y + scaled_area.size.height) as i16,
                        },
                    );
                })
                .build();
            ximc.set_ic_values(xim_handler.im_id, xim_handler.ic_id, ic_attributes)
                .ok();
        }
        let mut state = self.0.borrow_mut();
        state.restore_xim(ximc, xim_handler);
        drop(state);
        Some(())
    }

    fn handle_keyboard_layout_change(&self) {
        let mut state = self.0.borrow_mut();
        if let Some(layout) = state.keyboard_layout.follow(Some(&state.xkb)) {
            state.keyboard_layout = layout;
            let callback = state
                .common
                .borrow_mut()
                .callbacks
                .keyboard_layout_change
                .take();
            if let Some(mut callback) = callback {
                drop(state);
                callback();
                state = self.0.borrow_mut();
                state.common.borrow_mut().callbacks.keyboard_layout_change = Some(callback);
            }
        }
    }
}

impl X11Client {
    pub(crate) fn compositor_name(&self) -> &'static str {
        "X11"
    }

    pub(crate) fn with_common<R>(&self, f: impl FnOnce(&mut LinuxCommon) -> R) -> R {
        let common = self.0.borrow().common.clone();
        f(&mut common.borrow_mut())
    }

    pub(crate) fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        let state = self.0.borrow();
        Box::new(state.keyboard_layout.clone())
    }

    pub(crate) fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        let state = self.0.borrow();
        let setup = state.xcb_connection.setup();
        setup
            .roots
            .iter()
            .enumerate()
            .filter_map(|(root_id, _)| {
                Some(Rc::new(
                    X11Display::new(&state.xcb_connection, state.scale_factor, root_id).ok()?,
                ) as Rc<dyn PlatformDisplay>)
            })
            .collect()
    }

    pub(crate) fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let state = self.0.borrow();
        X11Display::new(
            &state.xcb_connection,
            state.scale_factor,
            state.x_root_index,
        )
        .log_err()
        .map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    pub(crate) fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> anyhow::Result<Box<dyn PlatformWindow>> {
        let mut state = self.0.borrow_mut();
        let parent_window = state
            .keyboard_focused_window
            .and_then(|focused_window| state.windows.get(&focused_window))
            .map(|w| w.window.clone());
        let x_window = state
            .xcb_connection
            .generate_id()
            .context("X11: Failed to generate window ID")?;

        let xcb_connection = state.xcb_connection.clone();
        let client_side_decorations_supported = state.client_side_decorations_supported;
        let net_moveresize_supported_by_screen = state.net_moveresize_supported_by_screen.clone();
        let x_root_index = state.x_root_index;
        let atoms = state.atoms;
        let scale_factor = state.scale_factor;
        let appearance = state.common.borrow().appearance;
        let compositor_gpu = state.compositor_gpu.take();
        let supports_xinput_gestures = state.supports_xinput_gestures;
        let is_bgr = state
            .resource_database
            .get_string("Xft.rgba", "Xft.Rgba")
            .is_some_and(|v| v.eq_ignore_ascii_case("bgr"));
        let window = X11Window::new(
            handle,
            X11ClientStatePtr(Rc::downgrade(&self.0)),
            state.common.borrow().foreground_executor.clone(),
            state.gpu_context.clone(),
            compositor_gpu,
            params,
            &xcb_connection,
            client_side_decorations_supported,
            &net_moveresize_supported_by_screen,
            x_root_index,
            x_window,
            &atoms,
            scale_factor,
            appearance,
            parent_window,
            supports_xinput_gestures,
            is_bgr,
        )?;
        check_reply(
            || "Failed to set XdndAware property",
            state.xcb_connection.change_property32(
                xproto::PropMode::REPLACE,
                x_window,
                state.atoms.XdndAware,
                state.atoms.XA_ATOM,
                &[5],
            ),
        )
        .log_err();
        xcb_flush(&state.xcb_connection);

        let window_ref = WindowRef {
            window: window.0.clone(),
            refresh_state: None,
            refresh_demand: RefreshDemand::default(),
            last_visibility: Visibility::UNOBSCURED,
            is_mapped: false,
        };

        state.windows.insert(x_window, window_ref);
        Ok(Box::new(window))
    }

    pub(crate) fn set_cursor_style(&self, style: CursorStyle) {
        let mut state = self.0.borrow_mut();
        let Some(focused_window) = state.mouse_focused_window else {
            return;
        };
        let current_style = state
            .cursor_styles
            .get(&focused_window)
            .unwrap_or(&CursorStyle::Arrow);

        let window = state
            .mouse_focused_window
            .and_then(|w| state.windows.get(&w));

        let should_change = *current_style != style
            && (window.is_none() || window.is_some_and(|w| !w.is_blocked()));

        if !should_change {
            return;
        }

        state.cursor_styles.insert(focused_window, style);

        // Don't clobber the invisible cursor; restore reads back from `cursor_styles`.
        if state.cursor_hidden_window == Some(focused_window) {
            return;
        }

        let Some(cursor) = state.get_cursor_icon(style) else {
            return;
        };

        check_reply(
            || "Failed to set cursor style",
            state.xcb_connection.change_window_attributes(
                focused_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        state.xcb_connection.flush().log_err();
    }

    pub(crate) fn hide_cursor_until_mouse_moves(&self) {
        self.0.borrow_mut().hide_cursor_until_mouse_moves();
    }

    pub(crate) fn is_cursor_visible(&self) -> bool {
        self.0.borrow().cursor_hidden_window.is_none()
    }

    pub(crate) fn open_uri(&self, uri: &str) {
        open_uri_internal(
            self.with_common(|c| c.foreground_executor.background_executor()),
            uri,
            None,
            self.graphical_environment(),
        );
    }

    pub(crate) fn reveal_path(&self, path: PathBuf) {
        reveal_path_internal(
            self.with_common(|c| c.foreground_executor.background_executor()),
            path,
            None,
            self.graphical_environment(),
        );
    }

    pub(crate) fn begin_clipboard_handover(
        &self,
    ) -> Option<futures::channel::oneshot::Receiver<()>> {
        let receiver = self
            .0
            .borrow_mut()
            .clipboard
            .begin_handover()
            .unwrap_or_else(|error| {
                log::debug!("native clipboard manager handover: {error}");
                None
            });
        self.clipboard_progress();
        receiver
    }
    pub(crate) fn clipboard_handover_pending(&self) -> bool {
        self.0.borrow().clipboard.handover_pending()
    }

    pub(crate) fn clear_clipboard_if_owned(&self) -> bool {
        let cleared = self
            .0
            .borrow_mut()
            .clipboard
            .clear_if_owned()
            .unwrap_or_else(|error| {
                log::debug!("native clipboard clear: {error}");
                false
            });
        self.clipboard_progress();
        cleared
    }

    pub(crate) fn write_clipboard(&self, kind: ClipboardKind, item: gpui::ClipboardItem) {
        let result = self
            .0
            .borrow_mut()
            .clipboard
            .set(kind == ClipboardKind::Primary, item);
        if let Err(error) = result {
            log::debug!("native clipboard write: {error}");
        }
        self.clipboard_progress();
    }

    pub(crate) fn read_clipboard(&self, kind: ClipboardKind) -> Option<gpui::ClipboardItem> {
        let item = self
            .0
            .borrow_mut()
            .clipboard
            .cached_or_request(kind == ClipboardKind::Primary);
        self.clipboard_progress();
        item
    }

    pub(crate) fn read_clipboard_async(
        &self,
        kind: ClipboardKind,
    ) -> gpui::Task<Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>> {
        let primary = kind == ClipboardKind::Primary;
        let receiver = self.0.borrow_mut().clipboard.read(primary);
        self.clipboard_progress();
        self.0
            .borrow()
            .common
            .borrow()
            .foreground_executor
            .spawn(async move {
                receiver
                    .await
                    .unwrap_or(Err(gpui::ClipboardReadError::Cancelled))
            })
    }
    fn clipboard_progress(&self) {
        let mut state = self.0.borrow_mut();
        for event in std::mem::take(&mut state.clipboard.changes) {
            crate::linux::transfer::notify_clipboard(&state.common, event);
        }
        for job in std::mem::take(&mut state.clipboard.decode_jobs) {
            let this = state.this.clone();
            let background = state.common.borrow().background_executor.clone();
            let foreground = state.common.borrow().foreground_executor.clone();
            let task = background.spawn(async move { job.run() });
            foreground
                .spawn(async move {
                    let decoded = task.await;
                    if let Some(client) = this.get_client() {
                        client.0.borrow_mut().clipboard.finish_decoded(decoded);
                        client.clipboard_progress();
                    }
                })
                .detach();
        }
        if !state.clipboard.active() || state.clipboard_timer.is_some() {
            return;
        }
        let this = state.this.clone();
        let token = state.loop_handle.insert_source(
            calloop::timer::Timer::from_duration(Duration::from_millis(1)),
            move |_, _, _| {
                let Some(client) = this.get_client() else {
                    return calloop::timer::TimeoutAction::Drop;
                };
                client.0.borrow_mut().clipboard.tick();
                client.clipboard_progress();
                let mut state = client.0.borrow_mut();
                if state.clipboard.active() {
                    calloop::timer::TimeoutAction::ToDuration(Duration::from_millis(5))
                } else {
                    state.clipboard_timer = None;
                    calloop::timer::TimeoutAction::Drop
                }
            },
        );
        match token {
            Ok(token) => state.clipboard_timer = Some(token),
            Err(error) => log::error!("native clipboard deadline timer: {error}"),
        }
    }

    pub(crate) fn active_window(&self) -> Option<AnyWindowHandle> {
        let state = self.0.borrow();
        state.keyboard_focused_window.and_then(|focused_window| {
            state
                .windows
                .get(&focused_window)
                .map(|window| window.handle())
        })
    }

    pub(crate) fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        let state = self.0.borrow();
        let root = state.xcb_connection.setup().roots[state.x_root_index].root;

        let reply = state
            .xcb_connection
            .get_property(
                false,
                root,
                state.atoms._NET_CLIENT_LIST_STACKING,
                xproto::AtomEnum::WINDOW,
                0,
                u32::MAX,
            )
            .ok()?
            .reply()
            .ok()?;

        let window_ids = reply
            .value
            .chunks_exact(4)
            .filter_map(|chunk| chunk.try_into().ok().map(u32::from_ne_bytes))
            .collect::<Vec<xproto::Window>>();

        let mut handles = Vec::new();

        // We need to reverse, since _NET_CLIENT_LIST_STACKING has
        // a back-to-front order.
        // See: https://specifications.freedesktop.org/wm-spec/1.3/ar01s03.html
        for window_ref in window_ids
            .iter()
            .rev()
            .filter_map(|&win| state.windows.get(&win))
        {
            handles.push(window_ref.handle());
        }

        Some(handles)
    }

    #[cfg(feature = "xdg-portal")]
    pub(crate) fn window_identifier(
        &self,
    ) -> impl Future<Output = Option<WindowIdentifier>> + Send + 'static {
        let state = self.0.borrow();
        state
            .keyboard_focused_window
            .and_then(|focused_window| state.windows.get(&focused_window))
            .map(|window| window.window.x_window as u64)
            .map(|x_window| std::future::ready(Some(WindowIdentifier::from_xid(x_window))))
            .unwrap_or(std::future::ready(None))
    }
}

impl X11ClientState {
    /// Asks the source for the dragged data unless this drag already did.
    fn request_xdnd_data(&mut self, time: xproto::Timestamp) {
        if self.xdnd_state.is_unrequested() {
            let requestor = self.start_xdnd_read(time).log_err();
            self.xdnd_state.request(requestor);
        }
    }

    /// Converts the dragged data into a property of a new window and returns that window.
    fn start_xdnd_read(&self, time: xproto::Timestamp) -> anyhow::Result<xproto::Window> {
        let xcb = &self.xcb_connection;
        let requestor = xcb.generate_id()?;
        let this = self.this.clone();
        // The window names the read, so this timer cannot end a later one.
        self.loop_handle
            .insert_source(
                calloop::timer::Timer::from_duration(TRANSFER_TIMEOUT),
                move |_, _, _| {
                    if let Some(client) = this.get_client()
                        && client.0.borrow().xdnd_state.is_reading(requestor)
                    {
                        log::warn!("the XDnD source did not send its data in time");
                        client.finish_xdnd_read(ExternalPaths::default());
                        // The answer to the source can read events that no longer wake the loop.
                        let xcb = client.0.borrow().xcb_connection.clone();
                        client.process_x11_events(&xcb).log_err();
                    }
                    calloop::timer::TimeoutAction::Drop
                },
            )
            .map_err(|error| anyhow!("Failed to time the XDnD read: {error}"))?;
        xcb.create_window(
            0,
            requestor,
            xcb.setup().roots[self.x_root_index].root,
            0,
            0,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_ONLY,
            0,
            &xproto::CreateWindowAux::new(),
        )?
        .ignore_error();
        check_reply(
            || "Failed to convert selection for drag and drop",
            xcb.convert_selection(
                requestor,
                self.atoms.XdndSelection,
                self.xdnd_state.drag_type,
                self.atoms.XDND_DATA,
                time,
            ),
        )
        .inspect_err(|_| destroy_requestor(xcb, requestor))?;
        Ok(requestor)
    }

    /// The local files that the source stored on `requestor`.
    fn xdnd_paths(&self, requestor: xproto::Window) -> ExternalPaths {
        get_reply(
            || "Failed to get XDND_DATA",
            self.xcb_connection.get_property(
                false,
                requestor,
                self.atoms.XDND_DATA,
                AtomEnum::ANY,
                0,
                (BYTE_LIMIT / 4) as u32,
            ),
        )
        .log_err()
        .map(|reply| answered_paths(&reply, self.xdnd_state.drag_type, &self.atoms))
        .unwrap_or_default()
    }

    /// Ends the read of the dragged data if it is running. Its window goes, and with it whatever
    /// the source stored or still sends.
    fn end_xdnd_read(&mut self, has_paths: bool) {
        if let Some(requestor) = self.xdnd_state.end_read(has_paths) {
            destroy_requestor(&self.xcb_connection, requestor);
        }
    }

    fn take_xdnd(&mut self) -> Xdnd {
        self.end_xdnd_read(false);
        std::mem::take(&mut self.xdnd_state)
    }

    /// Ends the drag, if there is one, without a drop. A source that already dropped is told so.
    /// Returns the target, which must tell the app, unless it closed.
    fn abandon_xdnd(&mut self) -> Option<X11WindowStatePtr> {
        let drag = self.take_xdnd();
        if drag.source == x11rb::NONE {
            return None;
        }
        if drag.dropped {
            xdnd_send(&self.xcb_connection, drag.finished(&self.atoms, false));
        }
        self.windows
            .get(&drag.target)
            .map(|window| window.window.clone())
    }

    fn has_xim(&self) -> bool {
        self.ximc.is_some() && self.xim_handler.is_some()
    }

    fn take_xim(&mut self) -> Option<(X11rbClient<Arc<XCBConnection>>, XimHandler)> {
        let ximc = self
            .ximc
            .take()
            .ok_or(anyhow!("bug: XIM connection not set"))
            .log_err()?;
        if let Some(xim_handler) = self.xim_handler.take() {
            Some((ximc, xim_handler))
        } else {
            self.ximc = Some(ximc);
            log::error!("bug: XIM handler not set");
            None
        }
    }

    fn restore_xim(&mut self, ximc: X11rbClient<Arc<XCBConnection>>, xim_handler: XimHandler) {
        self.ximc = Some(ximc);
        self.xim_handler = Some(xim_handler);
    }

    fn update_refresh_loop(&mut self, x_window: xproto::Window) {
        let Some(window_ref) = self.windows.get_mut(&x_window) else {
            return;
        };
        let is_visible = window_ref.visibility().is_visible();
        match (is_visible, window_ref.refresh_state.take()) {
            (false, refresh_state @ Some(RefreshState::Hidden { .. }))
            | (false, refresh_state @ None)
            | (true, refresh_state @ Some(RefreshState::PeriodicRefresh { .. })) => {
                window_ref.refresh_state = refresh_state;
            }
            (
                false,
                Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token,
                }),
            ) => {
                window_ref.refresh_demand.park();
                window_ref.refresh_state = Some(RefreshState::Hidden { refresh_rate });
                if let Some(event_loop_token) = event_loop_token {
                    self.loop_handle.remove(event_loop_token);
                }
            }
            (true, Some(RefreshState::Hidden { refresh_rate })) => {
                // A shown window ticks once, then parks unless a frame is owed.
                let timer = window_ref.refresh_demand.start();
                let event_loop_token = self.start_refresh_loop(x_window, refresh_rate, timer, None);
                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                window_ref.refresh_state = Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token: Some(event_loop_token),
                });
            }
            (true, None) => {
                let Some(screen_resources) = get_reply(
                    || "Failed to get screen resources",
                    self.xcb_connection
                        .randr_get_screen_resources_current(x_window),
                )
                .log_err() else {
                    return;
                };

                // Ideally this would be re-queried when the window changes screens, but there
                // doesn't seem to be an efficient / straightforward way to do this. Should also be
                // updated when screen configurations change.
                let mode_info = screen_resources.crtcs.iter().find_map(|crtc| {
                    let crtc_info = self
                        .xcb_connection
                        .randr_get_crtc_info(*crtc, x11rb::CURRENT_TIME)
                        .ok()?
                        .reply()
                        .ok()?;

                    screen_resources
                        .modes
                        .iter()
                        .find(|m| m.id == crtc_info.mode)
                });
                let refresh_rate = match mode_info {
                    Some(mode_info) => mode_refresh_rate(mode_info),
                    None => {
                        log::error!(
                            "Failed to get screen mode info from xrandr, \
                            defaulting to 60hz refresh rate."
                        );
                        Duration::from_micros(1_000_000 / 60)
                    }
                };

                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                let timer = window_ref.refresh_demand.start();
                let event_loop_token = self.start_refresh_loop(x_window, refresh_rate, timer, None);
                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                window_ref.refresh_state = Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token: Some(event_loop_token),
                });
            }
        }
    }

    /// Makes the next frame of a window repaint everything, and asks for that frame.
    #[cfg(feature = "xdg-portal")]
    fn request_redraw(&mut self, x_window: xproto::Window) {
        if let Some(window_ref) = self.windows.get(&x_window) {
            window_ref.window.state.borrow_mut().redraw_requested = true;
            self.schedule_frame(x_window);
        }
    }

    // Wakes a parked refresh timer when GPUI owes the window a frame.
    fn schedule_frame(&mut self, x_window: xproto::Window) {
        self.arm_refresh_loop(x_window, None);
    }

    fn arm_refresh_loop(&mut self, x_window: xproto::Window, retry_at: Option<Instant>) {
        let Some(window_ref) = self.windows.get_mut(&x_window) else {
            return;
        };
        // An unmapped or hidden window ticks once when it is shown.
        let Some(RefreshState::PeriodicRefresh {
            refresh_rate,
            ref mut event_loop_token,
        }) = window_ref.refresh_state
        else {
            return;
        };
        let timer = if retry_at.is_some() {
            window_ref.refresh_demand.request_retry()
        } else {
            window_ref.refresh_demand.request()
        };
        let Some(timer) = timer else {
            return;
        };
        if let Some(token) = event_loop_token.take() {
            self.loop_handle.remove(token);
        }
        let event_loop_token = self.start_refresh_loop(x_window, refresh_rate, timer, retry_at);
        if let Some(window_ref) = self.windows.get_mut(&x_window)
            && let Some(RefreshState::PeriodicRefresh {
                event_loop_token: token,
                ..
            }) = &mut window_ref.refresh_state
        {
            *token = Some(event_loop_token);
        }
    }

    #[must_use]
    fn start_refresh_loop(
        &self,
        x_window: xproto::Window,
        refresh_rate: Duration,
        timer: u64,
        retry_at: Option<Instant>,
    ) -> RegistrationToken {
        let source = retry_at.map_or_else(
            calloop::timer::Timer::immediate,
            calloop::timer::Timer::from_deadline,
        );
        self.loop_handle
            .insert_source(source, {
                let this = self.this.clone();
                move |instant, (), _| {
                    let Some(client) = this.get_client() else {
                        return calloop::timer::TimeoutAction::Drop;
                    };
                    let (xcb_connection, window) = {
                        let mut state = client.0.borrow_mut();
                        let xcb_connection = state.xcb_connection.clone();
                        let window = state.windows.get_mut(&x_window).and_then(|window_ref| {
                            window_ref
                                .refresh_demand
                                .begin_tick(timer)
                                .then(|| window_ref.window.clone())
                        });
                        (xcb_connection, window)
                    };
                    let Some(window) = window else {
                        return calloop::timer::TimeoutAction::Drop;
                    };
                    // A present outside a tick, such as an expose, owes this tick nothing.
                    window.take_frame_owed();
                    window.refresh(refresh_frame_options(
                        instant,
                        window.present_retry_at(),
                        Instant::now(),
                    ));
                    client.process_x11_events(&xcb_connection).log_err();

                    // A present asks for the next tick, as a Wayland frame callback does.
                    let frame_owed = window.take_frame_owed();
                    let retry_at = window.present_retry_at();
                    let (again, retry_only) = {
                        let mut state = client.0.borrow_mut();
                        let Some(window_ref) = state.windows.get_mut(&x_window) else {
                            return calloop::timer::TimeoutAction::Drop;
                        };
                        let again = finish_refresh_tick(
                            &mut window_ref.refresh_demand,
                            &mut window_ref.refresh_state,
                            timer,
                            frame_owed,
                            retry_at.is_some(),
                        );
                        (again, window_ref.refresh_demand.retry_only)
                    };
                    refresh_timeout_action(
                        again,
                        retry_at.filter(|_| retry_only),
                        instant,
                        Instant::now(),
                        refresh_rate,
                    )
                }
            })
            .expect("Failed to initialize window refresh timer")
    }

    fn get_cursor_icon(&mut self, style: CursorStyle) -> Option<xproto::Cursor> {
        if let Some(cursor) = self.cursor_cache.get(&style) {
            return *cursor;
        }

        let result = 'outer: {
            let mut errors = String::new();
            let cursor_icon_names = cursor_style_to_icon_names(style);
            for cursor_icon_name in cursor_icon_names {
                match self
                    .cursor_handle
                    .load_cursor(&self.xcb_connection, cursor_icon_name)
                {
                    Ok(loaded_cursor) => {
                        if loaded_cursor != x11rb::NONE {
                            break 'outer Ok(loaded_cursor);
                        }
                    }
                    Err(err) => {
                        errors.push_str(&err.to_string());
                        errors.push('\n');
                    }
                }
            }
            if errors.is_empty() {
                Err(anyhow!(
                    "errors while loading cursor icons {:?}:\n{}",
                    cursor_icon_names,
                    errors
                ))
            } else {
                Err(anyhow!("did not find cursor icons {:?}", cursor_icon_names))
            }
        };

        let cursor = match result {
            Ok(cursor) => Some(cursor),
            Err(err) => {
                match self
                    .cursor_handle
                    .load_cursor(&self.xcb_connection, DEFAULT_CURSOR_ICON_NAME)
                {
                    Ok(default) => {
                        log_cursor_icon_warning(err.context(format!(
                            "X11: error loading cursor icon, falling back on default icon '{}'",
                            DEFAULT_CURSOR_ICON_NAME
                        )));
                        Some(default)
                    }
                    Err(default_err) => {
                        log_cursor_icon_warning(err.context(default_err).context(format!(
                            "X11: error loading default cursor fallback '{}'",
                            DEFAULT_CURSOR_ICON_NAME
                        )));
                        None
                    }
                }
            }
        };

        self.cursor_cache.insert(style, cursor);
        cursor
    }

    fn get_or_create_invisible_cursor(&mut self) -> Option<xproto::Cursor> {
        if let Some(cursor) = self.invisible_cursor_cache {
            return Some(cursor);
        }
        let cursor = create_invisible_cursor(&self.xcb_connection)
            .context("X11: error while creating invisible cursor")
            .log_err()?;
        self.invisible_cursor_cache = Some(cursor);
        Some(cursor)
    }

    fn hide_cursor_until_mouse_moves(&mut self) {
        if self.cursor_hidden_window.is_some() {
            return;
        }
        let Some(focused_window) = self.mouse_focused_window else {
            // No window to apply the per-window invisible cursor to.
            return;
        };
        let Some(invisible_cursor) = self.get_or_create_invisible_cursor() else {
            return;
        };
        check_reply(
            || "Failed to hide cursor",
            self.xcb_connection.change_window_attributes(
                focused_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(invisible_cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        self.xcb_connection.flush().log_err();
        self.cursor_hidden_window = Some(focused_window);
    }

    fn restore_cursor_after_hide(&mut self) {
        let Some(hidden_window) = self.cursor_hidden_window.take() else {
            return;
        };
        let style = self
            .cursor_styles
            .get(&hidden_window)
            .copied()
            .unwrap_or(CursorStyle::Arrow);
        let Some(cursor) = self.get_cursor_icon(style) else {
            log::warn!(
                "X11: no cursor icon available to restore {:?} after hide; cursor may stay invisible",
                style
            );
            return;
        };
        check_reply(
            || "Failed to restore cursor style after hide",
            self.xcb_connection.change_window_attributes(
                hidden_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        self.xcb_connection.flush().log_err();
    }
}

// Adapted from:
// https://docs.rs/winit/0.29.11/src/winit/platform_impl/linux/x11/monitor.rs.html#103-111
pub fn mode_refresh_rate(mode: &randr::ModeInfo) -> Duration {
    if mode.dot_clock == 0 || mode.htotal == 0 || mode.vtotal == 0 {
        return Duration::from_millis(16);
    }

    let millihertz = mode.dot_clock as u64 * 1_000 / (mode.htotal as u64 * mode.vtotal as u64);
    let micros = 1_000_000_000 / millihertz;
    log::info!("Refreshing every {}ms", micros / 1_000);
    Duration::from_micros(micros)
}

/// Applies a visibility change to the refresh loop and reports the
/// resulting visibility to the window. Consumes the client borrow because the
/// visibility callback re-enters GPUI.
fn handle_visibility_changed(mut state: RefMut<'_, X11ClientState>, x_window: xproto::Window) {
    state.update_refresh_loop(x_window);
    let Some(window_ref) = state.windows.get(&x_window) else {
        return;
    };
    let is_mapped = window_ref.is_mapped;
    let visibility = window_ref.visibility();
    let window = window_ref.window.clone();
    drop(state);
    window.set_mapped(is_mapped);
    window.set_visibility(visibility);
}

/// XI2 reports pointer coordinates in FP16.16 fixed point: whole pixels in the
/// high 16 bits and the fraction in the low 16, so one pixel is 65536 units.
fn xi2_position(x: xinput::Fp1616, y: xinput::Fp1616, scale_factor: f32) -> Point<Pixels> {
    let logical = |value: xinput::Fp1616| px(value as f32 / 65536.0 / scale_factor);
    point(logical(x), logical(y))
}

fn fp3232_bits(value: xinput::Fp3232) -> i64 {
    (i64::from(value.integral) << 32) | i64::from(value.frac)
}

fn detect_compositor_gpu(
    xcb_connection: &XCBConnection,
    screen: &xproto::Screen,
) -> Option<CompositorGpuHint> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    xcb_connection
        .extension_information(dri3::X11_EXTENSION_NAME)
        .ok()??;

    let reply = dri3::open(xcb_connection, screen.root, 0)
        .ok()?
        .reply()
        .ok()?;
    let fd = reply.device_fd;

    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let metadata = std::fs::metadata(&path).ok()?;

    crate::linux::compositor_gpu_hint_from_dev_t(metadata.rdev())
}

fn check_compositor_present(xcb_connection: &XCBConnection, root: xproto::Window) -> bool {
    // Method 1: Check for _NET_WM_CM_S{root}
    let atom_name = format!("_NET_WM_CM_S{}", root);
    let atom1 = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    let method1 = match atom1.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => {
            let atom = reply.atom;
            get_reply(
                || format!("Failed to get {atom_name} owner"),
                xcb_connection.get_selection_owner(atom),
            )
            .map(|reply| reply.owner != 0)
            .log_with_level(Level::Debug)
            .unwrap_or(false)
        }
        _ => false,
    };

    // Method 2: Check for _NET_WM_CM_OWNER
    let atom_name = "_NET_WM_CM_OWNER";
    let atom2 = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    let method2 = match atom2.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => {
            let atom = reply.atom;
            get_reply(
                || format!("Failed to get {atom_name}"),
                xcb_connection.get_property(false, root, atom, xproto::AtomEnum::WINDOW, 0, 1),
            )
            .map(|reply| reply.value_len > 0)
            .unwrap_or(false)
        }
        _ => return false,
    };

    // Method 3: Check for _NET_SUPPORTING_WM_CHECK
    let atom_name = "_NET_SUPPORTING_WM_CHECK";
    let atom3 = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    let method3 = match atom3.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => {
            let atom = reply.atom;
            get_reply(
                || format!("Failed to get {atom_name}"),
                xcb_connection.get_property(false, root, atom, xproto::AtomEnum::WINDOW, 0, 1),
            )
            .map(|reply| reply.value_len > 0)
            .unwrap_or(false)
        }
        _ => return false,
    };

    log::debug!(
        "Compositor detection: _NET_WM_CM_S?={}, _NET_WM_CM_OWNER={}, _NET_SUPPORTING_WM_CHECK={}",
        method1,
        method2,
        method3
    );

    method1 || method2 || method3
}

fn read_net_supported(
    xcb_connection: &XCBConnection,
    atoms: &XcbAtoms,
    root: xproto::Window,
) -> Vec<u32> {
    let Some(supported_atoms) = get_reply(
        || "Failed to get _NET_SUPPORTED",
        xcb_connection.get_property(
            false,
            root,
            atoms._NET_SUPPORTED,
            xproto::AtomEnum::ATOM,
            0,
            1024,
        ),
    )
    .log_with_level(Level::Debug) else {
        return Vec::new();
    };

    supported_atoms
        .value
        .chunks_exact(4)
        .filter_map(|chunk| chunk.try_into().ok().map(u32::from_ne_bytes))
        .collect()
}

fn xdnd_enter_atom(
    data: ClientMessageData,
    uri_list: xproto::Atom,
    supported_text: &[xproto::Atom],
    read_type_list: impl FnOnce(xproto::Window) -> Option<xproto::GetPropertyReply>,
) -> xproto::Atom {
    let [source, flags, first, second, third] = data.as_data32();
    if flags & 1 != 0 {
        let reply = read_type_list(source);
        let offered = reply.as_ref().and_then(|reply| reply.value32());
        xdnd_preferred_atom(offered.into_iter().flatten(), uri_list, supported_text)
    } else {
        xdnd_preferred_atom([first, second, third], uri_list, supported_text)
    }
}

fn xdnd_preferred_atom(
    offered: impl IntoIterator<Item = xproto::Atom>,
    uri_list: xproto::Atom,
    supported_text: &[xproto::Atom],
) -> xproto::Atom {
    let mut fallback = None;
    for atom in offered {
        // File drops need URLs; a plain-text offer may contain only bare paths.
        if atom == uri_list {
            return atom;
        }
        if fallback.is_none() && supported_text.contains(&atom) {
            fallback = Some(atom);
        }
    }
    fallback.unwrap_or(x11rb::NONE)
}

/// Makes the app forget the dragged files.
fn end_file_drag(window: &X11WindowStatePtr) {
    window.handle_input(PlatformInput::FileDrop(FileDropEvent::Exited));
}

fn destroy_requestor(xcb_connection: &XCBConnection, requestor: xproto::Window) {
    if let Some(cookie) = xcb_connection.destroy_window(requestor).log_err() {
        cookie.ignore_error();
    }
    xcb_flush(xcb_connection);
}

fn xdnd_send(xcb_connection: &XCBConnection, message: ClientMessageEvent) {
    check_reply(
        || "Failed to answer the XDnD source",
        xcb_connection.send_event(false, message.window, EventMask::default(), message),
    )
    .log_err();
    xcb_connection.flush().log_err();
}

/// Recomputes `pointer_device_states` by querying all pointer devices.
/// When a device is present in `scroll_values_to_preserve`, its value for `ScrollAxisState.scroll_value` is used.
fn current_pointer_device_states(
    xcb_connection: &XCBConnection,
    scroll_values_to_preserve: &BTreeMap<xinput::DeviceId, PointerDeviceState>,
) -> Option<BTreeMap<xinput::DeviceId, PointerDeviceState>> {
    let devices_query_result = get_reply(
        || "Failed to query XInput devices",
        xcb_connection.xinput_xi_query_device(XINPUT_ALL_DEVICES),
    )
    .log_err()?;

    let mut pointer_device_states = BTreeMap::new();
    pointer_device_states.extend(
        devices_query_result
            .infos
            .iter()
            .filter(|info| is_pointer_device(info.type_))
            .filter_map(|info| {
                let scroll_data = info
                    .classes
                    .iter()
                    .filter_map(|class| class.data.as_scroll())
                    .copied()
                    .rev()
                    .collect::<Vec<_>>();
                let old_state = scroll_values_to_preserve.get(&info.deviceid);
                let old_horizontal = old_state.map(|state| &state.horizontal);
                let old_vertical = old_state.map(|state| &state.vertical);
                let horizontal = scroll_data
                    .iter()
                    .find(|data| data.scroll_type == xinput::ScrollType::HORIZONTAL)
                    .map(|data| scroll_data_to_axis_state(data, old_horizontal));
                let vertical = scroll_data
                    .iter()
                    .find(|data| data.scroll_type == xinput::ScrollType::VERTICAL)
                    .map(|data| scroll_data_to_axis_state(data, old_vertical));
                if horizontal.is_none() && vertical.is_none() {
                    None
                } else {
                    Some((
                        info.deviceid,
                        PointerDeviceState {
                            horizontal: horizontal.unwrap_or_else(Default::default),
                            vertical: vertical.unwrap_or_else(Default::default),
                        },
                    ))
                }
            }),
    );
    if pointer_device_states.is_empty() {
        log::error!("Found no xinput mouse pointers.");
    }
    Some(pointer_device_states)
}

/// Returns true if the device is a pointer device. Does not include pointer device groups.
fn is_pointer_device(type_: xinput::DeviceType) -> bool {
    type_ == xinput::DeviceType::SLAVE_POINTER
}

fn scroll_data_to_axis_state(
    data: &xinput::DeviceClassDataScroll,
    old_axis_state_with_valid_scroll_value: Option<&ScrollAxisState>,
) -> ScrollAxisState {
    ScrollAxisState {
        valuator_number: Some(data.number),
        multiplier: SCROLL_LINES / fp3232_bits(data.increment) as f32,
        scroll_value: old_axis_state_with_valid_scroll_value.and_then(|state| state.scroll_value),
    }
}

fn reset_all_pointer_device_scroll_positions(
    pointer_device_states: &mut BTreeMap<xinput::DeviceId, PointerDeviceState>,
) {
    pointer_device_states
        .iter_mut()
        .for_each(|(_, device_state)| reset_pointer_device_scroll_positions(device_state));
}

fn reset_pointer_device_scroll_positions(pointer: &mut PointerDeviceState) {
    pointer.horizontal.scroll_value = None;
    pointer.vertical.scroll_value = None;
}

/// Returns the scroll delta for a smooth scrolling motion event, or `None` if no scroll data is present.
fn get_scroll_delta_and_update_state(
    pointer: &mut PointerDeviceState,
    event: &xinput::MotionEvent,
) -> Option<Point<f32>> {
    let delta_x = get_axis_scroll_delta_and_update_state(event, &mut pointer.horizontal);
    let delta_y = get_axis_scroll_delta_and_update_state(event, &mut pointer.vertical);
    if delta_x.is_some() || delta_y.is_some() {
        Some(Point::new(delta_x.unwrap_or(0.0), delta_y.unwrap_or(0.0)))
    } else {
        None
    }
}

fn get_axis_scroll_delta_and_update_state(
    event: &xinput::MotionEvent,
    axis: &mut ScrollAxisState,
) -> Option<f32> {
    let axis_index = get_valuator_axis_index(&event.valuator_mask, axis.valuator_number?)?;
    if let Some(axis_value) = event.axisvalues.get(axis_index) {
        // XInput reports cumulative positions. Rounding them to f32 before
        // subtraction loses small wheel movements as the position grows.
        let new_scroll = fp3232_bits(*axis_value);
        let delta_scroll = axis
            .scroll_value
            .map(|old_scroll| old_scroll.wrapping_sub(new_scroll) as f32 * axis.multiplier);
        axis.scroll_value = Some(new_scroll);
        delta_scroll
    } else {
        log::error!("Encountered invalid XInput valuator_mask, scrolling may not work properly.");
        None
    }
}

fn make_scroll_wheel_event(
    position: Point<Pixels>,
    scroll_delta: Point<f32>,
    modifiers: Modifiers,
) -> gpui::ScrollEvent {
    // When shift is held down, vertical scrolling turns into horizontal scrolling.
    let delta = if modifiers.shift {
        Point {
            x: scroll_delta.y,
            y: 0.0,
        }
    } else {
        scroll_delta
    };
    gpui::ScrollEvent {
        position,
        delta: ScrollDelta::Lines(delta),
        modifiers,
        touch_phase: TouchPhase::default(),
        source: gpui::ScrollSource::Pointer,
    }
}

fn create_invisible_cursor(
    connection: &XCBConnection,
) -> anyhow::Result<crate::linux::x11::client::xproto::Cursor> {
    let empty_pixmap = connection.generate_id()?;
    let root = connection.setup().roots[0].root;
    connection.create_pixmap(1, empty_pixmap, root, 1, 1)?;

    let cursor = connection.generate_id()?;
    connection.create_cursor(cursor, empty_pixmap, empty_pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;

    connection.free_pixmap(empty_pixmap)?;

    xcb_flush(connection);
    Ok(cursor)
}

enum DpiMode {
    Randr,
    Scale(f32),
    NotSet,
}

fn get_scale_factor(
    connection: &XCBConnection,
    resource_database: &Database,
    screen_index: usize,
) -> f32 {
    let env_dpi = std::env::var(GPUI_X11_SCALE_FACTOR_ENV)
        .ok()
        .map(|var| {
            if var.to_lowercase() == "randr" {
                DpiMode::Randr
            } else if let Ok(scale) = var.parse::<f32>() {
                if valid_scale_factor(scale) {
                    DpiMode::Scale(scale)
                } else {
                    panic!(
                        "`{}` must be a positive normal number or `randr`. Got `{}`",
                        GPUI_X11_SCALE_FACTOR_ENV, var
                    );
                }
            } else if var.is_empty() {
                DpiMode::NotSet
            } else {
                panic!(
                    "`{}` must be a positive number or `randr`. Got `{}`",
                    GPUI_X11_SCALE_FACTOR_ENV, var
                );
            }
        })
        .unwrap_or(DpiMode::NotSet);

    match env_dpi {
        DpiMode::Scale(scale) => {
            log::info!(
                "Using scale factor from {}: {}",
                GPUI_X11_SCALE_FACTOR_ENV,
                scale
            );
            return scale;
        }
        DpiMode::Randr => {
            if let Some(scale) = get_randr_scale_factor(connection, screen_index) {
                log::info!(
                    "Using RandR scale factor from {}=randr: {}",
                    GPUI_X11_SCALE_FACTOR_ENV,
                    scale
                );
                return scale;
            }
            log::warn!("Failed to calculate RandR scale factor, falling back to default");
            return 1.0;
        }
        DpiMode::NotSet => {}
    }

    // TODO: Use scale factor from XSettings here

    if let Some(dpi) = resource_database
        .get_value::<f32>("Xft.dpi", "Xft.dpi")
        .ok()
        .flatten()
    {
        let scale = dpi / 96.0; // base dpi
        log::info!("Using scale factor from Xft.dpi: {}", scale);
        return scale;
    }

    if let Some(scale) = get_randr_scale_factor(connection, screen_index) {
        log::info!("Using RandR scale factor: {}", scale);
        return scale;
    }

    log::info!("Using default scale factor: 1.0");
    1.0
}

fn get_randr_scale_factor(connection: &XCBConnection, screen_index: usize) -> Option<f32> {
    let root = connection.setup().roots.get(screen_index)?.root;

    let version_cookie = connection.randr_query_version(1, 6).ok()?;
    let version_reply = version_cookie.reply().ok()?;
    if version_reply.major_version < 1
        || (version_reply.major_version == 1 && version_reply.minor_version < 5)
    {
        return legacy_get_randr_scale_factor(connection, root); // for randr <1.5
    }

    let monitors_cookie = connection.randr_get_monitors(root, true).ok()?; // true for active only
    let monitors_reply = monitors_cookie.reply().ok()?;

    let mut fallback_scale: Option<f32> = None;
    for monitor in monitors_reply.monitors {
        if monitor.width_in_millimeters == 0 || monitor.height_in_millimeters == 0 {
            continue;
        }
        let scale_factor = get_dpi_factor(
            (monitor.width as u32, monitor.height as u32),
            (
                monitor.width_in_millimeters as u64,
                monitor.height_in_millimeters as u64,
            ),
        );
        if monitor.primary {
            return Some(scale_factor);
        } else if fallback_scale.is_none() {
            fallback_scale = Some(scale_factor);
        }
    }

    fallback_scale
}

fn legacy_get_randr_scale_factor(connection: &XCBConnection, root: u32) -> Option<f32> {
    let primary_cookie = connection.randr_get_output_primary(root).ok()?;
    let primary_reply = primary_cookie.reply().ok()?;
    let primary_output = primary_reply.output;

    let primary_output_cookie = connection
        .randr_get_output_info(primary_output, x11rb::CURRENT_TIME)
        .ok()?;
    let primary_output_info = primary_output_cookie.reply().ok()?;

    // try primary
    if primary_output_info.connection == randr::Connection::CONNECTED
        && primary_output_info.mm_width > 0
        && primary_output_info.mm_height > 0
        && primary_output_info.crtc != 0
    {
        let crtc_cookie = connection
            .randr_get_crtc_info(primary_output_info.crtc, x11rb::CURRENT_TIME)
            .ok()?;
        let crtc_info = crtc_cookie.reply().ok()?;

        if crtc_info.width > 0 && crtc_info.height > 0 {
            let scale_factor = get_dpi_factor(
                (crtc_info.width as u32, crtc_info.height as u32),
                (
                    primary_output_info.mm_width as u64,
                    primary_output_info.mm_height as u64,
                ),
            );
            return Some(scale_factor);
        }
    }

    // fallback: full scan
    let resources_cookie = connection.randr_get_screen_resources_current(root).ok()?;
    let screen_resources = resources_cookie.reply().ok()?;

    let mut crtc_cookies = Vec::with_capacity(screen_resources.crtcs.len());
    for &crtc in &screen_resources.crtcs {
        if let Ok(cookie) = connection.randr_get_crtc_info(crtc, x11rb::CURRENT_TIME) {
            crtc_cookies.push((crtc, cookie));
        }
    }

    let mut crtc_infos: FxHashMap<randr::Crtc, randr::GetCrtcInfoReply> = FxHashMap::default();
    let mut valid_outputs: FxHashSet<randr::Output> = FxHashSet::default();
    for (crtc, cookie) in crtc_cookies {
        if let Ok(reply) = cookie.reply()
            && reply.width > 0
            && reply.height > 0
            && !reply.outputs.is_empty()
        {
            crtc_infos.insert(crtc, reply.clone());
            valid_outputs.extend(&reply.outputs);
        }
    }

    if valid_outputs.is_empty() {
        return None;
    }

    let mut output_cookies = Vec::with_capacity(valid_outputs.len());
    for &output in &valid_outputs {
        if let Ok(cookie) = connection.randr_get_output_info(output, x11rb::CURRENT_TIME) {
            output_cookies.push((output, cookie));
        }
    }
    let mut output_infos: FxHashMap<randr::Output, randr::GetOutputInfoReply> =
        FxHashMap::default();
    for (output, cookie) in output_cookies {
        if let Ok(reply) = cookie.reply() {
            output_infos.insert(output, reply);
        }
    }

    let mut fallback_scale: Option<f32> = None;
    for crtc_info in crtc_infos.values() {
        for &output in &crtc_info.outputs {
            if let Some(output_info) = output_infos.get(&output) {
                if output_info.connection != randr::Connection::CONNECTED {
                    continue;
                }

                if output_info.mm_width == 0 || output_info.mm_height == 0 {
                    continue;
                }

                let scale_factor = get_dpi_factor(
                    (crtc_info.width as u32, crtc_info.height as u32),
                    (output_info.mm_width as u64, output_info.mm_height as u64),
                );

                if output != primary_output && fallback_scale.is_none() {
                    fallback_scale = Some(scale_factor);
                }
            }
        }
    }

    fallback_scale
}

fn get_dpi_factor((width_px, height_px): (u32, u32), (width_mm, height_mm): (u64, u64)) -> f32 {
    let ppmm = ((width_px as f64 * height_px as f64) / (width_mm as f64 * height_mm as f64)).sqrt(); // pixels per mm

    const MM_PER_INCH: f64 = 25.4;
    const BASE_DPI: f64 = 96.0;
    const QUANTIZE_STEP: f64 = 12.0; // e.g. 1.25 = 15/12, 1.5 = 18/12, 1.75 = 21/12, 2.0 = 24/12
    const MIN_SCALE: f64 = 1.0;
    const MAX_SCALE: f64 = 20.0;

    let dpi_factor =
        ((ppmm * (QUANTIZE_STEP * MM_PER_INCH / BASE_DPI)).round() / QUANTIZE_STEP).max(MIN_SCALE);

    let validated_factor = if dpi_factor <= MAX_SCALE {
        dpi_factor
    } else {
        MIN_SCALE
    };

    if valid_scale_factor(validated_factor as f32) {
        validated_factor as f32
    } else {
        log::warn!(
            "Calculated DPI factor {} is invalid, using 1.0",
            validated_factor
        );
        1.0
    }
}

#[inline]
fn valid_scale_factor(scale_factor: f32) -> bool {
    scale_factor.is_sign_positive() && scale_factor.is_normal()
}

/// Reads the keymap and the pressed modifiers from the X server. xkbcommon returns null for a
/// keymap that it cannot read, which its wrappers pass on.
fn read_xkb_state(
    context: &xkbc::Context,
    connection: &XCBConnection,
    device_id: i32,
) -> anyhow::Result<xkbc::State> {
    let keymap = xkbc::x11::keymap_new_from_device(
        context,
        connection,
        device_id,
        xkbc::KEYMAP_COMPILE_NO_FLAGS,
    );
    anyhow::ensure!(
        !keymap.get_raw_ptr().is_null(),
        "X11: Failed to read the keymap"
    );
    let state = xkbc::x11::state_new_from_device(&keymap, connection, device_id);
    anyhow::ensure!(
        !state.get_raw_ptr().is_null(),
        "X11: Failed to read the keyboard state"
    );
    Ok(state)
}

#[inline]
fn xkb_state_for_key_event(xkb: &xkbc::State, event_state: xproto::KeyButMask) -> xkbc::State {
    let keymap = xkb.get_keymap();
    let mut key_event_state = xkbc::State::new(&keymap);

    let latched_modifiers = xkb.serialize_mods(xkbc::STATE_MODS_LATCHED);
    let locked_modifiers = xkb.serialize_mods(xkbc::STATE_MODS_LOCKED);
    let active_modifier_mask: xkbc::ModMask = u16::from(
        event_state
            & (xproto::KeyButMask::SHIFT
                | xproto::KeyButMask::LOCK
                | xproto::KeyButMask::CONTROL
                | xproto::KeyButMask::MOD1
                | xproto::KeyButMask::MOD2
                | xproto::KeyButMask::MOD3
                | xproto::KeyButMask::MOD4
                | xproto::KeyButMask::MOD5),
    )
    .into();
    let depressed_modifiers = active_modifier_mask & !(latched_modifiers | locked_modifiers);

    key_event_state.update_mask(
        depressed_modifiers,
        latched_modifiers,
        locked_modifiers,
        xkb.serialize_layout(xkbc::STATE_LAYOUT_DEPRESSED),
        xkb.serialize_layout(xkbc::STATE_LAYOUT_LATCHED),
        xkb.serialize_layout(xkbc::STATE_LAYOUT_LOCKED),
    );

    key_event_state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_scroll_at_large_valuator_positions() {
        let mut pointer = PointerDeviceState {
            horizontal: ScrollAxisState::default(),
            vertical: scroll_data_to_axis_state(
                &xinput::DeviceClassDataScroll {
                    number: 3,
                    scroll_type: xinput::ScrollType::VERTICAL,
                    flags: xinput::ScrollFlags::default(),
                    increment: xinput::Fp3232 {
                        integral: 1,
                        frac: 0,
                    },
                },
                None,
            ),
        };
        let mut motion = |step: u32| {
            let mut event = xinput::MotionEvent::default();
            event.valuator_mask = vec![1 << 3];
            event.axisvalues = vec![xinput::Fp3232 {
                integral: (1 << 21) + (step / 8) as i32,
                frac: (step % 8) << 29,
            }];
            get_scroll_delta_and_update_state(&mut pointer, &event).map(|delta| delta.y)
        };
        assert_eq!(motion(0), None);
        for step in 1..=8 {
            assert_eq!(motion(step), Some(-SCROLL_LINES / 8.0));
        }
        assert_eq!(motion(7), Some(SCROLL_LINES / 8.0));
    }

    #[test]
    fn xi2_positions_are_fp16_16() {
        assert_eq!(
            xi2_position((60 << 16) | 0x8000, 7 << 16, 1.0),
            point(px(60.5), px(7.))
        );
        assert_eq!(
            xi2_position(120 << 16, -(4 << 16), 2.0),
            point(px(60.), px(-2.))
        );
    }

    #[test]
    fn xdnd_enter_prefers_uri_list_for_inline_and_property_offers() {
        let source = 100;
        let destination = 200;
        let enter: xproto::Atom = 300;
        let plain: xproto::Atom = 10;
        let plain_utf8: xproto::Atom = 11;
        let uri_list: xproto::Atom = 12;
        let extra: xproto::Atom = 13;
        let supported_text = [plain_utf8, plain];

        let inline = ClientMessageEvent::new(
            32,
            destination,
            enter,
            [source, 5 << 24, plain, plain_utf8, uri_list],
        );
        let property =
            ClientMessageEvent::new(32, destination, enter, [source, (5 << 24) | 1, 0, 0, 0]);

        let reply = xproto::GetPropertyReply {
            format: 32,
            type_: AtomEnum::ATOM.into(),
            value_len: 4,
            value: [plain, plain_utf8, uri_list, extra]
                .into_iter()
                .flat_map(u32::to_ne_bytes)
                .collect(),
            ..Default::default()
        };

        let inline_target = xdnd_enter_atom(inline.data, uri_list, &supported_text, |_| {
            panic!("inline XdndEnter should not read XdndTypeList");
        });
        let property_target = xdnd_enter_atom(property.data, uri_list, &supported_text, |window| {
            assert_eq!(window, source);
            Some(reply)
        });
        assert_eq!([inline_target, property_target], [uri_list, uri_list]);
    }

    #[test]
    fn xdnd_enter_falls_back_to_first_supported_text_or_none() {
        let plain = 10;
        let plain_utf8 = 11;
        let uri_list = 12;
        let unsupported = 20;
        let supported_text = [plain_utf8, plain];
        for ([first, second, third], expected) in [
            ([unsupported, plain, plain_utf8], plain),
            ([unsupported, 0, 0], x11rb::NONE),
        ] {
            let data = ClientMessageData::from([100, 5 << 24, first, second, third]);
            assert_eq!(
                xdnd_enter_atom(data, uri_list, &supported_text, |_| None),
                expected
            );
        }
    }

    fn test_keymap(layouts: &str) -> xkbc::Keymap {
        test_keymap_with_variant(layouts, "")
    }

    fn test_keymap_with_variant(layouts: &str, variant: &str) -> xkbc::Keymap {
        // These fixtures compile layout names from local files, unlike server keymaps.
        let context = xkbc::Context::new(xkbc::CONTEXT_NO_FLAGS);
        assert!(!context.get_raw_ptr().is_null());
        xkbc::Keymap::new_from_names(
            &context,
            "",
            "pc105",
            layouts,
            variant,
            None,
            xkbc::COMPILE_NO_FLAGS,
        )
        .expect("test keymap should compile")
    }

    // Returns a state where the second layout is active via a temporary
    // mechanism (holding a key down or one-shot), not a permanent toggle.
    fn state_with_non_locked_layout(keymap: &xkbc::Keymap) -> xkbc::State {
        let mut depressed_layout_state = xkbc::State::new(keymap);
        depressed_layout_state.update_mask(0, 0, 0, 1, 0, 0);
        if depressed_layout_state.serialize_layout(STATE_LAYOUT_EFFECTIVE) == 1 {
            return depressed_layout_state;
        }

        let mut latched_layout_state = xkbc::State::new(keymap);
        latched_layout_state.update_mask(0, 0, 0, 0, 1, 0);
        if latched_layout_state.serialize_layout(STATE_LAYOUT_EFFECTIVE) == 1 {
            return latched_layout_state;
        }

        panic!("test keymap should support a non-locked secondary layout");
    }

    #[test]
    fn key_event_state_uses_event_modifiers_without_mutating_server_state() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "9" key on a US keyboard.
        let keycode = keymap
            .key_by_name("AE09")
            .expect("test key should exist in the keymap");

        // Simulate pressing Shift+9 (which should produce "(").
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);
        let keystroke = keystroke_from_xkb(
            &key_event_state,
            modifiers_from_state(xproto::KeyButMask::SHIFT),
            keycode,
        );

        // Assert Shift+9 produces "(" on US layout.
        assert_eq!(keystroke.key, "(");
        assert_eq!(keystroke.key_char.as_deref(), Some("("));
        // Assert the long-lived server state was not mutated by the key event.
        assert_eq!(server_state.key_get_utf8(keycode), "9");
    }

    #[test]
    fn key_event_state_ignores_pointer_button_bits() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "9" key on a US keyboard.
        let keycode = keymap
            .key_by_name("AE09")
            .expect("test key should exist in the keymap");

        // Simulate Shift held down.
        let shifted_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);
        // Simulate Shift held down while also clicking the left mouse button.
        let shifted_with_button_state = xkb_state_for_key_event(
            &server_state,
            xproto::KeyButMask::SHIFT | xproto::KeyButMask::BUTTON1,
        );

        // Assert the mouse button has no effect on modifier state.
        assert_eq!(
            shifted_with_button_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE),
            shifted_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE)
        );
        // Assert both cases produce the same character.
        assert_eq!(
            shifted_with_button_state.key_get_utf8(keycode),
            shifted_state.key_get_utf8(keycode)
        );
    }

    #[test]
    fn keypad_keys_carry_keypad_identity_without_changing_key() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        let keypad_one = keymap
            .key_by_name("KP1")
            .expect("test key should exist in the keymap");
        let main_one = keymap
            .key_by_name("AE01")
            .expect("test key should exist in the keymap");
        let keypad_enter = keymap
            .key_by_name("KPEN")
            .expect("test key should exist in the keymap");
        let num_lock = xproto::KeyButMask::MOD2;
        let num_lock_state = xkb_state_for_key_event(&server_state, num_lock);
        let num_lock_modifiers = modifiers_from_state(num_lock);
        let no_lock_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());
        let no_lock_modifiers = modifiers_from_state(xproto::KeyButMask::default());

        // NumLock on: KP_1 keeps key "1" and key_char "1", flagged as keypad.
        let keystroke = keystroke_from_xkb(&num_lock_state, num_lock_modifiers, keypad_one);
        assert_eq!(keystroke.key, "1");
        assert_eq!(keystroke.key_char.as_deref(), Some("1"));
        assert!(keystroke.is_keypad);
        // The main-row 1 is never keypad, with or without NumLock.
        for (state, modifiers) in [
            (&num_lock_state, num_lock_modifiers),
            (&no_lock_state, no_lock_modifiers),
        ] {
            let keystroke = keystroke_from_xkb(state, modifiers, main_one);
            assert_eq!(keystroke.key, "1");
            assert_eq!(keystroke.key_char.as_deref(), Some("1"));
            assert!(!keystroke.is_keypad);
        }
        // NumLock off: the same key is KP_End, still keypad.
        let keystroke = keystroke_from_xkb(&no_lock_state, no_lock_modifiers, keypad_one);
        assert_eq!(keystroke.key, "end");
        assert_eq!(keystroke.key_char, None);
        assert!(keystroke.is_keypad);
        // KP_Enter keeps the key name of Return.
        let keystroke = keystroke_from_xkb(&no_lock_state, no_lock_modifiers, keypad_enter);
        assert_eq!(keystroke.key, "enter");
        assert!(keystroke.is_keypad);
    }

    #[test]
    fn key_event_state_preserves_non_locked_layout_components() {
        // US + Russian dual-layout keyboard.
        let keymap = test_keymap("us,ru");
        // Simulate the Russian layout being active via a temporary layout
        // switch (holding a key), not a permanent toggle.
        let server_state = state_with_non_locked_layout(&keymap);
        // The "Q" key position, which produces a Cyrillic character in Russian layout.
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        let expected_text = server_state.key_get_utf8(keycode);
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert the temporary layout switch is preserved.
        assert_eq!(
            key_event_state.serialize_layout(STATE_LAYOUT_EFFECTIVE),
            server_state.serialize_layout(STATE_LAYOUT_EFFECTIVE)
        );
        // Assert the key produces the same character as expected from the
        // Russian layout.
        assert_eq!(key_event_state.key_get_utf8(keycode), expected_text);
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn capslock_toggle_produces_uppercase() {
        let keymap = test_keymap("us");
        let mut server_state = xkbc::State::new(&keymap);
        // The "A" key position on a US keyboard.
        let keycode = keymap
            .key_by_name("AC01")
            .expect("'a' key should exist in the keymap");

        // Simulate the user having toggled CapsLock on (it's now permanently
        // active until pressed again).
        let lock_mod = u16::from(xproto::KeyButMask::LOCK) as xkbc::ModMask;
        server_state.update_mask(0, 0, lock_mod, 0, 0, 0);

        // Simulate pressing the "a" key while CapsLock is on.
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::LOCK);

        // Assert CapsLock is treated as a toggle (locked), not as a held key
        // (depressed). This distinction matters because XKB only applies
        // capitalization when CapsLock is in the "locked" state.
        assert_eq!(
            key_event_state.serialize_mods(xkbc::STATE_MODS_LOCKED) & lock_mod,
            lock_mod,
        );
        // Assert typing "a" with CapsLock on produces "A".
        assert_eq!(key_event_state.key_get_utf8(keycode), "A");
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn neo2_level3_via_capslock_produces_ellipsis() {
        // Neo 2 is a German keyboard layout that repurposes CapsLock as a
        // "level 3" modifier key for accessing additional characters.
        let keymap = test_keymap_with_variant("de", "neo");
        let server_state = xkbc::State::new(&keymap);
        // The key in the "Q" position, which produces "x" on Neo 2 base layer.
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        // Simulate holding CapsLock, which in Neo 2 activates the "level 3"
        // layer (mapped to the Mod5 modifier internally).
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::MOD5);

        // Assert holding CapsLock + pressing the "x" key produces "..."
        // (ellipsis), which is the level 3 character on that key in Neo 2.
        assert_eq!(key_event_state.key_get_utf8(keycode), "\u{2026}");
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn neo2_latched_mod5_preserved() {
        // Neo 2 also supports "latching" the level 3 modifier (via Caps+Tab),
        // which activates it for only the next keypress and then deactivates.
        let keymap = test_keymap_with_variant("de", "neo");
        let mut server_state = xkbc::State::new(&keymap);
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        // Simulate the level 3 modifier being latched (one-shot active).
        let mod5 = u16::from(xproto::KeyButMask::MOD5) as xkbc::ModMask;
        server_state.update_mask(0, mod5, 0, 0, 0, 0);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::MOD5);

        // Assert the modifier stays classified as "latched" (one-shot) rather
        // than being reclassified as "depressed" (held down). This matters
        // because latched modifiers auto-deactivate after one keypress.
        assert_eq!(
            key_event_state.serialize_mods(xkbc::STATE_MODS_LATCHED) & mod5,
            mod5,
        );
        // Assert the latched level 3 still produces the ellipsis character.
        assert_eq!(key_event_state.key_get_utf8(keycode), "\u{2026}");
    }

    // https://github.com/zed-industries/zed/pull/31193
    #[test]
    fn german_layout_correct_key_resolution() {
        // Standard German keyboard layout.
        let keymap = test_keymap("de");
        let server_state = xkbc::State::new(&keymap);
        // The "7" key on the number row.
        let keycode = keymap
            .key_by_name("AE07")
            .expect("'7' key should exist in the keymap");

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert pressing the "7" key on a German layout produces "7".
        assert_eq!(key_event_state.key_get_utf8(keycode), "7");
    }

    // https://github.com/zed-industries/zed/issues/26468
    // https://github.com/zed-industries/zed/issues/16667
    #[test]
    fn space_works_with_cyrillic_layout_active() {
        // US + Russian dual-layout keyboard.
        let keymap = test_keymap("us,ru");
        let mut server_state = xkbc::State::new(&keymap);
        let space = keymap
            .key_by_name("SPCE")
            .expect("space key should exist in the keymap");

        // Simulate the user having switched to the Russian layout
        // (e.g. via a keyboard shortcut like Super+Space).
        server_state.update_mask(0, 0, 0, 0, 0, 1);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert the Russian layout is still active after constructing the
        // key event state (not accidentally reset to US).
        assert_eq!(key_event_state.serialize_layout(STATE_LAYOUT_EFFECTIVE), 1);
        // Assert pressing space while on the Russian layout still types a space.
        assert_eq!(key_event_state.key_get_utf8(space), " ");
    }

    // https://github.com/zed-industries/zed/issues/40678
    #[test]
    fn macro_shift_bracket_produces_brace() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "]" key on a US keyboard.
        let bracket = keymap
            .key_by_name("AD12")
            .expect("']' key should exist in the keymap");

        // Simulate a keyboard macro (e.g. from a ZMK/QMK firmware keyboard)
        // that sends Shift + "]" very rapidly. The modifier state notification
        // for Shift hasn't reached us yet, so the server state has no
        // modifiers. But the key event itself carries the correct Shift state.
        assert_eq!(server_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE), 0);
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);

        // Assert Shift+"]" produces "}" even when the Shift notification
        // arrived late.
        assert_eq!(key_event_state.key_get_utf8(bracket), "}");
    }

    // https://github.com/zed-industries/zed/issues/49329
    #[test]
    fn sequential_key_events_do_not_corrupt_state() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);

        // Simulate typing "a s d" with spaces in between, all without any
        // modifier keys held.
        let keys: &[(&str, &str)] = &[
            ("AC01", "a"),
            ("SPCE", " "),
            ("AC02", "s"),
            ("SPCE", " "),
            ("AC03", "d"),
        ];

        for &(key_name, expected_utf8) in keys {
            let keycode = keymap
                .key_by_name(key_name)
                .expect("test key should exist in the keymap");

            let key_event_state =
                xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

            // Assert each key in the sequence produces the expected character
            // (no dropped or garbled input from state corruption).
            assert_eq!(
                key_event_state.key_get_utf8(keycode),
                expected_utf8,
                "key {key_name} should produce {expected_utf8:?}",
            );
        }

        // Assert the server state is completely untouched after processing
        // all key events.
        assert_eq!(server_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE), 0);
        assert_eq!(server_state.serialize_layout(STATE_LAYOUT_EFFECTIVE), 0);
    }

    // https://github.com/zed-industries/zed/issues/26468
    #[test]
    fn space_works_with_czech_layout_active() {
        // US + Czech dual-layout keyboard.
        let keymap = test_keymap("us,cz");
        let mut server_state = xkbc::State::new(&keymap);
        let space = keymap
            .key_by_name("SPCE")
            .expect("space key should exist in the keymap");

        // Simulate the user having switched to the Czech layout.
        server_state.update_mask(0, 0, 0, 0, 0, 1);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert pressing space while on the Czech layout still types a space.
        assert_eq!(key_event_state.key_get_utf8(space), " ");
    }

    #[test]
    fn refresh_timer_parks_after_a_tick_that_owes_nothing() {
        let mut demand = RefreshDemand::default();
        let first = demand.start();
        assert!(demand.begin_tick(first));
        // The first paint presents, so one more tick follows it.
        assert!(demand.end_tick(first, true, false));
        assert!(demand.begin_tick(first));
        assert!(!demand.end_tick(first, false, false));
        assert_eq!(demand.timer, None);
        assert!(!demand.requested);
    }

    #[test]
    fn demand_wakes_a_parked_timer_once() {
        let mut demand = RefreshDemand::default();
        let first = demand.start();
        assert!(demand.begin_tick(first));
        assert!(!demand.end_tick(first, false, false));
        let woken = demand.request();
        assert!(woken.is_some_and(|woken| woken != first));
        // Further demand before the tick rides the timer already armed.
        assert_eq!(demand.request(), None);
        assert_eq!(demand.timer, woken);
    }

    #[test]
    fn demand_during_a_tick_keeps_the_timer_running() {
        let mut demand = RefreshDemand::default();
        let timer = demand.start();
        assert!(demand.begin_tick(timer));
        assert_eq!(demand.request(), None);
        assert!(demand.end_tick(timer, false, false));
        // Demand before a tick is served by that tick, which then parks.
        assert_eq!(demand.request(), None);
        assert!(demand.begin_tick(timer));
        assert!(!demand.end_tick(timer, false, false));
        assert_eq!(demand.timer, None);
    }

    #[test]
    fn a_superseded_refresh_timer_drops_itself() {
        let mut demand = RefreshDemand::default();
        let old = demand.start();
        // Hidden then shown again: the new timer replaces the old one.
        demand.park();
        let new = demand.start();
        assert_ne!(old, new);
        assert!(!demand.begin_tick(old));
        assert!(!demand.end_tick(old, true, false));
        assert_eq!(demand.timer, Some(new));
        assert!(demand.begin_tick(new));
        assert!(demand.end_tick(new, true, false));
    }

    #[test]
    fn hiding_parks_and_clears_pending_demand() {
        let mut demand = RefreshDemand::default();
        let timer = demand.start();
        assert_eq!(demand.request(), None);
        demand.park();
        assert_eq!(demand.timer, None);
        assert!(!demand.requested);
        assert!(!demand.begin_tick(timer));
    }

    #[test]
    fn refresh_demand_recovery_request_wakes_a_parked_timer() {
        let mut demand = RefreshDemand::default();
        let first = demand.start();
        assert!(demand.begin_tick(first));
        assert!(!demand.end_tick(first, false, false));
        assert_eq!(demand.timer, None);
        // Recovery triggered during an Expose draw wakes the parked timer once.
        let recovery = demand.request().expect("recovery must arm a fresh timer");
        assert_ne!(recovery, first);
        assert!(demand.begin_tick(recovery));
        // The recovery tick presents a frame, so one follow-up tick settles and parks.
        assert!(demand.end_tick(recovery, true, false));
        assert!(demand.begin_tick(recovery));
        assert!(!demand.end_tick(recovery, false, false));
        assert_eq!(demand.timer, None);
    }

    #[test]
    fn finish_refresh_tick_clears_only_the_parked_live_timer_token() {
        let event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let token_a = handle
            .insert_source(calloop::timer::Timer::immediate(), |_, _, _| {
                calloop::timer::TimeoutAction::Drop
            })
            .unwrap();
        let token_b = handle
            .insert_source(calloop::timer::Timer::immediate(), |_, _, _| {
                calloop::timer::TimeoutAction::Drop
            })
            .unwrap();
        let refresh_rate = Duration::from_millis(16);

        let mut demand = RefreshDemand::default();
        let first = demand.start();
        let mut state = Some(RefreshState::PeriodicRefresh {
            refresh_rate,
            event_loop_token: Some(token_a),
        });
        assert!(demand.begin_tick(first));
        assert!(finish_refresh_tick(
            &mut demand,
            &mut state,
            first,
            true,
            false
        ));
        assert!(matches!(
            state,
            Some(RefreshState::PeriodicRefresh {
                event_loop_token: Some(_),
                ..
            })
        ));

        // Superseded timer finishes without touching the newer timer's token.
        demand.park();
        let second = demand.start();
        state = Some(RefreshState::PeriodicRefresh {
            refresh_rate,
            event_loop_token: Some(token_b),
        });
        assert!(!finish_refresh_tick(
            &mut demand,
            &mut state,
            first,
            false,
            false
        ));
        assert!(matches!(
            state,
            Some(RefreshState::PeriodicRefresh {
                event_loop_token: Some(_),
                ..
            })
        ));

        // Live idle tick parks and clears the stored token so drop will not remove it twice.
        assert!(demand.begin_tick(second));
        assert!(!finish_refresh_tick(
            &mut demand,
            &mut state,
            second,
            false,
            false
        ));
        assert!(matches!(
            state,
            Some(RefreshState::PeriodicRefresh {
                event_loop_token: None,
                ..
            })
        ));
    }

    #[test]
    fn refresh_timeout_action_drops_when_parked_and_advances_when_live() {
        let rate = Duration::from_millis(16);
        let origin = Instant::now();
        assert!(matches!(
            refresh_timeout_action(
                false,
                None,
                origin,
                origin + Duration::from_millis(20),
                rate
            ),
            calloop::timer::TimeoutAction::Drop
        ));
        let action =
            refresh_timeout_action(true, None, origin, origin + Duration::from_millis(20), rate);
        assert!(matches!(
            action,
            calloop::timer::TimeoutAction::ToInstant(next) if next == origin + Duration::from_millis(32)
        ));
    }
}

fn refresh_frame_options(
    instant: Instant,
    retry_at: Option<Instant>,
    now: Instant,
) -> RequestFrameOptions {
    RequestFrameOptions {
        bypass_inactive_throttling: false,
        require_presentation: retry_at.is_some_and(|deadline| deadline <= now),
        force_render: false,
        signal_at: PlatformFrameSignal::capture(|| instant),
        signal_source: FrameRequestSource::LocalSchedule,
    }
}

fn finish_refresh_tick(
    refresh_demand: &mut RefreshDemand,
    refresh_state: &mut Option<RefreshState>,
    timer: u64,
    frame_owed: bool,
    retry_pending: bool,
) -> bool {
    let live = refresh_demand.timer == Some(timer);
    let again = refresh_demand.end_tick(timer, frame_owed, retry_pending);
    if live
        && !again
        && let Some(RefreshState::PeriodicRefresh {
            event_loop_token, ..
        }) = refresh_state
    {
        // The source drops itself, so nothing removes its token.
        *event_loop_token = None;
    }
    again
}

#[cfg(test)]
mod present_retry_tests {
    use super::super::window::{FrameWake, PresentState, run_draw_pass, run_expose};
    use super::*;
    use gpui::{
        AppContext, Context, FrameFeedbackEvent, Hitbox, HitboxBehavior, IntoElement, Render,
        Styled, TestAppContext, Window, canvas, point, size,
    };
    use std::cell::Cell;

    const RATE: Duration = Duration::from_micros(16_667);

    #[derive(Default)]
    struct RefreshHarness {
        demand: RefCell<RefreshDemand>,
        present: RefCell<PresentState>,
        attempts: Cell<usize>,
    }

    impl RefreshHarness {
        fn submit(&self, now: Instant, presented: bool) {
            self.submit_draw(0, now, presented);
        }

        fn submit_draw(&self, draw_id: u64, now: Instant, presented: bool) {
            run_draw_pass(
                &self.present,
                |state| {
                    if !state.can_present(draw_id, || now) {
                        return state.retry_at().map(FrameWake::Retry);
                    }
                    self.attempts.set(self.attempts.get() + 1);
                    state.finish(presented, false, || now)
                },
                |wake| {
                    assert!(self.present.try_borrow().is_ok());
                    let FrameWake::Retry(deadline) = wake else {
                        unreachable!()
                    };
                    assert_eq!(self.present.borrow().retry_at(), Some(deadline));
                    self.demand.borrow_mut().request_retry();
                },
            );
        }

        fn tick(
            &self,
            timer: u64,
            now: Instant,
            request_frame: impl FnOnce(RequestFrameOptions),
        ) -> Option<Instant> {
            assert!(self.demand.borrow_mut().begin_tick(timer));
            self.present.borrow_mut().take_presented();
            let retry_at = self.present.borrow().retry_at();
            request_frame(refresh_frame_options(now, retry_at, now));
            let mut demand = self.demand.borrow_mut();
            let mut present = self.present.borrow_mut();
            let frame_owed = present.take_presented();
            let retry_at = present.retry_at();
            let again = finish_refresh_tick(
                &mut demand,
                &mut None,
                timer,
                frame_owed,
                retry_at.is_some(),
            );
            match refresh_timeout_action(
                again,
                retry_at.filter(|_| demand.retry_only),
                now,
                now + Duration::from_nanos(1),
                RATE,
            ) {
                calloop::timer::TimeoutAction::ToInstant(next) => Some(next),
                calloop::timer::TimeoutAction::Drop => None,
                _ => unreachable!(),
            }
        }
    }

    struct Surface {
        left: Pixels,
        painted: Rc<RefCell<Option<(u64, Hitbox)>>>,
    }

    impl Render for Surface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let left = self.left;
            let painted = self.painted.clone();
            canvas(
                move |_, window, _| {
                    window.insert_hitbox(
                        Bounds::new(point(left, Pixels::ZERO), size(px(40.), px(40.))),
                        HitboxBehavior::Normal,
                    )
                },
                move |_, hitbox, window, _| {
                    painted.replace(Some((window.current_draw_id().unwrap(), hitbox)));
                },
            )
            .size_full()
        }
    }

    #[gpui::test]
    fn parked_expose_timeout_retries_same_draw_with_frozen_hitboxes(cx: &mut TestAppContext) {
        let now = Instant::now();
        let refresh = RefreshHarness::default();
        let timer = refresh.demand.borrow_mut().start();
        assert_eq!(refresh.tick(timer, now, |_| {}), None);
        let painted = Rc::new(RefCell::new(None));
        let handle = cx.add_window(|_, _| Surface {
            left: px(0.),
            painted: painted.clone(),
        });
        let native = cx
            .platform()
            .window(handle.into())
            .expect("open simulated window");
        native.enable_frame_feedback();
        let submitted = Rc::new(Cell::new(None));
        let _subscription = handle
            .update(cx, |_, window, cx| {
                let submitted = submitted.clone();
                window
                    .observe_frame_feedback(cx, move |event, _, _| {
                        if let FrameFeedbackEvent::Submitted { draw_id, .. } = event {
                            submitted.set(Some(draw_id));
                        }
                    })
                    .unwrap()
            })
            .unwrap();
        let expose = || {
            native.simulate_frame_request(RequestFrameOptions {
                require_presentation: true,
                ..Default::default()
            });
        };
        expose();
        let (original_draw, original_hit) = painted.borrow().clone().unwrap();
        assert_eq!(submitted.get(), Some(original_draw));
        handle
            .update(cx, |view, _, _| {
                view.left = px(100.);
            })
            .unwrap();
        cx.update_window(handle.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx);
        })
        .unwrap();
        let (pending_draw, pending_hit) = painted.borrow().clone().unwrap();
        assert_ne!(pending_draw, original_draw);

        native.skip_next_present();
        run_expose(
            &refresh.present,
            PresentState::request_fresh_present,
            || {
                expose();
                refresh.submit(now, false);
            },
        );
        assert_eq!(submitted.get(), Some(original_draw));
        let check_hits = |cx: &mut TestAppContext, old, new| {
            handle
                .update(cx, |_, window, _| {
                    assert_eq!(
                        original_hit.is_hovered_at(point(px(10.), px(10.)), window),
                        old
                    );
                    assert_eq!(
                        pending_hit.is_hovered_at(point(px(110.), px(10.)), window),
                        new
                    );
                })
                .unwrap();
        };
        check_hits(cx, true, false);

        let timer = refresh
            .demand
            .borrow()
            .timer
            .expect("Expose timeout must arm a parked refresh timer");
        let deadline = refresh
            .present
            .borrow()
            .retry_at()
            .expect("paced Expose retry");
        assert_eq!(deadline, now + RATE);
        refresh.submit(now + RATE / 2, false);
        assert_eq!(refresh.attempts.get(), 1);
        let next = refresh
            .tick(timer, deadline, |options| {
                native.simulate_frame_request(options);
                refresh.submit(deadline, submitted.get() == Some(pending_draw));
            })
            .unwrap();
        assert_eq!(submitted.get(), Some(pending_draw));
        check_hits(cx, false, true);
        assert_eq!(refresh.tick(timer, next, |_| {}), None);
    }

    #[gpui::test]
    fn ordinary_redraw_in_parked_cooldown_retries_latest_draw(cx: &mut TestAppContext) {
        let refresh = RefreshHarness::default();
        let painted = Rc::new(RefCell::new(None));
        let handle = cx.add_window(|_, _| Surface {
            left: px(0.),
            painted: painted.clone(),
        });
        let native = cx
            .platform()
            .window(handle.into())
            .expect("open simulated window");
        native.enable_frame_feedback();
        let submitted = Rc::new(Cell::new(None));
        let _subscription = handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                let submitted = submitted.clone();
                window
                    .observe_frame_feedback(cx, move |event, _, _| {
                        if let FrameFeedbackEvent::Submitted { draw_id, .. } = event {
                            submitted.set(Some(draw_id));
                        }
                    })
                    .unwrap()
            })
            .unwrap();
        cx.run_until_parked();
        handle
            .update(cx, |_, window, _| assert!(window.is_window_active()))
            .unwrap();
        native.simulate_frame_request(RequestFrameOptions {
            require_presentation: true,
            ..Default::default()
        });
        let (original_draw, original_hit) = painted.borrow().clone().unwrap();
        assert_eq!(submitted.get(), Some(original_draw));

        let timer = refresh.demand.borrow_mut().start();
        let mut now = Instant::now();
        for _ in 0..6 {
            now = refresh
                .tick(timer, now, |_| {
                    refresh.submit_draw(original_draw, now, false)
                })
                .unwrap();
        }
        assert_eq!(
            refresh.tick(timer, now, |_| refresh.submit_draw(
                original_draw,
                now,
                false
            )),
            None
        );
        assert_eq!(refresh.attempts.get(), 7);
        assert!(refresh.demand.borrow().timer.is_none());
        assert!(refresh.present.borrow().retry_at().is_none());

        handle
            .update(cx, |view, _, cx| {
                view.left = px(100.);
                cx.notify();
            })
            .unwrap();
        let requested_at = now + RATE * 6;
        let deadline = now + RATE * 32;
        let timer = refresh.demand.borrow_mut().request().unwrap();
        native.skip_next_present();
        assert_eq!(
            refresh.tick(timer, requested_at, |options| {
                assert!(!options.require_presentation);
                native.simulate_frame_request(options);
                let draw_id = painted.borrow().as_ref().unwrap().0;
                assert_ne!(draw_id, original_draw);
                refresh.submit_draw(draw_id, requested_at, true);
            }),
            Some(deadline),
            "an ordinary redraw in the parked cooldown must arm one retry"
        );
        assert_eq!(refresh.attempts.get(), 7);
        let (pending_draw, pending_hit) = painted.borrow().clone().unwrap();
        let check_hits = |cx: &mut TestAppContext, old, new| {
            handle
                .update(cx, |_, window, _| {
                    assert_eq!(
                        original_hit.is_hovered_at(point(px(10.), px(10.)), window),
                        old
                    );
                    assert_eq!(
                        pending_hit.is_hovered_at(point(px(110.), px(10.)), window),
                        new
                    );
                })
                .unwrap();
        };
        assert_eq!(submitted.get(), Some(original_draw));
        check_hits(cx, true, false);

        let next = refresh
            .tick(timer, deadline, |options| {
                assert!(options.require_presentation);
                native.simulate_frame_request(options);
                refresh.submit_draw(
                    pending_draw,
                    deadline,
                    submitted.get() == Some(pending_draw),
                );
            })
            .unwrap();
        assert_eq!(submitted.get(), Some(pending_draw));
        assert_eq!(painted.borrow().as_ref().unwrap().0, pending_draw);
        assert_eq!(refresh.attempts.get(), 8);
        assert!(refresh.present.borrow().retry_at().is_none());
        check_hits(cx, false, true);
        assert_eq!(refresh.tick(timer, next, |_| {}), None);
        assert!(refresh.demand.borrow().timer.is_none());
    }

    #[test]
    fn repeated_timeouts_back_off_park_and_reset_on_success() {
        let refresh = RefreshHarness::default();
        let timer = refresh.demand.borrow_mut().start();
        let mut now = Instant::now();
        for (attempt, factor) in [1, 1, 2, 4, 8, 16].into_iter().enumerate() {
            let next = refresh.tick(timer, now, |_| refresh.submit(now, false));
            assert_eq!(next, Some(now + RATE * factor));
            if factor > 1 {
                refresh.submit(now + RATE / 2, false);
            }
            assert_eq!(refresh.attempts.get(), attempt + 1);
            now = next.unwrap();
        }
        assert_eq!(
            refresh.tick(timer, now, |_| refresh.submit(now, false)),
            None
        );
        assert_eq!(refresh.attempts.get(), 7);
        assert!(refresh.demand.borrow().timer.is_none());
        assert!(refresh.present.borrow().retry_at().is_none());
        refresh.submit(now + RATE, false);
        assert_eq!(refresh.attempts.get(), 7);

        // Expose during the parked cooldown can still arm exactly one attempt.
        let exposed_at = now + RATE;
        run_expose(
            &refresh.present,
            PresentState::request_fresh_present,
            || {
                refresh.submit(exposed_at, false);
            },
        );
        let timer = refresh.demand.borrow().timer.unwrap();
        let deadline = refresh.present.borrow().retry_at().unwrap();
        assert_eq!(deadline, now + RATE * 32);
        assert_eq!(
            refresh.tick(timer, deadline, |_| refresh.submit(deadline, false)),
            None
        );
        assert_eq!(refresh.attempts.get(), 8);

        now = deadline + RATE * 32;
        let timer = refresh.demand.borrow_mut().request().unwrap();
        let next = refresh
            .tick(timer, now, |_| refresh.submit(now, true))
            .unwrap();
        assert_eq!(refresh.present.borrow().retry_at(), None);
        assert_eq!(refresh.attempts.get(), 9);
        assert_eq!(
            refresh.tick(timer, next, |_| refresh.submit(next, false)),
            Some(next + RATE),
        );
        assert!(refresh.demand.borrow().retry_only);
    }

    #[test]
    fn renderer_rebuild_releases_the_parked_cooldown() {
        let now = Instant::now();
        let mut state = PresentState::default();
        for _ in 0..7 {
            state.finish(false, false, || now);
        }
        assert!(!state.can_present(0, || now));
        assert!(matches!(
            state.finish(false, true, || now),
            Some(FrameWake::Rebuild)
        ));
        assert!(state.can_present(1, || now));
        assert!(state.finish(false, false, || now).is_none());
    }
}

fn refresh_timeout_action(
    again: bool,
    retry_at: Option<Instant>,
    mut instant: Instant,
    now: Instant,
    refresh_rate: Duration,
) -> calloop::timer::TimeoutAction {
    if !again {
        return calloop::timer::TimeoutAction::Drop;
    }
    if let Some(deadline) = retry_at {
        return calloop::timer::TimeoutAction::ToInstant(deadline.max(now));
    }
    while instant < now {
        instant += refresh_rate;
    }
    calloop::timer::TimeoutAction::ToInstant(instant)
}
