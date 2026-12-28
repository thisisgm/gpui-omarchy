# gpui_devtools

Checks and drives a GPUI app on Linux without a display:

- a linter for the frames a window draws, with an accessibility audit for WCAG 2.2 AA;
- tapes that record what each frame drew and allocated;
- a text system with exact fractional widths;
- command line flags that render an app's windows, and stories in many variants;
- a JSON-RPC 2.0 socket that inspects and drives a running app.

No other crate depends on this one. Without its `test-support` feature it depends on no GPUI
crate, and only counts allocations and records tapes.

## Add it to an app

`test-support` brings GPUI's test platform with it, so depend on this crate through a feature that
your release build leaves off:

```toml
[features]
devtools = ["dep:gpui_devtools"]

[dependencies]
gpui_devtools = { path = "../gpui_devtools", features = ["test-support"], optional = true }
```

```rust
fn main() -> ExitCode {
    #[cfg(feature = "devtools")]
    if let Some(code) = gpui_devtools::Harness::new().assets(Assets).run_from_env(start) {
        return code;
    }
    gpui_platform::application().with_assets(Assets).run(start);
    ExitCode::SUCCESS
}
```

`start` opens the windows, as it does for `Application::run`. Without a `--gpui-*` flag,
`run_from_env` returns `None` and the app starts as usual. `src/bin/devtools_gallery.rs` is a
complete example.

## Flags

| Flag | Effect |
| --- | --- |
| `--gpui-snap FILE` | Write the window as a PNG. |
| `--gpui-tree FILE` | Write the accessibility tree as JSON. |
| `--gpui-a11y` | Print an accessibility audit as JSON. |
| `--gpui-script FILE` | First run requests, as a JSON list or one on each line: `{"method": "input", "params": {...}}`. |
| `--gpui-size WxH` | Resize the window, in logical pixels. |
| `--gpui-scale S` | Device pixels for each logical pixel, 1 by default. |
| `--gpui-appearance light\|dark` | The system appearance the window sees. |
| `--gpui-stories DIR` | Write every story in every variant. Can't be combined with other flags. |
| `--gpui-inspect-socket PATH` | Serve the inspector on a Unix socket, or on standard input and output if `PATH` is `-`. |

```sh
GPUI_HEADLESS_BACKEND=software cargo run -p gpui_devtools --features test-support \
    --bin devtools_gallery -- --gpui-scale 2 --gpui-snap window.png --gpui-a11y
```

The exit code is 0 if all went well, 1 if an audit found an error, and 2 if something failed. Every
window is closed in each case. `GPUI_HEADLESS_BACKEND` picks what draws, as everywhere in this
fork. With `noop` no graphics driver is loaded: trees and audits work, `LowContrast` is reported as
skipped, and `--gpui-snap` fails. Nothing changes the environment of the process.

An app runs on a virtual clock, which moves only when a script or a client asks for it.

## Linter

`Host::lint` checks the frame a window drew last, and `FrameLinter::lint` checks any `LintInput`
without changing anything. `LintScope` picks the rules: `accessibility`, `frame`, or
`frame_and_hover`, which moves the pointer over each control. The app sees that pointer.

| Rule | Reports | WCAG | In `accessibility` |
| --- | --- | --- | --- |
| `UnnamedControl` | A control has no accessible name. | 4.1.2 | yes |
| `FocusRoleMismatch` | A node takes focus or clicks although its role only presents something, or a control can't take the focus. | 4.1.2 | yes |
| `SmallTarget` | A control is smaller than 24 px and too close to another one, or smaller than 16 px. | 2.5.8 | yes |
| `UnnamedImage` | An image has neither a name nor a description. | 1.1.1 | yes |
| `LabelInNameMismatch` | The text on a control isn't part of its name. | 2.5.3 | yes |
| `DuplicateSiblingName` | Two controls beside each other have the same role, name, and description. | 2.4.6 | yes |
| `DanglingControls` | A node refers to a node that isn't in the tree. | 1.3.1 | yes |
| `LowContrast` | Text has less contrast than 4.5, or large text or an icon less than 3. | 1.4.3 for text, 1.4.11 for icons | yes |
| `NonFiniteDraw` | Something is painted or placed at a position that isn't a finite number. | | |
| `ZeroSizeInteractive` | Something reacts to input but has no area. | | |
| `ClipSlice` | A line of text is cut through its glyphs from above or below. | | |
| `ClipViolation` | Text or a control is cut off at a side, or clipped away. | | |
| `SiblingOverlap` | Two controls beside each other cover each other. | | |
| `RedundantOverdraw` | An opaque rectangle is painted over by another one in the same place. | | |
| `HoverLayoutShift` | Something moves when the pointer hovers a control. | | |

