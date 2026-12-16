#!/usr/bin/env bash
# Exercise real staging with Forge's owner-only output-directory permissions.
set -euo pipefail
source=$(cd -- "$(dirname -- "$0")/.." && pwd)
engine=$(realpath -- "${1:?Pass the built engine and Forge bundle}")
bundle=$(realpath -- "${2:?Pass the Forge bundle}")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cp -a -- "$bundle" "$work/bundle"
chmod 700 "$work/bundle"
sh "$source/packaging/stage.sh" "$work/root" "$engine" "$work/bundle"
installed="$work/root/usr/lib/syncjetty/syncjetty-workspace"
[[ $(stat -c '%a' "$installed") == 755 ]]
[[ -x "$installed/syncjetty-workspace" ]]
printf 'PASS: owner-only Forge bundle is staged as a traversable installed directory\n'
