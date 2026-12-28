#!/usr/bin/env bash
# Run from the repository root after building web/admin/dist.
set -euo pipefail

target=x86_64-unknown-linux-musl
output=${DIST_DIR:-dist}
version=${VERSION:-$(awk -F '"' '/^version =/ {print $2; exit}' Cargo.toml)}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[1-9][0-9]*)?$ ]]
mkdir -p "$output"
if [[ "${1:-}" != --package-only ]]; then
    cargo build --locked --release --workspace --target "$target"
fi

for name in cfbrouter cfbrouter-agent; do
    binary="target/$target/release/$name"
    headers=$(readelf --program-headers --dynamic --wide "$binary")
    if grep -Eq 'INTERP|NEEDED' <<< "$headers"; then
        echo "Dynamic dependency in $binary" >&2
        exit 1
    fi
    file "$binary"
    "$binary" --help >/dev/null
    tar -C "target/$target/release" -czf "$output/$name-$version-$target.tar.gz" "$name"
done
