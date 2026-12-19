#!/usr/bin/env bash
# Builds the plugin into dist/<os>/ as "AudioPostFix.clap" and "AudioPostFix.vst3".
# Usage: scripts/bundle-plugin.sh [windows]
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
target_dir="${CARGO_TARGET_DIR:-target}"
case "$target_dir" in /*) ;; *) target_dir="$root/$target_dir" ;; esac
name="AudioPostFix"
lib=voiceclean_plugin

bundle() { # os, cargo triple args, built file, vst3 arch dir, vst3 file extension
  local os=$1 built=$2 arch=$3 ext=$4
  local out="$root/dist/$os"
  rm -rf "$out/$name.clap" "$out/$name.vst3"
  mkdir -p "$out/$name.vst3/Contents/$arch"
  cp "$built" "$out/$name.clap"
  cp "$built" "$out/$name.vst3/Contents/$arch/$name.$ext"
  echo "wrote $out"
}

cargo build --release -p voiceclean-plugin -j "${JOBS:-6}"
bundle linux "$target_dir/release/lib$lib.so" x86_64-linux so

if [ "${1:-}" = windows ]; then
  cargo build --release -p voiceclean-plugin --target x86_64-pc-windows-gnu -j "${JOBS:-6}"
  bundle windows "$target_dir/x86_64-pc-windows-gnu/release/$lib.dll" x86_64-win vst3
fi
