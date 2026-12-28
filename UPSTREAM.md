# Upstream

The current base is `zed-industries/gpui` tag `v0.3.0`
(`531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`, Apache-2.0). The import commit
copies these crates unmodified: `bench_metrics`, `gpui`, `gpui_macros`,
`gpui_platform`, `gpui_platform_linux`, `gpui_renderer_wgpu`, `gpui_scheduler`,
`gpui_shared_string`, `gpui_util`, `http_client`, `refineable` (with
`derive_refineable`) and `sum_tree`, plus `assets/fonts`, `clippy.toml`,
`rustfmt.toml` and the upstream `Cargo.lock`.

The macOS, iOS, Windows, Web and D3D11 crates are not imported. The import
removes their workspace members and workspace dependency entries, their
dependency tables and feature references in `gpui_platform`, and the Web
development dependency of `gpui`. No source file is changed. `Cargo.lock` is the
upstream lock with the packages of the removed crates pruned; no version changed.
Every later commit is an Omarchy change on top of the import.

`crates/gpui_visual_tests` was imported later, from upstream `main` at
`dae5f999`, and adapted to this fork. The patch ledger lists what was left out.

The previous base was the `gpui-pre` 0.3.9 crates on crates.io, snapshots of
Zed's GPUI at `zed-industries/zed@93d7456`.

See the [README](README.md) for consumer setup, the [patch ledger](OMARCHY-PATCHES.md)
for fork changes, and the [platform scope](ci/LINUX-SCOPE.md) for supported targets.
The [imported test exclusions](ci/UPSTREAM-EXCLUSIONS.md) record that this base needs
no CI test exclusions and why the previous base's exclusions were retired.

To move to a newer snapshot, import it as a new pristine commit on a branch and rebase
the Omarchy commits onto it.
