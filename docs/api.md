# Публичный API cfbrouter

Контракт прототипа v1 для Python 3.10+. [Спецификация HTTP API](../api/openapi.yaml) описывает запросы, ответы и ошибки. Пакеты и сервер ещё не выпущены.

| Цель | Интерфейс | Если все ПК заняты |
|---|---|---|
| Оставить задание и вернуться позже | `cfbrouter.AsyncClient` | Задание ждёт до `process_before` |
| Получить ответ сейчас, в том числе по частям | Стандартный `openai.AsyncOpenAI` с адресом cfbrouter | Сразу HTTP 503. В очередь ничего не попадёт |

Оба варианта используют токен приложения из админки. Укажите адрес своей установки в `CFBROUTER_URL` без суффикса `/v1`, токен в `CFBROUTER_API_KEY`. У клиента нет встроенного адреса сервера. Для клиентского API не нужна браузерная сессия или учётная запись OIDC.

## Прямой вызов через OpenAI SDK

Нужно право `inference:direct` и доступ к модели. Достаточно пакета `openai`. Если уже установлен `cfbrouter[openai]`, используйте тот же OpenAI SDK. Имена моделей в примере замените на свои.

```python
import os

from openai import AsyncOpenAI


async def run_direct() -> None:
    async with AsyncOpenAI(
        base_url=os.environ["CFBROUTER_URL"].rstrip("/") + "/v1",
        api_key=os.environ["CFBROUTER_API_KEY"],
        max_retries=0,
    ) as client:
        stream = await client.chat.completions.create(
            model="local-chat",
            messages=[{"role": "user", "content": "Что такое prefill?"}],
            stream=True,
        )
        async for chunk in stream:
            for choice in chunk.choices:
                print(choice.delta.content or "", end="", flush=True)

        vectors = await client.embeddings.create(
            model="local-embed",
            input=["первый документ", "второй документ"],
            encoding_format="float",
        )
        print(len(vectors.data))
```

Без `stream=True` чат вернёт полный ответ JSON. Для embeddings доступен только полный ответ. Каждый вызов независимо проверяет наличие свободного ПК с нужным профилем. В примере отключены автоматические повторы SDK, чтобы приложение само решило, что делать при отказе.

- `503 no_available_agent` означает, что нет свободного совместимого ПК. Сервер не будит спящие ПК. Для отложенного выполнения приложение может явно отправить новое задание через `submit`.
- `504 engine_start_timeout` означает, что свободный ПК найден, но движок не успел запуститься.
- До начала потока ошибки приходят как HTTP-ответ с объектом `error`. При обрыве потока частичный текст нельзя считать завершённым ответом. Сервер не возобновляет генерацию автоматически.

## Клиент очереди

```python
from cfbrouter import AsyncClient, Delivery, Job, JobStatus, Model, Result
```

`AsyncClient(*, base_url: str | None = None, api_key: str | None = None)` берёт отсутствующие параметры из переменных окружения. Явные аргументы имеют приоритет. Если адрес или токен не заданы, возникает `ConfigurationError` до сетевого запроса. Используйте `async with` или вызовите `await client.aclose()`.

| Метод | Результат | HTTP | Право |
|---|---|---|---|
| `await client.models()` | `list[Model]` | `GET /v1/models` | `models:read` |
| `await client.submit(job)` | `JobStatus` | `POST /v1/jobs` | `jobs:submit` |
| `await client.status(request_id)` | `JobStatus` | `GET /v1/jobs/{id}` | `jobs:read` |
| `await client.result(request_id, timeout=None)` | `Result` | `GET /v1/jobs/{id}/result` | `jobs:read` |
| `await client.cancel(request_id)` | `JobStatus` | `POST /v1/jobs/{id}/cancel` | `jobs:cancel` |
| `await client.receive(inbox, wait=25)` | `Delivery` или `None` | `POST /v1/inboxes/{name}/receive` | `inbox:receive` |
| `client.subscribe(inbox)` | `AsyncIterator[Delivery]` | Повторяет `receive` | `inbox:receive` |
| `await delivery.ack()` | `None` | `POST /v1/inboxes/{name}/ack` | `inbox:ack` |

