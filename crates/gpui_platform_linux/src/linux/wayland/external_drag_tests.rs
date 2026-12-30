//! End-to-end Wayland protocol tests for outbound external drag lifecycle
//! (compliant drop, VLC/XWayland wedged drop timeout and immediate retry,
//! silent compositor grab loss recovery, and window/cancel cleanup) over a
//! mock compositor on `UnixStream::pair()`.

use super::*;
use gpui::{
    MimePayload, MimeRepresentation, NativeDragAction, NativeDragActions, NativeDragEvent,
    NativeDragPayload, NativeDragPhase, SelectionIntent,
};
use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    os::{
        fd::{AsRawFd as _, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_display, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1;
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3;
use wayland_protocols::xdg::shell::client::xdg_wm_base;

const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Debug, PartialEq, Eq)]
enum WireEvent {
    StartDrag { source: u32, serial: u32 },
    DestroyDataSource(u32),
}

#[derive(Clone, Debug, Default)]
struct DragTrace {
    events: Vec<WireEvent>,
    offered_mimes: HashMap<u32, Vec<String>>,
}

impl DragTrace {
    fn started_sources(&self) -> Vec<u32> {
        self.events
            .iter()
            .filter_map(|event| match event {
                WireEvent::StartDrag { source, .. } => Some(*source),
                _ => None,
            })
            .collect()
    }

    fn destroy_count(&self, source: u32) -> usize {
        self.events
            .iter()
            .filter(|event| **event == WireEvent::DestroyDataSource(source))
            .count()
    }

    fn offered_mimes(&self, source: u32) -> Vec<String> {
        self.offered_mimes.get(&source).cloned().unwrap_or_default()
    }
}

enum DragCommand {
    SendPointerEvent {
        opcode: u16,
        args: Vec<u32>,
        ack: mpsc::Sender<()>,
    },
    SendKeyboardEvent {
        opcode: u16,
        args: Vec<u32>,
        ack: mpsc::Sender<()>,
    },
    SendDataDeviceOwnEnter {
        offer_oid: u32,
        serial: u32,
        surface_oid: u32,
        mimes: Vec<String>,
        ack: mpsc::Sender<()>,
    },
    SendDataSourceEvent {
        source_oid: u32,
        opcode: u16,
        args: Vec<u32>,
        ack: mpsc::Sender<()>,
    },
    SendDataSourceSend {
        source_oid: u32,
        mime: String,
        fd: OwnedFd,
        ack: mpsc::Sender<()>,
    },
    Snapshot(mpsc::Sender<DragTrace>),
    Stop,
}

struct DragMockCompositor {
    commands: mpsc::Sender<DragCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

impl DragMockCompositor {
    fn start() -> (Self, UnixStream) {
        let (client_stream, server_stream) = UnixStream::pair().expect("UnixStream::pair");
        server_stream
            .set_read_timeout(Some(Duration::from_millis(5)))
            .expect("set_read_timeout");
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || run_drag_compositor(server_stream, rx));
        (
            Self {
                commands: tx,
                thread: Some(thread),
            },
            client_stream,
        )
    }

    fn send_pointer(&self, opcode: u16, args: &[u32]) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(DragCommand::SendPointerEvent {
                opcode,
                args: args.to_vec(),
                ack: ack_tx,
            })
            .expect("send pointer command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("pointer ack");
    }

    fn send_keyboard(&self, opcode: u16, args: &[u32]) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(DragCommand::SendKeyboardEvent {
                opcode,
                args: args.to_vec(),
                ack: ack_tx,
            })
            .expect("send keyboard command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("keyboard ack");
    }

    fn send_data_device_own_enter(
        &self,
        offer_oid: u32,
        serial: u32,
        surface_oid: u32,
        mimes: Vec<String>,
    ) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(DragCommand::SendDataDeviceOwnEnter {
                offer_oid,
                serial,
                surface_oid,
                mimes,
                ack: ack_tx,
            })
            .expect("send own enter command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("own enter ack");
    }

    fn send_source(&self, source_oid: u32, opcode: u16, args: &[u32]) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(DragCommand::SendDataSourceEvent {
                source_oid,
                opcode,
                args: args.to_vec(),
                ack: ack_tx,
            })
            .expect("send data source command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("data source ack");
    }

    fn send_source_send(&self, source_oid: u32, mime: &str, fd: OwnedFd) {
        let (ack_tx, ack_rx) = mpsc::channel();
        self.commands
            .send(DragCommand::SendDataSourceSend {
                source_oid,
                mime: mime.to_owned(),
                fd,
                ack: ack_tx,
            })
            .expect("send data source send command");
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("data source send ack");
    }

    fn snapshot(&self) -> DragTrace {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(DragCommand::Snapshot(tx))
            .expect("snapshot command");
        rx.recv_timeout(Duration::from_secs(5))
            .expect("snapshot reply")
    }
}

impl Drop for DragMockCompositor {
    fn drop(&mut self) {
        let _ = self.commands.send(DragCommand::Stop);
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

fn encode_global(registry_id: u32, name: u32, interface: &str, version: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&name.to_ne_bytes());
    push_wl_string(&mut payload, interface);
    payload.extend_from_slice(&version.to_ne_bytes());
    let mut msg = Vec::new();
    push_message(
        &mut msg,
        registry_id,
        wl_registry::EVT_GLOBAL_OPCODE,
        &payload,
    );
    msg
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().expect("u32"))
}

fn send_msg_with_fd(stream: &UnixStream, data: &[u8], fd: RawFd) -> std::io::Result<()> {
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        assert!(!cmsg.is_null());
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd as *const RawFd as *const u8,
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );
        let sent = libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL);
        if sent < 0 {
            return Err(std::io::Error::last_os_error());
        }
        assert_eq!(sent as usize, data.len());
    }
    Ok(())
}

