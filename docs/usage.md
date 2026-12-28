# Use cfbrouter

To run from source, follow the [build instructions](development.md).

## Connect a PC

1. Install `cfbrouter-agent` and `cfbrouter-desktop` in the same directory. For a server without a desktop or for installation over SSH, see [Headless agent](deployment.md#headless-agent).
2. Open cfbrouter and choose **Settings**. Enter the server URL. Keep the `user` idle policy on a workstation. Adjust the idle time, CPU and GPU limits, sampling window, and minimum free memory as needed.
3. Under **Profiles**, choose **Add profile**. Enter a unique ID, model name, operation, resource group, engine URL, and executable. Supply arguments as a JSON array, such as `["serve","local-chat","--host","127.0.0.1","--port","8000"]` for `vllm`. Use a JSON object for environment variables. If the engine requires a bearer token, supply the path to its token file. See the [example profile](../crates/agent/config.example.toml).
4. For chat, use `chat.completions`. For embeddings, add another profile with a different ID, set its operation to `embeddings`, and disable streaming. Give profiles that share a GPU the same resource group. Use `gpu-0` for the first NVIDIA card. The agent reads GPU load through `nvidia-smi`. Choose **Save settings**.
5. Connect from the dashboard. Scan the QR code on your phone or open the link on your PC. Compare the codes on both screens and approve enrollment with the admin password or OIDC. If you have an invitation, supply the path to the single-use invitation file instead. Enable autostart if you want the app to run when you sign in.

You can reopen **Settings** from the app or tray after enrollment. The agent uses `~/.config/cfbrouter/agent.toml` on Linux or `%APPDATA%\cfbrouter\agent.toml` on Windows by default. If you edit TOML manually, restart the agent. Keep the server URL consistent with the registration. See [Headless agent](deployment.md#headless-agent) for URL precedence and CLI controls.

By default, the agent waits for 15 minutes without user input and for low system load. Linux needs idle time data from logind or `xprintidle` under X11. Without that data a workstation stays unavailable for inference. A request starts the model, which stays loaded for five minutes after the last request. When you return to your PC, the active request gets up to 30 seconds to finish.

Choose **Pause** to stop accepting work. To interrupt a request and free the GPU immediately, choose **Stop now** from the tray or app. Choose **Resume** to accept work again.

On Windows, **Check for updates** is off by default. Enable it during setup or in **Settings** for daily checks on GitHub Releases while the app runs. **Check now** runs one check without changing your preference. Stable builds offer newer stable releases. Release candidates can also offer newer candidates. A Windows prompt asks before installation. If you accept, the app downloads the MSI and checks its digest, release tag and GitHub workflow against the signed attestation. A failed check blocks installation. After a successful check, the app starts Windows Installer and shuts down the agent.

## Connect an application

Open **Tokens** in the admin console. Set the application ID and grant access to a model and an inbox, such as `local-chat` and `summaries`. Issue a token with `jobs:submit` and `jobs:read`. For subscriptions, add `inbox:receive` and `inbox:ack`. The console displays the full token only once.

Set `CFBROUTER_URL` to the server URL and `CFBROUTER_API_KEY` to the token. Store the token in a secret manager. To rotate it, issue another token for the same application, switch the client to the new token, then revoke the old one.

## Install the SDK for Python 3.10 or later

To install from source, use `uv add /path/to/cfbrouter/python/cfbrouter`. Once the package is on PyPI, choose the installation that fits your application.

| Use case | Command |
|---|---|
| Submit jobs and read results | `uv add cfbrouter` |
| OpenAI SDK | `uv add 'cfbrouter[openai]'` |
| Pydantic AI | `uv add 'cfbrouter[pydantic-ai]'` |
| Temporal | `uv add 'cfbrouter[temporal]'` |
| All adapters | `uv add 'cfbrouter[openai,pydantic-ai,temporal]'` |

## Request an immediate response

For [direct requests with the OpenAI SDK](api.md#direct-requests-with-the-openai-sdk), grant the token `inference:direct`. Only chat supports streaming. If no compatible PC is free, the server returns HTTP 503. Queue the job if it can wait.

## Submit a job and retrieve the result

This asynchronous example uses the core SDK. The client reads its token from `CFBROUTER_API_KEY`.

```python
import os
from datetime import datetime, timedelta, timezone
from uuid import UUID, uuid4

from cfbrouter import AsyncClient, Job, Result


def make_job() -> Job:
    return Job(
        request_id=uuid4(),
        thread_id=uuid4(),
        operation="chat.completions",
        process_before=datetime.now(timezone.utc) + timedelta(hours=8),
        reply_to="summaries",
        payload={
            "model": "local-chat",
            "messages": [{"role": "user", "content": "What is prefill?"}],
        },
    )


async def submit(job: Job) -> UUID:
    async with AsyncClient(base_url=os.environ["CFBROUTER_URL"]) as client:
        await client.submit(job)
        return job.request_id


async def read_result(request_id: UUID) -> Result:
    async with AsyncClient(base_url=os.environ["CFBROUTER_URL"]) as client:
        return await client.result(request_id, timeout=60)
```

Save the job returned by `make_job()` before calling `await submit(job)`. Retry the same job after a network error. Later, call `await read_result(request_id)` from any process belonging to the application. The 60-second timeout ends the wait and leaves the job on the server. If the server has no complete response after eight hours, the job expires with status `expired`.

For the next chat turn, reuse `thread_id`, generate a new `request_id`, and send the full conversation history. For embeddings, use `operation="embeddings"` and a payload such as `{"model":"local-embed","input":["some text"]}`.

To process results as they arrive, use `client.subscribe("summaries")`. Save each result once by request ID before calling `await delivery.ack()`. Reading a result by ID leaves its event in the inbox.

## Call a model from Temporal

In a pipeline that parses a document, validates the response, and adds it to an index, each model call can run as a child Workflow. Temporal keeps the pipeline state while the PC is busy. Once generation finishes, the next step can fetch the result by ID.

1. Install the SDK with the `temporal` extra. In the admin console, assign the application a `temporal` inbox and grant permission to submit, read, and cancel jobs and to receive and acknowledge inbox deliveries.
2. Register `InferenceWorkflow` and its Activities in the Temporal Worker. Run the inbox subscriber with the same `app_id` and Temporal namespace. Supply the SDK token through a secret manager.
3. Store the input in the application and pass a reference to the immutable data to the parent Workflow. Give each model call a request ID, a thread ID, and an absolute deadline. Start the child Workflow and wait for its status.
4. On success, read the result in the next Activity and save it by ID before the retention period ends. If the status is `expired`, the parent decides whether to submit a new request with a new deadline.

The subscriber signals Temporal with only the completed job ID. If the subscriber is temporarily unavailable, a timer triggers a status check. Run SDK network calls in Activities, outside Workflow code. See the [Temporal Worker example](../examples/temporal/README.md).

## Troubleshoot a waiting job

Check the PC status in the desktop app and the job deadline in the admin console. By default, the agent needs 15 minutes of inactivity and low load. A paused PC cannot accept jobs. If the host is available, check the exact model name, operation, and free GPU memory.

[Python API](api.md) · [Server deployment](deployment.md) · [OpenAPI](../api/openapi.yaml)
