#!/bin/bash
set -uo pipefail

# Compile locally if the optional compiler cache loses its server.
export SCCACHE_IGNORE_SERVER_IO_ERROR=1

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." || exit 2

linux_features=gpui_platform/wayland,gpui_platform/x11,gpui_platform/font-kit,gpui_platform/runtime_shaders
ci_features=$linux_features,gpui_platform/test-support,gpui_sum_tree/test-support
slim_features=wayland,x11,font-kit,multithreaded
# No imported test is excluded on the 0.3.0 base; see UPSTREAM-EXCLUSIONS.md.
status=0

run_gate() {
    local result
    printf 'RUN:'
    printf ' %q' "$@"
    printf '\n'
    "$@"
    result=$?
    printf 'EXIT: %s\n' "$result"
    if [ "$result" -ne 0 ] && [ "$status" -eq 0 ]; then
        status=$result
    fi
}

# The slim build must not pull the portal stack back in through zbus 6.
# shellcheck disable=SC2317 # invoked indirectly through run_gate
check_slim_zbus() {
    local tree
    tree=$(cargo tree --locked -p gpui_platform --no-default-features \
        --features "$slim_features" --edges normal,build --prefix none --format '{p}') || return
    if printf '%s\n' "$tree" | grep -E '^(zbus v6\.|(ashpd|oo7|notify-rust|smol|zed-scap|scap|jiff|icu_segmenter|regex) v)'; then
        printf 'Unexpected dependency in the slim Linux build.\n' >&2
        return 1
    fi
}

run_gate cargo fmt --check
run_gate cargo clippy --workspace --all-targets --locked --features "$ci_features" -- -D warnings
run_gate cargo clippy --locked -p gpui_platform --no-default-features --features "$slim_features" --lib -- -D warnings
run_gate check_slim_zbus
# Enable entity leak tracking for all test gates that link gpui.
export GPUI_LEAK_DETECTION=1
run_gate cargo test --locked -p gpui --features test-support --test uniform_list_fixed_size
run_gate cargo test --workspace --locked --features "$ci_features" --lib --bins --tests --benches
run_gate cargo test --locked -p gpui_platform_linux --no-default-features --features wayland,x11,font-kit --lib
run_gate cargo test --workspace --locked --features "$ci_features" --doc

if command -v cargo-deny >/dev/null 2>&1; then
    printf 'LICENSE BASELINE: see ci/LICENSE-BASELINE.md.\n'
    run_gate cargo deny check licenses
    run_gate cargo deny check advisories
else
    printf 'SKIP: cargo-deny is not installed; license and advisory checks did not run.\n'
fi

exit "$status"