### Типы и правила

- `Model` содержит `id`, `operations` и `available`. Доступность может измениться между чтением и вызовом.
- `Job` содержит `request_id` и `thread_id` типа UUIDv4, `operation` (`chat.completions` или `embeddings`), JSON-объект `payload`, `process_before` типа `datetime` с часовым поясом и строку `reply_to`. Отложенные задания не поддерживают стриминг.
- `submit` возвращает состояние принятого задания. Повтор с тем же ID и неизменным конвертом возвращает уже существующее состояние. При изменении запроса под тем же ID возникает `ConflictError`.
- `JobStatus` содержит `request_id`, `status`, `accepted_at`, `process_before`, `attempts` и необязательную `reason`. В работе возможны `accepted`, `queued`, `leased`, `running`. Отмена возвращает фактическое состояние, включая ранее наступивший успех.
- `Result` содержит ID запроса и треда, операцию, `finished_at`, `expires_at` и статус. При `succeeded` поле `response` содержит исходный JSON. При `failed`, `expired` или `cancelled` подробности доступны в `error`.
- `result` повторяет ожидание при HTTP 202. Параметр `timeout` задаёт общий предел в секундах. При его истечении возникает `TimeoutError`, задание остаётся на сервере. `None` разрешает ждать до получения итога или ошибки API.
- `receive` ждёт от 0 до 25 секунд. HTTP 204 означает отсутствие события. `Delivery` содержит `delivery_id`, `ack_before`, `result` и свойство `request_id` из результата. Подтверждайте событие после сохранения итога. Чтение по ID и выход из итератора не отправляют ACK.

Запрос и нестриминговый ответ ограничены 4 МиБ каждый. Дедлайн должен наступить в течение 7 суток. Готовый результат доступен 7 суток. Срок резервирования доставки равен 60 секундам. После него неподтверждённое сообщение можно получить снова. Сохраняйте итог идемпотентно по ID запроса перед ACK.

### Ошибки и адаптеры

Исключения пакета экспортируются из `cfbrouter.errors`. Базовый тип — `CFBRouterError`. Для ошибок HTTP используем `APIError` с полями `status_code`, `code` и `message`. Подтипы — `AuthenticationError` (401), `PermissionDeniedError` (403), `NotFoundError` (404), `ConflictError` (409), `ValidationError` (400, 413, 422), `RateLimitError` (429) и `ServerError` (5xx). Ошибки подключения представлены `TransportError`. Статус завершённого задания в `Result` отделён от ошибок обращения к API.

Дополнительные модули `cfbrouter.adapters.openai` и `cfbrouter.adapters.pydantic_ai` позволяют отправить запрос через очередь и асинхронно дождаться полного ответа. Для устойчивого к перезапуску сценария используйте `cfbrouter.adapters.temporal` либо храните ID задания в приложении.

Для вызова через очередь передайте существующий клиент и разрешённое имя inbox. По умолчанию адаптеры используют `openai` и `pydantic-ai` соответственно.

```python
from cfbrouter import AsyncClient
from cfbrouter.adapters.openai import create_async_openai
from cfbrouter.adapters.pydantic_ai import QueuedPydanticAI
from pydantic_ai import Agent


async def run() -> None:
    async with AsyncClient() as client:
        async with create_async_openai(client, reply_to="summaries") as queued:
            reply = await queued.chat.completions.create(
                model="local-chat", messages=[{"role": "user", "content": "Привет"}]
            )
            print(reply.choices[0].message.content)
        async with QueuedPydanticAI("local-chat", client, reply_to="summaries") as adapter:
            result = await Agent(adapter.model).run("Привет")
            print(result.output)
```

[Пример Temporal Worker](../examples/temporal/README.md) · [Пример постановки и чтения результата](usage.md#отправить-задание-и-забрать-результат) · [Развёртывание](deployment.md)
