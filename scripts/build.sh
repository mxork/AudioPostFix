#!/usr/bin/env bash
# Release build of the wizard and the CLI. Usage: scripts/build.sh [windows]
# Copies the binaries to dist/<os>/ inside the repo.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
target_dir="${CARGO_TARGET_DIR:-target}"

cargo build --release -p voiceclean-wizard -p voiceclean --features rooms
mkdir -p dist/linux
install -m755 "$target_dir/release/AudioPostFix" "$target_dir/release/audiopostfix-cli" dist/linux/
cp crates/core/assets/AIR-LICENSE.txt dist/linux/

if [[ "${1:-}" == "windows" ]]; then
    cargo build --release -p voiceclean-wizard -p voiceclean --features rooms --target x86_64-pc-windows-gnu
    mkdir -p dist/windows
    install -m755 "$target_dir/x86_64-pc-windows-gnu/release/AudioPostFix.exe" "$target_dir/x86_64-pc-windows-gnu/release/audiopostfix-cli.exe" dist/windows/
    cp crates/core/assets/AIR-LICENSE.txt dist/windows/
fi
