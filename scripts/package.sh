#!/usr/bin/env bash
# Builds in a container and writes the release files into dist/:
# AudioPostFix-VERSION-linux-x86_64.tar.gz, and AudioPostFix-VERSION-windows.zip with ffmpeg.
# The container has an older glibc, so the Linux programs run on more systems, and none of
# the paths of this machine. Needs podman. Downloads and build files stay in target/.
# PODMAN_OPTS adds podman options, such as "--storage-opt overlay.ignore_chown_errors=true"
# for an account without a range in /etc/subuid.
set -euo pipefail
cd "$(dirname "$0")/.."
ff=9.1
sum=b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd
build=ffmpeg-$ff-essentials_build
got=target/downloads/$build.zip
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
linux=x86_64-unknown-linux-gnu windows=x86_64-pc-windows-gnu

read -ra opts <<< "${PODMAN_OPTS:-}"
mkdir -p dist target/downloads target/package
podman "${opts[@]}" build -q -t audiopostfix-build -f scripts/Containerfile scripts
podman "${opts[@]}" run --rm --security-opt label=disable -v "$PWD:/src:ro" -v "$PWD/target/package:/target" -w /src \
  -e CARGO_HOME=/target/cargo -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS="${JOBS:-12}" audiopostfix-build bash -euc '
  for t in "$@"; do
    cargo build --release --locked -p voiceclean-wizard -p voiceclean --features rooms --target "$t"
    python3 scripts/licenses.py "$t" > "/target/licenses-$t.txt"
  done' build $linux $windows
[ -f "$got" ] || { curl -fsSL --retry 3 -o "$got.part" "https://github.com/GyanD/codexffmpeg/releases/download/$ff/$build.zip"; mv "$got.part" "$got"; }
echo "$sum  $got" | sha256sum -c --quiet

glibc=$(objdump -T target/package/$linux/release/{AudioPostFix,audiopostfix-cli} | grep -oP "GLIBC_\K[0-9.]+" | sort -Vu | tail -1)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fill() { # os, target, program ending
  local dir=$tmp/$1/AudioPostFix
  mkdir -p "$dir/licenses"
  cp "target/package/$2/release/AudioPostFix$3" "target/package/$2/release/audiopostfix-cli$3" "$dir/"
  cp LICENSE "$dir/licenses/AudioPostFix.txt"
  cp crates/core/assets/AIR-LICENSE.txt "$dir/licenses/booth-recording.txt"
  cp "target/package/licenses-$2.txt" "$dir/licenses/libraries.txt"
  sed "s/@VERSION@/$version/; s/@FFMPEG@/$ff/; s/@GLIBC@/$glibc/" "scripts/$1-readme.txt" > "$dir/README.txt"
}
fill linux $linux ""
fill windows $windows .exe
sed -i 's/$/\r/' "$tmp/windows/AudioPostFix/README.txt"
unzip -qj "$got" "$build/bin/ffmpeg.exe" -d "$tmp/windows/AudioPostFix"
unzip -qp "$got" "$build/LICENSE" > "$tmp/windows/AudioPostFix/licenses/ffmpeg.txt"
unzip -qp "$got" "$build/README.txt" > "$tmp/windows/AudioPostFix/licenses/ffmpeg-build.txt"

# No programs or paths with the name of the person who builds.
user=$(id -un)
if grep -rlaF -e "$HOME" -e "/home/$user" "$tmp"; then echo "the files above name your home folder" >&2; exit 1; fi
out=$PWD/dist
rm -f "$out/AudioPostFix-$version-linux-x86_64.tar.gz" "$out/AudioPostFix-$version-windows.zip"
tar -C "$tmp/linux" --sort=name --owner=0 --group=0 --numeric-owner -czf "$out/AudioPostFix-$version-linux-x86_64.tar.gz" AudioPostFix
(cd "$tmp/windows" && TZ=UTC zip -qrX9 "$out/AudioPostFix-$version-windows.zip" AudioPostFix)
ls -l "$out"/AudioPostFix-"$version"-*
