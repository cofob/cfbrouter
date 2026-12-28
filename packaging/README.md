# Native Linux packages

The scripts wrap already-built native binaries. They do not compile Rust, create
signatures, or install packages on the build host. Build the binaries in a baseline
environment for the oldest supported distribution so their glibc and system-library
requirements remain valid on newer releases.

## Debian

```sh
packaging/build-deb.sh
```

The script always builds the `cfbrouter-agent` package. It also builds
`cfbrouter-desktop` when `desktop/target/release/cfbrouter-desktop` exists. To require
that binary, pass `--with-desktop`. To skip it, pass `--without-desktop`. Add
`--with-backend` to build the separate backend package.

```sh
packaging/build-deb.sh --with-backend --with-desktop
```

Outputs go to root `dist/` by default. `VERSION` and `DIST_DIR` can override the Cargo
workspace version and output directory. The agent package installs a user systemd unit
for headless operation and puts `agent.toml.example` in
`/usr/share/doc/cfbrouter-agent/`. Copy it to `~/.config/cfbrouter/agent.toml`, complete
the profile and server URL, then run `cfbrouter-agent login` before enabling the unit.
Reload and enable it for that user with `systemctl --user daemon-reload` and
`systemctl --user enable --now cfbrouter-agent.service`.

The optional backend package installs `cfbrouter`, a system systemd unit, and the
deployment config example. It does not enable or start the backend. Install and fill in
`/etc/cfbrouter/config.toml` from the example with owner `root:cfbrouter` and mode
`0640`, then enable `cfbrouter-backend.service` explicitly.

## Fedora RPM

```sh
packaging/build-rpm.sh
packaging/build-rpm.sh --with-backend --with-desktop
```

This requires `rpmbuild` and `rpm`. It has the same package selection, version, output,
service, and configuration behavior as the Debian script. The desktop RPM depends on
the matching agent RPM.

## Artifact checks

Inspect the package metadata and file manifests before installation.

```sh
packaging/test-linux-packages.sh
```

The backend and agent configuration examples are installed as examples only. Neither
the package build nor package install writes credentials or installation-specific URLs.