`LowContrast` measures the rendered pixels, so it sees gradients, opacity, and whatever covers the
text. Disabled controls are exempt, as in WCAG. Low contrast of an icon is only a warning, because
WCAG 1.4.11 asks it of icons that carry meaning, and nothing in a frame tells which ones do.

A finding has its rule, severity, WCAG criterion, a message, the node with its element id, view, and
source line, the bounds in logical pixels, and what was measured. A report fails if it has an error.
Rules that couldn't run are listed as skipped, so that a pass never hides them.

`LintConfig` sets every threshold, turns rules off, and changes severities. It can be read from
JSON. A suppression accepts findings on an element and needs a reason: with a blank one it accepts
nothing, and JSON with one is refused. A report lists the suppressions that accept nothing:

```rust
let config = LintConfig::default().suppress(Rule::SmallTarget, "resize-handle", "drag only");
let report = host.lint(window, &config, LintScope::FrameAndHover)?;
assert!(report.passed, "{:#?}", report.findings);
```

## Tapes and allocations

`CountingAlloc` is a global allocator that counts what each thread allocates, and `count_allocs`
measures one closure. `FrameTape` has room for a fixed number of steps, so that `FrameTape::record`
allocates nothing. Each step holds whether the window drew, view cache hits and misses, allocations
and their bytes, accessibility nodes, quads, and sprites.

```rust
#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc::system();

let mut tape = FrameTape::with_capacity(20);
host.set_inspected(false)?;
for _ in 0..20 {
    host.record(window, &mut tape, |_, _| {})?;
}
tape.assert_zero_alloc(5);
```

`assert_zero_alloc` allows no allocation at all, which a window that draws nothing reaches. A step
doesn't move the clock, so it leaves out timers, such as the one with which GPUI gives memory back.
`assert_steady` takes a `StepBudget` instead, for steps that draw. Both fail if `CountingAlloc` isn't
installed or no step is left after the warmup. How long a draw takes doesn't change the count, up to
1 hour per draw: `Host::record` first makes room in the frame statistics of every window that is open
when the step begins, whose tables otherwise grow with the slowest frame so far. A window that opens
during the step gets that room only before the next one.

## Fractional text

`FractionalTextSystem::new(7.375, 16.25)` advances by 7.375 px for each column at a font size of 16.
Most characters take one column, wide ones such as CJK and emoji two, and combining marks none.
Layouts that only work when text has a whole number of pixels then fail the same way on every
machine. It needs no font, and draws characters as solid boxes.

## Stories

A `Story` builds a view for a `StoryContext`. `--gpui-stories` draws each state of each story in
every combination of the `StoryMatrix`: theme, width, scale, and locale, which may be mirrored. It
writes a PNG, a tree, and an audit for each variant, and lists them in `manifest.json`.
`StoryState::prepare` brings a story into a state with real input, such as a hovered button.

## Inspector

