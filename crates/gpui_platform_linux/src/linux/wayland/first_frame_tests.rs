//! Drives a window opened by `WaylandWindow::new` over a socket whose other end the test reads.
//! No GPU is involved: the renderer is only created by `finish_opening`.

use super::*;
use gpui::{TestAppContext, TitlebarOptions};
use std::{io::Read as _, mem::ManuallyDrop, os::unix::net::UnixStream};
use wayland_client::{
    Connection, EventQueue,
    protocol::{wl_compositor, wl_registry, wl_shm},
};
use wayland_protocols::xdg::{
    activation::v1::client::xdg_activation_v1, decoration::zv1::client::zxdg_decoration_manager_v1,
    shell::client::xdg_wm_base,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1;

const SURFACE_ATTACH: u16 = 1;
const SURFACE_COMMIT: u16 = 6;
const REQUESTED: (f32, f32) = (900.0, 600.0);

struct Opened {
    // Dropping it needs the client, which these tests don't have.
    window: ManuallyDrop<WaylandWindow>,
    connection: Connection,
    server: UnixStream,
    _queue: EventQueue<WaylandClientStatePtr>,
    _pings: calloop::ping::PingSource,
    /// The size of the window at each frame request.
    frames: Rc<RefCell<Vec<Size<Pixels>>>>,
    /// Every request sent for the window's surface, by opcode.
    surface_requests: Vec<u16>,
}

fn params(kind: WindowKind, decorations: WindowDecorations) -> WindowParams {
    let bounds = Bounds {
        origin: Point::default(),
        size: size(px(REQUESTED.0), px(REQUESTED.1)),
    };
    WindowParams {
        bounds,
        titlebar: Some(TitlebarOptions {
            title: Some("first frame".into()),
            ..Default::default()
        }),
        kind,
        is_movable: true,
        app_owns_titlebar_drag: false,
        is_resizable: true,
        is_minimizable: true,
        focus: true,
        show: true,
        icon: None,
        display_id: None,
        app_id: Some("first.frame".into()),
        window_min_size: None,
        window_background: WindowBackgroundAppearance::Opaque,
        window_decorations: decorations,
        window_bounds: WindowBounds::Windowed(bounds),
    }
}

fn open(cx: &mut TestAppContext, params: WindowParams, decoration_protocol: bool) -> Opened {
    let (socket, server) = UnixStream::pair().unwrap();
    server.set_nonblocking(true).unwrap();
    let connection = Connection::from_socket(socket).unwrap();
    let queue = connection.new_event_queue::<WaylandClientStatePtr>();
    let qh = queue.handle();
    let backend = connection.backend().downgrade();
    // A bind needs no answer, so any registry of this connection makes real proxies.
    let registry = wl_registry_for(&connection);
    let (frame_ping, pings) = calloop::ping::make_ping().unwrap();
    let globals = Globals {
        activation: None,
        compositor: registry.bind::<wl_compositor::WlCompositor, _, _>(1, 5, &qh, ()),
        cursor_shape_manager: None,
        data_device_manager: None,
        primary_selection_manager: None,
        wm_base: registry.bind::<xdg_wm_base::XdgWmBase, _, _>(2, 5, &qh, ()),
        shm: wl_shm::WlShm::inert(backend),
        viewporter: None,
        presentation: None,
        fractional_scale_manager: None,
        decoration_manager: decoration_protocol.then(|| {
            registry.bind::<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _, _>(
                3,
                1,
                &qh,
                (),
            )
        }),
        layer_shell: Some(
            registry.bind::<zwlr_layer_shell_v1::ZwlrLayerShellV1, _, _>(4, 4, &qh, ()),
        ),
        kde_blur_manager: None,
        background_effects_manager: None,
        text_input_manager: None,
        gesture_manager: None,
        dialog: None,
        system_bell: None,
        executor: cx.foreground_executor().clone(),
        frame_ping,
        qh,
    };
    let (window, _) = WaylandWindow::new(
        cx.add_window(|_, _| gpui::Empty).into(),
        globals,
        Rc::new(RefCell::new(None)),
        None,
        WaylandClientStatePtr::disconnected(),
        params,
        WindowAppearance::Light,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let frames = Rc::new(RefCell::new(Vec::new()));
    window.on_request_frame(Box::new({
        let frames = frames.clone();
        let state = Rc::downgrade(&window.0.state);
        move |_| {
            let state = state.upgrade().unwrap();
            let mut state = state.borrow_mut();
            // As a draw does, which needs the renderer these tests go without.
            state.redraw_requested = false;
            frames.borrow_mut().push(state.bounds.size);
        }
    }));
    Opened {
        window: ManuallyDrop::new(window),
        connection,
        server,
        _queue: queue,
        _pings: pings,
        frames,
        surface_requests: Vec::new(),
    }
}

/// `WaylandClientStatePtr` only accepts registries `registry_queue_init` made, which waits for a server.
fn wl_registry_for(connection: &Connection) -> wl_registry::WlRegistry {
    struct Ignore;
    wayland_client::delegate_noop!(Ignore: ignore wl_registry::WlRegistry);
    let queue = connection.new_event_queue::<Ignore>();
    connection.display().get_registry(&queue.handle(), ())
}

impl Opened {
    /// Reads what the window sent since the last call, as object ids, opcodes and arguments.
    fn read_requests(&mut self) -> Vec<(u32, u16, Vec<u8>)> {
        self.connection.flush().unwrap();
        let mut bytes = Vec::new();
        match self.server.read_to_end(&mut bytes) {
            Ok(_) => panic!("Wayland connection closed"),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
        }
        let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut requests = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let (object, header) = (word(at), word(at + 4));
            let end = at + (header >> 16) as usize;
            requests.push((object, header as u16, bytes[at + 8..end].to_vec()));
            at = end;
        }
        requests
    }

    /// Reads what the window sent since the last call and returns every request made on its surface.
    fn surface_requests(&mut self) -> &[u16] {
        let surface = self.window.0.surface().id().protocol_id();
        let requests = self.read_requests();
        self.surface_requests.extend(
            requests
                .into_iter()
                .filter(|(object, ..)| *object == surface)
                .map(|(_, opcode, _)| opcode),
        );
        &self.surface_requests
    }

    /// Asserts what reached the compositor: the one commit that asks for a configure, and no buffer.
    #[track_caller]
    fn assert_one_commit_before_any_attach(&mut self) {
        let requests = self.surface_requests();
        let commits = requests.iter().filter(|op| **op == SURFACE_COMMIT).count();
        assert_eq!(commits, 1, "pre-attach commits in {requests:?}");
        assert!(!requests.contains(&SURFACE_ATTACH), "{requests:?}");
    }

    fn configure(&self, width: i32, height: i32, states: &[xdg_toplevel::State]) {
        let states = states
            .iter()
            .flat_map(|state| (*state as u32).to_ne_bytes())
            .collect();
        self.window
            .0
            .handle_toplevel_event(xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            });
        self.window
            .0
            .handle_xdg_surface_event(xdg_surface::Event::Configure { serial: 7 });
    }

    fn acked(&self) -> Vec<u32> {
        match &self.window.0.state.borrow().surface_state {
            WaylandSurfaceState::Xdg(xdg) => xdg.acked_serials.borrow().clone(),
            _ => panic!("not a toplevel"),
        }
    }
}

