#!/bin/sh
# Use private display servers only. Both clients open their own offline fixture.
set -eu
cd "$(dirname "$0")/.."
binary="${CARGO_TARGET_DIR:-target}/release/examples/desktop-smoke"
if [ ! -x "$binary" ]; then
    echo "Build first with cargo build --release --locked --features gui --example desktop-smoke" >&2
    exit 1
fi

runtime=$(mktemp -d)
server=
cleanup() {
    if [ -n "$server" ]; then
        kill "$server" 2>/dev/null || :
        wait "$server" || :
    fi
    rm -rf "$runtime"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
export XDG_RUNTIME_DIR="$runtime" GSK_RENDERER=cairo
export XDG_DATA_HOME="$runtime/data" XDG_CACHE_HOME="$runtime/cache" XDG_CONFIG_HOME="$runtime/config"
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET

echo "Testing X11 under Xvfb"
GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 timeout 45s xvfb-run -a \
    -s '-screen 0 1440x1000x24 -nolisten tcp' dbus-run-session -- "$binary"

echo "Testing Wayland under Weston"
export WAYLAND_DISPLAY=wayland-diskdelta XDG_SESSION_TYPE=wayland
weston --backend=headless-backend.so --no-config --socket="$WAYLAND_DISPLAY" \
    --width=1440 --height=1000 --idle-time=0 --log="$runtime/weston.log" &
server=$!
for i in $(seq 1 100); do
    if [ -S "$runtime/$WAYLAND_DISPLAY" ]; then
        GDK_BACKEND=wayland timeout 45s dbus-run-session -- "$binary"
        exit 0
    fi
    kill -0 "$server" 2>/dev/null || break
    sleep 0.1
done
cat "$runtime/weston.log" >&2
exit 1
