# cfbrouter

Use your gaming PC for LLM jobs while you’re away. Queue work from a Python app, close it, and pick up the results later. When your PC is idle, cfbrouter starts your local model and works through the queue. When you come back, it stops taking jobs and frees the GPU.

![cfbrouter dashboard showing queued jobs, completed requests and available agents](docs/dashboard.png)

[See the desktop app and more screenshots](docs/screenshots.md)

## Quick start

Try it on one Linux PC with a local OpenAI-compatible inference engine. [Download the server and desktop agent](https://github.com/cofob/cfbrouter/releases) and put the server binary on your PATH.

In a new directory, run the following commands. Enter an admin password when prompted (at least 12 characters).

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
cfbrouter --config config.toml serve
```

1. Open the desktop app, [add your model](docs/usage.md#connect-a-pc) and connect to `http://127.0.0.1:8080`.
2. Sign in to the [dashboard](http://127.0.0.1:8080/admin/), create an application token and [submit your first job](docs/usage.md#submit-a-job-and-retrieve-the-result).

To queue jobs while your PC is off, [run the server on an always-on host](docs/deployment.md) and connect the desktop app over HTTPS.