const TILED: [xdg_toplevel::State; 4] = [
    xdg_toplevel::State::TiledLeft,
    xdg_toplevel::State::TiledRight,
    xdg_toplevel::State::TiledTop,
    xdg_toplevel::State::TiledBottom,
];

#[gpui::test]
fn a_toplevel_commits_once_and_requests_its_first_frame_at_the_configured_size(
    cx: &mut TestAppContext,
) {
    // A tiling compositor names the size; for a floating window it sends 0x0 and leaves it alone.
    for (width, height, states, expected) in [
        (2560, 1440, &TILED[..], (2560.0, 1440.0)),
        (0, 0, &[][..], REQUESTED),
    ] {
        let mut opened = open(
            cx,
            params(WindowKind::Normal, WindowDecorations::Server),
            true,
        );
        // Opening sends the commit that asks for a configure, before the renderer exists.
        opened.assert_one_commit_before_any_attach();
        assert!(opened.window.0.state.borrow().renderer.is_none());
        assert!(opened.window.defers_first_draw());

        // Neither redraws nor pings run a frame before the compositor has configured the window.
        opened.window.0.request_redraw();
        opened.window.schedule_frame();
        opened.window.0.scheduled_frame_fired();
        assert_eq!(opened.frames.borrow().as_slice(), []);

        opened.configure(width, height, states);
        assert!(!opened.window.defers_first_draw());
        assert_eq!(opened.acked(), [7]);
        assert_eq!(opened.frames.borrow().as_slice(), []);
        opened.window.0.scheduled_frame_fired();
        let expected = size(px(expected.0), px(expected.1));
        assert_eq!(opened.frames.borrow().as_slice(), [expected]);
        // Up to and including the frame request, only the present can add the next commit.
        opened.assert_one_commit_before_any_attach();
    }
}

