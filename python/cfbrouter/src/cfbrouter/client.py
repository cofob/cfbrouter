"""Async HTTP client for the cfbrouter queue and inbox API."""

from __future__ import annotations

import asyncio
import json
import time
from collections.abc import AsyncIterator, Mapping
from datetime import datetime
from typing import TYPE_CHECKING, Any
from urllib.parse import quote, urlsplit
from uuid import UUID

from .errors import (
    ConfigurationError,
    ProtocolError,
    TransportError,
    api_error_from_response,
)
from .models import Delivery, Job, JobStatus, Model, Result

# Workflow discovery imports cfbrouter, but only Activities perform I/O.
if TYPE_CHECKING:
    import httpx


class AsyncClient:
    """An async client for queue operations.

    ``base_url`` is the installation origin without the ``/v1`` suffix. If omitted,
    the client reads ``CFBROUTER_URL`` and ``CFBROUTER_API_KEY`` from the environment.
    The application token is only sent over HTTPS; loopback HTTP is allowed for local
    development and tests.
    """

    def __init__(
        self,
        *,
        base_url: str | None = None,
        api_key: str | None = None,
        timeout: float = 30.0,
        max_retries: int = 2,
        retry_backoff: float = 0.1,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        import os

        import httpx

        resolved_url = (
            base_url if base_url is not None else os.environ.get("CFBROUTER_URL")
        )
        resolved_key = (
            api_key if api_key is not None else os.environ.get("CFBROUTER_API_KEY")
        )
        if not isinstance(resolved_url, str) or not resolved_url.strip():
            raise ConfigurationError(
                "Set base_url or the CFBROUTER_URL environment variable."
            )
        if not isinstance(resolved_key, str) or not resolved_key.strip():
            raise ConfigurationError(
                "Set api_key or the CFBROUTER_API_KEY environment variable."
            )
        if timeout <= 0:
            raise ConfigurationError("timeout must be greater than zero.")
        if max_retries < 0:
            raise ConfigurationError("max_retries cannot be negative.")
        if retry_backoff < 0:
            raise ConfigurationError("retry_backoff cannot be negative.")

        normalized_url = resolved_url.strip().rstrip("/")
        parsed = urlsplit(normalized_url)
        if parsed.scheme not in {"https", "http"} or not parsed.hostname:
            raise ConfigurationError("base_url must be an absolute HTTP or HTTPS URL.")
        if parsed.username is not None or parsed.password is not None:
            raise ConfigurationError("base_url cannot contain user information.")
        if parsed.query or parsed.fragment:
            raise ConfigurationError("base_url cannot contain a query or fragment.")
        if parsed.path.rstrip("/").endswith("/v1"):
            raise ConfigurationError("base_url must not include the /v1 suffix.")
        if parsed.scheme != "https" and parsed.hostname not in {
            "localhost",
            "127.0.0.1",
            "::1",
        }:
            raise ConfigurationError(
                "The application token may only be sent over HTTPS."
            )

        self.base_url = normalized_url
        self._api_key = resolved_key
        self._max_retries = max_retries
        self._retry_backoff = retry_backoff
        self._closed = False
        self._http = httpx.AsyncClient(
            timeout=httpx.Timeout(timeout, connect=min(timeout, 10.0)),
            transport=transport,
            follow_redirects=False,
        )

    async def __aenter__(self) -> AsyncClient:
        self._ensure_open()
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.aclose()

    async def aclose(self) -> None:
        """Close this client's HTTP connection pool."""
        if not self._closed:
            self._closed = True
            await self._http.aclose()

    def _ensure_open(self) -> None:
        if self._closed:
            raise ConfigurationError("This AsyncClient is already closed.")

    async def _request(
        self,
        method: str,
        path: str,
        *,
        expected_statuses: tuple[int, ...],
        params: Mapping[str, str | int] | None = None,
        content: bytes | None = None,
        json_body: object | None = None,
        retryable: bool = False,
    ) -> tuple[int, Any]:
        import httpx

        self._ensure_open()
        url = f"{self.base_url}/v1{path}"
        headers = {"Authorization": f"Bearer {self._api_key}"}
        if content is not None or json_body is not None:
            headers["Content-Type"] = "application/json"
        attempts = self._max_retries + 1 if retryable else 1
        for attempt in range(attempts):
            try:
                response = await self._http.request(
                    method,
                    url,
                    params=params,
                    headers=headers,
                    content=content,
                    json=json_body,
                )
            except httpx.RequestError as exc:
                if attempt + 1 < attempts:
                    delay = min(self._retry_backoff * (2**attempt), 2.0)
                    if delay:
                        await asyncio.sleep(delay)
                    continue
                raise TransportError(
                    f"The cfbrouter request failed ({type(exc).__name__})."
                ) from exc

            if response.status_code not in expected_statuses:
                try:
                    error_data: Any = response.json()
                except (json.JSONDecodeError, UnicodeDecodeError):
                    error_data = None
                raise api_error_from_response(response.status_code, error_data)
            if response.status_code == 204:
                return response.status_code, None
            try:
                data = response.json()
            except (json.JSONDecodeError, UnicodeDecodeError) as exc:
                raise ProtocolError(
                    "The server returned a non-JSON API response."
                ) from exc
            return response.status_code, data
        raise AssertionError("request retry loop exited without a result")

    async def models(self) -> list[Model]:
        """List models available to this application."""
        _, value = await self._request(
            "GET", "/models", expected_statuses=(200,), retryable=True
        )
        if not isinstance(value, dict):
            raise ProtocolError("Expected the models response to be a JSON object.")
        raw_models = value.get("data")
        if value.get("object") != "list" or not isinstance(raw_models, list):
            raise ProtocolError(
                "Expected the models response to include object=list and data."
            )
        return [Model.from_dict(item) for item in raw_models]

    async def submit(self, job: Job) -> JobStatus:
        """Submit a job, retrying transient failures with the same exact body bytes."""
        _, value = await self._request(
            "POST",
            "/jobs",
            expected_statuses=(200, 202),
            content=job.to_json_bytes(),
            retryable=True,
        )
        status = JobStatus.from_dict(value)
        if status.request_id != job.request_id:
            raise ProtocolError(
                "The submitted job response has a different request_id."
            )
        return status

    async def status(self, request_id: UUID) -> JobStatus:
        """Read the current state of a queued request."""
        _, value = await self._request(
            "GET",
            f"/jobs/{request_id}",
            expected_statuses=(200,),
            retryable=True,
        )
        status = JobStatus.from_dict(value)
        if status.request_id != request_id:
            raise ProtocolError("The status response has a different request_id.")
        return status

    async def result(self, request_id: UUID, timeout: float | None = None) -> Result:
        """Wait for a terminal result without cancelling the job when timing out."""
        if timeout is not None and timeout < 0:
            raise ValueError("timeout cannot be negative.")
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            if deadline is None:
                wait = 25
            else:
                remaining = deadline - time.monotonic()
                wait = max(0, min(25, int(remaining)))
            status_code, value = await self._request(
                "GET",
                f"/jobs/{request_id}/result",
                expected_statuses=(200, 202),
                params={"wait": wait},
                retryable=True,
            )
            if status_code == 200:
                result = Result.from_dict(value)
                if result.request_id != request_id:
                    raise ProtocolError(
                        "The result response has a different request_id."
                    )
                return result
            pending_status = JobStatus.from_dict(value)
            if pending_status.request_id != request_id:
                raise ProtocolError(
                    "The pending result response has a different request_id."
                )
            if deadline is not None and time.monotonic() >= deadline:
                raise TimeoutError(f"Timed out waiting for cfbrouter job {request_id}.")
            delay = (
                1.0
                if deadline is None
                else min(1.0, max(0.0, deadline - time.monotonic()))
            )
            if delay:
                await asyncio.sleep(delay)

    async def cancel(self, request_id: UUID) -> JobStatus:
        """Request cancellation and return the actual job state."""
        _, value = await self._request(
            "POST",
            f"/jobs/{request_id}/cancel",
            expected_statuses=(200,),
            retryable=True,
        )
        status = JobStatus.from_dict(value)
        if status.request_id != request_id:
            raise ProtocolError("The cancellation response has a different request_id.")
        return status

    async def receive(self, inbox: str, wait: int = 25) -> Delivery | None:
        """Reserve one result from an inbox, returning ``None`` after an empty wait."""
        if not isinstance(inbox, str) or not inbox.strip():
            raise ValueError("inbox must be a non-empty name.")
        if not isinstance(wait, int) or isinstance(wait, bool) or not 0 <= wait <= 25:
            raise ValueError("wait must be an integer from 0 through 25.")
        safe_inbox = quote(inbox, safe="")
        status_code, value = await self._request(
            "POST",
            f"/inboxes/{safe_inbox}/receive",
            expected_statuses=(200, 204),
            params={"wait": wait},
            retryable=False,
        )
        if status_code == 204:
            return None
        if not isinstance(value, dict):
            raise ProtocolError("Expected the inbox delivery response to be an object.")
        delivery_id = value.get("delivery_id")
        if not isinstance(delivery_id, str):
            raise ProtocolError("Expected delivery_id to be a string.")
        result = Result.from_dict(value.get("result"))
        ack_before = _parse_datetime(value.get("ack_before"), "ack_before")

        async def ack_delivery() -> None:
            await self._ack(safe_inbox, delivery_id)

        return Delivery(delivery_id, ack_before, result, ack_delivery)

    async def _ack(self, safe_inbox: str, delivery_id: str) -> None:
        await self._request(
            "POST",
            f"/inboxes/{safe_inbox}/ack",
            expected_statuses=(204,),
            json_body={"delivery_id": delivery_id},
            retryable=True,
        )

    async def subscribe(self, inbox: str, wait: int = 25) -> AsyncIterator[Delivery]:
        """Yield inbox deliveries using HTTP long polling until cancelled or closed."""
        if wait < 0 or wait > 25:
            raise ValueError("wait must be between 0 and 25 seconds.")
        while True:
            delivery = await self.receive(inbox, wait=wait)
            if delivery is None:
                if wait == 0:
                    await asyncio.sleep(0.1)
                continue
            yield delivery


def _parse_datetime(value: object, field_name: str) -> datetime:
    from .models import _datetime

    try:
        return _datetime(value, field_name)
    except ProtocolError:
        raise
