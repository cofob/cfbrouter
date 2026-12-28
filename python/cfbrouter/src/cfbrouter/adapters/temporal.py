"""Temporal workflow, activities, and inbox notification bridge."""

from __future__ import annotations

import asyncio
import contextlib
from collections.abc import Callable
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import Protocol
from uuid import UUID

try:
    from temporalio import activity, workflow
    from temporalio.client import Client
    from temporalio.common import RetryPolicy
    from temporalio.exceptions import ApplicationError
    from temporalio.service import RPCError, RPCStatusCode
except ImportError as exc:  # pragma: no cover - no-extra install check
    raise ImportError(
        "Temporal integration requires the optional extra: uv add 'cfbrouter[temporal]'"
    ) from exc

from ..client import AsyncClient
from ..errors import (
    AuthenticationError,
    ConflictError,
    NotFoundError,
    PermissionDeniedError,
    ValidationError,
)
from ..models import Job, JobState, Result


class JobLoader(Protocol):
    """Application callback that loads an immutable job envelope by reference."""

    async def __call__(self, envelope_ref: str) -> Job: ...


class ResultSink(Protocol):
    """Application callback that saves results idempotently outside Temporal."""

    async def __call__(self, request_id: UUID, result: Result) -> None: ...


@dataclass(frozen=True, slots=True)
class InferenceWorkflowInput:
    """Identifiers and an external immutable envelope reference for one inference."""

    application_id: str
    request_id: str
    thread_id: str
    process_before: str
    envelope_ref: str
    reply_to: str = "temporal"
    poll_interval_seconds: int = 600

    def __post_init__(self) -> None:
        request = UUID(self.request_id)
        thread = UUID(self.thread_id)
        if request.version != 4 or thread.version != 4:
            raise ValueError("request_id and thread_id must be UUIDv4 values.")
        if not self.application_id.strip() or not self.envelope_ref.strip():
            raise ValueError("application_id and envelope_ref must not be empty.")
        if not self.reply_to.strip():
            raise ValueError("reply_to must not be empty.")
        if self.poll_interval_seconds < 1:
            raise ValueError("poll_interval_seconds must be at least one.")
        _parse_timestamp(self.process_before)


@dataclass(frozen=True, slots=True)
class WorkflowJobStatus:
    """Privacy-safe status returned to workflow history."""

    request_id: str
    status: JobState

    @property
    def terminal(self) -> bool:
        return self.status in {"succeeded", "failed", "expired", "cancelled"}


def workflow_id_for(application_id: str, request_id: UUID | str) -> str:
    """Build the deterministic child Workflow ID specified by the cfbrouter plan."""
    if not application_id or "/" in application_id:
        raise ValueError("application_id must be a non-empty path-safe identifier.")
    return f"cfbrouter/{application_id}/{request_id}"


def _parse_timestamp(value: str) -> datetime:
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as exc:
        raise ValueError("process_before must be an RFC 3339 timestamp.") from exc
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ValueError("process_before must include a timezone.")
    return parsed.astimezone(timezone.utc)


def _safe_status(request_id: UUID, status: JobState) -> WorkflowJobStatus:
    return WorkflowJobStatus(str(request_id), status)


@workflow.defn(name="cfbrouter.InferenceWorkflow")
class InferenceWorkflow:
    """Durable waiter for a submitted cfbrouter job.

    Only IDs, an external envelope reference, deadlines, and status values enter
    Temporal history. Job payloads and model responses stay in application storage.
    """

    def __init__(self) -> None:
        self._input: InferenceWorkflowInput | None = None
        self._result_notified = False

    @workflow.run
    async def run(self, input: InferenceWorkflowInput) -> WorkflowJobStatus:
        self._input = input
        policy = RetryPolicy(
            initial_interval=timedelta(seconds=1),
            backoff_coefficient=2,
            maximum_interval=timedelta(seconds=30),
            maximum_attempts=5,
            non_retryable_error_types=(
                "cfbrouter.AuthenticationError",
                "cfbrouter.PermissionDeniedError",
                "cfbrouter.ConflictError",
                "cfbrouter.NotFoundError",
                "cfbrouter.ValidationError",
            ),
        )
        try:
            await workflow.execute_activity(
                "cfbrouter.submit",
                args=[input.request_id, input.envelope_ref],
                start_to_close_timeout=timedelta(seconds=60),
                retry_policy=policy,
            )
            deadline = _parse_timestamp(input.process_before)
            while True:
                status: WorkflowJobStatus = await workflow.execute_activity(
                    "cfbrouter.reconcile",
                    input.request_id,
                    result_type=WorkflowJobStatus,
                    start_to_close_timeout=timedelta(seconds=60),
                    retry_policy=policy,
                )
                if status.terminal:
                    return status

                now = workflow.now()
                if deadline > now:
                    delay = min(
                        input.poll_interval_seconds,
                        max(1.0, (deadline - now).total_seconds()),
                    )
                else:
                    # Keep checking for the backend's durable expired result if its
                    # notification is delayed or the inbox subscriber is offline.
                    delay = min(input.poll_interval_seconds, 60)
                with contextlib.suppress(asyncio.TimeoutError):
                    await workflow.wait_condition(
                        lambda: self._result_notified,
                        timeout=timedelta(seconds=delay),
                    )
                self._result_notified = False
        except asyncio.CancelledError:
            try:
                await workflow.execute_activity(
                    "cfbrouter.cancel",
                    input.request_id,
                    start_to_close_timeout=timedelta(seconds=20),
                    retry_policy=RetryPolicy(maximum_attempts=1),
                    cancellation_type=workflow.ActivityCancellationType.WAIT_CANCELLATION_COMPLETED,
                )
            except Exception:  # best effort; backend deadline is still authoritative
                workflow.logger.warning(
                    "Could not complete the cfbrouter cancellation activity."
                )
            raise

    @workflow.signal
    async def result_ready(self, request_id: str) -> None:
        """Wake this Workflow after a result event is accepted by Temporal."""
        if self._input is not None and request_id == self._input.request_id:
            self._result_notified = True


