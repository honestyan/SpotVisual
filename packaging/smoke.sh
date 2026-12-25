#!/bin/bash
# Start the program, let it draw, and check that it saved pictures and ended
# well. usage: packaging/smoke.sh <binary> <directory for the pictures>
set -euo pipefail
export SPOTVISUAL_SCREENSHOT_EVERY_MS=2000 SPOTVISUAL_EXIT_AFTER_SECS=15
for run in home demo; do
    export SPOTVISUAL_SCREENSHOT_DIR="$2/$run"
    mkdir -p "$SPOTVISUAL_SCREENSHOT_DIR"
    args=()
    [ $run = home ] || args=(demo --windowed --mute)
    "$1" ${args[@]+"${args[@]}"} &
    pid=$!
    for _ in $(seq 90); do
        kill -0 $pid 2>/dev/null || break
        sleep 1
    done
    if kill -0 $pid 2>/dev/null; then
        echo "$run did not end"
        if command -v sample >/dev/null; then # macOS: where every thread waits
            sample $pid 3 -file "$2/$run-hang.txt" >/dev/null || true
        fi
        kill -9 $pid
        exit 1
    fi
    wait $pid
    ls "$SPOTVISUAL_SCREENSHOT_DIR"/*.png
done
