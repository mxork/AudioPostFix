#!/usr/bin/env bash
# Checks the CLI against the saved clips in samples/wet, which are not in the repo. usage: reference.sh [--save] [BINARY]
set -euo pipefail
cd "$(dirname "$0")/.."
save=no
if [ "${1:-}" = --save ]; then save=yes; shift; fi
bin=${1:-dist/linux/audiopostfix-cli}
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

render() { # name, dry clip, options
  "$bin" -qf "samples/dry/$2" "$out/$1.flac" --bits 24 "${@:3}" 2>/dev/null
}
render speech-default speech.flac &
render speech-music speech.flac --music-file samples/dry/music-voxel-revolution.mp3 &
render desk-default desk.flac &
render desk-audacity desk.flac --denoise-style audacity &
render desk-everything desk.flac --dethump --deplosive --declick --demouth --eq full --room studio --loudness -16 &
for _ in 1 2 3 4 5; do wait -n; done

bad=0
for new in "$out"/*.flac; do
  name=$(basename "$new")
  if [ $save = yes ]; then cp "$new" samples/wet/; echo "$name saved"; continue; fi
  # Peak of the difference in dBFS. -inf means identical.
  peak=$(ffmpeg -nostdin -hide_banner -i "samples/wet/$name" -i "$new" -filter_complex \
    "[1]aeval=-val(0)$(ffprobe -v error -show_entries stream=channels -of csv=p=0 "$new" | grep -q 2 && echo '|-val(1)'):c=same[n];[0][n]amix=inputs=2:normalize=0,astats=measure_perchannel=none" \
    -f null - 2>&1 | sed -n 's/.*Peak level dB: //p')
  if [ "$peak" = -inf ] || awk "BEGIN{exit !($peak < -90)}" 2>/dev/null; then echo "$name ok ($peak dB)"; else echo "$name DIFFERS ($peak dB)"; bad=1; fi
done
exit $bad