fn recv_chunk_with_fds(
    stream: &UnixStream,
    buf: &mut [u8],
) -> std::io::Result<(usize, Vec<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let cmsg_space =
        unsafe { libc::CMSG_SPACE((std::mem::size_of::<RawFd>() * 8) as u32) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;

    let received = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let count = data_len / std::mem::size_of::<RawFd>();
                let ptr = libc::CMSG_DATA(cmsg) as *const RawFd;
                for i in 0..count {
                    let raw = std::ptr::read_unaligned(ptr.add(i));
                    fds.push(OwnedFd::from_raw_fd(raw));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok((received as usize, fds))
}

fn read_wl_string(payload: &[u8], offset: usize) -> String {
    let str_len = read_u32(payload, offset) as usize;
    let end = offset + 4 + str_len.saturating_sub(1);
    std::str::from_utf8(&payload[offset + 4..end])
        .unwrap_or_default()
        .to_owned()
}

fn run_drag_compositor(mut stream: UnixStream, commands: mpsc::Receiver<DragCommand>) {
    let globals: Vec<(u32, &'static str, u32)> = vec![
        (1, "wl_seat", 9),
        (
            10,
            "wl_compositor",
            wl_compositor::WlCompositor::interface().version.min(5),
        ),
        (11, "wl_shm", wl_shm::WlShm::interface().version),
        (
            12,
            "xdg_wm_base",
            xdg_wm_base::XdgWmBase::interface().version.min(5),
        ),
        (13, "wl_data_device_manager", WL_DATA_DEVICE_MANAGER_VERSION),
        (
            15,
            "wp_cursor_shape_manager_v1",
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1::interface().version,
        ),
        (
            16,
            "zwp_pointer_gestures_v1",
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1::interface().version,
        ),
        (
            17,
            "zwp_text_input_manager_v3",
            zwp_text_input_manager_v3::ZwpTextInputManagerV3::interface().version,
        ),
    ];

    let mut registry_ids: Vec<u32> = Vec::new();
    let mut seat_oid: Option<u32> = None;
    let mut pointer_oid: Option<u32> = None;
    let mut keyboard_oid: Option<u32> = None;
    let mut data_device_manager_oid: Option<u32> = None;
    let mut data_device_oid: Option<u32> = None;
    let mut data_sources: HashMap<u32, ()> = HashMap::new();
    let mut trace = DragTrace::default();
    let mut read_buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                DragCommand::SendPointerEvent { opcode, args, ack } => {
                    let oid = pointer_oid.expect("wl_pointer bound");
                    let payload: Vec<_> = args.into_iter().flat_map(u32::to_ne_bytes).collect();
                    let mut msg = Vec::new();
                    push_message(&mut msg, oid, opcode, &payload);
                    stream.write_all(&msg).expect("write pointer event");
                    stream.flush().expect("flush pointer event");
                    let _ = ack.send(());
                }
                DragCommand::SendKeyboardEvent { opcode, args, ack } => {
                    let oid = keyboard_oid.expect("wl_keyboard bound");
                    let payload: Vec<_> = args.into_iter().flat_map(u32::to_ne_bytes).collect();
                    let mut msg = Vec::new();
                    push_message(&mut msg, oid, opcode, &payload);
                    stream.write_all(&msg).expect("write keyboard event");
                    stream.flush().expect("flush keyboard event");
                    let _ = ack.send(());
                }
                DragCommand::SendDataDeviceOwnEnter {
                    offer_oid,
                    serial,
                    surface_oid,
                    mimes,
                    ack,
                } => {
                    let device_oid = data_device_oid.expect("wl_data_device bound");
                    let mut msg = Vec::new();
                    push_message(
                        &mut msg,
                        device_oid,
                        wl_data_device::EVT_DATA_OFFER_OPCODE,
                        &offer_oid.to_ne_bytes(),
                    );
                    for mime in &mimes {
                        let mut offer_payload = Vec::new();
                        push_wl_string(&mut offer_payload, mime);
                        push_message(
                            &mut msg,
                            offer_oid,
                            wl_data_offer::EVT_OFFER_OPCODE,
                            &offer_payload,
                        );
                    }
                    push_message(
                        &mut msg,
                        offer_oid,
                        wl_data_offer::EVT_SOURCE_ACTIONS_OPCODE,
                        &DndAction::Copy.bits().to_ne_bytes(),
                    );
                    let enter_args: Vec<u8> = [serial, surface_oid, 10 << 8, 10 << 8, offer_oid]
                        .into_iter()
                        .flat_map(u32::to_ne_bytes)
                        .collect();
                    push_message(
                        &mut msg,
                        device_oid,
                        wl_data_device::EVT_ENTER_OPCODE,
                        &enter_args,
                    );
                    stream.write_all(&msg).expect("write own enter events");
                    stream.flush().expect("flush own enter events");
                    let _ = ack.send(());
                }
                DragCommand::SendDataSourceEvent {
                    source_oid,
                    opcode,
                    args,
                    ack,
                } => {
                    let payload: Vec<_> = args.into_iter().flat_map(u32::to_ne_bytes).collect();
                    let mut msg = Vec::new();
                    push_message(&mut msg, source_oid, opcode, &payload);
                    stream.write_all(&msg).expect("write source event");
                    stream.flush().expect("flush source event");
                    let _ = ack.send(());
                }
                DragCommand::SendDataSourceSend {
                    source_oid,
                    mime,
                    fd,
                    ack,
                } => {
                    let mut payload = Vec::new();
                    push_wl_string(&mut payload, &mime);
                    let mut msg = Vec::new();
                    push_message(
                        &mut msg,
                        source_oid,
                        wl_data_source::EVT_SEND_OPCODE,
                        &payload,
                    );
                    send_msg_with_fd(&stream, &msg, fd.as_raw_fd())
                        .expect("send wl_data_source.send with fd");
                    drop(fd);
                    let _ = ack.send(());
                }
                DragCommand::Snapshot(reply) => {
                    let _ = reply.send(trace.clone());
                }
                DragCommand::Stop => return,
            }
        }

        match recv_chunk_with_fds(&stream, &mut chunk) {
            Ok((0, _)) => return,
            Ok((n, fds)) => {
                read_buf.extend_from_slice(&chunk[..n]);
                for fd in fds {
                    let mut file = File::from(fd);
                    let _ = file.write_all(b"file:///tmp/own-drop\r\n");
                }
            }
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
                        push_message(
                            &mut out,
                            callback_id,
                            wl_callback::EVT_DONE_OPCODE,
                            &0u32.to_ne_bytes(),
                        );
                        push_message(
                            &mut out,
                            1,
                            wl_display::EVT_DELETE_ID_OPCODE,
                            &callback_id.to_ne_bytes(),
                        );
                    }
                    wl_display::REQ_GET_REGISTRY_OPCODE => {
                        let registry_id = read_u32(payload, 0);
                        registry_ids.push(registry_id);
                        for &(name, iface, version) in &globals {
                            out.extend_from_slice(&encode_global(
                                registry_id,
                                name,
                                iface,
                                version,
                            ));
                        }
                    }
                    _ => {}
                }
            } else if registry_ids.contains(&object_id) && opcode == wl_registry::REQ_BIND_OPCODE {
                let str_len = read_u32(payload, 4) as usize;
                let iface = std::str::from_utf8(&payload[8..8 + str_len.saturating_sub(1)])
                    .unwrap_or_default();
                let padded = (str_len + 3) & !3;
                let new_id = read_u32(payload, 12 + padded);
                match iface {
                    "wl_seat" => {
                        seat_oid = Some(new_id);
                        let caps =
                            (wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard).bits();
                        push_message(
                            &mut out,
                            new_id,
                            wl_seat::EVT_CAPABILITIES_OPCODE,
                            &caps.to_ne_bytes(),
                        );
                    }
                    "wl_data_device_manager" => {
                        data_device_manager_oid = Some(new_id);
                    }
                    _ => {}
                }
            } else if seat_oid == Some(object_id) {
                match opcode {
                    wl_seat::REQ_GET_POINTER_OPCODE => {
                        pointer_oid = Some(read_u32(payload, 0));
                    }
                    wl_seat::REQ_GET_KEYBOARD_OPCODE => {
                        keyboard_oid = Some(read_u32(payload, 0));
                    }
                    _ => {}
                }
            } else if data_device_manager_oid == Some(object_id) {
                match opcode {
                    wl_data_device_manager::REQ_CREATE_DATA_SOURCE_OPCODE => {
                        let new_id = read_u32(payload, 0);
                        data_sources.insert(new_id, ());
                    }
                    wl_data_device_manager::REQ_GET_DATA_DEVICE_OPCODE => {
                        data_device_oid = Some(read_u32(payload, 0));
                    }
                    _ => {}
                }
            } else if data_device_oid == Some(object_id) {
                if opcode == wl_data_device::REQ_START_DRAG_OPCODE {
                    let source = read_u32(payload, 0);
                    let serial = read_u32(payload, 12);
                    trace.events.push(WireEvent::StartDrag { source, serial });
                }
            } else if data_sources.contains_key(&object_id) {
                match opcode {
                    wl_data_source::REQ_OFFER_OPCODE => {
                        let mime = read_wl_string(payload, 0);
                        trace.offered_mimes.entry(object_id).or_default().push(mime);
                    }
                    wl_data_source::REQ_DESTROY_OPCODE => {
                        data_sources.remove(&object_id);
                        trace.events.push(WireEvent::DestroyDataSource(object_id));
                        push_message(
                            &mut out,
                            1,
                            wl_display::EVT_DELETE_ID_OPCODE,
                            &object_id.to_ne_bytes(),
                        );
                    }
                    _ => {}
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

fn sync_and_pump(connection: &WaylandConnection, event_loop: &mut calloop::EventLoop<'static, ()>) {
    let (conn, qh) = {
        let state = connection.0.borrow();
        (state.clipboard.connection.clone(), state.globals.qh.clone())
    };
    for _ in 0..3 {
        let done = Arc::new(AtomicBool::new(false));
        conn.display().sync(&qh, done.clone());
        let _ = conn.flush();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done.load(Ordering::Acquire) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "mock compositor did not answer sync");
            event_loop
                .dispatch(Some(remaining), &mut ())
                .expect("dispatch event loop");
        }
    }
    // Pump any queued foreground executor tasks (e.g. `notify_drag`).
    for _ in 0..3 {
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch idle tasks");
    }
}

