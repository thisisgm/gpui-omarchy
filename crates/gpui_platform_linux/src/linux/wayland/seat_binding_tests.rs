//! Drives `WaylandConnection::attach` and `wl_registry` dispatch against a mock Wayland
//! compositor over a `UnixStream::pair()` so seat selection, runtime announcements, and
//! removal are tested on the real protocol path without a live compositor.

use super::*;
use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_display, wl_keyboard,
    wl_pointer, wl_registry, wl_seat, wl_shm, wl_touch,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1;
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1;
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3;
use wayland_protocols::xdg::shell::client::xdg_wm_base;

#[derive(Clone, Debug)]
struct GlobalSpec {
    name: u32,
    interface: &'static str,
    version: u32,
    /// Capabilities advertised immediately after the client binds this `wl_seat`.
    seat_capabilities: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Trace {
    seat_binds: Vec<(u32, u32)>,
    pointer_binds: Vec<u32>,
    keyboard_binds: Vec<u32>,
    touch_binds: Vec<u32>,
    data_device_binds: Vec<u32>,
    primary_device_binds: Vec<u32>,
    released_seats: Vec<u32>,
    released_pointers: Vec<u32>,
    released_keyboards: Vec<u32>,
    released_touches: Vec<u32>,
    released_data_devices: Vec<u32>,
    destroyed_primary_devices: Vec<u32>,
}

#[derive(Clone, Copy)]
enum SeatDevice {
    Pointer,
    Keyboard,
    Clipboard,
    Primary,
}

enum ServerCommand {
    SendGlobal {
        spec: GlobalSpec,
        ack: mpsc::Sender<()>,
    },
    SendGlobalRemove {
        name: u32,
        ack: mpsc::Sender<()>,
    },
    SendSeatCapabilities {
        global_name: u32,
        capabilities: u32,
        ack: mpsc::Sender<()>,
    },
    SendDeviceEvent {
        global_name: u32,
        device: SeatDevice,
        opcode: u16,
        args: Vec<u32>,
        ack: mpsc::Sender<()>,
    },
    Snapshot(mpsc::Sender<Trace>),
    Stop,
}

struct MockCompositor {
    commands: mpsc::Sender<ServerCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockCompositor {
    fn start(globals: Vec<GlobalSpec>) -> (Self, UnixStream) {
        let (client_stream, server_stream) = UnixStream::pair().expect("UnixStream::pair");
        server_stream
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("set_read_timeout");
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || run_mock_compositor(server_stream, globals, rx));
        (
            Self {
                commands: tx,
                thread: Some(thread),
            },
            client_stream,
        )
    }

    fn send_global(&self, spec: GlobalSpec) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(ServerCommand::SendGlobal { spec, ack: ack_tx })
            .expect("send global command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mock compositor ack");
    }

    fn send_global_remove(&self, name: u32) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(ServerCommand::SendGlobalRemove { name, ack: ack_tx })
            .expect("send global_remove command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mock compositor ack");
    }

    fn send_seat_capabilities(&self, global_name: u32, capabilities: u32) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(ServerCommand::SendSeatCapabilities {
                global_name,
                capabilities,
                ack: ack_tx,
            })
            .expect("send seat capabilities command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mock compositor ack");
    }

    fn send_device_event(&self, global_name: u32, device: SeatDevice, opcode: u16, args: &[u32]) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(ServerCommand::SendDeviceEvent {
                global_name,
                device,
                opcode,
                args: args.to_vec(),
                ack: ack_tx,
            })
            .expect("send device event command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mock compositor ack");
    }

    fn snapshot(&self) -> Trace {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(ServerCommand::Snapshot(tx))
            .expect("send snapshot command");
        rx.recv_timeout(Duration::from_secs(5))
            .expect("mock compositor snapshot")
    }
}

impl Drop for MockCompositor {
    fn drop(&mut self) {
        let _ = self.commands.send(ServerCommand::Stop);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn push_message(out: &mut Vec<u8>, object_id: u32, opcode: u16, payload: &[u8]) {
    let size = (8 + payload.len()) as u32;
    out.extend_from_slice(&object_id.to_ne_bytes());
    out.extend_from_slice(&((size << 16) | (opcode as u32)).to_ne_bytes());
    out.extend_from_slice(payload);
}

fn push_wl_string(out: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    let len_with_nul = (bytes.len() + 1) as u32;
    out.extend_from_slice(&len_with_nul.to_ne_bytes());
    out.extend_from_slice(bytes);
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn encode_global(registry_id: u32, spec: &GlobalSpec) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&spec.name.to_ne_bytes());
    push_wl_string(&mut payload, spec.interface);
    payload.extend_from_slice(&spec.version.to_ne_bytes());
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        registry_id,
        wl_registry::EVT_GLOBAL_OPCODE,
        &payload,
    );
    msg
}

fn encode_global_remove(registry_id: u32, name: u32) -> Vec<u8> {
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        registry_id,
        wl_registry::EVT_GLOBAL_REMOVE_OPCODE,
        &name.to_ne_bytes(),
    );
    msg
}

fn encode_seat_capabilities(seat_oid: u32, capabilities: u32) -> Vec<u8> {
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        seat_oid,
        wl_seat::EVT_CAPABILITIES_OPCODE,
        &capabilities.to_ne_bytes(),
    );
    msg
}

