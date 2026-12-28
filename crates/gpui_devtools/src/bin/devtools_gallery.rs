//! A small app that shows how to add `gpui_devtools` to an app, and that its tests drive.
//!
//! ```text
//! cargo run -p gpui_devtools --features test-support --bin devtools_gallery -- \
//!     --gpui-size 480x320 --gpui-snap window.png --gpui-a11y
//! ```
//!
//! It only runs without a display. `--broken` adds mistakes for the audit to find.

use std::{borrow::Cow, process::ExitCode, sync::Arc, time::Duration};

use anyhow::Result;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, PlatformTextSystem, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TaskExt as _, Toggled, Window, WindowAppearance,
    WindowBounds, WindowOptions, div, prelude::FluentBuilder as _, px, rgb, size,
};
use gpui_devtools::{
    CountingAlloc, Harness, InputEvent, Selector, Story, StoryContext, StoryLocale, StoryMatrix,
    StoryState, USAGE,
};
use gpui_renderer_wgpu::CosmicTextSystem;

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc::system();

const FONT: &str = "IBM Plex Sans";

fn main() -> ExitCode {
    let is_broken = std::env::args().any(|arg| arg == "--broken");
    let text_system = match text_system() {
        Ok(text_system) => text_system,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::from(2);
        }
    };
    let code = Harness::new()
        .text_system(text_system)
        .debug_state(|cx| {
            let gallery = cx
                .windows()
                .into_iter()
                .find_map(|window| window.downcast::<Gallery>()?.entity(cx).ok());
            match gallery {
                Some(gallery) => {
                    let gallery = gallery.read(cx);
                    serde_json::json!({
                        "saved": gallery.saved,
                        "wraps": gallery.wraps,
                        "status": gallery.status,
                    })
                }
                None => serde_json::Value::Null,
            }
        })
        .stories(stories(), matrix())
        .run_from_env(move |cx| open(is_broken, cx));
    code.unwrap_or_else(|| {
        eprintln!("The gallery only runs without a display.\n\n{USAGE}");
        ExitCode::from(2)
    })
}

/// Only the fonts of this repository, so that every machine draws the same.
fn text_system() -> Result<Arc<dyn PlatformTextSystem>> {
    let text_system = CosmicTextSystem::new_without_system_fonts(FONT);
    text_system.add_fonts(vec![
        Cow::Borrowed(include_bytes!(
            "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-SemiBold.ttf"
        )),
    ])?;
    Ok(Arc::new(text_system))
}

fn open(is_broken: bool, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(480.), px(320.)), cx)),
        ..WindowOptions::default()
    };
    cx.open_window(options, move |window, cx| {
        window.set_window_title("Gallery");
        let gallery = cx.new(|cx| Gallery::new(is_broken, cx));
        let first = gallery.read(cx).save_focus.clone();
        window.focus(&first, cx);
        gallery
    })
    .detach_and_log_err(cx);
}

#[derive(Clone, Copy)]
struct Colors {
    background: Hsla,
    raised: Hsla,
    hovered: Hsla,
    border: Hsla,
    text: Hsla,
    muted: Hsla,
    accent: Hsla,
    on_accent: Hsla,
}

impl Colors {
    fn of(window: &Window) -> Self {
        let colors = match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => [
                0x16181d, 0x22252c, 0x2d313a, 0x737b8c, 0xe8eaf0, 0xa9b0bf, 0x7fb0ff, 0x10131a,
            ],
            WindowAppearance::Light | WindowAppearance::VibrantLight => [
                0xfafafa, 0xffffff, 0xeceff4, 0x7b8392, 0x1b1e25, 0x555c6a, 0x1f5fbf, 0xffffff,
            ],
        };
        let [
            background,
            raised,
            hovered,
            border,
            text,
            muted,
            accent,
            on_accent,
        ] = colors.map(|color| rgb(color).into());
        Self {
            background,
            raised,
            hovered,
            border,
            text,
            muted,
            accent,
            on_accent,
        }
    }
}

/// A page of settings.
struct Gallery {
    is_broken: bool,
    wraps: bool,
    saved: usize,
    status: SharedString,
    save_focus: FocusHandle,
    wrap_focus: FocusHandle,
}