fn setup_drag_fixture(
    cx: &mut gpui::TestAppContext,
) -> (
    DragMockCompositor,
    calloop::EventLoop<'static, ()>,
    WaylandConnection,
    Box<dyn PlatformWindow>,
    u32,
    Rc<RefCell<Vec<NativeDragEvent>>>,
    Rc<RefCell<Vec<PlatformInput>>>,
) {
    let (compositor, stream) = DragMockCompositor::start();
    let mut event_loop = calloop::EventLoop::<()>::try_new().expect("EventLoop::try_new");
    let (common, main_rx, power_rx) = LinuxCommon::new(event_loop.get_signal());
    let common = Rc::new(RefCell::new(common));
    LinuxCommon::register_sources(&common, &event_loop.handle(), main_rx, power_rx)
        .expect("register LinuxCommon sources");

    let drag_events = Rc::new(RefCell::new(Vec::new()));
    common.borrow_mut().callbacks.native_drag = Some(Box::new({
        let drag_events = drag_events.clone();
        move |event| drag_events.borrow_mut().push(event)
    }));

    let environment = GraphicalEnvironment::default();
    let connection = WaylandConnection::attach(
        event_loop.handle(),
        common,
        &environment,
        Some(stream),
        None,
    )
    .expect("attach mock WaylandConnection");
    sync_and_pump(&connection, &mut event_loop);

    let window_handle = cx.add_window(|_, _| gpui::Empty);
    let platform_window = connection
        .open_window(
            window_handle.into(),
            WindowParams {
                window_bounds: gpui::WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(300.), px(200.)),
                )),
                titlebar: Some(gpui::TitlebarOptions::default()),
                kind: WindowKind::Normal,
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
        .expect("open mock window");
    let surface_oid = connection
        .0
        .borrow()
        .windows
        .values()
        .find(|window| window.handle() == window_handle.into())
        .expect("registered window")
        .surface()
        .id()
        .protocol_id();

    let inputs = Rc::new(RefCell::new(Vec::new()));
    platform_window.on_input(Box::new({
        let inputs = inputs.clone();
        move |input| {
            inputs.borrow_mut().push(input);
            Default::default()
        }
    }));

    sync_and_pump(&connection, &mut event_loop);
    (
        compositor,
        event_loop,
        connection,
        platform_window,
        surface_oid,
        drag_events,
        inputs,
    )
}

