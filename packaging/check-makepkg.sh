#!/usr/bin/env bash
# Real makepkg extraction/cleanup, without compilation, installation or host state.
set -euo pipefail
recipe=$(cd -- "$(dirname -- "$0")/.." && pwd)/PKGBUILD
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/syncjetty/src" "$work/custom"
ln -s "$work" "$work/parent-alias"
cp -- "$recipe" "$work/syncjetty/PKGBUILD"
printf 'retained Rust source\n' > "$work/syncjetty/src/sentinel.rs"
cd "$work/syncjetty"
for builddir in "$PWD" "$work/custom" "$work" "$work/parent-alias"; do
    makepkg --nobuild --nodeps --cleanbuild \
        BUILDDIR="$builddir" PKGDEST="$work" SRCDEST="$work" LOGDEST="$work"
    [[ $(<src/sentinel.rs) == 'retained Rust source' ]]
    if [[ $builddir == "$work/custom" ]]; then
        [[ -d "$work/custom/syncjetty/src" ]]
    else
        [[ -d target/makepkg/syncjetty/src ]]
    fi
done
printf 'PASS: default/custom/parent/aliased-parent build directories preserve Rust sources during cleanbuild\n'
