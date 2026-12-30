# Omarchy patches

The baseline is the gpui-pre 0.3.9 snapshot of Zed GPUI at
`93d745668805029476e6d7fbb19652116fed51de`. These changes are absent from that
snapshot. Upstream submission status has not been recorded.

Each entry gives the change, commit, measured effect, evidence, and upstream status.
Historical measurements refer to the revisions and conditions described in the entries.

- Vulkan first with OpenGL fallback | `ddf3dbacacd7e67ea7ad91d4c490e85dedb88523` | Avoids EGL initialization when Vulkan succeeds; no timing range retained in the imported history | Evidence: that commit's message and `crates/gpui-pre-wgpu/src/wgpu_context.rs`, `crates/gpui-pre-wgpu/src/wgpu_renderer.rs` | Fork only; submission unrecorded.
- Lazy path textures | `f8d8890fb25d6cd014f6beb6db6dab2aedc1ebb5` | Approximately 70 MB less GPU memory at 2536x1386 for scenes without paths; no measurement range retained | Evidence: that commit's message and `crates/gpui-pre-wgpu/src/wgpu_renderer.rs` | Fork only; submission unrecorded.
- On-demand fontconfig fonts | `14f661bcddd6afa8b068729b5cb07d7a04710ffe` | Avoids parsing 800 installed font files at startup, previously about 720 ms on the reference machine; no measurement range retained | Evidence: that commit's message and `crates/gpui-pre-wgpu/src/fontconfig_on_demand.rs` | Fork only; submission unrecorded.
- Fixed uniform-list item size | `b29801a088aa5696f6729325d7ee26f5699a309b` | Prior campaign saved 0.02 to 0.24 ms per frame with neutral memory; layout parity covers empty, short, long, scrolled and horizontally unconstrained lists | Evidence: `/home/gm/flea-ops/gpui-omarchy-20261016/idiom-work/fixed-campaign-r1-evidence.tar` and `../06-fixed-size-standalone.log` | Fork only; submission unrecorded.
- Intra-fork path dependencies | `d35a2d5502857368e8b9cb6907e1a791b7c2e1b1` | No runtime change; all 15 active gpui-pre crates in the Linux consumer tree resolve to this fork without a patch table | Evidence: `../consumer-tree.log`, `../consumer-proof.txt`, and `Cargo.lock` | Fork only; submission unrecorded.
- Glyph runs keep atlas tiles between frames | `f3a4bc78f57eb1dad9802286253cea22284e5617`, with fix `d38b68a4f95a23e1d7c8dae9003a09866e46ad80` | A line painted again with the same x, scale, rendering mode, dilation and atlas generation reuses its glyphs' raster bounds and tiles; removing a glyph's tile advances the generation, removing an image or SVG tile does not; Flea list bench thread CPU per frame on East fell from 305..333 to 165..176 us (bounds set), 116..131 to 65..78 us (2k set) and 107..120 to 61..67 us (uniform set) with equal allocations | Evidence: both commits' messages, `crates/gpui-pre/src/window/glyph_run_tests.rs`, the atlas generation tests in `crates/gpui-pre-wgpu/src/wgpu_atlas.rs`, and Flea g08 r2 rounds logs `base1.log`, `base2.log`, `r4b.log` | Fork only; submission unrecorded.

- MIME-aware Linux clipboard and Wayland drag | `c8e9dd029fa444c7e34de2d7ab4d87f69ae13d4a`, with fixes `a5cee7e2c549e3660a1ba3546554d5b5366659e8` withdrawing a refused drop's acceptance, `7c6ef52edf446c172a29de7c2cf052cb04afb592` keeping a refused offer alive until the drag ends and ending a refused drop as a cancel, by finish on Hyprland, `ba1d6925640c5a808e8e5c57e671b5d30a17a5d9` routing the refusals through `DragState`, `ca6fa16aa69f3f71e91420c08b3c003c25bb6cdb` recognizing Hyprland only by `hyprland_surface_manager_v1`, a global Hyprland first registers in v0.47.0, so v0.41 to v0.46 run its own data device without it and take the ordinary path, `c4a74535776375588c184eab6b05618cbc869d7c` holding unentered offers in `DragState`, `92f68bdd255e676a810b815ff20ec7a31a1a0b69` accepting the type on Hyprland only after a good read, `02901bf467b4a602d64e379c5042ab4eff09d5fe` leaving X selection request types such as GTK's `DELETE` out of a read, `9bee584ac3d78453a2723877659391551d8fad73` choosing the drop action on Hyprland from the source and destination actions, and `60cac200c26e6ae81ef6bc13a72a90dd6a464ab2` reporting a single offered action for a drop Hyprland never named; `382692fd1491e90f76dc525ad2406883602f3ffc` removed an unreachable second Leave branch, and `docs/native-mime-transfers.md` states the upstream Hyprland residual | Synthetic 1,000-path MIME serialization: 630 to 1,844 microseconds over 25 debug samples, excluding native transport, frame time and memory | Evidence: `crates/gpui-pre-linux/src/linux/transfer.rs` cost test, Wayland offer fakes, X11 selection fakes, the `offer_life_tests` in `crates/gpui-pre-linux/src/linux/wayland/drag.rs` and `docs/native-mime-transfers.md` | Fork only; independent code review approved; native interoperability and upstream submission remain unrecorded.
- Keypad identity on Linux keystrokes | `70513ccc6c36f4fa283f5a1e42ff864991025e6f` | Not timed; adds one keysym range check per key event; `Keystroke::is_keypad` is set for every KP_ keysym on Wayland and X11 while `key`, `key_char` and binding matching stay unchanged | Evidence: the keypad tests in `crates/gpui-pre-linux/src/linux/x11/client.rs`, `crates/gpui-pre-linux/src/linux/wayland/client.rs` and `crates/gpui-pre/src/keymap.rs` | Fork only; submission unrecorded.
- Presented-frame feedback on Wayland | `c4cf476bf984a7585eff336f963153e83e485544`, with fix `1cf89511ef27134136d168e2ae94d8ebc561715f` | One wp_presentation feedback per commit, numbered only when its present succeeds; `Window::presented_frames` and `observe_frame_presented` advance only on presented and report `None` without wp_presentation and on X11; client cost against a socketpair compositor stand-in, 10 batches of 10,000 frames on West: request 344 to 352 ns and dispatch 195 to 200 ns with 3 allocations for the object, beside 291 to 294 ns and 168 to 170 ns for the existing frame callback | Evidence: the tests in `crates/gpui-pre-linux/src/linux/wayland/presentation.rs` and g0-fork2 `feedback-cost-1.log` | Fork only; a native compositor run and submission are unrecorded.
- Text-input-v3 IME on Wayland | `a77ba5d01fb6b39ce1102e8df4b67e53d1ce7e3c`, `d1af7dfa4bf4a6e17b6f5d9446388257fd3bf13b`, `557fb4edbe8042094839832cea226722b69c83d0` and `12c86bfc83c94fd7be448971357d4b42bcfa0408`, with fixes `a0935131b3ca4e301cb5efaa6d6d3c5b24648607` and `28e93c607a9d2049c466797925253eba0be48806` and tests `3ae650fdb7a9c23906fb47c6d4d58daba2588dfa`, `9dc12cf9047863f925c63fafdba10d70d034f6a0`, `c8b7d3089f18ffde06dcbe5bec58d42f89760a72`, `42879f5ff25390a16bd5e6eebd3887aa0cca8741`, `ee166f534ba64b9a6527e715d506ac1a50aae0ca`, `8f69cad5e86f4642f01a27ce089ce0927f90f019`, `52841f36856bf40f741c39a675e1ca58fdd7207f` and `4cec4236de8ad3762fbb710ab1f1ef66ec1902e8` | Not timed; a batch applies at done in the protocol's order on the entered surface only, a caret or context change sends one commit, and a context read copies the selection and preedit plus 1,000 UTF-16 units each side, sending at most 4,000 bytes; `set_selected_text_range` takes `UTF16Selection` on `InputHandler`, `EntityInputHandler` and `PlatformInputHandler` | Evidence: the session, field and event tests in `crates/gpui-pre-linux/src/linux/wayland/ime.rs`, `ime_context.rs` and `ime_events.rs`, the last driving the same event glue the client calls | Fork only; a native fcitx5 run and submission are unrecorded.
- Wayland scroll stroke phases | `508674d6958c4511053430e2e51299674a9d7179` | Not timed; buffers one `wl_pointer` frame's axis events and decides at `frame`, so Hyprland's `axis` before `axis_source` order reads the right source; only a finger source opens a stroke, with a zero-delta `Started` before its first motion and a zero-delta `Ended` on its `axis_stop`; wheel, continuous (trackpoint) and wheel-tilt frames send `Moved` alone and never open, extend or end a stroke; outside a finger stroke a frame with a discrete value scrolls by lines and one without sends its continuous value, as qtwayland's angle delta prefers `value120` and falls back to the continuous value | Evidence: the tests in `crates/gpui-pre-linux/src/linux/wayland/scroll.rs` | Fork only; a native compositor run and submission are unrecorded.

- Linux IME, drag, scroll and SVG hardening | `2d6e5b86fc9ad53ea5289080193c6d0b1d8a7739`, `3809d1958c572bfadb2a22eb6cf24edb1abe3509`, `d57a3814ca2563132cdd4bccaccbeca744dbfebd`, `e98889922a6665a3db72db7e586847609666385a` and `d3b8a3a7d1ecbf43ad1404ce6ac2fc27bdea4465` | No new timing claim; includes the Linux IME, drag, and scroll follow-ups and enforces the SVG parser limits defined by `4d52129a` and `949397d7` across more inputs | Evidence: the listed changes and round 5 of the independent shared-fix review; native fcitx5 and interoperability acceptance remain pending | Fork only; submission unrecorded.
- Untrusted SVG parsing and raster bounds | `4d52129a6c200fb9a41433975186bcdca98c0c24` and `949397d787231927170f63baa92843db54077952`, with the shared hardening fixes above | No timing claim; the untrusted parser disables external image hrefs and bounds embedded raster inputs to 8192 pixels per edge, 16,777,216 pixels and 67,108,864 bytes | Evidence: `crates/gpui-pre/src/svg_renderer.rs` and its external-href, data-image, dimensions and GIF tests | Fork only; submission unrecorded.
- Resized Wayland opaque regions | `977ce101d3f0beab5676dbbd9d4cb8565f1b2800`, with parser documentation `514ae73b11347cb7d3a79a1f983f6ff366001923` | No new timing claim; refreshes opaque regions after resize | Evidence: `crates/gpui-pre-linux/src/linux/wayland/opaque_region.rs`, its tests and the window integration | Fork only; submission unrecorded.
- Typed per-frame presentation feedback | `edc2d64162c69110056d532bcd07fd681f63233c` | No new timing claim; exposes typed presentation outcomes through the platform, window and test APIs while retaining the legacy presented-frame counters | Evidence: the commit's platform/window tests and `crates/gpui-pre-linux/src/linux/wayland/presentation.rs`; native cadence, missed-frame and input-to-present measurements remain pending | Fork only; submission unrecorded.
- Main-loop ownership and test teardown | `0b9df73970fae06b32343b70ae89d2283f172565`, `e946a61e5f70b8625a562c075fa0ca87477228f4` and `7815ae709e1da62990ae359105736574224ba1c3` | No timing claim; releases test/main-loop owners and prevents an expected body panic from hiding cleanup failures | Evidence: the cleanup-failure negative control and 18 target tests in `crates/gpui-pre/tests/fd_lifetime.rs`; independent main-loop review passed round 1 and teardown review passed round 3 | Fork only; submission unrecorded.
- Keyboard input before a keymap on Wayland | `ca03c3c28d3fff0cb9476230e4ea1cef566aede6` with guard consolidation and regression coverage in `44baf7da5462663da57928ae8912c1419b165561` | No timing claim; `wl_keyboard` modifiers and key events return early while no XkbV1 keymap has been received, as the keymap handler already does for a format it refuses, instead of unwrapping the missing state. Sway leaves a new client without a keymap after the only keyboard that had one, a short-lived wtype virtual keyboard, exits, so a window opened right after a wtype paste panicked at the first modifiers event | Evidence: a consumer test on headless Sway (one long-lived wtype keyboard, a Ctrl+V from a second wtype that exits, then a GPUI window opened) panicked at `wayland/client.rs:2222` on `aaaf8b5` and passed before `44baf7da` with the original fix cherry-picked onto it as `d21552ea1c37d4d9ec681a5431f445b521fa5d9f`; the window then closed on a typed key, so input returns with the next keymap; `keyboard_input_before_a_keymap_is_dropped_until_one_arrives` checks both consolidated guards before and after a keymap | Fork only; submission unrecorded.
- Unicode line breaking and wrapped bidi paragraphs | `3a1acbe24cbec344655bc471ae04959eadb52de0`, `203888b00e85d42b5efe13e870851b16fd8e5824` and `a5e8279bc6a9681b659059aed5f1a8cf97c81132` | No timing claim; selects UAX #14 line breaks with word-based Hangul wrapping, handles Thai zero-width spaces, shapes wrapped bidi rows in logical paragraph order while retaining visual glyph order within each row, places carets on wrapped bidi rows by each cluster's direction, and answers a hit past a row edge with the index whose caret sits at that edge; as on wrapped lines without bidi text, a row start index draws at the end of the row before | Evidence: multilingual wrapping, cluster and bidi caret tests in `crates/gpui-pre/src/text_system/`, and Arabic, Hebrew and mixed-direction tests in `crates/gpui-pre-wgpu/src/cosmic_text_system.rs`, which require DejaVu Sans; on `02a7dfec` the row-end hit test returned `Err(19)` for `hello \u{05e9}\u{05dc}\u{05d5}\u{05dd} world` instead of `Err(20)`, and nine mutations of the caret, edge, level, boundary and hit-test code each fail one of these tests | Fork only; submission unrecorded.

