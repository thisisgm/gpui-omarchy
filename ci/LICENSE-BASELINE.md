# Inherited license baseline

The global allowlist is Apache-2.0, MIT, BSD-2-Clause, BSD-3-Clause,
Unicode-3.0, and Zlib. Unicode-3.0 is global from the 0.3.0 import, whose
`icu_*`, `tinystr`, `yoke` and `zerovec` crates use it at new versions.
The existing graph on parent `14f661bcddd6afa8b068729b5cb07d7a04710ffe`
also requires the exact-version baseline entries below. No dependency was added
or upgraded for this unit. `../28-parent-licenses.log` reproduces every rejected
entry with the same global allowlist. `../parent-lock-provenance.txt` records the
version-preserving parent resolution.

These are named exceptions for the inherited graph, not a global allowance for
these license identifiers. A different crate or version must satisfy the global
allowlist or fail the check. The complete graph, including development and build
dependencies, remains checked. `ci/check.sh` announces this baseline explicitly.

- `cbindgen` `=0.28.0`: `MPL-2.0`.
- `dwrote` `=0.11.5`: `MPL-2.0`.
- `hexf-parse` `=0.2.1`: `CC0-1.0`.
- `libloading` `=0.8.9`: `ISC`.
- `option-ext` `=0.2.0`: `MPL-2.0`.
- `tiny-keccak` `=2.0.2`: `CC0-1.0`.

Revisit these entries when rebasing upstream. Never widen a version requirement
or add a new crate to the baseline without its own provenance and review.
