#!/usr/bin/env bash
# Package the native Windows binaries on Linux with GNOME msitools and NSIS.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
input="${1:-$root/windows-bin}"
version="${VERSION:-$(awk -F '"' '/^version =/ {print $2; exit}' "$root/Cargo.toml")}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[1-9][0-9]*)?$ ]]
# Windows Installer compares only three numeric fields. Reserve the last
# two digits of the build number for RCs, with 99 for a stable release.
IFS=. read -r major minor patch <<< "${version%%-*}"
rc=99
if [[ $version == *-rc.* ]]; then
    rc=${version##*.}
    (( rc < 99 )) || { echo 'Maximum RC number is 98' >&2; exit 1; }
fi
build=$((patch * 100 + rc))
(( major <= 255 && minor <= 255 && build <= 65535 )) || exit 1
output="$(realpath -m "${DIST_DIR:-$root/dist}")"
mkdir -p "$output"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cp "$input/cfbrouter-agent.exe" "$input/cfbrouter-desktop.exe" "$root/packaging/windows/"* "$work/"
cp "$root/desktop/src/cfbrouter.ico" "$work/"
cd "$work"
makensis -V2 close.nsi
wixl -a x64 -D "Version=$major.$minor.$build" -o cfbrouter.msi cfbrouter.wxs
python3 dialogs.py
mkdir extracted
msiextract -C extracted cfbrouter.msi
for name in cfbrouter-agent.exe cfbrouter-desktop.exe; do
    cmp "$name" "$(find extracted -type f -name "$name" -print -quit)"
done
makensis -V2 setup.nsi
mv cfbrouter.msi "$output/cfbrouter-$version-x64.msi"
mv cfbrouter-installer.exe "$output/cfbrouter-$version-setup-x64.exe"
