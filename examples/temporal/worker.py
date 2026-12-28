"""Example Temporal worker wiring for cfbrouter inference."""

from __future__ import annotations

import asyncio
import os
from dataclasses import dataclass
from typing import Protocol
from uuid import UUID

from temporalio import workflow
from temporalio.client import Client as TemporalClient
from temporalio.worker import Worker

from cfbrouter import AsyncClient, Job, Result
from cfbrouter.adapters.temporal import (
    InferenceActivities,
    InferenceWorkflow,
    InferenceWorkflowInput,
    WorkflowJobStatus,
    run_inbox_subscriber,
    workflow_id_for,
)


class ApplicationStorage(Protocol):
    """Persistence owned by the application, not the Temporal history."""

    async def load_job(self, envelope_ref: str) -> Job: ...

    async def save_result_once(self, request_id: UUID, result: Result) -> None: ...


@dataclass(frozen=True, slots=True)
class DocumentWorkflowInput:
    inference: InferenceWorkflowInput


@workflow.defn(name="example.DocumentWorkflow")
class DocumentWorkflow:
    """Small parent example that starts one cfbrouter child Workflow."""

    @workflow.run
    async def run(self, input: DocumentWorkflowInput) -> WorkflowJobStatus:
        child = await workflow.start_child_workflow(
            InferenceWorkflow.run,
            input.inference,
            id=workflow_id_for(
                input.inference.application_id, input.inference.request_id
            ),
            task_queue=workflow.info().task_queue,
        )
        return await child


async def run_worker(storage: ApplicationStorage) -> None:
    """Run the Temporal worker and the cfbrouter inbox subscriber together."""
    temporal_client = await TemporalClient.connect(
        os.environ["TEMPORAL_ADDRESS"],
        namespace=os.environ.get("TEMPORAL_NAMESPACE", "default"),
    )
    cfbrouter_client = AsyncClient()
    activities = InferenceActivities(
        cfbrouter_client,
        storage.load_job,
        storage.save_result_once,
    )
    task_queue = os.environ["TEMPORAL_TASK_QUEUE"]
    application_id = os.environ["CFBROUTER_APPLICATION_ID"]
    worker = Worker(
        temporal_client,
        task_queue=task_queue,
        workflows=[DocumentWorkflow, InferenceWorkflow],
        activities=activities.temporal_activities(),
    )
    try:
        await asyncio.gather(
            worker.run(),
            run_inbox_subscriber(
                cfbrouter_client,
                temporal_client,
                application_id=application_id,
                inbox="temporal",
            ),
        )
    finally:
        await cfbrouter_client.aclose()
