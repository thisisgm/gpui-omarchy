# gpui-omarchy

gpui-omarchy is a Linux- and FreeBSD-focused fork of GPUI. It starts from
`zed-industries/gpui` tag `v0.3.0` under Apache-2.0.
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
gpui = { git = "https://github.com/thisisgm/gpui-omarchy", rev = "<sha>" }
gpui_platform = { git = "https://github.com/thisisgm/gpui-omarchy", rev = "<sha>", features = ["wayland", "x11"] }
```

## Changes from gpui 0.3.0

| API or behavior | What the fork adds | Source |
| --- | --- | --- |
| `gpui_platform::prewarm_gpu()` | Starts Vulkan device and pipeline creation, Wayland dmabuf GPU detection, and fontconfig initialization off-thread before the first window. Call it at the start of `main`. It takes startup environment edits before spawning any thread and skips all prewarming when neither windowed backend feature is enabled or either headless variable is set. | [Platform entry point](crates/gpui_platform/src/gpui_platform.rs), [backend gating](crates/gpui_platform_linux/src/linux.rs) |
| `gpui::Window::presented_frames` and `observe_frame_presented` | With Wayland presentation feedback, read the committed and presented frame counters and subscribe to advances in the presented counter. | [Window methods](crates/gpui/src/window.rs) |
| `gpui::Window::observe_frame_feedback` and `observe_gpu_completion` | On supported Wayland compositors, subscribe to scene submissions and per-frame presentation outcomes, or observe per-frame GPU fence completion separately. Both return `Option<Subscription>`. | [Window methods](crates/gpui/src/window.rs), [Wayland support](crates/gpui_platform_linux/src/linux/wayland/window.rs) |
| `gpui::App::on_native_drag(&self, callback: impl FnMut(NativeDragEvent) + 'static)` | Observes the source side of a native Wayland drag, including selected action, drop, finish, and cancellation. The fork also supports MIME-aware clipboard transfers on Wayland and X11. | [App methods](crates/gpui/src/app.rs), [native MIME transfers](docs/native-mime-transfers.md) |
| `gpui::Keystroke::is_keypad: bool` | Identifies keypad events on Wayland and X11 while preserving key strings and binding matching. | [Public field](crates/gpui/src/platform/keystroke.rs), [Linux key translation](crates/gpui_platform_linux/src/linux/platform.rs) |
| `gpui::UniformList::fixed_item_size(self, item_size: Size<Pixels>) -> Self` | Lets a `uniform_list` use a known item size and skip rendering a sample row for measurement. | [Uniform list](crates/gpui/src/elements/uniform_list.rs) |
| `gpui::TextSystem::prepare_text_epoch` and `install_text_epoch` | Prepare a locale and font change off the UI thread, then explicitly install the prepared epoch for windows sharing that text system. | [Text system](crates/gpui/src/text_system.rs), [WGPU text backend](crates/gpui_renderer_wgpu/src/cosmic_text_system.rs) |
| Wayland `wl_touch` | Binds touch with seat capabilities. A one-finger tap produces a left click and a one-finger drag past the movement threshold produces pixel scrolling. | [Wayland dispatch](crates/gpui_platform_linux/src/linux/wayland/client.rs), [touch handling](crates/gpui_platform_linux/src/linux/wayland/touch.rs) |
| `GPUI_HEADLESS` / `ZED_HEADLESS` | Either variable forces default platform startup into headless mode, skips GPU prewarming, and makes `gpui::guess_compositor()` report `Headless`. | [Linux platform entry point](crates/gpui_platform_linux/src/linux.rs), [compositor guess](crates/gpui/src/platform.rs) |
| `GPUI_HEADLESS_BACKEND` | With the `headless-renderer` feature, picks what draws headless windows and offscreen images: `software` (Lavapipe or llvmpipe), `hardware`, `auto` (hardware, then software) or `noop`, which loads no graphics driver and still produces layout, scenes, hitboxes and accessibility trees. Unset, `gpui_platform::headless()` draws nothing and `current_headless_renderer()` uses `auto`. | [Headless backend](crates/gpui_renderer_wgpu/src/headless_backend.rs), [platform helpers](crates/gpui_platform/src/gpui_platform.rs) |
| `gpui::Window::rendered_scene`, `rendered_hitboxes`, `rendered_debug_bounds`, `rendered_texts`, `frame_cache_stats` and `last_a11y_update` | With the `devtools` or `test-support` feature, read what the last frame produced: primitives, hitboxes, bounds of elements with a debug selector, painted text, view cache use, and the accessibility tree with the element, view and source location of each node. | [Window methods](crates/gpui/src/window.rs), [accessibility nodes](crates/gpui/src/window/a11y/debug.rs) |
| `gpui_visual_tests` | Renders a catalog of scenes to images without a display and compares two sets of images. No other crate depends on it. | [Visual tests](crates/gpui_visual_tests/README.md) |
| `gpui_devtools` | Lints the frames of an app without a display, records what they allocate, renders its windows and stories to images, and serves a JSON-RPC inspector. No other crate depends on it. | [Devtools](crates/gpui_devtools/README.md) |
| `FLEA_GPUI_BACKEND=opengl` | `opengl` or `gl`, in any case, skips Vulkan and its prewarming and renders with OpenGL. Without it, a window tries a hardware Vulkan GPU, then a hardware OpenGL GPU, and a software renderer only when neither works. A non-empty `VK_DRIVER_FILES` or `VK_ICD_FILENAMES` set by the operator accepts software Vulkan at once. | [GPU selection](crates/gpui_renderer_wgpu/src/wgpu_context.rs) |
| `GPUI_LEAK_DETECTION=1` | The fork's CI exports the existing build-time switch for its test gates to enable entity leak tracking. | [Build script](crates/gpui/build.rs), [CI script](ci/check.sh) |

`gpui::Styled::backdrop_blur` from the 0.3.9 fork is parked: it is not part of the
0.3.0 port. The [patch ledger](OMARCHY-PATCHES.md) records why.

For window translucency and contrast, see the [Omarchy glass guide](docs/omarchy-glass.md).
For the snapshot and rebase procedure, see [Upstream](UPSTREAM.md).
Run [`ci/check.sh`](ci/check.sh) for the supported Linux validation suite.
