# Upstream

This tree starts from the `gpui-pre` 0.3.9 crates on crates.io, which are snapshots of
Zed's GPUI at `zed-industries/zed@93d7456` (Apache-2.0). The first commit is that snapshot
unmodified; every later commit is an Omarchy change on top of it.

See the [README](README.md) for consumer setup, the [patch ledger](OMARCHY-PATCHES.md)
for fork changes, and the [platform scope](ci/LINUX-SCOPE.md) for supported targets.
The [imported test exclusions](ci/UPSTREAM-EXCLUSIONS.md) document the inherited CI
exceptions.

To move to a newer snapshot, import it as a new pristine commit on a branch and rebase
the Omarchy commits onto it.
