# Supported platform and dependency scope

This fork supports Linux and FreeBSD. The platform crate has no macOS,
Windows or Web backend dependencies. Compatibility feature names remain
available where their removed backend reference was their only effect.
The Linux/FreeBSD and optional Linux WGPU dependency tables are unchanged.

All GPUI workspace dependencies use sibling paths. The `zed-industries/gpui`
v0.3.0 import keeps only the Linux scope crates listed in
[Upstream](../UPSTREAM.md); the macOS, iOS, Windows, Web and D3D11 crates and
their references are removed. The benchmark metrics crate is the v0.3.0
`bench_metrics` workspace crate.

Validate source scope with:

```sh
cargo tree --locked --workspace --target all --all-features
```

Every GPUI entry must resolve inside this workspace. Run `ci/check.sh`
for the supported Linux CI feature set. `ci/UPSTREAM-EXCLUSIONS.md` records
that the 0.3.0 base needs no test exclusions.
