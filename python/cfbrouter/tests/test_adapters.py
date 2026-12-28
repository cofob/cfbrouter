from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone
from uuid import UUID, uuid4

import httpx
import pytest
from openai import AsyncOpenAI

from cfbrouter import AsyncClient, Delivery, Job, Result
from cfbrouter.adapters.openai import create_async_openai
from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI
from cfbrouter.adapters.temporal import (
    InferenceActivities,
    InferenceWorkflow,
    InferenceWorkflowInput,
    WorkflowJobStatus,
    run_inbox_subscriber,
    workflow_id_for,
)


def job_body(request_id: UUID) -> dict[str, object]:
    return {
        "request_id": str(request_id),
        "status": "queued",
        "accepted_at": "2026-12-28T12:00:00Z",
        "process_before": "2026-12-29T12:00:00Z",
        "attempts": 0,
    }


def terminal_result(request_id: UUID, thread_id: UUID) -> dict[str, object]:
    return {
        "request_id": str(request_id),
        "thread_id": str(thread_id),
        "operation": "chat.completions",
        "status": "succeeded",
        "finished_at": "2026-12-28T12:01:00Z",
        "expires_at": "2027-01-04T12:01:00Z",
        "response": {
            "id": "chatcmpl-queued",
            "object": "chat.completion",
            "created": 1798468800,
            "model": "local-chat",
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": "Hello"},
                    "finish_reason": "stop",
                }
            ],
        },
    }


@pytest.mark.asyncio
async def test_openai_adapter_submits_and_returns_openai_sdk_response() -> None:
    thread_id = uuid4()
    submitted: list[UUID] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/v1/jobs":
            envelope = json.loads(await request.aread())
            request_id = UUID(envelope["request_id"])
            assert envelope["thread_id"] == str(thread_id)
            assert envelope["operation"] == "chat.completions"
            assert envelope["payload"]["model"] == "local-chat"
            return httpx.Response(202, json=job_body(request_id))
        if request.url.path.endswith("/result"):
            request_id = UUID(request.url.path.split("/")[3])
            return httpx.Response(200, json=terminal_result(request_id, thread_id))
        raise AssertionError(f"unexpected SDK HTTP path {request.url.path}")

    async with (
        AsyncClient(
            base_url="http://127.0.0.1:8123",
            api_key="test",
            transport=httpx.MockTransport(handler),
        ) as client,
        create_async_openai(
            client,
            thread_id=thread_id,
            on_submitted=submitted.append,
        ) as openai_client,
    ):
        assert isinstance(openai_client, AsyncOpenAI)
        response = await openai_client.chat.completions.create(
            model="local-chat",
            messages=[{"role": "user", "content": "Hello"}],
        )
    assert response.choices[0].message.content == "Hello"
    assert len(submitted) == 1


@pytest.mark.asyncio
async def test_openai_adapter_rejects_streaming_before_submit() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        raise AssertionError("streaming request must not reach the cfbrouter API")

    async with (
        AsyncClient(
            base_url="http://127.0.0.1:8123",
            api_key="test",
            transport=httpx.MockTransport(handler),
        ) as client,
        create_async_openai(client) as openai_client,
    ):
        with pytest.raises(Exception, match="does not support streaming"):
            await openai_client.chat.completions.create(
                model="local-chat",
                messages=[{"role": "user", "content": "Hello"}],
                stream=True,
            )


@pytest.mark.asyncio
async def test_pydantic_ai_adapter_builds_openai_model_and_closes() -> None:
    async with (
        AsyncClient(base_url="http://127.0.0.1:8123", api_key="test") as client,
        QueuedPydanticAI("local-chat", client) as adapter,
    ):
        assert adapter.model.model_name == "local-chat"


def test_temporal_input_and_deterministic_child_id() -> None:
    request_id = uuid4()
    thread_id = uuid4()
    input = InferenceWorkflowInput(
        application_id="doc-app",
        request_id=str(request_id),
        thread_id=str(thread_id),
        process_before="2026-12-29T12:00:00Z",
        envelope_ref="app://jobs/document-42/step-2",
    )
    assert workflow_id_for(input.application_id, input.request_id) == (
        f"cfbrouter/doc-app/{request_id}"
    )
    assert InferenceWorkflow.__temporal_workflow_definition is not None
    assert not WorkflowJobStatus(str(request_id), "running").terminal


@pytest.mark.asyncio
async def test_temporal_activities_save_result_outside_workflow_history() -> None:
    request_id = uuid4()
    thread_id = uuid4()
    job = Job(
        request_id=request_id,
        thread_id=thread_id,
        operation="chat.completions",
        process_before=datetime.now(timezone.utc) + timedelta(hours=1),
        reply_to="temporal",
        payload={
            "model": "local-chat",
            "messages": [{"role": "user", "content": "Hi"}],
        },
    )
    saved_results: list[Result] = []
    saved_ids: list[UUID] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/v1/jobs":
            body = json.loads(await request.aread())
            return httpx.Response(202, json=job_body(UUID(body["request_id"])))
        if request.url.path.startswith("/v1/jobs/") and not request.url.path.endswith(
            "/result"
        ):
            return httpx.Response(
                200, json=job_body(request_id) | {"status": "succeeded"}
            )
        if request.url.path.endswith("/result"):
            return httpx.Response(200, json=terminal_result(request_id, thread_id))
        raise AssertionError(f"unexpected API path {request.url.path}")

    async def load_job(envelope_ref: str) -> Job:
        assert envelope_ref == "app://jobs/document/step-1"
        return job

    async def save_result(result_id: UUID, result: Result) -> None:
        saved_ids.append(result_id)
        saved_results.append(result)

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=httpx.MockTransport(handler),
    ) as client:
        activities = InferenceActivities(client, load_job, save_result)
        submitted = await activities.submit(
            str(request_id), "app://jobs/document/step-1"
        )
        assert submitted.status == "queued"
        final = await activities.reconcile(str(request_id))
    assert final.terminal
    assert saved_ids == [request_id]
    assert saved_results[0].response is not None
    assert saved_results[0].response["choices"]
    assert len(activities.temporal_activities()) == 3


@pytest.mark.asyncio
async def test_temporal_inbox_subscriber_signals_before_ack() -> None:
    request_id = uuid4()
    thread_id = uuid4()
    result = Result.from_dict(terminal_result(request_id, thread_id))
    events: list[str] = []

    async def ack() -> None:
        events.append("ack")

    delivery = Delivery(
        "delivery-1",
        datetime.now(timezone.utc) + timedelta(seconds=60),
        result,
        ack,
    )

    class InboxClient:
        async def subscribe(self, inbox: str, wait: int):
            assert inbox == "temporal"
            assert wait == 25
            yield delivery

        async def status(self, read_id: UUID):
            raise AssertionError(f"unexpected status lookup for {read_id}")

    class Handle:
        async def signal(self, definition: object, signal_request_id: str) -> None:
            assert definition == InferenceWorkflow.result_ready
            assert signal_request_id == str(request_id)
            events.append("signal")

    class TemporalClient:
        def get_workflow_handle(self, workflow_id: str) -> Handle:
            assert workflow_id == f"cfbrouter/doc-app/{request_id}"
            return Handle()

    await run_inbox_subscriber(
        InboxClient(),  # type: ignore[arg-type]
        TemporalClient(),  # type: ignore[arg-type]
        application_id="doc-app",
    )
    assert events == ["signal", "ack"]
