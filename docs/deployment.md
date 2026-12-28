# Deploy cfbrouter

## Quick start

The server needs the `cfbrouter` binary, a TOML file, and a data directory. The binary includes SQLite and the admin console. Only agents that run GPU workloads need a GPU.

For a local installation, put the binary on your `PATH`. In Bash, change to the directory where you want to keep the data and run these commands.

```bash
umask 077
hash=$(cfbrouter hash-password)
cat > config.toml <<EOF
[server]
listen = "127.0.0.1:8080"
public_url = "http://127.0.0.1:8080"

[admin]
password_hash = "$hash"
EOF
cfbrouter --config config.toml check
cfbrouter --config config.toml serve
```

Open the [admin console](http://127.0.0.1:8080/admin/). The same password approves new devices. The built-in `cfbrouter hash-password` command generates Argon2id with a random salt.

You can also generate a hash with [mkpasswd](https://manpages.debian.org/trixie/whois/mkpasswd.1.en.html) or [OpenSSL](https://docs.openssl.org/master/man1/openssl-passwd/). Run one command and paste the complete output, including the leading `$`, into `[admin].password_hash` in the [local configuration](../deploy/local.example.toml).

| Format | Prefix | Command |
| --- | --- | --- |
| yescrypt | `$y$` | `mkpasswd -m yescrypt` |
| SHA-512-crypt | `$6$` | `mkpasswd -m sha-512` or `openssl passwd -6` |
| SHA-256-crypt | `$5$` | `mkpasswd -m sha-256` or `openssl passwd -5` |

Specify the method explicitly because tool defaults vary. The server verifies hashes internally. It does not need either utility at runtime. To use a plain-text password, set `password` instead of `password_hash`. Restart the server after changing the configuration.

By default, the server creates `cfbrouter.sqlite3` in its working directory. This database holds jobs, results, credentials, the signing key, and delivery acknowledgments. To choose another location, set `sqlite_path` to an absolute path under `[storage]`. The directory must exist and be writable. The systemd service uses `/var/lib/cfbrouter`. Mount a persistent volume there for Docker. To back up the database, use SQLite's backup facility or stop the server before copying the database and its WAL files. Run one server instance.

Use HTTP on loopback for local testing. To connect other PCs, configure HTTPS with WebSocket support and set `public_url` to the external URL. When the desktop app shows a QR code and a device code, open the link, compare the codes, and enter your password on the server's page. Use a single-use invitation for unattended installation.

## Optional services

You can configure storage, sign-in, and proxying independently. To use an external queue, configure both Redis and RabbitMQ and omit `sqlite_path`. Switching storage modes requires a manual data migration. For OIDC, replace `[admin]` with the `[oidc]` sections. Nginx can verify sessions at the proxy with `auth_request`. The server also verifies sessions itself.

Install `target/release/cfbrouter` as `/usr/bin/cfbrouter` or adjust the executable path in the [sample systemd unit](../deploy/cfbrouter.service). Copy the [sample TOML](../deploy/config.example.toml) to `/etc/cfbrouter/config.toml`. Replace the sample URLs, client IDs, roles, and secret file paths. The service has no default addresses for external systems.

1. Set `server.public_url` to the public address served by Nginx. If Nginx runs on the same host, keep `server.listen` on loopback. For a separate proxy, choose a private address accessible only to Nginx.
2. Store the RabbitMQ and Redis URIs in separate files at the paths specified in `storage`. Grant access to create queues in a dedicated RabbitMQ vhost and to run Redis data operations and scripts. Configure persistent storage for Redis, AOF with `appendfsync always`, and `noeviction`. Reserve enough memory for responses.
3. Set `direct.engine_start_timeout_seconds` to the time allowed for engine startup on direct requests. The default is 60 seconds. If no PC is available, the server returns HTTP 503 immediately.
4. Generate a persistent random HMAC key of at least 32 bytes to verify application tokens. Restrict access to secret files to the service account. Preserve the key during upgrades.

## Connect an OIDC provider

Set `oidc.issuer` to your provider's exact issuer URL. The server reads metadata through OIDC Discovery and verifies the issuer. Configure two clients.

| Client | Provider settings |
|---|---|
| `oidc.web` | Enable the authorization code flow with PKCE S256. Register the exact redirect URI, such as `https://llm.example.org/auth/callback` for `public_url = "https://llm.example.org"`. |
| `oidc.device` | Enable the OAuth 2.0 Device Authorization Grant with OIDC to approve a PC by QR code or short code. |

In each section, set the client ID, authentication method, path to the secret if applicable, and scopes including `openid`. If the provider omits the device authorization endpoint from its metadata, set `oidc.device_authorization_endpoint`. For QR sign-in, the provider must return the `nonce` from the device code request in its ID token. If the provider ignores that parameter, use a [single-use invitation](#headless-agent).

Configure both clients to receive groups or roles in the ID token. Set `oidc.access.claim_path` to the path to the list of values, such as `["groups"]` or `["roles", "names"]`. Specify accepted values for `admin` and `enroll`. Assign the appropriate role to the first administrator at the provider. Registering with the provider alone grants no cfbrouter permissions.

## Start the server

As the service account, check the configuration and start a single server process.

```sh
cfbrouter check --config /etc/cfbrouter/config.toml
cfbrouter serve --config /etc/cfbrouter/config.toml
```

For persistent operation, set `ExecStart` in one systemd service to run `serve` with the absolute path to the binary. Keep only one instance running against that data.

## Optional session checks in Nginx

Include the [sample configuration](../deploy/nginx/cfbrouter.conf) in a dedicated HTTPS `server` block. Nginx terminates TLS and proxies requests to `server.listen`. Keep the backend port private.

- Enable `auth_request /_internal/admin-session` for `/admin` and its subpaths, including static assets, `/api/admin/v1` and its subpaths, and `POST /auth/logout`. Mark the session check route as `internal` and forward the cookie without the request body.
- Allow access to `/auth/login`, `/auth/callback`, and `/auth/device` before sign-in. For the [client API](../api/openapi.yaml), forward the bearer token without a browser redirect. Allow device enrollment and WSS on agent routes. Deny other paths.
- Disable response buffering for `/v1/chat/completions` with `proxy_buffering off`. For both direct POST routes, disable retries on another upstream with `proxy_next_upstream off`. Set Nginx and application timeouts to accommodate model startup, time to first token, and the interval between SSE events.
- Run `nginx -t` before applying changes.

## Verify the installation

Open `/admin/` on your domain in a private browser window. You should see a password prompt or a redirect to your identity provider. Check that the admin API returns HTTP 401 without a session, users without the admin role cannot create an admin session, and unauthenticated requests cannot access the admin console's static files.

Sign in as an administrator, create a test application, and [connect an agent](usage.md). Queue a request with the agent offline, then start the agent and wait for the PC to become idle. Verify that you can retrieve the result and that the console reports one completed job.

## Headless agent

Install `cfbrouter-agent` on the inference host. On Linux, use the agent package or standalone binary. On Windows, use `cfbrouter-agent.exe`. Headless hosts and workstations use the same protocol. Run enrollment and startup under the same account with the same state directory.

**Interactive enrollment**

Run the following command and enter your cfbrouter server URL when prompted.

```sh
cfbrouter-agent login
```

To skip the URL prompt, run `cfbrouter-agent login --server https://llm.example.org`. Open the link on another device and enter the code. After approval, the agent saves the registration. The inference host can run without a browser.

**Unattended enrollment**

Create a single-use invitation in the admin console and provide it to the host as a secret file. This example sets the server URL through the environment.

```sh
export CFBROUTER_URL=https://llm.example.org
cfbrouter-agent login --non-interactive --enrollment-file /run/secrets/cfbrouter-enrollment
cfbrouter-agent run --headless --non-interactive
```

The invitation expires after ten minutes and works only once. Remove the file from the runtime environment after enrollment. On subsequent systemd or Docker starts, use only `run` with the saved state. An application token cannot enroll a PC.

For a dedicated GPU host, set the server URL and idle policy at the top of the TOML file. Add at least one profile with a command to launch the model, following the [sample configuration](../crates/agent/config.example.toml).

```toml
server_url = "https://llm.example.org"
idle_policy = "dedicated"
```

Pass `--config /etc/cfbrouter/agent.toml` to both `login` and `run`. The `--server` flag takes precedence over `CFBROUTER_URL`, followed by the configuration file and the saved registration. For non-interactive enrollment, supply a URL explicitly through the flag, environment, or configuration file. Enroll again to switch servers.

In `dedicated` mode, the agent can run without user input telemetry. CPU, GPU, and free memory checks still apply. Keep the default idle policy on workstations. The `--headless` flag alone leaves idle checks enabled. Use `cfbrouter-agent status --json` for diagnostics and `cfbrouter-agent stop-now` to interrupt work immediately.

Use `cfbrouter-agent settings --json` to print the current settings, including any environment values in profiles. Keep this output private. To validate a complete JSON configuration from standard input, run `cfbrouter-agent settings --json --check`. Use `--save` in place of `--check` to validate and write it to the TOML file. Restart a running headless agent to apply changes.

## Docker and Temporal

Build local Docker images from the repository root.

```sh
docker build --target backend -t cfbrouter-backend -f deploy/Dockerfile .
docker build --target agent -t cfbrouter-agent -f deploy/Dockerfile .
```

Both containers run as UID and GID 10001. Mount `/etc/cfbrouter` read-only. Give the agent a persistent volume at `/var/lib/cfbrouter`. The base agent image ships without a model or engine. Add them to a derived image or mount the executable and its dependencies. The agent runs without access to the Docker socket.

The `ghcr.io/cofob/cfbrouter-backend` image contains the same server binary. Pin the release digest and mount the configuration and secret files read-only. Set a listen address that Nginx can reach on the private container network. Use `ghcr.io/cofob/cfbrouter-agent` on the GPU host.

The client application runs the Temporal Worker and inbox subscriber. They need HTTPS access to cfbrouter and access to the chosen Temporal namespace. Allocate a separate inbox to each application and namespace pair. The server needs no additional inbound ports or Temporal connection. See [Call a model from Temporal](usage.md#call-a-model-from-temporal).

## Upgrades and rollback

Keep the previous binary, configuration, secrets, and storage backups. Validate the new version with `check`. Stop the service, replace the binary, and restart the service. For containers, update the image digest. Verify that agents reconnect and you can retrieve results using existing IDs.

To roll back, restore compatible versions of the program and configuration. After an incompatible migration, restore a consistent backup. Before reopening access, check PC registrations, application permissions, the queue, and unacknowledged results. Repeat any key or device revocations made after the backup.