fn drag_payload(source_id: u64, uri: &str, action: NativeDragAction) -> ExternalDragPayload {
    let actions = match action {
        NativeDragAction::Copy => NativeDragActions {
            copy: true,
            move_: false,
            preferred: NativeDragAction::Copy,
        },
        NativeDragAction::Move => NativeDragActions {
            copy: false,
            move_: true,
            preferred: NativeDragAction::Move,
        },
    };
    ExternalDragPayload::Mime(NativeDragPayload {
        data: MimePayload::new(
            [MimeRepresentation::new(
                "text/uri-list",
                format!("{uri}\r\n").into_bytes(),
            )],
            SelectionIntent::Copy,
        ),
        actions,
        source_id,
    })
}

fn focus_and_press(
    compositor: &DragMockCompositor,
    connection: &WaylandConnection,
    event_loop: &mut calloop::EventLoop<'static, ()>,
    surface_oid: u32,
    enter_serial: u32,
    press_serial: u32,
) {
    compositor.send_pointer(
        wl_pointer::EVT_ENTER_OPCODE,
        &[enter_serial, surface_oid, 10 << 8, 10 << 8],
    );
    compositor.send_pointer(
        wl_pointer::EVT_BUTTON_OPCODE,
        &[press_serial, 1, BTN_LEFT, 1],
    );
    sync_and_pump(connection, event_loop);
}

fn count_ended_events(inputs: &Rc<RefCell<Vec<PlatformInput>>>) -> usize {
    inputs
        .borrow()
        .iter()
        .filter(|input| matches!(input, PlatformInput::FileDrop(FileDropEvent::Ended)))
        .count()
}

#[gpui::test]
fn normal_drop_serves_post_drop_send_then_destroys_once_on_finished(cx: &mut gpui::TestAppContext) {
    let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
        setup_drag_fixture(cx);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);

    assert!(platform_window.start_external_drag(&drag_payload(
        101,
        "file:///tmp/normal-drop",
        NativeDragAction::Copy,
    )));
    sync_and_pump(&connection, &mut event_loop);
    let source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("started source");

    // Target accepts drop: compositor sends Action + DndDropPerformed.
    compositor.send_source(
        source,
        wl_data_source::EVT_ACTION_OPCODE,
        &[DndAction::Copy.bits()],
    );
    compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(source),
        0,
        "compliant target must still be able to receive data after DndDropPerformed"
    );
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "FileDropEvent::Ended must clear gpui platform_drag right after drop"
    );
    assert!(
        platform_window.can_start_external_drag(),
        "post-drop finishing source must not block starting another drag"
    );

    // Compliant target requests payload via wl_data_offer::receive AFTER DndDropPerformed.
    let (mut reader, writer) = UnixStream::pair().expect("pipe pair");
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    compositor.send_source_send(source, "text/uri-list", OwnedFd::from(writer));
    sync_and_pump(&connection, &mut event_loop);

    let mut received = String::new();
    reader
        .read_to_string(&mut received)
        .expect("read post-drop Send payload");
    assert_eq!(received, "file:///tmp/normal-drop\r\n");

    // Target finishes cleanly.
    compositor.send_source(source, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(source),
        1,
        "source must be destroyed exactly once on DndFinished"
    );
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "DndFinished must not emit a duplicate FileDropEvent::Ended"
    );
    let phases: Vec<_> = drag_events.borrow().iter().map(|e| e.phase).collect();
    assert_eq!(
        phases,
        vec![
            NativeDragPhase::Action,
            NativeDragPhase::Dropped,
            NativeDragPhase::Finished,
        ]
    );
}

#[gpui::test]
fn wedged_drop_without_finish_reclaims_source_on_timeout_as_cancelled(
    cx: &mut gpui::TestAppContext,
) {
    let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
        setup_drag_fixture(cx);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);

    assert!(platform_window.start_external_drag(&drag_payload(
        202,
        "file:///tmp/vlc-timeout.mp4",
        NativeDragAction::Move,
    )));
    sync_and_pump(&connection, &mut event_loop);
    let source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("started source");

    // Simulate VLC/XWayland: DndDropPerformed arrives, then silence forever.
    compositor.send_source(
        source,
        wl_data_source::EVT_ACTION_OPCODE,
        &[DndAction::Move.bits()],
    );
    compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(compositor.snapshot().destroy_count(source), 0);
    assert_eq!(count_ended_events(&inputs), 1);

    // Wait for the bounded finish timeout to expire and flush the destroy request.
    let deadline = Instant::now() + Duration::from_secs(6);
    while compositor.snapshot().destroy_count(source) == 0 && Instant::now() < deadline {
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut ())
            .expect("dispatch timer");
    }
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(source),
        1,
        "wedged post-drop source must be destroyed once when the finish timer expires"
    );
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "timeout expiry must not emit a duplicate FileDropEvent::Ended"
    );
    let events = drag_events.borrow().clone();
    assert_eq!(
        events,
        vec![
            NativeDragEvent {
                source_id: 202,
                action: Some(NativeDragAction::Move),
                phase: NativeDragPhase::Action,
            },
            NativeDragEvent {
                source_id: 202,
                action: Some(NativeDragAction::Move),
                phase: NativeDragPhase::Dropped,
            },
            NativeDragEvent {
                source_id: 202,
                action: Some(NativeDragAction::Move),
                phase: NativeDragPhase::Cancelled,
            },
        ],
        "unconfirmed timed-out drop must report Cancelled, never Finished"
    );

    // Late Send after timeout must observe cancel = true and close the pipe without data.
    let (mut reader, writer) = UnixStream::pair().expect("pipe pair");
    reader
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set read timeout");
    compositor.send_source_send(source, "text/uri-list", OwnedFd::from(writer));
    sync_and_pump(&connection, &mut event_loop);
    let mut late_bytes = Vec::new();
    let _ = reader.read_to_end(&mut late_bytes);
    assert!(
        late_bytes.is_empty(),
        "timed-out source must cancel sends and write no bytes"
    );
}

