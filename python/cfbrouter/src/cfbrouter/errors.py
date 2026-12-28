"""Typed errors raised by the cfbrouter SDK."""

from __future__ import annotations

from typing import Any


class CFBRouterError(Exception):
    """Base class for SDK and API errors."""


class ConfigurationError(CFBRouterError, ValueError):
    """The SDK is missing or has invalid local configuration."""


class TransportError(CFBRouterError):
    """The HTTP request could not be completed."""


class ProtocolError(CFBRouterError):
    """The server returned a response that does not match the API contract."""


class APIError(CFBRouterError):
    """An HTTP error returned by cfbrouter."""

    def __init__(
        self,
        status_code: int,
        code: str,
        message: str,
        *,
        error_type: str = "api_error",
        param: str | None = None,
    ) -> None:
        self.status_code = status_code
        self.code = code
        self.message = message
        self.error_type = error_type
        self.param = param
        super().__init__(f"HTTP {status_code} {code}: {message}")


class AuthenticationError(APIError):
    """The application token is missing, invalid, expired, or revoked."""


class PermissionDeniedError(APIError):
    """The application token does not allow this operation."""


class NotFoundError(APIError):
    """The requested model, job, or inbox was not found."""


class ConflictError(APIError):
    """A request ID was reused for a different job or a delivery expired."""


class ValidationError(APIError):
    """The request did not satisfy the server's validation rules."""


class RateLimitError(APIError):
    """The server rate limit was reached."""


class ServerError(APIError):
    """The server failed to process the request."""


def api_error_from_response(status_code: int, data: Any) -> APIError:
    """Map an API error response to the documented typed exception."""
    detail: Any = data.get("error") if isinstance(data, dict) else None
    if not isinstance(detail, dict):
        detail = {}
    code = detail.get("code")
    message = detail.get("message")
    error_type = detail.get("type")
    param = detail.get("param")
    if not isinstance(code, str) or not code:
        code = "http_error"
    if not isinstance(message, str) or not message:
        message = f"The server returned HTTP {status_code}."
    if not isinstance(error_type, str) or not error_type:
        error_type = "api_error"
    if param is not None and not isinstance(param, str):
        param = None

    error_class: type[APIError]
    if status_code == 401:
        error_class = AuthenticationError
    elif status_code == 403:
        error_class = PermissionDeniedError
    elif status_code == 404:
        error_class = NotFoundError
    elif status_code == 409:
        error_class = ConflictError
    elif status_code in (400, 413, 422):
        error_class = ValidationError
    elif status_code == 429:
        error_class = RateLimitError
    elif status_code >= 500:
        error_class = ServerError
    else:
        error_class = APIError
    return error_class(
        status_code,
        code,
        message,
        error_type=error_type,
        param=param,
    )
