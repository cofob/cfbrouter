"""Pydantic AI model adapter backed by the cfbrouter queue."""

from __future__ import annotations

from datetime import timedelta
from typing import Any
from uuid import UUID

try:
    from openai import AsyncOpenAI
    from pydantic_ai.models.openai import OpenAIChatModel
    from pydantic_ai.providers.openai import OpenAIProvider
except ImportError as exc:  # pragma: no cover - no-extra install check
    raise ImportError(
        "Pydantic AI integration requires the optional extra: "
        "uv add 'cfbrouter[pydantic-ai]'"
    ) from exc

from ..client import AsyncClient
from .openai import SubmittedCallback, create_async_openai


class QueuedPydanticAI:
    """Own a Pydantic AI OpenAI model and its queued OpenAI client.

    Use ``adapter.model`` when creating an Agent. Keep this object alive for the
    conversation so all model and tool round trips share one cfbrouter thread ID.
    """

    def __init__(
        self,
        model_name: str,
        client: AsyncClient,
        *,
        thread_id: UUID | None = None,
        reply_to: str = "pydantic-ai",
        deadline_after: timedelta = timedelta(days=7),
        result_timeout: float | None = None,
        on_submitted: SubmittedCallback | None = None,
        api_key: str = "cfbrouter-queued",
        **openai_options: Any,
    ) -> None:
        if not model_name.strip():
            raise ValueError("model_name must not be empty.")
        self._openai: AsyncOpenAI = create_async_openai(
            client,
            api_key=api_key,
            thread_id=thread_id,
            reply_to=reply_to,
            deadline_after=deadline_after,
            result_timeout=result_timeout,
            on_submitted=on_submitted,
            **openai_options,
        )
        self.model = OpenAIChatModel(
            model_name,
            provider=OpenAIProvider(openai_client=self._openai),
        )

    async def __aenter__(self) -> QueuedPydanticAI:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.aclose()

    async def aclose(self) -> None:
        """Close the HTTP resources owned by this adapter."""
        await self._openai.close()
