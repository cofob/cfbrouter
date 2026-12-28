"""OpenAI SDK transport that sends supported requests through the queue."""

from __future__ import annotations

import inspect
import json
from collections.abc import Awaitable, Callable
from datetime import datetime, timedelta, timezone
from typing import Any
from uuid import UUID, uuid4

try:
    import httpx
    from openai import AsyncOpenAI
except ImportError as exc:  # pragma: no cover - exercised in no-extra install checks
    raise ImportError(
        "OpenAI integration requires the optional extra: uv add 'cfbrouter[openai]'"
    ) from exc

from ..client import AsyncClient
from ..errors import APIError, TransportError
from ..models import Job, JSONValue, Operation

SubmittedCallback = Callable[[UUID], Awaitable[None] | None]


class QueuedOpenAITransport(httpx.AsyncBaseTransport):
    """Translate Chat Completions and Embeddings into submit-and-wait jobs."""

    def __init__(
        self,
        client: AsyncClient,
        *,
        thread_id: UUID | None = None,
        reply_to: str = "openai",
        deadline_after: timedelta = timedelta(days=7),
        result_timeout: float | None = None,
        on_submitted: SubmittedCallback | None = None,
    ) -> None:
        if deadline_after.total_seconds() <= 0:
            raise ValueError("deadline_after must be greater than zero.")
        if result_timeout is not None and result_timeout < 0:
            raise ValueError("result_timeout cannot be negative.")
        self._client = client
        self._thread_id = thread_id or uuid4()
        self._reply_to = reply_to
        self._deadline_after = deadline_after
        self._result_timeout = result_timeout
        self._on_submitted = on_submitted

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path.rstrip("/")
        if request.method != "POST" or path not in {
            "/v1/chat/completions",
            "/chat/completions",
            "/v1/embeddings",
            "/embeddings",
        }:
            return self._error_response(
                request,
                404,
                "unsupported_queued_endpoint",
                "The queued OpenAI adapter supports chat completions and embeddings.",
            )
        try:
            body = json.loads(await request.aread())
        except (json.JSONDecodeError, UnicodeDecodeError):
            return self._error_response(
                request, 400, "invalid_json", "The request body must be valid JSON."
            )
        if not isinstance(body, dict):
            return self._error_response(
                request, 400, "invalid_request", "The request body must be an object."
            )
        if path.endswith("/chat/completions"):
            operation: Operation = "chat.completions"
        else:
            operation = "embeddings"
        if body.get("stream", False) is not False:
            return self._error_response(
                request,
                422,
                "queued_stream_unsupported",
                "Queued inference returns a full response and does not support "
                "streaming.",
            )
        if operation == "chat.completions":
            messages = body.get("messages")
            if not isinstance(messages, list) or not messages:
                return self._error_response(
                    request,
                    400,
                    "invalid_request",
                    "messages must be a non-empty array.",
                )
        elif "input" not in body:
            return self._error_response(
                request, 400, "invalid_request", "input is required for embeddings."
            )

        try:
            payload = body
            job = Job(
                request_id=uuid4(),
                thread_id=self._thread_id,
                operation=operation,
                payload=payload,
                process_before=datetime.now(timezone.utc) + self._deadline_after,
                reply_to=self._reply_to,
            )
            await self._client.submit(job)
            if self._on_submitted is not None:
                outcome = self._on_submitted(job.request_id)
                if inspect.isawaitable(outcome):
                    await outcome
            result = await self._client.result(
                job.request_id, timeout=self._result_timeout
            )
        except APIError as exc:
            return self._error_response(
                request,
                exc.status_code,
                exc.code,
                exc.message,
                error_type=exc.error_type,
                param=exc.param,
            )
        except TransportError:
            return self._error_response(
                request,
                502,
                "cfbrouter_transport_error",
                "The cfbrouter service could not be reached.",
                error_type="server_error",
            )
        except TimeoutError:
            return self._error_response(
                request,
                504,
                "cfbrouter_result_timeout",
                "Timed out waiting for the queued inference result.",
                error_type="server_error",
            )

        if result.status == "succeeded":
            return httpx.Response(200, json=result.response, request=request)
        detail = result.error
        if detail is None:
            return self._error_response(
                request,
                502,
                "invalid_terminal_result",
                "The queued job ended without an error detail.",
                error_type="server_error",
            )
        return self._error_response(
            request,
            502,
            detail.code,
            detail.message,
            error_type=detail.type,
            param=detail.param,
        )

    @staticmethod
    def _error_response(
        request: httpx.Request,
        status_code: int,
        code: str,
        message: str,
        *,
        error_type: str = "invalid_request_error",
        param: str | None = None,
    ) -> httpx.Response:
        body: dict[str, JSONValue] = {
            "error": {
                "message": message,
                "type": error_type,
                "code": code,
                "param": param,
            }
        }
        return httpx.Response(status_code, json=body, request=request)


def create_async_openai(
    client: AsyncClient,
    *,
    api_key: str = "cfbrouter-queued",
    thread_id: UUID | None = None,
    reply_to: str = "openai",
    deadline_after: timedelta = timedelta(days=7),
    result_timeout: float | None = None,
    on_submitted: SubmittedCallback | None = None,
    **openai_options: Any,
) -> AsyncOpenAI:
    """Create an ``AsyncOpenAI`` client whose chat and embedding calls use the queue.

    The configured ``AsyncClient`` sends the actual cfbrouter token. ``api_key`` is
    only used to satisfy the OpenAI SDK constructor and is discarded by this transport.
    Streaming requests and unsupported API paths fail locally.
    """
    if "http_client" in openai_options or "max_retries" in openai_options:
        raise ValueError("http_client and max_retries are managed by this adapter.")
    transport = QueuedOpenAITransport(
        client,
        thread_id=thread_id,
        reply_to=reply_to,
        deadline_after=deadline_after,
        result_timeout=result_timeout,
        on_submitted=on_submitted,
    )
    http_client = httpx.AsyncClient(transport=transport, timeout=None)
    return AsyncOpenAI(
        api_key=api_key,
        base_url=f"{client.base_url}/v1",
        max_retries=0,
        http_client=http_client,
        **openai_options,
    )
