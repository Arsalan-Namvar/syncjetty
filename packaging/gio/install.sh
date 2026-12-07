#!/bin/sh
# Explicit opt-in installation; no settings, desktop processes or services changed.
set -eu
if [ "$#" -lt 1 ] || [ "$#" -gt 3 ]; then
    printf 'Usage: sh %s install|uninstall [--user|absolute-module-directory] [built-module]\n' "$0" >&2
    exit 2
fi
action=$1
case $action in install|uninstall) ;; *) printf 'Expected install or uninstall\n' >&2; exit 2;; esac
source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
user_install=false
case ${2:-} in
    --user)
        : "${HOME:?Set HOME for a user installation}"
        directory="$HOME/.local/lib/gio/modules"
        user_install=true
        ;;
    '') directory=$(pkg-config --variable=giomoduledir gio-2.0) ;;
    /*) directory=$2 ;;
    *) printf 'Use --user or an absolute module directory\n' >&2; exit 2;;
esac
case $directory in /*) ;; *) printf 'GIO module directory must be absolute\n' >&2; exit 2;; esac
case ${DESTDIR:-} in ''|/*) ;; *) printf 'DESTDIR must be absolute\n' >&2; exit 2;; esac
destination=${DESTDIR:-}$directory
if [ "$action" = install ]; then
    module=${3:-"$source/../../target/gio/libsyncjetty-gio.so"}
    if [ ! -f "$module" ]; then
        printf 'Build the module first: sh packaging/gio/build.sh\n' >&2
        exit 1
    fi
    install -d -m 755 -- "$destination"
    install -m 755 -- "$module" "$destination/libsyncjetty-gio.so"
else
    rm -f -- "$destination/libsyncjetty-gio.so"
fi
# Regenerate discovery for just this directory, preserving other installed modules.
if [ -d "$destination" ]; then
    gio-querymodules "$destination"
fi
printf '%s: %s/libsyncjetty-gio.so\n' "$action" "$destination"
if [ "$user_install" = true ]; then
    printf '%s\n' \
        'GIO does not automatically discover user module directories.' \
        "Start file managers with GIO_EXTRA_MODULES including $directory." \
        'The installer does not change session environment or restart file managers.'
fi
if [ -n "${DESTDIR:-}" ]; then
    printf '%s\n' 'Staged only; no running desktop was changed.'
else
    printf '%s\n' 'Restart file managers normally to load/unload the module; mounts are unchanged.'
fi
