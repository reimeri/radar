#!/usr/bin/env bash
set -euo pipefail
binary=${1:-./target/debug/radar}
app_args=(--smoke-test)
output_args=()
if (( $# == 2 )); then
    app_args=(--marketing-shot "$2")
    output_args=(--width=1280 --height=800 --scale=2)
elif (( $# > 2 )); then
    echo "Usage: $0 [BINARY [MARKETING.png]]" >&2
    exit 2
fi
if [[ ! -x "$binary" ]]; then
    echo "Missing executable: $binary. Run 'cargo build --locked' inside nix develop first." >&2
    exit 1
fi
runtime=$(mktemp -d)
trap 'rm -rf "$runtime"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export XDG_RUNTIME_DIR="$runtime"
export WAYLAND_DISPLAY=radar-smoke
unset DISPLAY WAYLAND_SOCKET

if ! timeout --kill-after=5s 90s weston --backend=headless --renderer=pixman --shell=kiosk "${output_args[@]}" \
    --socket="$WAYLAND_DISPLAY" --idle-time=0 --no-config --log="$runtime/weston.log" \
    -- bash -c 'timeout --kill-after=5s 60s "$@"; echo "$?" >"$XDG_RUNTIME_DIR/client.status"' bash \
        bash "$(dirname "$0")/test-renderer.sh" "$binary" "${app_args[@]}" >"$runtime/app.log" 2>&1 ||
   [[ $(cat "$runtime/client.status" 2>/dev/null) != 0 ]]; then
    cat "$runtime/app.log" "$runtime/weston.log" >&2
    exit 1
fi
cat "$runtime/app.log"
if [[ ${app_args[0]} == --smoke-test ]] && ! grep -q '^SMOKE_OK:' "$runtime/app.log"; then
    echo "No rendered-frame confirmation received." >&2
    exit 1
fi
