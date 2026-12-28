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

One test helper allows `clippy::disallowed_methods`:
`gpui_scheduler::test_scheduler::lock_order::tests::run_child` starts the test
binary as a child process with piped standard streams, which the smol
replacement named by `clippy.toml` cannot preserve. The child-process tests in
`gpui_platform_linux` carry the same allowance.

## Gates

`ci/check.sh` runs, in order: `cargo fmt --check`; workspace Clippy with all
targets; Clippy on `gpui_platform` with `--no-default-features` and
`wayland,x11,font-kit,multithreaded`; a check that this slim build does not
resolve `zbus` 6.x; the fixed item size integration test; the workspace tests;
the `gpui_platform_linux` library tests with `--no-default-features` and
`wayland,x11,font-kit`; and the workspace doctests. Test gates export
`GPUI_LEAK_DETECTION=1`, which `crates/gpui/build.rs` turns into
`cfg(gpui_leak_detection)`.

## Dependency checks

When `cargo-deny` is installed, `ci/check.sh` runs the license and advisory checks.

`cargo deny check licenses` rejects 15 crates under `Unicode-3.0` that the 0.3.0
import brings in through `icu_segmenter`: `icu_collections`, `icu_locale_core`,
`icu_locale_fallback`, `icu_locale_fallback_data`, `icu_normalizer`,
`icu_normalizer_data`, `icu_properties`, `icu_properties_data`, `icu_provider`,
`icu_segmenter`, `icu_segmenter_data`, `tinystr`, `yoke`, `zerovec` and
`zerovec-derive`. No fork change adds them. Since `gpui` stopped depending on
`icu_segmenter`, the `icu_locale_fallback`, `icu_locale_fallback_data`,
`icu_segmenter` and `icu_segmenter_data` crates have left the graph; the rest
remain through `url`. `deny.toml` allows `Unicode-3.0` globally, as
[the license baseline](LICENSE-BASELINE.md) records.

## Removal policy

Add an exclusion only for a failure that reproduces on the pristine import
commit, name it in `ci/check.sh`, and record its cause and reproduction here.
Do not replace fixtures, remove assertions, or change property-test semantics
to make CI pass.
