//! What several tests share.

use std::{rc::Rc, sync::Arc};

use anyhow::Result;
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, IntoElement, PlatformTextSystem,
    Render, Window, px, size,
};
use gpui_devtools::{FractionalTextSystem, HeadlessBackend, Host, HostOptions};

type Paint = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// A view that draws what a closure returns.
#[derive(Clone)]
pub struct Fixture(Paint);

impl Fixture {
    pub fn new<E: IntoElement>(build: impl Fn() -> E + 'static) -> Self {
        Self(Rc::new(move |_, _| build().into_any_element()))
    }
}

impl Render for Fixture {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        (self.0)(window, cx)
    }
}

/// Characters 8 pixels wide and lines 20 high, at a font size of 16.
pub fn even_text() -> Arc<dyn PlatformTextSystem> {
    Arc::new(FractionalTextSystem::new(8., 20.))
}

pub fn host(text_system: Arc<dyn PlatformTextSystem>, backend: HeadlessBackend) -> Host {
    Host::new(HostOptions {
        text_system,
        assets: Arc::new(()),
        backend,
    })
}

/// Opens a window of 200 by 150 pixels.
pub fn open(host: &mut Host, fixture: Fixture, scale: f32) -> Result<AnyWindowHandle> {
    let window = host.open(size(px(200.), px(150.)), |_, cx| cx.new(|_| fixture))?;
    host.set_scale_factor(window, scale)?;
    Ok(window)
}
