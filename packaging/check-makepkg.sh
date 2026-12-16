#!/usr/bin/env bash
# Real makepkg extraction/cleanup, without compilation, installation or host state.
set -euo pipefail
recipe=$(cd -- "$(dirname -- "$0")/.." && pwd)/PKGBUILD
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/checkout/src" "$work/custom"
cp -- "$recipe" "$work/checkout/PKGBUILD"
printf 'retained Rust source\n' > "$work/checkout/src/sentinel.rs"
cd "$work/checkout"
for builddir in "$PWD" "$work/custom"; do
    makepkg --nobuild --nodeps --cleanbuild \
        BUILDDIR="$builddir" PKGDEST="$work" SRCDEST="$work" LOGDEST="$work"
    [[ $(<src/sentinel.rs) == 'retained Rust source' ]]
    if [[ $builddir == "$PWD" ]]; then
        [[ -d target/makepkg/syncjetty/src ]]
    else
        [[ -d "$work/custom/syncjetty/src" ]]
    fi
done
printf 'PASS: default/custom build directories preserve Rust sources during cleanbuild\n'