- Backdrop blur in paint order | `3e150bf3`, `603b9db6` and `381e6776`, with mirrored painting in `ce81af3dd973e74dc6e911ceb188e7a1b3d8835b` and parallel pipelines in `cae47b2c9feca7fe56242b67c49f326662763116` | No timing claim; downsampled blur follows the element mask, corner radii, opacity, window mirroring and scene layer order. Surface creation and device recovery request copy-source usage when supported | Evidence: scene ordering tests in `crates/gpui-pre/src/scene.rs`, the mirrored backdrop test, and the headless backdrop tests in `crates/gpui-pre-wgpu/src/wgpu_renderer.rs` | Fork only; submission unrecorded.
- Per-frame GPU completion feedback | `45b61f11ef0e48fa1992c0c33ca996d6bef7bb8d`, `d330097f68fdca6b1a1d9b3a1a38b7e7fdcd4c08`, `b3fdab8858a7b2a6a81d91cb38307b5436aa04a4`, `ac1a12e579ea1d5007d97889701a9d213e33e2ba` | No timing claim; an opt-in device fence watcher reports completed or unobserved frames and tolerates lost devices and polling panics. Wayland derives completion support from presentation feedback | Evidence: completion tests in `crates/gpui-pre-wgpu/src/` and platform/window observer tests | Fork only; submission unrecorded.
- Keyboard drags and native drag images | `1708f77d3c6071d37bce6f09c92758dc8df6b1d4`, `cfe32546c732cc6338b4551a6ccad7475db18f02`, `edbebcc219fb6043b53e0d0710c7f1c71a5800c3`, `1da0e85d4ff2835efed7b9247888996911ec7e13`, `703813ae545d06a38db2faa2dc3a3b2fc049986c` | No timing claim; Hyprland can start an external drag without a held mouse button. Cancellation emits one deferred end event, drag image limits preserve the payload, and drag metadata tracks destination modifiers and action | Evidence: the drag and image tests in `crates/gpui-pre/src/window.rs` and the Wayland drag tests in `crates/gpui-pre-linux/src/linux/wayland/` | Fork only; submission unrecorded.
- Live locale text epochs | `7ca5b5a746dac6bff68ffb1143db5007d76079aa` | No timing claim; prepares fonts and held text off the UI thread and installs a locale epoch atomically. Old font IDs and layouts fail softly | Evidence: locale epoch and stale layout coverage in the GPUI text system and WGPU text backend | Fork only; submission unrecorded.
- Active XKB layouts and shortcut samples | `39ab3c59a3c19ef5d7d1e896a384d6684b1a67ae`, `b7e1b93d1a40ac28a6a960e1a88d4273aaf8f88c`, `89158fc99d479d863e216655ea81c462f3dc5ace`, `6a262b5e8fca897b3d1403d58ee58ed7de1062e5` | No timing claim; maps native keys through the active compiled XKB group. Preserves physical US identity, raw shortcut samples, modifiers and composition boundaries even with sparse keymaps | Evidence: the Linux keyboard mapper, Wayland and X11 keymap tests, and GPUI keymap tests | Fork only; submission unrecorded.
- Right-to-left window painting and input | `ce81af3dd973e74dc6e911ceb188e7a1b3d8835b`, `bbe826d76340190c9b7b8796fd590ef7001f3131` | No timing claim; reflects window painting and pointer coordinates with unmirrored regions and independent visual text rows. Keeps mirror table allocations across frame clears | Evidence: the mirror paint, input, frame reuse and text tests under `crates/gpui-pre/src/window/` | Fork only; submission unrecorded.
- Hanging spaces in shaped wrapped rows | `16fc98d4ff01aac722e42e9c27884d2ae7def40f`, `a74a995485366a23a2334a7a5c1a68a17724625e`, with Left RTL alignment fix `6cf0793a3b95a11b9f267435c33164cab3fe7ddd` | No timing claim; a space overflowing a word row stays on that row, including the final row. Hanging spaces do not count toward center or right alignment, including on the visual left of bidi rows; leading indentation and text that fits keep their spaces | Evidence: wrap and alignment tests in `crates/gpui-pre/src/text_system/line_layout.rs` and `crates/gpui-pre/src/text_system/line.rs` | Fork only; submission unrecorded.