`--gpui-inspect-socket` serves [JSON-RPC 2.0](https://www.jsonrpc.org/specification). Each request,
batch, or response is one line. `window` may be left out while a single window is open.

| Method | Parameters | Result |
| --- | --- | --- |
| `hello` | | Name, version, methods, and limits |
| `windows` | | Each window's id, title, size, scale, appearance, and tree revision |
| `tree` | `window` | The accessibility tree and its revision |
| `tree.diff` | `window`, `since` | Nodes added, removed, and changed since a revision |
| `a11y.audit` | `window`, `scope`, `config` | A lint report |
| `find` | `window`, `selector` | The nodes that match |
| `action` | `window`, `revision`, `node`, `action`, `value` or `numeric_value` | The new revision |
| `snap` | `window`, `path` | The size, and the PNG in base64 if no path is given |
| `input` | `window`, `events` | The new revision |
| `wait` | `window`, `for`, `state`, `timeout_ms` | The nodes, once some are `present` or none is left (`absent`) |
| `clock` | `advance_ms` | How far the clock has moved |
| `window.resize` | `window`, `width`, `height`, `scale` | The new revision |
| `window.appearance` | `window`, `appearance`, `mirrored` | The new revision |
| `debug_state` | | What `Harness::debug_state` returns |
| `quit` | | Ends the app after the answer |

A selector has any of `role`, `name`, `name_contains`, `value_contains`, `element_id`, and
`focused`. Events are `{"key": "ctrl-c"}`, `{"text": "abc"}`, `{"click": {"x": 10, "y": 20}}`,
`mouse_move`, `mouse_down`, `mouse_up`, and `scroll`.

A tree's revision grows when the tree changes, and the last 16 trees of each open window are kept. An
`action` names the revision it was chosen from, and is refused if the tree changed since.

| Code | Meaning |
| --- | --- |
| -32700 | The line isn't JSON. |
| -32600 | The JSON isn't a request, or is too large. |
| -32601 | There is no such method. |
| -32602 | The method doesn't take these parameters. |
| -32603 | The method failed. |
| -32001 | The tree changed since the revision of an action. `data` has the current one. |
| -32002 | The revision to compare with isn't kept. |
| -32003 | The backend draws no pixels. |
| -32004 | A `wait` timed out. |
| -32005 | There is no such window or node. |
| -32006 | The node doesn't support the action. `data` has those it does. |

The socket has mode 0600 from the moment it exists, and connections from other users are closed. Its
path may not go through a symbolic link. It appears there once it takes connections, and never takes
the place of a file. A socket that an earlier process left behind is replaced; any other file is
refused. The file is removed when the app ends, but not if the process is killed, and a file that
took its place meanwhile is left alone.

Three limits come with that:

- The file system that holds the socket must support `RENAME_NOREPLACE`, as ext4, XFS, Btrfs, and
  tmpfs do. Elsewhere the socket doesn't open.
- The socket is bound in a new directory named `.gpui-inspect-*` beside its path, and then renamed.
  A process killed in between, or while it removes the file, may leave that directory behind, and
  so may a start that fails after the socket was bound. The next start doesn't remove it, but you
  can.
- Mode 0700 keeps other users out of that directory, but not other processes of the same user.
  Linux can't rename or unlink a file only if it is a certain one. What is said above about whose
  file is published or removed therefore holds only if no such process changes the directory between
  the check and the rename or unlink.

A request may have 1 MiB, a batch 64 requests, and 8 clients can be connected at once. Clients take
turns, one line each, so that none keeps the others waiting with many requests. A client can
read the app's text and make it write PNG files wherever its user can, so treat the socket like a
terminal of that user.

## Limits

- Windows are the test platform's. The tools don't attach to a window on a real display.
- The linter reads what GPUI painted. Text that an app draws glyph by glyph with
  `Window::paint_glyph_run`, or as a bare `LineLayout`, has no string, so its contrast is checked
  like an icon's.
- Content that scrolls may be cut off. The linter takes a hitbox in the place of the clip for a
  scroll container, which is a guess.
- A width or height that isn't a number becomes zero before it is painted. `NonFiniteDraw` finds
  only positions and infinite sizes.
- GPUI caches no views while a window builds an accessibility tree, so record tapes with
  `Host::set_inspected(false)`.
- An audit finds what can be measured. It doesn't prove that an app meets WCAG.
