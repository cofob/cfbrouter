"""Integration with an ephemeral Temporal service and the Pydantic AI client."""

import asyncio
from contextlib import suppress

from pydantic_ai import Agent
from temporalio.client import Client
from temporalio.worker import Worker

from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI
from cfbrouter.adapters.temporal import (
    InferenceActivities,
    InferenceWorkflow,
    InferenceWorkflowInput,
    run_inbox_subscriber,
    workflow_id_for,
)


async def check_adapters(client, job, port):
    async with QueuedPydanticAI(
        "chat", client, reply_to="other", result_timeout=15
    ) as adapter:
        assert (await Agent(adapter.model).run("Привет")).output == "ok"

    for _ in range(50):
        try:
            temporal = await Client.connect(f"127.0.0.1:{port}")
            break
        except RuntimeError:
            await asyncio.sleep(0.25)
    else:
        raise TimeoutError("Temporal did not start")

    saved = {}

    async def load(ref):
        assert ref == "test/envelope"
        return job

    async def save(request_id, result):
        saved[request_id] = result

    activities = InferenceActivities(client, load, save)
    async with Worker(
        temporal,
        task_queue="test",
        workflows=[InferenceWorkflow],
        activities=activities.temporal_activities(),
    ):
        subscriber = asyncio.create_task(
            run_inbox_subscriber(client, temporal, application_id="test", wait=2)
        )
        try:
            status = await asyncio.wait_for(
                temporal.execute_workflow(
                    InferenceWorkflow.run,
                    InferenceWorkflowInput(
                        "test",
                        str(job.request_id),
                        str(job.thread_id),
                        job.process_before.isoformat(),
                        "test/envelope",
                    ),
                    id=workflow_id_for("test", job.request_id),
                    task_queue="test",
                ),
                30,
            )
            assert status.status == "succeeded"
            assert saved[job.request_id].response["echo"] == job.payload
        finally:
            subscriber.cancel()
            with suppress(asyncio.CancelledError):
                await subscriber
    print(
        "Pydantic AI, Temporal Worker, signals and external result storage OK",
        flush=True,
    )
