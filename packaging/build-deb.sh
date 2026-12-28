#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
WITH_BACKEND=0
WITH_DESKTOP=auto

usage() {
    cat <<'USAGE'
Usage: packaging/build-deb.sh [--with-backend] [--with-desktop|--without-desktop]

Build native Debian packages from target/release. The backend package is opt-in.
If the desktop binary exists, its package is built by default.
Set VERSION and DIST_DIR to override the workspace version and output directory.
USAGE
}

while (($#)); do
    case "$1" in
        --with-backend) WITH_BACKEND=1 ;;
        --with-desktop) WITH_DESKTOP=1 ;;
        --without-desktop) WITH_DESKTOP=0 ;;
        --help|-h) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

version_from_workspace() {
    awk -F '"' '
        /^\[workspace.package\]$/ { in_workspace_package = 1; next }
        /^\[/ { in_workspace_package = 0 }
        in_workspace_package && /^version[[:space:]]*=/ {
            print $2
            exit
        }
    ' "$ROOT_DIR/Cargo.toml"
}

VERSION="${VERSION:-$(version_from_workspace)}"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.~-][A-Za-z0-9.]+)?$ ]]; then
    printf 'invalid package version: %s\n' "$VERSION" >&2
    exit 2
fi

for tool in dpkg-deb dpkg; do
    command -v "$tool" >/dev/null || {
        printf 'missing required command: %s\n' "$tool" >&2
        exit 1
    }
done

AGENT_BIN="$ROOT_DIR/target/release/cfbrouter-agent"
BACKEND_BIN="$ROOT_DIR/target/release/cfbrouter"
DESKTOP_BIN="$ROOT_DIR/desktop/target/release/cfbrouter-desktop"
AGENT_CONFIG="$ROOT_DIR/crates/agent/config.example.toml"
BACKEND_CONFIG="$ROOT_DIR/deploy/config.example.toml"
[[ -x "$AGENT_BIN" ]] || { printf 'missing agent binary: %s\n' "$AGENT_BIN" >&2; exit 1; }
[[ -f "$AGENT_CONFIG" ]] || { printf 'missing agent config example: %s\n' "$AGENT_CONFIG" >&2; exit 1; }
if ((WITH_BACKEND)); then
    [[ -x "$BACKEND_BIN" ]] || { printf 'missing backend binary: %s\n' "$BACKEND_BIN" >&2; exit 1; }
    [[ -f "$BACKEND_CONFIG" ]] || { printf 'missing backend config example: %s\n' "$BACKEND_CONFIG" >&2; exit 1; }
fi
if [[ "$WITH_DESKTOP" == 1 && ! -x "$DESKTOP_BIN" ]]; then
    printf 'missing desktop binary: %s\n' "$DESKTOP_BIN" >&2
    exit 1
fi
if [[ "$WITH_DESKTOP" == auto && -x "$DESKTOP_BIN" ]]; then
    WITH_DESKTOP=1
else
    WITH_DESKTOP="${WITH_DESKTOP/auto/0}"
fi

ARCH="$(dpkg --print-architecture)"
RELEASE=1
mkdir -p "$DIST_DIR"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cfbrouter-deb.XXXXXX")"
trap 'rm -rf "$WORK_DIR"' EXIT

write_control() {
    local stage="$1" package="$2" description="$3" depends="$4"
    mkdir -p "$stage/DEBIAN"
    cat >"$stage/DEBIAN/control" <<CONTROL
Package: $package
Version: $VERSION-$RELEASE
Section: net
Priority: optional
Architecture: $ARCH
Maintainer: Cofob
Depends: $depends
Description: $description
CONTROL
}

build_agent() {
    local stage="$WORK_DIR/agent"
    mkdir -p "$stage/usr/bin" "$stage/usr/share/doc/cfbrouter-agent" \
        "$stage/usr/lib/systemd/user"
    install -m 0755 "$AGENT_BIN" "$stage/usr/bin/cfbrouter-agent"
    install -m 0644 "$AGENT_CONFIG" \
        "$stage/usr/share/doc/cfbrouter-agent/agent.toml.example"
    cat >"$stage/usr/lib/systemd/user/cfbrouter-agent.service" <<'UNIT'
[Unit]
Description=cfbrouter headless inference agent
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/usr/bin/cfbrouter-agent run --headless --non-interactive
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=default.target
UNIT
    write_control "$stage" cfbrouter-agent \
        'Headless cfbrouter inference agent and user systemd unit' \
        'ca-certificates, libc6'
    dpkg-deb --build --root-owner-group "$stage" \
        "$DIST_DIR/cfbrouter-agent_${VERSION}-${RELEASE}_${ARCH}.deb"
}