fn encode_callback_done_and_delete(callback_id: u32) -> Vec<u8> {
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        callback_id,
        wl_callback::EVT_DONE_OPCODE,
        &0u32.to_ne_bytes(),
    );
    push_message(
        &mut msg,
        1,
        wl_display::EVT_DELETE_ID_OPCODE,
        &callback_id.to_ne_bytes(),
    );
    msg
}

fn encode_delete_id(object_id: u32) -> Vec<u8> {
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        1,
        wl_display::EVT_DELETE_ID_OPCODE,
        &object_id.to_ne_bytes(),
    );
    msg
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().expect("u32"))
}

fn run_mock_compositor(
    mut stream: UnixStream,
    initial_globals: Vec<GlobalSpec>,
    commands: mpsc::Receiver<ServerCommand>,
) {
    let mut globals_by_name: HashMap<u32, GlobalSpec> = initial_globals
        .iter()
        .cloned()
        .map(|spec| (spec.name, spec))
        .collect();
    let mut registry_ids: Vec<u32> = Vec::new();
    let mut seat_objects: HashMap<u32, u32> = HashMap::new();
    let mut seat_oid_by_global: HashMap<u32, u32> = HashMap::new();
    let mut pointer_objects: HashMap<u32, u32> = HashMap::new();
    let mut keyboard_objects: HashMap<u32, u32> = HashMap::new();
    let mut touch_objects: HashMap<u32, u32> = HashMap::new();
    let mut data_device_manager_ids: Vec<u32> = Vec::new();
    let mut data_device_objects: HashMap<u32, u32> = HashMap::new();
    let mut primary_manager_ids: Vec<u32> = Vec::new();
    let mut primary_device_objects: HashMap<u32, u32> = HashMap::new();
    let mut trace = Trace::default();
    let mut read_buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                ServerCommand::SendGlobal { spec, ack } => {
                    globals_by_name.insert(spec.name, spec.clone());
                    for &registry_id in &registry_ids {
                        let _ = stream.write_all(&encode_global(registry_id, &spec));
                    }
                    let _ = stream.flush();
                    let _ = ack.send(());
                }
                ServerCommand::SendGlobalRemove { name, ack } => {
                    globals_by_name.remove(&name);
                    for &registry_id in &registry_ids {
                        let _ = stream.write_all(&encode_global_remove(registry_id, name));
                    }
                    let _ = stream.flush();
                    let _ = ack.send(());
                }
                ServerCommand::SendSeatCapabilities {
                    global_name,
                    capabilities,
                    ack,
                } => {
                    if let Some(&seat_oid) = seat_oid_by_global.get(&global_name) {
                        let _ = stream.write_all(&encode_seat_capabilities(seat_oid, capabilities));
                        let _ = stream.flush();
                    }
                    let _ = ack.send(());
                }
                ServerCommand::SendDeviceEvent {
                    global_name,
                    device,
                    opcode,
                    args,
                    ack,
                } => {
                    let objects = match device {
                        SeatDevice::Pointer => &pointer_objects,
                        SeatDevice::Keyboard => &keyboard_objects,
                        SeatDevice::Clipboard => &data_device_objects,
                        SeatDevice::Primary => &primary_device_objects,
                    };
                    let (&object_id, _) = objects
                        .iter()
                        .find(|&(_, &name)| name == global_name)
                        .expect("bound seat device");
                    let payload: Vec<_> = args.into_iter().flat_map(u32::to_ne_bytes).collect();
                    let mut msg = Vec::new();
                    push_message(&mut msg, object_id, opcode, &payload);
                    stream.write_all(&msg).expect("write device event");
                    let _ = ack.send(());
                }
                ServerCommand::Snapshot(reply) => {
                    let _ = reply.send(trace.clone());
                }
                ServerCommand::Stop => return,
            }
        }

        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => read_buf.extend_from_slice(&chunk[..n]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return,
        }

        let mut out = Vec::new();
        let mut cursor = 0;
        while read_buf.len().saturating_sub(cursor) >= 8 {
            let object_id = read_u32(&read_buf, cursor);
            let header = read_u32(&read_buf, cursor + 4);
            let size = (header >> 16) as usize;
            let opcode = (header & 0xffff) as u16;
            if size < 8 || read_buf.len() - cursor < size {
                break;
            }
            let payload = &read_buf[cursor + 8..cursor + size];
            cursor += size;

            if object_id == 1 {
                match opcode {
                    wl_display::REQ_SYNC_OPCODE => {
                        let callback_id = read_u32(payload, 0);
                        out.extend_from_slice(&encode_callback_done_and_delete(callback_id));
                    }
                    wl_display::REQ_GET_REGISTRY_OPCODE => {
                        let registry_id = read_u32(payload, 0);
                        registry_ids.push(registry_id);
                        for spec in &initial_globals {
                            out.extend_from_slice(&encode_global(registry_id, spec));
                        }
                    }
                    _ => {}
                }
            } else if registry_ids.contains(&object_id) && opcode == wl_registry::REQ_BIND_OPCODE {
                let name = read_u32(payload, 0);
                let str_len = read_u32(payload, 4) as usize;
                let iface = std::str::from_utf8(&payload[8..8 + str_len.saturating_sub(1)])
                    .unwrap_or_default();
                let padded = (str_len + 3) & !3;
                let version = read_u32(payload, 8 + padded);
                let new_id = read_u32(payload, 12 + padded);
                match iface {
                    "wl_seat" => {
                        trace.seat_binds.push((name, version));
                        seat_objects.insert(new_id, name);
                        seat_oid_by_global.insert(name, new_id);
                        if let Some(caps) = globals_by_name
                            .get(&name)
                            .and_then(|spec| spec.seat_capabilities)
                        {
                            out.extend_from_slice(&encode_seat_capabilities(new_id, caps));
                        }
                    }
                    "wl_data_device_manager" => {
                        data_device_manager_ids.push(new_id);
                    }
                    "zwp_primary_selection_device_manager_v1" => {
                        primary_manager_ids.push(new_id);
                    }
                    _ => {}
                }
            } else if let Some(&global_name) = seat_objects.get(&object_id) {
                match opcode {
                    wl_seat::REQ_GET_POINTER_OPCODE => {
                        let new_id = read_u32(payload, 0);
                        pointer_objects.insert(new_id, global_name);
                        trace.pointer_binds.push(global_name);
                    }
                    wl_seat::REQ_GET_KEYBOARD_OPCODE => {
                        let new_id = read_u32(payload, 0);
                        keyboard_objects.insert(new_id, global_name);
                        trace.keyboard_binds.push(global_name);
                    }
                    wl_seat::REQ_GET_TOUCH_OPCODE => {
                        let new_id = read_u32(payload, 0);
                        touch_objects.insert(new_id, global_name);
                        trace.touch_binds.push(global_name);
                    }
                    wl_seat::REQ_RELEASE_OPCODE => {
                        trace.released_seats.push(global_name);
                        seat_objects.remove(&object_id);
                        out.extend_from_slice(&encode_delete_id(object_id));
                    }
                    _ => {}
                }
            } else if let Some(&global_name) = pointer_objects.get(&object_id) {
                if opcode == wl_pointer::REQ_RELEASE_OPCODE {
                    trace.released_pointers.push(global_name);
                    pointer_objects.remove(&object_id);
                    out.extend_from_slice(&encode_delete_id(object_id));
                }
            } else if let Some(&global_name) = keyboard_objects.get(&object_id) {
                if opcode == wl_keyboard::REQ_RELEASE_OPCODE {
                    trace.released_keyboards.push(global_name);
                    keyboard_objects.remove(&object_id);
                    out.extend_from_slice(&encode_delete_id(object_id));
                }
            } else if let Some(&global_name) = touch_objects.get(&object_id) {
                if opcode == wl_touch::REQ_RELEASE_OPCODE {
                    trace.released_touches.push(global_name);
                    touch_objects.remove(&object_id);
                    out.extend_from_slice(&encode_delete_id(object_id));
                }
            } else if data_device_manager_ids.contains(&object_id)
                && opcode == wl_data_device_manager::REQ_GET_DATA_DEVICE_OPCODE
            {
                let new_id = read_u32(payload, 0);
                let seat_oid = read_u32(payload, 4);
                if let Some(&global_name) = seat_objects.get(&seat_oid) {
                    data_device_objects.insert(new_id, global_name);
                    trace.data_device_binds.push(global_name);
                }
            } else if let Some(&global_name) = data_device_objects.get(&object_id) {
                if opcode == wl_data_device::REQ_RELEASE_OPCODE {
                    trace.released_data_devices.push(global_name);
                    data_device_objects.remove(&object_id);
                    out.extend_from_slice(&encode_delete_id(object_id));
                }
            } else if primary_manager_ids.contains(&object_id)
                && opcode == zwp_primary_selection_device_manager_v1::REQ_GET_DEVICE_OPCODE
            {
                let new_id = read_u32(payload, 0);
                let seat_oid = read_u32(payload, 4);
                if let Some(&global_name) = seat_objects.get(&seat_oid) {
                    primary_device_objects.insert(new_id, global_name);
                    trace.primary_device_binds.push(global_name);
                }
            } else if let Some(&global_name) = primary_device_objects.get(&object_id) {
                if opcode == zwp_primary_selection_device_v1::REQ_DESTROY_OPCODE {
                    trace.destroyed_primary_devices.push(global_name);
                    primary_device_objects.remove(&object_id);
                    out.extend_from_slice(&encode_delete_id(object_id));
                }
            }
        }
        read_buf.drain(..cursor);
        if !out.is_empty() {
            let _ = stream.write_all(&out);
            let _ = stream.flush();
        }
    }
}

