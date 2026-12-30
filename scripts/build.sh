#!/bin/bash
# Build in a container (this machine needs only podman), run on the host.
# The tests and the program are built side by side, each in its own folder.
set -euo pipefail
cd "$(dirname "$0")/.."
podman image exists m50-rushes-build || podman build -t m50-rushes-build -f Containerfile .
# mistakes in the C++ files show here in seconds
if command -v g++ >/dev/null; then
    ls core/*.cc core/rtprocess/*.cc | xargs -P 8 -I{} g++ -std=c++14 -w -fsyntax-only {}
fi
mkdir -p build/cargo
podman run --rm --security-opt label=disable --userns=keep-id -v "$PWD":/src -w /src/src-tauri \
    -e CARGO_HOME=/src/build/cargo -e HOME=/tmp m50-rushes-build \
    bash -c 'cargo fetch -q; CARGO_TARGET_DIR=/src/build/test cargo test -q --release & t=$!; cargo build -q --release; b=$?; wait $t && exit $b'
cp src-tauri/target/release/m50-rushes build/.new && mv build/.new build/m50-rushes   # one may be running
echo "built: $PWD/build/m50-rushes"
