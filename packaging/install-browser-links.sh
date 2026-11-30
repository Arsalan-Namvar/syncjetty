#!/bin/sh
# Explicit user-level installation; never changes unrelated MIME defaults.
set -eu
root=${XDG_DATA_HOME:-"$HOME/.local/share"}
source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case ${1:-install} in
 install)
  mkdir -p "$root/mime/packages" "$root/applications"
  install -m 644 "$source/syncjetty-google-document.xml" "$root/mime/packages/syncjetty-google-document.xml"
  install -m 644 "$source/syncjetty-google-document.desktop" "$root/applications/syncjetty-google-document.desktop"
  update-mime-database "$root/mime"
  update-desktop-database "$root/applications"
  xdg-mime default syncjetty-google-document.desktop application/x-syncjetty-google-document
  ;;
 uninstall)
  rm -f "$root/mime/packages/syncjetty-google-document.xml" "$root/applications/syncjetty-google-document.desktop"
  update-mime-database "$root/mime"
  update-desktop-database "$root/applications"
  # Leave mimeapps.list intact: removing a user's later choice would be destructive.
  ;;
 *) printf 'Usage: sh %s [install|uninstall]\n' "$0" >&2; exit 2;;
esac
