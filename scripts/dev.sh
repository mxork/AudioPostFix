#!/usr/bin/env bash
# Common development steps behind one command.
#   scripts/dev.sh test                          core, wizard and CLI tests
#   scripts/dev.sh build                         release build into dist/linux
#   scripts/dev.sh find FILE START LEN [SENS]    clicks and thumps found in an excerpt, in file time
#   scripts/dev.sh levels FILE START LEN [MS]    level per band over time
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cmd=${1:?test, build, find or levels}
shift
case "$cmd" in
test)
  cargo test -j4 -p voiceclean-core --features rooms
  cargo test -j4 -p voiceclean-wizard -p voiceclean
  ;;
build) scripts/build.sh ;;
find)
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  ffmpeg -nostdin -v error -ss "$2" -t "$3" -i "$1" -c:a pcm_f32le "$tmp/x.wav"
  for what in clicks thumps; do
    echo "$what"
    cargo run -q -j4 -p voiceclean-core --example "$what" -- "$tmp/x.wav" "${4:-0.5}" |
      awk -v s="$2" '{ printf "  %.3f s%s\n", s + $1, substr($0, index($0, ",")) }'
  done
  ;;
levels) python3 scripts/levels.py "$@" ;;
*) echo "unknown: $cmd" >&2; exit 1 ;;
esac
