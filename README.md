# gpui-omarchy

gpui-omarchy is a Linux- and FreeBSD-focused fork of GPUI. It starts from the
`gpui-pre` 0.3.9 snapshot of `zed-industries/zed@93d7456` under Apache-2.0.
It carries Omarchy, Hyprland, Wayland, and X11 patches. See the
[patch ledger](OMARCHY-PATCHES.md), [platform scope](ci/LINUX-SCOPE.md), and
[license](LICENSE-APACHE).

## Use in an application

Add both dependencies to your `Cargo.toml`. Replace `<sha>` in both entries
with the same full commit SHA from `main`. The platform dependency below
enables both Wayland and X11. The fork's sibling GPUI packages resolve from the
same checkout through path dependencies.

```toml
[dependencies]
gpui = { package = "gpui-pre", git = "https://github.com/thisisgm/gpui-omarchy", rev = "<sha>" }
gpui_platform = { package = "gpui-pre-platform", git = "https://github.com/thisisgm/gpui-omarchy", rev = "<sha>", features = ["wayland", "x11"] }
```

## Changes from gpui-pre 0.3.9

| API or behavior | What the fork adds | Source |
| --- | --- | --- |
| `gpui_platform::prewarm_gpu()` | Starts Vulkan instance creation off-thread before the first window. Call it at the start of `main`. It skips prewarming when neither windowed backend feature is enabled or either headless variable is set. | [Platform entry point](crates/gpui-pre-platform/src/gpui_platform.rs), [backend gating](crates/gpui-pre-linux/src/linux.rs) |
| `gpui::Styled::backdrop_blur(self, radius: impl Into<Pixels>) -> Self` | Blurs GPUI content already painted beneath an element. The WGPU renderer applies the element's clip, rounded corners, and opacity. | [Style method](crates/gpui-pre/src/styled.rs), [renderer](crates/gpui-pre-wgpu/src/wgpu_renderer.rs) |
| `gpui::Window::presented_frames` and `observe_frame_presented` | With Wayland presentation feedback, read the committed and presented frame counters and subscribe to advances in the presented counter. | [Window methods](crates/gpui-pre/src/window.rs) |
| `gpui::Window::observe_frame_feedback` and `observe_gpu_completion` | On supported Wayland compositors, subscribe to scene submissions and per-frame presentation outcomes, or observe per-frame GPU fence completion separately. Both return `Option<Subscription>`. | [Window methods](crates/gpui-pre/src/window.rs), [Wayland support](crates/gpui-pre-linux/src/linux/wayland/window.rs) |
| `gpui::App::on_native_drag(&self, callback: impl FnMut(NativeDragEvent) + 'static)` | Observes the source side of a native Wayland drag, including selected action, drop, finish, and cancellation. The fork also supports MIME-aware clipboard transfers on Wayland and X11. | [App methods](crates/gpui-pre/src/app.rs), [native MIME transfers](docs/native-mime-transfers.md) |
| `gpui::Keystroke::is_keypad: bool` | Identifies keypad events on Wayland and X11 while preserving key strings and binding matching. | [Public field](crates/gpui-pre/src/platform/keystroke.rs), [Linux key translation](crates/gpui-pre-linux/src/linux/platform.rs) |
| `gpui::UniformList::fixed_item_size(self, item_size: Size<Pixels>) -> Self` | Lets a `uniform_list` use a known item size and skip rendering a sample row for measurement. | [Uniform list](crates/gpui-pre/src/elements/uniform_list.rs) |
| `gpui::TextSystem::prepare_text_epoch` and `install_text_epoch` | Prepare a locale and font change off the UI thread, then explicitly install the prepared epoch for windows sharing that text system. | [Text system](crates/gpui-pre/src/text_system.rs), [WGPU text backend](crates/gpui-pre-wgpu/src/cosmic_text_system.rs) |
| Wayland `wl_touch` | Binds touch with seat capabilities. A one-finger tap produces a left click and a one-finger drag past the movement threshold produces pixel scrolling. | [Wayland dispatch](crates/gpui-pre-linux/src/linux/wayland/client.rs), [touch handling](crates/gpui-pre-linux/src/linux/wayland/touch.rs) |
| `GPUI_HEADLESS` / `ZED_HEADLESS` | Adds `GPUI_HEADLESS` as an alias for the existing `ZED_HEADLESS`. The presence of either variable forces default platform startup into headless mode and skips GPU prewarming. | [Linux platform entry point](crates/gpui-pre-linux/src/linux.rs) |
| `GPUI_LEAK_DETECTION=1` | The fork's CI exports the existing build-time switch for its test gates to enable entity leak tracking. | [Build script](crates/gpui-pre/build.rs), [CI script](ci/check.sh) |

For window translucency and contrast, see the [Omarchy glass guide](docs/omarchy-glass.md).
For the snapshot and rebase procedure, see [Upstream](UPSTREAM.md).
Run [`ci/check.sh`](ci/check.sh) for the supported Linux validation suite.
