"""Typed request and response models for the cfbrouter API."""

from __future__ import annotations

import json
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Literal, TypeAlias, cast
from uuid import UUID

from .errors import ProtocolError

Operation: TypeAlias = Literal["chat.completions", "embeddings"]
JobState: TypeAlias = Literal[
    "accepted",
    "queued",
    "leased",
    "running",
    "succeeded",
    "failed",
    "expired",
    "cancelled",
]
TerminalJobState: TypeAlias = Literal["succeeded", "failed", "expired", "cancelled"]
JSONScalar: TypeAlias = None | bool | int | float | str
JSONValue: TypeAlias = JSONScalar | list["JSONValue"] | dict[str, "JSONValue"]
JSONObject: TypeAlias = dict[str, JSONValue]

_OPERATIONS = frozenset(("chat.completions", "embeddings"))
_JOB_STATES = frozenset(
    (
        "accepted",
        "queued",
        "leased",
        "running",
        "succeeded",
        "failed",
        "expired",
        "cancelled",
    )
)
_TERMINAL_STATES = frozenset(("succeeded", "failed", "expired", "cancelled"))


def _object(value: object, context: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise ProtocolError(f"Expected {context} to be a JSON object.")
    return value


def _required(data: dict[str, object], key: str, context: str) -> object:
    if key not in data:
        raise ProtocolError(f"Missing {context}.{key} in server response.")
    return data[key]


def _string(value: object, context: str) -> str:
    if not isinstance(value, str):
        raise ProtocolError(f"Expected {context} to be a string.")
    return value


def _uuid4(value: object, context: str) -> UUID:
    try:
        parsed = value if isinstance(value, UUID) else UUID(_string(value, context))
    except (ValueError, AttributeError) as exc:
        raise ProtocolError(f"Expected {context} to be a UUIDv4.") from exc
    if parsed.version != 4:
        raise ProtocolError(f"Expected {context} to be a UUIDv4.")
    return parsed


def _datetime(value: object, context: str) -> datetime:
    raw = _string(value, context)
    try:
        parsed = datetime.fromisoformat(raw.replace("Z", "+00:00"))
    except ValueError as exc:
        raise ProtocolError(f"Expected {context} to be an RFC 3339 timestamp.") from exc
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ProtocolError(f"Expected {context} to include a timezone.")
    return parsed.astimezone(timezone.utc)


def _serialize_payload(payload: object) -> tuple[dict[str, JSONValue], bytes]:
    if not isinstance(payload, dict) or any(
        not isinstance(key, str) for key in payload
    ):
        raise ValueError("Job payload must be a JSON object with string keys.")
    try:
        encoded = json.dumps(
            payload,
            ensure_ascii=False,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        copied = cast(dict[str, JSONValue], json.loads(encoded))
    except (TypeError, ValueError) as exc:
        raise ValueError("Job payload must contain only finite JSON values.") from exc
    return copied, encoded


def _utc_string(value: datetime) -> str:
    return (
        value.astimezone(timezone.utc)
        .isoformat(timespec="microseconds")
        .replace("+00:00", "Z")
    )


@dataclass(frozen=True, slots=True)
class Job:
    """An immutable, replayable job envelope accepted by ``submit``."""

    request_id: UUID
    thread_id: UUID
    operation: Operation
    payload: JSONObject
    process_before: datetime
    reply_to: str
    _serialized: bytes = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        if self.request_id.version != 4:
            raise ValueError("request_id must be a UUIDv4.")
        if self.thread_id.version != 4:
            raise ValueError("thread_id must be a UUIDv4.")
        if self.operation not in _OPERATIONS:
            raise ValueError("operation must be 'chat.completions' or 'embeddings'.")
        if (
            self.process_before.tzinfo is None
            or self.process_before.utcoffset() is None
        ):
            raise ValueError("process_before must be timezone-aware.")
        deadline = self.process_before.astimezone(timezone.utc)
        if not isinstance(self.reply_to, str) or not self.reply_to.strip():
            raise ValueError("reply_to must be a non-empty inbox name.")

        payload, payload_bytes = _serialize_payload(self.payload)
        model = payload.get("model")
        if not isinstance(model, str) or not model.strip():
            raise ValueError("Job payload must include a non-empty model string.")
        if self.operation == "chat.completions":
            messages = payload.get("messages")
            if not isinstance(messages, list) or not messages:
                raise ValueError("Chat jobs must include a non-empty messages array.")
            if payload.get("stream", False) is not False:
                raise ValueError("Queued chat jobs do not support streaming.")
        else:
            if "input" not in payload:
                raise ValueError("Embedding jobs must include input.")
            if payload.get("stream", False) is not False:
                raise ValueError("Embedding jobs do not support streaming.")

        object.__setattr__(self, "process_before", deadline)
        object.__setattr__(self, "payload", payload)
        envelope: dict[str, JSONValue] = {
            "request_id": str(self.request_id),
            "thread_id": str(self.thread_id),
            "operation": self.operation,
            "process_before": _utc_string(deadline),
            "reply_to": self.reply_to,
            "payload": cast(JSONValue, json.loads(payload_bytes)),
        }
        object.__setattr__(
            self,
            "_serialized",
            json.dumps(
                envelope,
                ensure_ascii=False,
                separators=(",", ":"),
                allow_nan=False,
            ).encode("utf-8"),
        )

    def to_json_bytes(self) -> bytes:
        """Return the cached envelope bytes used for every network retry."""
        return self._serialized

    def to_dict(self) -> dict[str, JSONValue]:
        """Return a fresh JSON-compatible copy of the serialized envelope."""
        return cast(dict[str, JSONValue], json.loads(self._serialized))


@dataclass(frozen=True, slots=True)
class Model:
    """A model and its current operation availability."""

    id: str
    operations: tuple[Operation, ...]
    available: bool
    created: int
    owned_by: str

    @classmethod
    def from_dict(cls, value: object) -> Model:
        data = _object(value, "model")
        identifier = _string(_required(data, "id", "model"), "model.id")
        raw_operations = _required(data, "operations", "model")
        if not isinstance(raw_operations, list) or any(
            not isinstance(item, str) or item not in _OPERATIONS
            for item in raw_operations
        ):
            raise ProtocolError(
                "Expected model.operations to contain valid operations."
            )
        available = _required(data, "available", "model")
        created = _required(data, "created", "model")
        owner = _string(_required(data, "owned_by", "model"), "model.owned_by")
        if not isinstance(available, bool):
            raise ProtocolError("Expected model.available to be a boolean.")
        if not isinstance(created, int) or isinstance(created, bool):
            raise ProtocolError("Expected model.created to be an integer.")
        return cls(
            id=identifier,
            operations=cast(tuple[Operation, ...], tuple(raw_operations)),
            available=available,
            created=created,
            owned_by=owner,
        )


@dataclass(frozen=True, slots=True)
class JobStatus:
    """Current state of a queued request."""

    request_id: UUID
    status: JobState
    accepted_at: datetime
    process_before: datetime
    attempts: int
    reason: str | None = None

    @classmethod
    def from_dict(cls, value: object) -> JobStatus:
        data = _object(value, "job status")
        raw_status = _string(_required(data, "status", "job status"), "status")
        if raw_status not in _JOB_STATES:
            raise ProtocolError(f"Unknown job status {raw_status!r}.")
        attempts = _required(data, "attempts", "job status")
        if not isinstance(attempts, int) or isinstance(attempts, bool) or attempts < 0:
            raise ProtocolError(
                "Expected job status attempts to be a non-negative integer."
            )
        reason = data.get("reason")
        if reason is not None and not isinstance(reason, str):
            raise ProtocolError(
                "Expected job status reason to be a string when present."
            )
        return cls(
            request_id=_uuid4(
                _required(data, "request_id", "job status"), "request_id"
            ),
            status=cast(JobState, raw_status),
            accepted_at=_datetime(
                _required(data, "accepted_at", "job status"), "accepted_at"
            ),
            process_before=_datetime(
                _required(data, "process_before", "job status"), "process_before"
            ),
            attempts=attempts,
            reason=reason,
        )


@dataclass(frozen=True, slots=True)
class ErrorDetail:
    """Error details included in a completed job result."""

    message: str
    type: str
    code: str
    param: str | None = None

    @classmethod
    def from_dict(cls, value: object) -> ErrorDetail:
        data = _object(value, "result error")
        message = _string(_required(data, "message", "result error"), "error.message")
        error_type = _string(_required(data, "type", "result error"), "error.type")
        code = _string(_required(data, "code", "result error"), "error.code")
        param = data.get("param")
        if param is not None and not isinstance(param, str):
            raise ProtocolError("Expected error.param to be a string or null.")
        return cls(message=message, type=error_type, code=code, param=param)


@dataclass(frozen=True, slots=True)
class Result:
    """A terminal job result. Errors in this model are job outcomes, not HTTP errors."""

    request_id: UUID
    thread_id: UUID
    operation: Operation
    status: TerminalJobState
    finished_at: datetime
    expires_at: datetime
    response: JSONObject | None = None
    error: ErrorDetail | None = None

    @classmethod
    def from_dict(cls, value: object) -> Result:
        data = _object(value, "result")
        raw_operation = _string(
            _required(data, "operation", "result"), "result.operation"
        )
        if raw_operation not in _OPERATIONS:
            raise ProtocolError(f"Unknown result operation {raw_operation!r}.")
        raw_status = _string(_required(data, "status", "result"), "result.status")
        if raw_status not in _TERMINAL_STATES:
            raise ProtocolError(f"Unknown terminal result status {raw_status!r}.")
        response = data.get("response")
        error_data = data.get("error")
        if raw_status == "succeeded":
            if not isinstance(response, dict) or error_data is not None:
                raise ProtocolError(
                    "Successful results must include response and no error."
                )
            response_copy, _ = _serialize_payload(response)
            error = None
        else:
            if response is not None or not isinstance(error_data, dict):
                raise ProtocolError(
                    "Failed results must include error and no response."
                )
            response_copy = None
            error = ErrorDetail.from_dict(error_data)
        return cls(
            request_id=_uuid4(_required(data, "request_id", "result"), "request_id"),
            thread_id=_uuid4(_required(data, "thread_id", "result"), "thread_id"),
            operation=cast(Operation, raw_operation),
            status=cast(TerminalJobState, raw_status),
            finished_at=_datetime(
                _required(data, "finished_at", "result"), "finished_at"
            ),
            expires_at=_datetime(_required(data, "expires_at", "result"), "expires_at"),
            response=response_copy,
            error=error,
        )


class Delivery:
    """A reserved inbox event. Call ``ack`` after handling its result."""

    __slots__ = ("delivery_id", "ack_before", "result", "_ack")

    def __init__(
        self,
        delivery_id: str,
        ack_before: datetime,
        result: Result,
        ack: Callable[[], Awaitable[None]],
    ) -> None:
        if not delivery_id:
            raise ProtocolError("Expected delivery_id to be a non-empty string.")
        self.delivery_id = delivery_id
        self.ack_before = ack_before
        self.result = result
        self._ack = ack

    @property
    def request_id(self) -> UUID:
        """The request ID of the result in this delivery."""
        return self.result.request_id

    async def ack(self) -> None:
        """Confirm this delivery. Repeated successful acknowledgements are safe."""
        await self._ack()