- Faster first window on Linux | `07a4f5b7f2cb5e07a0d56d6cfeec92738058d329` (Wayland renderer starts in the alpha mode the requested decorations and background produce, so it builds its pipelines once instead of three times), `f71d3c4cfb769d16dfdae3f3ab1cb0b221828165` (`gpui_platform::prewarm_gpu()` creates a Vulkan-only instance on a background thread that the first renderer takes, and surfaces name their display explicitly) and `654344cc2d72776fc398621151a77de8f4e5fa6f` (the original pipelines build on up to four scoped threads, then `malloc_trim`), with tests `3bc5dadcb12226a53cea3c2d2535d138cd5c180e` and follow-up commits `54c40be9903132a57b7deabb67a23c2d2fac0683` (the initial alpha mode comes from the same helpers as `is_transparent`, with its test), `72257f4ff0173ea4fb72a5b2868bee53170397d6` (`replace_surface` names its display), `4d103022306b619d4103e7cc843f62eefcb514eb` (the worker panic test pins `join` on any CPU count) and `8ff0af16ab4dc77a02f1fafe380613d749a73d57` (`prewarm_gpu` takes `XDG_ACTIVATION_TOKEN` and `WAYLAND_SOCKET` out of the environment before its thread starts, with a child-process test) | On the original patch stack, Flea first window mapped on minipc (Intel UHD 630, Mesa ANV, Hyprland 0.56.2, 100,000-file folder, page cache dropped before every launch, 8 interleaved launches per arm and batch), ranges as min..max: shader cache warm 270..328 ms with these commits against 329..382 ms on the previous pin, over two batches; shader cache empty 336..406 ms against 476..533 ms over three batches; PSS 2 s after map unchanged warm (44 MiB) and up to 0.6 MiB higher with an empty shader cache; the contributor reports RTX 4090 medians of 452 ms before and 305 ms after warm, 699 ms before and 397 ms after cold, not reproduced on this hardware | Evidence: the `build_in_parallel` tests in `crates/gpui-pre-wgpu/src/wgpu_renderer.rs`, the headless renderer tests that exercise the startup and lazy pipelines, and Flea 0.4.1 unit GPR `native1` and `native2` runs | Fork only; submission unrecorded.
- Platform drag at the drag threshold | `0fc71a78cab538702bb05549aa93cfee85b4734e` | Not timed; a drag whose listener opts in with `external_drag_at_start()` and carries an external payload hands that payload to the platform at the drag threshold, as GTK does, instead of only when the pointer leaves the window. While the pointer is over the source window the drag stays the active GPUI drag, so in-window drop targets, hover, Escape and modifiers keep working; the platform's `FileDropEvent` sequence for the window's own offer restores and ends it, and the platform draws the drag image when the source supplies one. A refused start keeps the drag in the window and still promotes it at the edge. Hyprland 0.56.2 keeps a real Wayland drag across a workspace switch and releases any other held button, so only a drag offered at the threshold survives the switch | Evidence: the `drag_at_start_*` tests and `a_resolver_that_ends_the_drag_starts_no_platform_drag` in `crates/gpui-pre/src/window.rs`; Hyprland v0.56.2 source, `src/output/Monitor.cpp:1457` and `src/managers/input/InputManager.cpp:2132-2143`; native Hyprland 0.56.2 runs of Flea on native2, where a file carried to another workspace with the pointer still over Flea landed in a second Flea window with this change and moved nothing without it (`/home/gm/flea-ops/claude/releases/0.4.1/units/B08/native/n2-base2` and `n2-cand1`), and Ctrl pressed and Escape during the drag copied and cancelled (`n2-cand1-w2`) | Fork only; submission unrecorded.
- Subpixel text pipeline built on first use | `cae47b2c9feca7fe56242b67c49f326662763116` (the first frame with subpixel sprites builds their shader and pipeline; grayscale-only use never builds them; the eleven startup pipelines include all three backdrop passes) | On Intel UHD 630 with Mesa 26.2.5 the subpixel shader module took 3.3 ms on the main thread before the parallel build; On the original patch stack, Flea first window mapped on minipc (Hyprland 0.56.2, page cache dropped before every launch, 8 interleaved launches per arm and batch), ranges as min..max against `17de9b83c0f1362b9d6b7b0500af9138445b0f74`: 100,000-file folder, shader cache warm 273..287 ms against 281..353 ms and empty 333..376 ms against 341..408 ms over two batches; 2,000-file folder, warm 264..277 ms against 272..284 ms and empty 329..347 ms against 338..375 ms; faster in 46 of 48 pairs; PSS 2 s after map 0.4 to 0.8 MiB lower | Evidence: `headless_renderer_builds_the_subpixel_pipeline_on_first_use` in `crates/gpui-pre-wgpu/src/wgpu_renderer.rs` (fails on the previous commit, and fails if the frame never builds the pipeline), and Flea 0.4.1 unit B04P runs | Fork only; submission unrecorded.
- Hanging spaces in estimated line wrapping | `b8621571f54cc01e7130c4c00ef53a520d7d027a` | A space that overflows after a word stays on that row; UAX #14 supplies word boundaries, with grapheme breaks for words wider than the row | Evidence: the space-separated word and overlong word tests in `crates/gpui-pre/src/text_system/line_wrapper.rs` | Fork only; submission unrecorded.
- Generated SVG parsed with supplied font faces | `fa61b99547fd695b1b644587c0e3bc232809674f` | `SvgRenderer::parse_svg_with_fonts` parses an SVG the application generated against only the font faces it is given, and `TextSystem::font_data` shares the bytes of a face the text system has already loaded, without copying or reopening the file, so that parse never loads the system font database; `parse_svg` and the preview font resolver behave as before. Flea 0.4.2 drew the caption of a file drag through `parse_svg`, so the first drag of a process loaded the whole system font database on the UI thread: from the first pointer motion after the press to the outgoing Wayland `start_drag`, 255.972 to 271.585 ms over nine fresh processes for each of an ASCII and a Japanese name, with 795 and 1,473 font opens across 722 files, against 0.669 to 1.307 ms and no font open with the listing face supplied | Evidence: `supplied_fonts_render_the_same_pixels_without_the_preview_font_resolver` in `crates/gpui-pre/src/svg_renderer.rs` and `font_data_shares_loaded_bytes_and_refuses_unknown_or_stale_faces` in `crates/gpui-pre-wgpu/src/cosmic_text_system.rs`, both on the JetBrains Mono fixture in `crates/gpui-pre-wgpu/testdata`; Flea 0.4.3 unit FX-463 native traces of the first drag | Fork only; submission unrecorded.
- Failed presents back off instead of retrying every frame | `fb70a3f0fc71083c86d409a332a6521994874525` | A Wayland window whose present fails (surface outdated, lost or timed out, as on a hidden or faulted surface) retried at the refresh rate without end, rebuilding the swapchain on every pass. It now retries twice from the frame callback, then on a timer that doubles from 33 ms to one day: 24 attempts in 23 hours against about 11.9 million. A surface change (configure, output enter or leave, scale, activation) retries at once and restarts the count; input, an application redraw or another window of the client presenting after a failure retries a failure 30 s old at once and otherwise moves the retry to the 30 s mark, at most one such attempt per 30 s. A swapchain reported suboptimal is rebuilt once per swapchain. Under an injected fault on the reference machine the main thread fell from 25,427 to 33 to 40 ms per minute, with no commits while the fault lasts; a healthy window does the same present and commit work as before | Evidence: `present_retry_tests` in `crates/gpui-pre-linux/src/linux/wayland/window.rs` and the suboptimal swapchain tests in `crates/gpui-pre-wgpu/src/wgpu_renderer.rs`; Flea 0.4.3 unit FX-IDLE fault-layer runs | Fork only; submission unrecorded.
- A lost GPU device no longer leaves the window dead | `38673c1a58b70569dbe05cb000f2048ba7f9ddf2` | `WgpuRenderer::draw` reported every frame it handed to `present` as presented, and two kinds of loss broke that. A frame whose submit lost the Vulkan device: wgpu refuses the present of a lost device and leaves the swapchain image in the surface, so the Wayland window waited for a frame callback that never came and drew nothing again, and the surface, still owning the image, panicked when it was dropped at quit. A present that itself lost the device: wgpu had already taken the image, so nothing panicked, but the window was dead in the same way. `draw` now takes the image out of the surface after every present (a destroy of the frame's texture, which does nothing once a present has taken the image), so the surface never keeps it whichever thread lost the device, and reports the frame as not presented when the device reads lost afterwards, so the failed-present schedule runs `recover`; a frame that failed to encode on a lost device goes the same way instead of being discarded. The device-lost flag is stored ahead of its log line. A loss raised on another thread can still read as presented if the frame ends between wgpu's own two stores: an X11 window recovers at its next draw, and a Wayland window, whose frame callback was never requested by a commit, stalls until something else commits its surface. Only a client that observes GPU completion starts such a thread; Flea does not. Measured with an injected loss on the reference machine (A) and on a second machine (B). One window, one submit lost: it presents again 491 ms (A) and 455 ms (B) after its next event; one present lost: 489 ms (A) and 446 ms (B). A submit loss that lasts 186 s: 9 device rebuilds on the failed-present schedule on each machine, main thread 8.6 to 34.3 (A) and 12.9 to 30.0 (B) ms per minute once the first 40 s have passed, and when it ends the window presents 447 ms (A, a rebuild was due) and 12 ms (B, the device was already rebuilt) after its next event. No Vulkan device left: the window goes on through OpenGL after 701 ms (A) and 604 ms (B). Two windows of one process, one submit lost (A): both present, 485 and 572 ms after the loss. Every arm exits 0. One recovery leaves about 4 threads, 4 descriptors and 6 to 8 MB behind on both machines, as `recover` already did after a lost acquire, and nine rebuilds leave no more than one. A healthy frame gains one texture clone and one destroy, which takes the device's snatch lock for writing once more (uncontended in Flea; in a client that observes GPU completion it can wait for one non-blocking poll of the watcher thread, as `present` already can): with base and candidate at the same window position, the main thread time of a presented frame moved by -0.032 to +0.019 ms (A) and -0.112 to +0.039 ms (B), where two batches of one build differ by 0.002 to 0.153 ms, and both commit nothing at rest | Evidence: `a_frame_on_a_lost_device_is_released_and_never_counts_as_presented` in `crates/gpui-pre-wgpu/src/wgpu_renderer.rs`; Flea 0.4.3 unit FX-DEVLOST fault-layer runs | Fork only; submission unrecorded.

- Direct one-finger Wayland touch | `0828b29c75b45a2f1b753dcdc58b3a123d0a5440` | The Wayland client now binds and releases wl_touch with seat capabilities. A completed tap sends a left click with Linux pointer tap-count rules; crossing GPUI's eight-pixel touch slop sends pixel scroll phases at the contact's starting position, with no held pointer button. Additional fingers are ignored; cancellation sends Cancelled, normal lift sends Ended, and both clear hover without moving the physical pointer. Dropping a window discards its cancelled input. Mouse and finger presses share keyboard-focus compose handling and interrupt each other's click history. A touch capability change preserves the seat's existing keyboard and pointer; pointer removal releases its cursor shape and pinch objects, and keyboard removal releases text input. No timing claim. Upstream's tracked snapshot (93d745668805029476e6d7fbb19652116fed51de) and main Wayland client were inspected on 2026-11-13; neither binds wl_touch, so there was no upstream implementation to port. The existing GPUI GestureTuning supplies the touch slop | Evidence in `crates/gpui-pre-linux/src/linux/wayland/`: `touch_tests.rs` checks gestures and cancellation phases; `seat_events_tests.rs` drives the production seat lifecycle plan, repeated and foreign seats, 3/7/3 hotplug, and dependent object recreation; `touch_events_tests.rs` drives production drop/focus/hover/serial dispatch and shared compose/click-history hooks. Flea 0.4.3 unit FX-479 retains semantic mutants for these tests and queued virtual-touchscreen native captures. Reported by @nicolasfalesy in Flea issue 479 | Fork only; submission unrecorded.
- Pinned Rust 1.100.0 toolchain | `e5f0c4106bc02653b4c43ac731cfb1f74ae00050` | No runtime change; `rust-toolchain.toml` selects 1.100.0 with rustfmt and clippy, the compiler Flea builds these crates with, so `ci/check.sh` judges fmt, clippy and tests under it instead of the host default. Its clippy denied the deprecated atomic `fetch_update`, the approximated golden ratio in `phi()` and a redundant clone in `window.rs`. These follow upstream zed-industries/zed#66901 (merged 2026-11-13): `fetch_update` becomes `try_update` in six calls, including the fork's own in `text_system.rs`, `linux/transfer.rs` and `linux/wayland/clipboard.rs`, `phi()` returns `std::f32::consts::GOLDEN_RATIO`, and the clone goes, with the matching one in `cosmic_text_system.rs` that upstream removed too. Both APIs exist in Rust 1.98.1, so an older compiler still builds the crates | Evidence: `ci/check.sh` under 1.100.0 fails clippy on the previous commit with that toolchain file and passes with this change | Port of upstream fixes; the toolchain file is fork only.
- Test scheduler lock order | `f750536cf2dfc5d3f7b6fd06aae9733a4914a31a` | `TestScheduler::block_until` took the RNG lock and, inside the same statement, the state lock to read its timeout tick range, while `schedule_local` and `schedule_background_with_priority` take state and then RNG. A timed block (the `App::shutdown` every `#[gpui::test]` teardown makes, even with no quit handler) and a wake scheduled from another thread, such as a channel send from a worker, could each hold one lock and wait forever for the other. The tick range is now copied out of state before RNG is taken, so every path takes state before RNG or never both, and the struct documents that order. Test-only scheduler code only; `PlatformScheduler` has neither lock. No timing claim | Evidence: `timed_wait_finishes_against_wakes_from_another_thread` in `crates/gpui-pre-scheduler/src/test_scheduler/lock_order.rs` holds the timed block between its two acquisitions and a foreground or background wake while it holds state, then requires both to finish; each check runs in a child process under a 60 s watchdog. With the old nested order restored at the same barriers both checks report the deadlock after 10 s, and with the inner limit lifted the watchdog kills both children at 60 s. The check is exposed under `test-support` as `TestScheduler::check_timed_wait_against_foreground_wake` and `check_timed_wait_against_background_wake`, and `gpui-pre/test-support` enables `scheduler/test-support` so a consumer can run it on its pin; Flea 0.4.4 unit FX-MDHANG holds the stacks of the forced deadlock on the old revision | Fork only; submission unrecorded.
- Self-balancing paged BoundsTree | `5a7b1858eb392a1c78cf89f468216dd93968cb30` | No timing claim; eight-lane pages use sortable ScaledPixels corners for overlap searches and retain the fork's `insert(bounds) -> u32` draw order | Evidence: the naive-Vec oracle and page invariant tests in `crates/gpui-pre/src/bounds_tree.rs` cover random, grid, stripe, overlap, nested, cluster, overlay, clear/reuse, and floating-point edge cases | Adapted from upstream [#67446](https://github.com/zed-industries/gpui/commit/1b1bc2579102d105bcdfb3fed474dd4356cba201) and [#67443](https://github.com/zed-industries/gpui/commit/fb771c6b26).

- Wave 4A subtree caching | Wave 4A | Cached views and `memo(id, stamp, build)` replay accessibility, input, and scene ranges, including whole-device-pixel moves. AccessKit gets incremental updates and inspection retains the full tree. | Evidence: subtree cache, AccessKit diff, moved-image parity, and partial present damage tests | Fork only. Submission unrecorded.

- Cached views and AccessKit | `ea1d60348154d4ef76f68a294de9db6557e87547` | No timing claim; rebuilds nodes, focus, bounds, and actions on active accessibility frames | Evidence: cached_view_rebuilds_accessibility_each_frame reproduces the missing button and click on 5d9ba407b8 and covers cache reuse after deactivation | Fork fix ADV1-GPUI-F2A.
- Image input limits | `61dab2784787bd9406f94d622a0973faf80862e3` | No timing claim; caps local files at 128 MiB, remote images at 32 MiB, and HTTP error bodies at 1 KiB, with a 60-second request deadline | Evidence: local read and fake HTTP tests in elements/img.rs | Port of zed-industries/gpui#68008 (24084dc6c3).
- Compositor-assigned layer-shell size | `624d724224226addb7972fc613ce0d0add0a8048` | No timing claim; preserves zero protocol dimensions and keeps the initial drawable at least one pixel per axis | Evidence: layer_shell_size_tests in wayland/window.rs | Port of zed-industries/gpui#61368 (7e34f82534).
- Linux headless environment | `a32e6622aa61077570d4f8d31fd0ff2abfcdfc9e` | No timing claim; both aliases force headless mode and skip GPU prewarm | Evidence: startup_environment_tests exercises both aliases in separate processes | Adaptation of zed-industries/gpui#28 (0aacd35e51).
- Linux async runtime dependencies | `a777f0b2029cc434254fdeb89816ce3f071990ef` | No timing claim; owns the power listener on the GPUI executor and reuses locked async-process 2.5.0. Gates transfer helpers by backend | Evidence: the Linux crate manifest, `Cargo.lock`, and backend feature gates | Adaptation of zed-industries/gpui#297 (bb6cb571ca).
- Wayland IME preedit | `2d6e5b86fc9ad53ea5289080193c6d0b1d8a7739` | No timing claim; the existing text-input-v3 code already maps UTF-8 offsets to UTF-16 selections | Evidence: `ime_preedit_cursor_converts_bytes_to_utf16` in `crates/gpui-pre-linux/src/linux/wayland/ime_context.rs` | Supersedes zed-industries/gpui#67417 (90d82f932c).
- CI entity leak detection | `c17f8cf23a51df601dcba5a54e59f6ec5c4b0cc4`, with comment update `c6473c46489636e3a7f4c56c82c2bf049f1461b4` | No timing claim; exports `GPUI_LEAK_DETECTION=1` so `crates/gpui-pre/build.rs` emits `cfg(gpui_leak_detection)` for all subsequent test gates that link `gpui-pre` | Evidence: `crates/gpui-pre/build.rs` emits `cargo::rerun-if-env-changed=GPUI_LEAK_DETECTION` and `cargo::rustc-cfg=gpui_leak_detection`, confirmed in `ci/check.sh` build-script output | Fork CI.

- Backdrop blur input guards and wrapped text checks | `072ed3c349c46ffa520fb25c60cba13a275e6276`, `f8f35838d18b6ff1d58bd8eb393f7441cf2f12bd`, `ebf87509e3fccd839b000dbe49c223f422230ac2` | No timing claim; rejects non-finite and non-positive device radii and caps finite radii at 256 device pixels before scene ordering and GPU sampling | Evidence: `scene.rs`, `window/mirror_tests.rs`, and `wgpu_renderer.rs` cover radius handling and fractional mask edges; `cosmic_text_system.rs`, `line.rs`, `line_layout.rs`, and `line_wrapper.rs` cover bidi shaping and decorations, row-edge hit testing, and LF line clamping | Fork only; submission unrecorded.

- Linux platform without smol | `3aa19f403156393507e0fbcf103a461b2e433cc9` | No timing claim; the logind listener runs on the GPUI executor and is cancelled on drop, with async-process 2.5 and futures in place of smol | Evidence: the Linux crate manifest and `Cargo.lock` | Adaptation of zed-industries/gpui#297 (bb6cb571ca).
- Slim optional features | `10ae9c105de6c985805845f0f33266479806972e` (PR #14) | No timing claim; schemars, oo7, notify-rust, ashpd and font-kit sit behind optional features, `filedescriptor::Pipe` becomes `std::io::pipe`, and unused image codecs and wgpu backends are off. Default features keep every service | Evidence: the four platform crate manifests and `Cargo.lock` at that commit | Fork only; submission unrecorded.
- Reused wgpu draw buffers | `10ae9c105de6c985805845f0f33266479806972e` (PR #14) | No timing range retained; one instance bind group, staging buffer and pass state are reused across frames, sprites sort with zero-alloc scratch, and TabStopMap keeps its capacity | Evidence: allocation and scene batch order regressions in `wgpu_renderer.rs` and `scene.rs` at that commit | Fork only; submission unrecorded.
- Cached text shaping | `10ae9c105de6c985805845f0f33266479806972e` (PR #14) | No timing range retained; font lookups cache `Option<FontId>` and face metadata, shaping buffers are reused, and safe ASCII runs use a verified uniform-advance shaper | Evidence: shaping regressions in `cosmic_text_system.rs` at that commit | Fork only; submission unrecorded.
- Predicted frame time | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; `Window::frame_time` returns the predicted target of the next compositor frame | Evidence: presentation tests at that commit | Fork only; submission unrecorded.
- Wheel event timestamps | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; scroll events keep their compositor sample time through `scroll_event_timestamp_ms` and `on_input_with_timestamp` | Evidence: Wayland scroll tests at that commit | Fork only; submission unrecorded.
- Input drained before draw | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; queued Wayland input is dispatched before the frame callback draws | Evidence: input ordering tests at that commit | Fork only; submission unrecorded.
- Idle hover coalescing | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; idle pointer motion is coalesced and wakes a backed-off present | Evidence: queued hover wake test at that commit | Fork only; submission unrecorded.
- Key repeat cap | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; missed key repeats are skipped and the repeat cadence is kept | Evidence: key repeat tests at that commit | Fork only; submission unrecorded.
- Deferred resize | `3c04ff12671fab4a13feaf322cf2ebe073e658fd` (PR #15) | No timing claim; the last throttled configure is applied once | Evidence: deferred frame dispatch tests at that commit | Fork only; submission unrecorded.

The integration commits `c0fa7f9688b58b49ef9cc784d067b5d7018fcb2d` and
`ac631dc8b9ef612b875edcc5dd9cfa5870dc77cc` retain both reviewed stacks. The final
combining delta passed independent review in round 1. All nine phases of the
existing fork CI profile passed on `ac631dc8b9ef612b875edcc5dd9cfa5870dc77cc`,
including workspace Clippy, tests, doctests and license checks, with no new
exclusions. This records code validation; pending native and consumer gates above
remain pending. Controller receipts are in
`/home/gm/flea-work/ctl-gates/gpui-fork-union-1023/ROOT-FULL-CI-RESULTS.json`.

## Branches and pins

Start one branch per change unit from `main`, with one named change per commit.
Commit as `GM <gianmarcomorales@icloud.com>`, explaining why the change is needed
and recording measurement ranges and evidence when available. Independently review
each unit before integration. Only the integration owner merges to `main`, after
independent review and green fork CI.

Consumers use `git = "https://github.com/thisisgm/gpui-omarchy"` with a full commit
SHA in `rev`. Advance a consumer pin only after that commit is published on `main`.
Consumers must not require a patch table, a vendored copy, or local GPUI edits.
Sibling path dependencies retain their versions so Cargo can resolve the same
fork graph from a git dependency.

## Upstream rebases

Import a new pristine upstream snapshot on a separate branch and rebase the fork
changes onto it. Keep each change identifiable and update this ledger's SHAs.
Do not adopt a rebase until fork CI and the complete application acceptance
benchmark suite have been rerun against the previous pin on the same hardware,
toolchain, features, and scene. Recheck cold and warm startup, frame CPU time,
memory, font loading, path texture allocation, and list layout. Preserve raw
evidence and record ranges, including regressions, before advancing any pin.

## 0.3.0 import

The branch `feature/gpui-030-rebase` imports `zed-industries/gpui` tag `v0.3.0`
(`531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`) as a new pristine snapshot, as
described in [Upstream](UPSTREAM.md). The entries above describe the previous
`gpui-pre` 0.3.9 base. On this branch each entry is pending until its change is
ported onto the 0.3.0 crates and its SHA here is replaced. Changes that 0.3.0
already contains (the pinned toolchain, the paged BoundsTree, image input limits,
the `GPUI_HEADLESS` alias and the leak detection build switch) are dropped rather
than ported. Lazy path textures are superseded by the 0.3.0 path tile pipeline.

Ported on this branch in the slim build commit that follows the import:

- Slim optional features, Linux part: `oo7` sits behind `credentials` and
  `ashpd` behind `notifications` and `xdg-portal` in
  `gpui_platform_linux` and `gpui_platform`; `font-kit` is a feature of both;
  DDS, OpenEXR, farbfeld, HDR, QOI, TGA and rayon sit behind `gpui`'s
  `extra-image-formats`; the Linux wgpu build drops the `metal` and `webgpu`
  features. Default features keep every service. With
  `default-features = false` and `wayland`, `x11`, `font-kit`, `multithreaded`
  on `gpui_platform`, the tree has no `zbus` 6, `ashpd` or `oo7`.
  Without `xdg-portal`, file pickers return an error, idle sleep prevention is
  unavailable, sleep, wake and power profile events are not reported, and URIs
  open through the desktop launchers only.
- Linux platform without smol: `async-process` runs the launchers and the GPUI
  background executor runs the logind listener. The power profile test uses
  `async-io`.
- Intra-fork path dependencies: superseded, since every 0.3.0 workspace
  dependency already names a sibling path with an exact version.

Not yet ported from the slim features entry: optional `schemars`, and
`std::io::pipe` in place of `filedescriptor`.

## 0.3.0 port status

The rows follow the numbering of the rebase plan's porting matrix. Commits:
`e55f33e43a262dca3d999b1b2458286c8fb96301` (input, clipboard and drag),
`dfff369ca1b5a281d0a6d1a691cb5b62a376a861` (text),
`52e507e4f8bf0d0da943dfadea966fc184eef9b6` (frame feedback and timing), and the
renderer, mirroring and glyph run commit that adds this section. The split
groups files by row. A row whose Wayland or X11 code shares a file with the
input rows has that code in the input commit. Only the last commit of the four
is built and tested; the earlier three do not build on their own.

| Row | Entry | Status | Commits |
| --- | --- | --- | --- |
| 1 | Vulkan first with OpenGL fallback | Ported | `e55f33e4` (instance prewarm), renderer commit |
| 2 | Lazy path textures | Superseded by the 0.3.0 path tile pipeline | none |
| 3 | On-demand fontconfig fonts | Ported | `dfff369c` |
| 4 | Fixed uniform-list item size | Ported | `52e507e4` |
| 5 | Intra-fork path dependencies | Superseded by 0.3.0 sibling paths | slim build commit |
| 6 | Glyph runs keep atlas tiles | Ported; a run clears the window glyph cache when the atlas reports removed glyph tiles | renderer commit |
| 7 | MIME-aware clipboard and Wayland drag | Ported | `e55f33e4` |
| 8 | Keypad identity on Linux keystrokes | Ported | `e55f33e4` |
| 9 | Presented-frame feedback on Wayland | Ported | `52e507e4`, `e55f33e4` |
| 10 | Text-input-v3 IME on Wayland | Ported onto the 0.3.0 IME | `e55f33e4` |
| 11 | Wayland scroll stroke phases | Ported; scroll events carry `ScrollSource` | `e55f33e4` |
| 12 | Linux IME, drag, scroll and SVG hardening | Ported | `e55f33e4`, `dfff369c` |
| 13 | Untrusted SVG parsing and raster bounds | Ported | `dfff369c` |
| 14 | Resized Wayland opaque regions | Ported | `e55f33e4` |
| 15 | Typed per-frame presentation feedback | Ported | `52e507e4`, `e55f33e4` |
| 16 | Main-loop ownership and test teardown | Ported | `52e507e4` |
| 17 | Keyboard input before a keymap | Ported | `e55f33e4` |
| 18 | Unicode line breaking and wrapped bidi | Ported; the fork's UAX 14 wrapping replaces the 0.3.0 wrap pass, and wrap boundaries name logical glyphs | `dfff369c` |
| 19 | Backdrop blur in paint order | Written anew in Wave 3B-2, see below: a dual filter in place of the fork's blur. A frame that shows a blur is drawn without the opaque quad prepass, which Linux builds only have in tests | Wave 3B-2 commit |
| 20 | Per-frame GPU completion feedback | Ported | renderer commit, `52e507e4` |
| 21 | Keyboard drags and native drag images | Ported | `e55f33e4` |
| 22 | Live locale text epochs | Ported | `dfff369c` |
| 23 | Active XKB layouts and shortcut samples | Ported | `e55f33e4` |
| 24 | Right-to-left window painting and input | Ported; paths mirror before tile binning | renderer commit, `52e507e4` |
| 25 | Hanging spaces in shaped wrapped rows | Ported | `dfff369c` |
| 26 | Faster first window | Ported: Vulkan prewarm, initial alpha mode, displays named on every surface, pipelines built on up to four threads with `malloc_trim` | `e55f33e4`, renderer commit |
| 27 | Platform drag at the drag threshold | Ported | `e55f33e4` |
| 28 | Subpixel text pipeline built on first use | Ported; kept across alpha mode changes, dropped on a format change | renderer commit |
| 29 | Hanging spaces in estimated wrapping | Ported | `dfff369c` |
| 30 | SVG parsed with supplied font faces | Ported | `dfff369c` |
| 31 | Failed presents back off | Ported | `e55f33e4`, `52e507e4` |
| 32 | Lost GPU device recovery | Ported: frames released after present, lost frames never count as presented | renderer commit |
| 33 | Direct one-finger Wayland touch | Ported | `e55f33e4` |
| 34 | Pinned Rust 1.100.0 toolchain | Upstream | none |
| 35 | Test scheduler lock order | Ported; `gpui/test-support` enables `gpui_scheduler/test-support` | `52e507e4`, follow-up commit |
| 36 | Self-balancing paged BoundsTree | Upstream | none |
| 37 | Cached views and AccessKit | Ported | `52e507e4` |
| 38 | Image input limits | Upstream | none |
| 39 | Compositor-assigned layer-shell size | Ported with its tests | `e55f33e4` |
| 40 | Linux headless environment | Upstream for startup; `guess_compositor` reports `Headless` for both aliases again | `52e507e4` |
| 41 | Linux async runtime dependencies | Ported | slim build commit |
| 42 | Wayland IME preedit | Ported onto the 0.3.0 UTF-16 conversion | `e55f33e4` |
| 43 | CI entity leak detection | Build switch upstream; CI export kept | `e55f33e4` |
| 44 | Backdrop blur input guards | Ported with row 19: `paint_backdrop_blur` ignores a radius that is not positive and finite and caps it at 256 device pixels, and `Scene` drops what is out of range | Wave 3B-2 commit |
| 45 | Slim optional features | Linux part ported; optional `schemars` and `std::io::pipe` not ported | slim build commit |
| 46 | Draw buffer reuse | Ported on top of upstream per-frame instance buffer, scene sort, dedicated oversized atlas textures and `TabStopMap` capacity: one shared instance bind group across primitive kinds, reused instance staging buffer with single per-frame storage upload, unchanged uniform skip, reused path scratch vectors, and pass state caching | `4565cefa`, `270e5e88` |
| 47 | Text shaping cache | Ported | `dfff369c` |
| 48 | `Window::frame_time` | Ported | `52e507e4`, `e55f33e4` |
| 49 | Scroll event timestamps | Ported | `e55f33e4`, `52e507e4` |
| 50 | Input drained before draw | Ported | `e55f33e4` |
| 51 | Idle hover motion coalescing | Ported | `e55f33e4` |
| 52 | Key repeat cap | Ported | `e55f33e4` |
| 53 | Pending resize | Ported | `e55f33e4` |
| 54 | Linux platform without smol | Ported | slim build commit |

Follow-up commit, from running the Flea test suite on the port:

- `Window::drop_image` removes every frame of the image from the atlas at once,
  as the 0.3.9 fork did, even a frame the last frame painted. 0.3.0 kept such
  tiles until a later frame left them unpainted, so a hidden picture stayed in
  GPU memory. Painting the image again uploads it again. Pictures that are only
  no longer painted keep the 0.3.0 inactive budget.
- Wave 5C-2 ports renderer-thread atlas ownership (#741), deferred draws (#731),
  optional raster decoding and BGRA readback (#585, #591), and Linux renderer
  fixes (#537, #687, #688, #690, #692, #704, #1233). X11 retries a deferred
  present from its refresh timer, including after Expose. Two refresh-length
  waits precede exponential backoff. After six retries, the timer parks. An
  Expose or a fresh draw during the final cooldown arms one attempt at its
  deadline. A renderer rebuild bypasses the cooldown, and a successful present
  clears the backoff. Ordinary frame requests retain the fork's power and
  inactivity throttles. A due X11 retry
  explicitly requests presentation, and Wayland keeps its own retry policy.
  Explicit image drops still evict immediately and retire the image's weak
  entry directly, including tiles rasterized at different SVG sizes. An
  eviction epoch triggers tile generation checks before cached paint is reused
  or a scene is submitted. Drops of unrelated images leave valid paint intact.
  Weak entries for implicit drops are pruned in one pass. The X11 refresh, bulk
  atlas, and eviction pixel tests cover these fork behaviors. Adapter
  classification tests cover the legacy Mesa fallback.
  The catalog exercises installed Vulkan and OpenGL drivers.
- `Window::painted_quads` returns each quad as `paint_quad` received it, at the
  draw order of its first kept piece, instead of the interior and border strips
  the 0.3.0 scene draws. The record exists only under `test` and `test-support`
  and survives cached view replay; rendering is unchanged.
- `gpui/test-support` enables `gpui_scheduler/test-support` (row 35).
- `deny.toml` allows `Unicode-3.0`, the license of the `icu_*`, `tinystr`,
  `yoke` and `zerovec` crates 0.3.0 depends on, in place of exact-version
  exceptions.

Dependency trims, from the release binary weight audit:

- `is_emoji_presentation` in the SVG renderer reads a sorted range table of
  Unicode 16.0 `Emoji_Presentation`, the table `regex-syntax` 0.8 matches, so
  `regex` is a development dependency of `gpui` only. A test walks every `char`
  and compares the table with the `\p{Emoji_Presentation}` regex.
- The accessibility debug capture stamps frames in UTC from `SystemTime`
  (`YYYY-MM-DDTHH:MM:SS.mmmZ`) instead of local time through `jiff`.
- Multiline truncation takes line break offsets from `unicode-linebreak`, with
  the Korean word tailoring `wrap_line` already uses, instead of
  `icu_segmenter`, so truncated and wrapped lines break at the same offsets.

Renderer memory and per-frame work, from the A/B comparison with the 0.3.9 fork:

- The depth prepass for opaque rectangles runs only on Android, iOS and the web,
  where a transient depth target stays on chip. Elsewhere the frame draws in
  painter's order without a depth attachment, the opaque quad pipeline or the
  per-batch viewport, as the 0.3.9 fork did; a `Depth32Float` target cost one
  frame of memory, about 16 MiB at 2560x1440. Both orders draw the same pixels.
- Every frame binds one instance bind group over the whole instance buffer and
  draws at each array's first instance, instead of creating a bind group per
  primitive kind; empty arrays take no space. Storage buffer instance bytes go
  up in one write, unchanged uniforms are not written again, path scratch
  vectors are reused, and draws skip a pipeline or bind group already bound.
  A headless scrolling list frame on lavapipe went from 159 to 61 allocations.
- An atlas texture whose last tile is removed is destroyed at once, so its
  memory returns when submitted frames finish rather than when a cached bind
  group lets go.
- Atlas uploads larger than `DIRECT_UPLOAD_THRESHOLD` (4 MiB, bounded by
  `max_buffer_size`) are staged through their own mapped buffer via
  `copy_through_own_buffer` and recorded into the frame's `CommandEncoder` via
  `WgpuAtlas::before_frame(&mut CommandEncoder)`, avoiding permanent growth of
  wgpu's shared staging pool; uploads above `max_buffer_size` or whose mapping
  fails fall back to `queue.write_texture`.

The public items of the 0.3.9 fork were compared by name and signature with this
port. The blur items (`Styled::backdrop_blur`, `Window::paint_backdrop_blur` and
`BackdropBlur`) came back with Wave 3B-2, and `BackdropBlur` has other fields than in
the fork. Every other item the fork added is present with the same signature. Upstream 0.3.0 signature
changes the fork did not make, such as `Keystroke::parse(&'static str)`, the
async `App::open_window` and `Window::paint_layer(f)`, are kept as upstream has them.

## After the 0.3.0 port

- Wayland first frame and swapchain rebuilds. A Wayland window presents with FIFO and one
  frame of latency, configures its surface once per frame from the draw instead of from
  configure and scale events, opens at the scale its outputs agree on, and does not query
  surface capabilities before the first configure unless the driver refuses it. A refused
  configuration selects a GPU again, software renderers last, and panics after eight
  refusals in a row. A GPU that configured the surface before is retried twice first. The
  rebuild after a lost, outdated or suboptimal acquire follows the same path. Losing the
  device during a configure counts as a refusal, also while GPUs are being tested, because
  wgpu reports a lost device to its callback and to no error scope. FIFO saves one
  swapchain image where Mesa and the compositor both support `wp_fifo_v1`; other setups
  keep Mesa's minimum of four. No timing was measured for this entry.
- Pipeline cache. The file records which pipelines it holds, so a launch that finds them
  all builds on one thread and never reads the driver's cache back. Files are named
  `pipeline-v2-`, so builds with the older format keep their own, and a save keeps the
  four newest files of the same GPU, so builds with different shaders stay warm. The
  Wayland compose table is compiled at the first key press.
- `FLEA_GPUI_BACKEND=opengl` renders with OpenGL and never loads Vulkan.
- An operator's `VK_DRIVER_FILES` or `VK_ICD_FILENAMES` is honored even when it names only
  Lavapipe: software Vulkan is then accepted before hardware OpenGL is tried. An empty
  value counts as unset, and so does a list Flea wrote itself, which it marks with
  `FLEA_VK_PIN`.
- Escape on a pending dead key, on Wayland and X11, deletes the marked accent and is not
  sent to the window. Any other key that does not compose still commits the accent and is
  then handled itself.
- Wayland startup. An ordinary server-decorated window no longer draws at a placeholder
  size before its first configure; its first frame request draws it at the size the
  compositor chose. The first buffer still attaches after one empty commit. Dialogs,
  popups, layer surfaces, client-decorated windows and every other platform draw before
  `open_window` returns, as before. Before the first draw, `dispatch_action`, `focus_next`
  and `focus_prev` draw first; read-only `&self` queries (`is_action_available`,
  `available_actions`, `context_stack`) answer empty until a draw has run. The renderer is
  created after the root view is built, so the GPU prewarm runs beside that work. A GPU
  that can't be set up still fails `open_window`, but only after the root view closure has
  run. No timing was measured for this entry.
- The Linux dispatcher starts two background workers and adds one on the startup-inherited
  `Timer` thread whenever more runnables are unfinished than workers exist, up to the old
  fixed count. Workers never inherit caller thread scheduling/affinity and are never retired.
- `gpui_platform::take_startup_environment()` applies the startup environment edits on
  their own. An application that starts threads before `prewarm_gpu()` calls it first,
  while it has one thread.
- The clipboard offer is still read as soon as a selection arrives. A paste returns that
  prefetched content without waiting, and an offer can stop being readable once the window
  loses focus.
- `WindowOptions::sustain_high_rate_presents` (default `true`) controls whether GPUI keeps
  re-presenting an unchanged scene during the 1 s `InputRateTracker` sustain window. Setting
  it to `false` stops redundant idle presents after fast input bursts while preserving active
  redraws, animations, and the unfocused high-rate throttle exemption.
- X11 requests XKB detectable auto-repeat. When enabled, GPUI marks presses as held
  until release and preserves the flag when an input method returns a key press.
  Windows select `KeymapState`, so the server reports the keys that are down each time
  the focus or the pointer enters. Keys released elsewhere are dropped, and keys still
  down stay held. A key pressed elsewhere is held from its first repeat only when the
  focus moved without a grab, because a grab can replay a fresh press. Without
  detectable auto-repeat or these reports, GPUI reports presses as fresh.
  A press that another program sends to a window is fresh and changes no hold. GPUI
  keeps the last 256 runs of repeats that an input method has not answered. A late answer
  from the time of older runs reads as held.
  Two more exceptions: on rootless Xwayland a hold across a workspace switch can give one more
  fresh press, and under twm a key released outside during a mouse drag reads as held once.
- Wayland multi-seat binding. The first supported `wl_seat` (version 5 or newer) stays
  active while other seats appear. When the active global disappears, GPUI releases its
  input and selection devices, clears cached modifiers and both selections (including
  pending offers), and ends any incoming drag. It ignores late events from the removed
  devices and binds the first supported seat still advertised. If none survives, the
  next supported announcement can bind. Covered by `seat_binding_tests` in
  `crates/gpui_platform_linux/src/linux/wayland/seat_binding_tests.rs`.

## Wave 1A frame timing and wgpu visuals

- Animation elements, spring elements, and scene sprites sample the target
  presentation time through `Window::frame_time()`. The fallback clock is set
  for both draws and present-only ticks. Elapsed time saturates on backward
  timestamps, and springs retain their last integrated timestamp. A stepped
  animation wakes when the executor clock reaches the step's own time on the
  frame clock, however far ahead the current frame's target is, so each step
  draws once. Frame-cap wakes count from executor time. Zero-duration one-shots
  finish immediately, and zero-duration loops keep their start pose without
  waking. If a step is already due on the executor but the frame clock has not
  reached it, the animation requests the next frame and sets no timer.
- Wayland reports a target presentation time only while it requests a frame.
  Between frames it keeps the last target to keep later ones monotonic, but
  `Window::frame_time()` falls back to the draw's own clock. An input event that
  draws after an idle period therefore starts new animations and springs at the
  input, not at the last frame before the idle period.
- [#353](https://github.com/zed-industries/gpui/pull/353) by ignito-pg and Lukas
  Wirth mixes gradient stops in sRGB or Oklab and writes sRGB colors. Surfaces
  that expose only sRGB formats use a non-sRGB view where supported.
- [#370](https://github.com/zed-industries/gpui/pull/370) by Koimsurai and Lukas
  Wirth and [#473](https://github.com/zed-industries/gpui/pull/473) by Punith
  Reddy clamp polychrome, monochrome, and LCD sprite sampling to the centers
  of each atlas tile's edge texels. This prevents neighboring tiles from
  bleeding into scaled or transformed sprites.
- [#447](https://github.com/zed-industries/gpui/pull/447) by W4HO passes quad,
  shadow, underline, and polychrome sprite instance data in flat varyings.
  Both WGSL instance transports use these varyings, including the native
  storage-buffer shader compiled to SPIR-V by Naga.
- [#812](https://github.com/zed-industries/gpui/pull/812) by Lukas Wirth
  projects the box onto the CSS gradient direction, so a wide or tall box
  does not skew the angle. Equal and reversed stops switch colors at the
  first stop. The fork uses exact unit vectors at 0, 90, 180, and 270 degrees,
  so a row or column of pixels that lies on such a stop is one color.
- [#928](https://github.com/zed-industries/gpui/pull/928) by skidium
  applies the CSS corner growth rule to positive and negative spread for drop
  and inset shadows. Sharp corners stay sharp and radii are clamped at zero.
- The wgpu shadow fragment shader adds a Bayer offset of up to 0.5/255 to
  fractional final alpha before blending. Fully transparent and fully opaque
  pixels retain their alpha. Black shadow RGB stays black.
- The wgpu atlas tests share the renderer tests' persistent headless device.
  On Vulkan Loader 1.4.309, parallel Vulkan device teardown could crash
  another atlas test in `vkSetDebugUtilsObjectNameEXT` during device creation.
  Each test still owns its atlas, and both Vulkan cache layers stay enabled.
  Each atlas test also fails on wgpu validation errors its own thread raises.

## Wave 1B memory bounds, lists, scrolling, and accessibility

### Memory

- [#766](https://github.com/zed-industries/gpui/pull/766) by Visual caps `TextSystem::raster_bounds` at 65,536 entries
  and clears it when fonts are added.
- [#767](https://github.com/zed-industries/gpui/pull/767) by Lukas Wirth bounds the idle text caches: glyph widths, line
  wrappers, font lookups, and layout buffers. It adds the `hashlink` crate. The
  fork keeps its text epoch. A line wrapper takes its font and its width
  snapshot under one pool lock, so both come from the same epoch, and
  installing fonts evicts idle widths and rejects wrappers returned late. The
  held-line retention across redraws is unchanged.
- [#778](https://github.com/zed-industries/gpui/pull/778) by Lukas Wirth stores conditional styles, canvas callbacks, and
  the interactivity of `div`, `img`, `svg`, and `uniform_list` in the element
  arena, and keeps one list of mouse listeners per element. Mouse listeners
  still occupy one slot each in the frame and still map mirrored events before
  they run. `Interactivity::base_style` is now a `StyleRefinement`, not a
  `Box<StyleRefinement>`, and the standalone `GroupStyle` is deprecated.
- [#798](https://github.com/zed-industries/gpui/pull/798) by Lukas Wirth allocates the ARIA, keyboard, and drag and drop
  state of an element on first use. `external_drag_at_start` uses the same
  storage.
- [#803](https://github.com/zed-industries/gpui/pull/803) by Lukas Wirth registers mouse move listeners for hover styles
  and drags only when the element has them.

### Data structures and macros

- [#1127](https://github.com/zed-industries/gpui/pull/1127), [#1128](https://github.com/zed-industries/gpui/pull/1128), [#1129](https://github.com/zed-industries/gpui/pull/1129),
  [#1130](https://github.com/zed-industries/gpui/pull/1130), and [#1131](https://github.com/zed-industries/gpui/pull/1131) by Lukas Wirth fix `sum_tree`: seeking forward from
  before the first item keeps the items, a finished `Iter` stays finished,
  `TreeMap::remove_range` ignores inverted ranges, `find_exact` respects `Bias`
  at a leaf, and `SumTree::edit` stores a repeated key once.
- [#1179](https://github.com/zed-industries/gpui/pull/1179) by Lukas Wirth derives `Action` for empty braced and tuple
  structs.

### Lists and scrolling

- [#403](https://github.com/zed-industries/gpui/pull/403) by Paul G reveals rows that are not measured yet and resumes
  tail following only when layout reached the last row. Rows that stream in
  below the viewport no longer resume it early.
- [#478](https://github.com/zed-industries/gpui/pull/478) by Lukas Wirth fixes `uniform_list` scrolling and child
  geometry. [#588](https://github.com/zed-industries/gpui/pull/588) needs it. `fixed_item_size` keeps skipping the
  measurement pass.
- [#588](https://github.com/zed-industries/gpui/pull/588) by Lukas Wirth keeps small scroll deltas at large offsets.
- [#592](https://github.com/zed-industries/gpui/pull/592) by Lukas Wirth fixes the visible row lookup and nested scroll
  anchors in `Div`.
- [#384](https://github.com/zed-industries/gpui/pull/384) by Punith Reddy and Lukas Wirth clamps a scroll offset when the
  scroll event arrives, so the next render reads a valid offset.
- [#755](https://github.com/zed-industries/gpui/pull/755) by Fardad Mohammadi and Lukas Wirth applies a list's scroll
  events in order between paints. `ScrollDelta::coalesce` is deprecated. The
  fork ends the scroll handler's `visible_range` at the last painted row, so
  padding, a short list, or an empty list never adds a row past the end. It
  sums row heights in `f64`, so scrolling and the range stay exact far down a
  long list, including at its bottom.
- [#811](https://github.com/zed-industries/gpui/pull/811) by Lukas Wirth takes scroll padding from the resolved layout, so
  percentage padding uses the width of the containing block. The fork records
  the element being prepainted in `Window::with_prepaint_layout`.
- [#1025](https://github.com/zed-industries/gpui/pull/1025) by Kanq, Khangdz82, and Lukas Wirth keeps an empty padded
  scroll container, an image, or an SVG at offset zero.

### Accessibility

- [#321](https://github.com/zed-industries/gpui/pull/321) by @wangdiandao adds `aria_disabled`.
- [#539](https://github.com/zed-industries/gpui/pull/539) by Alex Nikolaev converts the 1-based `aria_position_in_set` to
  AccessKit's 0-based index.
- [#638](https://github.com/zed-industries/gpui/pull/638) by Koimsurai gives the root node the bounds of the window. The
  fork rounds them to whole device pixels like every other node.
- [#751](https://github.com/zed-industries/gpui/pull/751) by Fardad Mohammadi rounds node bounds to whole device pixels.
  In a mirrored window the fork rounds first and mirrors the device pixels, so
  a node still matches its painted quad ([#22](https://github.com/thisisgm/gpui-omarchy/pull/22)).

### Test platform

- `TestPlatform` keeps credentials in memory, one entry per URL, and each app
  has its own store. `TestAppContext::fail_next_credentials_write`,
  `fail_next_credentials_read`, and `fail_next_credentials_delete` each queue
  one failure that leaves the store unchanged. `reset_credentials` clears the
  store and the queued failures.

## Wave 1C Linux X11, Wayland, and GPU diagnostics

### X11 pointer and input method

- [#1007](https://github.com/zed-industries/gpui/pull/1007) by Riccardo Bartoli reads XInput2 pointer positions as 16.16
  fixed point: one pixel is 65,536 units, not 65,535.
- [#836](https://github.com/zed-industries/gpui/pull/836) by BlueCannonBall keeps scroll valuators as 64-bit integers, so
  small wheel movements survive a large cumulative position.
- [#944](https://github.com/zed-industries/gpui/pull/944) by hiro-torii ignores an empty XIM preedit when the field has no
  marked text. The fork has no shared `ImeInput` for X11, so
  `apply_xim_preedit` holds the rule. Compose and dead keys are unchanged.

### X11 drag and drop

- [#533](https://github.com/zed-industries/gpui/pull/533) by Lukas Wirth prefers `text/uri-list` over plain text, for types
  listed in `XdndEnter` and in `XdndTypeList`.
- [#947](https://github.com/zed-industries/gpui/pull/947) by zzwong uses the position that the source sent, not the pointer
  position at the time the message is handled.
- Fork: `x11/dnd.rs` holds the state of the drag over a window and builds the
  replies to its source. `XdndStatus` and `XdndFinished` now say whether the
  drop is taken. A drag is rejected, with no action, when it offers no readable
  type, when its source cannot convert the data, when the data holds no `file:`
  URL, or when a modal child blocks the window. An accepted drop is always a
  copy, because dropped files are only read. While the data is still on its way
  the status accepts, and a second status takes that back if the read finds no
  file. A drop that arrives before its data waits for it, and `XdndFinished`
  follows the delivery.
- Fork: the data is requested once per drag, through a requestor window that
  lives as long as the read. A late answer to an earlier drag, a failure
  included, goes to a window that is gone. A failure may leave out its target,
  as Qt does, but it must name the right requestor and selection. Data must
  have the requested type (or a text encoding, for a text type) and is read
  whole, up to 64 MiB. Data sent in parts (`INCR`) is refused. A source that
  does not answer in 2 seconds is refused.
- Fork: a drag ends once, whoever ends it. If the source had dropped and the
  window closes, or a new drag arrives, or the data does not come, the source
  gets a negative `XdndFinished`. The app forgets the files even when a modal
  child blocks the window, so they cannot join the next drop.
- Fork: `App` records the window that dragged files entered. When that
  window closes, GPUI forgets the files before the close observers run, so
  they cannot reach a window that opens later. Closing another window leaves
  the drag alone. This applies on every platform.
- Fork: a draw takes the active drag out of `App` while it runs `can_drop`, the
  drag-over styles and the drag's view. `App::with_active_drag` puts it back
  only if it is still the active drag: that code neither stopped it, closed
  its window, started another one, nor gave another one to the platform.
- Fork: every drag has an ID that is never used again, and a drag that the
  platform takes keeps its ID there. A drag that starts in the app replaces the
  platform's one, whose drop, exit, end and closed source window then leave the
  new drag alone. A payload goes out only with the drag that it was made for,
  and a mouse up drops or ends only the drag that was active when it began, even
  while a draw has that drag out of its slot.
- Fork: a drag that comes back is known by its offer, not by its window or its
  paths. On Wayland the source offers one more type, `pid/drag/` and a random
  number. `DragToken` compares it when an offer enters, until the drag is
  dropped, and `DataOffer` keeps it out of the types that the app sees. A match
  arrives as `FileDropEvent::OwnDragEntered`, which restores the drag in its
  source window. Any other offer there arrives as `Entered`, suspends the old
  drag, and brings its own files. If a draw has the old drag out of its slot,
  that drag cannot be suspended and ends instead. Older versions skip `pid/`
  types. `DataOffer` keeps the token as a number, read only from the exact type,
  and a motion does not copy the offer.
- Fork: `App::admit_file_drop` decides once per platform drag event whether the
  drag may act in the window. While a drag that began in the app is active it
  may not: no mouse event is made from the event, no payload or view is
  created, and the new drag's payload callback stays unused. A drag that a
  listener starts during a platform move is not moved or promoted by that move.
  A move or a drop needs an active drag that the platform owns, so an offer that
  was declined stays without effect after the app's own drag ends.
- Fork: `DispatchEventResult::file_drop_accepted` says whether a drop released
  the platform's drag, whether or not a listener wanted it. X11 sends it in
  `XdndFinished`. Wayland refuses the offer without it, unless an
  `App::on_native_drop` callback took the drop.
- `App::on_native_drop` still decides drops on Wayland only.

### X11 windows

- [#302](https://github.com/zed-industries/gpui/pull/302) by zzwong converts `window_min_size` to device pixels.
- [#532](https://github.com/zed-industries/gpui/pull/532) by Lukas Wirth keeps a minimized window's maximized state.
- [#710](https://github.com/zed-industries/gpui/pull/710) by Lukas Wirth opens a window at the requested X position, without
  the 2-pixel offset.
- [#714](https://github.com/zed-industries/gpui/pull/714) by itsfuad reports a window as hidden when the window manager sets
  `_NET_WM_STATE_HIDDEN`. The fork parks its refresh timer on hidden windows,
  and the tick that follows showing the window repaints what was exposed
  meanwhile.
- [#785](https://github.com/zed-industries/gpui/pull/785) by Lukas Wirth implements `Window::set_input_region` through the
  SHAPE extension.

### Wayland windows and keyboard

- [#508](https://github.com/zed-industries/gpui/pull/508) by Lemmy takes the compositor's size when a window leaves the
  maximized state. The saved size is used only when the compositor sends none.
- [#307](https://github.com/zed-industries/gpui/pull/307) by sanford implements `Window::request_attention` through
  xdg-activation, with no input serial and with the app ID if the window has
  one. An active window asks for nothing. The compositor decides what the
  request does: it may mark the window, focus it, or ignore it.
- Fork: a pressed key repeats only if the keymap says that it repeats. A key
  that does not repeat leaves the repeat of another held key alone. A repeat
  rate of zero starts no timer.

### Both backends

- [#776](https://github.com/zed-industries/gpui/pull/776) by Lukas Wirth returns the title of a window from
  `Window::window_title` on X11, on Wayland, in headless windows, and in tests.
- [#575](https://github.com/zed-industries/gpui/pull/575) by V follows the desktop's `font-antialiasing` and
  `font-rgba-order` settings for text in `TextRenderingMode::PlatformDefault`.
  It needs the `xdg-portal` feature; without it such text stays subpixel. The
  fork shares the setting with every text epoch made from the platform's text
  system, and X11 wakes the parked refresh timer to repaint. An application
  that sets its own rendering mode sees no change.

### GPU

- [#919](https://github.com/zed-industries/gpui/pull/919) by Oliver Valiente names the reason each GPU adapter was rejected in
  the error of a window that cannot open. The fork tries Vulkan before GL, so
  the error also keeps the last failure of each backend. The order of attempts
  is unchanged.
- [#703](https://github.com/zed-industries/gpui/pull/703) by Lukas Wirth takes the texture size limit of the new device after
  a device loss.

### Not ported

- [#914](https://github.com/zed-industries/gpui/pull/914) by zzwong is already covered. The fork records each Wayland drag
  position while the dropped data is still being read, and
  `pending_read_retains_latest_motion` tests it.

## Wave 2A headless windows, visual tests, and frame inspection

### Headless windows

- [#960](https://github.com/zed-industries/gpui/pull/960) by Lukas Wirth gives headless Linux apps `HeadlessWindows`: windows
  that tick frames on a coalesced 60 Hz timer, report resizes, keep their
  window mode, and use the platform's appearance. They replace the fork's inert
  headless window. Their scale factor is always 1. They are never active, so by
  default `WindowOptions::inactive_frame_interval` limits them to about 30 fps.
- [#998](https://github.com/zed-industries/gpui/pull/998) by Lukas Wirth adds two features.
  `headless-renderer` gates offscreen drawing without `test-support` and is off
  by default. `text-system` shapes text in headless apps without `wayland` or
  `x11`, which already include it. The Linux platform crate now also builds
  with no backend at all.
- [#962](https://github.com/zed-industries/gpui/pull/962) by Lukas Wirth lets `VisualTestAppContext` and
  `Window::render_to_image` work on Linux. Wayland and X11 windows and the
  headless renderer share one offscreen readback path. The fork's
  `visual_test_platform` draws offscreen when no display is named. It never
  takes `XDG_ACTIVATION_TOKEN` or `WAYLAND_SOCKET` out of the environment, since
  tests start with other threads running. For the same reason the probe for the
  compositor's GPU connects to `WAYLAND_DISPLAY` itself instead of through
  `Connection::connect_to_env`, which takes `WAYLAND_SOCKET`.
- `GPUI_HEADLESS_BACKEND` is the fork's own. `software` accepts adapters of
  `DeviceType::Cpu` only, such as Lavapipe and llvmpipe, `hardware` rejects
  them, and `auto` prefers hardware and falls back to software. `noop` creates
  no wgpu instance, so no graphics driver is loaded, while layout, scenes,
  hitboxes, and accessibility trees are still produced. Another name is an
  error. Unset, headless apps draw nothing and `current_headless_renderer` uses
  `auto`. Windows on a display ignore it.
- Every headless backend uses one wgpu instance and one list of adapters, which
  are never dropped. The Vulkan loader can crash a thread that creates a device
  while another one destroys an instance. With OpenGL, each enumeration wraps the
  instance's one EGL context in a lock of its own, so devices from separate
  enumerations fail with `BadAccess` when two threads draw. A device that replaces
  a lost one comes from the same list. The process keeps a lost device until its
  adapter has a newer one: OpenGL devices of one adapter share a context, and
  dropping the newest device unbinds the vertex array that the others draw with, so
  their frames stay black.

### Visual tests

- `crates/gpui_visual_tests` comes from [#440](https://github.com/zed-industries/gpui/pull/440) by Lukas Wirth and its later
  changes. `render_scenes` draws a catalog of scenes at several scale factors,
  and `compare_scenes` compares two sets of images. Without its `test-support`
  feature the crate has no GPUI dependency, and nothing depends on it.
- The fork adds scenes for mirrored windows, wrapped bidirectional paragraphs,
  hanging spaces, glyph runs kept between frames, and subpixel text. Test
  windows report subpixel support only after
  `simulate_window_subpixel_rendering_support`, so other captures stay
  grayscale.
- `tests/invariants.rs` lets a channel of a translated scene differ by 4, where
  upstream allows 2: `TRANSLATION_TOLERANCE`. Dithering depends on a pixel's
  position in the window and adds up where shadows overlap.
- The mixed runs of `text_shaping` name their font families. The upstream scene
  used the family only to choose a color, so every run was IBM Plex Sans.
- The scenes use only fonts in the repository. The one new font is Noto Sans
  Hebrew, 27 KB.

### Frame inspection

- `Window::rendered_scene`, `rendered_hitboxes`, `rendered_debug_bounds`,
  `frame_cache_stats`, and `last_a11y_update` read what the last frame
  produced. They need `test-support` or the new `devtools` feature. A release
  build without either has neither the methods nor the state behind them.
- `Window::set_a11y_inspected` builds the accessibility tree without assistive
  technology. Like assistive technology, it turns off view caching. The
  platform receives no tree that it did not request.
- `NodeDebugInfo` names the element, the view, and the source location behind
  each accessibility node. The view name of an `Entity<T>` root is now the name
  of `T`. View names are recorded only while a tree is built, and each tree
  starts without the names of the last one.

### Tests

- The `bench_metrics` page fault test maps its own pages with huge pages
  turned off and expects one fault for each page. The old test touched a heap
  buffer, which a few 2 MiB huge page faults could cover.

### Right-to-left text

- cosmic-text 0.19's no-wrap layout skips a leading span whose direction
  differs from the paragraph. GPUI uses cosmic-text's word-wrap path with
  no width limit for those paragraphs. This keeps leading digits in Hebrew
  and Arabic text and preserves their original UTF-8 byte indices. GPUI
  still controls actual line breaks.

### Not ported

- The macOS and Windows parts of these changes, the GitHub Pages site and daily
  workflow of the visual tests, and their Arabic, Devanagari, CJK, and
  placeholder fonts. No scene shows joined Arabic letters, Devanagari clusters,
  or CJK text.

## Wave 2B devtools

`crates/gpui_devtools` is the fork's own, with no upstream counterpart. Nothing
depends on it, and it adds only itself to `Cargo.lock`. Its
[README](crates/gpui_devtools/README.md) describes the rules, flags, and
methods. Without its `test-support` feature it depends on no GPUI crate.

### Changes to `gpui`

All of these need `test-support` or the `devtools` feature. A release build
without either has neither the methods nor the state behind them.

- `Window::rendered_texts` returns the text of the last frame: each shaped line
  with its font size, the painted bounds of its rows, and its clip. It is
  recorded only while `Window::set_a11y_inspected` is on. A bare `LineLayout` has
  no string, so it is left out.
- `Scene::non_finite_bounds` lists primitives painted at a position or size that
  is not finite. Most of them are culled, so the scene does not show them.
- `Window::rendered_frame_id` identifies the last frame.
- `Window::reserve_frame_statistics` makes room in the profiler's histograms of
  one window for frames of up to an hour. They otherwise grow with the slowest
  frame so far, which would make allocation counts depend on time.
  `App::reserve_all_window_frame_statistics` does so for all open windows in one
  pass that runs no effects. Without the `profiler` feature both do nothing.
- `Window::perform_a11y_action` acts on a node as assistive technology would.
- With `test-support`, `TestAppContext::platform().window(handle)` returns the
  test window behind a handle, to resize it or change its appearance.

### What the crate does

- `FrameLinter` has 15 rules over the accessibility tree, scene, hitboxes,
  text, and pixels of a frame. `LowContrast` measures rendered pixels, not
  declared colors. A rule that could not run is reported as skipped.
- `FrameTape` and `CountingAlloc` hold frames to an allocation budget.
  `Host::record` reserves the frame statistics of the windows that are open when
  a step begins, not those of a window that the step opens.
- `FractionalTextSystem` measures text without fonts, in exact fractions.
- `Harness` adds the `--gpui-*` flags to an app. It runs on `TestPlatform` with
  a virtual clock, never changes the environment, and closes its windows on
  success and on failure.
- The inspector's socket gets mode 0600 before it is bound, so its file never
  has another mode. Its path is opened with `RESOLVE_NO_SYMLINKS`. The socket is
  bound in a new directory with mode 0700. It moves to its path once a connection
  to the file has arrived at the listener, so no other socket is taken for it. On
  exit the file is first moved to such a directory, and only removed if it is the
  one that was bound. Both moves need `RENAME_NOREPLACE`. This assumes that no
  other process of the same user changes the private directory between the check
  and the rename or unlink. A kill, or an ordinary error after the bind, can
  leave a `.gpui-inspect-*` directory behind.

### Known limits

- The tools drive windows of the test platform. They do not attach to a window
  on a real display.

## Wave 3A memory reclamation

A window's buffers grow to the largest frame it ever drew and used to stay that
large. They now shrink while the window rests. This adds no dependency.

### When a window trims

`crates/gpui/src/rest.rs` decides, without reading a clock:

| State | Entered | Keeps |
| --- | --- | --- |
| `Active` | the window draws | everything |
| `VisibleIdle` | 10 seconds without a frame | what recent frames needed |
| `Hidden` | the platform hides the window, or opens it hidden | after 1 second, what the last frame needed |
| `Pressure` | the platform warned of low memory 1 second ago | what the last frame needed |

A window trims once at each level until it draws again, and waits 30 seconds
before it repeats one. "Recent" is a high-water mark that falls by a sixteenth
with each frame. A visible window that keeps drawing trims only under pressure.
A warning stays in force until the full trim it asks for, also if that has to
wait out the 30 seconds. Nothing checks whether memory is still low by then.

`crates/gpui/src/app/memory.rs` has one timer for all windows. Each time it runs,
it trims every window that is due and then the arenas once, in one app update,
at most ten times a second. If the app is in use just then, it tries again a
second later. A window that keeps drawing allocates nothing more in its frames.
The timer itself allocates each time it is set, about every 10 seconds for such
a window, and an app whose windows all rest has none.

### What it trims

- The lists of a frame and its scene, and the renderer's staging buffer and path
  lists. Each shrinks only if it holds more than twice what is kept and more
  than 4 KiB. A window has two frames that take turns, and a full trim sizes both
  by the one on screen.
- The arenas for elements and events. They drop every chunk past those kept.
- The GPU instance buffer, to the next power of two, so it can halve, but not
  below 2 MiB. It grows up to 256 MiB. A frame that outgrows it halfway counts
  with all of its bytes.
- Glyph and SVG tiles of the atlas. A window stamps the tiles it shows every 64
  draws and before a trim. An idle trim removes those last stamped more than 256
  draws ago. As stamps are samples, a tile may have been on screen up to 63 draws
  after its last one. A full trim removes all that are not on screen. If a glyph
  goes, the atlas generation changes, so cached glyph runs and replayed views are
  built again. Images stay, because the window already limits those.
- The heap of glibc, with `malloc_trim(0)` on a background thread, 2 seconds after
  the job is queued. A warning queues it before the windows trim, so it can run 1
  second after their trims. One job covers all trims until it runs, and it checks
  when it runs that the last one started at least 30 seconds ago. Other
  allocators are left alone.

### Low memory on Linux

`App::on_memory_warning` now works on Linux. A thread of its own, in
`crates/gpui_platform_linux/src/linux/memory_pressure.rs`, uses the first of
these that works:

1. A trigger on `/proc/pressure/memory`: tasks waited for memory for 200 ms
   within 2 seconds. The kernel wakes the thread, so it never wakes on its own.
   Linux 6.4 and later allow this without privileges.
2. The averages in that file, every 10 seconds: 10% for `some`, 5% for `full`.
3. `MemAvailable` in `/proc/meminfo`, every 10 seconds: 5% of `MemTotal`.

If the app's cgroup v2 has a limit in `memory.high` or `memory.max`, its
`memory.pressure` is watched the same way. Without a trigger, it also has to use
90% of the limit. Files that are missing, unreadable, or malformed count as no
pressure, with one exception: a cgroup that uses 90% of its limit counts as low
if its `memory.pressure` can't be read. When a cgroup is removed, its trigger
reports an error together with an event. That is no warning: only this trigger is
dropped, and the one for the system stays. While memory stays low, a warning
comes at most every 10 seconds. Windows trim after the app's own observers ran.

### Turning it off

`GPUI_DISABLE_MEMORY_RECLAIM=1` in the environment stops all trims, to find out
whether one causes a problem. Unset, empty, and `0` leave them on. It is read
once, when the app starts. The app's `on_memory_warning` observers are still
called. At the `debug` level, `gpui` logs each trim with its state.

### Arena

`Arena::force_clear` allocated 24 bytes at the end of each app update. It now
makes a new validity flag only if an `ArenaBox` outlived the clear. An idle
window allocates nothing, and the devtools tests hold it to that.

### Known limits

- The layout engine, the text layout cache, tab stops, and images that are off
  screen (up to 64 MiB per window) are not trimmed.
- Limits of a parent cgroup are not read. The kernel's stall information for the
  whole system still covers them in part.
- The monitor does not notice a cgroup limit that is set after the app started,
  or another cgroup that the app is moved to.
- Without a trigger the monitor wakes every 10 seconds, also when the trims are
  turned off.

## Wave 3B partial presents, compact glyphs, and shared pipelines

Three changes to `crates/gpui_renderer_wgpu`, and a call to it from the Linux windows
that lose their contents. What a window shows stays the same, pixel for pixel. This
adds no dependency.

### Partial damage on present

A present now tells the compositor which parts of the window changed, through
`Queue::present_with_damage` of wgpu. The window is still drawn as a whole.
`src/damage.rs` compares the primitives of each frame with those of the last one:

- A primitive is known by a fingerprint, a 64-bit hash of everything that decides its
  pixels. `CommonOrder` finds a drawing order that both frames share, and what is in it
  counts as unchanged. The areas of all other primitives, old and new, are damaged, so
  an element that is inserted, removed, or moved in front of others does not damage the
  rest.
- The shared order is not always the longest one. Primitives with the same fingerprint
  are paired in the order they come, and the longest order among these pairs is taken.
  If the same primitive is drawn several times, more can be damaged than what changed.
- An area is the bounds within the content mask, one pixel wider on each side for
  antialiasing. The bounds of a shadow include how far its blur reaches. Those of a
  transformed sprite come from its four corners, computed as in the shader. If a corner
  is not finite, or a term of it is so large (2^20 pixels) that rounding could matter,
  the sprite counts as covering the whole window.
- A sprite is also damaged if its atlas tile is uploaded again, because a new image
  can take the place of a removed one. The uploads are in a hash map with an entry for
  each texture, so this takes one lookup for each upload and each sprite. It is skipped
  if the whole window is damaged anyway.
- At most 8 rectangles are reported. Those that touch are joined, and so are the
  closest ones if there are more.
- Everything is damaged in the first frame, after the surface is configured or
  replaced, at a new size, after a change of the atlas generation or a released atlas
  texture, and if more than 60% of the window changed. A new alpha mode configures
  the surface. A new scale moves most primitives.
- Everything is also damaged when a window may have lost what it showed.
  `WgpuRenderer::invalidate_damage` does that. An X11 window calls it for each `Expose`
  and when it is shown again, because an X server drops the contents of an unmapped
  window and Mesa copies only the damaged part of a present. A hidden window keeps this
  until its next frame. A Wayland window calls it when it is no longer suspended.
- A frame that ran into a GPU error counts as presented, but it can have shown anything.
  The next frame finds the error and damages everything.
- Damage adds up over frames that are not presented, until a present works.

This needs Vulkan with `VK_KHR_incremental_present`. Elsewhere nothing is compared,
and presents stay whole. `GPUI_DISABLE_PARTIAL_DAMAGE=1` in the environment turns it
off, to find out whether it causes a problem. Unset, empty, and `0` leave it on. Each
window reads it when its renderer is created.

### Compact glyphs

A `MonochromeSprite` is 112 bytes, and a frame of text has thousands. Most of them are
now uploaded as 24-byte instances: a position, a size, a place in the atlas, and the
index of a 32-byte style with the color and content mask. `src/compact_sprites.rs`
packs each batch as a whole, so there are as many draws as before. A batch stays as it
is if it has more than 64 styles, a sprite with a transformation, or one whose size is
not a whole number of pixels. So do all batches without storage buffers. The compact
vertex shader expands an instance to a full sprite and then runs the same code.

A frame of 5,000 glyphs in 8 colors uploads 120,576 bytes instead of 560,336.

### Shared pipelines

`WgpuContext` keeps the pipelines of its device, one set for each target format,
alpha mode, and sample count, and for the depth prepass of tests. All windows of a
context use them, so a second window compiles nothing, and neither does one that
becomes transparent and opaque again. The pipeline for subpixel text is still built by
the first frame that needs it, once for all windows, and sets that differ only in the
alpha mode share it. The device keeps its sets until the context and every renderer on
it are gone. A context that replaces a lost device starts with none.

### Known limits

- Subpixel sprites, the text of opaque windows on a display with subpixel order, are
  not packed.
- Comparing frames takes CPU time for each primitive: 0.06 ms for 5,000 glyphs where one
  highlight changed, and 0.22 ms where every glyph moved. Packing 5,000 glyphs takes
  about 0.04 ms.

## Wave 3B-2 notification thread and backdrop blur

Two changes: Linux notifications can be replaced and dismissed, and an element can blur
what is behind it. `Cargo.lock` and the dependency trees stay the same.

### One notification thread

`crates/gpui_platform_linux/src/linux/system_notifications` used to start a thread and
open a D-Bus connection for every notification, and each thread waited until its
notification was gone. `dismiss` did nothing. Now one thread with one connection serves
them all:

- The first notification starts the thread, `gpui-notify`. Until then there is neither a
  thread nor a connection, and `dismiss` starts nothing.
- The thread remembers which id the server gave to each tag. A tag that is shown again
  passes that id as `replaces_id`, and `dismiss` passes it to `CloseNotification`.
- It forgets a notification when `NotificationClosed` arrives, when it is dismissed, when
  the server leaves the bus, and when 128 newer ones are known. An id only counts together
  with the unique bus name of its server, since a restarted server gives out the same
  numbers. A call with an id goes to that name, so it never reaches another server. If the
  server is gone, a notification is shown again as a new one, and a dismissal is dropped.
- The key of a button has the number of the notification in it. A late click on a
  notification that was replaced is never taken for a button of the new one.
- The `desktop-entry` hint is the identifier from `App::set_app_identity`, without
  `.desktop`. The `activation-token` hint is the token the app was started with, until a
  window has used it. Both are left out if there is none.
- The app never waits for the bus. Up to 64 commands wait in a channel. If the server is
  stuck and the channel is full, further ones are dropped with a warning.
- A command may take 10 seconds, with all that it needs: to connect, to subscribe, to send,
  and to get the answer. After that the connection is closed, since a part of a message may
  have been sent. The next notification makes a new one, as it does after the bus was lost.
  What was shown over the old connection can't be replaced or dismissed any more. Without a
  bus, each notification logs a warning.
- The thread opens the Unix socket of the bus itself and never blocks in `connect`. While the
  queue of the bus is full, it tries again every 20 ms until the command is out of time. The
  `connect` of `zbus` blocks a thread of a pool, which would stay there with its socket.
- When the platform is dropped, the thread has 1 second to finish what it was sent. Then it
  ends, whatever the bus does. Nothing joins it, so quitting never waits for a bus.
- The connection has one stream for everything that arrives, and asks for signals with
  `AddMatch` itself. The `MessageStream::for_match_rule` of `zbus` 5.19 leaves a task to the
  connection when it is dropped. Without an executor thread nothing runs that task, and it
  would keep the socket open.

It uses the `zbus` that `ashpd` brings. The notification worker replaced
`notify-rust`, which has been removed from the manifests and lockfile.

### Backdrop blur

`Styled::backdrop_blur(radius)` blurs everything painted before the element within its
rounded bounds, like `backdrop-filter: blur()` in CSS. `Window::paint_backdrop_blur` does
it for custom painting. What is painted later, such as the background, border, and content
of the element, stays sharp on top. The radius is the standard deviation, and at most
256 device pixels.

`BackdropBlur` is a primitive of the scene:

- It is ordered after everything it can read, and so is what overlaps it later. Batches are
  not merged across it.
- `BackdropBlurKernel` turns the radius into 1 to 8 levels and a distance between samples.
  Its `reach` says how far away content can be and still matter.

`src/wgpu_renderer/backdrop_blur.rs` draws it with a dual filter. The area around the blur,
clamped to the window, is halved in size once for each level with 13 samples a pixel, and
doubled as often with 9. The largest difference from a true Gaussian at a sharp edge is
0.034 of its height, at a radius of 12.7. This was measured for radii from 1.5 to 24 pixels
in steps of 0.1, and not for larger ones.

- A pass cannot read what it draws into. A frame that shows a blur is therefore drawn into
  a texture that is copied to the window at the end. Each blur ends the pass, filters, and
  begins another one.
- The result replaces what is behind it within the corners and the content mask. It
  replaces alpha too, so a translucent window stays right.
- The levels are textures with sides of a power of two. All blurs of a frame share them.
  What a blur looks like does not depend on their size.
- Nothing exists before the first blur: no pipeline, texture, buffer, or shader module. The
  first frame without a visible blur lets go of the textures, and so do every trim of
  Wave 3A and a new window size. The pipelines stay, shared by all windows of the device.
- The shader is compiled to SPIR-V in `build.rs` like the others. OpenGL gets the WGSL.
- The opaque quad prepass is only compiled for tests on Linux. A frame that shows a blur is
  drawn without it, because the depth target does not outlive a pass.

Partial damage follows blurs. If something changes within reach of an unchanged blur that
is drawn after it, the part of the blur that shows the change is damaged as well, and so on
for a blur over that one. This covers new atlas uploads too. A change that is out of reach,
or in front of the blur, does not damage it. The changes are followed once through the frame
in drawing order, as at most 8 rectangles, so each blur takes the same small time however
much changed and however many blurs there are. A blur that is not drawn takes none.

### Known limits

- Each blur adds 2 render passes for each of its levels, so at most 16: up to 15 that filter
  and one that continues the frame. A frame with any blur also ends with one full copy. That
  makes 1 pass without a blur, 18 with one of the largest radius, and 34 with two. This was
  not measured on a hardware GPU.
- The blur sees only this window. What is behind a window is up to the compositor, see
  `WindowBackgroundAppearance::Blurred`.
- Only the wgpu renderer draws it. Others leave the content sharp.
- An element's own shadow is painted after its blur, so it is not blurred.
- Whether a notification server uses the hints is up to the server.

## Wave 5C-3 text layout and fonts

- Port upstream #519 with one visual row model for painting, alignment, and
  coordinate queries. A row borrows its glyphs. Wrapped bidi rows keep their
  fork-specific reshaping and caret stops, and placement keeps the UAX #14
  hanging-space rules. Soft-wrap carets expose both affinities. Hard and soft
  rows share the line-clamp budget, including when truncating at a hard break.
- Port #313, #359, #380, #469, and #471 for named and intermediate weights,
  ordered fallback faces, Unicode cmap selection, and fallback-only faces
  without an m. Font IDs continue to carry their locale epoch. Linux installed
  faces still load on demand, and custom font bytes survive epoch replacement.
- Port #319, #385, #386, #417, and #430. Requested fonts define line metrics,
  and the missing-glyph sink receives the whole grapheme and its spacing class.
  Swash routes COLR layers and embedded color glyphs to the color atlas. COLRv1
  outlines use the text color. The shared face metadata uses the existing
  Skrifa dependency. Feature tags are validated and the legacy Zed family
  aliases are removed.
- Port #484 and #363, retaining glyph order inside an RTL cluster and fixing the
  order of adjacent RTL clusters shaped in different fonts. Keep the fork's
  no-wrap workaround for a leading span that opposes the paragraph direction.
- Port #527, #639, #930, and #942 for fractional measurement limits, raster
  clipping, OpenType bounds, negative subpixel origins, and correct baseline
  descent. Keep the BGR LCD defaults, four horizontal glyph variants, and
  cross-frame tile reuse. Raster clipping keeps cached views' replay bounds.
- Port #1134 and #1203 for partial family overrides and coalescing decorations
  by their resolved colors. Text fading, cap trimming, and fractional test
  layout stay on the existing platform and rendering paths.

Apple, Windows, and web backend changes are outside the Linux scope. The port
uses the existing font cache, layout keys, bidi reshape and UAX #14 wrapping,
and keeps the optional dependency graph.

## Wave 5C-4 platform, clipboard and input

Linux and shared changes were selected from upstream
`20a819b73dec78cdbbe7cdf08584f929d6a16b77`.

| Upstream | Port and fork adaptations |
| --- | --- |
| #350 | Pass `WindowBounds` as the sole initial geometry. Keep the fork's pre-commit Wayland and initial headless state, with the existing fallback for other windows. Skip Windows window management. |
| #366 | Use optional sample time for touch velocity and dispatch time for other gesture timers. Keep Wayland's touch-to-pointer and phased scroll path. Skip iOS and browser clock conversion. |
| #435 | Keep the device-pixel stroke width and use unrounded scaled thickness for the wave geometry. Keep the instance stride and pass the wave thickness from vertex to fragment in both wgpu instance transports. Skip Apple and Windows shaders. |
| #449 | Read keymap bytes before the first NUL. Keep the previous keyboard state when a keymap fails to load and keep the existing missing-keymap guards. The Wayland feature uses the existing memmap2 dependency version. |
| #541 | Cancel modifier taps on other inputs, caps-lock transitions, and activation changes. Keep keypad and physical-key metadata on real events and use keyboard modality on a synthesized tap. Wayland activates the focused window on keyboard enter even when the seat has no keymap. |
| #551 | Port shared bounds and display updates and X11 placement. Keep the existing renderer sizing and ConfigureNotify synchronization. Skip macOS display wake and native Apple and Windows setters. |
| #553 | Move menu ownership to App and put the keyboard mapper on the active layout. Keep the XKB mapper, layout generation, and existing fork optional capabilities. Skip upstream release workflow instructions. |
| #645 | Set Wayland title and app ID at toplevel creation while keeping the first empty commit ahead of renderer creation. |
| #715 | The existing X11 selection and Wayland source already send typed image bytes through the MIME snapshot. Keep those transports and test a mixed image and text offer. Skip the upstream single-image clipboard helpers. |
| #770 | Gate protocol-specific methods using GPUI's resolved features and retain deprecated application fallbacks. Keep shared fork frame, rest, drag, input area, and rendering hooks. Skip foreign backend implementations and their release tooling. |
| #763 | Apply cursor-hide policy to text committed or composed through PlatformInputHandler. Keep the full Wayland v3 batch and XIM empty-preedit guard, and use the pointer-press path for compose completion. |
| #780 | Resolve a single executable name beside the current program through the shared helper. Skip Windows extension handling at the backend call site. |
| #796 | Remove Zed service routing, action namespaces, and secondary-window size policy. Linux stores and looks up caller-supplied credential keys. Keep the fork's credential feature gate and headless environment aliases. Credentials saved by earlier builds used the `url` attribute and require migration to `credential-key` or a new sign-in. Skip foreign backend names and private pasteboard metadata. |
| #822 | Resolve page deltas against each scrolled viewport, including scroll axis redirection and the inspector. Keep mirror and presentation transforms. Skip Windows wheel configuration, browser event conversion, and their native tests. |
| #885 | Forward the optional starting folder through the test platform and the Linux portal path. Resolve relative or unreadable directories on the background executor. Skip Apple and Windows picker implementations. |
| #940 | Preserve the fork's US-position table and verify the angle bracket mappings with a non-Latin XKB group. |
| #945 | Add the illumos OS identity and headless facade path. Wayland and X11 remain Linux and FreeBSD features. Skip upstream documentation site changes. |
| #965 | Route standard and primary selections through ClipboardKind and retain deprecated App aliases. Keep native ownership, async acquisition, error reporting, and MIME negotiation. Skip foreign backend implementations and the fork's unused legacy X11 adapter. |
| #994 | Let the backend report hover and default quit behavior. Share typed-character matching and keep Linux layout-specific binding display, round-tripping, and AltGr handling. Skip foreign backend implementations. |
| #1160 | Guard both XKB reads, retaining the old state on a failed refresh. Keep X11 keyboard repeat and event processing. |
| #1195 | The fork already reads the entire drop property up to its bounded transfer size and rejects truncated replies. Keep that bound and the XDND replies, and test a URI list over 4 KiB. |
| #1216 | Clamp Wayland drawable size while preserving compositor-assigned layer-shell protocol sizes, deferred configure handling, and presentation feedback. |
| #1238 | Track whether the pointer is inside while retaining its last position. Keep the fork's successfully presented hitbox selection, mirrored captures, and native drag exit ordering. Skip web and Windows pointer-enter changes. The pointer hover callback exposes PointerHoverChange with separate enter, exit, and pending-exit events. |

Range-only input handlers receive selection offsets through the default
`set_selected_text_range_with_direction` method. Direction-aware handlers
receive both offsets and the active end from Wayland text-input-v3.
`Keystroke` retains its defaulted `is_keypad` and `us_key` fields.

## Wave 5C-5 frame records and core UI

Linux and shared changes were selected from upstream
`20a819b73dec78cdbbe7cdf08584f929d6a16b77`. Foreign backends, upstream
release-note fragments and shader workflow edits are outside this port.

| Upstream | Port and fork adaptations |
| --- | --- |
| #648, #609 | Own paint operations, ordered hitboxes, tooltips, input handler checkout, pointer and tab effects, touched element states, and sparse accessibility captures in a persistent FrameRecord tree. Preserve cumulative device-pixel shifts, cache identity for memo, completed-paint eligibility, and flattened scene snapshots. The fork retains frame-local dispatch, deferred draw, text layout and mirror/present projections, including per-mask transforms and the last successfully presented pointer state. Cache reuse remains available with AccessKit active. Adapt the four cached-tree oracles to the fork test context and retain the existing renderer damage and devtools tests. |
| #309, #310 | Reuse glyph paint preparation by font and color with the fork's placed visual rows, clipping, fade, and RTL shaping. Replay paint from records directly into the scene, with the existing reusable layer buffers and ordering scratch. |
| #333, #436 | Cache the raw layout origin beside its absolute snapped bounds and clamp painted radii against the snapped quad. Retain the fork's absolute-edge rounding and shader clipping. |
| #434 | Supply intrinsic text baselines to Taffy for flex alignment. Preserve the fork's text trimming and measurement setup. Baseline-aligned text moves vertically in the text baseline and shaping catalog scenes. |
| #411, #534 | Keep stable hitbox slots for mirroring while ordering nested deferred hits by paint priority. Retain fork present deferral and platform-control hitboxes, replaying the latter in paint order. |
| #423, #559 | The fork already rolls back accessibility capture and requires a completed paint. Keep those checks, rewind the active record on transactional prepaint rollback, and invalidate a reused projection until its paint completes. |
| #464, #518, #594, #933 | Register interactive text listeners every draw and report hover re-entry and exit. Install active and group-drag feedback on elements without other pointer handlers; preserve fork hover events and replay group binding across records. |
| #556, #563 | Release cancelled subscription callbacks outside registry borrows and restore the previous task profiler timing when nested polling exits. |
| #560, #756, #845, #1126 | Keep existing list scroll intent through intrinsic measurement and visible range clamping. Apply the uniform height to new and invalidated rows and retain measured row bounds and the fork's sticky header summaries. |
| #590, #846, #924 | Add named styles and explicit angle constructors. Keep deprecated percentage rotations for callers and preserve fractional display formatting. Round color channels while retaining the fork's BGRA unpremultiplication behavior. The application and scheduler API changes near #924 belong to the next wave. |
| #604, #608, #617 | Extract reusable assets, geometry, paths, easing, and transformation types. Limit visibility where Linux and shared callers permit it and retain public fork inspection, profiler, headless and compatibility types. Skip Apple and Metal build-script paths and the upstream shader-publish workflow. |
| #610, #611, #612 | Move drag transitions into App, tab registration into Window and reusable interactivity out of Div. Retain native drag exit timing, the compact arena-backed Div state, and fork scroll, tooltip and hover behavior. |
| #621, #622 | Move style painting into Window, preserving backdrop blur. Decouple atlas and scene data from Window and platform implementations. Keep fork native-view and image lifetime hooks. Skip Metal paths and shader-publish workflow updates. |
| #623, #624 | Separate focus handle lifetime and dispatch from window policy. Keep modal focus restore, the window dispatch profiler and existing action propagation. |
| #759, #799, #810 | Ignore held activation after focus transfer, avoid installing an empty invalidator on notify, and add in-place drawing state access for the image, text, animation and interactivity paths. State checkout still supports the fork's cached view and text layout lifetimes. |
| #948, #950, #980, #981, #982 | Clear hover in keyboard modality, preserve key context grouping, reject malformed predicates and keystrokes, and apply overlapping highlights in order. |
| #1125, #1133, #1157, #1163, #1201 | Keep oversized tooltips at the far edge, report scrolled child positions, skip invalid proxy values using existing HTTP client features, avoid a re-entrant example focus update, and guard degenerate object-fit sizes. |

The memory pressure path trims pooled record buffers with the same
high-water policy as the frame projections. Full trim drops the spare pool.
The scheduler and test context stay on the pre-5C-6 APIs.

## Wave 5C-6 scheduler and application contexts

The Linux scheduler still dispatches foreground work through calloop, grows
the fork's existing cooperative worker pool on demand, and services delayed
runnables on its timer thread. Timers now return `Timer`. Blocking work has a
separate pool, and dedicated sessions keep local futures and their cancellation
on their named thread. The scheduler keeps Linux thread priority and the
fork's timed-wait lock-order regression. Scoped background execution was
removed with upstream #482.

This ports the Linux and shared portions of #352, #475, #480, #482, #768,
#771, #804, #968, #972, #991, and #993. The scheduler uses the upstream
`async-task` revision for `WeakWaker`, which is absent from crates.io 4.8.0.
The WebAssembly thread package is excluded.

Application configuration now builds the app at launch. Embedded callers use
`ApplicationHandle` with scoped read and update access. `WindowContext` and
`GlobalContext` carry the deprecated `VisualContext` and `BorrowAppContext`
aliases. The embedded test harness uses a `TestAppContext` builder, owned
visual contexts, and a deterministic scheduler session per app. Call
`run_frame()` for one display tick or `run_until_parked_with_frame()` to
drain tasks around it. `run_until_parked()` only drains tasks.

This ports #888, #890, #893, #920, #921, #922, #925, #926, #931, #935, #936,
#938, #957, #961, #963, #966, #995, and #1220. The simulated platform tracks
input and placement and keeps the per-app credential store and queued
one-shot failures. The test macro still cleans up sibling apps after a panic.
Devtools and the visual catalog use the same headless test builder and keep
the fork's text system, renderer selection, frame feedback, and memory
reclamation hooks.

## Wave 5C-7 validation

The final Wave 5C upstream base is `20a819b73d`. The fork's `gpui` package
omits `links = "gpui"`, allowing Cargo to resolve Kit's optional GPUI Fast
alongside the official GPUI family in the lockfile. The empty
`gpui_scheduler/wasm-threads` feature lets Cargo resolve the web backend's
feature request on Linux without adding `wasm_thread`.

With `longbridge/gpui-kit` at `1f2938c2a321dfd5de0bdfd0c8f8d88200d35048`
and the crates.io GPUI family patched to this fork, all three Linux profiles
resolved one active `gpui` core with zero resolver errors. The range setter
`set_selected_text_range(Range<usize>)` and defaulted
`set_selected_text_range_with_direction(UTF16Selection)` cleared `E0053`
with Kit's selection handler unchanged.

Pristine Kit reached rustc in every profile. Its base crate reported
`E0061` for the missing scroll viewport and `E0004` for `ScrollDelta::Pages`.
Default and Wayland-only also reported `E0599` for the test scheduler query.
After adapting the base crate, compilation exposed `E0063` for missing
`Keystroke` fields, `E0423` for the private `FontFeatures` constructor and
`E0061` for a carousel scroll viewport. Kit's test helper also needed to
call `Window::draw` directly because the fork clears the arena internally.

| Linux profile with scratch Kit adaptations | `cargo check --all-targets` | `cargo test` smoke tests |
| --- | --- | --- |
| Default Kit features | Passed | 1 passed |
| Wayland-only (`gpui-pre,component`) | Passed | 1 passed |
| Default plus Kit `test-support` and `gpui_semantic`, `gpui_motion`, `gpui_devtools` | Passed | 2 passed |

The smoke consumer tests Kit's exports and action macro. The add-on profile
also initializes Kit and draws a simulated window with the devtools text
system, routes a semantic field key, and exercises a motion primitive.