fn required_non_seat_globals() -> Vec<GlobalSpec> {
    vec![
        GlobalSpec {
            name: 10,
            interface: "wl_compositor",
            version: wl_compositor::WlCompositor::interface().version.min(5),
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 11,
            interface: "wl_shm",
            version: wl_shm::WlShm::interface().version,
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 12,
            interface: "xdg_wm_base",
            version: xdg_wm_base::XdgWmBase::interface().version.min(5),
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 13,
            interface: "wl_data_device_manager",
            version: WL_DATA_DEVICE_MANAGER_VERSION,
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 14,
            interface: "zwp_primary_selection_device_manager_v1",
            version: 1,
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 15,
            interface: "wp_cursor_shape_manager_v1",
            version: wp_cursor_shape_manager_v1::WpCursorShapeManagerV1::interface().version,
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 16,
            interface: "zwp_pointer_gestures_v1",
            version: zwp_pointer_gestures_v1::ZwpPointerGesturesV1::interface().version,
            seat_capabilities: None,
        },
        GlobalSpec {
            name: 17,
            interface: "zwp_text_input_manager_v3",
            version: zwp_text_input_manager_v3::ZwpTextInputManagerV3::interface().version,
            seat_capabilities: None,
        },
    ]
}

fn seat_global(name: u32, version: u32, caps: wl_seat::Capability) -> GlobalSpec {
    GlobalSpec {
        name,
        interface: "wl_seat",
        version,
        seat_capabilities: Some(caps.bits()),
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for WaylandClientStatePtr {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.store(true, Ordering::Release);
    }
}

fn sync_and_pump(connection: &WaylandConnection, event_loop: &mut calloop::EventLoop<'static, ()>) {
    let (conn, qh) = {
        let state = connection.0.borrow();
        (state.clipboard.connection.clone(), state.globals.qh.clone())
    };
    // Barrier the registry event, the seat's capabilities, and the resulting device requests.
    for _ in 0..3 {
        let done = Arc::new(AtomicBool::new(false));
        conn.display().sync(&qh, done.clone());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done.load(Ordering::Acquire) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "mock compositor did not answer sync");
            event_loop
                .dispatch(Some(remaining), &mut ())
                .expect("dispatch event loop");
        }
    }
}

