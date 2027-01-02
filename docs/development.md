# Build and test cfbrouter

Run each section from the repository root. Install the latest stable Rust toolchain with Clippy and rustfmt, Node.js 24 with npm, uv, and Docker. The end-to-end tests supply a test engine.

## Server and agent

Build the admin console first. The Rust compiler embeds the files from `web/admin/dist` in the server binary. Rebuild both the console and the server after changing the frontend.

```sh
(cd web/admin && npm ci --ignore-scripts && npm run build)
cargo build --locked --workspace
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Run `cargo build --release --locked -p cfbrouter` to create `target/release/cfbrouter`. To build just the agent, run `cargo build --release --locked -p cfbrouter-agent`. You can skip the frontend build in that case.

## Python

```sh
cd python/cfbrouter
uv sync --locked --all-extras
uv run --no-sync ruff check
uv run --no-sync ruff format --check
uv run --no-sync mypy
uv run --no-sync pytest
uv build
```

## End-to-end tests on Linux

After building the binaries, test SQLite, password authentication, and device enrollment locally. This test runs without Docker, an external OIDC provider, or Nginx.

```sh
CFBROUTER_TEST_LOCAL=1 uv run --python 3.13 --project python/cfbrouter \
  --locked --all-extras --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

Use Docker for the basic test with external storage.

```sh
uv run --no-project --python 3.13 --with './python/cfbrouter[openai]' \
  --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

Run the full test with all adapters and Nginx.

```sh
CFBROUTER_TEST_ADAPTERS=1 CFBROUTER_TEST_NGINX=/usr/sbin/nginx \
  uv run --python 3.13 --project python/cfbrouter --locked --all-extras \
  --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

`CFBROUTER_TEST_ADAPTERS=1` enables Pydantic AI and starts a temporary Temporal server. The inbox subscriber signals the Workflow, and an Activity stores the response outside Workflow history.

Set `CFBROUTER_TEST_NGINX` to the nginx executable to include proxy routing in the test. The test creates a temporary configuration and uses a separate port. The server, agent, and test identity provider communicate over HTTP on loopback. The external storage test starts temporary `redis:7-alpine` and `rabbitmq:4-alpine` containers with local ports. The tests use disposable credentials and run without a GPU.

The tests cover OIDC, token creation in the admin console, invitation and device code enrollment, duplicate requests, deadlines, cancellation, server restarts, request body preservation, result retrieval by ID, and delivery acknowledgments. The agent runs two instances of the [test engine](../tests/engine.py). The OpenAI SDK exercises chat, SSE, and embeddings. During a slow job, the test stops the agent, resumes it, and checks that the job retries.

## Desktop app

The desktop app has its own Cargo workspace to keep GPUI dependencies out of the server and command-line agent builds. Linux requires the [GPUI libraries](../.github/actions/desktop-deps/action.yml), an X11 or XWayland session, and a Vulkan driver. The system tray uses StatusNotifierItem.

```sh
cargo build --release --locked -p cfbrouter-agent
cargo build --release --locked --manifest-path desktop/Cargo.toml
cargo clippy --locked --manifest-path desktop/Cargo.toml --all-targets -- -D warnings
cp target/release/cfbrouter-agent desktop/target/release/
desktop/target/release/cfbrouter-desktop
```