#[gpui::test]
fn only_server_decorated_normal_toplevels_defer_the_first_draw(cx: &mut TestAppContext) {
    use gpui::layer_shell::LayerShellOptions;

    let (server, client) = (WindowDecorations::Server, WindowDecorations::Client);
    for (kind, decorations, protocol) in [
        (WindowKind::Normal, client, true),
        // Without the protocol the window draws its own decorations.
        (WindowKind::Normal, server, false),
        (WindowKind::PopUp, server, true),
        (WindowKind::Floating, server, true),
        (WindowKind::Dialog, server, true),
        (
            WindowKind::LayerShell(LayerShellOptions::default()),
            server,
            true,
        ),
    ] {
        let mut opened = open(cx, params(kind.clone(), decorations), protocol);
        assert!(!opened.window.defers_first_draw(), "{kind:?}");
        opened.assert_one_commit_before_any_attach();
    }
}

#[gpui::test]
fn a_switch_to_client_decorations_draws_before_the_first_configure(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        params(WindowKind::Normal, WindowDecorations::Server),
        true,
    );
    let draws = Rc::new(Cell::new(0));
    opened.window.on_first_draw_needed(Box::new({
        let draws = draws.clone();
        let window = WaylandWindow(opened.window.0.clone());
        let window = ManuallyDrop::new(window);
        move || {
            draws.set(draws.get() + 1);
            window.set_client_inset(px(10.0));
        }
    }));
    let client_side = || zxdg_toplevel_decoration_v1::Event::Configure {
        mode: WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ClientSide),
    };
    opened
        .window
        .0
        .handle_toplevel_decoration_event(client_side());
    opened
        .window
        .0
        .handle_toplevel_decoration_event(client_side());
    assert_eq!(draws.get(), 1);

    // The configured size is the window's geometry, so the inset is added around it.
    opened.configure(1000, 800, &[]);
    assert_eq!(
        opened.window.0.state.borrow().bounds.size,
        size(px(1020.0), px(820.0))
    );
}

#[gpui::test]
fn a_renderer_failure_met_early_is_reported_when_opening_finishes(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        params(WindowKind::Normal, WindowDecorations::Server),
        true,
    );
    opened.window.0.state.borrow_mut().renderer_setup =
        RendererSetup::Failed(anyhow::anyhow!("no usable GPU"));
    // A root view may ask for these while it is built.
    assert!(opened.window.gpu_specs().is_none());
    assert!(opened.window.gpu_specs().is_none());
    opened.window.sprite_atlas();
    assert_eq!(
        opened.window.finish_opening().unwrap_err().to_string(),
        "no usable GPU"
    );
}

#[gpui::test]
fn registering_window_callbacks_during_the_first_frame_does_not_panic(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        params(WindowKind::Normal, WindowDecorations::Server),
        true,
    );
    let registered = Rc::new(Cell::new(0usize));
    let window = ManuallyDrop::new(WaylandWindow(opened.window.0.clone()));
    opened.window.on_request_frame(Box::new({
        let registered = registered.clone();
        move |_| {
            window.on_should_close(Box::new(|| true));
            window.on_frame_presented(Box::new(|| {}));
            window.on_frame_terminal(Box::new(|_| {}));
            registered.set(registered.get() + 1);
        }
    }));
    opened.configure(1280, 720, &[]);
    opened.window.0.scheduled_frame_fired();
    assert_eq!(registered.get(), 1);
    let callbacks = opened.window.0.callbacks.borrow();
    assert!(callbacks.request_frame.is_some());
    assert!(callbacks.should_close.is_some());
    assert!(callbacks.frame_presented.is_some());
    assert!(callbacks.frame_terminal.is_some());
}

