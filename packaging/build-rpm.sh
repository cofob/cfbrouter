#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
WITH_BACKEND=0
WITH_DESKTOP=auto

usage() {
    cat <<'USAGE'
Usage: packaging/build-rpm.sh [--with-backend] [--with-desktop|--without-desktop]

Build native Fedora RPMs from target/release. The backend package is opt-in.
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

for tool in rpmbuild rpm; do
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

RPM_ARCH="$(rpm --eval '%{_target_cpu}')"
mkdir -p "$DIST_DIR"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/cfbrouter-rpm.XXXXXX")"
trap 'rm -rf "$WORK_DIR"' EXIT
TOPDIR="$WORK_DIR/rpmbuild"
mkdir -p "$WORK_DIR/rpmdb"
mkdir -p "$TOPDIR/BUILD" "$TOPDIR/BUILDROOT" "$TOPDIR/RPMS" \
    "$TOPDIR/SOURCES" "$TOPDIR/SPECS" "$TOPDIR/SRPMS"

build_agent() {
    cp "$AGENT_BIN" "$TOPDIR/SOURCES/cfbrouter-agent"
    cp "$AGENT_CONFIG" "$TOPDIR/SOURCES/agent.toml.example"
    cat >"$TOPDIR/SOURCES/cfbrouter-agent.service" <<'UNIT'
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
    cat >"$TOPDIR/SPECS/cfbrouter-agent.spec" <<SPEC
Name: cfbrouter-agent
Version: $VERSION
Release: 1
Summary: Headless cfbrouter inference agent
License: NOASSERTION
BuildArch: $RPM_ARCH
Requires: ca-certificates
Source0: cfbrouter-agent
Source1: agent.toml.example
Source2: cfbrouter-agent.service

%description
Headless inference agent and user systemd unit for cfbrouter.

%install
install -D -m 0755 %{SOURCE0} %{buildroot}/usr/bin/cfbrouter-agent
install -D -m 0644 %{SOURCE1} %{buildroot}/usr/share/doc/cfbrouter-agent/agent.toml.example
install -D -m 0644 %{SOURCE2} %{buildroot}/usr/lib/systemd/user/cfbrouter-agent.service

%files
/usr/bin/cfbrouter-agent
/usr/share/doc/cfbrouter-agent/agent.toml.example
/usr/lib/systemd/user/cfbrouter-agent.service
SPEC
    rpmbuild --define "_tmppath $WORK_DIR" --define "_dbpath $WORK_DIR/rpmdb" --define "_topdir $TOPDIR" -bb "$TOPDIR/SPECS/cfbrouter-agent.spec"
    cp "$TOPDIR/RPMS/$RPM_ARCH/cfbrouter-agent-$VERSION-1.$RPM_ARCH.rpm" "$DIST_DIR/"
}

build_desktop() {
    cp "$DESKTOP_BIN" "$TOPDIR/SOURCES/cfbrouter-desktop"
    cat >"$TOPDIR/SOURCES/cfbrouter.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=cfbrouter
Comment=Manage the cfbrouter inference agent
Exec=/usr/bin/cfbrouter-desktop
Terminal=false
Categories=Utility;Network;
DESKTOP
    cat >"$TOPDIR/SPECS/cfbrouter-desktop.spec" <<SPEC
Name: cfbrouter-desktop
Version: $VERSION
Release: 1
Summary: cfbrouter desktop controls
License: NOASSERTION
BuildArch: $RPM_ARCH
Requires: cfbrouter-agent = $VERSION-1
Requires: vulkan-loader, libxkbcommon-x11, fontconfig
Source0: cfbrouter-desktop
Source1: cfbrouter.desktop

%description
Desktop controls for a local cfbrouter inference agent.

%install
install -D -m 0755 %{SOURCE0} %{buildroot}/usr/bin/cfbrouter-desktop
install -D -m 0644 %{SOURCE1} %{buildroot}/usr/share/applications/cfbrouter.desktop

%files
/usr/bin/cfbrouter-desktop
/usr/share/applications/cfbrouter.desktop
SPEC
    rpmbuild --define "_tmppath $WORK_DIR" --define "_dbpath $WORK_DIR/rpmdb" --define "_topdir $TOPDIR" -bb "$TOPDIR/SPECS/cfbrouter-desktop.spec"
    cp "$TOPDIR/RPMS/$RPM_ARCH/cfbrouter-desktop-$VERSION-1.$RPM_ARCH.rpm" "$DIST_DIR/"
}

build_backend() {
    cp "$BACKEND_BIN" "$TOPDIR/SOURCES/cfbrouter"
    cp "$ROOT_DIR/deploy/local.example.toml" "$TOPDIR/SOURCES/local.example.toml"
    cp "$BACKEND_CONFIG" "$TOPDIR/SOURCES/config.example.toml"
    cat >"$TOPDIR/SOURCES/cfbrouter-backend.service" <<'UNIT'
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
    cat >"$TOPDIR/SPECS/cfbrouter-backend.spec" <<SPEC
Name: cfbrouter-backend
Version: $VERSION
Release: 1
Summary: Single-process cfbrouter inference backend
License: NOASSERTION
BuildArch: $RPM_ARCH
Requires: ca-certificates, shadow-utils
Source0: cfbrouter
Source1: config.example.toml
Source2: cfbrouter-backend.service
Source3: local.example.toml

%description
Single-process cfbrouter backend service.

%pre
getent group cfbrouter >/dev/null || groupadd --system cfbrouter
getent passwd cfbrouter >/dev/null || useradd --system --gid cfbrouter --home-dir /var/lib/cfbrouter --no-create-home --shell /sbin/nologin cfbrouter

%install
install -D -m 0755 %{SOURCE0} %{buildroot}/usr/bin/cfbrouter
install -D -m 0644 %{SOURCE1} %{buildroot}/usr/share/doc/cfbrouter-backend/config.example.toml
install -D -m 0644 %{SOURCE2} %{buildroot}/usr/lib/systemd/system/cfbrouter-backend.service
install -D -m 0644 %{SOURCE3} %{buildroot}/usr/share/doc/cfbrouter-backend/local.example.toml
install -d -m 0750 %{buildroot}/etc/cfbrouter

%post
if [ -x /usr/bin/systemctl ]; then /usr/bin/systemctl daemon-reload >/dev/null 2>&1 || :; fi

%postun
if [ -x /usr/bin/systemctl ]; then /usr/bin/systemctl daemon-reload >/dev/null 2>&1 || :; fi

%files
/usr/bin/cfbrouter
%attr(0750,root,cfbrouter) /etc/cfbrouter
/usr/share/doc/cfbrouter-backend/config.example.toml
/usr/share/doc/cfbrouter-backend/local.example.toml
/usr/lib/systemd/system/cfbrouter-backend.service
SPEC
    rpmbuild --define "_tmppath $WORK_DIR" --define "_dbpath $WORK_DIR/rpmdb" --define "_topdir $TOPDIR" -bb "$TOPDIR/SPECS/cfbrouter-backend.spec"
    cp "$TOPDIR/RPMS/$RPM_ARCH/cfbrouter-backend-$VERSION-1.$RPM_ARCH.rpm" "$DIST_DIR/"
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
printf 'RPM packages written to %s\n' "$DIST_DIR"
