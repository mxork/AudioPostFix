#!/usr/bin/env bash
# Writes 30 s before/after clips of example.opus to preview/.
# usage: scripts/preview.sh [START_SECONDS...]
set -euo pipefail
cd "$(dirname "$0")/.."
bin=${VOICECLEAN:-dist/linux/audiopostfix-cli}
src=example.opus
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p preview
starts=("$@")
[ ${#starts[@]} -gt 0 ] || starts=(300 750 1530 1980)
raw=(--highpass 0 --denoise 0 --eq off --no-deverb --deess 0 --expand 0 --no-compress --no-dehum --no-declip --no-loudness)
strong=(--denoise 25 --deverb-strength 1 --eq full --declick 0.8)
short=example-sw.wav
if [ -f "$short" ]; then
  "$bin" -qf "$short" preview/sw-1-before.wav "${raw[@]}"
  "$bin" -qf "$short" preview/sw-2-default.wav
  "$bin" -qf "$short" preview/sw-3-strong.wav "${strong[@]}"
fi
# Each clip is cleaned with 45 s of context either side, so the room and noise
# estimates resemble those of the whole file.
for s in "${starts[@]}"; do
  from=$((s > 45 ? s - 45 : 0))
  name=$(printf 'preview/%02dm%02ds' $((s / 60)) $((s % 60)))
  ffmpeg -v error -y -ss "$from" -t 120 -i "$src" -c:a pcm_f32le "$tmp/in.wav"
  cut() { ffmpeg -v error -y -ss $((s - from)) -t 30 -i "$1" -c:a pcm_s24le "$2"; }
  "$bin" -qf "$tmp/in.wav" "$tmp/ref.wav" "${raw[@]}"
  cut "$tmp/ref.wav" "$name-1-before.wav"
  "$bin" -qf "$tmp/in.wav" "$tmp/out.wav"
  cut "$tmp/out.wav" "$name-2-default.wav"
  "$bin" -qf "$tmp/in.wav" "$tmp/out.wav" "${strong[@]}"
  cut "$tmp/out.wav" "$name-3-strong.wav"
  echo "$name"
done