fn attach_mock(
    globals: Vec<GlobalSpec>,
) -> anyhow::Result<(
    MockCompositor,
    calloop::EventLoop<'static, ()>,
    WaylandConnection,
)> {
    let (compositor, stream) = MockCompositor::start(globals);
    let mut event_loop = calloop::EventLoop::<()>::try_new().expect("EventLoop::try_new");
    let (common, main_rx, power_rx) = LinuxCommon::new(event_loop.get_signal());
    let common = Rc::new(RefCell::new(common));
    LinuxCommon::register_sources(&common, &event_loop.handle(), main_rx, power_rx)?;
    let environment = GraphicalEnvironment::default();
    let connection = WaylandConnection::attach(
        event_loop.handle(),
        common,
        &environment,
        Some(stream),
        None,
    )?;
    sync_and_pump(&connection, &mut event_loop);
    Ok((compositor, event_loop, connection))
}

#[test]
fn startup_binds_only_the_first_wl_seat_global() {
    let mut globals = required_non_seat_globals();
    let kbd_ptr = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    globals.push(seat_global(1, 9, kbd_ptr));
    globals.push(seat_global(74, 9, kbd_ptr));
    globals.push(seat_global(75, 9, kbd_ptr));

    let (compositor, mut event_loop, connection) =
        attach_mock(globals).expect("attach with three seats");
    sync_and_pump(&connection, &mut event_loop);

    let trace = compositor.snapshot();
    assert_eq!(
        trace.seat_binds,
        vec![(1, 9)],
        "only the first wl_seat global must be bound"
    );
    assert_eq!(trace.keyboard_binds, vec![1]);
    assert_eq!(trace.pointer_binds, vec![1]);
    assert_eq!(trace.data_device_binds, vec![1]);
    assert_eq!(trace.primary_device_binds, vec![1]);
    assert!(trace.released_seats.is_empty());
    assert!(trace.released_keyboards.is_empty());
    assert!(trace.released_pointers.is_empty());

    let state = connection.0.borrow();
    assert_eq!(state.wl_seat_global, Some(1));
    assert!(state.wl_keyboard.is_some());
    assert!(state.wl_pointer.is_some());
    assert!(state.cursor_shape_device.is_some());
    assert!(state.pinch_gesture.is_some());
    assert!(state.text_input.is_some());
    assert!(state.data_device.is_some());
    assert!(state.primary_selection.is_some());
}

#[test]
fn runtime_additional_wl_seat_is_ignored_without_releasing_input() {
    let mut globals = required_non_seat_globals();
    let all_caps =
        wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer | wl_seat::Capability::Touch;
    globals.push(seat_global(1, 9, all_caps));

    let (compositor, mut event_loop, connection) =
        attach_mock(globals).expect("attach with one seat");

    compositor.send_global(seat_global(74, 9, all_caps));
    compositor.send_global(seat_global(75, 9, all_caps));
    sync_and_pump(&connection, &mut event_loop);

    let trace = compositor.snapshot();
    assert_eq!(trace.seat_binds, vec![(1, 9)]);
    assert_eq!(trace.keyboard_binds, vec![1]);
    assert_eq!(trace.pointer_binds, vec![1]);
    assert_eq!(trace.touch_binds, vec![1]);
    assert!(trace.released_seats.is_empty());
    assert!(trace.released_keyboards.is_empty());
    assert!(trace.released_pointers.is_empty());
    assert!(trace.released_touches.is_empty());
    assert!(trace.released_data_devices.is_empty());
    assert!(trace.destroyed_primary_devices.is_empty());

    // Removing an ignored secondary seat must not disturb the bound seat.
    compositor.send_global_remove(74);
    sync_and_pump(&connection, &mut event_loop);
    let after_secondary_remove = compositor.snapshot();
    assert!(after_secondary_remove.released_seats.is_empty());
    assert!(connection.0.borrow().wl_pointer.is_some());
    assert!(connection.0.borrow().wl_keyboard.is_some());
    assert!(connection.0.borrow().wl_touch.is_some());
}

