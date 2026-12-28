# cfbrouter Python SDK

This package targets Python 3.10 and later. The async queue client uses the public
HTTP API and requires an explicit server URL and application token, either as
constructor arguments or through `CFBROUTER_URL` and `CFBROUTER_API_KEY`.

```python
from cfbrouter import AsyncClient, Job

async with AsyncClient() as client:
    status = await client.submit(job)
```

Install optional adapters with `uv add 'cfbrouter[openai]'`,
`uv add 'cfbrouter[pydantic-ai]'`, or `uv add 'cfbrouter[temporal]'`.
See the repository's `docs/api.md` and `docs/usage.md` for the public contract.

## OpenAI SDK

`create_async_openai` configures the OpenAI async SDK to submit queued jobs and wait
for their complete result. Pass an existing core client and keep the OpenAI context
open for the conversation:

```python
from cfbrouter import AsyncClient
from cfbrouter.adapters.openai import create_async_openai

async with AsyncClient() as client:
    async with create_async_openai(client, reply_to="summaries") as openai:
        answer = await openai.chat.completions.create(
            model="local-chat",
            messages=[{"role": "user", "content": "Summarize this."}],
        )
```

The adapter keeps a stable thread ID per OpenAI client, creates a request ID for each
call, and supports full chat completions and embeddings. Queued `stream=True` calls
are rejected locally. Use a standard `AsyncOpenAI` with `<server>/v1` for direct
requests to an already-free PC.

## Pydantic AI

`QueuedPydanticAI` owns the OpenAI client and provides its model through `.model`:

```python
from pydantic_ai import Agent
from cfbrouter import AsyncClient
from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI

async with AsyncClient() as client:
    async with QueuedPydanticAI("local-chat", client) as queued:
        agent = Agent(queued.model)
        result = await agent.run("Summarize this document.")
```

Keep one adapter instance for a conversation so its model calls share a thread ID.
Store prompts and results in application-owned persistence if the process must resume
after a restart.

## Temporal

The Temporal adapter stores only IDs and status values in Workflow history. The
application supplies callbacks to load an immutable Job envelope and save the complete
Result outside Temporal. See [`examples/temporal`](../../examples/temporal/README.md)
for Worker wiring and the inbox signal-before-ACK loop.
