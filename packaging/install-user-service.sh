#!/bin/sh
# Explicit rootless installation only; enabling/start/stop remain user actions.
set -eu
if [ "$#" -ne 1 ] || [ ! -f "$1" ] || [ ! -x "$1" ]; then
    printf 'Usage: sh %s /absolute/path/to/built/syncjetty\n' "$0" >&2
    exit 2
fi
case $1 in /*) ;; *) printf 'Use an absolute binary path\n' >&2; exit 2;; esac
: "${HOME:?Set HOME to the user installation directory}"
config=${XDG_CONFIG_HOME:-"$HOME/.config"}
source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
install -d -m 700 "$HOME/.local/bin" "$config/systemd/user"
install -m 755 "$1" "$HOME/.local/bin/syncjetty"
# Keep all safety properties from the packaged unit, overriding only the two
# executable paths. Quoted %h expands to this user's home even with spaces.
while IFS= read -r line; do
    case $line in
        ExecStart=*) printf 'ExecStart="%%h/.local/bin/syncjetty" daemon\n';;
        ExecStop=*) printf 'ExecStop="%%h/.local/bin/syncjetty" quit --wait\n';;
        *) printf '%s\n' "$line";;
    esac
done < "$source/syncjetty.service" > "$config/systemd/user/syncjetty.service"
chmod 644 "$config/systemd/user/syncjetty.service"
printf '%s\n' 'Installed ~/.local/bin/syncjetty and the rootless user unit.' \
    'To opt in: systemctl --user daemon-reload && systemctl --user enable --now syncjetty.service' \
    'If an auto-started daemon already owns state, first close busy files and run syncjetty quit.' \
    'A busy service stop waits safely; close files/working directories/file managers, never force it.'
