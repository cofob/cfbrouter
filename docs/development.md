# Сборка и проверка cfbrouter

Команды выполняются из корня проекта. Понадобятся актуальный Rust stable с Clippy и rustfmt, Node.js 24 с npm, uv и Docker. Устанавливать движок инференса для сквозного теста не нужно.

## Сервер и агент

Сначала соберите SPA. При компиляции сервера Rust встраивает файлы из `web/admin/dist`. После изменения фронтенда повторите оба шага.

```sh
(cd web/admin && npm ci --ignore-scripts && npm run build)
cargo build --locked --workspace
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Команда `cargo build --release --locked -p cfbrouter` создаёт сервер в `target/release/cfbrouter`. Для установки только агента достаточно `cargo build --release --locked -p cfbrouter-agent`. Ему не нужна сборка SPA.

## Python

```sh
cd python/cfbrouter
uv sync --locked --all-extras
uv run --no-sync ruff check
uv run --no-sync ruff format --check
uv run --no-sync mypy
uv run --no-sync pytest
uv build
```

## Сквозной тест на Linux

Для проверки SQLite, входа по паролю и регистрации по QR достаточно собрать бинарники и выполнить команду ниже. Docker, внешний OIDC и Nginx для этого сценария не нужны.

```sh
CFBROUTER_TEST_LOCAL=1 uv run --python 3.13 --project python/cfbrouter \
  --locked --all-extras --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

Базовая проверка внешнего режима использует Docker.

```sh
uv run --no-project --python 3.13 --with './python/cfbrouter[openai]' \
  --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

Для полного сценария со всеми адаптерами и Nginx выполните

```sh
CFBROUTER_TEST_ADAPTERS=1 CFBROUTER_TEST_NGINX=/usr/sbin/nginx \
  uv run --python 3.13 --project python/cfbrouter --locked --all-extras \
  --with 'pyjwt[crypto]>=2.10,<3' python tests/e2e.py
