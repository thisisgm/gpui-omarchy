# Imported test exclusions

The base is `zed-industries/gpui` tag `v0.3.0`. On this base `ci/check.sh`
excludes no imported test, example, benchmark or doctest. Every workspace target
builds under strict Clippy with `--all-targets`, and the workspace library, binary,
test, benchmark and documentation tests run without a skip filter.

The exclusions of the previous `gpui-pre` 0.3.9 base are retired. Their causes
are absent from the 0.3.0 import:

- Missing bundled fonts: `assets/fonts/ibm-plex-sans` and `assets/fonts/lilex` are
  imported, so the SVG and WGPU font tests compile and run.
- Missing performance-test macro, property-test attribute panic, sum-tree random
  test and shader validator: the 0.3.0 crates declare what their tests use.
- Examples, the layout line benchmark and the macro tests: they build against
  the 0.3.0 crate names.
- Documentation examples: every doctest compiles and passes, so the doctest
  filter script and its expected list are removed.
- Logging target-name assertion: passes on the 0.3.0 `gpui_util`.

Scoped `clippy::disallowed_methods` exceptions cover synchronous child-process
tests in `gpui_scheduler`, `gpui_platform_linux`, `gpui_platform`,
`gpui_devtools`, `gpui_visual_tests`, `gpui_renderer_wgpu`, and `gpui`.
The scheduler lock-order test needs piped standard streams. The Linux platform
also has exceptions for application restart and `xdg-open` on a background
thread. `gpui` separately exempts its build script.

## Gates

`ci/check.sh` runs, in order: `cargo fmt --check`; workspace Clippy with all
targets; Clippy on `gpui_platform` with `--no-default-features` and
`wayland,x11,font-kit,multithreaded`; a normal and build dependency check that
rejects `zbus` 6.x, `ashpd`, `oo7`, `notify-rust`, `smol`, `zed-scap`, `scap`,
`jiff`, `icu_segmenter`, and `regex` in that slim build; the fixed item size
integration test; the workspace tests;
the `gpui_platform_linux` library tests with `--no-default-features` and
`wayland,x11,font-kit`; and the workspace doctests. Test gates export
`GPUI_LEAK_DETECTION=1`, which `crates/gpui/build.rs` turns into
`cfg(gpui_leak_detection)`.

## Dependency checks

When `cargo-deny` is installed, `ci/check.sh` runs the license and advisory checks.

`cargo deny check licenses` includes development dependencies. `deny.toml`
allows Apache-2.0, MIT, BSD-2-Clause, BSD-3-Clause, Unicode-3.0, and Zlib
globally. `Unicode-3.0` covers ICU dependencies still present through `url`.
The six inherited crate-specific license exceptions are pinned to exact
versions in [the license baseline](LICENSE-BASELINE.md).

## Removal policy

Add an exclusion only for a failure that reproduces on the pristine import
commit, name it in `ci/check.sh`, and record its cause and reproduction here.
Do not replace fixtures, remove assertions, or change property-test semantics
to make CI pass.