#[test]
fn startup_skips_unsupported_seat_versions_when_a_supported_seat_exists() {
    let kbd_ptr = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;

    // A later unsupported seat must not fail startup when the first seat is valid.
    let mut valid_first = required_non_seat_globals();
    valid_first.push(seat_global(1, 9, kbd_ptr));
    valid_first.push(seat_global(2, 4, kbd_ptr));
    let (compositor, _event_loop, _connection) =
        attach_mock(valid_first).expect("valid seat before unsupported seat");
    assert_eq!(compositor.snapshot().seat_binds, vec![(1, 9)]);

    // An earlier unsupported seat is skipped in favor of the first supported one.
    let mut valid_second = required_non_seat_globals();
    valid_second.push(seat_global(1, 4, kbd_ptr));
    valid_second.push(seat_global(2, 9, kbd_ptr));
    let (compositor, _event_loop, _connection) =
        attach_mock(valid_second).expect("supported seat after unsupported seat");
    assert_eq!(compositor.snapshot().seat_binds, vec![(2, 9)]);

    // Only an unsupported seat still reports the version error.
    let mut only_old = required_non_seat_globals();
    only_old.push(seat_global(1, 4, kbd_ptr));
    let err = attach_mock(only_old)
        .err()
        .expect("only unsupported seat must fail");
    assert!(
        err.to_string().contains("wl_seat below required version"),
        "unexpected error: {err:#}"
    );

    // No wl_seat global reports the missing seat error.
    let err = attach_mock(required_non_seat_globals())
        .err()
        .expect("missing wl_seat must fail");
    assert!(
        err.to_string()
            .contains("Wayland compositor does not provide wl_seat"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn removing_the_bound_seat_releases_its_devices_and_allows_rebinding() {
    let mut globals = required_non_seat_globals();
    let all_caps =
        wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer | wl_seat::Capability::Touch;
    globals.push(seat_global(1, 9, all_caps));

    let (compositor, mut event_loop, connection) =
        attach_mock(globals).expect("attach with one seat");
    let client_ptr = WaylandClientStatePtr(Rc::downgrade(&connection.0));
    let original_seat = client_ptr
        .current_seat()
        .expect("bound seat should be available");
    connection
        .0
        .borrow_mut()
        .serial_tracker
        .update(SerialKind::MousePress, 42);

    compositor.send_global_remove(1);
    // Queue late capabilities before dispatching the removal.
    compositor.send_seat_capabilities(1, all_caps.bits());
    sync_and_pump(&connection, &mut event_loop);

    let after_remove = compositor.snapshot();
    assert_eq!(after_remove.released_seats, vec![1]);
    assert_eq!(after_remove.released_keyboards, vec![1]);
    assert_eq!(after_remove.released_pointers, vec![1]);
    assert_eq!(after_remove.released_touches, vec![1]);
    assert_eq!(after_remove.released_data_devices, vec![1]);
    assert_eq!(after_remove.destroyed_primary_devices, vec![1]);
    assert!(client_ptr.current_seat().is_none());
    {
        let state = connection.0.borrow();
        assert_eq!(state.wl_seat_global, None);
        assert_eq!(state.serial_tracker.get(SerialKind::MousePress).as_raw(), 0);
        assert!(state.wl_keyboard.is_none());
        assert!(state.wl_pointer.is_none());
        assert!(state.wl_touch.is_none());
        assert!(state.cursor_shape_device.is_none());
        assert!(state.pinch_gesture.is_none());
        assert!(state.text_input.is_none());
        assert!(state.data_device.is_none());
        assert!(state.primary_selection.is_none());
    }

    // An unsupported replacement seat is ignored while unbound.
    let kbd_ptr = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    compositor.send_global(seat_global(98, 4, kbd_ptr));
    sync_and_pump(&connection, &mut event_loop);
    assert!(client_ptr.current_seat().is_none());

    // A replacement wl_seat arriving after removal is bound and becomes active.
    compositor.send_global(seat_global(99, 9, kbd_ptr));
    sync_and_pump(&connection, &mut event_loop);

    // Once rebound, further seats are ignored again.
    compositor.send_global(seat_global(100, 9, kbd_ptr));
    sync_and_pump(&connection, &mut event_loop);

    let after_rebind = compositor.snapshot();
    assert_eq!(after_rebind.seat_binds, vec![(1, 9), (99, 9)]);
    assert_eq!(after_rebind.keyboard_binds, vec![1, 99]);
    assert_eq!(after_rebind.pointer_binds, vec![1, 99]);
    assert_eq!(after_rebind.data_device_binds, vec![1, 99]);
    assert_eq!(after_rebind.primary_device_binds, vec![1, 99]);
    assert_eq!(after_rebind.released_seats, vec![1]);
    let rebound_seat = client_ptr
        .current_seat()
        .expect("replacement seat should be available");
    assert_ne!(rebound_seat, original_seat);
    {
        let state = connection.0.borrow();
        assert_eq!(state.wl_seat_global, Some(99));
        assert!(state.wl_keyboard.is_some());
        assert!(state.wl_pointer.is_some());
        assert!(state.cursor_shape_device.is_some());
        assert!(state.pinch_gesture.is_some());
        assert!(state.text_input.is_some());
        assert!(state.data_device.is_some());
        assert!(state.primary_selection.is_some());
    }
}

#[test]
fn removing_the_bound_seat_rebinds_a_supported_startup_seat() {
    let caps = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, caps));
    globals.push(seat_global(2, 4, caps));
    globals.push(seat_global(3, 9, caps));
    globals.push(seat_global(4, 9, caps));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");

    compositor.send_global_remove(1);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(connection.0.borrow().wl_seat_global, Some(3));
    let trace = compositor.snapshot();
    assert_eq!(trace.seat_binds, vec![(1, 9), (3, 9)]);
    assert_eq!(trace.released_seats, vec![1]);
    assert_eq!(trace.keyboard_binds, vec![1, 3]);
    assert_eq!(trace.pointer_binds, vec![1, 3]);
    assert_eq!(trace.data_device_binds, vec![1, 3]);
    assert_eq!(trace.primary_device_binds, vec![1, 3]);
}

#[test]
fn removing_the_bound_seat_rebinds_a_seat_announced_at_runtime() {
    let caps = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, caps));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");

    compositor.send_global(seat_global(74, 9, caps));
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().seat_binds, vec![(1, 9)]);

    compositor.send_global_remove(1);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(connection.0.borrow().wl_seat_global, Some(74));
    let trace = compositor.snapshot();
    assert_eq!(trace.seat_binds, vec![(1, 9), (74, 9)]);
    assert_eq!(trace.released_seats, vec![1]);
    assert_eq!(trace.keyboard_binds, vec![1, 74]);
    assert_eq!(trace.pointer_binds, vec![1, 74]);
    assert_eq!(trace.data_device_binds, vec![1, 74]);
    assert_eq!(trace.primary_device_binds, vec![1, 74]);
}

