#!/bin/sh
# Assemble an existing executable. Keep this independent of Cargo and Git.
set -eu
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    printf '%s\n' 'Usage: sh macos/bundle.sh EXECUTABLE [OUTPUT_DIRECTORY]' >&2
    exit 2
fi
base=$(CDPATH='' cd -P "$(dirname "$0")" && pwd)
case "$1" in
    /*) binary=$1 ;;
    *) binary=$PWD/$1 ;;
esac
if [ ! -f "$binary" ] || [ ! -x "$binary" ]; then
    printf 'Expected an executable file at %s\n' "$binary" >&2
    exit 1
fi
destination=${2:-"$base/../dist"}
case "$destination" in
    /*) ;;
    *) destination=$PWD/$destination ;;
esac
bundle="$destination/Orbs.app"
mkdir -p "$destination"
# mkdir deliberately fails when the bundle is already present.
mkdir "$bundle"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
install -m 755 "$binary" "$bundle/Contents/MacOS/orbs-app"
install -m 644 "$base/Info.plist" "$bundle/Contents/Info.plist"
codesign --sign - "$bundle"
printf 'Local app bundle created at %s\n' "$bundle"
