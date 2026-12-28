use crate::{App, Global, Task};
use anyhow::{Context as _, Result};
use async_tungstenite::tungstenite::{self, Message};
use dioxus_devtools_types::DevserverMsg;
use parking_lot::Mutex;
use std::{
    net::{Shutdown, SocketAddr, TcpStream},
    sync::Arc,
    time::Duration,
};
use subsecond::JumpTable;

struct HotReload {
    _task: Task<()>,
}

impl Global for HotReload {}

#[derive(Default)]
enum Connection {
    #[default]
    Connecting,
    Connected(TcpStream),
    Cancelled,
}

struct Disconnect(Arc<Mutex<Connection>>);

impl Drop for Disconnect {
    fn drop(&mut self) {
        let connection = std::mem::replace(&mut *self.0.lock(), Connection::Cancelled);
        if let Connection::Connected(stream) = connection {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

pub(crate) fn init(cx: &mut App) {
    if cx.has_global::<HotReload>() {
        return;
    }
    let (Some(address), Some(endpoint)) = (
        dioxus_cli_config::devserver_raw_addr(),
        dioxus_cli_config::devserver_ws_endpoint(),
    ) else {
        log::warn!(
            "GPUI hot reload is enabled, but no dx development server was found. \
             Launch the app with `dx serve --hot-patch` to enable hot reloading."
        );
        return;
    };

    let build_id = dioxus_cli_config::build_id();
    let process_id = std::process::id();
    // Resolve the executable anchor on the foreground thread before any patch can load.
    let reference = subsecond::aslr_reference();
    let endpoint =
        format!("{endpoint}?aslr_reference={reference}&build_id={build_id}&pid={process_id}");
    let (sender, receiver) = async_channel::bounded(16);
    let connection = Arc::new(Mutex::new(Connection::default()));
    let disconnect = Disconnect(connection.clone());
    // A dedicated worker keeps the blocking socket off the scheduler and is unblocked on drop.
    let worker = std::thread::Builder::new()
        .name("gpui-hot-reload".into())
        .spawn(move || {
            let result =
                receive_patches(address, endpoint, build_id, process_id, sender, &connection);
            if let Err(error) = result
                && !matches!(*connection.lock(), Connection::Cancelled)
            {
                log::error!(
                    "GPUI hot reload disconnected: {error:#}. Restart dx serve to reconnect."
                );
            }
        });
    if let Err(error) = worker {
        log::error!("Starting the GPUI hot reload worker failed: {error}");
        return;
    }
    let task = cx.spawn(async move |cx| {
        let _disconnect = disconnect;
        while let Ok(table) = receiver.recv().await {
            cx.update(|cx| {
                // Patches are executable code from the developer's trusted dx server. Applying
                // them between foreground updates avoids replacing code during a render.
                let state = cx.save_dev_state();
                match unsafe { subsecond::apply_patch(table) } {
                    Ok(()) => {
                        if let Ok(state) = state {
                            cx.restore_dev_state(&state);
                        }
                        cx.refresh_windows();
                        log::info!("GPUI hot reload applied");
                    }
                    Err(error) => log::error!("GPUI hot reload failed: {error}"),
                }
            });
        }
    });
    cx.set_global(HotReload { _task: task });
}

fn receive_patches(
    address: SocketAddr,
    endpoint: String,
    build_id: u64,
    process_id: u32,
    sender: async_channel::Sender<JumpTable>,
    connection: &Mutex<Connection>,
) -> Result<()> {
    let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
        .context("connecting to the dx development server")?;
    {
        let mut connection = connection.lock();
        if matches!(*connection, Connection::Cancelled) {
            return Ok(());
        }
        *connection = Connection::Connected(stream.try_clone()?);
    }
    let (mut websocket, _) = tungstenite::client(endpoint, stream)
        .map_err(|error| anyhow::anyhow!("opening the dx development websocket: {error}"))?;
    log::info!("GPUI hot reload connected");

    loop {
        let message = websocket
            .read()
            .context("reading the dx development websocket")?;
        match message {
            Message::Text(text) => {
                let message = serde_json::from_str::<DevserverMsg>(&text)
                    .context("decoding a dx development message")?;
                if let Some(table) = patch_for_process(message, build_id, process_id)
                    && sender.send_blocking(table).is_err()
                {
                    return Ok(());
                }
            }
            Message::Close(_) => {
                let _ = websocket.flush();
                break;
            }
            _ => {}
        }
    }
    log::info!("GPUI hot reload disconnected");
    Ok(())
}

fn patch_for_process(message: DevserverMsg, build_id: u64, process_id: u32) -> Option<JumpTable> {
    match message {
        DevserverMsg::HotReload(message)
            if message.for_build_id == Some(build_id) && message.for_pid == Some(process_id) =>
        {
            message.jump_table
        }
        DevserverMsg::FullReloadCommand => {
            log::warn!("GPUI hot reload requires a full application restart");
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AnyView, Context, Entity, IntoElement, Render, RenderOnce, StyleRefinement, TestAppContext,
        ViewElement, Window, div, prelude::*,
    };
    use dioxus_devtools_types::HotReloadMsg;
    use std::{cell::Cell, rc::Rc};

    fn message(build_id: Option<u64>, process_id: Option<u32>) -> DevserverMsg {
        DevserverMsg::HotReload(HotReloadMsg {
            for_build_id: build_id,
            for_pid: process_id,
            jump_table: Some(JumpTable {
                lib: "unused-test-patch".into(),
                map: Default::default(),
                aslr_reference: 0,
                new_base_address: 0,
                ifunc_count: 0,
            }),
            ..Default::default()
        })
    }

    #[test]
    fn receives_only_matching_patches_over_the_websocket() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let (sender, receiver) = async_channel::bounded(16);
        let server = std::thread::spawn(move || -> Result<()> {
            let (stream, _) = listener.accept()?;
            let mut websocket =
                tungstenite::accept(stream).map_err(|error| anyhow::anyhow!("{error}"))?;
            for message in [
                DevserverMsg::HotPatchStart,
                DevserverMsg::HotReload(HotReloadMsg::default()),
                message(Some(3), Some(2)),
                message(Some(1), Some(3)),
                message(None, Some(2)),
                message(Some(1), None),
                message(Some(1), Some(2)),
            ] {
                websocket.send(Message::Text(serde_json::to_string(&message)?.into()))?;
            }
            websocket.close(None)?;
            Ok(())
        });
        receive_patches(
            address,
            format!("ws://{address}/_dioxus"),
            1,
            2,
            sender,
            &Mutex::default(),
        )?;
        server.join().unwrap()?;
        assert_eq!(
            receiver.recv_blocking()?.lib,
            std::path::Path::new("unused-test-patch")
        );
        assert!(receiver.recv_blocking().is_err());
        Ok(())
    }

    struct Child {
        count: usize,
        renders: Rc<Cell<usize>>,
    }

    impl Render for Child {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div()
        }
    }

    struct Component(Rc<Cell<usize>>);

    impl RenderOnce for Component {
        fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            div()
        }
    }

    impl IntoElement for Component {
        type Element = ViewElement<Self>;

        fn into_element(self) -> Self::Element {
            ViewElement::new(self)
        }
    }

    struct Root {
        child: Entity<Child>,
        erased: bool,
        component_renders: Rc<Cell<usize>>,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let element = div().child(Component(self.component_renders.clone()));
            if self.erased {
                element.child(AnyView::from(self.child.clone()).cached(StyleRefinement::default()))
            } else {
                element.child(self.child.clone().cached(StyleRefinement::default()))
            }
        }
    }

    #[gpui::test]
    fn refresh_renders_cached_views_without_recreating_state(cx: &mut TestAppContext) {
        for erased in [false, true] {
            let renders = Rc::new(Cell::new(0));
            let component_renders = Rc::new(Cell::new(0));
            let child = cx.new(|_| Child {
                count: 7,
                renders: renders.clone(),
            });
            let window = cx.add_window(|_, _| Root {
                child: child.clone(),
                erased,
                component_renders: component_renders.clone(),
            });
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            let initial_renders = renders.get();
            let initial_component_renders = component_renders.get();
            assert!(initial_renders > 0);
            assert!(initial_component_renders > 0);

            cx.update(|cx| cx.refresh_windows());
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            assert!(renders.get() > initial_renders);
            assert!(component_renders.get() > initial_component_renders);
            assert_eq!(child.read_with(cx, |child, _| child.count), 7);
        }
    }
}