#[test]
fn removing_the_bound_seat_invalidates_both_selections() {
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, wl_seat::Capability::Keyboard));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");

    // Server-created offer IDs start at 0xff00_0000.
    compositor.send_device_event(
        1,
        SeatDevice::Clipboard,
        wl_data_device::EVT_DATA_OFFER_OPCODE,
        &[0xff00_0000],
    );
    compositor.send_device_event(
        1,
        SeatDevice::Primary,
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE,
        &[0xff00_0001],
    );
    sync_and_pump(&connection, &mut event_loop);

    let cached_item = || gpui::ClipboardItem::new_string("from seat 1".into());
    let (clipboard_generation, primary_generation) = {
        let mut state = connection.0.borrow_mut();
        assert_eq!(state.data_offers.len(), 1);
        assert!(state.primary_data_offer.is_some());
        let clipboard = &mut state.clipboard;
        let clipboard_generation = clipboard.selection.generation;
        let primary_generation = clipboard.primary.generation;
        assert!(
            clipboard
                .selection
                .complete_read(clipboard_generation, Ok(cached_item()))
        );
        assert!(
            clipboard
                .primary
                .complete_read(primary_generation, Ok(cached_item()))
        );
        (clipboard_generation, primary_generation)
    };
    assert!(
        connection
            .read_clipboard(gpui::ClipboardKind::Standard)
            .is_some()
    );
    assert!(
        connection
            .read_clipboard(gpui::ClipboardKind::Primary)
            .is_some()
    );

    compositor.send_global_remove(1);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        (
            connection
                .read_clipboard(gpui::ClipboardKind::Standard)
                .is_some(),
            connection
                .read_clipboard(gpui::ClipboardKind::Primary)
                .is_some()
        ),
        (false, false),
        "both public read paths must discard the removed seat's cached item"
    );
    let mut state = connection.0.borrow_mut();
    assert!(state.data_offers.is_empty());
    assert!(state.primary_data_offer.is_none());
    let clipboard = &mut state.clipboard;
    assert_eq!(clipboard.selection.generation, clipboard_generation + 1);
    assert_eq!(clipboard.primary.generation, primary_generation + 1);
    assert!(
        !clipboard
            .selection
            .complete_read(clipboard_generation, Ok(cached_item()))
    );
    assert!(
        !clipboard
            .primary
            .complete_read(primary_generation, Ok(cached_item()))
    );
}

#[test]
fn pointer_only_replacement_does_not_inherit_keyboard_modifiers() {
    let caps = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, caps));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");
    {
        let mut state = connection.0.borrow_mut();
        assert!(state.wl_keyboard.is_some());
        state.modifiers = Modifiers {
            control: true,
            alt: true,
            shift: true,
            platform: true,
            function: true,
        };
        state.capslock.on = true;
    }

    compositor.send_global_remove(1);
    sync_and_pump(&connection, &mut event_loop);
    compositor.send_global(seat_global(74, 9, wl_seat::Capability::Pointer));
    sync_and_pump(&connection, &mut event_loop);

    let trace = compositor.snapshot();
    assert_eq!(trace.pointer_binds, vec![1, 74]);
    assert_eq!(trace.keyboard_binds, vec![1]);
    let state = connection.0.borrow();
    assert_eq!(state.wl_seat_global, Some(74));
    assert!(state.wl_keyboard.is_none());
    assert_eq!(
        (state.modifiers, state.capslock),
        (Modifiers::default(), Capslock::default())
    );
}

