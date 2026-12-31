#!/usr/bin/env bash
# The own sender's Wayland source (pipewiresrc on a connection and node, as the portal hands them over) against a
# PipeWire of its own in a scratch XDG_RUNTIME_DIR: colour bars at 30 fps, and at 1 fps as a screen that hardly
# changes. No portal and no compositor. Needs pipewire, wireplumber, gst-launch-1.0 with the pipewire plugin, ffmpeg;
# skips without them. Not run by CI; run it after changing the own sender's capture.
set -euo pipefail
repo="$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)"
for c in pipewire wireplumber pw-cli gst-launch-1.0 ffmpeg cargo; do
    command -v "$c" >/dev/null || { echo "test_pipewire_capture: skipped ($c missing)"; exit 0; }
done
t="$(mktemp -d)"; pids=()
trap '[ ${#pids[@]} = 0 ] || kill "${pids[@]}" 2>/dev/null; wait; rm -rf "$t"' EXIT
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
(cd "$repo" && cargo test -q -p rokast-core --features own-sender --test own_sender --no-run)
export XDG_RUNTIME_DIR="$t"; unset PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR
pipewire >"$t/pipewire.log" 2>&1 & pids+=($!)
for _ in $(seq 50); do [ -S "$t/pipewire-0" ] && break; sleep 0.1; done
wireplumber >"$t/wireplumber.log" 2>&1 & pids+=($!)
sleep 1

for fps in 30 1; do
    gst-launch-1.0 -q videotestsrc is-live=true pattern=smpte100 \
        ! "video/x-raw,format=BGRx,width=1280,height=720,framerate=$fps/1,pixel-aspect-ratio=1/1" \
        ! pipewiresink mode=provide stream-properties="props,media.class=Video/Source,node.name=rokast-test-$fps" \
        >"$t/source.log" 2>&1 & src=$!; pids+=("$src")
    node=""
    for _ in $(seq 50); do
        node="$(pw-cli ls Node 2>/dev/null | awk -v name="\"rokast-test-$fps\"" \
            '$1 == "id" { id = $2 + 0 } /node.name = / && $3 == name { print id }')"
        [ -n "$node" ] && break
        sleep 0.1
    done
    [ -n "$node" ] || { cat "$t/source.log"; echo "test_pipewire_capture: FAIL no source node"; exit 1; }
    echo "source at $fps fps: node $node"
    (cd "$repo" && ROKAST_TEST_PIPEWIRE_NODE="$node" timeout 90 cargo test -q -p rokast-core --features own-sender \
        --test own_sender a_pipewire_stream -- --nocapture)
    kill "$src"; wait "$src" 2>/dev/null || true
done
echo "test_pipewire_capture: all ok"