class InferenceActivities:
    """Temporal Activities for durable submission and external result persistence."""

    def __init__(
        self,
        client: AsyncClient,
        load_job: JobLoader,
        save_result: ResultSink,
        *,
        result_timeout: float = 10.0,
    ) -> None:
        if result_timeout < 0:
            raise ValueError("result_timeout cannot be negative.")
        self._client = client
        self._load_job = load_job
        self._save_result = save_result
        self._result_timeout = result_timeout

    def temporal_activities(self) -> list[Callable[..., object]]:
        """Return bound Activity methods ready for ``temporalio.worker.Worker``."""
        return [self.submit, self.reconcile, self.cancel]

    @activity.defn(name="cfbrouter.submit")
    async def submit(self, request_id: str, envelope_ref: str) -> WorkflowJobStatus:
        job = await self._load_job(envelope_ref)
        expected_id = UUID(request_id)
        if job.request_id != expected_id:
            raise ApplicationError(
                "Stored job request_id does not match the Workflow ID.",
                type="cfbrouter.ValidationError",
                non_retryable=True,
            )
        try:
            status = await self._client.submit(job)
        except (
            AuthenticationError,
            PermissionDeniedError,
            ConflictError,
            NotFoundError,
            ValidationError,
        ) as exc:
            raise ApplicationError(
                "The cfbrouter job could not be submitted.",
                type=f"cfbrouter.{type(exc).__name__}",
                non_retryable=True,
            ) from exc
        return _safe_status(status.request_id, status.status)

    @activity.defn(name="cfbrouter.reconcile")
    async def reconcile(self, request_id: str) -> WorkflowJobStatus:
        parsed_id = UUID(request_id)
        try:
            status = await self._client.status(parsed_id)
        except (AuthenticationError, PermissionDeniedError, NotFoundError) as exc:
            raise ApplicationError(
                "The cfbrouter job status could not be read.",
                type=f"cfbrouter.{type(exc).__name__}",
                non_retryable=True,
            ) from exc
        if status.status in {"succeeded", "failed", "expired", "cancelled"}:
            # A timeout must retry the Activity, never acknowledge an unsaved result.
            result = await self._client.result(parsed_id, timeout=self._result_timeout)
            await self._save_result(parsed_id, result)
        return _safe_status(parsed_id, status.status)

    @activity.defn(name="cfbrouter.cancel")
    async def cancel(self, request_id: str) -> WorkflowJobStatus:
        status = await self._client.cancel(UUID(request_id))
        return _safe_status(status.request_id, status.status)


async def run_inbox_subscriber(
    client: AsyncClient,
    temporal_client: Client,
    *,
    application_id: str,
    inbox: str = "temporal",
    wait: int = 25,
) -> None:
    """Signal the matching Workflow before acknowledging an inbox result.

    A missing or already-closed Workflow is reconciled against the backend's durable
    terminal status and then acknowledged. Other Temporal failures leave the delivery
    unacknowledged for redelivery.
    """
    async for delivery in client.subscribe(inbox, wait=wait):
        child_id = workflow_id_for(application_id, delivery.request_id)
        handle = temporal_client.get_workflow_handle(child_id)
        try:
            await handle.signal(
                InferenceWorkflow.result_ready, str(delivery.request_id)
            )
        except RPCError as exc:
            if exc.status != RPCStatusCode.NOT_FOUND:
                raise
            status = await client.status(delivery.request_id)
            if status.status not in {"succeeded", "failed", "expired", "cancelled"}:
                raise
        await delivery.ack()
