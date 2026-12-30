mod display;
mod platform;
mod window;

pub use platform::TestPlatform;
pub use window::TestWindow;

pub(crate) use display::TestDisplay;
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Default)]
pub(super) struct QuitCallback(Rc<Cell<Option<Box<dyn FnMut() -> bool>>>>);

impl QuitCallback {
    pub(super) fn set(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.set(Some(callback));
    }

    pub(super) fn request(&self, executor: &crate::ForegroundExecutor) {
        let callback = self.clone();
        executor
            .spawn(async move {
                callback.run();
            })
            .detach();
    }

    pub(super) fn run(&self) -> bool {
        if let Some(mut quit) = self.0.take()
            && !quit()
        {
            self.0.set(Some(quit));
            return false;
        }
        true
    }
}