#[gpui::test]
fn leaving_maximized_takes_the_size_the_compositor_gives(cx: &mut TestAppContext) {
    let opened = open(
        cx,
        params(WindowKind::Normal, WindowDecorations::Client),
        true,
    );
    opened.window.set_client_inset(px(10.0));
    let bounds = || opened.window.0.state.borrow().bounds.size;
    let maximized = [xdg_toplevel::State::Maximized];

    opened.configure(3200, 1800, &maximized);
    assert_eq!(bounds(), size(px(3200.0), px(1800.0)));
    opened.configure(1000, 700, &[]);
    assert_eq!(bounds(), size(px(1020.0), px(720.0)));

    // With no size from the compositor, the window returns to the one it had.
    opened.configure(3200, 1800, &maximized);
    opened.configure(0, 0, &[]);
    assert_eq!(bounds(), size(px(1020.0), px(720.0)));
}

const TOKEN_SET_APP_ID: u16 = 1;
const TOKEN_SET_SURFACE: u16 = 2;
const TOKEN_COMMIT: u16 = 3;

/// The requests an inactive window makes on its activation token to ask for attention. An active
/// window must make none.
fn attention_requests(cx: &mut TestAppContext, app_id: Option<&str>) -> Vec<u16> {
    const GET_ACTIVATION_TOKEN: u16 = 1;

    let mut params = params(WindowKind::Normal, WindowDecorations::Server);
    params.app_id = app_id.map(Into::into);
    let mut opened = open(cx, params, true);
    let registry = wl_registry_for(&opened.connection);
    let activation = {
        let mut state = opened.window.0.state.borrow_mut();
        let activation =
            registry.bind::<xdg_activation_v1::XdgActivationV1, _, _>(5, 1, &state.globals.qh, ());
        state.globals.activation = Some(activation.clone());
        activation.id().protocol_id()
    };
    opened.read_requests();

    opened.window.0.state.borrow_mut().active = true;
    opened.window.request_attention();
    assert_eq!(opened.read_requests(), []);

    opened.window.0.state.borrow_mut().active = false;
    opened.window.request_attention();
    let surface = opened.window.0.surface().id().protocol_id();
    let requests = opened.read_requests();
    let [(object, GET_ACTIVATION_TOKEN, token), on_token @ ..] = requests.as_slice() else {
        panic!("no activation token in {requests:?}");
    };
    assert_eq!(*object, activation);
    let token = u32::from_ne_bytes(token[..4].try_into().unwrap());
    assert!(on_token.iter().all(|(object, ..)| *object == token));
    let set_surface = on_token
        .iter()
        .find(|(_, opcode, _)| *opcode == TOKEN_SET_SURFACE)
        .expect("the token names no surface");
    assert_eq!(set_surface.2, surface.to_ne_bytes());
    on_token.iter().map(|(_, opcode, _)| *opcode).collect()
}

#[gpui::test]
fn an_inactive_window_asks_for_attention_without_a_serial(cx: &mut TestAppContext) {
    assert_eq!(
        attention_requests(cx, Some("first.frame")),
        [TOKEN_SET_APP_ID, TOKEN_SET_SURFACE, TOKEN_COMMIT]
    );
}

#[gpui::test]
fn a_window_without_an_app_id_asks_for_attention_too(cx: &mut TestAppContext) {
    assert_eq!(
        attention_requests(cx, None),
        [TOKEN_SET_SURFACE, TOKEN_COMMIT]
    );
}

#[gpui::test]
fn a_toplevel_reports_the_title_it_was_given(cx: &mut TestAppContext) {
    use gpui::layer_shell::LayerShellOptions;

    let server = WindowDecorations::Server;
    let mut opened = open(cx, params(WindowKind::Normal, server), true);
    assert_eq!(opened.window.get_title(), "first frame");
    for title in ["caf\u{e9} \u{1f980}", ""] {
        opened.window.set_title(title);
        assert_eq!(opened.window.get_title(), title);
    }

    // A layer surface has no title to report.
    let kind = WindowKind::LayerShell(LayerShellOptions::default());
    let mut opened = open(cx, params(kind, server), true);
    opened.window.set_title("ignored");
    assert_eq!(opened.window.get_title(), "");
}
