//! System notifications over the XDG notifications D-Bus interface.
//!
//! One thread talks to the notification server. It is started by the first notification, and it
//! remembers which notification of the server belongs to which tag, to replace or dismiss it.

#[cfg(feature = "notifications")]
mod dbus;
#[cfg(feature = "notifications")]
mod worker;

#[cfg(feature = "notifications")]
use dbus::DbusServer;
use std::cell::RefCell;
use std::rc::Rc;
#[cfg(feature = "notifications")]
use worker::{Limits, Request, Worker};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{ForegroundExecutor, SystemNotification, SystemNotificationResponse, Task};

/// The XDG action key invoked when the user activates the notification body
/// rather than a specific action button.
#[cfg(feature = "notifications")]
const DEFAULT_ACTION: &str = "default";

/// The XDG action key of the button at `index`. The application's own action ids stay out of the
/// protocol, where one of them could be taken for [`DEFAULT_ACTION`]. A notification that replaces
/// another has the same id, so `generation` tells whose button it is.
#[cfg(feature = "notifications")]
fn action_key(generation: u64, index: usize) -> String {
    format!("gpui-action-{generation}-{index}")
}

/// Who a notification comes from, for the server to show or to look up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NotificationSource {
    pub(crate) app_name: Option<String>,
    /// The application id that was set, which names the desktop entry.
    pub(crate) app_id: Option<String>,
    /// A token that the application was started with and hasn't used yet.
    pub(crate) activation_token: Option<String>,
}

#[cfg(feature = "notifications")]
impl NotificationSource {
    fn request(self, notification: SystemNotification) -> Request {
        let app_name = self.app_name.or_else(executable_name).unwrap_or_default();
        // The hint is the name of the desktop file without its extension.
        let desktop_entry = self.app_id.map(|app_id| {
            let name = app_id.strip_suffix(".desktop");
            name.map_or(app_id.clone(), str::to_string)
        });
        Request {
            app_name,
            desktop_entry: desktop_entry.filter(|name| !name.is_empty()),
            activation_token: self.activation_token.filter(|token| !token.is_empty()),
            notification,
        }
    }
}

#[cfg(feature = "notifications")]
fn executable_name() -> Option<String> {
    let path = std::env::current_exe().ok()?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

type ResponseCallback = Rc<RefCell<Option<Box<dyn FnMut(SystemNotificationResponse)>>>>;

pub(crate) struct SystemNotificationState {
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
    response_receiver: Option<mpsc::UnboundedReceiver<SystemNotificationResponse>>,
    callback: ResponseCallback,
    _response_task: Option<Task<()>>,
    #[cfg(feature = "notifications")]
    worker: Option<Worker>,
}

impl SystemNotificationState {
    pub(crate) fn new() -> Self {
        let (response_sender, response_receiver) = mpsc::unbounded();
        Self {
            response_sender,
            response_receiver: Some(response_receiver),
            callback: Rc::new(RefCell::new(None)),
            _response_task: None,
            #[cfg(feature = "notifications")]
            worker: None,
        }
    }

    #[cfg(not(feature = "notifications"))]
    pub(crate) fn show(&mut self, _source: NotificationSource, _notification: SystemNotification) {
        log::debug!("system notifications require the notifications feature");
        let _ = &self.response_sender;
    }

    #[cfg(feature = "notifications")]
    pub(crate) fn show(&mut self, source: NotificationSource, notification: SystemNotification) {
        self.show_on(None, source, notification);
    }

    /// Shows a notification on the bus at `address`, or on the session bus. The thread stays with
    /// the bus that it was started for.
    #[cfg(feature = "notifications")]
    fn show_on(
        &mut self,
        address: Option<String>,
        source: NotificationSource,
        notification: SystemNotification,
    ) {
        if self.worker.as_ref().is_none_or(Worker::is_gone) {
            let connect = async move || DbusServer::connect(address.as_deref()).await;
            match Worker::start(connect, Limits::default(), self.response_sender.clone()) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    log::warn!("failed to spawn system notification thread: {error}");
                    return;
                }
            }
        }
        if let Some(worker) = &mut self.worker {
            worker.show(source.request(notification));
        }
    }

    #[cfg(not(feature = "notifications"))]
    pub(crate) fn dismiss(&mut self, _tag: &str) {}

    /// Closes the notification that was last shown with `tag`, if it is still there.
    #[cfg(feature = "notifications")]
    pub(crate) fn dismiss(&mut self, tag: &str) {
        // Without a thread, nothing was shown.
        if let Some(worker) = &mut self.worker {
            worker.dismiss(tag.to_string().into());
        }
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);

        // Responses arrive from the notification thread; this task hands
        // them to the registered callback on the main thread.
        if let Some(mut receiver) = self.response_receiver.take() {
            let callback = self.callback.clone();
            self._response_task = Some(executor.spawn(async move {
                while let Some(response) = receiver.next().await {
                    // Take the callback out for the call: it may re-enter the
                    // platform or replace itself.
                    let taken = callback.borrow_mut().take();
                    if let Some(mut taken) = taken {
                        taken(response);
                        callback.borrow_mut().get_or_insert(taken);
                    }
                }
            }));
        }
    }
}

#[cfg(all(test, feature = "notifications"))]
mod tests {
    use super::*;

    fn request(source: NotificationSource) -> Request {
        source.request(SystemNotification {
            tag: "tag".into(),
            title: "Title".into(),
            body: "Body".into(),
            actions: Vec::new(),
        })
    }

    #[test]
    fn the_desktop_entry_is_the_application_id_without_an_extension() {
        for (app_id, expected) in [
            (None, None),
            (Some(""), None),
            (Some(".desktop"), None),
            (Some("dev.example.App"), Some("dev.example.App")),
            (Some("dev.example.App.desktop"), Some("dev.example.App")),
        ] {
            let request = request(NotificationSource {
                app_id: app_id.map(str::to_string),
                ..NotificationSource::default()
            });
            assert_eq!(request.desktop_entry.as_deref(), expected, "{app_id:?}");
        }
    }

    #[test]
    fn an_application_without_a_name_goes_by_its_executable() {
        let unnamed = request(NotificationSource::default());
        assert!(unnamed.app_name.contains("gpui_platform_linux"));
        assert_eq!(unnamed.activation_token, None);
        let named = request(NotificationSource {
            app_name: Some("Example".to_string()),
            activation_token: Some("token".to_string()),
            ..NotificationSource::default()
        });
        assert_eq!(named.app_name, "Example");
        assert_eq!(named.activation_token.as_deref(), Some("token"));
    }

    #[test]
    fn the_thread_is_started_by_the_first_notification() {
        let mut state = SystemNotificationState::new();
        state.dismiss("tag");
        assert!(state.worker.is_none());
    }
}
