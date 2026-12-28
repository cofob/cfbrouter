# cfbrouter Python API

This guide covers the v1 prototype for Python 3.10 and later. The [HTTP API specification](../api/openapi.yaml) defines requests, responses, and errors. The packages and server are still in development.

| Goal | Client | When all PCs are busy |
|---|---|---|
| Submit a job and return later | `cfbrouter.AsyncClient` | The job waits until `process_before` |
| Get an immediate response or stream | Standard `openai.AsyncOpenAI` client pointed at cfbrouter | The server immediately returns HTTP 503 and skips the queue |

Both clients use an application token from the admin console. Set `CFBROUTER_URL` to your deployment URL without the `/v1` suffix and `CFBROUTER_API_KEY` to the token. The client has no default server address. The API works without a browser session or OIDC account.

## Direct requests with the OpenAI SDK

The token needs `inference:direct` and access to the requested model. Install `openai` or use the SDK that comes with `cfbrouter[openai]`. Replace the sample model names with your own.

```python
import os

from openai import AsyncOpenAI


async def run_direct() -> None:
    async with AsyncOpenAI(
        base_url=os.environ["CFBROUTER_URL"].rstrip("/") + "/v1",
        api_key=os.environ["CFBROUTER_API_KEY"],
        max_retries=0,
    ) as client:
        stream = await client.chat.completions.create(
            model="local-chat",
            messages=[{"role": "user", "content": "What is prefill?"}],
            stream=True,
        )
        async for chunk in stream:
            for choice in chunk.choices:
                print(choice.delta.content or "", end="", flush=True)

        vectors = await client.embeddings.create(
            model="local-embed",
            input=["first document", "second document"],
            encoding_format="float",
        )
        print(len(vectors.data))
```

Without `stream=True`, chat returns a complete JSON response. Embeddings always return a complete response. Each call checks independently for a free PC with a matching profile. The example disables SDK retries so your application can decide how to handle failures.

- `503 no_available_agent` means no compatible PC is free. The server leaves sleeping PCs asleep. To defer the work, explicitly queue a new job with `submit`.
- `504 engine_start_timeout` means a PC was available, but its engine took too long to start.
- Before streaming starts, the server reports errors in an HTTP response with an `error` object. If a stream breaks, treat any partial text as incomplete. The server cannot resume generation automatically.

## Queue client

```python
from cfbrouter import AsyncClient, Delivery, Job, JobStatus, Model, Result
```

`AsyncClient(*, base_url: str | None = None, api_key: str | None = None)` reads missing parameters from the environment. Explicit arguments take precedence. If the URL or token is missing, the client raises `ConfigurationError` before making a network request. Use `async with` or call `await client.aclose()`.

| Method | Return type | HTTP | Permission |
|---|---|---|---|
| `await client.models()` | `list[Model]` | `GET /v1/models` | `models:read` |
| `await client.submit(job)` | `JobStatus` | `POST /v1/jobs` | `jobs:submit` |
| `await client.status(request_id)` | `JobStatus` | `GET /v1/jobs/{id}` | `jobs:read` |
| `await client.result(request_id, timeout=None)` | `Result` | `GET /v1/jobs/{id}/result` | `jobs:read` |
| `await client.cancel(request_id)` | `JobStatus` | `POST /v1/jobs/{id}/cancel` | `jobs:cancel` |
| `await client.receive(inbox, wait=25)` | `Delivery` or `None` | `POST /v1/inboxes/{name}/receive` | `inbox:receive` |
| `client.subscribe(inbox)` | `AsyncIterator[Delivery]` | Repeated calls to `receive` | `inbox:receive` |
| `await delivery.ack()` | `None` | `POST /v1/inboxes/{name}/ack` | `inbox:ack` |

### Types and behavior

- `Model` contains `id`, `operations`, and `available`. Availability may change before you make a request.
- `Job` takes UUIDv4 values for `request_id` and `thread_id`, an `operation` of `chat.completions` or `embeddings`, a JSON object in `payload`, a timezone-aware `datetime` for `process_before`, and a string in `reply_to`. Queued jobs do not support streaming.
- `submit` returns the status of the accepted job. Resubmitting the same ID with an unchanged envelope returns the existing status. Changing the request while reusing its ID raises `ConflictError`.
- `JobStatus` contains `request_id`, `status`, `accepted_at`, `process_before`, `attempts`, and an optional `reason`. Nonterminal states are `accepted`, `queued`, `leased`, and `running`. Cancellation returns the actual state, including success if the job already completed.
- `Result` contains the request and thread IDs, operation, `finished_at`, `expires_at`, and status. For `succeeded`, `response` holds the original JSON. For `failed`, `expired`, or `cancelled`, see `error` for details.
- `result` keeps polling on HTTP 202. The `timeout` parameter limits the total wait in seconds. When it expires, the client raises `TimeoutError` and the job stays on the server. With `None`, the client waits for a final result or API error.
- `receive` waits for 0 to 25 seconds. HTTP 204 means no event is available. `Delivery` contains `delivery_id`, `ack_before`, `result`, and a `request_id` property taken from the result. Acknowledge the delivery after saving the result. Reading by ID or leaving the iterator keeps the delivery unacknowledged.

Each request and each non-streaming response can be up to 4 MiB. The deadline must fall within seven days. The server retains completed results for seven days and reserves each inbox delivery for 60 seconds. An unacknowledged event becomes available again after that interval. Save each result idempotently by request ID before acknowledging it.

### Errors and adapters

`cfbrouter.errors` exports exceptions derived from `CFBRouterError`. HTTP errors use `APIError` with `status_code`, `code`, and `message`. Subclasses include `AuthenticationError` (401), `PermissionDeniedError` (403), `NotFoundError` (404), `ConflictError` (409), `ValidationError` (400, 413, 422), `RateLimitError` (429), and `ServerError` (5xx). Connection failures raise `TransportError`. The final job status in `Result` is independent of errors calling the API.

The optional `cfbrouter.adapters.openai` and `cfbrouter.adapters.pydantic_ai` modules queue requests and wait asynchronously for complete responses. To resume after a restart, use `cfbrouter.adapters.temporal` or store the job ID in your application.

Pass an existing client and the name of an inbox your token can access. The adapters default to `openai` and `pydantic-ai` respectively.

```python
from cfbrouter import AsyncClient
from cfbrouter.adapters.openai import create_async_openai
from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI
from pydantic_ai import Agent


async def run() -> None:
    async with AsyncClient() as client:
        async with create_async_openai(client, reply_to="summaries") as queued:
            reply = await queued.chat.completions.create(
                model="local-chat", messages=[{"role": "user", "content": "Hello"}]
            )
            print(reply.choices[0].message.content)
        async with QueuedPydanticAI("local-chat", client, reply_to="summaries") as adapter:
            result = await Agent(adapter.model).run("Hello")
            print(result.output)
```

[Temporal Worker example](../examples/temporal/README.md) · [Submit a job and retrieve the result](usage.md#submit-a-job-and-retrieve-the-result) · [Deployment](deployment.md)
