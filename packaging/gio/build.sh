#!/bin/sh
# Build only; never installs into the running desktop.
set -eu
if [ "$#" -gt 1 ]; then
    printf 'Usage: sh %s [output-directory]\n' "$0" >&2
    exit 2
fi
source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
output=${1:-"$source/../../target/gio"}
mkdir -p -- "$output"
pkg-config --atleast-version=2.84 gio-unix-2.0
# pkg-config output intentionally splits into compiler/linker arguments.
# shellcheck disable=SC2046,SC2086
${CC:-cc} ${CPPFLAGS:-} ${CFLAGS:--O2 -g} -std=c11 -fPIC -shared \
    -Wall -Wextra -Werror -Wl,-z,defs \
    $(pkg-config --cflags gio-unix-2.0 gmodule-2.0) \
    "$source/syncjetty-volume-monitor.c" \
    ${LDFLAGS:-} $(pkg-config --libs gio-unix-2.0 gmodule-2.0) \
    -o "$output/libsyncjetty-gio.so"
printf 'Built %s/libsyncjetty-gio.so\n' "$output"