#[test]
fn input_queued_after_seat_removal_cannot_restore_old_serials() {
    let caps = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, caps));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");

    compositor.send_global_remove(1);
    compositor.send_device_event(
        1,
        SeatDevice::Pointer,
        wl_pointer::EVT_BUTTON_OPCODE,
        &[42, 0, 0x110, wl_pointer::ButtonState::Pressed as u32],
    );
    compositor.send_device_event(
        1,
        SeatDevice::Keyboard,
        wl_keyboard::EVT_KEY_OPCODE,
        &[43, 0, 30, wl_keyboard::KeyState::Pressed as u32],
    );
    sync_and_pump(&connection, &mut event_loop);

    let state = connection.0.borrow();
    assert_eq!(state.wl_seat_global, None);
    assert_eq!(
        (
            state.serial_tracker.get(SerialKind::MousePress).as_raw(),
            state.serial_tracker.get(SerialKind::KeyPress).as_raw(),
        ),
        (0, 0),
    );
}

#[test]
fn removing_the_bound_seat_cancels_a_pending_incoming_drop() {
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, wl_seat::Capability::Pointer));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");

    compositor.send_device_event(
        1,
        SeatDevice::Clipboard,
        wl_data_device::EVT_DATA_OFFER_OPCODE,
        &[0xff00_0000],
    );
    sync_and_pump(&connection, &mut event_loop);
    let cancel = {
        let mut state = connection.0.borrow_mut();
        state.drag.offer = Some(state.data_offers.pop().expect("incoming offer"));
        state.drag.drop_pending();
        assert!(state.drag.dropped);
        state.drag.cancel.clone()
    };

    compositor.send_global_remove(1);
    sync_and_pump(&connection, &mut event_loop);

    let state = connection.0.borrow();
    assert!(cancel.load(Ordering::Acquire));
    assert!(state.drag.offer.is_none());
    assert!(!state.drag.dropped);
}

fn open_mock_toplevel(
    connection: &WaylandConnection,
    handle: AnyWindowHandle,
    kind: WindowKind,
) -> (Box<dyn PlatformWindow>, WaylandWindowStatePtr) {
    let platform_window = connection
        .open_window(
            handle,
            WindowParams {
                window_bounds: gpui::WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(240.), px(180.)),
                )),
                titlebar: Some(gpui::TitlebarOptions::default()),
                kind,
                is_movable: true,
                app_owns_titlebar_drag: false,
                is_resizable: true,
                is_minimizable: true,
                focus: false,
                show: true,
                icon: None,
                display_id: None,
                app_id: None,
                window_min_size: None,
                window_background: gpui::WindowBackgroundAppearance::Opaque,
                window_decorations: gpui::WindowDecorations::Client,
            },
        )
        .expect("open Wayland window without a renderer");
    let native = connection
        .0
        .borrow()
        .windows
        .values()
        .find(|window| window.handle() == handle)
        .unwrap()
        .clone();
    (platform_window, native)
}

fn send_keyboard_enter(compositor: &MockCompositor, surface: u32) {
    compositor.send_device_event(
        1,
        SeatDevice::Keyboard,
        wl_keyboard::EVT_ENTER_OPCODE,
        &[1, surface, 0],
    );
}

fn send_modifiers(compositor: &MockCompositor, depressed: u32) {
    compositor.send_device_event(
        1,
        SeatDevice::Keyboard,
        wl_keyboard::EVT_MODIFIERS_OPCODE,
        &[2, depressed, 0, 0, 0],
    );
}