build_desktop() {
    local stage="$WORK_DIR/desktop"
    mkdir -p "$stage/usr/bin" "$stage/usr/share/applications"
    install -m 0755 "$DESKTOP_BIN" "$stage/usr/bin/cfbrouter-desktop"
    cat >"$stage/usr/share/applications/cfbrouter.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=cfbrouter
Comment=Manage the cfbrouter inference agent
Exec=/usr/bin/cfbrouter-desktop
Terminal=false
Categories=Utility;Network;
DESKTOP
    write_control "$stage" cfbrouter-desktop \
        'cfbrouter desktop controls for the local inference agent' \
        "cfbrouter-agent (= $VERSION-$RELEASE), libc6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libfontconfig1, libvulkan1"
    dpkg-deb --build --root-owner-group "$stage" \
        "$DIST_DIR/cfbrouter-desktop_${VERSION}-${RELEASE}_${ARCH}.deb"
}

build_backend() {
    local stage="$WORK_DIR/backend"
    mkdir -p "$stage/usr/bin" "$stage/usr/share/doc/cfbrouter-backend" \
        "$stage/usr/lib/systemd/system" "$stage/etc/cfbrouter"
    install -m 0755 "$BACKEND_BIN" "$stage/usr/bin/cfbrouter"
    install -m 0644 "$ROOT_DIR/deploy/local.example.toml" "$stage/usr/share/doc/cfbrouter-backend/local.example.toml"
    install -m 0644 "$BACKEND_CONFIG" \
        "$stage/usr/share/doc/cfbrouter-backend/config.example.toml"
    cat >"$stage/usr/lib/systemd/system/cfbrouter-backend.service" <<'UNIT'
[Unit]
Description=cfbrouter backend
After=network-online.target
Wants=network-online.target
ConditionPathExists=/etc/cfbrouter/config.toml

[Service]
Type=simple
User=cfbrouter
StateDirectory=cfbrouter
StateDirectoryMode=0700
WorkingDirectory=/var/lib/cfbrouter
Group=cfbrouter
ExecStart=/usr/bin/cfbrouter serve --config /etc/cfbrouter/config.toml
Restart=on-failure
RestartSec=5
UMask=0077
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true

[Install]
WantedBy=multi-user.target
UNIT
    mkdir -p "$stage/DEBIAN"
    cat >"$stage/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if ! getent group cfbrouter >/dev/null; then
    addgroup --system cfbrouter
fi
if ! getent passwd cfbrouter >/dev/null; then
    adduser --system --ingroup cfbrouter --home /var/lib/cfbrouter \
        --no-create-home --shell /usr/sbin/nologin cfbrouter
fi
install -d -o root -g cfbrouter -m 0750 /etc/cfbrouter
if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
fi
exit 0
POSTINST
    chmod 0755 "$stage/DEBIAN/postinst"
    cat >"$stage/DEBIAN/postrm" <<'POSTRM'
#!/bin/sh
set -e
if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
fi
exit 0
POSTRM
    chmod 0755 "$stage/DEBIAN/postrm"
    write_control "$stage" cfbrouter-backend \
        'Single-process cfbrouter inference backend' \
        'adduser, ca-certificates, libc6'
    dpkg-deb --build --root-owner-group "$stage" \
        "$DIST_DIR/cfbrouter-backend_${VERSION}-${RELEASE}_${ARCH}.deb"
}

build_agent
if ((WITH_DESKTOP)); then
    build_desktop
else
    printf 'Skipping desktop package; pass --with-desktop after building %s\n' "$DESKTOP_BIN"
fi
if ((WITH_BACKEND)); then
    build_backend
fi
printf 'Debian packages written to %s\n' "$DIST_DIR"