On Windows, put both `.exe` files in the same directory. [Configure a local profile](usage.md#connect-a-pc) on first launch.

On macOS, install the Xcode command line tools. To package a native app for the current machine, run the following commands. The verification step starts an AppKit status item in the logged-in user session.

```sh
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --locked --release -p cfbrouter-agent
cargo build --locked --release --manifest-path desktop/Cargo.toml
packaging/build-macos.sh
```

The script verifies the ad hoc signature and launches the CLI and the native tray test from a fresh extraction. GitHub Actions repeats this on Apple Silicon and Intel. Developer ID signing and Apple notarization are separate from GitHub build attestations.

## Build packages locally

On x86-64 Linux, Docker builds the server, agent, and desktop app on Debian 13. The build writes three DEB and three RPM files to `dist/`. Install matching versions of the agent and desktop app on a workstation. A headless GPU host needs only the agent package.

```sh
docker build -f deploy/Dockerfile --target packages --output type=local,dest=dist .
```

To test the binaries shipped in the DEB packages, extract them and run the [end-to-end tests](#end-to-end-tests-on-linux) in the same shell.

```sh
package_root=$(mktemp -d)
for package in dist/*.deb; do dpkg-deb -x "$package" "$package_root"; done
export CFBROUTER_BIN_DIR="$package_root/usr/bin"
```

After building the admin console, you can package static Linux x86-64 binaries for the server and command-line agent. The script checks for dynamic dependencies with `readelf` and runs both binaries.

```sh
rustup target add x86_64-unknown-linux-musl
sudo apt-get install musl-tools
packaging/build-musl.sh
```

On Windows x64, install stable Rust with MSVC and the C++ components of Visual Studio Build Tools.

```powershell
cargo build --locked --release -p cfbrouter-agent
cargo build --locked --release --manifest-path desktop/Cargo.toml
New-Item -ItemType Directory windows-bin
Copy-Item target/release/cfbrouter-agent.exe, desktop/target/release/cfbrouter-desktop.exe windows-bin
```

Copy the `windows-bin` directory to the repository root on Ubuntu 24.04. GNOME msitools builds a per-user MSI. The NSIS installer bundles that same MSI. Both installers go to `dist/`.

```sh
sudo apt-get install wixl msitools nsis python3
packaging/build-windows.sh
```

## Releases

CI checks pull requests and `main`. A new push cancels outdated checks on the same branch. npm, uv, and Cargo caches are keyed by dependencies and platform. CI reuses a tested desktop binary when the source, Rust version, and GPUI build settings match. A Windows runner opens the MSI, cancels before installation, completes an interactive install and checks icon resources. It also tests silent EXE installation and removal. It then installs an earlier MSI, upgrades it, and checks that Windows lists exactly one registration for the new version.

Before a release, synchronize the versions in `Cargo.toml`, `desktop/Cargo.toml`, `web/admin/package.json`, and `python/cfbrouter/pyproject.toml`. Update the lockfiles. Once CI passes, tag the tested commit. These commands create the first release candidate.

```sh
git tag -a v0.1.0-rc.1 -m "cfbrouter 0.1.0 RC 1"
git push origin v0.1.0-rc.1
```

- A `vX.Y.Z-rc.N` tag runs checks, publishes to GHCR, and creates a GitHub prerelease. The Python package version is `X.Y.ZrcN`. The last numeric field in the MSI version is `100 × Z + N` for a release candidate and `100 × Z + 99` for a stable release. This lets Windows Installer upgrade a release candidate to the stable version.
- A `vX.Y.Z` tag also publishes `cfbrouter` to PyPI through Trusted Publishing. Before the first stable tag, register a publisher for this repository, the `release.yml` workflow, and the `pypi` GitHub environment. The Rust crates stay unpublished.
- The `cfbrouter-backend` and `cfbrouter-agent` Docker images use the tested binaries. GHCR stores the installer archives as `cfbrouter-linux`, `cfbrouter-windows` and `cfbrouter-macos` OCI artifacts. CI downloads them again after upload and verifies their SHA-256 checksums. GitHub Releases includes the installers, both Mac app ZIPs, two static musl archives, the Python package, and `SHA256SUMS`. GitHub attests these files together. The release also includes the detached Sigstore bundle `cfbrouter.sigstore.json` for the Windows updater.

Download the release files into one directory. Verify the origin of the checksum manifest, then check every file against it.

```sh
gh attestation verify SHA256SUMS --repo cofob/cfbrouter --signer-workflow cofob/cfbrouter/.github/workflows/release.yml
sha256sum --check SHA256SUMS
gh attestation verify ./*.msi --bundle cfbrouter.sigstore.json --repo cofob/cfbrouter --signer-workflow cofob/cfbrouter/.github/workflows/release.yml
```

To test the built-in verifier from the checkout, set `CFBROUTER_TEST_TAG` to the full tag including `v` and `CFBROUTER_TEST_DIST` to the absolute path of the downloaded release. Run `cargo test --manifest-path desktop/Cargo.toml --release --locked verify_release_assets -- --ignored`. It must accept the signed MSI and reject a different digest or tag.

## Prototype limitations

- Run a single server instance. Each agent advertises its parallel request limit in the WebSocket hello. Older agents default to one slot. Attempts have independent cancellation and lease renewal. One profile can share an engine across requests. Different profiles in the same resource group cannot run together. Profiles in different resource groups can stay loaded together. The scheduler uses the last successful conversation and engine state to choose a warm host. The engine determines whether the prefix is still in its KV cache.
- SQLite stores the result and inbox event in one transaction. With external storage, Redis holds jobs, results, sessions, permissions, and delivery state, including named inboxes. RabbitMQ carries job and result references in two durable queues. Those references cannot restore lost Redis data.
- The admin console shows connected agents, the latest 200 jobs, and counters. Detailed token usage, cost tracking, and history export are unavailable.
- The end-to-end test checks that tools and structured output settings reach the engine. Verify schema compliance, model latency, and GPU memory release on the target PC.
