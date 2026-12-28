# cfbrouter Python SDK

This package targets Python 3.10 and later. The async queue client uses the public
HTTP API and requires an explicit server URL and application token, either as
constructor arguments or through `CFBROUTER_URL` and `CFBROUTER_API_KEY`.

```python
from cfbrouter import AsyncClient, Job, JobStatus


async def submit(job: Job) -> JobStatus:
    async with AsyncClient() as client:
        return await client.submit(job)
```

Install optional adapters with `uv add 'cfbrouter[openai]'`,
`uv add 'cfbrouter[pydantic-ai]'`, or `uv add 'cfbrouter[temporal]'`.
See the [Python API](https://github.com/cofob/cfbrouter/blob/main/docs/api.md)
and [job example](https://github.com/cofob/cfbrouter/blob/main/docs/usage.md#submit-a-job-and-retrieve-the-result).

## OpenAI SDK

`create_async_openai` configures the OpenAI async SDK to submit queued jobs and wait
for their complete result. Pass an existing core client and keep the OpenAI context
open for the conversation.

```python
from cfbrouter import AsyncClient
from cfbrouter.adapters.openai import create_async_openai


async def summarize(text: str) -> str | None:
    async with AsyncClient() as client:
        async with create_async_openai(client, reply_to="summaries") as openai:
            answer = await openai.chat.completions.create(
                model="local-chat",
                messages=[
                    {"role": "user", "content": f"Summarize this document.\n{text}"}
                ],
            )
            return answer.choices[0].message.content
```

The adapter keeps a stable thread ID per OpenAI client, creates a request ID for each
call, and supports full chat completions and embeddings. Queued `stream=True` calls
are rejected locally. Use a standard `AsyncOpenAI` with `<server>/v1` for direct
requests to an available PC.

## Pydantic AI

`QueuedPydanticAI` owns the OpenAI client and exposes its model through `.model`.

```python
from pydantic_ai import Agent
from cfbrouter import AsyncClient
from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI


async def summarize(text: str) -> str:
    async with AsyncClient() as client:
        async with QueuedPydanticAI(
            "local-chat", client, reply_to="summaries"
        ) as queued:
            agent = Agent(queued.model)
            result = await agent.run(f"Summarize this document.\n{text}")
            return result.output
```

Keep one adapter instance for a conversation so its model calls share a thread ID.
Store prompts and results in your application's database if the process must resume
after a restart.

## Temporal

The Temporal adapter stores only IDs and status values in Workflow history. The
application supplies callbacks to load an immutable Job envelope and save the complete
Result outside Temporal. The [Worker example](https://github.com/cofob/cfbrouter/tree/main/examples/temporal)
shows how to signal the Workflow before acknowledging an inbox delivery.
