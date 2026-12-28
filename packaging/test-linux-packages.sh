#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
found=0

shopt -s nullglob
for package in "$DIST_DIR"/*.deb; do
    command -v dpkg-deb >/dev/null || { echo 'dpkg-deb is required to inspect .deb files' >&2; exit 1; }
    dpkg-deb --info "$package" >/dev/null
    dpkg-deb --contents "$package" >/dev/null
    found=1
done
rpms=("$DIST_DIR"/*.rpm)
if ((${#rpms[@]})); then
    rpm_db="$(mktemp -d)"
    trap 'rm -rf -- "$rpm_db"' EXIT
fi
for package in "${rpms[@]}"; do
    command -v rpm >/dev/null || { echo 'rpm is required to inspect .rpm files' >&2; exit 1; }
    rpm --dbpath "$rpm_db" -qip "$package" >/dev/null
    rpm --dbpath "$rpm_db" -qlp "$package" >/dev/null
    found=1
done
if ((found == 0)); then
    printf 'no .deb or .rpm files found in %s\n' "$DIST_DIR" >&2
    exit 1
fi
printf 'Linux package metadata and file manifests are readable in %s\n' "$DIST_DIR"