#[gpui::test]
fn wedged_drop_immediate_second_drag_retires_stale_source_and_succeeds(
    cx: &mut gpui::TestAppContext,
) {
    let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
        setup_drag_fixture(cx);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);

    // Drag #1 to VLC: DndDropPerformed without DndFinished/Cancelled.
    assert!(platform_window.start_external_drag(&drag_payload(
        301,
        "file:///tmp/vlc-first.mp4",
        NativeDragAction::Copy,
    )));
    sync_and_pump(&connection, &mut event_loop);
    let first_source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("first source");

    compositor.send_pointer(wl_pointer::EVT_LEAVE_OPCODE, &[3, surface]);
    compositor.send_source(
        first_source,
        wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE,
        &[],
    );
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(count_ended_events(&inputs), 1);

    // Immediately return pointer and start drag #2 well inside the finish timeout.
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 4, 5);
    assert!(
        platform_window.start_external_drag(&drag_payload(
            302,
            "file:///tmp/vlc-second.mp4",
            NativeDragAction::Copy,
        )),
        "immediate second drag after wedged VLC drop must succeed"
    );
    sync_and_pump(&connection, &mut event_loop);

    let trace = compositor.snapshot();
    let started = trace.started_sources();
    assert_eq!(started.len(), 2);
    let second_source = started[1];
    assert_eq!(trace.destroy_count(first_source), 1);

    let first_destroy_pos = trace
        .events
        .iter()
        .position(|event| *event == WireEvent::DestroyDataSource(first_source))
        .expect("first source destroyed");
    let second_start_pos = trace
        .events
        .iter()
        .position(|event| matches!(event, WireEvent::StartDrag { source, .. } if *source == second_source))
        .expect("second drag started");
    assert!(
        first_destroy_pos < second_start_pos,
        "stale finishing source must be destroyed before starting the new drag"
    );
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "retiring stale source for drag #2 must not emit duplicate Ended"
    );

    // Drag #2 completes normally.
    compositor.send_source(
        second_source,
        wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE,
        &[],
    );
    compositor.send_source(second_source, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(compositor.snapshot().destroy_count(second_source), 1);
    assert_eq!(count_ended_events(&inputs), 2);
    let events = drag_events.borrow().clone();
    assert_eq!(
        events,
        vec![
            NativeDragEvent {
                source_id: 301,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Dropped,
            },
            NativeDragEvent {
                source_id: 301,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Cancelled,
            },
            NativeDragEvent {
                source_id: 302,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Dropped,
            },
            NativeDragEvent {
                source_id: 302,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Finished,
            },
        ]
    );
}

#[gpui::test]
fn silent_grab_loss_recovers_on_enter_and_fresh_press_without_breaking_leave_motion_release(
    cx: &mut gpui::TestAppContext,
) {
    let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
        setup_drag_fixture(cx);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);

    // Start drag #1.
    assert!(platform_window.start_external_drag(&drag_payload(
        401,
        "file:///tmp/grab-loss-1",
        NativeDragAction::Copy,
    )));
    sync_and_pump(&connection, &mut event_loop);
    let first_source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("first source");

    // Motion, Button Released (take_back race), and Leave must NOT prematurely cancel drag #1.
    inputs.borrow_mut().clear();
    compositor.send_pointer(wl_pointer::EVT_MOTION_OPCODE, &[10, 20 << 8, 20 << 8]);
    compositor.send_pointer(wl_pointer::EVT_BUTTON_OPCODE, &[3, 11, BTN_LEFT, 0]);
    compositor.send_pointer(wl_pointer::EVT_LEAVE_OPCODE, &[4, surface]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(first_source),
        0,
        "Motion, Button Released, and Leave must never cancel an active drag"
    );
    assert!(
        drag_events.borrow().is_empty(),
        "no cancel notification on Motion/Released/Leave"
    );
    assert!(
        inputs
            .borrow()
            .iter()
            .any(|input| matches!(input, PlatformInput::MouseUp(_))),
        "Button Released must still reach the window"
    );
    assert_eq!(count_ended_events(&inputs), 0);

    // Silent grab loss #1: wl_pointer::Enter returns with no DndDropPerformed/Cancelled.
    inputs.borrow_mut().clear();
    compositor.send_pointer(
        wl_pointer::EVT_ENTER_OPCODE,
        &[5, surface, 15 << 8, 15 << 8],
    );
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(first_source),
        1,
        "wl_pointer::Enter must destroy stale active drag source"
    );
    assert_eq!(count_ended_events(&inputs), 1);
    let ended_idx = inputs
        .borrow()
        .iter()
        .position(|input| matches!(input, PlatformInput::FileDrop(FileDropEvent::Ended)))
        .expect("Ended dispatched on Enter");
    let move_idx = inputs
        .borrow()
        .iter()
        .position(|input| matches!(input, PlatformInput::MouseMove(_)))
        .expect("MouseMove dispatched on Enter");
    assert!(
        ended_idx < move_idx,
        "FileDropEvent::Ended must be dispatched before MouseMove on Enter"
    );

    // New press starts drag #2 cleanly.
    compositor.send_pointer(wl_pointer::EVT_BUTTON_OPCODE, &[6, 12, BTN_LEFT, 1]);
    sync_and_pump(&connection, &mut event_loop);
    assert!(
        platform_window.start_external_drag(&drag_payload(
            402,
            "file:///tmp/grab-loss-2",
            NativeDragAction::Copy,
        )),
        "drag #2 must start cleanly after Enter recovered silent grab loss"
    );
    sync_and_pump(&connection, &mut event_loop);
    let second_source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("second source");

    // Silent grab loss #2: fresh wl_pointer::Button { Pressed } with new serial while active.
    inputs.borrow_mut().clear();
    compositor.send_pointer(wl_pointer::EVT_BUTTON_OPCODE, &[7, 13, BTN_LEFT, 1]);
    sync_and_pump(&connection, &mut event_loop);

    assert_eq!(
        compositor.snapshot().destroy_count(second_source),
        1,
        "fresh Button Pressed must destroy stale active drag source"
    );
    let ended_idx = inputs
        .borrow()
        .iter()
        .position(|input| matches!(input, PlatformInput::FileDrop(FileDropEvent::Ended)))
        .expect("Ended dispatched on fresh press");
    let down_idx = inputs
        .borrow()
        .iter()
        .position(|input| matches!(input, PlatformInput::MouseDown(_)))
        .expect("MouseDown dispatched on fresh press");
    assert!(
        ended_idx < down_idx,
        "FileDropEvent::Ended must be dispatched before MouseDown"
    );

    // Drag #3 starts immediately using the fresh press serial.
    assert!(
        platform_window.start_external_drag(&drag_payload(
            403,
            "file:///tmp/grab-loss-3",
            NativeDragAction::Copy,
        )),
        "drag #3 must start cleanly after fresh Button Pressed recovered silent grab loss"
    );
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().started_sources().len(), 3);
    assert_eq!(
        *drag_events.borrow(),
        vec![
            NativeDragEvent {
                source_id: 401,
                action: None,
                phase: NativeDragPhase::Cancelled,
            },
            NativeDragEvent {
                source_id: 402,
                action: None,
                phase: NativeDragPhase::Cancelled,
            },
        ]
    );
}

