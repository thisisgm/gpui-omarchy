# gpui_visual_tests

A catalog of scenes that GPUI renders to images with its real text system and the headless
renderer, without a display. Use it to see how a change affects rendering.

Every scene is a labelled grid in which each cell varies one input, such as a corner radius, a
font size or a scale factor, over a checkerboard with tick marks on whole device pixels. Each
scene's description in `src/scenes/` says what correct output looks like.

The crate comes from [zed-industries/gpui](https://github.com/zed-industries/gpui/tree/main/crates/gpui_visual_tests).
`src/scenes/text_runs.rs` adds scenes for what this fork changes: mirrored windows, wrapped
bidirectional paragraphs, hanging spaces, glyph runs kept between frames and subpixel text.

Nothing depends on this crate. Without its `test-support` feature it doesn't depend on GPUI
either, so it adds nothing to an application.

## Render the catalog

```sh
GPUI_HEADLESS_BACKEND=software cargo run -p gpui_visual_tests --features test-support --bin render_scenes
```

This writes `target/visual-scenes/linux/<scene>[.<frame>]@<scale>x-<backdrop>.png` for every
scene at scale factors 1, 1.25, 1.5 and 2 on a light and a dark backdrop, except where a scene's
variants in `catalog()` leave out images that would repeat others, and a `manifest.json` that
lists the images with each scene's description. Narrow the run with `--scene NAME`,
`--scale FACTOR` and `--backdrop light|dark`, each of which may repeat, and choose the directory
with `--out DIR`.

`GPUI_HEADLESS_BACKEND` chooses the renderer. Use `software` for images to compare: the same
Mesa version draws the same pixels with or without a GPU. With `noop`, no graphics driver is
loaded and nothing is written; a line per frame gives its primitives, hitboxes and accessibility
nodes instead.

## Compare two sets of images

Put each set's `linux` directory under a directory of its own and run:

```sh
cargo run -p gpui_visual_tests --bin compare_scenes -- --baseline DIR --current DIR --out DIR
```

A pixel that changed by more than 2 in a channel fails, and the command exits with 1. New and
removed images are reported without failing. `report.json`, `report.md` and the baseline, current
and difference images behind each failure go to `--out`. No baseline is kept in the repository:
render one from the commit to compare with, on the same machine.

## Tests

`cargo test -p gpui_visual_tests` checks properties that need no reference image, on the backend
that `GPUI_HEADLESS_BACKEND` names or the best adapter:

- `tests/invariants.rs`: rendering twice gives identical images; moving a scene by whole device
  pixels moves its pixels; a cached view looks like one painted anew; filling the sprite atlas
  changes nothing drawn later; content painted in two equivalent ways gives the same pixels; a
  mirrored window reflects its shapes; only subpixel text has colored edges. On a failure, the
  images and a difference image are written under `target/tmp/visual_invariants`.
- `tests/inspection.rs`: every scene reports the same primitives, hitboxes, accessibility nodes
  and cache statistics in a process without a graphics driver, and a failed capture closes its
  window.
- `tests/fonts.rs`: the bundled fonts cover every script sample.
- `tests/compare.rs`: `compare_scenes`'s comparison, on small generated images.

One test is ignored: `a_right_to_left_line_keeps_the_number_it_starts_with` shows that
cosmic-text 0.19 lays out no glyph for a number at the start of a right-to-left line.

## Fonts

The scenes' text system has only fonts in the repository: IBM Plex Sans and Lilex from
`assets/fonts`, `GpuiTestColor` from `crates/gpui/test_fonts`, and Noto Sans Hebrew from
`fonts/noto`. The Arabic, Devanagari and CJK fonts of the upstream crate, 480 KB in the
repository and a 16 MB download, aren't imported, so no scene shows joined Arabic letters,
Devanagari clusters or CJK text.

## Adding a scene

Add a function returning a `SceneSpec` to the module in `src/scenes/` it fits, and list it in
`catalog()` in `src/scenes.rs`. Describe what correct output looks like, and vary one input at a
time. A scene renders at every scale factor on both backdrops unless its `Variants` there say
otherwise. Leave out the dark backdrop for scenes that draw only shapes, and keep it for text,
whose contrast depends on its color. Use only the bundled fonts, images generated or decoded from
bytes in the crate, and no network or system resources. Give the scene several `Frame`s to
capture interaction states or animation steps, driven by real input events and the test
scheduler's clock.