```

Переменная `CFBROUTER_TEST_ADAPTERS=1` включает Pydantic AI и временный сервер Temporal. Подписчик передаёт сигнал в Workflow, а Activity сохраняет ответ вне его истории.

Чтобы проверить ещё и маршруты Nginx, задайте `CFBROUTER_TEST_NGINX` с путём к исполняемому файлу nginx. Тест использует временный конфиг и отдельный порт. Сервер, агент и провайдер идентификации общаются по HTTP на loopback. Тест временно поднимает контейнеры `redis:7-alpine` и `rabbitmq:4-alpine` с локальными портами. Реальные пароли, токены и GPU не используются.

Проверяются OIDC и выдача токена через админку, регистрация по приглашению и коду устройства, дубликаты запросов, дедлайн, отмена, перезапуск backend, сохранение тела запроса, чтение по ID и подтверждение доставки. Агент запускает два экземпляра [тестового сервера](../tests/engine.py). OpenAI SDK проверяет чат, SSE и embeddings. Во время медленного задания тест останавливает агент и проверяет повторную попытку после возобновления.

## Приложение для ПК

У приложения отдельный Cargo workspace. Зависимости GPUI не попадают в сборку сервера и консольного агента. На Linux нужны [библиотеки для GPUI](../.github/actions/desktop-deps/action.yml), графический сеанс с X11 или XWayland и драйвер Vulkan. Для трея используется StatusNotifierItem.

```sh
cargo build --release --locked -p cfbrouter-agent
cargo build --release --locked --manifest-path desktop/Cargo.toml
cargo clippy --locked --manifest-path desktop/Cargo.toml --all-targets -- -D warnings
cp target/release/cfbrouter-agent desktop/target/release/
desktop/target/release/cfbrouter-desktop
```

На Windows поместите оба файла `.exe` в один каталог. Для первого запуска настройте [локальный профиль](usage.md#подключить-пк).

## Локальная сборка пакетов

На Linux x86-64 Docker собирает сервер, агент и приложение на базе Debian 13. В каталоге `dist/` появятся три DEB и три RPM. Для рабочего ПК установите агент и приложение одной версии. Для сервера с GPU достаточно агента.

```sh
docker build -f deploy/Dockerfile --target packages --output type=local,dest=dist .
```

Для проверки именно тех бинарников, которые попали в DEB, распакуйте их и запустите [сквозной тест](#сквозной-тест-на-linux) в той же оболочке.

```sh
package_root=$(mktemp -d)
for package in dist/*.deb; do dpkg-deb -x "$package" "$package_root"; done
export CFBROUTER_BIN_DIR="$package_root/usr/bin"
```

На Windows x64 установите Rust stable с MSVC, Visual Studio Build Tools с компонентами C++ и .NET SDK. Скрипт загружает WiX во временный каталог и создаёт установщики MSI и EXE в `dist/`. Версия должна совпадать с Cargo.toml.

```powershell
cargo build --locked --release -p cfbrouter-agent
cargo build --locked --release --manifest-path desktop/Cargo.toml
$env:VERSION = "0.1.0"
./packaging/build-windows.ps1
```

## Выпуск

CI проверяет pull request и `main`. Обновление той же ветки отменяет устаревшие проверки. Кэши npm, uv, Cargo и NuGet разделены по зависимостям и платформам. При совпадении исходников, версии Rust и конфигурации сборки GPUI используется уже проверенный бинарник приложения. Windows-раннер устанавливает EXE, запускает агент и удаляет приложение.

Перед выпуском синхронизируйте версии в Cargo.toml, desktop/Cargo.toml, web/admin/package.json и python/cfbrouter/pyproject.toml и обновите lock-файлы. После успешного CI создайте тег на том же коммите. Например, для первого кандидата

```sh
git tag -a v0.1.0-rc.1 -m "cfbrouter 0.1.0 RC 1"
git push origin v0.1.0-rc.1
```

- Тег `vX.Y.Z-rc.N` запускает проверки, публикацию в GHCR и предварительный выпуск GitHub Releases. Python-пакет получает версию `X.Y.ZrcN`. Установщик Windows сохраняет числовую версию `X.Y.Z`, поэтому перед установкой стабильного выпуска удалите RC.
- Тег `vX.Y.Z` дополнительно публикует пакет `cfbrouter` через PyPI Trusted Publishing. До первого стабильного тега зарегистрируйте издателя для репозитория, файла `release.yml` и GitHub environment `pypi`. Крейты не публикуются.
- Docker-образы `cfbrouter-backend` и `cfbrouter-agent` используют прошедшие тесты бинарники. Пакеты Linux и Windows хранятся в GHCR как OCI-артефакты `cfbrouter-linux` и `cfbrouter-windows`. После загрузки CI скачивает их обратно и сверяет SHA-256. В GitHub Releases приложены установщики, Python-пакет и `SHA256SUMS`.

## Границы прототипа

- Один backend и одна активная попытка на агент. Профили разных групп могут оставаться загруженными одновременно. Выбор тёплого ПК опирается на последнюю успешную переписку и состояние движка. Фактическое наличие префикса в KV-кэше зависит от движка.
- В режиме SQLite результат и запись в inbox сохраняются в общей транзакции. Во внешнем режиме Redis хранит задание, результат, сессии, разрешения и состояние доставки. RabbitMQ передаёт ссылки на задания и результаты через две долговечные очереди. Именованные inbox реализованы в Redis. Потеря данных Redis не восстанавливается из RabbitMQ.
- Админка показывает подключённых агентов, последние 200 заданий и счётчики. Подробного учёта токенов, затрат и экспорта истории пока нет.
- Сквозной тест проверяет передачу tools и structured output до движка. Корректность генерации по схеме, задержки реальной модели и освобождение видеопамяти проверяйте на целевом ПК.
