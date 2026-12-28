from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone
from uuid import uuid4

import httpx
import pytest

from cfbrouter import (
    AsyncClient,
    AuthenticationError,
    ConfigurationError,
    Job,
    Result,
    TransportError,
)


def make_job() -> Job:
    return Job(
        request_id=uuid4(),
        thread_id=uuid4(),
        operation="chat.completions",
        process_before=datetime.now(timezone.utc) + timedelta(hours=1),
        reply_to="summaries",
        payload={
            "model": "local-chat",
            "messages": [{"role": "user", "content": "Hi"}],
        },
    )


def status_body(request_id: str, state: str = "queued") -> dict[str, object]:
    return {
        "request_id": request_id,
        "status": state,
        "accepted_at": "2026-12-28T12:00:00Z",
        "process_before": "2026-12-29T12:00:00Z",
        "attempts": 0,
    }


def result_body(request_id: str) -> dict[str, object]:
    return {
        "request_id": request_id,
        "thread_id": str(uuid4()),
        "operation": "chat.completions",
        "status": "succeeded",
        "finished_at": "2026-12-28T12:01:00Z",
        "expires_at": "2027-01-04T12:01:00Z",
        "response": {"id": "chatcmpl-1", "choices": []},
    }


def test_job_caches_exact_json_bytes_and_rejects_streaming() -> None:
    payload = {"model": "local-chat", "messages": [{"role": "user", "content": "Hi"}]}
    job = Job(
        request_id=uuid4(),
        thread_id=uuid4(),
        operation="chat.completions",
        process_before=datetime.now(timezone.utc) + timedelta(hours=1),
        reply_to="summaries",
        payload=payload,
    )
    original = job.to_json_bytes()
    payload["model"] = "mutated"
    assert job.to_json_bytes() == original
    assert json.loads(original)["payload"]["model"] == "local-chat"

    with pytest.raises(ValueError, match="do not support streaming"):
        Job(
            request_id=uuid4(),
            thread_id=uuid4(),
            operation="chat.completions",
            process_before=datetime.now(timezone.utc) + timedelta(hours=1),
            reply_to="summaries",
            payload={
                "model": "local-chat",
                "messages": [{"role": "user", "content": "Hi"}],
                "stream": True,
            },
        )


@pytest.mark.asyncio
async def test_configuration_requires_secure_remote_url_and_explicit_credentials() -> (
    None
):
    with pytest.raises(ConfigurationError, match="CFBROUTER_URL"):
        AsyncClient(api_key="secret")
    with pytest.raises(ConfigurationError, match="HTTPS"):
        AsyncClient(base_url="http://router.example", api_key="secret")
    async with AsyncClient(base_url="http://127.0.0.1:8123", api_key="test"):
        pass


@pytest.mark.asyncio
async def test_submit_retries_same_exact_body_after_transport_failure() -> None:
    job = make_job()
    sent_bodies: list[bytes] = []
    attempts = 0

    async def handler(request: httpx.Request) -> httpx.Response:
        nonlocal attempts
        attempts += 1
        sent_bodies.append(await request.aread())
        if attempts == 1:
            raise httpx.ConnectError("connection dropped", request=request)
        return httpx.Response(202, json=status_body(str(job.request_id)))

    transport = httpx.MockTransport(handler)
    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=transport,
        retry_backoff=0,
    ) as client:
        status = await client.submit(job)
    assert status.request_id == job.request_id
    assert attempts == 2
    assert sent_bodies == [job.to_json_bytes(), job.to_json_bytes()]


@pytest.mark.asyncio
async def test_submit_reports_transport_error_after_retry_budget() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("offline", request=request)

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=httpx.MockTransport(handler),
        max_retries=0,
    ) as client:
        with pytest.raises(TransportError):
            await client.submit(make_job())


@pytest.mark.asyncio
async def test_result_uses_http_status_to_distinguish_202_from_terminal_result() -> (
    None
):
    request_id = uuid4()
    calls = 0

    async def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        if calls == 1:
            assert request.url.params["wait"] == "1"
            return httpx.Response(202, json=status_body(str(request_id)))
        return httpx.Response(200, json=result_body(str(request_id)))

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=httpx.MockTransport(handler),
        max_retries=0,
    ) as client:
        result = await client.result(request_id, timeout=1.5)
    assert result.request_id == request_id
    assert result.status == "succeeded"
    assert calls == 2


@pytest.mark.asyncio
async def test_result_timeout_does_not_cancel_pending_job() -> None:
    request_id = uuid4()
    calls = 0

    async def handler(request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        assert request.url.params["wait"] == "0"
        return httpx.Response(202, json=status_body(str(request_id)))

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=httpx.MockTransport(handler),
        max_retries=0,
    ) as client:
        with pytest.raises(TimeoutError):
            await client.result(request_id, timeout=0)
    assert calls == 1


@pytest.mark.asyncio
async def test_inbox_receive_and_ack_use_encoded_inbox_and_ack_id() -> None:
    request_id = uuid4()
    delivery_requests: list[httpx.Request] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        delivery_requests.append(request)
        if request.url.path.endswith("/receive"):
            return httpx.Response(
                200,
                json={
                    "delivery_id": "delivery-1",
                    "ack_before": "2026-12-28T12:05:00Z",
                    "result": result_body(str(request_id)),
                },
            )
        return httpx.Response(204)

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="test",
        transport=httpx.MockTransport(handler),
    ) as client:
        delivery = await client.receive("summaries", wait=0)
        assert delivery is not None
        assert delivery.request_id == request_id
        await delivery.ack()
    assert delivery_requests[0].url.path == "/v1/inboxes/summaries/receive"
    assert json.loads(await delivery_requests[1].aread()) == {
        "delivery_id": "delivery-1"
    }


@pytest.mark.asyncio
async def test_api_error_is_mapped_without_exposing_request_secret() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            401,
            json={
                "error": {
                    "message": "bad token",
                    "type": "authentication_error",
                    "code": "invalid_token",
                    "param": None,
                }
            },
        )

    async with AsyncClient(
        base_url="http://127.0.0.1:8123",
        api_key="never-print-this",
        transport=httpx.MockTransport(handler),
    ) as client:
        with pytest.raises(AuthenticationError) as raised:
            await client.models()
    assert raised.value.code == "invalid_token"
    assert "never-print-this" not in str(raised.value)


def test_result_model_parses_terminal_error_without_http_exception() -> None:
    request_id = uuid4()
    body = {
        "request_id": str(request_id),
        "thread_id": str(uuid4()),
        "operation": "embeddings",
        "status": "expired",
        "finished_at": "2026-12-28T12:01:00Z",
        "expires_at": "2027-01-04T12:01:00Z",
        "error": {
            "message": "deadline elapsed",
            "type": "request_error",
            "code": "expired",
            "param": None,
        },
    }
    result = Result.from_dict(body)
    assert result.status == "expired"
    assert result.error is not None
    assert result.error.code == "expired"
