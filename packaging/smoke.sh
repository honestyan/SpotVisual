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
    "$1" ${args[@]+"${args[@]}"}
    ls "$SPOTVISUAL_SCREENSHOT_DIR"/*.png
done