fn check_keyboard_enter(cx: &mut gpui::TestAppContext, with_keymap: bool) {
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, wl_seat::Capability::Keyboard));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");
    let window = cx.add_window(|_, _| gpui::Empty);
    let native = cx
        .platform()
        .window(window.into())
        .expect("open simulated window");
    let (platform_window, wayland_window) =
        open_mock_toplevel(&connection, window.into(), WindowKind::Normal);
    let surface = wayland_window.surface().id().protocol_id();

    let shift_mask = if with_keymap {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "pc105",
            "us",
            "",
            None,
            xkb::COMPILE_NO_FLAGS,
        )
        .unwrap();
        connection.0.borrow_mut().keymap_state = Some(xkb::State::new(&keymap));
        1 << keymap.mod_get_index(xkb::MOD_NAME_SHIFT)
    } else {
        assert!(connection.0.borrow().keymap_state.is_none());
        1
    };

    let transitions = Rc::new(RefCell::new(Vec::new()));
    platform_window.on_active_status_change(Box::new({
        let transitions = transitions.clone();
        let connection = Rc::downgrade(&connection.0);
        let native = native.clone();
        move |active| {
            let connection = connection.upgrade().unwrap();
            let state = connection.borrow();
            let modifiers = state.modifiers;
            let capslock = state.capslock;
            drop(state);
            transitions.borrow_mut().push((active, modifiers));
            native.simulate_activation_with_modifiers(active, modifiers, capslock);
        }
    }));
    let snapshots = Rc::new(RefCell::new(Vec::new()));
    platform_window.on_input(Box::new({
        let snapshots = snapshots.clone();
        let native = native;
        let transitions = transitions.clone();
        move |input| {
            let PlatformInput::ModifiersChanged(snapshot) = &input else {
                panic!("unexpected Wayland input during keyboard activation");
            };
            assert_eq!(
                transitions.borrow().len(),
                1,
                "activate before delivering modifiers"
            );
            snapshots.borrow_mut().push(snapshot.modifiers);
            native.simulate_input(input);
            Default::default()
        }
    }));
    let taps = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|cx| {
        let taps = taps.clone();
        cx.observe_keystrokes(move |event, _, _| taps.borrow_mut().push(event.keystroke.clone()))
    });

    send_keyboard_enter(&compositor, surface);
    sync_and_pump(&connection, &mut event_loop);
    assert!(
        transitions.borrow().is_empty(),
        "wait for the enter snapshot"
    );

    send_modifiers(&compositor, shift_mask);
    sync_and_pump(&connection, &mut event_loop);
    let modifiers = if with_keymap {
        Modifiers::shift()
    } else {
        Modifiers::default()
    };
    assert_eq!(*transitions.borrow(), [(true, modifiers)]);
    assert!(platform_window.is_active());
    assert_eq!(
        window
            .update(cx, |_, window, _| window.modifiers())
            .unwrap(),
        modifiers
    );

    send_modifiers(&compositor, 0);
    sync_and_pump(&connection, &mut event_loop);
    assert!(
        taps.borrow().is_empty(),
        "a modifier held on enter is not a tap"
    );
    if with_keymap {
        assert_eq!(
            *snapshots.borrow(),
            [Modifiers::shift(), Modifiers::default()]
        );
    } else {
        assert!(snapshots.borrow().is_empty());
    }

    compositor.send_device_event(
        1,
        SeatDevice::Keyboard,
        wl_keyboard::EVT_LEAVE_OPCODE,
        &[3, surface],
    );
    sync_and_pump(&connection, &mut event_loop);
    assert!(!platform_window.is_active());
    assert_eq!(
        *transitions.borrow(),
        [(true, modifiers), (false, Modifiers::default())]
    );
}

#[gpui::test]
fn keyboard_enter_activates_without_an_initial_keymap(cx: &mut gpui::TestAppContext) {
    check_keyboard_enter(cx, false);
}

#[gpui::test]
fn keyboard_enter_activates_with_the_held_modifier_snapshot(cx: &mut gpui::TestAppContext) {
    check_keyboard_enter(cx, true);
}

struct ParentHover {
    hovered: Rc<Cell<bool>>,
}

impl gpui::Render for ParentHover {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::prelude::*;

        let hovered = self.hovered.clone();
        gpui::div()
            .id("parent-hitbox")
            .size(px(100.))
            .on_hover(move |value, _, _| hovered.set(*value))
    }
}

#[gpui::test]
fn modal_parent_loses_hover_even_when_pointer_exit_is_filtered(cx: &mut gpui::TestAppContext) {
    let caps = wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer;
    let mut globals = required_non_seat_globals();
    globals.push(seat_global(1, 9, caps));
    let (compositor, mut event_loop, connection) = attach_mock(globals).expect("attach");
    let hovered = Rc::new(Cell::new(false));
    let parent = cx.add_window(|_, _| ParentHover {
        hovered: hovered.clone(),
    });
    let child = cx.add_window(|_, _| gpui::Empty);
    let (platform_parent, wayland_parent) =
        open_mock_toplevel(&connection, parent.into(), WindowKind::Normal);
    let surface = wayland_parent.surface().id().protocol_id();
    let native = cx
        .platform()
        .window(parent.into())
        .expect("open simulated window");
    platform_parent.on_hover_status_change(Box::new({
        let native = native.clone();
        move |hovered| native.simulate_hover_status_change(hovered)
    }));
    let inputs = Rc::new(Cell::new(0));
    platform_parent.on_input(Box::new({
        let inputs = inputs.clone();
        let native = native;
        move |input| {
            inputs.update(|count| count + 1);
            native.simulate_input(input);
            Default::default()
        }
    }));

    send_keyboard_enter(&compositor, surface);
    sync_and_pump(&connection, &mut event_loop);
    let (platform_child, _) = open_mock_toplevel(&connection, child.into(), WindowKind::Dialog);
    assert!(wayland_parent.is_blocked());
    let repaint = |cx: &mut gpui::TestAppContext| {
        parent.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked_with_frame();
    };
    compositor.send_device_event(
        1,
        SeatDevice::Pointer,
        wl_pointer::EVT_ENTER_OPCODE,
        &[4, surface, 0, 0],
    );
    sync_and_pump(&connection, &mut event_loop);
    repaint(cx);
    assert!(
        hovered.get(),
        "the parent hitbox is hovered before the pointer leaves"
    );

    compositor.send_device_event(
        1,
        SeatDevice::Pointer,
        wl_pointer::EVT_LEAVE_OPCODE,
        &[5, surface],
    );
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(
        inputs.get(),
        0,
        "the modal child blocks synthesized movement and pointer exit"
    );
    repaint(cx);
    repaint(cx);
    assert!(
        !hovered.get(),
        "a repaint must not hit-test the departed pointer"
    );

    drop(platform_child);
    assert!(!wayland_parent.is_blocked());
    repaint(cx);
    assert!(
        !hovered.get(),
        "dismissing the dialog must not restore stale hover"
    );
}