#[gpui::test]
fn cancel_external_drag_and_drop_window_clean_up_finishing_sources(cx: &mut gpui::TestAppContext) {
    // Subcase A: cancel_external_drag retires a wedged finishing source without duplicate Ended.
    {
        let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
            setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            501,
            "file:///tmp/cancel-finishing",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);
        let source = *compositor.snapshot().started_sources().last().unwrap();

        compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
        sync_and_pump(&connection, &mut event_loop);
        assert_eq!(compositor.snapshot().destroy_count(source), 0);
        assert_eq!(count_ended_events(&inputs), 1);

        assert!(platform_window.cancel_external_drag());
        assert!(
            !platform_window.cancel_external_drag(),
            "second cancel_external_drag must be a no-op"
        );
        sync_and_pump(&connection, &mut event_loop);
        assert_eq!(compositor.snapshot().destroy_count(source), 1);
        assert_eq!(
            count_ended_events(&inputs),
            1,
            "cancel on already-ended finishing drag must not emit duplicate Ended"
        );
        assert_eq!(
            *drag_events.borrow(),
            vec![
                NativeDragEvent {
                    source_id: 501,
                    action: Some(NativeDragAction::Copy),
                    phase: NativeDragPhase::Dropped,
                },
                NativeDragEvent {
                    source_id: 501,
                    action: Some(NativeDragAction::Copy),
                    phase: NativeDragPhase::Cancelled,
                },
            ]
        );
    }

    // Subcase B: closing the window destroys any finishing drag sources belonging to it.
    {
        let (
            compositor,
            mut event_loop,
            connection,
            platform_window,
            surface,
            drag_events,
            _inputs,
        ) = setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            502,
            "file:///tmp/drop-window-finishing",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);
        let source = *compositor.snapshot().started_sources().last().unwrap();

        compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
        sync_and_pump(&connection, &mut event_loop);
        assert_eq!(compositor.snapshot().destroy_count(source), 0);

        drop(platform_window);
        sync_and_pump(&connection, &mut event_loop);
        assert_eq!(compositor.snapshot().destroy_count(source), 1);
        assert_eq!(
            *drag_events.borrow(),
            vec![
                NativeDragEvent {
                    source_id: 502,
                    action: Some(NativeDragAction::Copy),
                    phase: NativeDragPhase::Dropped,
                },
                NativeDragEvent {
                    source_id: 502,
                    action: Some(NativeDragAction::Copy),
                    phase: NativeDragPhase::Cancelled,
                },
            ]
        );
    }
}

fn shrink_socket_buffers(reader: &UnixStream, writer: &UnixStream) {
    let buf_size: libc::c_int = 4096;
    unsafe {
        assert_eq!(
            libc::setsockopt(
                writer.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &buf_size as *const _ as *const libc::c_void,
                std::mem::size_of_val(&buf_size) as libc::socklen_t,
            ),
            0,
            "shrink SO_SNDBUF"
        );
        assert_eq!(
            libc::setsockopt(
                reader.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &buf_size as *const _ as *const libc::c_void,
                std::mem::size_of_val(&buf_size) as libc::socklen_t,
            ),
            0,
            "shrink SO_RCVBUF"
        );
    }
}