impl Gallery {
    fn new(is_broken: bool, cx: &mut Context<Self>) -> Self {
        Self {
            is_broken,
            wraps: false,
            saved: 0,
            status: "Not saved yet".into(),
            save_focus: cx.focus_handle().tab_stop(true),
            wrap_focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// Saves after half a second, as a slow disk would.
    fn save(&mut self, cx: &mut Context<Self>) {
        self.status = "Saving".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            // The window may have closed meanwhile.
            let _ = this.update(cx, |this, cx| {
                this.saved += 1;
                this.status = "Saved".into();
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Colors::of(window);
        let wraps = self.wraps;
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .font_family(FONT)
            .text_size(px(14.))
            .bg(colors.background)
            .text_color(colors.text)
            .child(
                div()
                    .id("title")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label("Editor")
                    .text_size(px(24.))
                    .child("Editor"),
            )
            .child(
                div()
                    .id("wrap")
                    .role(Role::CheckBox)
                    .aria_label("Wrap long lines")
                    .aria_toggled(if wraps { Toggled::True } else { Toggled::False })
                    .track_focus(&self.wrap_focus)
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(28.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wraps = !this.wraps;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(16.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(colors.border)
                            .when(wraps, |mark| mark.bg(colors.accent)),
                    )
                    .child("Wrap long lines"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        button("save", "Save", colors, false)
                            .track_focus(&self.save_focus)
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .child(
                        div()
                            .id("status")
                            .role(Role::Status)
                            .aria_label(self.status.clone())
                            .text_color(colors.muted)
                            .child(self.status.clone()),
                    ),
            )
            .when(self.is_broken, |page| {
                page.child(
                    div()
                        .id("unnamed")
                        .role(Role::Button)
                        .focusable()
                        .size(px(32.))
                        .bg(colors.raised)
                        .on_click(|_, _, _| {}),
                )
                .child(
                    div()
                        .text_color(colors.background.blend(colors.text.opacity(0.2)))
                        .child("Hardly visible"),
                )
            })
    }
}

fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    colors: Colors,
    is_disabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let (fill, text) = if is_disabled {
        (colors.raised, colors.muted)
    } else {
        (colors.accent, colors.on_accent)
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_disabled(is_disabled)
        .flex()
        .flex_none()
        .items_center()
        .h(px(32.))
        .px_4()
        .rounded(px(6.))
        .border_1()
        .border_color(colors.border)
        .bg(fill)
        .text_color(text)
        .when(!is_disabled, |button| {
            button
                .focusable()
                .hover(move |style| style.bg(colors.hovered).text_color(colors.text))
        })
        .child(label)
}

/// A row of buttons, in the state and the language of its variant.
struct ButtonRow {
    is_disabled: bool,
    labels: [&'static str; 2],
}

impl Render for ButtonRow {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = Colors::of(window);
        let [keep, discard] = self.labels;
        div()
            .size_full()
            .flex()
            .items_center()
            .gap_3()
            .p_4()
            .font_family(FONT)
            .text_size(px(14.))
            .bg(colors.background)
            .text_color(colors.text)
            .child(button("keep", keep, colors, self.is_disabled).on_click(|_, _, _| {}))
            .child(button("discard", discard, colors, self.is_disabled).on_click(|_, _, _| {}))
    }
}

fn stories() -> Vec<Story> {
    let buttons = Story::new("buttons", 72., |context: &StoryContext, _, cx| {
        let row: Entity<ButtonRow> = cx.new(|_| ButtonRow {
            is_disabled: context.state == "disabled",
            labels: match context.locale.tag.as_str() {
                "x-mirrored" => ["Behalten", "Verwerfen"],
                _ => ["Keep", "Discard"],
            },
        });
        AnyView::from(row)
    })
    .states([
        StoryState::new("rest"),
        StoryState::new("hovered").prepare(|host, window| {
            let selector = Selector {
                element_id: Some("keep".into()),
                ..Selector::default()
            };
            let bounds = host.locate(window, &selector)?;
            let (x, y) = (bounds.x + bounds.width / 2., bounds.y + bounds.height / 2.);
            host.input(window, &[InputEvent::MouseMove { x, y }])
        }),
        StoryState::new("disabled"),
    ]);
    let page = Story::new("page", 240., |_, _, cx| {
        AnyView::from(cx.new(|cx| Gallery::new(false, cx)))
    });
    vec![buttons, page]
}

fn matrix() -> StoryMatrix {
    StoryMatrix {
        widths: vec![320., 480.],
        locales: vec![
            StoryLocale::left_to_right("en"),
            StoryLocale::right_to_left("x-mirrored"),
        ],
        ..StoryMatrix::default()
    }
}
