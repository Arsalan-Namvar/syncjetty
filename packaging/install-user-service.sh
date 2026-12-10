#!/bin/sh
# Explicit rootless installation only; enabling/start/stop remain user actions.
set -eu
if [ "$#" -ne 2 ]; then
    printf 'Usage: sh %s /absolute/path/to/syncjetty /absolute/forge-bundle
' "$0" >&2
    exit 2
fi
for argument in "$@"; do
    case $argument in /*) ;; *) printf 'Use absolute engine and bundle paths
' >&2; exit 2;; esac
done
: "${HOME:?Set HOME to the user installation directory}"
config=${XDG_CONFIG_HOME:-"$HOME/.config"}
source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
# Never overwrite a running/previous bundle. Upgrade/rollback is explicit after
# safe Quit; private state, credentials and mounted data are never modified.
if [ -e "$HOME/.local/lib/syncjetty" ] || [ -L "$HOME/.local/lib/syncjetty" ]; then
    printf 'Safely Quit Syncjetty, then move the previous ~/.local/lib/syncjetty aside before installing.
' >&2
    exit 2
fi
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT HUP INT TERM
sh "$source/stage.sh" "$temporary/root" "$1" "$2"
install -d -m 755 "$HOME/.local/bin" "$HOME/.local/lib"
install -d -m 700 "$config/systemd/user"
mv -- "$temporary/root/usr/lib/syncjetty" "$HOME/.local/lib/syncjetty"
# Replace only the explicitly installed launcher, without following an old link.
rm -f -- "$HOME/.local/bin/syncjetty"
ln -s ../lib/syncjetty/syncjetty "$HOME/.local/bin/syncjetty"
# Keep all safety properties from the packaged unit, overriding only paths.
while IFS= read -r line; do
    case $line in
        ExecStart=*) printf 'ExecStart="%%h/.local/bin/syncjetty" daemon
';;
        ExecStop=*) printf 'ExecStop="%%h/.local/bin/syncjetty" quit --wait
';;
        *) printf '%s
' "$line";;
    esac
done < "$source/syncjetty.service" > "$config/systemd/user/syncjetty.service"
chmod 644 "$config/systemd/user/syncjetty.service"
printf '%s
' 'Installed the engine, private graphical bundle, launcher and rootless user unit.' \
    'To opt in: systemctl --user daemon-reload && systemctl --user enable --now syncjetty.service' \
    'If an auto-started daemon already owns state, first close busy files and run syncjetty quit.' \
    'A busy service stop waits safely; close files/working directories/file managers, never force it.'