#[gpui::test]
fn new_drag_preserves_in_flight_compliant_transfer_and_second_receive(
    cx: &mut gpui::TestAppContext,
) {
    let (compositor, mut event_loop, connection, platform_window, surface, drag_events, inputs) =
        setup_drag_fixture(cx);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);

    // Build a multi-megabyte URI list plus a second MIME representation.
    let mut expected_uris = Vec::with_capacity(4 * 1024 * 1024 + 128);
    let mut idx = 0usize;
    while expected_uris.len() < 4 * 1024 * 1024 {
        expected_uris.extend_from_slice(
            format!("file:///tmp/large-transfer-item-{idx:06}.bin\r\n").as_bytes(),
        );
        idx += 1;
    }
    let expected_plain = b"/tmp/large-transfer-second-receive-ok\n".to_vec();
    let payload_one = ExternalDragPayload::Mime(NativeDragPayload {
        data: MimePayload::new(
            [
                MimeRepresentation::new("text/uri-list", expected_uris.clone()),
                MimeRepresentation::new("text/plain;charset=utf-8", expected_plain.clone()),
            ],
            SelectionIntent::Copy,
        ),
        actions: NativeDragActions {
            copy: true,
            move_: false,
            preferred: NativeDragAction::Copy,
        },
        source_id: 601,
    });

    assert!(platform_window.start_external_drag(&payload_one));
    sync_and_pump(&connection, &mut event_loop);
    let first_source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("first source");

    compositor.send_source(
        first_source,
        wl_data_source::EVT_ACTION_OPCODE,
        &[DndAction::Copy.bits()],
    );
    compositor.send_source(
        first_source,
        wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE,
        &[],
    );
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().destroy_count(first_source), 0);
    assert_eq!(count_ended_events(&inputs), 1);

    // Target requests the large URI list over a small-buffered socket.
    let (mut reader, writer) = UnixStream::pair().expect("pipe pair");
    shrink_socket_buffers(&reader, &writer);
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    compositor.send_source_send(first_source, "text/uri-list", OwnedFd::from(writer));
    sync_and_pump(&connection, &mut event_loop);

    // Read a prefix to prove the background writer has started, then pause draining.
    let mut received = vec![0u8; 4096];
    reader
        .read_exact(&mut received)
        .expect("read prefix from active transfer");

    // Start a second drag while the first transfer is actively draining mid-stream.
    compositor.send_pointer(wl_pointer::EVT_LEAVE_OPCODE, &[3, surface]);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 4, 5);
    assert!(
        platform_window.start_external_drag(&drag_payload(
            602,
            "file:///tmp/second-drag-while-reading",
            NativeDragAction::Copy,
        )),
        "second drag must succeed while first compliant transfer is still draining"
    );
    sync_and_pump(&connection, &mut event_loop);

    let trace = compositor.snapshot();
    assert_eq!(trace.started_sources().len(), 2);
    let second_source = trace.started_sources()[1];

    // Immediately resume reading the first transfer and verify every single byte arrived intact.
    reader
        .read_to_end(&mut received)
        .expect("read remainder of first transfer");
    assert_eq!(
        received.len(),
        expected_uris.len(),
        "active transfer must not be truncated by starting a second drag"
    );
    assert_eq!(received, expected_uris);
    assert_eq!(
        trace.destroy_count(first_source),
        0,
        "new drag must not destroy an actively transferring finishing source"
    );

    // Wayland permits a second receive on the same dropped source before DndFinished.
    let (mut reader2, writer2) = UnixStream::pair().expect("second pipe pair");
    reader2
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set second read timeout");
    compositor.send_source_send(
        first_source,
        "text/plain;charset=utf-8",
        OwnedFd::from(writer2),
    );
    sync_and_pump(&connection, &mut event_loop);

    let mut received_plain = Vec::new();
    reader2
        .read_to_end(&mut received_plain)
        .expect("read second receive payload");
    assert_eq!(
        received_plain, expected_plain,
        "second receive before DndFinished must deliver full representation"
    );

    // First target finishes cleanly without disturbing the active second drag.
    compositor.send_source(first_source, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().destroy_count(first_source), 1);
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "finishing first source while second drag is active must not emit Ended"
    );

    // Second drag completes normally.
    compositor.send_source(
        second_source,
        wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE,
        &[],
    );
    compositor.send_source(second_source, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().destroy_count(second_source), 1);
    assert_eq!(count_ended_events(&inputs), 2);
    assert_eq!(
        *drag_events.borrow(),
        vec![
            NativeDragEvent {
                source_id: 601,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Action,
            },
            NativeDragEvent {
                source_id: 601,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Dropped,
            },
            NativeDragEvent {
                source_id: 601,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Finished,
            },
            NativeDragEvent {
                source_id: 602,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Dropped,
            },
            NativeDragEvent {
                source_id: 602,
                action: Some(NativeDragAction::Copy),
                phase: NativeDragPhase::Finished,
            },
        ]
    );
}

#[gpui::test]
fn modal_blocked_source_delivers_drag_ended_once_and_clears_platform_drag(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{AppContext as _, Empty, FileDragPaths};

    let (compositor, mut event_loop, connection, platform_window, surface, _drag_events, inputs) =
        setup_drag_fixture(cx);

    let gpui_window_handle = connection
        .0
        .borrow()
        .windows
        .values()
        .find(|w| w.surface().id().protocol_id() == surface)
        .expect("source window")
        .handle();
    let native = cx
        .platform()
        .window(gpui_window_handle)
        .expect("test platform window");
    native.set_start_external_drag_result(true);

    // Forward Wayland inputs to GPUI's test window as well as recording them.
    platform_window.on_input(Box::new({
        let inputs = inputs.clone();
        let native = native.clone();
        move |input| {
            inputs.borrow_mut().push(input.clone());
            native.simulate_input(input);
            Default::default()
        }
    }));

    // Give source window keyboard + pointer focus and start a platform-owned drag.
    compositor.send_keyboard(wl_keyboard::EVT_ENTER_OPCODE, &[1, surface, 0]);
    focus_and_press(&compositor, &connection, &mut event_loop, surface, 2, 3);
    cx.update_window(gpui_window_handle, |_, window, cx| {
        let view = cx.new(|_| Empty);
        cx.start_drag(
            (),
            view,
            Point::default(),
            Some(Box::new(|_, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new([(
                    std::path::PathBuf::from("/tmp/modal-blocked-drag"),
                    false,
                )])))
            })),
        );
        assert!(window.start_keyboard_external_drag(cx));
    })
    .expect("start gpui platform drag");
    assert!(platform_window.start_external_drag(&drag_payload(
        701,
        "file:///tmp/modal-blocked-drag",
        NativeDragAction::Copy,
    )));
    sync_and_pump(&connection, &mut event_loop);
    let source = *compositor
        .snapshot()
        .started_sources()
        .last()
        .expect("started source");

    // Attach a blocking modal dialog child to the source window.
    let dialog_handle = cx.add_window(|_, _| Empty);
    let dialog_window = connection
        .open_window(
            dialog_handle.into(),
            WindowParams {
                window_bounds: gpui::WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(200.), px(120.)),
                )),
                titlebar: Some(gpui::TitlebarOptions::default()),
                kind: WindowKind::Dialog,
                is_movable: true,
                app_owns_titlebar_drag: false,
                is_resizable: false,
                is_minimizable: false,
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
        .expect("open blocking modal dialog");
    let source_window_ptr = connection
        .0
        .borrow()
        .windows
        .values()
        .find(|w| w.surface().id().protocol_id() == surface)
        .expect("source window ptr")
        .clone();
    assert!(
        source_window_ptr.is_blocked(),
        "modal dialog must block the source window"
    );

    // Confirm regular user input stays blocked while the modal dialog is open.
    inputs.borrow_mut().clear();
    compositor.send_pointer(wl_pointer::EVT_MOTION_OPCODE, &[10, 25 << 8, 25 << 8]);
    sync_and_pump(&connection, &mut event_loop);
    assert!(
        inputs.borrow().is_empty(),
        "regular pointer input must remain blocked while modal dialog is open"
    );

    // Dispatch DndDropPerformed while the source window is blocked by the modal dialog.
    compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "FileDropEvent::Ended must bypass modal blocking on a live source window"
    );

    // Close the modal dialog before DndFinished arrives.
    drop(dialog_window);
    sync_and_pump(&connection, &mut event_loop);
    assert!(
        !source_window_ptr.is_blocked(),
        "closing modal dialog must unblock the source window"
    );

    compositor.send_source(source, wl_data_source::EVT_DND_FINISHED_OPCODE, &[]);
    sync_and_pump(&connection, &mut event_loop);
    assert_eq!(compositor.snapshot().destroy_count(source), 1);
    assert_eq!(
        count_ended_events(&inputs),
        1,
        "DndFinished after unblocking must not emit a duplicate FileDropEvent::Ended"
    );

    // Verify GPUI cleared its platform-owned drag state (cancel_drag must see nothing retained).
    // Override the test window's mock native-drag flag so cancel_drag checks GPUI's own state.
    native.set_cancel_external_drag_handler(|_| false);
    let had_retained_drag = cx
        .update_window(gpui_window_handle, |_, window, cx| window.cancel_drag(cx))
        .expect("check retained platform drag");
    assert!(
        !had_retained_drag,
        "GPUI must have no retained platform drag after blocked-source Ended delivery"
    );
}

