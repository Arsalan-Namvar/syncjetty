#!/bin/sh
# Private staging only: never invoke an installer, desktop tool or service manager.
set -eu
if [ "$#" -ne 3 ]; then
    printf 'Usage: sh %s /absolute/new-destination /absolute/syncjetty /absolute/forge-bundle
' "$0" >&2
    exit 2
fi
for argument in "$@"; do
    case $argument in /*) ;; *) printf 'All paths must be absolute
' >&2; exit 2;; esac
done
destination=$1
engine=$2
bundle=$3
source=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
if [ -e "$destination" ] || [ -L "$destination" ]; then
    printf 'Staging destination must not exist: %s
' "$destination" >&2
    exit 2
fi
if [ ! -f "$engine" ] || [ ! -x "$engine" ]; then
    printf 'Build the Rust engine first: %s
' "$engine" >&2
    exit 2
fi
node "$source/graphical/verify-package.cjs" "$bundle"
# mkdir, not install -d, reserves a new private root without overwriting anything.
mkdir -m 755 -- "$destination"
install -d -m 755 -- "$destination/usr/bin" "$destination/usr/lib/syncjetty"     "$destination/usr/share/applications" "$destination/usr/share/licenses/syncjetty"
install -m 755 -- "$engine" "$destination/usr/lib/syncjetty/syncjetty"
cp -a -- "$bundle" "$destination/usr/lib/syncjetty/syncjetty-workspace"
# Forge creates its output directory as 0700; installed users must traverse it.
chmod 755 "$destination/usr/lib/syncjetty/syncjetty-workspace"
# Use Chromium's namespace sandbox, never a setuid helper or --no-sandbox.
chmod 755 "$destination/usr/lib/syncjetty/syncjetty-workspace/chrome-sandbox"
ln -s ../lib/syncjetty/syncjetty "$destination/usr/bin/syncjetty"
install -m 644 -- "$source/packaging/syncjetty-settings.desktop" "$destination/usr/share/applications/"
install -m 644 -- "$source/LICENSE" "$destination/usr/share/licenses/syncjetty/LICENSE"
# Integration resources remain inert until explicitly installed/enabled by a user.
optional="$destination/usr/share/syncjetty/integrations"
install -d -m 755 -- "$optional"
for resource in syncjetty.service syncjetty-google-document.desktop syncjetty-google-document.xml; do
    install -m 644 -- "$source/packaging/$resource" "$optional/"
done
printf 'Staged only: %s
No service, mount, MIME default or desktop preference changed.
' "$destination"
