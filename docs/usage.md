# Use cfbrouter

To run from source, follow the [build instructions](development.md).

## Connect a PC

1. Download the matching [release](https://github.com/cofob/cfbrouter/releases). On Windows, open the EXE or MSI, confirm **Install**, then choose **Finish**. Leave **Launch cfbrouter** checked to start the app. On Linux, install the agent and desktop packages together. On macOS 14 or later, choose the `arm64` ZIP for Apple Silicon or `x86_64` for Intel and move `cfbrouter.app` to Applications. The Mac app includes the command-line agent. The bundle is ad hoc signed and has no Apple notarization. For a machine without a desktop, see [Headless agent](deployment.md#headless-agent).
2. Open cfbrouter. The setup wizard appears when you have no model profiles. Enter the server URL and choose **Connect**. Open the link in your browser or scan the QR code, compare the codes and approve the connection. For unattended enrollment, enter the path to a single-use invitation file. You can also **Choose models first** and connect later.
3. Select the local models you want to share. Check the **Chat** or **Embeddings** choice for each model. Turn off **Require GPU** for CPU-only workloads. Your clients should use the exact model names shown here, including tags.
4. Keep **User** on a workstation. Check the idle time and load limits. Choose **Finish setup** to save the profiles.
5. On Windows, left-click the tray icon for the compact status panel and right-click for the menu. Drag the title bar to move the window. It keeps your chosen position as you move between setup steps during this session. Closing the window hides it in the tray. Choose **Quit cfbrouter** to exit. On macOS, use the cfbrouter icon in the menu bar. Enable **Start cfbrouter at sign-in** if you want automatic startup.

See the [desktop and dashboard screenshots](screenshots.md).

### Find local models

The wizard checks Ollama on this PC and, on macOS, LM Studio. If Ollama is stopped, the wizard also looks for local manifests under `OLLAMA_MODELS` or `~/.ollama/models`. It does not start engines, download models or run inference. It lists up to 128 models per engine. The suggested operation may be inferred from a model name when metadata is unavailable. Use **Search again** after installing a model or starting an engine. The same list is available without the desktop app.

```sh
cfbrouter-agent discover --json
```

With existing profiles, open **Settings → Models → Find local models**. Choose **Add selected**, review the profiles and choose **Save settings**. Check **Require GPU** separately for any CPU-only models.

Use **Add manually** for custom servers, nonstandard ports or a local API token. Give each profile a unique ID and use the exact model name your clients will request. Profiles sharing a GPU should use the same resource group, such as `gpu-0`. Use a separate profile for embeddings.

### Ollama

Install Ollama on Windows, Linux or macOS and download the model first. Start Ollama and check its model list with `ollama list`. Select **Ollama** and copy the model name, including any tag. The default local server is `http://127.0.0.1:11434`. Use the server root without `/v1`. The app supplies the API paths and controls model loading.

### LM Studio on macOS

Download a model in LM Studio and start its local server. Choose **LM Studio** in the Mac app. Use the model key from the server's model list and keep the default `http://127.0.0.1:1234` unless you changed the port. Use a server supporting LM Studio's v1 model management API. If it requires an API token, set **Local bearer token file** to a file readable only by your user.

### Custom OpenAI-compatible server

Select **Custom**. Enter the local base URL, executable and startup arguments. For example, use `vllm` with `["serve","local-chat","--host","127.0.0.1","--port","8000"]` and set the readiness path to `/health`. Use a JSON object for environment variables. Set an optional stop command if the engine needs a shutdown hook. See the [example profile](../crates/agent/config.example.toml).

### Resource limits and startup

The default configuration file locations are listed below.

| System | Configuration |
| --- | --- |
| Linux | `~/.config/cfbrouter/agent.toml` |
| macOS | `~/Library/Application Support/cfbrouter/agent.toml` |
| Windows | `%APPDATA%\cfbrouter\agent.toml` |

If you edit TOML manually, restart the agent. Keep the server URL consistent with the registration. See [Headless agent](deployment.md#headless-agent) for URL precedence and CLI controls.

The Windows and Linux GPU check uses `nvidia-smi`. The Mac agent reads GPU utilization through IOKit and uses available system memory for the shared memory budget on Apple Silicon. When the required GPU reading is unavailable, the agent waits. Turn off **Require GPU** for a CPU-only profile.

By default, the agent waits for 15 minutes without user input and for low system load. Linux needs idle time data from logind or `xprintidle` under X11. Without that data a workstation stays unavailable for inference. A request starts the model, which stays loaded for five minutes after the last request. When you return to your PC, the active request gets up to 30 seconds to finish.

Choose **Pause** to stop accepting work. To interrupt a request and free the GPU immediately, choose **Stop now** from the tray or app. Choose **Resume** to accept work again.

The desktop app reads the system animation preference at startup on Windows, macOS and GNOME. Restart the app after changing that preference. Reduced motion skips panel transitions, button movement and status pulses.

Windows keeps a single tray icon per session. Starting the app again opens the existing window. During installation the MSI asks the running desktop to quit. For older versions, choose **Quit cfbrouter** and retry if setup reports that files are in use.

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

Set **Settings → Resources → Max parallel requests** or `max_parallelism` in agent.toml to a value from 1 to 32. For one run use `cfbrouter-agent run --max-parallelism 2`. The default is 1. Update both the server and the agent for parallel execution. Queued and direct requests share the limit. The same profile reuses one engine, which may have its own parallelism limit. Different profiles can run together if they have different resource groups. Queued chat messages in one conversation keep their order.

The agent subtracts CPU time used by its own process tree. On Windows and Linux it also estimates its share of NVIDIA GPU usage when per-process counters are available. Shared external servers and unavailable counters retain the host reading. Free memory checks use actual available memory. High load can delay new jobs, but does not interrupt an admitted job during startup or generation.

Select **Force now · Skip all checks** or run `cfbrouter-agent resume --force` to accept jobs immediately on a connected PC. This skips idle detection, CPU sampling, GPU load, RAM and VRAM checks. A model can run out of memory. The server still needs a matching job and the model may need time to load. Select **Force active · Restore checks** or run `cfbrouter-agent resume` to restore your policy. Pause and Stop now also clear force mode.

To skip checks across restarts, clear **Check idle, CPU, GPU, RAM and VRAM before jobs** under **Settings → Resources**, or set `scheduling_checks = false` in agent.toml and restart the agent. For one process use `cfbrouter-agent run --no-scheduling-checks`. Pause and Stop now still work.

Select **Accept jobs while active** in the desktop app to start accepting work while you use the PC. CPU, GPU and memory limits still apply. Select **Return to idle-only mode** to restore the usual idle delay. Pause, Stop now and a normal Resume also clear the override. The CLI equivalents are `cfbrouter-agent resume --while-active` and `cfbrouter-agent resume`. The Dedicated policy already allows work during user activity, so it hides this button.

Check the PC status in the desktop app and the job deadline in the admin console. By default, the agent needs 15 minutes of inactivity and low load. A paused PC cannot accept jobs. If the host is available, check the exact model name, operation, and free GPU memory.

[Python API](api.md) · [Server deployment](deployment.md) · [OpenAPI](../api/openapi.yaml)