#[gpui::test]
fn idle_drag_cancel_skips_destroyed_window_and_dropped_client(cx: &mut gpui::TestAppContext) {
    // Subcase A: active drag cancelled, then both window and connection dropped before pumping.
    {
        let (
            compositor,
            mut event_loop,
            connection,
            platform_window,
            surface,
            _drag_events,
            inputs,
        ) = setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            801,
            "file:///tmp/cancel-teardown-both",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);

        let pending_drag_end = connection.0.borrow().pending_drag_end.clone();
        assert!(platform_window.cancel_external_drag());
        assert!(pending_drag_end.get());

        // Drop both window and connection BEFORE pumping the idle callback.
        drop(platform_window);
        drop(connection);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch idle callback after full teardown");

        assert_eq!(
            count_ended_events(&inputs),
            0,
            "destroyed window must not receive FileDropEvent::Ended after client teardown"
        );
        assert!(
            !pending_drag_end.get(),
            "pending_drag_end must clear even when idle Ended delivery is skipped"
        );
    }

    // Subcase B: active drag cancelled, then ONLY the source window closed while connection lives.
    {
        let (
            compositor,
            mut event_loop,
            connection,
            platform_window,
            surface,
            _drag_events,
            inputs,
        ) = setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            802,
            "file:///tmp/cancel-teardown-window-only",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);

        let pending_drag_end = connection.0.borrow().pending_drag_end.clone();
        assert!(platform_window.cancel_external_drag());
        assert!(pending_drag_end.get());

        // Drop only the source window while keeping the WaylandConnection alive.
        drop(platform_window);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch idle callback after window drop");

        assert_eq!(
            count_ended_events(&inputs),
            0,
            "closed window must not receive FileDropEvent::Ended while connection stays alive"
        );
        assert!(
            !pending_drag_end.get(),
            "pending_drag_end must clear after skipping closed window"
        );
        assert!(
            !connection.0.borrow().pending_drag_end.get(),
            "connection pending_drag_end must be cleared"
        );
    }

    // Subcase C: pending intra-window own drop cancelled, then window/connection dropped before pump.
    for drop_connection_too in [false, true] {
        let (
            compositor,
            mut event_loop,
            connection,
            platform_window,
            surface,
            _drag_events,
            inputs,
        ) = setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            803,
            "file:///tmp/cancel-teardown-own-drop",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);
        let source = *compositor
            .snapshot()
            .started_sources()
            .last()
            .expect("started source");
        let offered = compositor.snapshot().offered_mimes(source);
        assert!(
            offered.iter().any(|mime| mime.starts_with("pid/drag/")),
            "source must offer its own drag token mime"
        );

        // Compositor sends the app's own offer entering the source window, then DndDropPerformed.
        // Server-created Wayland object IDs start at 0xff00_0000.
        compositor.send_data_device_own_enter(0xff00_0000, 3, surface, offered);
        sync_and_pump(&connection, &mut event_loop);
        {
            let state = connection.0.borrow();
            assert!(
                state.drag.offer.is_some() && state.drag.own,
                "own offer must be latched before DndDropPerformed"
            );
        }

        compositor.send_source(source, wl_data_source::EVT_DND_DROP_PERFORMED_OPCODE, &[]);
        sync_and_pump(&connection, &mut event_loop);
        assert_eq!(
            count_ended_events(&inputs),
            0,
            "own-drop DndDropPerformed must defer Ended until completion or cancel"
        );

        let pending_drag_end = connection.0.borrow().pending_drag_end.clone();
        assert!(platform_window.cancel_external_drag());
        assert!(
            pending_drag_end.get(),
            "cancelling deferred own drop must schedule idle Ended"
        );

        drop(platform_window);
        if drop_connection_too {
            drop(connection);
        }
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch idle callback after deferred own-drop teardown");

        assert_eq!(
            count_ended_events(&inputs),
            0,
            "deferred own-drop cancel must not deliver Ended after teardown (drop_connection={drop_connection_too})"
        );
        assert!(
            !pending_drag_end.get(),
            "pending_drag_end must clear after skipping deferred own-drop Ended"
        );
    }

    // Subcase D: live window and connection still receive idle Ended once on active cancel.
    {
        let (
            compositor,
            mut event_loop,
            connection,
            platform_window,
            surface,
            _drag_events,
            inputs,
        ) = setup_drag_fixture(cx);
        focus_and_press(&compositor, &connection, &mut event_loop, surface, 1, 2);
        assert!(platform_window.start_external_drag(&drag_payload(
            804,
            "file:///tmp/cancel-live-window",
            NativeDragAction::Copy,
        )));
        sync_and_pump(&connection, &mut event_loop);

        let pending_drag_end = connection.0.borrow().pending_drag_end.clone();
        assert!(platform_window.cancel_external_drag());
        assert!(pending_drag_end.get());
        assert_eq!(count_ended_events(&inputs), 0);

        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch idle callback on live window");

        assert_eq!(
            count_ended_events(&inputs),
            1,
            "live window must still receive FileDropEvent::Ended once on idle dispatch"
        );
        assert!(
            !pending_drag_end.get(),
            "pending_drag_end must clear after live idle Ended delivery"
        );
    }
}
