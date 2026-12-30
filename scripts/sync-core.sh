#!/bin/bash
# Copy the camera project's CR3 decoder and the unpacker for clips into core/cr3/.
#   scripts/sync-core.sh ../m50-raw-video
set -euo pipefail
cd "$(dirname "$0")/.."
src=$(realpath "${1:?path to m50-raw-video}")
cp "$src"/cr3/src/*.c "$src"/cr3/include/*.h "$src"/rawlab/crawunpack.{c,h} core/cr3/
