#!/usr/bin/env bash
# Run from the repository root on macOS with the two release binaries.
set -euo pipefail

version=${VERSION:-$(awk -F '"' '/^version =/ {print $2; exit}' Cargo.toml)}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[1-9][0-9]*)?$ ]]
IFS=. read -r major minor patch <<< "${version%%-*}"
rc=99
if [[ $version == *-rc.* ]]; then rc=${version##*.}; fi
build="$major.$minor.$((patch * 100 + rc))"
arch=$(uname -m)
output=${DIST_DIR:-dist}
archive="$output/cfbrouter-$version-macos-$arch.zip"
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
app="$temporary/cfbrouter.app"
bin="$app/Contents/MacOS"
mkdir -p "$bin" "$output"
install -m 755 target/release/cfbrouter-agent desktop/target/release/cfbrouter-desktop "$bin/"
sed -e "s/SHORT_VERSION/${version%%-*}/" -e "s/BUILD_VERSION/$build/" \
    packaging/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# Sign nested code first. Ad hoc signatures do not provide a Developer ID.
codesign --force --sign - "$bin/cfbrouter-agent"
codesign --force --sign - "$app"
ditto -c -k --keepParent "$app" "$archive"

# Verify the delivered archive, including permissions and the bundled agent.
ditto -x -k "$archive" "$temporary/unpacked"
installed="$temporary/unpacked/cfbrouter.app"
codesign --verify --deep --strict --verbose=2 "$installed"
for binary in "$installed/Contents/MacOS/"cfbrouter-*; do
    test -x "$binary"
    lipo "$binary" -verify_arch "$arch"
done
"$installed/Contents/MacOS/cfbrouter-agent" --help
python3 - "$installed/Contents/MacOS/cfbrouter-desktop" <<'PY'
import subprocess
import sys
subprocess.run([sys.argv[1], "--check-tray"], check=True, timeout=20)
PY
